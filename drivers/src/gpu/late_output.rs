//! A display output lit after boot, as the kernel's and the module's hot-plug glue drive it
//! (#236): whether a sink is there, the mode it prefers, lighting it on a pipe of its own beside
//! the screen already shown, and turning it off again. The engine a lit output hands back only
//! flips that pipe, so the glue can keep it apart from the output that looks for the sink.

use crate::edid::Timing;
use alloc::boxed::Box;

/// How long lighting an output may take when it does not say otherwise, in milliseconds.
pub const LIGHT_MS: u64 = 500;

/// The pipe a lit output shows its frames through.
pub trait LateEngine: Send {
    /// Shows the frame at `address` from the next frame on.
    fn flip(&mut self, address: u64);
    /// Whether the pipe shows what the last flip named.
    fn flipped(&mut self) -> bool;
}

/// An output with a pipe of its own that can be lit and turned off while the machine runs.
/// `keep_waiting` says whether to go on polling, `pause` waits the microseconds it is given.
pub trait LateOutput: Send {
    /// Whether a sink is connected now.
    fn sink_present(&mut self) -> bool;
    /// The mode the connected sink prefers, when it answers and the pipe reaches it.
    fn preferred_timing(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<Timing>;
    /// Shows the frame at the address, rows the given bytes apart, at `timing`.
    fn light(
        &mut self,
        timing: &Timing,
        frame: (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Box<dyn LateEngine>, &'static str>;
    /// Turns the pipe off, its engine gone.
    fn darken(&mut self);
    /// How long [`Self::light`] may take, in milliseconds.
    fn light_ms(&self) -> u64 {
        LIGHT_MS
    }
    /// Whether the pipe reads frames only from the first 4 GiB.
    fn below_4_gib(&self) -> bool {
        true
    }
}
