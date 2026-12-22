//! A display output lit after boot, as the kernel's and the module's hot-plug glue drive it
//! (#236): whether a sink is there, the mode it prefers, lighting it on a pipe of its own beside
//! the screen already shown, and turning it off again. The engine a lit output hands back only
//! flips that pipe, so the glue can keep it apart from the output that looks for the sink.

use crate::edid::Timing;
use alloc::boxed::Box;

/// How long lighting an output may take when it does not say otherwise, in milliseconds.
pub const LIGHT_MS: u64 = 500;

/// Full HD at 60 Hz (CTA-861's format 16), for a sink whose preferred mode is out of reach.
pub const FULL_HD_60: Timing = Timing {
    clock_khz: 148_500,
    width: 1920,
    height: 1080,
    horizontal_blank: 280,
    vertical_blank: 45,
    horizontal_sync_offset: 88,
    horizontal_sync_width: 44,
    vertical_sync_offset: 4,
    vertical_sync_width: 5,
    horizontal_sync_positive: true,
    vertical_sync_positive: true,
};

/// A frame in the device's own memory: where the pipe reads it and where the CPU writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnFrame {
    pub address: u64,
    pub window: usize,
}

/// Where an output's two frames are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameMemory {
    /// In the machine's memory, which the kernel allocates.
    Kernel,
    /// In the device's own.
    Own([OwnFrame; 2]),
    /// The device reads only its own memory, and has no room for them.
    Full,
}

/// The pipe a lit output shows its frames through.
pub trait LateEngine: Send {
    /// Shows the frame at `address` from the next frame on.
    fn flip(&mut self, address: u64);
    /// Whether the pipe shows what the last flip named.
    fn flipped(&mut self) -> bool;
}

/// The link of a lit output to its screen, for one that asks to be looked after: an HDMI 2.1
/// screen may want its link trained again at any time, and a screen that was unplugged forgets
/// how it was driven (#237).
pub trait LitLink: Send {
    /// Looks after the link: whether it must be looked at again within a quarter of a second.
    fn keep(&mut self, keep_waiting: &mut dyn FnMut() -> bool, pause: &mut dyn FnMut(u32)) -> bool;
    /// How long [`Self::keep`] may take, in milliseconds.
    fn keep_ms(&self) -> u64 {
        LIGHT_MS
    }
}

/// How often a lost link is tried again: at once, then after every tenth look, so a screen
/// switched off by its button costs little.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RetryPause {
    looks: u8,
}

impl RetryPause {
    const LOOKS: u8 = 9;

    /// Whether to try now; counts the look.
    pub fn is_over(&mut self) -> bool {
        match self.looks.checked_sub(1) {
            Some(left) => {
                self.looks = left;
                false
            }
            None => {
                self.looks = Self::LOOKS;
                true
            }
        }
    }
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
    fn darken(&mut self, pause: &mut dyn FnMut(u32));
    /// Looks after the lit output's link as [`LitLink::keep`] does.
    fn keep_link(
        &mut self,
        _keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> bool {
        false
    }
    /// Asks for a smaller mode, there being no memory for the preferred one's frames: whether
    /// the next [`Self::preferred_timing`] may be smaller.
    fn prefer_smaller(&mut self) -> bool {
        false
    }
    /// How long [`Self::light`] and [`Self::keep_link`] may take, in milliseconds.
    fn light_ms(&self) -> u64 {
        LIGHT_MS
    }
    /// Whether the pipe reads frames only from the first 4 GiB.
    fn below_4_gib(&self) -> bool {
        true
    }
    /// What a frame's row length is a multiple of, in bytes.
    fn stride_alignment(&self) -> u32 {
        4
    }
    /// Where two frames of `bytes` each are, for the screen about to be lit.
    fn frame_memory(&mut self, _bytes: u64) -> FrameMemory {
        FrameMemory::Kernel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn a_lost_link_is_tried_at_once_and_then_every_tenth_look() {
        let mut pause = RetryPause::default();
        let tries: Vec<usize> = (0..21).filter(|_| pause.is_over()).collect();
        assert_eq!(tries, [0, 10, 20]);
    }
}
