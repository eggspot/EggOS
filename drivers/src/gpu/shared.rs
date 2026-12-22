//! A value two parts of a display driver use in turn, such as the mailbox of a display
//! microcontroller that the screen shown and the outputs beside it both send commands through.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

/// A value reached by one user at a time; the others spin until it is free.
#[derive(Debug, Default)]
pub struct Shared<T> {
    taken: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `with` hands the value to one caller at a time, so sharing it only moves its use.
unsafe impl<T: Send> Sync for Shared<T> {}

struct Release<'a>(&'a AtomicBool);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl<T> Shared<T> {
    pub const fn new(value: T) -> Self {
        Self {
            taken: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Calls `use_it` with the value, once no one else uses it. It must not call `with` again.
    pub fn with<U>(&self, use_it: impl FnOnce(&mut T) -> U) -> U {
        while self
            .taken
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let _release = Release(&self.taken);
        // SAFETY: `taken` was free and is ours until `_release` drops, after the last use.
        use_it(unsafe { &mut *self.value.get() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_free_again_after_each_use() {
        let shared = Shared::new(1);
        shared.with(|value| *value += 1);
        assert_eq!(shared.with(|value| *value), 2);
    }
}
