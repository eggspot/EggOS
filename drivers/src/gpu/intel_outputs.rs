//! The outputs of Intel's display engine beside the first screen's (#236): one for every digital
//! port the board wires and the first screen leaves free, looked at for a sink while the machine
//! runs and lit on a pipe of its own over DisplayPort, USB-C, Thunderbolt or HDMI. A lit pipe
//! reads its two frames through its own window of the global GTT, below the first screen's.

use super::intel::{DisplayEngine, GTT_PAGE, PortUse, sets_modes};
use super::intel_aux::LinkCapabilities;
use super::intel_hdmi::{self, HdmiSink};
use super::intel_modeset::fits_link;
use super::intel_pipe;
use super::late_output::{FULL_HD_60, LateEngine, LateOutput};
use crate::edid::Timing;
use crate::io::RegisterIo;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const FRAME_WINDOW: u64 = 64 << 20;
const FRAMES: usize = 2;
const DIRECT_PORTS: usize = 4;
const BITS_PER_PIXEL: u32 = 24;
const STRIDE_ALIGNMENT: u32 = 64;

/// The name of an output's screen, and the output.
pub type NamedOutput<R> = (String, PortOutput<R>);

#[derive(Debug, Clone, Copy)]
enum Sink {
    DisplayPort(LinkCapabilities),
    Hdmi(HdmiSink),
}

/// One digital port that can be lit beside the first screen.
#[derive(Debug)]
pub struct PortOutput<R: RegisterIo> {
    engine: DisplayEngine<R>,
    port: usize,
    windows: u64,
    sink: Option<Sink>,
}

/// The pipe a lit port shows its frames through.
#[derive(Debug)]
pub struct PipeFrames<R: RegisterIo> {
    engine: DisplayEngine<R>,
    window: u64,
    bytes: u64,
    stride: u32,
    mapped: [Option<u64>; FRAMES],
    asked: u32,
}

impl<R: RegisterIo> PipeFrames<R> {
    fn surface_of(&mut self, address: u64) -> u32 {
        let place = |index: usize| (self.window + index as u64 * FRAME_WINDOW) as u32;
        if let Some(index) = self.mapped.iter().position(|&at| at == Some(address)) {
            return place(index);
        }
        let index = self.mapped.iter().position(Option::is_none).unwrap_or(0);
        let surface = place(index);
        let pages = self.bytes.div_ceil(GTT_PAGE);
        self.engine.map(
            u64::from(surface),
            &mut (0..pages).map(|page| address + page * GTT_PAGE),
        );
        self.mapped[index] = Some(address);
        surface
    }
}

impl<R: RegisterIo + Send> LateEngine for PipeFrames<R> {
    fn flip(&mut self, address: u64) {
        self.asked = self.surface_of(address);
        self.engine.flip(self.asked, self.stride);
    }

    fn flipped(&mut self) -> bool {
        self.engine.showing(self.asked)
    }
}

impl<R: RegisterIo + Clone> PortOutput<R> {
    fn fits(&self, timing: &Timing, sink: &Sink) -> bool {
        let stride = (timing.width * 4).next_multiple_of(STRIDE_ALIGNMENT);
        let framed = u64::from(stride) * u64::from(timing.height) <= FRAME_WINDOW;
        let carried = match sink {
            Sink::DisplayPort(link) => fits_link(
                timing.clock_khz,
                BITS_PER_PIXEL,
                link.rate_centigbps,
                u32::from(link.lanes),
            ),
            Sink::Hdmi(sink) => {
                intel_hdmi::deep_colour(sink, timing.clock_khz, self.engine.hdmi_max_khz())
                    .is_some()
            }
        };
        framed && carried && self.engine.core_clock_carries(timing)
    }

    fn look(&mut self, keep_waiting: &mut dyn FnMut() -> bool) -> Option<(Sink, Timing)> {
        let mut lanes = u8::MAX;
        if self.engine.is_type_c(self.port) {
            lanes = self.engine.connected_type_c(self.port, keep_waiting)?.lanes;
        }
        let (link, edid) = self.engine.probe_sink(self.port, keep_waiting);
        if let Some(mut link) = link {
            link.lanes = link.lanes.min(lanes);
            let preferred = edid.and_then(|edid| edid.preferred);
            return Some((Sink::DisplayPort(link), preferred.unwrap_or(FULL_HD_60)));
        }
        if self.engine.is_type_c(self.port) {
            return None;
        }
        let (edid, sink) = self.engine.probe_hdmi_sink(self.port, keep_waiting)?;
        Some((Sink::Hdmi(sink), edid.preferred.unwrap_or(FULL_HD_60)))
    }
}

impl<R: RegisterIo + Clone + Send + 'static> LateOutput for PortOutput<R> {
    fn sink_present(&mut self) -> bool {
        self.engine.plugged(self.port)
    }

    fn preferred_timing(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> Option<Timing> {
        let (sink, preferred) = self.look(keep_waiting)?;
        self.sink = Some(sink);
        [preferred, FULL_HD_60]
            .into_iter()
            .find(|timing| self.fits(timing, &sink))
    }

    fn light(
        &mut self,
        timing: &Timing,
        (address, stride): (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> Result<Box<dyn LateEngine>, &'static str> {
        let sink = self.sink.ok_or("no screen answered on the port")?;
        let pipe = self
            .engine
            .free_pipe()
            .ok_or("every pipe shows a screen already")?;
        let layout = self.engine.pipe_layout();
        let (regs, first) = (self.engine.regs(), self.engine.pipe());
        if !intel_pipe::power_up(regs, layout, pipe, keep_waiting) {
            return Err("the pipe's power did not come on");
        }
        if !intel_pipe::give_share(regs, layout, (first, pipe), timing, keep_waiting) {
            return Err("the display buffer's power did not come on");
        }
        let mut frames = PipeFrames {
            engine: self.engine.on_pipe(pipe),
            window: self.windows + (pipe * FRAMES) as u64 * FRAME_WINDOW,
            bytes: u64::from(stride) * u64::from(timing.height),
            stride,
            mapped: [None; FRAMES],
            asked: 0,
        };
        frames.asked = frames.surface_of(address);
        let lit = match sink {
            Sink::DisplayPort(link) => self.engine.set_mode(
                pipe,
                self.port,
                timing,
                usize::from(link.lanes),
                link.rate_code(),
                frames.asked,
                stride,
                keep_waiting,
            ),
            Sink::Hdmi(sink) => self.engine.set_mode_hdmi(
                pipe,
                self.port,
                timing,
                &sink,
                frames.asked,
                stride,
                keep_waiting,
            ),
        };
        match lit {
            Ok(()) => Ok(Box::new(frames)),
            Err(error) => {
                self.engine.turn_off_port(self.port);
                Err(error.description())
            }
        }
    }

    fn darken(&mut self) {
        self.engine.turn_off_port(self.port);
        let mut polls = 100_000;
        let _ = self.engine.disconnect_type_c(self.port, &mut || {
            polls -= 1;
            polls > 0
        });
        self.sink = None;
    }

    fn below_4_gib(&self) -> bool {
        false
    }

    fn stride_alignment(&self) -> u32 {
        STRIDE_ALIGNMENT
    }
}

fn windows_below(frames_start: u64, firmware_end: u64) -> Option<u64> {
    let bytes = (intel_pipe::PIPES * FRAMES) as u64 * FRAME_WINDOW;
    let start = (frames_start & !(FRAME_WINDOW - 1)).checked_sub(bytes)?;
    (start >= firmware_end).then_some(start)
}

fn kind_name<R: RegisterIo>(engine: &DisplayEngine<R>, port: usize) -> &'static str {
    match engine.wiring_of(port) {
        Some(wiring) if engine.is_type_c(port) && !wiring.legacy_type_c() => "USB-C",
        Some(wiring) if wiring.hdmi && !wiring.display_port => "HDMI",
        Some(_) => "DisplayPort",
        None if engine.is_type_c(port) => "USB-C",
        None => "External",
    }
}

/// The name of the first screen, and whether it is the built-in panel.
pub fn first_screen<R: RegisterIo>(engine: &DisplayEngine<R>) -> (String, bool) {
    match engine.first_port() {
        None | Some(0) => (String::from("Built-in"), true),
        Some(port) => (format!("{} 1", kind_name(engine, port)), false),
    }
}

/// The outputs of device `device` the first screen leaves free, each with its screen's name.
/// `frames_start` is where the first screen's own surfaces begin in the global GTT and
/// `firmware_end` where the firmware's ends; without room between them there are none. Cuts the
/// first screen's pipe to its share of the display buffer, and turns off what the firmware lit
/// on the ports it hands out.
pub fn free_outputs<R: RegisterIo + Clone>(
    engine: &mut DisplayEngine<R>,
    device: u16,
    (firmware_end, frames_start): (u64, u64),
) -> Vec<NamedOutput<R>> {
    let mut outputs: Vec<NamedOutput<R>> = Vec::new();
    let Some(windows) = windows_below(frames_start, firmware_end).filter(|_| sets_modes(device))
    else {
        return outputs;
    };
    intel_pipe::keep_to_share(engine.regs(), engine.pipe_layout(), engine.pipe());
    let direct = (0..DIRECT_PORTS).filter(|&port| engine.lights_directly(port));
    let ports: Vec<usize> = direct.chain(engine.type_c_range()).collect();
    let (first, _) = first_screen(engine);
    for port in ports {
        if !engine.board_wires(port) {
            continue;
        }
        match engine.port_use(port) {
            PortUse::First | PortUse::Embedded => continue,
            PortUse::Beside(_) => {
                engine.turn_off_port(port);
            }
            PortUse::Off => {}
        }
        engine.sense_plugs(port);
        let kind = kind_name(engine, port);
        let named = |name: &str| name.starts_with(kind);
        let taken = outputs.iter().filter(|(name, _)| named(name)).count();
        let number = 1 + taken + usize::from(named(&first));
        let output = PortOutput {
            engine: engine.on_pipe(engine.pipe()),
            port,
            windows,
            sink: None,
        };
        outputs.push((format!("{kind} {number}"), output));
    }
    outputs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn further_frames_sit_between_the_firmware_s_surface_and_the_first_screen_s() {
        let start = windows_below(0xf000_0000, 0x0200_0000).unwrap();
        assert_eq!(start, 0xf000_0000 - 6 * FRAME_WINDOW);
        assert_eq!(windows_below(0x1000_0000, 0x0200_0000), None);
        assert_eq!(windows_below(6 * FRAME_WINDOW, 0), Some(0));
    }
}
