//! Intel's GPUs from Skylake to Panther Lake for programs. Shaders come from
//! [`eggos_shader_compiler::intel`]; commands become batches in memory that the kernel hands to
//! the engines. A table names an image or a sampler by where its state is, which the driver
//! keeps for as long as the memory under it. Shaders of ours copy memory and images, since the
//! engines that draw and compute can't.

mod code;
mod draws;
mod encoder;
mod entries;
mod formats;
mod layout;
mod pipelines;
mod queries;
mod room;
mod states;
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
use crate::format::{Coding, Format};
use crate::image::{
    BufferView, ImageDescription, ImageLayout, ImageView, LINEAR_MODIFIER, Sampler, Tiling,
};
use crate::kernel::{Kernel, kernel_calls, memory_calls};
use crate::moves::MoveShader;
use crate::near::{Heap, Near};
use crate::spill::SpillMemory;
use crate::system::{Lock, System};
use crate::words::put;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::intel::{self as facts, family, flag};
use eggos_gpu_abi::{access, driver, queue_kind};
use eggos_shader_compiler::intel::Generation;
use eggos_shader_compiler::ir::Shader;
use encoder::{Encoder, List};
use entries::{MemoryKinds, Reader, SURFACE_WORDS};
use pipelines::{ComputeNative, RenderNative};
use room::Cache;
use states::States;

const CODE_CHUNK_BYTES: u64 = 2 << 20;
const LIST_CHUNK_BYTES: u64 = 1 << 20;
/// An entry of a table is one word: where a state is.
const ENTRY_BYTES: u32 = 4;

/// An Intel GPU as a program uses it.
#[derive(Debug)]
pub struct IntelDriver {
    kernel: Arc<Kernel>,
    generation: Generation,
    facts: Facts,
    near: Arc<Near>,
    states: States,
    code: Arc<Heap>,
    lists: Arc<Heap>,
    scratch: Arc<SpillMemory>,
    kinds: MemoryKinds,
    cache: Cache,
    vertex_threads: u32,
    fragment_threads: u32,
    compute_threads: u32,
    /// The most threads of a workgroup, and of a part of the GPU that one runs in.
    threads_in_group: u32,
    threads_in_part: u32,
    /// How many threads may have scratch memory at once.
    scratch_threads: u32,
    clears: Lock<BTreeMap<ClearKey, Arc<RenderNative>>>,
    moves: Lock<BTreeMap<MoveShader, Arc<ComputeNative>>>,
}

fn generation_of(version: u32, chip: u32) -> Option<Generation> {
    Some(match version {
        900..1000 if matches!(chip, family::BROXTON | family::GEMINI_LAKE) => Generation::Gfx9Small,
        900..1000 => Generation::Gfx9,
        1100..1200 => Generation::Gfx11,
        1200..1255 => Generation::Gfx12,
        1255..1300 => Generation::Gfx12Half,
        2000..3000 => Generation::Xe2,
        3000..3100 => Generation::Xe3,
        _ => return None,
    })
}

/// What all of these GPUs can do, and what only some can.
fn features(generation: Generation) -> Features {
    use Generation::{Gfx11, Gfx12, Gfx12Half, Xe2};
    let mut own = Features::FLOAT64
        | Features::INT64
        | Features::INT16
        | Features::FLOAT16
        | Features::INT8
        | Features::ATOMIC64
        | Features::CULL_DISTANCES
        | Features::CONSERVATIVE_RASTER
        | Features::ORDERED_FRAGMENTS
        | Features::CUBE_ARRAYS
        | Features::VIEWPORT_FROM_VERTEX
        | Features::DUAL_SOURCE_BLEND
        | Features::LOGIC_OPERATIONS
        | Features::FILL_MODES
        | Features::WIDE_LINES
        | Features::SAMPLE_PLACES
        | Features::BC
        | Features::ETC
        | Features::LEAST_MOST_FILTER
        | Features::PREDICATES
        | Features::SAMPLE_RATE
        | Features::EXTERNAL_MODIFIERS
        | Features::TRIANGLE_FANS;
    if generation >= Gfx12 {
        own |= Features::DEPTH_BOUNDS;
    }
    if generation >= Gfx12Half {
        own |= Features::FLOAT_ATOMICS | Features::SPARSE;
    } else {
        own |= Features::ASTC;
    }
    if matches!(generation, Gfx11 | Gfx12) {
        own |= Features::ASTC_HIGH;
    }
    if generation >= Xe2 {
        own |= Features::BARYCENTRICS;
    }
    own
}

fn limits(generation: Generation, threads_in_group: u32) -> Limits {
    const LANES: u32 = 16;
    let fewest_lanes = if generation >= Generation::Xe2 {
        LANES
    } else {
        LANES / 2
    };
    Limits {
        image_side: 16384,
        image_depth: 2048,
        image_layers: 2048,
        buffer_texels: 1 << 27,
        samples: 0b1_1111,
        viewports: 16,
        workgroup_side: [1024; 3],
        workgroup_invocations: (threads_in_group * LANES).min(1024),
        dispatch_side: 65535,
        shared_bytes: 32768,
        subgroup: [fewest_lanes, LANES],
        anisotropy: 16,
        vertex_buffers: 32,
        attributes: 32,
        targets: 8,
    }
}

impl IntelDriver {
    /// Opens a GPU by its name in the directory of GPUs.
    ///
    /// # Errors
    /// Where it isn't one of Intel's that this driver knows, or its memory is used up.
    pub fn open(system: Arc<dyn System>, name: &str) -> Result<Arc<Self>, GpuError> {
        Self::with(Arc::new(Kernel::open(system, name)?))
    }

    fn with(kernel: Arc<Kernel>) -> Result<Arc<Self>, GpuError> {
        const MOST_THREADS_IN_GROUP: u32 = 64;
        let info = *kernel.info();
        let unknown = GpuError::Unsupported("a GPU that this driver doesn't know");
        if info.driver != driver::INTEL {
            return Err(unknown);
        }
        let fact = |place: usize| info.facts[place];
        let version = fact(facts::GRAPHICS_VERSION);
        let generation = generation_of(version, fact(facts::FAMILY)).ok_or(unknown)?;
        let has_local = fact(facts::FLAGS) & flag::HAS_LOCAL_MEMORY != 0;
        let mut queues = info.queues;
        queues[queue_kind::COPYING as usize] = 0;
        let units = fact(facts::EXECUTION_UNITS).max(1);
        let threads = fact(facts::THREADS).max(1);
        let subslices = fact(facts::SUBSLICES).max(1);
        let in_subslice = fact(facts::COMPUTE_THREADS).max(1);
        let threads_in_group = in_subslice.min(MOST_THREADS_IN_GROUP);
        let own = Facts {
            name: String::from(info.name()),
            kind: match has_local {
                true => DeviceKind::Discrete,
                false => DeviceKind::Integrated,
            },
            vendor: info.vendor,
            device: info.device,
            code_version: version,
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
            limits: limits(generation, threads_in_group),
            features: features(generation),
        };
        let near = Arc::new(Near::new(Arc::clone(&kernel))?);
        let fast_place = match info.mapped_bytes {
            0 => MemoryPlace::Upload,
            _ => MemoryPlace::LocalMapped,
        };
        let vertex_threads = fact(facts::VERTEX_THREADS).max(1);
        let fragment_threads = fact(facts::FRAGMENT_THREADS).max(1);
        let places = last_subslice(&info.facts).max(subslices);
        let in_place = units.next_power_of_two() * threads.next_power_of_two();
        let for_fragments = 2 * fragment_threads * places.next_multiple_of(4);
        let scratch_threads = (in_place.max(in_subslice) * places)
            .max(for_fragments)
            .max(vertex_threads);
        Ok(Arc::new(Self {
            generation,
            facts: own,
            states: States::new(&near, fast_place)?,
            code: Heap::new(Arc::clone(&near), fast_place, CODE_CHUNK_BYTES),
            lists: Heap::new(Arc::clone(&near), MemoryPlace::Upload, LIST_CHUNK_BYTES),
            scratch: SpillMemory::new(Arc::clone(&kernel)),
            kinds: MemoryKinds {
                cached: fact(facts::CACHED_KIND),
                shown: fact(facts::SCREEN_KIND),
            },
            cache: Cache {
                generation,
                family: fact(facts::FAMILY),
                banks: fact(facts::CACHE_BANKS),
                slices: fact(facts::SLICES),
                subslices,
            },
            vertex_threads,
            fragment_threads,
            compute_threads: in_subslice * subslices,
            threads_in_group,
            threads_in_part: units * threads,
            scratch_threads,
            clears: Lock::new(BTreeMap::new()),
            moves: Lock::new(BTreeMap::new()),
            near,
            kernel,
        }))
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

    fn move_pipeline(&self, key: MoveShader) -> Result<Arc<ComputeNative>, GpuError> {
        if let Some(known) = self.moves.with(|moves| moves.get(&key).cloned()) {
            return Ok(known);
        }
        let own = Arc::new(ComputeNative::new(self, &key.shader(), &NoCache)?);
        self.moves.with(|moves| {
            moves.insert(key, Arc::clone(&own));
        });
        Ok(own)
    }

    /// The word by which shaders name a surface that lies at `address`.
    fn surface_name(&self, address: u64, words: Option<[u32; SURFACE_WORDS]>) -> u32 {
        const UNITS_ABOVE: u32 = 6;
        let place = words.map_or(0, |words| self.states.surface(address, &words));
        match self.generation >= Generation::Gfx12Half {
            true => place,
            false => place << UNITS_ABOVE,
        }
    }
}

/// How many parts of the GPU there would be if all of them up to the last worked.
fn last_subslice(all: &[u32]) -> u32 {
    const WORDS: usize = 3;
    let mask = &all[facts::SUBSLICE_MASK..facts::SUBSLICE_MASK + WORDS];
    let last = mask.iter().enumerate().rev().find(|(_, word)| **word != 0);
    last.map_or(0, |(place, word)| {
        place as u32 * u32::BITS + word.ilog2() + 1
    })
}

impl Driver for IntelDriver {
    fn facts(&self) -> &Facts {
        &self.facts
    }

    fn format_use(&self, format: Format, tiling: Tiling) -> FormatUse {
        let generation = self.generation;
        let has_rows = matches!(tiling, Tiling::Rows | Tiling::Modifier(LINEAR_MODIFIER));
        let is_depth = format.is_depth_or_stencil();
        let own = formats::surface_format(format, !format.has_depth(), generation);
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
        if own.is_target {
            uses |= FormatUse::COLOUR;
        }
        if own.is_blended {
            uses |= FormatUse::BLENDED;
        }
        if matches!(format.layout().coding, Coding::Plain { .. }) {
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
        let is_simple = matches!(format.layout().coding, Coding::Plain { .. });
        let has_tiles = format.bytes().is_power_of_two();
        let mut own = Vec::new();
        if is_simple && has_tiles {
            own.push(layout::tile_modifier(self.generation));
        }
        if is_simple {
            own.push(LINEAR_MODIFIER);
        }
        own
    }

    fn allocate(&self, bytes: u64, place: MemoryPlace) -> Result<Memory, GpuError> {
        match place {
            MemoryPlace::Tables => self.near.allocate(bytes, place),
            _ => {
                let access = access::READ | access::WRITE;
                self.kernel.allocate(bytes, place, access)
            }
        }
    }

    fn free(&self, memory: &Memory) {
        match memory.place {
            MemoryPlace::Tables => self.near.free(memory),
            _ => {
                self.states.forget(memory.address, memory.bytes);
                self.kernel.free(memory);
            }
        }
    }

    fn release(&self, address: u64, bytes: u64) {
        self.states.forget(address, bytes);
        self.kernel.release_empty(address, bytes);
    }

    fn image_layout(&self, image: &ImageDescription) -> Option<ImageLayout> {
        layout::layout_of(image, self.generation)
    }

    fn write_image_entry(&self, view: &ImageView, is_written: bool, entry: &mut [u8]) {
        let reader = match is_written {
            true => Reader::Writer,
            false => Reader::Sampler,
        };
        let words = entries::image_words(view, reader, self.generation, self.kinds);
        put(&[self.surface_name(view.image.address, words)], entry);
    }

    fn write_texels_entry(&self, view: &BufferView, is_written: bool, entry: &mut [u8]) {
        let words = entries::texel_words(view, is_written, self.generation, self.kinds);
        put(&[self.surface_name(view.address, words)], entry);
    }

    fn write_sampler_entry(&self, sampler: &Sampler, entry: &mut [u8]) {
        let border = self.states.border(entries::border_words(sampler.border));
        let words = entries::sampler_words(sampler, border, self.generation);
        put(&[self.states.sampler(words)], entry);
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
        let can_draw = match queue_kind {
            queue_kind::DRAWING => true,
            queue_kind::COMPUTE => false,
            _ => return Err(GpuError::Unsupported("a queue of this kind")),
        };
        let list = Encoder::new(self, can_draw).encode(commands)?;
        Ok(Box::new(list))
    }

    memory_calls!();
    kernel_calls!(List);
}
