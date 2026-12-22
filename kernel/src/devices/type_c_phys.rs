//! The registers a Snapdragon's combined USB3 and DisplayPort PHYs share between the USB and the
//! display driver (#231, #239): which of the two has the lanes and which is held in reset. Each
//! driver changes some bits of them, so it does that with the others kept out.

use crate::sync::SpinLock;

static SHARED_REGISTERS: SpinLock<()> = SpinLock::new(());

/// Runs `work`, a few register accesses, while no other driver changes the shared registers.
pub fn hold_while(work: &mut dyn FnMut()) {
    let _held = SHARED_REGISTERS.lock();
    work();
}
