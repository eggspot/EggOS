//! What a driver does for the rest of this crate. It sees shaders that only use tables,
//! addresses and push constants, and commands without tessellation, geometry shaders, meshes or
//! copies that change formats: those were written out before.

use crate::bits::bits;
use crate::command::Command;
use crate::format::Format;
use crate::image::{BufferView, ImageDescription, ImageLayout, ImageView, Sampler, Tiling};
use crate::pipeline::RenderState;
use crate::system::{File, SystemError};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::fmt::Debug;
use eggos_shader_compiler::geometry::{Assembly, HeapNeeds};
use eggos_shader_compiler::ir::Shader;

/// What went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuError {
    /// The machine's or the GPU's memory is used up.
    OutOfMemory,
    /// The GPU, or this driver, can't do it.
    Unsupported(&'static str),
    /// The GPU stopped or is gone.
    DeviceLost,
    /// The program asked for what makes no sense.
    Invalid(&'static str),
    TimedOut,
    System(SystemError),
}

impl From<SystemError> for GpuError {
    fn from(error: SystemError) -> Self {
        match error {
            crate::system::NO_MEMORY => Self::OutOfMemory,
            crate::system::TIMED_OUT => Self::TimedOut,
            error => Self::System(error),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    /// A card with memory of its own.
    Discrete,
    Integrated,
    Virtual,
    /// The processor does the work.
    Software,
}

/// Where memory is, and for whom it is fast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryPlace {
    Local,
    /// The GPU's own, reached by the program too.
    LocalMapped,
    /// Written by the program, read by the GPU.
    Upload,
    /// Written by the GPU, read by the program.
    Readback,
    /// Written by the program: descriptor tables. Tables that shaders use lie nowhere else.
    Tables,
}

/// A piece of memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// The driver's name for it.
    pub handle: u32,
    pub place: MemoryPlace,
    pub bytes: u64,
    /// Where the GPU has it.
    pub address: u64,
    /// Where the program has it, or null.
    pub pointer: *mut u8,
}

// SAFETY: it only says where memory is; who uses that says so with `unsafe` on its own.
unsafe impl Send for Memory {}
// SAFETY: as above.
unsafe impl Sync for Memory {}

impl Memory {
    /// Puts `bytes` at `offset`; past the end nothing happens.
    pub fn write(&self, offset: u64, bytes: &[u8]) {
        let end = offset.checked_add(bytes.len() as u64);
        if self.pointer.is_null() || end.is_none_or(|end| end > self.bytes) {
            return;
        }
        // SAFETY: the range is inside the mapping, which lasts until the memory is freed.
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.pointer.add(offset as usize),
                bytes.len(),
            );
        }
    }

    /// Copies what is at `offset` into `bytes`; past the end nothing happens.
    pub fn read(&self, offset: u64, bytes: &mut [u8]) {
        let end = offset.checked_add(bytes.len() as u64);
        if self.pointer.is_null() || end.is_none_or(|end| end > self.bytes) {
            return;
        }
        // SAFETY: as for `write`, the other way.
        unsafe {
            core::ptr::copy_nonoverlapping(
                self.pointer.add(offset as usize),
                bytes.as_mut_ptr(),
                bytes.len(),
            );
        }
    }
}

bits! {
    /// What a GPU can do that not all can.
    Features: u64 {
        /// Shaders with numbers of 64, 16 and 8 bits.
        FLOAT64 = 0;
        INT64 = 1;
        INT16 = 2;
        FLOAT16 = 3;
        INT8 = 4;
        ATOMIC64 = 5;
        FLOAT_ATOMICS = 6;
        /// Primitives are left out by their cull distances by the GPU itself.
        CULL_DISTANCES = 7;
        CONSERVATIVE_RASTER = 8;
        SHADING_RATE = 9;
        ORDERED_FRAGMENTS = 10;
        DEPTH_BOUNDS = 11;
        CUBE_ARRAYS = 12;
        SPARSE = 13;
        VIEWPORT_FROM_VERTEX = 14;
        DUAL_SOURCE_BLEND = 15;
        LOGIC_OPERATIONS = 16;
        FILL_MODES = 17;
        WIDE_LINES = 18;
        SAMPLE_PLACES = 19;
        BC = 20;
        ETC = 21;
        ASTC = 22;
        ASTC_HIGH = 23;
        LEAST_MOST_FILTER = 24;
        PREDICATES = 25;
        BARYCENTRICS = 26;
        SAMPLE_RATE = 27;
        EXTERNAL_MODIFIERS = 28;
        TRIANGLE_FANS = 29;
    }
}

/// The largest a GPU allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub image_side: u32,
    pub image_depth: u32,
    pub image_layers: u32,
    pub buffer_texels: u32,
    /// Which counts of samples colours and depths may have, a bit each.
    pub samples: u32,
    pub viewports: u32,
    pub workgroup_side: [u32; 3],
    pub workgroup_invocations: u32,
    pub dispatch_side: u32,
    pub shared_bytes: u32,
    pub subgroup: [u32; 2],
    pub anisotropy: u32,
    pub vertex_buffers: u32,
    pub attributes: u32,
    pub targets: u32,
}

/// A GPU, or what stands in for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub name: String,
    pub kind: DeviceKind,
    pub vendor: u32,
    pub device: u32,
    /// Changes whenever the machine code for a shader may.
    pub code_version: u32,
    /// Names the GPU among all in the machine.
    pub place: u64,
    pub local_bytes: u64,
    pub mapped_bytes: u64,
    pub shared_bytes: u64,
    /// How many queues of each kind there are, by `eggos_gpu_abi::queue_kind`.
    pub queues: [u32; 5],
    /// The bytes of an entry for an image, and for a sampler, and what their addresses are
    /// multiples of.
    pub image_entry_bytes: u32,
    pub sampler_entry_bytes: u32,
    pub entry_alignment: u32,
    /// The bytes of a query's slot.
    pub query_bytes: u32,
    pub clock_frequency: u64,
    pub clock_bits: u32,
    /// What copies like the bytes of a row, and an image's start, to be multiples of.
    pub row_alignment: u32,
    pub copy_alignment: u32,
    /// Whether the driver copies to, from and between images itself. Where it doesn't, shaders
    /// of ours do.
    pub copies_images: bool,
    pub limits: Limits,
    pub features: Features,
}

bits! {
    /// What images of a format can be used for.
    FormatUse: u16 {
        SAMPLED = 0;
        FILTERED = 1;
        STORAGE = 2;
        STORAGE_ATOMIC = 3;
        COLOUR = 4;
        BLENDED = 5;
        DEPTH = 6;
        VERTEX = 7;
        TEXEL_BUFFER = 8;
        STORAGE_TEXEL_BUFFER = 9;
        COPY = 10;
    }
}

/// A queue of the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Queue(pub u32);

/// A number that grows: work waits for it and makes it grow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Timeline(pub u32);

/// A timeline having reached a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Moment {
    pub timeline: Timeline,
    pub value: u64,
}

/// What a driver keeps of a pipeline or of finished commands; only it looks inside.
pub type Native = Box<dyn Any + Send + Sync>;

/// Machine code that was made before, by what it was made from.
pub trait CodeCache: Sync {
    /// The code for `key`, or what `make` makes of it now.
    fn find(
        &self,
        key: &[u8; 32],
        make: &mut dyn FnMut() -> Result<Vec<u8>, GpuError>,
    ) -> Result<Vec<u8>, GpuError>;
}

/// The shaders of a pipeline as a driver takes them.
#[derive(Debug, Clone, Copy)]
pub struct RenderParts<'a> {
    pub vertex: &'a Shader,
    pub fragment: Option<&'a Shader>,
    pub state: &'a RenderState,
}

/// The bytes of an entry for a buffer in a table.
pub const BUFFER_ENTRY_BYTES: usize = 16;

/// A buffer of bytes as a table names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BufferEntry {
    pub address: u64,
    pub bytes: u32,
    /// The bytes of an element, where the shader counts in elements.
    pub stride: u32,
}

/// A GPU's driver, or the software device.
pub trait Driver: Send + Sync + Debug {
    fn facts(&self) -> &Facts;
    fn format_use(&self, format: Format, tiling: Tiling) -> FormatUse;
    /// The DRM format modifiers that images of a format can have.
    fn modifiers(&self, format: Format) -> Vec<u64>;

    fn allocate(&self, bytes: u64, place: MemoryPlace) -> Result<Memory, GpuError>;
    fn free(&self, memory: &Memory);
    fn export(&self, memory: &Memory) -> Result<File, GpuError>;
    fn import(&self, file: File, bytes: u64) -> Result<Memory, GpuError>;
    /// Addresses without memory, for images and buffers whose pieces come later.
    fn reserve(&self, bytes: u64) -> Result<u64, GpuError>;
    fn release(&self, address: u64, bytes: u64);
    /// Puts memory, or nothing, at a reserved address.
    fn bind(
        &self,
        address: u64,
        bytes: u64,
        memory: Option<(&Memory, u64)>,
    ) -> Result<(), GpuError>;

    /// How an image of this description lies in memory; `None` where there can be none.
    fn image_layout(&self, image: &ImageDescription) -> Option<ImageLayout>;
    /// Writes the entry with which a shader samples, or writes, an image.
    fn write_image_entry(&self, view: &ImageView, is_written: bool, entry: &mut [u8]);
    /// Writes the entry of a buffer of bytes, 16 bytes: an address, a size and a stride, unless the
    /// GPU's shaders want something else.
    fn write_buffer_entry(&self, buffer: &BufferEntry, entry: &mut [u8]) {
        let [low, high] = [buffer.address as u32, (buffer.address >> 32) as u32];
        for (to, word) in entry
            .chunks_exact_mut(4)
            .zip([low, high, buffer.bytes, buffer.stride])
        {
            to.copy_from_slice(&word.to_le_bytes());
        }
    }
    fn write_texels_entry(&self, view: &BufferView, is_written: bool, entry: &mut [u8]);
    fn write_sampler_entry(&self, sampler: &Sampler, entry: &mut [u8]);

    fn load_render_pipeline(
        &self,
        parts: &RenderParts<'_>,
        cache: &dyn CodeCache,
    ) -> Result<Native, GpuError>;
    fn load_compute_pipeline(
        &self,
        shader: &Shader,
        cache: &dyn CodeCache,
    ) -> Result<Native, GpuError>;

    /// Turns commands into the GPU's own, for a queue of a kind of `eggos_gpu_abi::queue_kind`.
    fn encode(&self, queue_kind: u32, commands: &[Command]) -> Result<Native, GpuError>;

    fn create_queue(&self, queue_kind: u32, priority: u32) -> Result<Queue, GpuError>;
    fn close_queue(&self, queue: Queue);
    /// Hands the queue what [`Driver::encode`] made, in order.
    fn submit(
        &self,
        queue: Queue,
        commands: &[&Native],
        waits: &[Moment],
        signals: &[Moment],
    ) -> Result<(), GpuError>;

    fn create_timeline(&self, value: u64) -> Result<Timeline, GpuError>;
    fn close_timeline(&self, timeline: Timeline);
    fn read_timeline(&self, timeline: Timeline) -> Result<u64, GpuError>;
    fn signal(&self, moment: Moment) -> Result<(), GpuError>;
    /// Waits for all of the moments, or for any, until a time of the monotonic clock.
    fn wait(&self, moments: &[Moment], for_all: bool, deadline: u64) -> Result<(), GpuError>;
    fn export_timeline(&self, timeline: Timeline) -> Result<File, GpuError>;
    fn import_timeline(&self, file: File) -> Result<Timeline, GpuError>;

    /// The GPU's clock and the machine's, at the same moment.
    fn clocks(&self) -> Result<[u64; 2], GpuError>;
    /// The bytes of the GPU's own and of the machine's memory in use.
    fn memory_use(&self) -> [u64; 2];
}

/// What happens before the last draw of a pipeline with more than vertices and fragments.
#[derive(Debug)]
pub struct Expansion {
    pub steps: Vec<Arc<ComputePipeline>>,
    pub needs: HeapNeeds,
    /// Whether there is a last draw, and whether it has indices.
    pub draws: bool,
    pub has_indices: bool,
    pub is_mesh: bool,
    pub has_tasks: bool,
    /// How the vertices before the steps are put together, and whether an index starts a new
    /// strip.
    pub assembly: Assembly,
    pub has_restart: bool,
}

/// A pipeline that draws.
#[derive(Debug)]
pub struct RenderPipeline {
    /// What the last draw's own is; none where nothing is drawn.
    pub native: Option<Native>,
    pub state: RenderState,
    pub expansion: Option<Expansion>,
}

#[derive(Debug)]
pub struct ComputePipeline {
    pub native: Native,
    pub workgroup: [u32; 3],
}
