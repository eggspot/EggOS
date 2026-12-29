//! NVIDIA's GPUs from Turing to Ada for programs. Shaders come from
//! [`eggos_shader_compiler::nvidia`]; commands become methods of a channel's engines, in memory
//! that the kernel hands to the channel. A table names an image or a sampler by its number among
//! the headers that the driver keeps for as long as the memory under it.
//!
//! An image in tiles is seen through addresses of its own, whose pages say how the tiles lie.
//! Small programs of ours in front of the engine that draws read from memory how many draws there
//! are and what queries have counted.

mod code;
mod draws;
mod encoder;
mod entries;
mod formats;
mod kinds;
mod layout;
mod macros;
mod pipelines;
mod queries;
#[cfg(test)]
mod tests;
mod words;

use crate::cache::NoCache;
use crate::clears::ClearKey;
use crate::command::Command;
use crate::driver::{
    CodeCache, DeviceKind, Driver, Facts, Features, FormatUse, GpuError, Limits, Memory,
    MemoryPlace, Native, RenderParts,
};
use crate::format::Format;
use crate::image::{
    BufferView, ImageDescription, ImageLayout, ImageView, LINEAR_MODIFIER, Sampler, Tiling,
};
use crate::kernel::{Kernel, kernel_calls};
use crate::near::{Heap, Near, Piece};
use crate::pool::Pool;
use crate::spill::SpillMemory;
use crate::system::{File, Lock, System};
use crate::words::put;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::nvidia as facts;
use eggos_gpu_abi::{Commands, access, driver, queue_kind};
use eggos_shader_compiler::ir::Shader;
use eggos_shader_compiler::nvidia::{Generation, LANES};
use encoder::{Encoder, List};
use entries::{HEADER_WORDS, NO_IMAGE};
use kinds::Kinds;
use pipelines::{ComputeNative, RenderNative};

const CODE_CHUNK_BYTES: u64 = 2 << 20;
const LIST_CHUNK_BYTES: u64 = 1 << 20;
/// An entry of a table is one word: the number of a header.
const ENTRY_BYTES: u32 = 4;
const HEADER_BYTES: u64 = HEADER_WORDS as u64 * 4;
/// As many as the word that names both has bits for.
const MOST_IMAGES: u32 = 1 << 20;
const MOST_SAMPLERS: u32 = 1 << 12;
const ZERO_WORDS: usize = 64;

/// An NVIDIA GPU as a program uses it.
#[derive(Debug)]
pub struct NvidiaDriver {
    kernel: Arc<Kernel>,
    generation: Generation,
    facts: Facts,
    kinds: Kinds,
    images: Pool<HEADER_WORDS>,
    samplers: Pool<HEADER_WORDS>,
    code: Arc<Heap>,
    lists: Arc<Heap>,
    scratch: Arc<SpillMemory>,
    /// The warps of a shader module, the modules of a cluster, and the clusters.
    warps: u32,
    modules: u32,
    clusters: u32,
    clears: Lock<BTreeMap<ClearKey, Arc<RenderNative>>>,
    zeros: Piece,
    /// What every list starts with, and where it is.
    start: Option<Piece>,
    start_call: Commands,
    near: Arc<Near>,
}

fn generation_of(chip: u32) -> Option<Generation> {
    match chip >> 4 {
        0x16 => Some(Generation::Turing),
        0x17 => Some(Generation::Ampere),
        0x19 => Some(Generation::Ada),
        _ => None,
    }
}

fn features() -> Features {
    Features::FLOAT64
        | Features::INT64
        | Features::INT16
        | Features::FLOAT16
        | Features::INT8
        | Features::ATOMIC64
        | Features::FLOAT_ATOMICS
        | Features::CULL_DISTANCES
        | Features::CONSERVATIVE_RASTER
        | Features::DEPTH_BOUNDS
        | Features::CUBE_ARRAYS
        | Features::SPARSE
        | Features::VIEWPORT_FROM_VERTEX
        | Features::DUAL_SOURCE_BLEND
        | Features::LOGIC_OPERATIONS
        | Features::FILL_MODES
        | Features::WIDE_LINES
        | Features::SAMPLE_PLACES
        | Features::BC
        | Features::LEAST_MOST_FILTER
        | Features::PREDICATES
        | Features::BARYCENTRICS
        | Features::SAMPLE_RATE
        | Features::EXTERNAL_MODIFIERS
        | Features::TRIANGLE_FANS
}

const LIMITS: Limits = Limits {
    image_side: 16384,
    image_depth: 2048,
    image_layers: 2048,
    buffer_texels: 1 << 27,
    samples: 0b1111,
    viewports: 16,
    workgroup_side: [1024; 3],
    workgroup_invocations: 1024,
    dispatch_side: 65535,
    shared_bytes: 32768,
    subgroup: [LANES as u32; 2],
    anisotropy: 16,
    vertex_buffers: 32,
    attributes: 32,
    targets: 8,
};

impl NvidiaDriver {
    /// Opens a GPU by its name in the directory of GPUs.
    ///
    /// # Errors
    /// Where it isn't one of NVIDIA's that this driver knows, or its memory is used up.
    pub fn open(system: Arc<dyn System>, name: &str) -> Result<Arc<Self>, GpuError> {
        Self::with(Arc::new(Kernel::open(system, name)?))
    }

    fn with(kernel: Arc<Kernel>) -> Result<Arc<Self>, GpuError> {
        const LIST_PLACE: MemoryPlace = MemoryPlace::Upload;
        let info = *kernel.info();
        let unknown = GpuError::Unsupported("a GPU that this driver doesn't know");
        if info.driver != driver::NVIDIA {
            return Err(unknown);
        }
        let fact = |place: usize| info.facts[place];
        let chip = fact(facts::CHIP);
        let generation = generation_of(chip).ok_or(unknown)?;
        let mut queues = info.queues;
        queues[queue_kind::COPYING as usize] = 0;
        let own = Facts {
            name: String::from(info.name()),
            kind: DeviceKind::Discrete,
            vendor: info.vendor,
            device: info.device,
            code_version: chip,
            place: info.bus_place,
            local_bytes: info.local_bytes,
            mapped_bytes: info.mapped_bytes,
            shared_bytes: info.shared_bytes,
            queues,
            image_entry_bytes: ENTRY_BYTES,
            sampler_entry_bytes: ENTRY_BYTES,
            entry_alignment: 16,
            query_bytes: queries::SLOT_BYTES,
            clock_frequency: info.clock_frequency,
            clock_bits: info.clock_bits,
            row_alignment: 4,
            copy_alignment: 16,
            copies_images: false,
            limits: LIMITS,
            features: features(),
        };
        let near = Arc::new(Near::new(Arc::clone(&kernel))?);
        let fast_place = match info.mapped_bytes {
            0 => MemoryPlace::Upload,
            _ => MemoryPlace::LocalMapped,
        };
        let images = (HEADER_BYTES, MOST_IMAGES);
        let samplers = (HEADER_BYTES, MOST_SAMPLERS);
        let no_sampler = entries::sampler_words(&Sampler::default());
        let lists = Heap::new(Arc::clone(&near), LIST_PLACE, LIST_CHUNK_BYTES);
        let zeros = lists.piece(ZERO_WORDS as u64 * 4, 256)?;
        zeros.write_words(0, &[0; ZERO_WORDS]);
        let mut own = Self {
            generation,
            facts: own,
            kinds: Kinds::new(Arc::clone(&kernel)),
            images: Pool::new(&near, fast_place, images, &NO_IMAGE)?,
            samplers: Pool::new(&near, fast_place, samplers, &no_sampler)?,
            code: Heap::new(Arc::clone(&near), fast_place, CODE_CHUNK_BYTES),
            lists,
            scratch: SpillMemory::new(Arc::clone(&kernel)),
            warps: fact(facts::WARPS).max(1),
            modules: fact(facts::MODULES_PER_CLUSTER).max(1),
            clusters: fact(facts::TEXTURE_CLUSTERS).max(1),
            clears: Lock::new(BTreeMap::new()),
            zeros,
            start: None,
            start_call: Commands {
                address: 0,
                bytes: 0,
                flags: 0,
            },
            near,
            kernel,
        };
        let words = draws::start_words(&own);
        let bytes = words.len() as u64 * 4;
        let start = own.lists.piece(bytes, 256)?;
        start.write_words(0, &words);
        own.start_call = Commands {
            address: start.address,
            bytes: bytes as u32,
            flags: 0,
        };
        own.start = Some(start);
        Ok(Arc::new(own))
    }

    /// Where 256 bytes of zeros are.
    fn zeros(&self) -> u64 {
        self.zeros.address
    }

    fn clear_pipeline(&self, key: &ClearKey) -> Result<Arc<RenderNative>, GpuError> {
        if let Some(known) = self.clears.with(|clears| clears.get(key).cloned()) {
            return Ok(known);
        }
        let (vertex, fragment) = (key.vertex(), key.fragment());
        let parts = RenderParts {
            vertex: &vertex,
            fragment: fragment.as_ref(),
            state: &key.state(),
        };
        let own = Arc::new(RenderNative::new(self, &parts, &NoCache)?);
        self.clears.with(|clears| {
            clears.insert(*key, Arc::clone(&own));
        });
        Ok(own)
    }

    /// The number of the header of an image, or of the one that is nothing.
    fn image_name(&self, view: &ImageView, is_written: bool) -> u32 {
        let address = view.image.address;
        let kind = layout::kind_of(view.image.description.format, &view.image.layout);
        let words = self
            .kinds
            .seen(address, kind)
            .ok()
            .and_then(|seen| entries::image_words(view, seen, is_written));
        words.map_or(0, |words| self.images.name(address, &words))
    }

    fn know(&self, memory: Memory) -> Memory {
        self.kinds.add_memory(&memory);
        memory
    }
}

const ACCESS: u32 = access::READ | access::WRITE;

impl Driver for NvidiaDriver {
    fn facts(&self) -> &Facts {
        &self.facts
    }

    fn format_use(&self, format: Format, tiling: Tiling) -> FormatUse {
        let has_rows = matches!(tiling, Tiling::Rows | Tiling::Modifier(LINEAR_MODIFIER));
        let is_depth = format.is_depth_or_stencil();
        let own = formats::texel_format(format, !format.has_depth());
        let Some(own) = own.filter(|_| !(is_depth && has_rows)) else {
            return FormatUse::NONE;
        };
        let mut uses = FormatUse::SAMPLED | FormatUse::COPY;
        if own.is_filtered {
            uses |= FormatUse::FILTERED;
        }
        if is_depth {
            return uses | FormatUse::DEPTH;
        }
        if own.target.is_some() {
            uses |= FormatUse::COLOUR;
        }
        if own.is_blended() {
            uses |= FormatUse::BLENDED;
        }
        if entries::is_in_buffers(format) {
            uses |= FormatUse::VERTEX | FormatUse::TEXEL_BUFFER;
        }
        if own.is_written {
            uses |= FormatUse::STORAGE | FormatUse::STORAGE_TEXEL_BUFFER;
        }
        if matches!(format, Format::R32Uint | Format::R32Sint | Format::R32Float) {
            uses |= FormatUse::STORAGE_ATOMIC;
        }
        uses
    }

    fn modifiers(&self, format: Format) -> Vec<u64> {
        let is_shared = formats::texel_format(format, false)
            .is_some_and(|own| own.target.is_some() && entries::is_in_buffers(format));
        match is_shared {
            true => layout::modifiers().chain([LINEAR_MODIFIER]).collect(),
            false => Vec::new(),
        }
    }

    fn allocate(&self, bytes: u64, place: MemoryPlace) -> Result<Memory, GpuError> {
        match place {
            MemoryPlace::Tables => self.near.allocate(bytes, place),
            _ => {
                let memory = self.kernel.allocate(bytes, place, ACCESS)?;
                Ok(self.know(memory))
            }
        }
    }

    fn free(&self, memory: &Memory) {
        match memory.place {
            MemoryPlace::Tables => self.near.free(memory),
            _ => {
                self.images.forget(memory.address, memory.bytes);
                self.kinds.forget(memory.address);
                self.kernel.free(memory);
            }
        }
    }

    fn import(&self, file: File, _bytes: u64) -> Result<Memory, GpuError> {
        let memory = self.kernel.import(file)?;
        let memory = self.kernel.place(memory, ACCESS)?;
        Ok(self.know(memory))
    }

    fn reserve(&self, bytes: u64) -> Result<u64, GpuError> {
        let address = self.kernel.reserve_empty(bytes)?;
        self.kinds.add_empty(address, bytes);
        Ok(address)
    }

    fn release(&self, address: u64, bytes: u64) {
        self.images.forget(address, bytes);
        self.kinds.forget(address);
        self.kernel.release_empty(address, bytes);
    }

    fn bind(
        &self,
        address: u64,
        bytes: u64,
        memory: Option<(&Memory, u64)>,
    ) -> Result<(), GpuError> {
        self.kernel.bind_part(address, bytes, memory)?;
        self.kinds.change(address, bytes, memory)
    }

    fn image_layout(&self, image: &ImageDescription) -> Option<ImageLayout> {
        layout::layout_of(image)
    }

    fn write_image_entry(&self, view: &ImageView, is_written: bool, entry: &mut [u8]) {
        put(&[self.image_name(view, is_written)], entry);
    }

    fn write_texels_entry(&self, view: &BufferView, _is_written: bool, entry: &mut [u8]) {
        let words = entries::texel_words(view);
        let name = words.map_or(0, |words| self.images.name(view.address, &words));
        put(&[name], entry);
    }

    fn write_sampler_entry(&self, sampler: &Sampler, entry: &mut [u8]) {
        let words = entries::sampler_words(sampler);
        put(&[self.samplers.name(0, &words)], entry);
    }

    fn load_render_pipeline(
        &self,
        parts: &RenderParts<'_>,
        cache: &dyn CodeCache,
    ) -> Result<Native, GpuError> {
        let own = RenderNative::new(self, parts, cache)?;
        Ok(Box::new(Arc::new(own)))
    }

    fn load_compute_pipeline(
        &self,
        shader: &Shader,
        cache: &dyn CodeCache,
    ) -> Result<Native, GpuError> {
        let own = ComputeNative::new(self, shader, cache)?;
        Ok(Box::new(Arc::new(own)))
    }

    fn encode(&self, queue_kind: u32, commands: &[Command]) -> Result<Native, GpuError> {
        match queue_kind {
            queue_kind::DRAWING | queue_kind::COMPUTE => {}
            _ => return Err(GpuError::Unsupported("a queue of this kind")),
        }
        let list = Encoder::new(self).encode(commands)?;
        Ok(Box::new(list))
    }

    kernel_calls!(List);
}
