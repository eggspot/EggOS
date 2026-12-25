//! What this crate needs of the program it is in, which may be a Linux library, the Windows layer
//! or a test: files, memory, threads and time.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

/// Linux's number for what went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemError(pub i32);

pub const NO_MEMORY: SystemError = SystemError(12);
pub const NOT_THERE: SystemError = SystemError(2);
pub const TIMED_OUT: SystemError = SystemError(110);

/// An open file; it is closed with [`System::close`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct File(pub i32);

/// The program around this crate.
pub trait System: Send + Sync {
    fn open(&self, path: &str) -> Result<File, SystemError>;
    fn close(&self, file: File);
    /// Makes a call of a device with the structure at `argument`.
    ///
    /// # Safety
    /// `argument` points to the structure that `call` names, which the call may write.
    unsafe fn control(&self, file: File, call: u32, argument: *mut u8) -> Result<(), SystemError>;
    /// Maps `bytes` bytes of `file` from `offset` on, to read and write.
    fn map(&self, file: File, offset: u64, bytes: usize) -> Result<*mut u8, SystemError>;
    /// Takes a mapping away.
    ///
    /// # Safety
    /// It is one that [`System::map`] gave, whole, and nothing uses it any more.
    unsafe fn unmap(&self, start: *mut u8, bytes: usize);
    /// The names of the files in a directory.
    fn names(&self, directory: &str) -> Vec<String>;
    /// All of a small file.
    fn read_file(&self, path: &str) -> Result<Vec<u8>, SystemError>;
    /// Writes a file so that others see all of it or none.
    fn write_file(&self, path: &str, bytes: &[u8]) -> Result<(), SystemError>;
    fn remove_file(&self, path: &str);
    /// Where files that can be made again are kept, or none.
    fn cache_directory(&self) -> Option<String>;
    /// Nanoseconds of the monotonic clock.
    fn now(&self) -> u64;
    /// Sleeps while the word is `expected`, until it is woken or `deadline`, in nanoseconds of
    /// the monotonic clock.
    fn wait(&self, word: &AtomicU32, expected: u32, deadline: Option<u64>);
    /// Wakes all that sleep on the word.
    fn wake(&self, word: &AtomicU32);
    /// Runs `work` on a thread of its own.
    fn start_thread(&self, work: Box<dyn FnOnce() + Send>) -> Result<(), SystemError>;
    /// How many threads run side by side.
    fn processors(&self) -> usize;
}

/// A lock for what is held only briefly.
#[derive(Debug, Default)]
pub struct Lock<T> {
    /// [`FREE`] or [`HELD`].
    state: AtomicU32,
    value: core::cell::UnsafeCell<T>,
}

// SAFETY: only the holder of the lock reaches the value.
unsafe impl<T: Send> Send for Lock<T> {}
// SAFETY: only the holder of the lock reaches the value.
unsafe impl<T: Send> Sync for Lock<T> {}

const FREE: u32 = 0;
const HELD: u32 = 1;
const SPINS_BEFORE_SLEEP: u32 = 200;

impl<T> Lock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            state: AtomicU32::new(FREE),
            value: core::cell::UnsafeCell::new(value),
        }
    }

    /// Runs `body` with the value, alone.
    pub fn with<R>(&self, body: impl FnOnce(&mut T) -> R) -> R {
        self.hold();
        let held = Held(&self.state);
        // SAFETY: the state says that this thread alone has the value until `held` is dropped.
        let result = body(unsafe { &mut *self.value.get() });
        drop(held);
        result
    }

    /// Takes the lock without a word about how long.
    pub(crate) fn hold(&self) {
        let mut spins = 0u32;
        while self
            .state
            .compare_exchange_weak(FREE, HELD, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spins = spins.saturating_add(1);
            if spins > SPINS_BEFORE_SLEEP {
                give_way();
            }
            core::hint::spin_loop();
        }
    }

    /// Lets go of it again.
    ///
    /// # Safety
    /// This thread took it with [`Lock::hold`].
    pub(crate) unsafe fn let_go(&self) {
        self.state.store(FREE, Ordering::Release);
    }

    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }
}

struct Held<'a>(&'a AtomicU32);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.store(FREE, Ordering::Release);
    }
}

static YIELD: core::sync::atomic::AtomicPtr<()> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// Says how a thread lets others run while it waits for a lock.
pub fn set_yield(yields: fn()) {
    YIELD.store(yields as *mut (), Ordering::Release);
}

fn give_way() {
    let yields = YIELD.load(Ordering::Acquire);
    if !yields.is_null() {
        // SAFETY: only `set_yield` stores here, a function of this type.
        let yields: fn() = unsafe { core::mem::transmute(yields) };
        yields();
    }
}
