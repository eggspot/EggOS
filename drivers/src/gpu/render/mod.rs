//! Drivers that have a GPU work for programs: what each does for the kernel's `/dev/gpu`, whose
//! calls are in `eggos-gpu-abi`. The kernel keeps memory, waits and timelines; a driver keeps the
//! GPU's page tables, queues and power, and says when work is done.

pub mod amd;
pub mod intel;
pub mod nvidia;
pub mod radix;

use alloc::vec::Vec;
use eggos_gpu_abi::{Commands, Info};

/// Why a driver couldn't do something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderError {
    /// No memory for page tables or a queue.
    OutOfMemory,
    /// The GPU can't, or the program asked for what makes no sense.
    Invalid,
    /// The GPU has no room for more right now: the kernel asks again later.
    Busy,
    /// The GPU doesn't answer.
    Lost,
}

/// A run of memory that lies together: the machine's by its physical address, or the GPU's own
/// by its place there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub start: u64,
    pub bytes: u64,
    pub is_local: bool,
}

/// Memory of the machine that a driver uses itself, all zeros when it gets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub physical: u64,
    /// Where the processor reaches it.
    pub pointer: *mut u8,
    pub bytes: u64,
}

// SAFETY: it only names memory; the driver that owns the page is the one that uses it.
unsafe impl Send for Page {}

impl Page {
    /// The words of 64 bits in it.
    pub fn read(&self, place: usize) -> u64 {
        assert!((place as u64 + 1) * 8 <= self.bytes);
        // SAFETY: the word is inside the page, which its owner keeps; the GPU may write it.
        unsafe { self.pointer.cast::<u64>().add(place).read_volatile() }
    }

    pub fn write(&self, place: usize, word: u64) {
        assert!((place as u64 + 1) * 8 <= self.bytes);
        // SAFETY: as for `read`.
        unsafe { self.pointer.cast::<u64>().add(place).write_volatile(word) };
    }

    pub fn read32(&self, place: usize) -> u32 {
        assert!((place as u64 + 1) * 4 <= self.bytes);
        // SAFETY: as for `read`.
        unsafe { self.pointer.cast::<u32>().add(place).read_volatile() }
    }

    pub fn write32(&self, place: usize, word: u32) {
        assert!((place as u64 + 1) * 4 <= self.bytes);
        // SAFETY: as for `read`.
        unsafe { self.pointer.cast::<u32>().add(place).write_volatile(word) };
    }

    /// Copies `bytes` to byte `at`.
    pub fn copy_from(&self, at: usize, bytes: &[u8]) {
        assert!((at + bytes.len()) as u64 <= self.bytes);
        // SAFETY: as for `read`, for all of the range.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.pointer.add(at), bytes.len())
        };
    }
}

/// Lets time pass, for polls.
pub trait Pause: Send {
    fn microseconds(&mut self, count: u32);
}

/// Where a driver gets memory of the machine for itself.
pub trait Pages {
    /// At least `bytes` bytes that lie together at a multiple of their number, a power of two.
    fn take(&mut self, bytes: u64) -> Option<Page>;
    /// Gives a page back that the GPU doesn't use any more.
    fn give_back(&mut self, page: Page);
    /// Has what the processor wrote reach a GPU that doesn't look into its caches.
    fn write_back(&mut self, _page: &Page) {}
}

/// The GPU's own memory as far as programs may have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalMemory {
    /// The first byte programs may have, after what the firmware and the screens use, and the
    /// end.
    pub start: u64,
    pub end: u64,
    /// Where the processor reaches byte zero, and how many bytes it reaches from there.
    pub mapped_at: u64,
    pub mapped_bytes: u64,
}

/// An access that the GPU couldn't do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    /// The address space, or none where the GPU doesn't say.
    pub space: Option<u32>,
    pub address: u64,
}

/// What a driver found when it looked at the GPU.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Findings {
    pub faults: Vec<Fault>,
    /// Queues whose work the GPU stopped by itself.
    pub stopped: Vec<u32>,
}

/// A GPU that works for programs. The kernel calls it from one thread at a time.
pub trait RenderDriver: Send {
    fn info(&self) -> &Info;
    /// Its own memory, if it has some.
    fn local_memory(&self) -> Option<LocalMemory>;
    /// Whether it sees what is in the processor's caches.
    fn snoops(&self) -> bool;

    fn create_space(&mut self, pages: &mut dyn Pages) -> Result<u32, RenderError>;
    /// Takes an address space away; none of its queues is left.
    fn close_space(&mut self, space: u32, pages: &mut dyn Pages);
    /// Maps `pieces` one after another from `address` on, with bits of
    /// [`eggos_gpu_abi::access`]. What was there is replaced.
    fn bind(
        &mut self,
        space: u32,
        address: u64,
        pieces: &[Piece],
        access: u32,
        pages: &mut dyn Pages,
    ) -> Result<(), RenderError>;
    /// Takes mappings away, and returns when the GPU can't use them any more.
    fn unbind(&mut self, space: u32, address: u64, bytes: u64, pages: &mut dyn Pages);

    /// Makes a queue of a kind of [`eggos_gpu_abi::queue_kind`].
    fn create_queue(
        &mut self,
        space: u32,
        kind: u32,
        priority: u32,
        pages: &mut dyn Pages,
    ) -> Result<u32, RenderError>;
    /// Takes a queue away, whatever it still runs.
    fn close_queue(&mut self, queue: u32, pages: &mut dyn Pages);
    /// Starts commands after those before them; there may be none, and that is done in its turn.
    fn submit(&mut self, queue: u32, commands: &[Commands]) -> Result<(), RenderError>;
    /// How many submissions of the queue are done since it was made.
    fn completed(&mut self, queue: u32) -> u64;

    /// Whether the GPU works on the queue's oldest submission, rather than on others' before it.
    fn has_started(&mut self, _queue: u32) -> bool {
        true
    }

    /// Looks at what the GPU's interrupts said.
    fn look(&mut self) -> Findings;
    /// Starts the GPU again, or one queue, after `queue` hung. All of the queue's work counts as
    /// done.
    fn recover(&mut self, queue: u32) -> Result<(), RenderError>;
    /// Fills a range of its own memory with zeros; whether it could.
    fn clear_local(&mut self, start: u64, bytes: u64) -> bool;
    /// The GPU's clock.
    fn clock(&mut self) -> u64;
    /// Says that nothing is left to do, or that something is: it may save power in between.
    fn set_busy(&mut self, is_busy: bool);
    /// Stops for the machine's sleep, and goes on afterwards.
    fn suspend(&mut self);
    fn resume(&mut self) -> Result<(), RenderError>;
}
