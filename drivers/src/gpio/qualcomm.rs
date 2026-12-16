//! Qualcomm's TLMM pin controller driven as outputs (#226): a panel's reset and enable lines.
//! Each pin has a configuration register (its function, drive and output enable) and an
//! in/out register right after it, its pair `0x1000` from the next pin's within its tile. The
//! SDM845 keeps its tiles in one window at fixed offsets; the SC7180, SM8150 and SM8250 (#232)
//! put each tile in a window the device tree names (`reg-names`); the MSM8916, MSM8996, SC7280,
//! SM8350 and later chips have one flat window. A pin can also be handed to one of its
//! functions, such as the MSM8916's secondary MI2S lines (#234).

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the controllers this driver knows.
pub const COMPATIBLE: [&[u8]; 11] = [
    b"qcom,msm8916-pinctrl",
    b"qcom,msm8996-pinctrl",
    b"qcom,sdm845-pinctrl",
    b"qcom,sc7180-pinctrl",
    b"qcom,sm8150-pinctrl",
    b"qcom,sm8250-pinctrl",
    b"qcom,sc7280-pinctrl",
    b"qcom,sm8350-tlmm",
    b"qcom,sm8450-tlmm",
    b"qcom,sm8550-tlmm",
    b"qcom,x1e80100-tlmm",
];

const PIN_STRIDE: usize = 0x1000;
const CONFIG: usize = 0x0;
const FUNCTION_MASK: u32 = 0xf << 2;
const OUTPUT_ENABLED: u32 = 1 << 9;
const FUNCTION_SHIFT: u32 = 2;
const PULL_MASK: u32 = 0x3;
const DRIVE_SHIFT: u32 = 6;
const DRIVE_MASK: u32 = 0x7 << 6;
const IN_OUT: usize = 0x4;
const OUTPUT_HIGH: u32 = 1 << 1;

/// A window of the controller's registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tile {
    North,
    South,
    East,
    West,
}

impl Tile {
    /// The `reg-names` entry of the tile's window.
    pub fn name(self) -> &'static [u8] {
        match self {
            Self::North => b"north",
            Self::South => b"south",
            Self::East => b"east",
            Self::West => b"west",
        }
    }

    fn sdm845_offset(self) -> usize {
        match self {
            Self::North => 0x0050_0000,
            Self::South => 0x0090_0000,
            _ => 0x0010_0000,
        }
    }
}

use Tile::{East, North, South, West};

const SDM845_TILES: [(u32, Tile); 19] = [
    (3, East),
    (7, North),
    (11, East),
    (26, South),
    (30, East),
    (34, North),
    (37, South),
    (38, North),
    (39, East),
    (40, South),
    (48, East),
    (68, North),
    (78, East),
    (84, North),
    (88, East),
    (96, South),
    (121, North),
    (126, East),
    (149, North),
];

const SC7180_TILES: [(u32, Tile); 25] = [
    (3, South),
    (11, North),
    (20, South),
    (22, North),
    (28, South),
    (29, North),
    (30, South),
    (33, North),
    (41, South),
    (48, North),
    (58, West),
    (68, North),
    (69, West),
    (72, North),
    (85, West),
    (93, North),
    (94, South),
    (100, West),
    (103, North),
    (104, West),
    (106, North),
    (107, West),
    (109, South),
    (114, North),
    (118, West),
];

const SM8150_TILES: [(u32, Tile); 19] = [
    (7, South),
    (20, North),
    (30, East),
    (37, North),
    (38, South),
    (42, North),
    (50, East),
    (82, South),
    (86, North),
    (87, East),
    (97, North),
    (101, South),
    (104, North),
    (113, West),
    (124, South),
    (125, West),
    (154, South),
    (168, West),
    (174, North),
];

const SM8250_TILES: [(u32, Tile); 12] = [
    (3, South),
    (23, North),
    (27, South),
    (31, North),
    (65, South),
    (68, North),
    (76, South),
    (84, North),
    (91, South),
    (124, North),
    (132, South),
    (179, West),
];

fn tile_in(runs: &[(u32, Tile)], pin: u32) -> Option<Tile> {
    runs.iter()
        .find(|&&(last, _)| pin <= last)
        .map(|&(_, tile)| tile)
}

/// Where a pin's registers are: the tile window that holds them (`None` for the controller's
/// only window) and their offset in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinPlace {
    pub tile: Option<Tile>,
    pub offset: usize,
}

/// Where pin `pin` of the controller with `compatible` keeps its registers.
pub fn pin_place(compatible: &[u8], pin: u32) -> Option<PinPlace> {
    let in_tile = pin as usize * PIN_STRIDE;
    match compatible {
        b"qcom,sdm845-pinctrl" => Some(PinPlace {
            tile: None,
            offset: tile_in(&SDM845_TILES, pin)?.sdm845_offset() + in_tile,
        }),
        b"qcom,sc7180-pinctrl" => Some(PinPlace {
            tile: Some(tile_in(&SC7180_TILES, pin)?),
            offset: in_tile,
        }),
        b"qcom,sm8150-pinctrl" => Some(PinPlace {
            tile: Some(tile_in(&SM8150_TILES, pin)?),
            offset: in_tile,
        }),
        b"qcom,sm8250-pinctrl" => Some(PinPlace {
            tile: Some(tile_in(&SM8250_TILES, pin)?),
            offset: in_tile,
        }),
        _ if COMPATIBLE.contains(&compatible) => Some(PinPlace {
            tile: None,
            offset: in_tile,
        }),
        _ => None,
    }
}

/// Drives the pin whose registers sit at `offset` of `regs` as a plain output at `high`.
pub fn drive<R: RegisterIo>(regs: &R, offset: usize, high: bool) {
    let config = regs.read32(offset + CONFIG) & !FUNCTION_MASK;
    let level = regs.read32(offset + IN_OUT) & !OUTPUT_HIGH;
    let wanted = match high {
        true => OUTPUT_HIGH,
        false => 0,
    };
    regs.write32(offset + IN_OUT, level | wanted);
    regs.write32(offset + CONFIG, config | OUTPUT_ENABLED);
}

/// Hands the pin whose registers sit at `offset` of `regs` to its function `function`, with
/// no pull and a drive of `milliamps` (2 to 16).
pub fn select_function<R: RegisterIo>(regs: &R, offset: usize, function: u32, milliamps: u32) {
    let drive = (milliamps.clamp(2, 16) / 2 - 1) << DRIVE_SHIFT;
    let config =
        regs.read32(offset + CONFIG) & !(FUNCTION_MASK | PULL_MASK | DRIVE_MASK | OUTPUT_ENABLED);
    regs.write32(
        offset + CONFIG,
        config | (function << FUNCTION_SHIFT) & FUNCTION_MASK | drive,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn each_chip_finds_its_pin_s_tile() {
        assert_eq!(
            pin_place(b"qcom,sdm845-pinctrl", 6),
            Some(PinPlace {
                tile: None,
                offset: 0x0050_0000 + 6 * 0x1000
            })
        );
        assert_eq!(
            pin_place(b"qcom,sc7180-pinctrl", 87).unwrap().tile,
            Some(North)
        );
        assert_eq!(
            pin_place(b"qcom,sm8150-pinctrl", 170).unwrap().tile,
            Some(North)
        );
        assert_eq!(pin_place(b"qcom,sc7180-pinctrl", 119), None);
        assert_eq!(
            pin_place(b"qcom,sc7280-pinctrl", 44).unwrap().offset,
            44 * 0x1000
        );
    }

    #[test]
    fn a_driven_pin_is_a_plain_output_at_its_level() {
        let regs = FakeRegs::default();
        regs.script_reads(0x3000, &[0x3c | 1 << 6]);
        drive(&regs, 0x3000, true);
        let writes = regs.writes();
        assert!(writes.contains(&(0x3004, OUTPUT_HIGH)));
        assert!(writes.contains(&(0x3000, 1 << 6 | OUTPUT_ENABLED)));
    }
}
