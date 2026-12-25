//! Timelines: numbers that only grow, which programs and GPUs wait for.

use crate::linux::Errno;
use crate::linux::futex::{self, Key};
use alloc::sync::Arc;
use core::sync::atomic::Ordering;
use eggos_hal::Platform;
use eggos_hal::atomic::AtomicU64;

/// What everyone who waits for a timeline sleeps on: there are few of them, and each looks
/// again.
const REACHED: Key = Key::new(0, 8, false);

#[derive(Debug)]
pub struct Timeline {
    value: AtomicU64,
    /// Names it among files.
    number: u64,
}

static NEXT_NUMBER: AtomicU64 = AtomicU64::new(1);

impl Timeline {
    pub fn new(value: u64) -> Arc<Self> {
        Arc::new(Self {
            value: AtomicU64::new(value),
            number: NEXT_NUMBER.fetch_add(1, Ordering::Relaxed),
        })
    }

    pub fn value(&self) -> u64 {
        self.value.load(Ordering::SeqCst)
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    /// Makes it reach `value`, unless it is further already.
    pub fn reach<P: Platform>(&self, value: u64) {
        self.value.fetch_max(value, Ordering::SeqCst);
        futex::wake::<P>(REACHED, u32::MAX, u32::MAX);
    }

    /// The same where nobody can be woken now: who waits sees it when it looks again.
    pub(super) fn reach_quietly(&self, value: u64) {
        self.value.fetch_max(value, Ordering::SeqCst);
    }
}

/// How long a sleep lasts before the timelines are looked at again: some reach their numbers
/// quietly, when a program ends.
const LOOK_AGAIN_MILLISECONDS: u64 = 500;

/// Where a timeline has to be.
#[derive(Debug, Clone)]
pub struct Moment {
    pub timeline: Arc<Timeline>,
    pub value: u64,
}

impl Moment {
    pub fn is_reached(&self) -> bool {
        self.timeline.value() >= self.value
    }
}

/// Sleeps until all of `moments` are reached, or any, or the clock is at `deadline` in ticks;
/// the first that is reached.
///
/// # Errors
/// `ETIMEDOUT` at the deadline.
pub fn wait<P: Platform>(moments: &[Moment], for_all: bool, deadline: u64) -> Result<usize, Errno> {
    let look = || {
        let first = moments.iter().position(Moment::is_reached);
        let is_done = match for_all {
            true => moments.iter().all(Moment::is_reached),
            false => first.is_some(),
        };
        is_done.then(|| first.unwrap_or(0))
    };
    loop {
        if let Some(first) = look() {
            return Ok(first);
        }
        if P::clock_ticks() >= deadline {
            return Err(Errno::ETIMEDOUT);
        }
        let more =
            eggos_hal::time::mul_div_ceil(LOOK_AGAIN_MILLISECONDS, P::clock_frequency(), 1000);
        let end = P::clock_ticks().saturating_add(more).min(deadline);
        let _ = futex::wait::<P>(REACHED, u32::MAX, end, || match look() {
            Some(_) => Err(Errno::EAGAIN),
            None => Ok(()),
        });
    }
}
