//! AMD's GPUs from Vega to RDNA 4 for programs. Shaders come from
//! [`eggos_shader_compiler::amd`]; commands become packets in memory that the kernel hands to the
//! engines. Images are copied by shaders of ours, so that nothing here has to know the order in
//! which the GPU puts texels in a block: only how large the blocks are.

mod clears;
mod code;
mod encoder;
mod entries;
mod formats;
mod heap;
mod layout;
mod pipelines;
mod queries;
mod scratch;
mod surfaces;
#[cfg(test)]
mod tests;
mod words;

use crate::command::{Command, QueryKind};
use crate::driver::{
    BufferEntry, CodeCache, DeviceKind, Driver, Facts, Features, FormatUse, GpuError, Limits,
    Memory, MemoryPlace, Moment, Native, Queue, RenderParts, Timeline,
};
use crate::format::{Coding, Format};
use crate::image::{
    BorderColour, BufferView, ImageDescription, ImageLayout, ImageView, LINEAR_MODIFIER, Sampler,
    Tiling,
};
use crate::kernel::Kernel;
use crate::system::{File, Lock, System};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use clears::ClearKey;
use eggos_gpu_abi::{access, amd as facts, driver, queue_kind};
use eggos_shader_compiler::amd::Generation;
use eggos_shader_compiler::ir::Shader;
use encoder::{Encoder, List};
use entries::{IMAGE_WORDS, SAMPLER_WORDS};
use heap::{Heap, Near, Piece};
use pipelines::{ComputeNative, RenderNative};
use scratch::ScratchMemory;

const CODE_CHUNK_BYTES: u64 = 2 << 20;
const LIST_CHUNK_BYTES: u64 = 1 << 20;
const PAGE: u64 = 4096;
const LARGE_PAGE: u64 = 2 << 20;
/// The colours for beyond an image's sides that programs choose, four words each.
const MOST_BORDERS: usize = 4096;
const BORDER_BYTES: u64 = 16;
/// The most slots that go from vertices to fragments.
const MOST_PASSED: usize = 32;
const RING_ALIGNMENT: u64 = 64 << 10;

/// An AMD GPU as a program uses it.
#[derive(Debug)]
pub struct AmdDriver {
    kernel: Arc<Kernel>,
    generation: Generation,
    facts: Facts,
    near: Arc<Near>,
    code: Arc<Heap>,
    lists: Arc<Heap>,
    scratch: Arc<ScratchMemory>,
    /// The waves that may use scratch memory at once: all, and in a shader engine.
    scratch_waves: [u32; 2],
    /// Which render backends there are, a bit each.
    backends: u32,
    tile_steering: u32,
    units_in_array: u32,
    engines: u32,
    /// Where vertices leave what fragments read, since RDNA 3, with a descriptor for each number
    /// of slots.
    ring: Option<Ring>,
    borders: Borders,
    clears: Lock<BTreeMap<ClearKey, Arc<RenderNative>>>,
    readers: Lock<[Option<Arc<ComputeNative>>; 3]>,
}

#[derive(Debug)]
struct Ring {
    memory: Memory,
    engine_bytes: u32,
    entries: Piece,
}

#[derive(Debug)]
struct Borders {
    memory: Memory,
    known: Lock<Vec<[u32; 4]>>,
}

/// Compiles every time: for the few shaders that are the driver's own.
struct NoCache;

impl CodeCache for NoCache {
    fn find(
        &self,
        _key: &[u8; 32],
        make: &mut dyn FnMut() -> Result<Vec<u8>, GpuError>,
    ) -> Result<Vec<u8>, GpuError> {
        make()
    }
}

fn generation_of(version: u32) -> Option<Generation> {
    Some(match (version >> 16, version >> 8 & 0xFF) {
        (9, _) => Generation::Gfx9,
        (10, 1) => Generation::Gfx10,
        (10, _) => Generation::Gfx10_3,
        (11, 0) => Generation::Gfx11,
        (11, _) => Generation::Gfx11_5,
        (12, _) => Generation::Gfx12,
        _ => return None,
    })
}

/// What all of these GPUs can do, and what only later ones can.
fn features(generation: Generation) -> Features {
    let mut own = Features::FLOAT64
        | Features::INT64
        | Features::INT16
        | Features::FLOAT16
        | Features::INT8
        | Features::ATOMIC64
        | Features::CULL_DISTANCES
        | Features::DEPTH_BOUNDS
        | Features::CUBE_ARRAYS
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
        | Features::SPARSE;
    if generation < Generation::Gfx11 {
        own |= Features::TRIANGLE_FANS;
    }
    own
}

fn limits(generation: Generation) -> Limits {
    Limits {
        image_side: 16384,
        image_depth: if generation == Generation::Gfx9 {
            2048
        } else {
            8192
        },
        image_layers: 2048,
        buffer_texels: u32::MAX,
        samples: 0b1111,
        viewports: 16,
        workgroup_side: [1024; 3],
        workgroup_invocations: 1024,
        dispatch_side: 65535,
        shared_bytes: 32768,
        subgroup: [generation.lanes(); 2],
        anisotropy: 16,
        vertex_buffers: 32,
        attributes: 32,
        targets: 8,
    }
}

impl AmdDriver {
    /// Opens a GPU by its name in the directory of GPUs.
    ///
    /// # Errors
    /// Where it isn't one of AMD's that this driver knows, or its memory is used up.
    pub fn open(system: Arc<dyn System>, name: &str) -> Result<Arc<Self>, GpuError> {
        Self::with(Arc::new(Kernel::open(system, name)?))
    }

    fn with(kernel: Arc<Kernel>) -> Result<Arc<Self>, GpuError> {
        let info = *kernel.info();
        let unknown = GpuError::Unsupported("a GPU that this driver doesn't know");
        if info.driver != driver::AMD {
            return Err(unknown);
        }
        let fact = |place: usize| info.facts[place];
        let generation = generation_of(fact(facts::GRAPHICS_VERSION)).ok_or(unknown)?;
        let is_integrated = fact(facts::IS_IN_PROCESSOR) != 0;
        let mut queues = info.queues;
        queues[queue_kind::COPYING as usize] = 0;
        let own = Facts {
            name: String::from(info.name()),
            kind: match is_integrated {
                true => DeviceKind::Integrated,
                false => DeviceKind::Discrete,
            },
            vendor: info.vendor,
            device: info.device,
            code_version: fact(facts::GRAPHICS_VERSION),
            place: info.bus_place,
            local_bytes: info.local_bytes,
            mapped_bytes: info.mapped_bytes,
            shared_bytes: info.shared_bytes,
            queues,
            image_entry_bytes: IMAGE_WORDS as u32 * 4,
            sampler_entry_bytes: SAMPLER_WORDS as u32 * 4,
            entry_alignment: 32,
            query_bytes: queries::SLOT_BYTES,
            clock_frequency: info.clock_frequency,
            clock_bits: info.clock_bits,
            row_alignment: 4,
            copy_alignment: 16,
            copies_images: false,
            limits: limits(generation),
            features: features(generation),
        };
        let near = Arc::new(Near::new(Arc::clone(&kernel))?);
        let code_place = match info.mapped_bytes {
            0 => MemoryPlace::Upload,
            _ => MemoryPlace::LocalMapped,
        };
        let engines = fact(facts::SHADER_ENGINES).max(1);
        let arrays = fact(facts::SHADER_ARRAYS).max(1);
        let units = fact(facts::COMPUTE_UNITS).max(1);
        const SCRATCH_WAVES_OF_A_UNIT: u32 = 32;
        let all_waves = SCRATCH_WAVES_OF_A_UNIT * units * arrays * engines;
        let waves_in_engine = match generation >= Generation::Gfx11 {
            true => all_waves / engines,
            false => all_waves,
        };
        let borders = Borders {
            memory: near.allocate(MOST_BORDERS as u64 * BORDER_BYTES, MemoryPlace::Upload)?,
            known: Lock::new(Vec::new()),
        };
        let lists = Heap::new(Arc::clone(&near), MemoryPlace::Upload, LIST_CHUNK_BYTES);
        let ring_bytes = fact(facts::ATTRIBUTE_RING_BYTES);
        let ring = match generation >= Generation::Gfx11 {
            true => Some(Ring::new(&kernel, &lists, ring_bytes, engines, generation)?),
            false => None,
        };
        Ok(Arc::new(Self {
            generation,
            facts: own,
            code: Heap::new(Arc::clone(&near), code_place, CODE_CHUNK_BYTES),
            lists,
            scratch: ScratchMemory::new(Arc::clone(&kernel)),
            scratch_waves: [all_waves, waves_in_engine],
            backends: fact(facts::RENDER_BACKEND_MASK),
            tile_steering: fact(facts::TILE_STEERING),
            units_in_array: units,
            engines,
            ring,
            borders,
            clears: Lock::new(BTreeMap::new()),
            readers: Lock::new([const { None }; 3]),
            near,
            kernel,
        }))
    }

    /// How many waves of vertices may start before there is room for what they hand on.
    fn late_waves(&self) -> u32 {
        const KEPT_FOR_OTHERS: u32 = 2;
        const FEWEST_UNITS: u32 = 6;
        match self.units_in_array {
            0..FEWEST_UNITS => 0,
            units => ((units - KEPT_FOR_OTHERS) * 4).min(63),
        }
    }

    /// The words that point the engine at the ring of attributes.
    fn attribute_ring_words(&self) -> [u32; 2] {
        const LARGE_PAGES: u32 = 1 << 16;
        const KEEPS_IN_ARRAY: u32 = 1 << 17;
        self.ring.as_ref().map_or([0; 2], |ring| {
            let units = ring.engine_bytes >> 16;
            [
                (ring.memory.address >> 16) as u32,
                units - 1 | LARGE_PAGES | KEEPS_IN_ARRAY,
            ]
        })
    }

    /// Where the descriptor of the ring for so many slots is.
    fn ring_entry(&self, passed: usize) -> u64 {
        self.ring.as_ref().map_or(0, |ring| {
            ring.entries.address + passed.min(MOST_PASSED) as u64 * 16
        })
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

    fn query_pipeline(&self, kind: QueryKind) -> Result<Arc<ComputeNative>, GpuError> {
        let place = match kind {
            QueryKind::Samples { is_exact } => usize::from(is_exact),
            QueryKind::Pipeline => 2,
        };
        if let Some(known) = self.readers.with(|readers| readers[place].clone()) {
            return Ok(known);
        }
        let shader = queries::reader(kind, self.backends);
        let own = Arc::new(ComputeNative::new(self, &shader, &NoCache)?);
        self.readers
            .with(|readers| readers[place] = Some(Arc::clone(&own)));
        Ok(own)
    }

    /// Where a colour for beyond an image's sides is in the list of them.
    fn border(&self, colour: [u32; 4]) -> u32 {
        self.borders.known.with(|known| {
            if let Some(place) = known.iter().position(|own| *own == colour) {
                return place as u32;
            }
            if known.len() == MOST_BORDERS {
                return 0;
            }
            let place = known.len();
            let bytes = colour.map(u32::to_le_bytes).concat();
            self.borders
                .memory
                .write(place as u64 * BORDER_BYTES, &bytes);
            known.push(colour);
            place as u32
        })
    }

    /// The address of the list of such colours, in units of 256 bytes.
    fn border_address(&self) -> u64 {
        self.borders.memory.address >> 8
    }
}

impl Ring {
    fn new(
        kernel: &Kernel,
        lists: &Arc<Heap>,
        engine_bytes: u32,
        engines: u32,
        generation: Generation,
    ) -> Result<Self, GpuError> {
        let engine_bytes = engine_bytes.max(1).next_multiple_of(RING_ALIGNMENT as u32);
        let access = access::READ | access::WRITE;
        let bytes = u64::from(engine_bytes) * u64::from(engines);
        let bytes = bytes.next_multiple_of(LARGE_PAGE);
        let memory = kernel.allocate(bytes, MemoryPlace::Local, access)?;
        let entries = lists.piece((MOST_PASSED as u64 + 1) * 16, 64);
        let entries = entries.inspect_err(|_| kernel.free(&memory))?;
        let code = formats::four_floats(generation);
        let end = entries::buffer_end(code, [4, 5, 6, 7], true, generation);
        const EACH_LANE_APART: u32 = 2 << 21;
        const IN_SLOTS: u32 = 3 << 30;
        for passed in 0..=MOST_PASSED as u32 {
            let words = [
                memory.address as u32,
                (memory.address >> 32) as u32 | (passed * 16) << 16 | IN_SLOTS,
                engine_bytes,
                end | EACH_LANE_APART,
            ];
            entries.write_words(u64::from(passed) * 16, &words);
        }
        Ok(Self {
            memory,
            engine_bytes,
            entries,
        })
    }
}

impl Drop for AmdDriver {
    fn drop(&mut self) {
        if let Some(ring) = &self.ring {
            self.kernel.free(&ring.memory);
        }
        self.near.free(&self.borders.memory);
    }
}

fn put(words: &[u32], entry: &mut [u8]) {
    for (to, word) in entry.chunks_exact_mut(4).zip(words) {
        to.copy_from_slice(&word.to_le_bytes());
    }
}

impl Driver for AmdDriver {
    fn facts(&self) -> &Facts {
        &self.facts
    }

    fn format_use(&self, format: Format, tiling: Tiling) -> FormatUse {
        let generation = self.generation;
        let has_rows = matches!(tiling, Tiling::Rows | Tiling::Modifier(LINEAR_MODIFIER));
        let mut own = FormatUse::NONE;
        let is_depth = format.is_depth_or_stencil();
        if formats::read_format(format, !format.has_depth(), generation).is_some() {
            own |= FormatUse::SAMPLED | FormatUse::COPY;
            if !format.is_whole() {
                own |= FormatUse::FILTERED;
            }
            if matches!(format.layout().coding, Coding::Plain { .. }) {
                own |= FormatUse::VERTEX | FormatUse::TEXEL_BUFFER;
                if !format.is_srgb() {
                    own |= FormatUse::STORAGE | FormatUse::STORAGE_TEXEL_BUFFER;
                }
                let atomics = [
                    Format::R32Uint,
                    Format::R32Sint,
                    Format::R32Float,
                    Format::R64Uint,
                    Format::R64Sint,
                ];
                if atomics.contains(&format) {
                    own |= FormatUse::STORAGE_ATOMIC;
                }
            }
        }
        if let Some(written) = formats::written_format(format, generation) {
            own |= FormatUse::COLOUR;
            if written.is_blended {
                own |= FormatUse::BLENDED;
            }
        }
        if is_depth {
            if has_rows {
                return FormatUse::NONE;
            }
            if formats::depth_format(format, generation).is_some() {
                own |= FormatUse::DEPTH;
            } else {
                return FormatUse::NONE;
            }
        }
        own
    }

    fn modifiers(&self, format: Format) -> Vec<u64> {
        let is_simple = matches!(format.layout().coding, Coding::Plain { .. });
        match is_simple {
            true => alloc::vec![LINEAR_MODIFIER],
            false => Vec::new(),
        }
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
            _ => self.kernel.free(memory),
        }
    }

    fn export(&self, memory: &Memory) -> Result<File, GpuError> {
        self.kernel.export(memory.handle)
    }

    fn import(&self, file: File, _bytes: u64) -> Result<Memory, GpuError> {
        let memory = self.kernel.import(file)?;
        self.kernel.place(memory, access::READ | access::WRITE)
    }

    fn reserve(&self, bytes: u64) -> Result<u64, GpuError> {
        let bytes = bytes.next_multiple_of(RING_ALIGNMENT);
        let address = self.kernel.reserve(bytes, RING_ALIGNMENT)?;
        let nothing = access::READ | access::WRITE | access::NOTHING;
        self.kernel
            .bind(address, bytes, 0, 0, nothing)
            .inspect_err(|_| self.kernel.release(address, bytes))?;
        Ok(address)
    }

    fn release(&self, address: u64, bytes: u64) {
        let bytes = bytes.next_multiple_of(RING_ALIGNMENT);
        let _ = self.kernel.bind(address, bytes, 0, 0, 0);
        self.kernel.release(address, bytes);
    }

    fn bind(
        &self,
        address: u64,
        bytes: u64,
        memory: Option<(&Memory, u64)>,
    ) -> Result<(), GpuError> {
        let access = access::READ | access::WRITE;
        let bytes = bytes.next_multiple_of(PAGE);
        match memory {
            Some((memory, offset)) => {
                self.kernel
                    .bind(address, bytes, memory.handle, offset, access)
            }
            None => self
                .kernel
                .bind(address, bytes, 0, 0, access | access::NOTHING),
        }
    }

    fn image_layout(&self, image: &ImageDescription) -> Option<ImageLayout> {
        layout::layout_of(image, self.generation)
    }

    fn write_image_entry(&self, view: &ImageView, is_written: bool, entry: &mut [u8]) {
        let words = entries::image_words(view, is_written, self.generation);
        put(&words.unwrap_or_default(), entry);
    }

    fn write_buffer_entry(&self, buffer: &BufferEntry, entry: &mut [u8]) {
        let words = entries::buffer_words(buffer.address, buffer.bytes, self.generation);
        put(&words, entry);
    }

    fn write_texels_entry(&self, view: &BufferView, _is_written: bool, entry: &mut [u8]) {
        let words = entries::texel_words(view, self.generation);
        entry.fill(0);
        put(&words.unwrap_or_default(), entry);
    }

    fn write_sampler_entry(&self, sampler: &Sampler, entry: &mut [u8]) {
        let border = match sampler.border {
            BorderColour::Own(colour) => self.border(colour),
            _ => 0,
        };
        let words = entries::sampler_words(sampler, border, self.generation);
        put(&words, entry);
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
        let is_compute = match queue_kind {
            queue_kind::DRAWING => false,
            queue_kind::COMPUTE => true,
            _ => return Err(GpuError::Unsupported("a queue of this kind")),
        };
        let list = Encoder::new(self, is_compute).encode(commands)?;
        Ok(Box::new(list))
    }

    fn create_queue(&self, queue_kind: u32, priority: u32) -> Result<Queue, GpuError> {
        self.kernel.create_queue(queue_kind, priority).map(Queue)
    }

    fn close_queue(&self, queue: Queue) {
        self.kernel.close(queue.0);
    }

    fn submit(
        &self,
        queue: Queue,
        commands: &[&Native],
        waits: &[Moment],
        signals: &[Moment],
    ) -> Result<(), GpuError> {
        let mut calls = Vec::new();
        for native in commands {
            let list = native
                .downcast_ref::<List>()
                .ok_or(GpuError::Invalid("a list of another driver"))?;
            calls.extend_from_slice(&list.calls);
        }
        self.kernel.submit(queue.0, &calls, waits, signals)
    }

    fn create_timeline(&self, value: u64) -> Result<Timeline, GpuError> {
        self.kernel.create_timeline(value)
    }

    fn close_timeline(&self, timeline: Timeline) {
        self.kernel.close(timeline.0);
    }

    fn read_timeline(&self, timeline: Timeline) -> Result<u64, GpuError> {
        self.kernel.read_timeline(timeline)
    }

    fn signal(&self, moment: Moment) -> Result<(), GpuError> {
        self.kernel.signal(moment)
    }

    fn wait(&self, moments: &[Moment], for_all: bool, deadline: u64) -> Result<(), GpuError> {
        self.kernel.wait(moments, for_all, deadline)
    }

    fn export_timeline(&self, timeline: Timeline) -> Result<File, GpuError> {
        self.kernel.export(timeline.0)
    }

    fn import_timeline(&self, file: File) -> Result<Timeline, GpuError> {
        self.kernel.import_timeline(file)
    }

    fn clocks(&self) -> Result<[u64; 2], GpuError> {
        self.kernel.clocks()
    }

    fn memory_use(&self) -> [u64; 2] {
        self.kernel.memory_use()
    }
}
