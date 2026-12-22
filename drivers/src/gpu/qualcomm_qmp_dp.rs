//! The DisplayPort half of Qualcomm's QMP USB3/DP combo PHY (#225), the PHY behind a
//! Snapdragon's USB-C ports and DisplayPort connectors: version 3 on the SDM845 and SC7180,
//! version 4 on the SM8150 to SM8250 and SC7280, version 5 (5 nm) on the SC8280XP and version
//! 6 (4 nm) on the Snapdragon X's X1E80100. One register window holds the common block that
//! picks USB3, DisplayPort or both and the Type-C orientation, the DisplayPort PLL, two TX
//! blocks of two lanes each and the DisplayPort PHY block. When the firmware left USB3 running,
//! DisplayPort joins it on the two lanes USB3 leaves; otherwise DisplayPort takes all four. The
//! PLL is set from fixed values per link rate, the link clock runs at a tenth of the rate and
//! the VCO divider output feeds the display clock controller's pixel clock; a reversed plug
//! swaps the lanes in the PHY's mode register. On a Snapdragon laptop the USB-C port
//! controller in the ADSP reports the plug's orientation and the pin assignment (#230), which
//! then win over what the firmware left in the PHY.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the PHYs this driver knows.
pub const COMPATIBLE: [&[u8]; 8] = [
    b"qcom,sdm845-qmp-usb3-dp-phy",
    b"qcom,sc7180-qmp-usb3-dp-phy",
    b"qcom,sm8150-qmp-usb3-dp-phy",
    b"qcom,sc8180x-qmp-usb3-dp-phy",
    b"qcom,sm8250-qmp-usb3-dp-phy",
    b"qcom,sc7280-qmp-usb3-dp-phy",
    b"qcom,sc8280xp-qmp-usb43dp-phy",
    b"qcom,x1e80100-qmp-usb3-dp-phy",
];

/// The link rates the PHY reaches, in kHz of symbol rate.
pub const RATES: [u32; 4] = [162_000, 270_000, 540_000, 810_000];

pub(crate) const PHY_MODE: usize = 0x00;
pub(crate) const USB3_MODE: u32 = 1 << 0;
pub(crate) const DP_MODE: u32 = 1 << 1;
pub(crate) const SOFTWARE_RESET: usize = 0x04;
pub(crate) const POWER_DOWN_CONTROL: usize = 0x08;
pub(crate) const SOFTWARE_POWER_DOWN: u32 = 1 << 0;
pub(crate) const SWI_CONTROL: usize = 0x0c;
pub(crate) const TYPEC_CONTROL: usize = 0x10;
pub(crate) const PORT_SELECT_REVERSED: u32 = 1 << 0;
pub(crate) const PORT_SELECT_BY_SOFTWARE: u32 = 1 << 1;
pub(crate) const RESET_OVERRIDE: usize = 0x1c;
pub(crate) const DP_RESET: u32 = 1 << 0 | 1 << 1;
pub(crate) const USB3_RESET: u32 = 1 << 2 | 1 << 3;
const USB3_IN_RESET: u32 = 1 << 2;

const CONFIG: usize = 0x10;
const CONFIG_1: usize = 0x14;
const POWER_CONTROL: usize = 0x18;
const POWERED: u32 = 1 << 0;
const PSR_POWERED: u32 = 1 << 1;
const AUX_POWERED: u32 = 1 << 2;
const LANES_0_1_POWERED: u32 = 1 << 3;
const LANES_2_3_POWERED: u32 = 1 << 4;
const PLL_POWERED: u32 = 1 << 5;
const CLAMP: u32 = 1 << 6;
const LANE_MODE: usize = 0x1c;
const NORMAL_LANES: u32 = 0x5c;
const REVERSED_LANES: u32 = 0x4c;
const AUX_CONFIGS: usize = 0x20;
const AUX_ERRORS: u32 = 0x1f;
const LEVEL_FROM_REGISTER: u32 = 1 << 5;
const DEFAULT_DRIVE: u32 = 0x27;
const DEFAULT_POST_EMPHASIS: u32 = 0x20;
const POSITIVE_POLARITY: u32 = 0x0a;
const UNREACHED: u8 = 0xff;
const AUX_BIAS: u32 = 0x17;

/// The PHY's generation, which sets its register layout and its PLL values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    Three,
    Four,
    Five,
    Six,
}

impl Version {
    /// The version of a PHY's `compatible` string.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"qcom,sdm845-qmp-usb3-dp-phy" | b"qcom,sc7180-qmp-usb3-dp-phy" => Some(Self::Three),
            b"qcom,sm8150-qmp-usb3-dp-phy"
            | b"qcom,sc8180x-qmp-usb3-dp-phy"
            | b"qcom,sm8250-qmp-usb3-dp-phy"
            | b"qcom,sc7280-qmp-usb3-dp-phy" => Some(Self::Four),
            b"qcom,sc8280xp-qmp-usb43dp-phy" => Some(Self::Five),
            b"qcom,x1e80100-qmp-usb3-dp-phy" => Some(Self::Six),
            _ => None,
        }
    }

    fn layout(self) -> &'static Layout {
        match self {
            Self::Three => &VERSION_3,
            Self::Four => &VERSION_4,
            Self::Five => &VERSION_5,
            Self::Six => &VERSION_6,
        }
    }
}

type Levels = [[u8; 4]; 4];

struct Layout {
    serdes: usize,
    tx: [usize; 2],
    dp_phy: usize,
    serdes_values: &'static [(usize, u8)],
    rate_values: [&'static [(usize, u8)]; 4],
    tx_values: &'static [(usize, u8)],
    reset_state_machine: usize,
    ready: usize,
    common_status: Option<usize>,
    bias: usize,
    aux_config_2: u32,
    aux_config_8: u32,
    aux_interrupt_mask: usize,
    vco_divider: usize,
    lanes_0_1: usize,
    lanes_2_3: usize,
    status: usize,
    polarity: usize,
    drive: usize,
    post_emphasis: usize,
    driver_enable: usize,
    transceiver_bias: usize,
    swing_low: &'static Levels,
    emphasis_low: &'static Levels,
    swing_high: &'static Levels,
    emphasis_high: &'static Levels,
}

const VERSION_3: Layout = Layout {
    serdes: 0x2000,
    tx: [0x2200, 0x2600],
    dp_phy: 0x2a00,
    serdes_values: &V3_SERDES,
    rate_values: [&V3_RATES[0], &V3_RATES[1], &V3_RATES[2], &V3_RATES[3]],
    tx_values: &V3_TX,
    reset_state_machine: 0x088,
    ready: 0x158,
    common_status: None,
    bias: 0x034,
    aux_config_2: 0x24,
    aux_config_8: 0xbb,
    aux_interrupt_mask: 0x048,
    vco_divider: 0x064,
    lanes_0_1: 0x06c,
    lanes_2_3: 0x088,
    status: 0x0c0,
    polarity: 0x064,
    drive: 0x01c,
    post_emphasis: 0x00c,
    driver_enable: 0x060,
    transceiver_bias: 0x05c,
    swing_low: &V3_SWING_LOW,
    emphasis_low: &V3_EMPHASIS_LOW,
    swing_high: &V3_SWING_HIGH,
    emphasis_high: &V3_EMPHASIS_HIGH,
};

const VERSION_4: Layout = Layout {
    serdes: 0x2000,
    tx: [0x2200, 0x2600],
    dp_phy: 0x2a00,
    serdes_values: &V4_SERDES,
    rate_values: [&V4_RATES[0], &V4_RATES[1], &V4_RATES[2], &V4_RATES[3]],
    tx_values: &V4_TX,
    reset_state_machine: 0x09c,
    ready: 0x178,
    common_status: Some(0x140),
    bias: 0x044,
    aux_config_2: 0xa4,
    aux_config_8: 0xb7,
    aux_interrupt_mask: 0x054,
    vco_divider: 0x070,
    lanes_0_1: 0x078,
    lanes_2_3: 0x09c,
    status: 0x0dc,
    polarity: 0x05c,
    drive: 0x014,
    post_emphasis: 0x00c,
    driver_enable: 0x058,
    transceiver_bias: 0x054,
    swing_low: &V3_SWING_LOW,
    emphasis_low: &V3_EMPHASIS_LOW,
    swing_high: &V3_SWING_HIGH,
    emphasis_high: &V3_EMPHASIS_HIGH,
};

const VERSION_5: Layout = Layout {
    serdes: 0x2000,
    tx: [0x0400, 0x0a00],
    dp_phy: 0x2200,
    serdes_values: &V5_SERDES,
    rate_values: [&V4_RATES[0], &V4_RATES[1], &V4_RATES[2], &V4_RATES[3]],
    tx_values: &V5_TX,
    reset_state_machine: 0x09c,
    ready: 0x178,
    common_status: Some(0x140),
    bias: 0x044,
    aux_config_2: 0xa4,
    aux_config_8: 0xb7,
    aux_interrupt_mask: 0x054,
    vco_divider: 0x070,
    lanes_0_1: 0x078,
    lanes_2_3: 0x09c,
    status: 0x0dc,
    polarity: 0x050,
    drive: 0x014,
    post_emphasis: 0x00c,
    driver_enable: 0x04c,
    transceiver_bias: 0x048,
    swing_low: &V5_SWING_LOW,
    emphasis_low: &V5_EMPHASIS_LOW,
    swing_high: &V5_SWING_HIGH,
    emphasis_high: &V5_EMPHASIS_HIGH,
};

const VERSION_6: Layout = Layout {
    serdes: 0x2000,
    tx: [0x0400, 0x0a00],
    dp_phy: 0x2200,
    serdes_values: &V6_SERDES,
    rate_values: [&V6_RATES[0], &V6_RATES[1], &V6_RATES[2], &V6_RATES[3]],
    tx_values: &V6_TX,
    reset_state_machine: 0x118,
    ready: 0x1f8,
    common_status: Some(0x1d0),
    bias: 0x0dc,
    aux_config_2: 0xa4,
    aux_config_8: 0xb7,
    aux_interrupt_mask: 0x054,
    vco_divider: 0x070,
    lanes_0_1: 0x078,
    lanes_2_3: 0x09c,
    status: 0x0e4,
    polarity: 0x050,
    drive: 0x014,
    post_emphasis: 0x00c,
    driver_enable: 0x04c,
    transceiver_bias: 0x048,
    swing_low: &V6_SWING_LOW,
    emphasis_low: &V6_EMPHASIS_LOW,
    swing_high: &V5_SWING_HIGH,
    emphasis_high: &V5_EMPHASIS_HIGH,
};

const V3_AUX_CONFIG_1: [u32; 3] = [0x13, 0x23, 0x1d];

const V3_SWING_LOW: Levels = [
    [0x08, 0x0f, 0x16, 0x1f],
    [0x11, 0x1e, 0x1f, UNREACHED],
    [0x19, 0x1f, UNREACHED, UNREACHED],
    [0x1f, UNREACHED, UNREACHED, UNREACHED],
];

const V3_EMPHASIS_LOW: Levels = [
    [0x00, 0x0c, 0x14, 0x19],
    [0x00, 0x0b, 0x12, UNREACHED],
    [0x00, 0x0b, UNREACHED, UNREACHED],
    [0x04, UNREACHED, UNREACHED, UNREACHED],
];

const V3_SWING_HIGH: Levels = [
    [0x02, 0x12, 0x16, 0x1a],
    [0x09, 0x19, 0x1f, UNREACHED],
    [0x10, 0x1f, UNREACHED, UNREACHED],
    [0x1f, UNREACHED, UNREACHED, UNREACHED],
];

const V3_EMPHASIS_HIGH: Levels = [
    [0x00, 0x0c, 0x15, 0x1a],
    [0x02, 0x0e, 0x16, UNREACHED],
    [0x02, 0x11, UNREACHED, UNREACHED],
    [0x04, UNREACHED, UNREACHED, UNREACHED],
];

const V5_SWING_LOW: Levels = [
    [0x28, 0x2f, 0x36, 0x3f],
    [0x31, 0x3e, 0x3f, UNREACHED],
    [0x36, 0x3f, UNREACHED, UNREACHED],
    [0x3f, UNREACHED, UNREACHED, UNREACHED],
];

const V5_EMPHASIS_LOW: Levels = [
    [0x20, 0x2d, 0x34, 0x3a],
    [0x20, 0x2e, 0x35, UNREACHED],
    [0x20, 0x2e, UNREACHED, UNREACHED],
    [0x24, UNREACHED, UNREACHED, UNREACHED],
];

const V5_SWING_HIGH: Levels = [
    [0x22, 0x32, 0x36, 0x3a],
    [0x29, 0x39, 0x3f, UNREACHED],
    [0x30, 0x3f, UNREACHED, UNREACHED],
    [0x3f, UNREACHED, UNREACHED, UNREACHED],
];

const V5_EMPHASIS_HIGH: Levels = [
    [0x20, 0x2c, 0x35, 0x3b],
    [0x22, 0x2e, 0x36, UNREACHED],
    [0x22, 0x31, UNREACHED, UNREACHED],
    [0x24, UNREACHED, UNREACHED, UNREACHED],
];

const V6_SWING_LOW: Levels = [
    [0x27, 0x2f, 0x36, 0x3f],
    [0x31, 0x3e, 0x3f, UNREACHED],
    [0x36, 0x3f, UNREACHED, UNREACHED],
    [0x3f, UNREACHED, UNREACHED, UNREACHED],
];

const V6_EMPHASIS_LOW: Levels = [
    [0x20, 0x2d, 0x34, 0x3a],
    [0x20, 0x2e, 0x35, UNREACHED],
    [0x20, 0x2e, UNREACHED, UNREACHED],
    [0x22, UNREACHED, UNREACHED, UNREACHED],
];

const V3_SERDES: [(usize, u8); 21] = [
    (0x164, 0x01),
    (0x080, 0x37),
    (0x03c, 0x02),
    (0x038, 0x0e),
    (0x040, 0x06),
    (0x138, 0x30),
    (0x15c, 0x02),
    (0x0b8, 0x00),
    (0x0d8, 0x3f),
    (0x0dc, 0x00),
    (0x0f0, 0x00),
    (0x0a0, 0x00),
    (0x00c, 0x0a),
    (0x148, 0x0a),
    (0x0ec, 0x00),
    (0x034, 0x3f),
    (0x154, 0x1f),
    (0x048, 0x07),
    (0x070, 0x36),
    (0x068, 0x16),
    (0x060, 0x06),
];

const V3_RATES: [[(usize, u8); 7]; 4] = [
    [
        (0x13c, 0x0c),
        (0x0b0, 0x69),
        (0x0bc, 0x80),
        (0x0c0, 0x07),
        (0x098, 0x6f),
        (0x09c, 0x08),
        (0x090, 0x00),
    ],
    [
        (0x13c, 0x04),
        (0x0b0, 0x69),
        (0x0bc, 0x80),
        (0x0c0, 0x07),
        (0x098, 0x0f),
        (0x09c, 0x0e),
        (0x090, 0x00),
    ],
    [
        (0x13c, 0x00),
        (0x0b0, 0x8c),
        (0x0bc, 0x00),
        (0x0c0, 0x0a),
        (0x098, 0x1f),
        (0x09c, 0x1c),
        (0x090, 0x00),
    ],
    [
        (0x13c, 0x03),
        (0x0b0, 0x69),
        (0x0bc, 0x80),
        (0x0c0, 0x07),
        (0x098, 0x2f),
        (0x09c, 0x2a),
        (0x090, 0x08),
    ],
];

const V3_TX: [(usize, u8); 15] = [
    (0x05c, 0x1a),
    (0x0f0, 0x40),
    (0x028, 0x30),
    (0x034, 0x3d),
    (0x008, 0x0f),
    (0x024, 0x03),
    (0x0c0, 0x03),
    (0x068, 0x00),
    (0x0c4, 0x00),
    (0x02c, 0x04),
    (0x064, 0x0a),
    (0x01c, 0x38),
    (0x00c, 0x20),
    (0x044, 0x06),
    (0x048, 0x07),
];

const V4_SERDES: [(usize, u8); 20] = [
    (0x184, 0x05),
    (0x094, 0x3b),
    (0x04c, 0x02),
    (0x048, 0x0c),
    (0x050, 0x06),
    (0x154, 0x30),
    (0x058, 0x0f),
    (0x084, 0x36),
    (0x07c, 0x16),
    (0x074, 0x06),
    (0x17c, 0x02),
    (0x0ec, 0x3f),
    (0x0f0, 0x00),
    (0x10c, 0x00),
    (0x0cc, 0x00),
    (0x00c, 0x0a),
    (0x168, 0x0a),
    (0x108, 0x00),
    (0x044, 0x17),
    (0x174, 0x1f),
];

const V4_RATES: [[(usize, u8); 7]; 4] = [
    [
        (0x158, 0x05),
        (0x0bc, 0x69),
        (0x0d0, 0x80),
        (0x0d4, 0x07),
        (0x0ac, 0x6f),
        (0x0b0, 0x08),
        (0x0a4, 0x04),
    ],
    [
        (0x158, 0x03),
        (0x0bc, 0x69),
        (0x0d0, 0x80),
        (0x0d4, 0x07),
        (0x0ac, 0x0f),
        (0x0b0, 0x0e),
        (0x0a4, 0x08),
    ],
    [
        (0x158, 0x01),
        (0x0bc, 0x8c),
        (0x0d0, 0x00),
        (0x0d4, 0x0a),
        (0x0ac, 0x1f),
        (0x0b0, 0x1c),
        (0x0a4, 0x08),
    ],
    [
        (0x158, 0x00),
        (0x0bc, 0x69),
        (0x0d0, 0x80),
        (0x0d4, 0x07),
        (0x0ac, 0x2f),
        (0x0b0, 0x2a),
        (0x0a4, 0x08),
    ],
];

const V4_TX: [(usize, u8); 14] = [
    (0x0e8, 0x40),
    (0x020, 0x30),
    (0x02c, 0x3b),
    (0x008, 0x0f),
    (0x01c, 0x03),
    (0x0b8, 0x0f),
    (0x060, 0x00),
    (0x0bc, 0x00),
    (0x03c, 0x11),
    (0x040, 0x11),
    (0x024, 0x04),
    (0x05c, 0x0a),
    (0x014, 0x2a),
    (0x00c, 0x20),
];

const V5_SERDES: [(usize, u8); 23] = [
    (0x184, 0x05),
    (0x094, 0x3b),
    (0x04c, 0x02),
    (0x048, 0x0c),
    (0x050, 0x06),
    (0x154, 0x30),
    (0x058, 0x0f),
    (0x084, 0x36),
    (0x088, 0x36),
    (0x07c, 0x16),
    (0x080, 0x16),
    (0x074, 0x06),
    (0x078, 0x06),
    (0x17c, 0x02),
    (0x0ec, 0x3f),
    (0x0f0, 0x00),
    (0x10c, 0x02),
    (0x0cc, 0x00),
    (0x00c, 0x0a),
    (0x168, 0x0a),
    (0x108, 0x00),
    (0x044, 0x17),
    (0x174, 0x1f),
];

const V5_TX: [(usize, u8); 12] = [
    (0x080, 0x51),
    (0x048, 0x1a),
    (0x0b0, 0x40),
    (0x020, 0x00),
    (0x0e4, 0xff),
    (0x008, 0x0f),
    (0x01c, 0x03),
    (0x0ac, 0x0f),
    (0x054, 0x00),
    (0x030, 0x11),
    (0x034, 0x11),
    (0x0d8, 0x01),
];

const V6_SERDES: [(usize, u8); 22] = [
    (0x17c, 0x15),
    (0x110, 0x3b),
    (0x0e4, 0x02),
    (0x0e0, 0x0c),
    (0x0e8, 0x06),
    (0x164, 0x30),
    (0x0f4, 0x07),
    (0x078, 0x36),
    (0x074, 0x16),
    (0x070, 0x06),
    (0x088, 0x34),
    (0x090, 0x00),
    (0x094, 0xc0),
    (0x174, 0x12),
    (0x0a0, 0x3f),
    (0x0a4, 0x00),
    (0x140, 0x00),
    (0x0bc, 0x0a),
    (0x07c, 0x14),
    (0x13c, 0x00),
    (0x0dc, 0x17),
    (0x170, 0x0f),
];

const V6_RATES: [[(usize, u8); 14]; 4] = [
    [
        (0x03c, 0x05),
        (0x088, 0x34),
        (0x120, 0x04),
        (0x098, 0x0b),
        (0x080, 0x37),
        (0x084, 0x04),
        (0x058, 0x71),
        (0x05c, 0x0c),
        (0x0c0, 0x01),
        (0x0c4, 0x00),
        (0x0cc, 0x6b),
        (0x0d0, 0x02),
        (0x060, 0x92),
        (0x064, 0x01),
    ],
    [
        (0x03c, 0x03),
        (0x088, 0x34),
        (0x120, 0x08),
        (0x098, 0x0b),
        (0x080, 0x07),
        (0x084, 0x07),
        (0x058, 0x71),
        (0x05c, 0x0c),
        (0x0c0, 0x01),
        (0x0c4, 0x00),
        (0x0cc, 0x6b),
        (0x0d0, 0x02),
        (0x060, 0x92),
        (0x064, 0x01),
    ],
    [
        (0x03c, 0x01),
        (0x088, 0x46),
        (0x120, 0x08),
        (0x098, 0x05),
        (0x080, 0x0f),
        (0x084, 0x0e),
        (0x058, 0x97),
        (0x05c, 0x10),
        (0x0c0, 0x01),
        (0x0c4, 0x00),
        (0x0cc, 0x6b),
        (0x0d0, 0x02),
        (0x060, 0x18),
        (0x064, 0x02),
    ],
    [
        (0x03c, 0x00),
        (0x088, 0x34),
        (0x120, 0x08),
        (0x098, 0x0b),
        (0x080, 0x17),
        (0x084, 0x15),
        (0x058, 0x71),
        (0x05c, 0x0c),
        (0x0c0, 0x01),
        (0x0c4, 0x00),
        (0x0cc, 0x6b),
        (0x0d0, 0x02),
        (0x060, 0x92),
        (0x064, 0x01),
    ],
];

const V6_TX: [(usize, u8); 10] = [
    (0x0b0, 0x40),
    (0x020, 0x00),
    (0x0e4, 0xff),
    (0x008, 0x0f),
    (0x01c, 0x03),
    (0x0ac, 0x0f),
    (0x054, 0x00),
    (0x030, 0x11),
    (0x034, 0x11),
    (0x0d8, 0x01),
];

fn rate_index(rate_khz: u32) -> Option<usize> {
    RATES.iter().position(|&rate| rate == rate_khz)
}

/// The VCO divider setting and the frequency the divider hands the pixel clock, in kHz, at
/// link rate `rate_khz`.
pub fn vco_divider(rate_khz: u32) -> Option<(u32, u64)> {
    match rate_khz {
        162_000 => Some((1, 810_000)),
        270_000 => Some((1, 1_350_000)),
        540_000 => Some((2, 1_350_000)),
        810_000 => Some((0, 1_350_000)),
        _ => None,
    }
}

/// What the USB-C port controller reported about the plug behind the PHY (#230): its
/// orientation and the lanes the DisplayPort pin assignment gives DisplayPort (four for pin
/// assignments C and E, two beside USB3 for D and F).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeCPlug {
    pub reversed: bool,
    pub lanes: u32,
}

/// The PHY, through its register window in `regs`, and the plug the port controller reported,
/// when it did. `exclusively` runs its argument while USB3's driver leaves the registers both
/// share alone.
#[derive(Debug)]
pub struct QmpDpPhy<R: RegisterIo> {
    pub regs: R,
    pub version: Version,
    pub plug: Option<TypeCPlug>,
    pub exclusively: fn(&mut dyn FnMut()),
}

impl<R: RegisterIo> QmpDpPhy<R> {
    fn layout(&self) -> &'static Layout {
        self.version.layout()
    }

    fn set_bits(&self, register: usize, bits: u32) {
        let value = self.regs.read32(register);
        self.regs.write32(register, value | bits);
    }

    fn clear_bits(&self, register: usize, bits: u32) {
        let value = self.regs.read32(register);
        self.regs.write32(register, value & !bits);
    }

    fn dp_phy(&self, register: usize, value: u32) {
        self.regs.write32(self.layout().dp_phy + register, value);
    }

    fn serdes(&self, register: usize, value: u32) {
        self.regs.write32(self.layout().serdes + register, value);
    }

    fn each_tx(&self, register: usize, value: u32) {
        for tx in self.layout().tx {
            self.regs.write32(tx + register, value);
        }
    }

    fn poll(&self, register: usize, bit: u32, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        loop {
            if self.regs.read32(register) & bit != 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Whether the firmware left USB3 running on the PHY, which leaves DisplayPort two lanes.
    pub fn usb3_running(&self) -> bool {
        self.regs.read32(PHY_MODE) & USB3_MODE != 0
            && self.regs.read32(RESET_OVERRIDE) & USB3_IN_RESET == 0
    }

    fn shares_with_usb3(&self) -> bool {
        self.usb3_running() && self.plug.is_none_or(|plug| plug.lanes < 4)
    }

    /// The most lanes DisplayPort gets: what the plug's pin assignment gives, otherwise two
    /// beside a running USB3 and four without.
    pub fn most_lanes(&self) -> u32 {
        if let Some(plug) = self.plug {
            return plug.lanes;
        }
        match self.usb3_running() {
            true => 2,
            false => 4,
        }
    }

    /// Whether the firmware chose the reversed Type-C orientation.
    pub fn firmware_reversed(&self) -> bool {
        let select = self.regs.read32(TYPEC_CONTROL);
        select & PORT_SELECT_BY_SOFTWARE != 0 && select & PORT_SELECT_REVERSED != 0
    }

    /// The plug's orientation: the port controller's report, otherwise the firmware's choice.
    pub fn reversed(&self) -> bool {
        self.plug
            .map_or_else(|| self.firmware_reversed(), |plug| plug.reversed)
    }

    /// Whether the orientation is known for sure: the port controller reported it, or USB3
    /// already runs on the lanes the firmware chose.
    pub fn orientation_known(&self) -> bool {
        self.plug.is_some() || self.usb3_running()
    }

    fn take_display_port(&self, reversed: bool) {
        (self.exclusively)(&mut || self.take_lanes(reversed));
    }

    fn take_lanes(&self, reversed: bool) {
        if self.shares_with_usb3() {
            self.regs.write32(PHY_MODE, USB3_MODE | DP_MODE);
            self.clear_bits(RESET_OVERRIDE, DP_RESET);
            return;
        }
        self.set_bits(POWER_DOWN_CONTROL, SOFTWARE_POWER_DOWN);
        self.set_bits(RESET_OVERRIDE, DP_RESET | USB3_RESET);
        let mut select = PORT_SELECT_BY_SOFTWARE;
        if reversed {
            select |= PORT_SELECT_REVERSED;
        }
        self.regs.write32(TYPEC_CONTROL, select);
        self.regs.write32(PHY_MODE, DP_MODE);
        self.clear_bits(RESET_OVERRIDE, DP_RESET);
        self.clear_bits(SWI_CONTROL, 0x3);
        self.clear_bits(SOFTWARE_RESET, 1);
    }

    /// Gives DisplayPort its lanes and powers the bias and AUX channel up, so the controller's
    /// AUX transactions reach the sink. `pause` waits the microseconds it is given.
    pub fn power_up_aux(&self, pause: &mut dyn FnMut(u32)) {
        let layout = self.layout();
        self.take_display_port(self.reversed());
        let down = POWERED | AUX_POWERED | PLL_POWERED | CLAMP;
        match self.version {
            Version::Three => {
                self.dp_phy(POWER_CONTROL, down);
                self.serdes(layout.bias, 0x1b);
                self.dp_phy(POWER_CONTROL, PSR_POWERED);
                self.dp_phy(POWER_CONTROL, down | LANES_0_1_POWERED | LANES_2_3_POWERED);
                self.serdes(layout.bias, 0x3f);
            }
            _ => {
                self.dp_phy(POWER_CONTROL, down | PSR_POWERED);
                self.serdes(layout.bias, AUX_BIAS);
            }
        }
        let aux = [
            0x00,
            V3_AUX_CONFIG_1[0],
            layout.aux_config_2,
            0x00,
            0x0a,
            0x26,
            0x0a,
            0x03,
            layout.aux_config_8,
            0x03,
        ];
        for (index, value) in aux.into_iter().enumerate() {
            self.dp_phy(AUX_CONFIGS + 4 * index, value);
        }
        self.dp_phy(layout.aux_interrupt_mask, AUX_ERRORS);
        pause(20_000);
    }

    /// Steps the version 3 PHY's AUX receiver through its settings after failed AUX attempt
    /// `attempt`; later versions need none.
    pub fn calibrate_aux(&self, attempt: usize) {
        if self.version == Version::Three {
            let setting = V3_AUX_CONFIG_1[(attempt + 1) % V3_AUX_CONFIG_1.len()];
            self.dp_phy(AUX_CONFIGS + 4, setting);
        }
    }

    fn levels(&self, rate_khz: u32, swing: u8, pre_emphasis: u8) -> Option<(u32, u32)> {
        let layout = self.layout();
        let (swings, emphases) = match rate_khz > 270_000 {
            false => (layout.swing_low, layout.emphasis_low),
            true => (layout.swing_high, layout.emphasis_high),
        };
        let row = usize::from(swing.min(3));
        let column = usize::from(pre_emphasis.min(3));
        let (swing, emphasis) = (swings[row][column], emphases[row][column]);
        if swing == UNREACHED || emphasis == UNREACHED {
            return None;
        }
        Some((
            u32::from(swing) | LEVEL_FROM_REGISTER,
            u32::from(emphasis) | LEVEL_FROM_REGISTER,
        ))
    }

    /// Drives every lane at `swing` and `pre_emphasis` (0 to 3 each) for link rate `rate_khz`:
    /// whether the pair is one the PHY reaches.
    pub fn set_drive(&self, rate_khz: u32, swing: u8, pre_emphasis: u8) -> bool {
        let Some((swing, emphasis)) = self.levels(rate_khz, swing, pre_emphasis) else {
            return false;
        };
        let layout = self.layout();
        self.each_tx(layout.drive, swing);
        self.each_tx(layout.post_emphasis, emphasis);
        true
    }

    fn lane_power(lanes: u32, reversed: bool) -> (u32, u32) {
        let mut power = POWERED | AUX_POWERED | PLL_POWERED | CLAMP;
        if lanes == 4 || reversed {
            power |= LANES_0_1_POWERED;
        }
        if lanes == 4 || !reversed {
            power |= LANES_2_3_POWERED;
        }
        let mode = match reversed {
            true => REVERSED_LANES,
            false => NORMAL_LANES,
        };
        (power, mode)
    }

    fn lane_drivers(&self, lanes: u32, reversed: bool) -> [(u32, u32); 2] {
        if self.version == Version::Three {
            let pair = match lanes {
                1 => (0x13, 0x3e),
                _ => (0x10, 0x3f),
            };
            return [pair, pair];
        }
        match (lanes, reversed) {
            (1, false) => [(0x10, 0x15), (0x13, 0x3e)],
            (1, true) => [(0x13, 0x3e), (0x10, 0x15)],
            (2, false) => [(0x10, 0x15), (0x10, 0x3f)],
            (2, true) => [(0x10, 0x3f), (0x10, 0x15)],
            _ => [(0x10, 0x3f), (0x10, 0x3f)],
        }
    }

    fn set_lane_drivers(&self, lanes: u32, reversed: bool) {
        let layout = self.layout();
        let drivers = self.lane_drivers(lanes, reversed);
        for (tx, (driver, bias)) in layout.tx.into_iter().zip(drivers) {
            self.regs.write32(tx + layout.driver_enable, driver);
            self.regs.write32(tx + layout.transceiver_bias, bias);
        }
    }

    fn start_pll(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let layout = self.layout();
        for value in [0x01, 0x05, 0x01, 0x09] {
            self.dp_phy(CONFIG, value);
        }
        self.serdes(layout.reset_state_machine, 0x20);
        if !self.poll(layout.serdes + layout.ready, 1 << 0, keep_waiting) {
            return false;
        }
        if let Some(status) = layout.common_status {
            let common = layout.serdes + status;
            let settled =
                self.poll(common, 1 << 0, keep_waiting) && self.poll(common, 1 << 1, keep_waiting);
            if !settled {
                return false;
            }
        }
        self.dp_phy(CONFIG, 0x19);
        let status = layout.dp_phy + layout.status;
        if layout.common_status.is_some() && !self.poll(status, 1 << 0, keep_waiting) {
            return false;
        }
        self.poll(status, 1 << 1, keep_waiting)
    }

    fn restart_link(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        self.dp_phy(CONFIG, 0x18);
        pause(2000);
        self.dp_phy(CONFIG, 0x19);
        let layout = self.layout();
        self.poll(layout.dp_phy + layout.status, 1 << 1, keep_waiting)
    }

    /// Brings the link up at `rate_khz` (one of [`RATES`]) on `lanes` lanes (1, 2 or 4), the
    /// plug `reversed` or not: whether the PLL locked and the PHY came up before `keep_waiting`
    /// gave up. `pause` waits the microseconds it is given.
    pub fn set_link(
        &self,
        rate_khz: u32,
        lanes: u32,
        reversed: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        let (Some(index), Some((divider, _))) = (rate_index(rate_khz), vco_divider(rate_khz))
        else {
            return false;
        };
        let layout = self.layout();
        if !self.shares_with_usb3() {
            self.take_display_port(reversed);
        }
        let serdes_values = layout.serdes_values.iter().chain(layout.rate_values[index]);
        for &(register, value) in serdes_values {
            self.serdes(register, u32::from(value));
        }
        for &(register, value) in layout.tx_values {
            self.each_tx(register, u32::from(value));
        }
        if self.version != Version::Three {
            self.each_tx(layout.drive, DEFAULT_DRIVE);
            self.each_tx(layout.post_emphasis, DEFAULT_POST_EMPHASIS);
        }
        self.set_drive(rate_khz, 0, 0);
        if self.version == Version::Three {
            self.set_lane_drivers(lanes, reversed);
        } else {
            self.dp_phy(CONFIG_1, 0x0f);
        }
        let (power, mode) = Self::lane_power(lanes, reversed);
        self.dp_phy(POWER_CONTROL, power);
        self.dp_phy(LANE_MODE, mode);
        if self.version != Version::Three {
            self.dp_phy(AUX_CONFIGS + 4, V3_AUX_CONFIG_1[0]);
            self.dp_phy(AUX_CONFIGS + 8, layout.aux_config_2);
        }
        self.dp_phy(layout.lanes_0_1, 0x05);
        self.dp_phy(layout.lanes_2_3, 0x05);
        self.dp_phy(layout.vco_divider, divider);
        if self.version == Version::Three {
            self.dp_phy(AUX_CONFIGS + 8, 0x04);
        }
        if !self.start_pll(keep_waiting) {
            return false;
        }
        if self.version == Version::Three {
            return self.restart_link(keep_waiting, pause);
        }
        self.set_lane_drivers(lanes, reversed);
        if !self.restart_link(keep_waiting, pause) {
            return false;
        }
        self.each_tx(layout.polarity, POSITIVE_POLARITY);
        self.each_tx(layout.drive, DEFAULT_DRIVE);
        self.each_tx(layout.post_emphasis, DEFAULT_POST_EMPHASIS);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn each_compatible_has_a_version_and_each_rate_a_divider() {
        for compatible in COMPATIBLE {
            assert!(Version::of_compatible(compatible).is_some());
        }
        for rate in RATES {
            assert!(vco_divider(rate).is_some());
        }
        assert_eq!(vco_divider(540_000), Some((2, 1_350_000)));
        assert_eq!(Version::of_compatible(b"qcom,sc8280xp-edp-phy"), None);
    }

    #[test]
    fn display_port_joins_a_running_usb3_on_two_lanes() {
        let regs = FakeRegs::default();
        regs.script_reads(PHY_MODE, &[USB3_MODE; 4]);
        let phy = QmpDpPhy {
            regs,
            version: Version::Six,
            plug: None,
            exclusively: |work| work(),
        };
        assert_eq!(phy.most_lanes(), 2);
        phy.power_up_aux(&mut |_| {});
        let writes = phy.regs.writes();
        assert!(writes.contains(&(PHY_MODE, USB3_MODE | DP_MODE)));
        assert!(
            !writes
                .iter()
                .any(|&(register, _)| register == TYPEC_CONTROL)
        );
        assert!(writes.contains(&(0x2000 + 0x0dc, 0x17)));
        assert!(writes.contains(&(0x2200 + AUX_CONFIGS + 8 * 4, 0xb7)));
    }

    #[test]
    fn the_port_controllers_plug_wins_over_the_firmwares_choice() {
        let regs = FakeRegs::default();
        regs.script_reads(PHY_MODE, &[USB3_MODE; 8]);
        let phy = QmpDpPhy {
            regs,
            version: Version::Six,
            plug: Some(TypeCPlug {
                reversed: true,
                lanes: 4,
            }),
            exclusively: |work| work(),
        };
        assert_eq!(phy.most_lanes(), 4);
        assert!(phy.reversed());
        assert!(phy.orientation_known());
        phy.power_up_aux(&mut |_| {});
        let select = PORT_SELECT_BY_SOFTWARE | PORT_SELECT_REVERSED;
        assert!(phy.regs.writes().contains(&(TYPEC_CONTROL, select)));
        assert!(phy.regs.writes().contains(&(PHY_MODE, DP_MODE)));
    }

    #[test]
    fn a_reversed_plug_swaps_the_lanes_and_powers_lanes_0_and_1() {
        assert_eq!(
            QmpDpPhy::<FakeRegs>::lane_power(2, true),
            (
                POWERED | AUX_POWERED | PLL_POWERED | CLAMP | LANES_0_1_POWERED,
                REVERSED_LANES
            )
        );
        let (power, mode) = QmpDpPhy::<FakeRegs>::lane_power(4, false);
        let both = LANES_0_1_POWERED | LANES_2_3_POWERED;
        assert_eq!(power & both, both);
        assert_eq!(mode, NORMAL_LANES);
    }

    #[test]
    fn drive_levels_carry_the_register_mux_bit_and_refuse_unreached_pairs() {
        let phy = QmpDpPhy {
            regs: FakeRegs::default(),
            version: Version::Three,
            plug: None,
            exclusively: |work| work(),
        };
        assert!(phy.set_drive(162_000, 1, 1));
        let swing = (0x2200 + 0x01c, 0x1e | LEVEL_FROM_REGISTER);
        assert!(phy.regs.writes().contains(&swing));
        assert!(!phy.set_drive(810_000, 3, 1));
    }
}
