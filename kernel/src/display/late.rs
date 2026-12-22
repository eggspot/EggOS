//! Screens beside the first one on display engines with a pipe to spare (#236): an output a
//! driver can light after boot ([`LateOutput`]) as a hot-plug connector, showing the desktop from
//! two framebuffers of the kernel's own, and a scanout a second driver lit at boot, added to the
//! desktop with the first poll.

use super::flipping::{Buffer, FlipEngine, flipping_scanout, late_buffer};
use super::hot_plug::Connector;
use super::{Scanout, ScreenKind};
use crate::devices::Deadline;
use alloc::boxed::Box;
use alloc::string::String;
use eggos_drivers::gpu::late_output::{FrameMemory, LateEngine, LateOutput};

const SINK_ANSWER_MS: u64 = 100;
const BYTES_PER_PIXEL: u32 = 4;

struct LateFlip(Box<dyn LateEngine>);

impl FlipEngine for LateFlip {
    fn flip(&mut self, address: u64) {
        self.0.flip(address);
    }

    fn flipped(&mut self) -> bool {
        self.0.flipped()
    }
}

/// An output lit after boot, its framebuffers kept from one screen to the next.
pub struct LateConnector {
    name: String,
    kind: ScreenKind,
    output: Box<dyn LateOutput>,
    template: Deadline,
    buffers: Option<(u64, [Buffer; 2])>,
}

impl LateConnector {
    /// The connector of `output`, called `name`; its waits run on `template`'s clock.
    pub fn new(
        name: &str,
        kind: ScreenKind,
        output: Box<dyn LateOutput>,
        template: Deadline,
    ) -> Self {
        Self {
            name: String::from(name),
            kind,
            output,
            template,
            buffers: None,
        }
    }

    fn frame_buffers(&mut self, bytes: u64) -> Option<[Buffer; 2]> {
        match self.output.frame_memory(bytes) {
            FrameMemory::Kernel => {}
            FrameMemory::Full => return None,
            FrameMemory::Own(frames) => {
                return Some(frames.map(|frame| Buffer {
                    address: frame.address,
                    window: frame.window,
                    cached: false,
                }));
            }
        }
        if let Some((held, buffers)) = self.buffers
            && held >= bytes
        {
            return Some(buffers);
        }
        let below_4_gib = self.output.below_4_gib();
        let buffers = [
            late_buffer(bytes, below_4_gib)?,
            late_buffer(bytes, below_4_gib)?,
        ];
        self.buffers = Some((bytes, buffers));
        Some(buffers)
    }
}

fn pause_on(template: &Deadline, microseconds: u32) {
    let mut deadline = template.again_after(u64::from(microseconds.div_ceil(1000)));
    while deadline.keep_waiting() {
        core::hint::spin_loop();
    }
}

impl Connector for LateConnector {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn kind(&self) -> ScreenKind {
        self.kind
    }

    fn sink_present(&mut self) -> bool {
        self.output.sink_present()
    }

    fn light(&mut self) -> Option<Box<dyn Scanout>> {
        let template = self.template;
        let mut pause = |microseconds| pause_on(&template, microseconds);
        let mut deadline = template.again_after(SINK_ANSWER_MS);
        let timing = self
            .output
            .preferred_timing(&mut || deadline.keep_waiting(), &mut pause)?;
        let stride = (timing.width * BYTES_PER_PIXEL)
            .next_multiple_of(self.output.stride_alignment().max(BYTES_PER_PIXEL));
        let buffers = self.frame_buffers(u64::from(stride) * u64::from(timing.height))?;
        let mut deadline = template.again_after(self.output.light_ms());
        let engine = self
            .output
            .light(
                &timing,
                (buffers[0].address, stride),
                &mut || deadline.keep_waiting(),
                &mut pause,
            )
            .ok()?;
        let size = (timing.width, timing.height, stride);
        let scanout = flipping_scanout(LateFlip(engine), size, buffers);
        if scanout.is_none() {
            self.output.darken();
        }
        scanout
    }

    fn dark(&mut self, scanout: Box<dyn Scanout>) {
        drop(scanout);
        self.output.darken();
    }
}

/// A screen a driver lit while another driver's was the display already: handed over with the
/// first poll and shown from then on.
pub struct LitScreen {
    name: String,
    kind: ScreenKind,
    scanout: Option<Box<dyn Scanout>>,
}

impl LitScreen {
    /// The screen `scanout` shows, called `name`.
    pub fn new(name: &str, kind: ScreenKind, scanout: Box<dyn Scanout>) -> Self {
        Self {
            name: String::from(name),
            kind,
            scanout: Some(scanout),
        }
    }
}

impl Connector for LitScreen {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn kind(&self) -> ScreenKind {
        self.kind
    }

    fn sink_present(&mut self) -> bool {
        true
    }

    fn light(&mut self) -> Option<Box<dyn Scanout>> {
        self.scanout.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::Mode;

    struct Blank(alloc::vec::Vec<u32>);

    impl Scanout for Blank {
        fn mode(&self) -> Mode {
            Mode::new(2, 1)
        }

        fn pixels(&mut self) -> &mut [u32] {
            &mut self.0
        }

        fn flush(
            &mut self,
            rects: &[crate::display::Rect],
            _deadline: &mut Deadline,
        ) -> Result<usize, &'static str> {
            Ok(rects.len())
        }
    }

    #[test]
    fn a_screen_lit_at_boot_is_handed_over_once() {
        let scanout = Box::new(Blank(alloc::vec![0; 2]));
        let mut screen = LitScreen::new("HDMI 1", ScreenKind::External, scanout);
        assert!(screen.sink_present());
        assert_eq!(screen.light().map(|lit| lit.mode()), Some(Mode::new(2, 1)));
        assert!(screen.light().is_none());
    }
}
