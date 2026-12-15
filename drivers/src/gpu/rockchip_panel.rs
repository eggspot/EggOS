//! Powering a built-in panel the firmware left dark on a Rockchip board (#222, #227), from what
//! the device tree says about it: its supplies (fixed regulators switched by a GPIO, or the
//! RK808, RK818 or RK817/RK809 PMIC's DCDC, LDO and switch outputs over I2C, each after the
//! supply it is fed from), its enable line, and its `pwm-backlight` (its own supply and enable
//! line, and a Rockchip PWM channel at the device tree's period and default brightness). The
//! panel is powered before its link is brought up, the backlight once the picture is there.

use crate::device_tree::{self, GpioLine, Tree};
use crate::gpio::rockchip::RockchipGpio;
use crate::i2c::I2cBus;
use crate::i2c::rockchip::RockchipI2c;
use crate::io::RegisterIo;
use alloc::vec::Vec;

const RK808_COMPATIBLE: &[u8] = b"rockchip,rk808";
const RK818_COMPATIBLE: &[u8] = b"rockchip,rk818";
const RK817_COMPATIBLES: [&[u8]; 2] = [b"rockchip,rk817", b"rockchip,rk809"];
const RK808_DCDC_ENABLE: u8 = 0x23;
const RK808_LDO_ENABLE: u8 = 0x24;
const RK817_POWER_ENABLE: u8 = 0xb1;
const LONGEST_SUPPLY_CHAIN: usize = 4;
const DEFAULT_PREPARE_MS: u32 = 200;
const DEFAULT_ENABLE_MS: u32 = 50;
const PWM_CLOCK_HZ: u64 = 48_000_000;
const PWM_PERIOD: usize = 0x04;
const PWM_DUTY: usize = 0x08;
const PWM_CONTROL: usize = 0x0c;
const PWM_RUNNING: u32 = 1 << 0 | 1 << 1;
const PWM_NORMAL_POLARITY: u32 = 1 << 3;
const PWM_INVERTED_POLARITY: u32 = 1 << 4;
const PWM_CHANNEL_BYTES: usize = 0x10;

/// One supply to switch on: a GPIO-switched fixed regulator, or a PMIC output switched on by
/// setting `bits` in its enable `register`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Supply {
    Gpio { line: GpioLine, active_high: bool },
    Pmic { pmic: usize, register: u8, bits: u8 },
}

/// A Rockchip PMIC whose outputs a panel's supplies may come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PmicModel {
    Rk808,
    Rk818,
    Rk817,
}

fn pmic_model(tree: &dyn Tree, pmic: usize) -> Option<PmicModel> {
    let is = |compatible: &[u8]| device_tree::is_compatible(tree, pmic, compatible);
    if is(RK808_COMPATIBLE) {
        Some(PmicModel::Rk808)
    } else if is(RK818_COMPATIBLE) {
        Some(PmicModel::Rk818)
    } else if RK817_COMPATIBLES.iter().any(|compatible| is(compatible)) {
        Some(PmicModel::Rk817)
    } else {
        None
    }
}

fn numbered(name: &[u8], prefix: &[u8]) -> Option<u8> {
    let rest = name.strip_prefix(prefix)?;
    let digits = rest.split(|&byte| byte == b'@').next()?;
    match digits {
        [digit @ b'1'..=b'9'] => Some(digit - b'0'),
        _ => None,
    }
}

fn pmic_output(model: PmicModel, name: &[u8]) -> Option<(u8, u8)> {
    match model {
        PmicModel::Rk808 => rk808_output(name).map(|(register, bit)| (register, 1 << bit)),
        PmicModel::Rk818 => {
            if numbered(name, b"LDO_REG") == Some(9) {
                return Some((RK808_DCDC_ENABLE, 1 << 5));
            }
            if name.starts_with(b"SWITCH_REG") {
                return Some((RK808_DCDC_ENABLE, 1 << 6));
            }
            rk808_output(name).map(|(register, bit)| (register, 1 << bit))
        }
        PmicModel::Rk817 => {
            let masked = |register: u8, index: u8| Some((register, 1 << index | 1 << (index + 4)));
            if let Some(number) = numbered(name, b"DCDC_REG").filter(|&number| number <= 4) {
                return masked(RK817_POWER_ENABLE, number - 1);
            }
            match numbered(name, b"LDO_REG")? {
                number @ 1..=8 => {
                    let index = number - 1;
                    masked(RK817_POWER_ENABLE + 1 + index / 4, index % 4)
                }
                9 => masked(RK817_POWER_ENABLE + 3, 0),
                _ => None,
            }
        }
    }
}

fn rk808_output(name: &[u8]) -> Option<(u8, u8)> {
    let digit = |prefix: &[u8]| numbered(name, prefix);
    if let Some(number) = digit(b"DCDC_REG").filter(|&number| number <= 4) {
        return Some((RK808_DCDC_ENABLE, number - 1));
    }
    if let Some(number) = digit(b"LDO_REG").filter(|&number| number <= 8) {
        return Some((RK808_LDO_ENABLE, number - 1));
    }
    digit(b"SWITCH_REG")
        .filter(|&number| number <= 2)
        .map(|number| (RK808_DCDC_ENABLE, number + 4))
}

/// The supplies regulator `regulator` needs on, the ones it is fed from first.
pub fn supplies_of(tree: &dyn Tree, regulator: usize, out: &mut Vec<Supply>) {
    let mut chain = Vec::new();
    let mut current = Some(regulator);
    while let Some(node) = current.filter(|_| chain.len() < LONGEST_SUPPLY_CHAIN) {
        chain.push(node);
        current = device_tree::follow(tree, node, b"vin-supply");
    }
    for &node in chain.iter().rev() {
        let switched = device_tree::gpio(tree, node, b"gpio")
            .or_else(|| device_tree::gpio(tree, node, b"gpios"));
        if let Some(line) = switched {
            let active_high = device_tree::has(tree, node, b"enable-active-high");
            out.push(Supply::Gpio { line, active_high });
            continue;
        }
        let pmic = tree.parent(node).and_then(|regulators| tree.parent(regulators));
        let Some((pmic, model)) = pmic.and_then(|pmic| Some((pmic, pmic_model(tree, pmic)?)))
        else {
            continue;
        };
        if let Some((register, bits)) = tree.name(node).and_then(|name| pmic_output(model, name)) {
            out.push(Supply::Pmic {
                pmic,
                register,
                bits,
            });
        }
    }
}

/// A `pwm-backlight`: its supplies, enable line, PWM channel and duty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backlight {
    pub supplies: Vec<Supply>,
    pub enable: Option<GpioLine>,
    pub pwm: usize,
    pub channel: u32,
    pub period_ns: u32,
    pub inverted: bool,
    /// The default brightness as a fraction: level and the highest level.
    pub brightness: (u32, u32),
}

/// What a panel needs to come up: its supplies, lines, delays and backlight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelPower {
    pub supplies: Vec<Supply>,
    pub enable: Option<GpioLine>,
    pub reset: Option<GpioLine>,
    pub prepare_ms: u32,
    pub enable_ms: u32,
    pub backlight: Option<Backlight>,
}

fn supply_nodes(tree: &dyn Tree, supplies: &[Supply], out: &mut Vec<usize>) {
    for supply in supplies {
        let node = match *supply {
            Supply::Gpio { line, .. } => Some(line.bank),
            Supply::Pmic { pmic, .. } => tree.parent(pmic),
        };
        out.extend(node);
    }
}

impl PanelPower {
    /// The nodes whose registers powering the panel and its backlight touches: GPIO banks,
    /// the PMIC's I2C controller and the PWM.
    pub fn register_nodes(&self, tree: &dyn Tree) -> Vec<usize> {
        let mut nodes = Vec::new();
        supply_nodes(tree, &self.supplies, &mut nodes);
        nodes.extend(self.enable.map(|line| line.bank));
        nodes.extend(self.reset.map(|line| line.bank));
        if let Some(backlight) = self.backlight.as_ref() {
            supply_nodes(tree, &backlight.supplies, &mut nodes);
            nodes.extend(backlight.enable.map(|line| line.bank));
            nodes.push(backlight.pwm);
        }
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    }
}

fn number_or(tree: &dyn Tree, node: usize, name: &[u8], default: u32) -> u32 {
    tree.property(node, name)
        .and_then(|value| device_tree::cell(value, 0))
        .unwrap_or(default)
}

fn backlight_of(tree: &dyn Tree, node: usize) -> Option<Backlight> {
    let pwms = tree.property(node, b"pwms")?;
    let pwm = tree.with_phandle(device_tree::cell(pwms, 0)?)?;
    let mut supplies = Vec::new();
    if let Some(supply) = device_tree::follow(tree, node, b"power-supply") {
        supplies_of(tree, supply, &mut supplies);
    }
    let levels = tree.property(node, b"brightness-levels");
    let brightness = levels
        .and_then(|levels| {
            let count = levels.len() / 4;
            let highest = device_tree::cell(levels, count.checked_sub(1)?)?;
            let default = number_or(tree, node, b"default-brightness-level", count as u32 - 1);
            let level = device_tree::cell(levels, (default as usize).min(count - 1))?;
            Some((level, highest.max(1)))
        })
        .unwrap_or((1, 1));
    Some(Backlight {
        supplies,
        enable: device_tree::gpio(tree, node, b"enable-gpios"),
        pwm,
        channel: device_tree::cell(pwms, 1).unwrap_or(0),
        period_ns: device_tree::cell(pwms, 2).unwrap_or(1_000_000),
        inverted: device_tree::cell(pwms, 3).unwrap_or(0) & 1 != 0,
        brightness,
    })
}

/// What panel `panel` needs, from its device tree node.
pub fn panel_power(tree: &dyn Tree, panel: usize) -> PanelPower {
    let mut supplies = Vec::new();
    if let Some(supply) = device_tree::follow(tree, panel, b"power-supply") {
        supplies_of(tree, supply, &mut supplies);
    }
    PanelPower {
        supplies,
        enable: device_tree::gpio(tree, panel, b"enable-gpios"),
        reset: device_tree::gpio(tree, panel, b"reset-gpios"),
        prepare_ms: number_or(tree, panel, b"prepare-delay-ms", DEFAULT_PREPARE_MS),
        enable_ms: number_or(tree, panel, b"enable-delay-ms", DEFAULT_ENABLE_MS),
        backlight: device_tree::follow(tree, panel, b"backlight")
            .and_then(|node| backlight_of(tree, node)),
    }
}

/// The PWM's period, duty and control for `backlight`, counted in the PWM's clock.
pub fn pwm_settings(backlight: &Backlight) -> (u32, u32, u32) {
    let period = (PWM_CLOCK_HZ * u64::from(backlight.period_ns)).div_ceil(1_000_000_000);
    let (level, highest) = backlight.brightness;
    let duty = period * u64::from(level) / u64::from(highest);
    let polarity = match backlight.inverted {
        true => PWM_INVERTED_POLARITY,
        false => PWM_NORMAL_POLARITY,
    };
    (period as u32, duty as u32, polarity | PWM_RUNNING)
}

/// How the panel's hardware is reached: a device tree node's registers, waits and deadlines.
pub struct PanelHardware<'a, R: RegisterIo> {
    pub tree: &'a dyn Tree,
    pub map: &'a mut dyn FnMut(usize) -> Option<R>,
    pub pause: &'a mut dyn FnMut(u32),
    pub keep_waiting: &'a mut dyn FnMut() -> bool,
}

impl<R: RegisterIo> core::fmt::Debug for PanelHardware<'_, R> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("PanelHardware")
    }
}

impl<R: RegisterIo> PanelHardware<'_, R> {
    fn line(&mut self, line: GpioLine, active: bool) -> bool {
        let Some(regs) = (self.map)(line.bank) else {
            return false;
        };
        RockchipGpio::new(regs).drive(line.pin, active != line.active_low)
    }

    fn supply(&mut self, supply: Supply) -> bool {
        match supply {
            Supply::Gpio { line, active_high } => {
                let level = match active_high {
                    true => !line.active_low,
                    false => line.active_low,
                };
                let Some(regs) = (self.map)(line.bank) else {
                    return false;
                };
                RockchipGpio::new(regs).drive(line.pin, level)
            }
            Supply::Pmic {
                pmic,
                register,
                bits,
            } => {
                let address = self
                    .tree
                    .property(pmic, b"reg")
                    .and_then(|value| device_tree::cell(value, 0));
                let bus = self.tree.parent(pmic).and_then(|bus| (self.map)(bus));
                let (Some(address), Some(regs)) = (address, bus) else {
                    return false;
                };
                let mut bus = RockchipI2c::new(regs);
                let mut value = [0u8];
                let address = address as u16;
                let keep_waiting = &mut *self.keep_waiting;
                let read = bus.transfer(address, false, &[register], &mut value, keep_waiting);
                let enabled = [register, value[0] | bits];
                read.is_ok()
                    && bus
                        .transfer(address, false, &enabled, &mut [], keep_waiting)
                        .is_ok()
            }
        }
    }

    /// Switches `power`'s supplies and enable line on and waits the panel's delays: whether
    /// every step could be taken.
    pub fn power_panel(&mut self, power: &PanelPower) -> bool {
        let mut done = power.supplies.iter().all(|&supply| self.supply(supply));
        (self.pause)(power.prepare_ms * 1000);
        if let Some(line) = power.enable {
            done &= self.line(line, true);
        }
        if let Some(line) = power.reset {
            done &= self.line(line, false);
        }
        (self.pause)(power.enable_ms * 1000);
        done
    }

    /// Switches `backlight` on at its default brightness: whether every step could be taken.
    pub fn light_backlight(&mut self, backlight: &Backlight) -> bool {
        let mut done = backlight.supplies.iter().all(|&supply| self.supply(supply));
        let Some(regs) = (self.map)(backlight.pwm) else {
            return false;
        };
        let base = backlight.channel as usize * PWM_CHANNEL_BYTES;
        let (period, duty, control) = pwm_settings(backlight);
        regs.write32(base + PWM_CONTROL, 0);
        regs.write32(base + PWM_PERIOD, period);
        regs.write32(base + PWM_DUTY, duty);
        regs.write32(base + PWM_CONTROL, control);
        if let Some(line) = backlight.enable {
            done &= self.line(line, true);
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_tree::fake::{FakeNode, FakeTree, cells};
    use crate::io::fake::FakeRegs;

    fn pinebook() -> (FakeTree, usize) {
        let mut tree = FakeTree::default();
        let i2c = tree.add(FakeNode {
            name: b"i2c@ff3c0000",
            ..FakeNode::default()
        });
        let pmic = tree.add(FakeNode {
            parent: Some(i2c),
            name: b"pmic@1b",
            properties: vec![
                (b"compatible", b"rockchip,rk808\0".to_vec()),
                (b"reg", cells(&[0x1b])),
            ],
            ..FakeNode::default()
        });
        let regulators = tree.add(FakeNode {
            parent: Some(pmic),
            name: b"regulators",
            ..FakeNode::default()
        });
        tree.add(FakeNode {
            parent: Some(regulators),
            name: b"SWITCH_REG1",
            phandle: Some(5),
            ..FakeNode::default()
        });
        tree.add(FakeNode {
            name: b"gpio@ff730000",
            phandle: Some(7),
            ..FakeNode::default()
        });
        tree.add(FakeNode {
            name: b"vcc3v3-panel",
            phandle: Some(9),
            properties: vec![
                (b"compatible", b"regulator-fixed\0".to_vec()),
                (b"gpio", cells(&[7, 22, 0])),
                (b"enable-active-high", Vec::new()),
                (b"vin-supply", cells(&[5])),
            ],
            ..FakeNode::default()
        });
        tree.add(FakeNode {
            name: b"pwm@ff420000",
            phandle: Some(11),
            ..FakeNode::default()
        });
        tree.add(FakeNode {
            name: b"backlight",
            phandle: Some(12),
            properties: vec![
                (b"pwms", cells(&[11, 0, 740_740, 0])),
                (b"brightness-levels", cells(&[0, 128, 255])),
                (b"default-brightness-level", cells(&[1])),
                (b"enable-gpios", cells(&[7, 3, 0])),
            ],
            ..FakeNode::default()
        });
        let panel = tree.add(FakeNode {
            name: b"edp-panel",
            properties: vec![
                (b"compatible", b"boe,nv140fhmn49\0simple-panel\0".to_vec()),
                (b"power-supply", cells(&[9])),
                (b"backlight", cells(&[12])),
            ],
            ..FakeNode::default()
        });
        (tree, panel)
    }

    #[test]
    fn the_pinebook_pro_panel_needs_the_pmic_switch_then_its_gpio_supply() {
        let (tree, panel) = pinebook();
        let power = panel_power(&tree, panel);
        assert_eq!(
            power.supplies,
            vec![
                Supply::Pmic {
                    pmic: 1,
                    register: RK808_DCDC_ENABLE,
                    bits: 1 << 5
                },
                Supply::Gpio {
                    line: GpioLine {
                        bank: 4,
                        pin: 22,
                        active_low: false
                    },
                    active_high: true
                },
            ]
        );
        let backlight = power.backlight.unwrap();
        assert_eq!((backlight.pwm, backlight.period_ns), (6, 740_740));
        assert_eq!(backlight.brightness, (128, 255));
        assert_eq!(power.prepare_ms, DEFAULT_PREPARE_MS);
        assert_eq!(power.register_nodes(&tree), vec![0, 4, 6]);
    }

    #[test]
    fn the_backlight_runs_its_pwm_at_the_default_level_then_enables() {
        let (tree, panel) = pinebook();
        let backlight = panel_power(&tree, panel).backlight.unwrap();
        let (period, duty, control) = pwm_settings(&backlight);
        assert_eq!(period, 35_556);
        assert_eq!(duty, 35_556 * 128 / 255);
        assert_eq!(control, PWM_NORMAL_POLARITY | PWM_RUNNING);
        let mut map = |_: usize| Some(FakeRegs::default());
        let mut hardware = PanelHardware {
            tree: &tree,
            map: &mut map,
            pause: &mut |_| {},
            keep_waiting: &mut || false,
        };
        assert!(hardware.light_backlight(&backlight));
    }

    #[test]
    fn rk808_outputs_are_named_by_their_node() {
        assert_eq!(rk808_output(b"DCDC_REG4"), Some((RK808_DCDC_ENABLE, 3)));
        assert_eq!(rk808_output(b"LDO_REG8"), Some((RK808_LDO_ENABLE, 7)));
        assert_eq!(rk808_output(b"SWITCH_REG2"), Some((RK808_DCDC_ENABLE, 6)));
        assert_eq!(rk808_output(b"LDO_REG9"), None);
    }

    #[test]
    fn rk817_and_rk818_outputs_take_their_own_enable_bits() {
        assert_eq!(pmic_output(PmicModel::Rk817, b"DCDC_REG2"), Some((0xb1, 0x22)));
        assert_eq!(pmic_output(PmicModel::Rk817, b"LDO_REG6"), Some((0xb3, 0x22)));
        assert_eq!(pmic_output(PmicModel::Rk817, b"LDO_REG9"), Some((0xb4, 0x11)));
        assert_eq!(pmic_output(PmicModel::Rk818, b"LDO_REG9"), Some((0x23, 1 << 5)));
        assert_eq!(pmic_output(PmicModel::Rk818, b"LDO_REG3"), Some((0x24, 1 << 2)));
        assert_eq!(pmic_output(PmicModel::Rk808, b"SWITCH_REG1"), Some((0x23, 1 << 5)));
    }
}
