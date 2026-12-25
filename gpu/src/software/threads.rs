//! Threads that share the work of the software device.

use crate::system::{Lock, System};
use alloc::boxed::Box;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// The most threads that help: more only wait for memory.
const MOST_HELPERS: usize = 31;

type Work<'a> = &'a (dyn Fn(usize) + Sync);

/// Work that is being shared: a function to run with each number below `count`.
#[derive(Clone, Copy)]
struct Job {
    work: *const (dyn Fn(usize) + Sync),
    count: usize,
}

// SAFETY: `run` keeps the function, which is `Sync`, alive until every thread is done with it.
unsafe impl Send for Job {}

struct Shared {
    system: Arc<dyn System>,
    job: Lock<Option<Job>>,
    /// Grows with every job, so that threads see a new one.
    round: AtomicU32,
    next: AtomicUsize,
    /// How many helpers haven't finished the job.
    busy: AtomicU32,
    is_over: AtomicBool,
}

/// The threads of a device.
pub(super) struct Threads {
    shared: Arc<Shared>,
    helpers: u32,
    /// Only one job at a time is shared.
    turn: Lock<()>,
}

impl core::fmt::Debug for Threads {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Threads")
            .field("helpers", &self.helpers)
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn take_part(&self, job: Job) {
        loop {
            let number = self.next.fetch_add(1, Ordering::Relaxed);
            if number >= job.count {
                return;
            }
            // SAFETY: the function outlives the job: `run` returns only when no thread is busy.
            let work = unsafe { &*job.work };
            work(number);
        }
    }

    fn help(&self) {
        let mut seen = 0;
        loop {
            let round = self.round.load(Ordering::Acquire);
            if self.is_over.load(Ordering::Acquire) {
                return;
            }
            if round == seen {
                self.system.wait(&self.round, round, None);
                continue;
            }
            seen = round;
            if let Some(job) = self.job.with(|job| *job) {
                self.take_part(job);
            }
            if self.busy.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.system.wake(&self.busy);
            }
        }
    }
}

impl Threads {
    pub(super) fn new(system: Arc<dyn System>) -> Self {
        let shared = Arc::new(Shared {
            job: Lock::new(None),
            round: AtomicU32::new(0),
            next: AtomicUsize::new(0),
            busy: AtomicU32::new(0),
            is_over: AtomicBool::new(false),
            system,
        });
        let wanted = shared
            .system
            .processors()
            .saturating_sub(1)
            .min(MOST_HELPERS);
        let mut helpers = 0;
        for _ in 0..wanted {
            let own = Arc::clone(&shared);
            if shared
                .system
                .start_thread(Box::new(move || own.help()))
                .is_err()
            {
                break;
            }
            helpers += 1;
        }
        Self {
            shared,
            helpers,
            turn: Lock::new(()),
        }
    }

    /// Runs `work` with every number below `count`, on as many threads as there are; it is done
    /// when this returns.
    pub(super) fn run(&self, count: usize, work: Work<'_>) {
        if count < 2 || self.helpers == 0 {
            (0..count).for_each(work);
            return;
        }
        self.turn.with(|()| {
            let shared = &self.shared;
            // SAFETY: only the lifetime changes, and no helper has the job when the borrow ends.
            let work =
                unsafe { core::mem::transmute::<Work<'_>, *const (dyn Fn(usize) + Sync)>(work) };
            let job = Job { work, count };
            shared.job.with(|own| *own = Some(job));
            shared.next.store(0, Ordering::Relaxed);
            shared.busy.store(self.helpers, Ordering::Release);
            shared.round.fetch_add(1, Ordering::AcqRel);
            shared.system.wake(&shared.round);
            shared.take_part(job);
            loop {
                let busy = shared.busy.load(Ordering::Acquire);
                if busy == 0 {
                    break;
                }
                shared.system.wait(&shared.busy, busy, None);
            }
            shared.job.with(|own| *own = None);
        });
    }
}

impl Drop for Threads {
    fn drop(&mut self) {
        self.shared.is_over.store(true, Ordering::Release);
        self.shared.round.fetch_add(1, Ordering::AcqRel);
        self.shared.system.wake(&self.shared.round);
    }
}
