//! The DisplayPort connectors and USB-C ports of a DPU lit after boot, beside the screen shown
//! first or without one (#225, #236): each takes a route of its own from [`Routes`], follows its
//! USB-C port manager's reports, trains its link again when the screen lost it, and is turned
//! off in order when the screen leaves. The link of a DisplayPort screen the firmware lit is
//! looked after the same way.

use super::late_output::{LateEngine, LateOutput, LitLink, RetryPause};
use super::qualcomm_dp_output::{DpOutput, DpPhy, INTERFACE_OF_CONTROLLER, LinkChoice};
use super::qualcomm_dpu::{Dpu, Generation, Scanout};
use super::qualcomm_dpu_routes::{Parts, Routes};
use super::qualcomm_qmp_dp::TypeCPlug;
use crate::edid::Timing;
use crate::io::RegisterIo;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;

/// The DisplayPort controller an embedded panel is on.
pub const EDP_CONTROLLER: usize = 3;
const ANY_WIDTH: u32 = u32::MAX;
const FULL_HD_WIDTH: u32 = 1920;

/// What the machine's USB-C port manager reported of the port whose DisplayPort PHY's registers
/// start at `phy_start`.
pub trait PortManager: Send {
    /// The plug in the port, when a report named one.
    fn plug(&self, phy_start: u64) -> Option<TypeCPlug>;
    /// Whether a screen is plugged in; `None` before the port's first report.
    fn screen_plugged(&self, phy_start: u64) -> Option<bool>;
}

fn keep_trained<R: RegisterIo>(
    output: &DpOutput<R>,
    link: LinkChoice,
    retry: &mut RetryPause,
    keep_waiting: &mut dyn FnMut() -> bool,
    pause: &mut dyn FnMut(u32),
) {
    match output.holds_link(link, keep_waiting) {
        Some(true) => *retry = RetryPause::default(),
        Some(false) if retry.is_over() => {
            output.retrain(link, keep_waiting, pause);
        }
        _ => {}
    }
}

/// The link of a DisplayPort screen shown since boot.
#[derive(Debug)]
pub struct LitDpLink<R: RegisterIo> {
    output: DpOutput<R>,
    link: LinkChoice,
    retry: RetryPause,
}

impl<R: RegisterIo + Send> LitLink for LitDpLink<R> {
    fn keep(&mut self, keep_waiting: &mut dyn FnMut() -> bool, pause: &mut dyn FnMut(u32)) -> bool {
        keep_trained(
            &self.output,
            self.link,
            &mut self.retry,
            keep_waiting,
            pause,
        );
        false
    }
}

/// A DisplayPort output lit on a free route of the DPU behind `dpu`.
pub struct LateDpu<R: RegisterIo> {
    output: DpOutput<R>,
    dpu: Arc<R>,
    generation: Generation,
    routes: Arc<Routes>,
    manager: Box<dyn PortManager>,
    phy_start: u64,
    answered_at_boot: bool,
    widest: u32,
    link: Option<LinkChoice>,
    route: Option<Scanout>,
    retry: RetryPause,
}

struct LateDpuPipe<R: RegisterIo> {
    dpu: Dpu<Arc<R>>,
    scanout: Scanout,
}

impl<R: RegisterIo + Send + Sync> LateEngine for LateDpuPipe<R> {
    fn flip(&mut self, address: u64) {
        self.dpu.flip(self.scanout, address);
    }

    fn flipped(&mut self) -> bool {
        self.dpu.flipped(self.scanout)
    }
}

impl<R: RegisterIo> core::fmt::Debug for LateDpu<R> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("LateDpu")
            .field("route", &self.route)
            .field("link", &self.link)
            .finish_non_exhaustive()
    }
}

impl<R: RegisterIo> LateDpu<R> {
    fn dpu(&self) -> Dpu<Arc<R>> {
        Dpu::new(self.dpu.clone(), self.generation)
    }

    fn follow_plug(&mut self) {
        if let DpPhy::Combo(phy) = &mut self.output.phy {
            phy.plug = self.manager.plug(self.phy_start);
        }
    }

    fn is_plugged(&self) -> bool {
        if self.route.is_none() && self.routes.widest_free() == 0 {
            return false;
        }
        self.manager
            .screen_plugged(self.phy_start)
            .unwrap_or_else(|| self.answered_at_boot || self.output.dp.sink_connected())
    }

    fn read_sink(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<Timing> {
        self.follow_plug();
        let widest = self.routes.widest_free().min(self.widest);
        let (timing, link) = self.output.preferred_timing(widest, keep_waiting, pause)?;
        self.link = Some(link);
        Some(timing)
    }

    fn turn_off(&mut self, pause: &mut dyn FnMut(u32)) {
        if let Some(route) = self.route.take() {
            self.output.darken(&self.dpu(), route, pause);
            self.routes.give_back(route);
        }
        self.link = None;
        self.widest = ANY_WIDTH;
        self.retry = RetryPause::default();
    }
}

impl<R: RegisterIo + Send + Sync + 'static> LateOutput for LateDpu<R> {
    fn sink_present(&mut self) -> bool {
        self.is_plugged()
    }

    fn preferred_timing(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<Timing> {
        self.read_sink(keep_waiting, pause)
    }

    fn light(
        &mut self,
        timing: &Timing,
        frame: (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Box<dyn LateEngine>, &'static str> {
        let link = self.link.ok_or("no sink was read")?;
        let route = self
            .routes
            .take(timing.width)
            .ok_or("the display processor has no route free")?;
        self.route = Some(route);
        let dpu = self.dpu();
        let scanout = self
            .output
            .light(&dpu, route, (timing, link), frame, keep_waiting, pause)?;
        Ok(Box::new(LateDpuPipe { dpu, scanout }))
    }

    fn darken(&mut self, pause: &mut dyn FnMut(u32)) {
        self.turn_off(pause);
    }

    fn keep_link(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        if let Some(link) = self.link.filter(|_| self.route.is_some()) {
            keep_trained(&self.output, link, &mut self.retry, keep_waiting, pause);
        }
        false
    }

    fn prefer_smaller(&mut self) -> bool {
        let was_wider = self.widest > FULL_HD_WIDTH;
        self.widest = FULL_HD_WIDTH;
        was_wider
    }
}

/// What a DisplayPort output of a DPU becomes once the first screen is known.
#[derive(Debug)]
pub enum DpuConnector<R: RegisterIo> {
    /// An output lit when a screen is plugged in, and the screen's name.
    Free(String, LateDpu<R>),
    /// The output the firmware lit, whose link is looked after.
    Shown(LitDpLink<R>),
}

/// The DisplayPort outputs of one DPU beside its first screen.
#[derive(Debug)]
pub struct DpuOutputs<R: RegisterIo> {
    dpu: Arc<R>,
    generation: Generation,
    routes: Arc<Routes>,
    firmware_interface: Option<usize>,
    was_dark: bool,
}

impl<R: RegisterIo> DpuOutputs<R> {
    /// The outputs of the DPU named `compatible` behind `dpu`: `first` is the route its driver
    /// lit the first screen through, `was_dark` says that the firmware lit none.
    pub fn of_compatible(
        compatible: &[u8],
        dpu: Arc<R>,
        first: Option<Scanout>,
        was_dark: bool,
    ) -> Option<Self> {
        let generation = Generation::of_compatible(compatible)?;
        let parts = Parts::of_compatible(compatible)?;
        let processor = Dpu::new(dpu.clone(), generation);
        let firmware_interface = processor
            .lit_pipe()
            .filter(|_| !was_dark)
            .and_then(|lit| processor.interface_of(lit.scanout));
        let shown = processor.lit_pipes().map(|lit| lit.scanout).chain(first);
        let routes = Arc::new(Routes::beside(parts, shown));
        Some(Self {
            dpu,
            generation,
            routes,
            firmware_interface,
            was_dark,
        })
    }

    /// Readies the output of controller `number`, whose PHY's registers start at `phy_start`;
    /// `None` for the embedded panel's, or when its clocks do not start.
    pub fn connector(
        &self,
        output: DpOutput<R>,
        (number, phy_start): (usize, u64),
        manager: Box<dyn PortManager>,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<DpuConnector<R>> {
        if number == EDP_CONTROLLER || !output.clocks.start_aux(keep_waiting) {
            return None;
        }
        if self.firmware_interface == INTERFACE_OF_CONTROLLER.get(number).copied() {
            output.dp.enable_aux();
            let link = output.trained_link(keep_waiting)?;
            return Some(DpuConnector::Shown(LitDpLink {
                output,
                link,
                retry: RetryPause::default(),
            }));
        }
        output.dp.enable_hot_plug();
        let is_usb_c = matches!(output.phy, DpPhy::Combo(_));
        let kind = if is_usb_c { "USB-C" } else { "DisplayPort" };
        let mut late = LateDpu {
            output,
            dpu: self.dpu.clone(),
            generation: self.generation,
            routes: self.routes.clone(),
            manager,
            phy_start,
            answered_at_boot: false,
            widest: ANY_WIDTH,
            link: None,
            route: None,
            retry: RetryPause::default(),
        };
        let unreported = late.manager.screen_plugged(phy_start).is_none();
        if self.was_dark && is_usb_c && unreported {
            late.answered_at_boot = late.read_sink(keep_waiting, pause).is_some();
        }
        Some(DpuConnector::Free(format!("{kind} {}", number + 1), late))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::qualcomm_dispcc::{DisplayClocks, DpClocks};
    use crate::gpu::qualcomm_dp::QualcommDp;
    use crate::gpu::qualcomm_qmp_dp::{QmpDpPhy, Version};
    use crate::io::fake::FakeRegs;

    const RUNNING: u32 = 1;
    const LINK_BRANCH: usize = 0x8064;
    const TIMING_ENGINE_4: usize = 0x38000;

    struct Reports(Option<bool>);

    impl PortManager for Reports {
        fn plug(&self, _phy_start: u64) -> Option<TypeCPlug> {
            None
        }

        fn screen_plugged(&self, _phy_start: u64) -> Option<bool> {
            self.0
        }
    }

    fn output() -> DpOutput<FakeRegs> {
        DpOutput {
            dp: QualcommDp {
                ahb: FakeRegs::default(),
                aux: FakeRegs::default(),
                link: FakeRegs::default(),
                pixel: FakeRegs::default(),
            },
            phy: DpPhy::Combo(QmpDpPhy {
                regs: FakeRegs::default(),
                version: Version::of_compatible(b"qcom,x1e80100-qmp-usb3-dp-phy").unwrap(),
                plug: None,
                exclusively: |work| work(),
            }),
            clocks: DisplayClocks {
                regs: FakeRegs::default(),
                places: DpClocks::of(b"qcom,x1e80100-dispcc", 1).unwrap(),
            },
            interface: INTERFACE_OF_CONTROLLER[1],
            wired_lanes: 4,
        }
    }

    fn late(report: Option<bool>) -> LateDpu<FakeRegs> {
        let regs = Arc::new(FakeRegs::default());
        let outputs = DpuOutputs::of_compatible(b"qcom,x1e80100-dpu", regs, None, false).unwrap();
        let connector = outputs.connector(
            output(),
            (1, 0),
            Box::new(Reports(report)),
            &mut || false,
            &mut |_| {},
        );
        match connector {
            Some(DpuConnector::Free(name, late)) => {
                assert_eq!(name, "USB-C 2");
                late
            }
            _ => panic!("the output is free"),
        }
    }

    #[test]
    fn a_port_manager_s_report_wins_over_the_hot_plug_line() {
        assert!(late(Some(true)).is_plugged());
        assert!(!late(Some(false)).is_plugged());
        assert!(!late(None).is_plugged());
    }

    #[test]
    fn a_screen_waits_while_every_route_is_taken() {
        let late = late(Some(true));
        while late.routes.take(1920).is_some() {}
        assert!(!late.is_plugged());
    }

    #[test]
    fn turning_an_output_off_stops_its_stream_and_gives_its_route_back() {
        let mut late = late(Some(true));
        late.route = late.routes.take(3840);
        late.output
            .clocks
            .regs
            .script_reads(LINK_BRANCH, &[RUNNING, RUNNING]);
        let mut paused = 0;
        late.turn_off(&mut |microseconds| paused += microseconds);
        assert!(paused > 20_000);
        assert!(late.dpu.writes().contains(&(TIMING_ENGINE_4, 0)));
        assert!(late.output.clocks.regs.writes().contains(&(LINK_BRANCH, 0)));
        assert_eq!(late.route, None);
        assert_eq!(late.routes.widest_free(), 5120);
    }

    #[test]
    fn an_output_whose_clocks_never_started_is_left_alone() {
        let mut late = late(Some(true));
        late.route = late.routes.take(1920);
        let before = late.output.dp.link.writes().len();
        late.turn_off(&mut |_| {});
        assert_eq!(late.output.dp.link.writes().len(), before);
        assert!(late.dpu.writes().is_empty());
    }
}
