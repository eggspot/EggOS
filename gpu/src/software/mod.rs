//! A GPU made of the processor's threads, for machines without one that draws in 3D, and for
//! tests. Its addresses are the program's own, its machine code is the shader itself, run by the
//! shader compiler's evaluator, and every queue is a thread.

mod entries;
mod fragments;
mod host;
mod run;
#[cfg(test)]
mod tests;
mod texture;
mod threads;
mod vertices;

use crate::command::Command;
use crate::driver::{
    CodeCache, DeviceKind, Driver, Facts, Features, FormatUse, GpuError, Limits, Memory,
    MemoryPlace, Moment, Native, Queue, RenderParts, Timeline,
};
use crate::format::{Coding, Format};
use crate::image::{
    BufferView, ImageDescription, ImageLayout, ImageUse, ImageView, LINEAR_MODIFIER, Sampler,
    Tiling,
};
use crate::kernel::Kernel;
use crate::system::{File, Lock, System};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::alloc::Layout;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use eggos_shader_compiler::ir::Shader;
use entries::{ENTRY_BYTES, Entries, View};
use run::{Counters, Executor, QUERY_BYTES, SoftwareCompute, SoftwareRender};
use threads::Threads;
use vertices::Varyings;

const PAGE: usize = 4096;
const ROW_ALIGNMENT: u32 = 16;
const IMAGE_ALIGNMENT: u64 = 256;
/// The vendor and device under which programs see it.
const VENDOR: u32 = 0x1_0005;
const DEVICE: u32 = 0;
const CODE_VERSION: u32 = 1;
const GIGABYTE: u64 = 1 << 30;

/// Timelines of this process alone, where the kernel has none.
#[derive(Debug, Default)]
struct OwnTimelines {
    values: Lock<BTreeMap<u32, Arc<AtomicU64>>>,
    next: AtomicU32,
    /// Grows whenever one of them does.
    changes: AtomicU32,
}

/// Work for a queue's thread.
struct Job {
    lists: Vec<Arc<[Command]>>,
    waits: Vec<Moment>,
    signals: Vec<Moment>,
}

struct QueueThread {
    jobs: Lock<VecDeque<Job>>,
    /// Grows with every job, and when the queue closes.
    round: AtomicU32,
    is_over: AtomicBool,
}

/// The driver.
pub struct SoftwareDriver {
    system: Arc<dyn System>,
    /// The kernel's device without a GPU, for memory and timelines that are shared.
    kernel: Option<Kernel>,
    facts: Facts,
    entries: Entries,
    threads: Threads,
    atomics: Lock<()>,
    timelines: OwnTimelines,
    queues: Lock<BTreeMap<u32, Arc<QueueThread>>>,
    next_queue: AtomicU32,
    /// Itself, for the threads of queues.
    own: Weak<SoftwareDriver>,
}

impl core::fmt::Debug for SoftwareDriver {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SoftwareDriver")
            .field("threads", &self.threads)
            .finish_non_exhaustive()
    }
}

fn facts(copies_images: bool) -> Facts {
    Facts {
        name: String::from("EggOS software"),
        kind: DeviceKind::Software,
        vendor: VENDOR,
        device: DEVICE,
        code_version: CODE_VERSION,
        place: 0,
        local_bytes: 2 * GIGABYTE,
        mapped_bytes: 2 * GIGABYTE,
        shared_bytes: 2 * GIGABYTE,
        queues: [1, 1, 1, 0, 0],
        image_entry_bytes: ENTRY_BYTES,
        sampler_entry_bytes: ENTRY_BYTES,
        entry_alignment: ENTRY_BYTES,
        query_bytes: QUERY_BYTES,
        clock_frequency: 1_000_000_000,
        clock_bits: 64,
        row_alignment: 1,
        copy_alignment: 4,
        copies_images,
        limits: Limits {
            image_side: 16384,
            image_depth: 2048,
            image_layers: 2048,
            buffer_texels: 1 << 27,
            samples: 0b1_1111,
            viewports: 16,
            workgroup_side: [1024; 3],
            workgroup_invocations: 1024,
            dispatch_side: 65535,
            shared_bytes: 32768,
            subgroup: [4, 64],
            anisotropy: 16,
            vertex_buffers: 32,
            attributes: 32,
            targets: 8,
        },
        features: Features::FLOAT64
            | Features::INT64
            | Features::INT16
            | Features::FLOAT16
            | Features::INT8
            | Features::ATOMIC64
            | Features::FLOAT_ATOMICS
            | Features::DEPTH_BOUNDS
            | Features::CUBE_ARRAYS
            | Features::VIEWPORT_FROM_VERTEX
            | Features::DUAL_SOURCE_BLEND
            | Features::LOGIC_OPERATIONS
            | Features::FILL_MODES
            | Features::WIDE_LINES
            | Features::SAMPLE_PLACES
            | Features::BC
            | Features::ETC
            | Features::ASTC
            | Features::ASTC_HIGH
            | Features::LEAST_MOST_FILTER
            | Features::PREDICATES
            | Features::BARYCENTRICS
            | Features::SAMPLE_RATE
            | Features::TRIANGLE_FANS,
    }
}

impl SoftwareDriver {
    /// The driver, which shares memory and timelines with other programs where the kernel can.
    pub fn new(system: Arc<dyn System>) -> Arc<Self> {
        Self::with(system, true)
    }

    /// The same, but copies between images go through shaders, as on GPUs whose drivers can't.
    #[cfg(test)]
    fn with_shader_copies(system: Arc<dyn System>) -> Arc<Self> {
        Self::with(system, false)
    }

    fn with(system: Arc<dyn System>, copies_images: bool) -> Arc<Self> {
        Arc::new_cyclic(|own| Self {
            kernel: Kernel::open(Arc::clone(&system), eggos_gpu_abi::NO_GPU).ok(),
            facts: facts(copies_images),
            entries: Entries::new(),
            threads: Threads::new(Arc::clone(&system)),
            atomics: Lock::new(()),
            timelines: OwnTimelines::default(),
            queues: Lock::new(BTreeMap::new()),
            next_queue: AtomicU32::new(1),
            own: own.clone(),
            system,
        })
    }

    fn own_layout(bytes: u64) -> Option<Layout> {
        Layout::from_size_align(bytes as usize, PAGE).ok()
    }

    fn timeline(&self, timeline: Timeline) -> Option<Arc<AtomicU64>> {
        self.timelines
            .values
            .with(|values| values.get(&timeline.0).cloned())
    }

    fn reached(&self, moment: &Moment) -> bool {
        self.timeline(moment.timeline)
            .is_none_or(|own| own.load(Ordering::Acquire) >= moment.value)
    }

    /// Runs a queue's jobs one after another until it closes.
    fn serve(self: &Arc<Self>, queue: &QueueThread) {
        let counters = Counters::default();
        let mut executor = Executor::new(self, &counters);
        loop {
            let round = queue.round.load(Ordering::Acquire);
            let Some(job) = queue.jobs.with(VecDeque::pop_front) else {
                if queue.is_over.load(Ordering::Acquire) {
                    return;
                }
                self.system.wait(&queue.round, round, None);
                continue;
            };
            if !job.waits.is_empty() {
                let _ = self.wait(&job.waits, true, u64::MAX);
            }
            for list in &job.lists {
                executor.run(list);
            }
            for &moment in &job.signals {
                let _ = self.signal(moment);
            }
        }
    }
}

impl Driver for SoftwareDriver {
    fn facts(&self) -> &Facts {
        &self.facts
    }

    fn format_use(&self, format: Format, _tiling: Tiling) -> FormatUse {
        let mut own = FormatUse::SAMPLED | FormatUse::COPY;
        if !format.is_whole() {
            own |= FormatUse::FILTERED;
        }
        match format.layout().coding {
            Coding::Plain { .. } => {
                own |= FormatUse::STORAGE
                    | FormatUse::COLOUR
                    | FormatUse::VERTEX
                    | FormatUse::TEXEL_BUFFER
                    | FormatUse::STORAGE_TEXEL_BUFFER;
                if !format.is_whole() {
                    own |= FormatUse::BLENDED;
                }
                if matches!(format, Format::R32Uint | Format::R32Sint | Format::R32Float) {
                    own |= FormatUse::STORAGE_ATOMIC;
                }
            }
            Coding::DepthStencil { .. } => own |= FormatUse::DEPTH,
            Coding::SharedExponent | Coding::Blocks(_) => {}
        }
        own
    }

    fn modifiers(&self, _format: Format) -> Vec<u64> {
        alloc::vec![LINEAR_MODIFIER]
    }

    fn allocate(&self, bytes: u64, place: MemoryPlace) -> Result<Memory, GpuError> {
        if let Some(kernel) = &self.kernel {
            let mut memory = kernel.create_memory(bytes, place)?;
            memory.address = memory.pointer as u64;
            return Ok(memory);
        }
        let bytes = bytes.max(1).next_multiple_of(PAGE as u64);
        let layout = Self::own_layout(bytes).ok_or(GpuError::OutOfMemory)?;
        // SAFETY: the layout has more than no bytes.
        let pointer = unsafe { alloc::alloc::alloc_zeroed(layout) };
        if pointer.is_null() {
            return Err(GpuError::OutOfMemory);
        }
        Ok(Memory {
            handle: 0,
            place,
            bytes,
            address: pointer as u64,
            pointer,
        })
    }

    fn free(&self, memory: &Memory) {
        if let Some(kernel) = &self.kernel {
            kernel.free(&Memory {
                address: 0,
                ..*memory
            });
            return;
        }
        if let Some(layout) = Self::own_layout(memory.bytes) {
            // SAFETY: `allocate` made it with the same layout, and nobody uses it any more.
            unsafe { alloc::alloc::dealloc(memory.pointer, layout) };
        }
    }

    fn export(&self, memory: &Memory) -> Result<File, GpuError> {
        match &self.kernel {
            Some(kernel) => kernel.export(memory.handle),
            None => Err(GpuError::Unsupported("memory shared without the kernel")),
        }
    }

    fn import(&self, file: File, _bytes: u64) -> Result<Memory, GpuError> {
        let kernel = self
            .kernel
            .as_ref()
            .ok_or(GpuError::Unsupported("memory shared without the kernel"))?;
        let mut memory = kernel.import(file)?;
        memory.address = memory.pointer as u64;
        Ok(memory)
    }

    fn reserve(&self, _bytes: u64) -> Result<u64, GpuError> {
        Err(GpuError::Unsupported("memory in pieces"))
    }

    fn release(&self, _address: u64, _bytes: u64) {}

    fn bind(
        &self,
        _address: u64,
        _bytes: u64,
        _memory: Option<(&Memory, u64)>,
    ) -> Result<(), GpuError> {
        Err(GpuError::Unsupported("memory in pieces"))
    }

    fn image_layout(&self, image: &ImageDescription) -> Option<ImageLayout> {
        let is_known = matches!(image.tiling, Tiling::Best | Tiling::Rows)
            || image.tiling == Tiling::Modifier(LINEAR_MODIFIER);
        let is_possible = is_known && !image.uses.has(ImageUse::SPARSE);
        is_possible.then(|| ImageLayout::rows(image, ROW_ALIGNMENT, IMAGE_ALIGNMENT))
    }

    fn write_image_entry(&self, view: &ImageView, _is_written: bool, entry: &mut [u8]) {
        self.entries.write_view(View::Image(*view), entry);
    }

    fn write_texels_entry(&self, view: &BufferView, _is_written: bool, entry: &mut [u8]) {
        self.entries.write_view(View::Texels(*view), entry);
    }

    fn write_sampler_entry(&self, sampler: &Sampler, entry: &mut [u8]) {
        self.entries.write_sampler(*sampler, entry);
    }

    fn load_render_pipeline(
        &self,
        parts: &RenderParts<'_>,
        _cache: &dyn CodeCache,
    ) -> Result<Native, GpuError> {
        Ok(Box::new(SoftwareRender {
            varyings: Varyings::of(parts.vertex),
            vertex: parts.vertex.clone(),
            fragment: parts.fragment.cloned(),
        }))
    }

    fn load_compute_pipeline(
        &self,
        shader: &Shader,
        _cache: &dyn CodeCache,
    ) -> Result<Native, GpuError> {
        Ok(Box::new(SoftwareCompute {
            shader: shader.clone(),
        }))
    }

    fn encode(&self, _queue_kind: u32, commands: &[Command]) -> Result<Native, GpuError> {
        let list: Arc<[Command]> = commands.into();
        Ok(Box::new(list))
    }

    fn create_queue(&self, _queue_kind: u32, _priority: u32) -> Result<Queue, GpuError> {
        let queue = Arc::new(QueueThread {
            jobs: Lock::new(VecDeque::new()),
            round: AtomicU32::new(0),
            is_over: AtomicBool::new(false),
        });
        let number = self.next_queue.fetch_add(1, Ordering::Relaxed);
        self.queues
            .with(|queues| queues.insert(number, Arc::clone(&queue)));
        let own = self.own.clone();
        self.system.start_thread(Box::new(move || {
            if let Some(driver) = own.upgrade() {
                driver.serve(&queue);
            }
        }))?;
        Ok(Queue(number))
    }

    fn close_queue(&self, queue: Queue) {
        if let Some(own) = self.queues.with(|queues| queues.remove(&queue.0)) {
            own.is_over.store(true, Ordering::Release);
            own.round.fetch_add(1, Ordering::AcqRel);
            self.system.wake(&own.round);
        }
    }

    fn submit(
        &self,
        queue: Queue,
        commands: &[&Native],
        waits: &[Moment],
        signals: &[Moment],
    ) -> Result<(), GpuError> {
        let own = self
            .queues
            .with(|queues| queues.get(&queue.0).cloned())
            .ok_or(GpuError::Invalid("a queue that is closed"))?;
        let lists = commands
            .iter()
            .filter_map(|native| native.downcast_ref::<Arc<[Command]>>())
            .cloned()
            .collect();
        own.jobs.with(|jobs| {
            jobs.push_back(Job {
                lists,
                waits: waits.to_vec(),
                signals: signals.to_vec(),
            });
        });
        own.round.fetch_add(1, Ordering::AcqRel);
        self.system.wake(&own.round);
        Ok(())
    }

    fn create_timeline(&self, value: u64) -> Result<Timeline, GpuError> {
        if let Some(kernel) = &self.kernel {
            return kernel.create_timeline(value);
        }
        let number = self.timelines.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.timelines
            .values
            .with(|values| values.insert(number, Arc::new(AtomicU64::new(value))));
        Ok(Timeline(number))
    }

    fn close_timeline(&self, timeline: Timeline) {
        match &self.kernel {
            Some(kernel) => kernel.close(timeline.0),
            None => {
                self.timelines
                    .values
                    .with(|values| values.remove(&timeline.0));
            }
        }
    }

    fn read_timeline(&self, timeline: Timeline) -> Result<u64, GpuError> {
        match &self.kernel {
            Some(kernel) => kernel.read_timeline(timeline),
            None => self
                .timeline(timeline)
                .map(|own| own.load(Ordering::Acquire))
                .ok_or(GpuError::Invalid("a timeline that is closed")),
        }
    }

    fn signal(&self, moment: Moment) -> Result<(), GpuError> {
        if let Some(kernel) = &self.kernel {
            return kernel.signal(moment);
        }
        let own = self
            .timeline(moment.timeline)
            .ok_or(GpuError::Invalid("a timeline that is closed"))?;
        own.fetch_max(moment.value, Ordering::AcqRel);
        self.timelines.changes.fetch_add(1, Ordering::AcqRel);
        self.system.wake(&self.timelines.changes);
        Ok(())
    }

    fn wait(&self, moments: &[Moment], for_all: bool, deadline: u64) -> Result<(), GpuError> {
        if let Some(kernel) = &self.kernel {
            return kernel.wait(moments, for_all, deadline);
        }
        loop {
            let changes = self.timelines.changes.load(Ordering::Acquire);
            let is_done = match for_all {
                true => moments.iter().all(|moment| self.reached(moment)),
                false => moments.iter().any(|moment| self.reached(moment)),
            };
            if is_done {
                return Ok(());
            }
            if self.system.now() >= deadline {
                return Err(GpuError::TimedOut);
            }
            let deadline = (deadline != u64::MAX).then_some(deadline);
            self.system.wait(&self.timelines.changes, changes, deadline);
        }
    }

    fn export_timeline(&self, timeline: Timeline) -> Result<File, GpuError> {
        match &self.kernel {
            Some(kernel) => kernel.export(timeline.0),
            None => Err(GpuError::Unsupported("timelines shared without the kernel")),
        }
    }

    fn import_timeline(&self, file: File) -> Result<Timeline, GpuError> {
        match &self.kernel {
            Some(kernel) => kernel.import_timeline(file),
            None => Err(GpuError::Unsupported("timelines shared without the kernel")),
        }
    }

    fn clocks(&self) -> Result<[u64; 2], GpuError> {
        let now = self.system.now();
        Ok([now; 2])
    }

    fn memory_use(&self) -> [u64; 2] {
        match &self.kernel {
            Some(kernel) => kernel.memory_use(),
            None => [0; 2],
        }
    }
}
