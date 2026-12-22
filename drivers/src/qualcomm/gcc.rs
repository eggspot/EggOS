//! The global clock controller of Qualcomm Snapdragon chips, as far as their USB ports need it
//! (#239): branch clocks with the root clock generators and pipe clock multiplexers behind
//! them, power domains and block resets, each by the index the device tree gives it. The
//! X1E80100's reference clock gates in its TCSR block work the same way.

use super::gcc_tables;
use crate::device_tree::Tree;
use crate::io::RegisterIo;

const BRANCH_ENABLED: u32 = 1 << 0;
const CLOCK_OFF: u32 = 1 << 31;
const NOC_STATE: u32 = 0x7 << 28;
const NOC_RUNNING: u32 = 0x2 << 28;
const ROOT_UPDATE: u32 = 1 << 0;
const ROOT_CONFIGURATION: usize = 4;
const MUX_SOURCE: u32 = 0x3;
const MUX_FROM_PHY: u32 = 0;
const SOFTWARE_COLLAPSE: u32 = 1 << 0;
const IN_RESET: u32 = 1 << 0;
const UNWATCHED_START_US: u32 = 10;

/// A branch clock: where it is switched and reports, and what feeds it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Clock {
    index: u32,
    status: usize,
    enable: (usize, u32),
    is_watched: bool,
    root: Option<(usize, u32)>,
    pipe_mux: Option<usize>,
}

impl Clock {
    pub(super) const fn new(index: u32, register: usize) -> Self {
        Self {
            index,
            status: register,
            enable: (register, BRANCH_ENABLED),
            is_watched: true,
            root: None,
            pipe_mux: None,
        }
    }

    pub(super) const fn voted(mut self, register: usize, bit: u32) -> Self {
        self.enable = (register, 1 << bit);
        self
    }

    pub(super) const fn unwatched(mut self) -> Self {
        self.is_watched = false;
        self
    }

    pub(super) const fn from_root(mut self, root: usize, configuration: u32) -> Self {
        self.root = Some((root, configuration));
        self
    }

    pub(super) const fn through(mut self, mux: usize) -> Self {
        self.pipe_mux = Some(mux);
        self
    }
}

/// One controller's clocks, power domains and resets. A domain reports that it is up in the
/// bit `power_up_flag.1` of the register `power_up_flag.0` bytes past its own.
#[derive(Debug)]
pub(super) struct Chip {
    pub(super) clocks: &'static [Clock],
    pub(super) domains: &'static [(u32, usize)],
    pub(super) resets: &'static [(u32, usize)],
    pub(super) power_up_flag: (usize, u32),
}

/// Which controller it is.
#[derive(Debug, Clone, Copy)]
pub struct Controller(&'static Chip);

impl Controller {
    /// The controller with the device tree `compatible` string `compatible`.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        let chip = match compatible {
            b"qcom,x1e80100-gcc" => &gcc_tables::X1E80100,
            b"qcom,sc8280xp-gcc" | b"qcom,gcc-sc8280xp" => &gcc_tables::SC8280XP,
            b"qcom,gcc-msm8996" => &gcc_tables::MSM8996,
            b"qcom,x1e80100-tcsr" => &gcc_tables::X1E80100_TCSR,
            _ => return None,
        };
        Some(Self(chip))
    }

    /// The controller `node` of a device tree is, by its `compatible` strings.
    pub fn of_node(tree: &dyn Tree, node: usize) -> Option<Self> {
        tree.property(node, b"compatible")?
            .split(|&byte| byte == 0)
            .find_map(Self::of_compatible)
    }
}

/// A clock controller, through its registers in `regs`.
#[derive(Debug)]
pub struct Gcc<R: RegisterIo> {
    pub regs: R,
    pub controller: Controller,
}

fn wait(done: &dyn Fn() -> bool, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
    loop {
        if done() {
            return true;
        }
        if !keep_waiting() {
            return false;
        }
        core::hint::spin_loop();
    }
}

impl<R: RegisterIo> Gcc<R> {
    fn chip(&self) -> &'static Chip {
        self.controller.0
    }

    fn clock(&self, index: u32) -> Option<&'static Clock> {
        self.chip().clocks.iter().find(|clock| clock.index == index)
    }

    fn is_running(&self, clock: &Clock) -> bool {
        let status = self.regs.read32(clock.status);
        status & CLOCK_OFF == 0 || status & NOC_STATE == NOC_RUNNING
    }

    /// Whether the controller has clock `index`.
    pub fn has_clock(&self, index: u32) -> bool {
        self.clock(index).is_some()
    }

    /// Whether clock `index` is switched on and runs; `false` for one the controller lacks.
    pub fn clock_runs(&self, index: u32) -> bool {
        self.clock(index).is_some_and(|clock| {
            let (register, bit) = clock.enable;
            self.regs.read32(register) & bit != 0 && self.is_running(clock)
        })
    }

    /// Runs clock `index`, its root set first: whether it runs before `keep_waiting` gives up.
    /// `pause` waits the microseconds it is given.
    pub fn start_clock(
        &self,
        index: u32,
        pause: &mut dyn FnMut(u32),
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let Some(clock) = self.clock(index) else {
            return false;
        };
        if let Some((root, configuration)) = clock.root
            && self.regs.read32(root + ROOT_CONFIGURATION) != configuration
        {
            self.regs.write32(root + ROOT_CONFIGURATION, configuration);
            let command = self.regs.read32(root);
            self.regs.write32(root, command | ROOT_UPDATE);
            if !wait(&|| self.regs.read32(root) & ROOT_UPDATE == 0, keep_waiting) {
                return false;
            }
        }
        if let Some(mux) = clock.pipe_mux {
            let source = self.regs.read32(mux);
            self.regs
                .write32(mux, (source & !MUX_SOURCE) | MUX_FROM_PHY);
        }
        let (register, bit) = clock.enable;
        let enabled = self.regs.read32(register);
        self.regs.write32(register, enabled | bit);
        if !clock.is_watched {
            pause(UNWATCHED_START_US);
            return true;
        }
        wait(&|| self.is_running(clock), keep_waiting)
    }

    fn domain(&self, index: u32) -> Option<usize> {
        let domains = self.chip().domains;
        domains
            .iter()
            .find(|(domain, _)| *domain == index)
            .map(|&(_, register)| register)
    }

    /// Whether power domain `index` is up.
    pub fn domain_is_up(&self, index: u32) -> bool {
        let (offset, bit) = self.chip().power_up_flag;
        self.domain(index)
            .is_some_and(|register| self.regs.read32(register + offset) & (1 << bit) != 0)
    }

    /// Powers domain `index` up: whether it came up before `keep_waiting` gave up.
    pub fn power_up(&self, index: u32, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let Some(register) = self.domain(index) else {
            return false;
        };
        let value = self.regs.read32(register);
        self.regs.write32(register, value & !SOFTWARE_COLLAPSE);
        wait(&|| self.domain_is_up(index), keep_waiting)
    }

    /// Holds the block behind reset `index` in reset, or lets it go: whether the controller
    /// has that reset.
    pub fn set_reset(&self, index: u32, held: bool) -> bool {
        let resets = self.chip().resets;
        let Some(&(_, register)) = resets.iter().find(|(reset, _)| *reset == index) else {
            return false;
        };
        let value = self.regs.read32(register);
        let value = match held {
            true => value | IN_RESET,
            false => value & !IN_RESET,
        };
        self.regs.write32(register, value);
        let _ = self.regs.read32(register);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    const X1E_PRIMARY_MASTER: u32 = 261;
    const X1E_NORTH_AHB: u32 = 29;
    const X1E_PRIMARY_PIPE: u32 = 287;

    fn x1e() -> Gcc<FakeRegs> {
        Gcc {
            regs: FakeRegs::default(),
            controller: Controller::of_compatible(b"qcom,x1e80100-gcc").unwrap(),
        }
    }

    #[test]
    fn a_ports_core_clock_runs_at_200_mhz_from_gpll0() {
        let gcc = x1e();
        gcc.regs.script_reads(0x39018, &[CLOCK_OFF, 0]);
        assert!(gcc.start_clock(X1E_PRIMARY_MASTER, &mut |_| (), &mut || false));
        let writes = gcc.regs.writes();
        assert!(writes.contains(&(0x3902c + ROOT_CONFIGURATION, 1 << 8 | 5)));
        assert!(writes.contains(&(0x3902c, ROOT_UPDATE)));
        assert!(writes.contains(&(0x39018, CLOCK_OFF | BRANCH_ENABLED)));
    }

    #[test]
    fn a_voted_clock_is_switched_in_the_vote_register_and_watched_in_its_own() {
        let gcc = x1e();
        gcc.regs
            .script_reads(0x2d028, &[CLOCK_OFF, NOC_RUNNING | CLOCK_OFF]);
        assert!(gcc.start_clock(X1E_NORTH_AHB, &mut |_| (), &mut || true));
        assert_eq!(gcc.regs.writes(), [(0x52028, 1 << 23)]);
    }

    #[test]
    fn a_pipe_clock_comes_from_its_phy_and_is_not_waited_for() {
        let gcc = x1e();
        gcc.regs.script_reads(0x3906c, &[2]);
        gcc.regs.script_reads(0x39068, &[CLOCK_OFF]);
        let mut waited = 0;
        assert!(gcc.start_clock(X1E_PRIMARY_PIPE, &mut |us| waited += us, &mut || false));
        assert_eq!(waited, UNWATCHED_START_US);
        assert!(gcc.regs.writes().contains(&(0x3906c, MUX_FROM_PHY)));
    }

    #[test]
    fn a_domain_and_a_reset_are_found_by_their_index() {
        let gcc = x1e();
        gcc.regs.script_reads(0x39004, &[SOFTWARE_COLLAPSE]);
        gcc.regs.script_reads(0x39008, &[0, 1 << 16]);
        assert!(gcc.power_up(16, &mut || true));
        assert!(gcc.set_reset(63, true));
        assert_eq!(gcc.regs.writes(), [(0x39004, 0), (0x39000, IN_RESET)]);
        assert!(!gcc.set_reset(1000, true));
        assert!(!gcc.start_clock(1000, &mut |_| (), &mut || false));
    }

    #[test]
    fn no_index_is_listed_twice() {
        for compatible in [
            b"qcom,x1e80100-gcc".as_slice(),
            b"qcom,gcc-sc8280xp",
            b"qcom,gcc-msm8996",
            b"qcom,x1e80100-tcsr",
        ] {
            let Controller(chip) = Controller::of_compatible(compatible).unwrap();
            for (at, clock) in chip.clocks.iter().enumerate() {
                assert!(
                    chip.clocks[at + 1..]
                        .iter()
                        .all(|other| other.index != clock.index)
                );
            }
        }
    }
}
