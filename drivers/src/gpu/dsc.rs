//! VESA Display Stream Compression (#232) as a panel takes it: from the panel's slices, bits
//! per component and compressed bits per pixel, the rate control's parameters (DSC 1.1's
//! pre-SCR values, the ones Qualcomm's encoders run), the derived offsets and delays, and the
//! 128-byte picture parameter set the panel is sent before compressed frames. An HDMI 2.1 sink
//! takes DSC 1.2 instead (#237), whose delays and offsets follow from the bits per pixel and
//! whose quantiser bounds are tabled for each.

/// What a panel's DSC decoder takes: its slices, the bits per component of the picture and the
/// whole bits per pixel it is sent at, its DSC minor version and whether block prediction is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DscPanel {
    pub slice_width: u32,
    pub slice_height: u32,
    pub slice_count: u32,
    pub bits_per_component: u32,
    pub bits_per_pixel: u32,
    pub version_minor: u8,
    pub block_prediction: bool,
    /// Whether the panel wants the DCS compression mode command after the parameter set.
    pub compression_mode_command: bool,
}

/// One of the fifteen rate-control ranges: its quantiser bounds and its bits-per-group offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Range {
    pub min_qp: u8,
    pub max_qp: u8,
    pub bpg_offset: i8,
}

/// Everything the encoder and the panel's decoder agree on for one picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dsc {
    pub panel: DscPanel,
    pub width: u32,
    pub height: u32,
    /// Bits per pixel in sixteenths, as the PPS carries it.
    pub bits_per_pixel_x16: u32,
    pub line_buffer_depth: u32,
    pub chunk_bytes: u32,
    pub initial_transmit_delay: u32,
    pub initial_decode_delay: u32,
    pub initial_scale: u32,
    pub scale_increment_interval: u32,
    pub scale_decrement_interval: u32,
    pub first_line_bpg_offset: u32,
    pub next_line_bpg_offset: u32,
    pub slice_bpg_offset: u32,
    pub initial_offset: u32,
    pub final_offset: u32,
    pub flatness_min_qp: u32,
    pub flatness_max_qp: u32,
    pub model_size: u32,
    pub quant_increment_limits: (u32, u32),
    pub buffer_thresholds: [u32; THRESHOLDS],
    pub ranges: [Range; RANGES],
}

/// The rate-control ranges.
pub const RANGES: usize = 15;
/// The rate buffer's thresholds between them.
pub const THRESHOLDS: usize = RANGES - 1;
/// The rate-control edge factor every encoder uses.
pub const EDGE_FACTOR: u32 = 6;
/// The rate-control target offsets, high and low.
pub const TARGET_OFFSETS: (u32, u32) = (3, 3);
/// The bytes of a picture parameter set.
pub const PPS_BYTES: usize = 128;

const MODEL_SIZE: u32 = 8192;
const PIXELS_PER_GROUP: u32 = 3;
const SCALE_DECREMENT_INTERVAL_MAX: u32 = 4095;
const BUFFER_THRESHOLDS: [u32; THRESHOLDS] = [
    896, 1792, 2688, 3584, 4480, 5376, 6272, 6720, 7168, 7616, 7744, 7872, 8000, 8064,
];

struct RateControl {
    bits_per_pixel: u32,
    bits_per_component: u32,
    transmit_delay: u32,
    first_line_offset: u32,
    initial_offset: u32,
    flatness: (u32, u32),
    limits: (u32, u32),
    ranges: [(u8, u8, i8); RANGES],
}

const HDMI_LINE_BUFFER_DEPTH: u32 = 11;
const HDMI_FIRST_LINE_OFFSET: u32 = 15;
const RATE_BUFFER_HALF: u32 = 4096;
const HDMI_FLATNESS: (u32, u32) = (3, 12);
const HDMI_LIMITS: (u32, u32) = (11, 11);
const HDMI_BPG_OFFSETS: [i8; RANGES] = [
    2, 0, 0, -2, -4, -6, -8, -8, -8, -10, -10, -10, -12, -12, -12,
];
const HDMI_LEAST_QP: [u8; RANGES] = [0, 0, 1, 1, 3, 3, 3, 3, 3, 3, 5, 5, 5, 7, 10];

struct HdmiQuantisers {
    bits_per_pixel: u32,
    initial_offset: u32,
    last_least: u8,
    most: [u8; RANGES],
}

const HDMI_QUANTISERS: [HdmiQuantisers; 4] = [
    HdmiQuantisers {
        bits_per_pixel: 9,
        initial_offset: 5888,
        last_least: 12,
        most: [3, 4, 5, 6, 7, 7, 7, 8, 9, 9, 10, 10, 11, 11, 13],
    },
    HdmiQuantisers {
        bits_per_pixel: 10,
        initial_offset: 5632,
        last_least: 11,
        most: [3, 4, 5, 6, 7, 7, 7, 8, 9, 9, 10, 10, 11, 11, 12],
    },
    HdmiQuantisers {
        bits_per_pixel: 11,
        initial_offset: 3840,
        last_least: 10,
        most: [2, 4, 5, 6, 7, 7, 7, 8, 8, 9, 9, 9, 10, 10, 11],
    },
    HdmiQuantisers {
        bits_per_pixel: 12,
        initial_offset: 2048,
        last_least: 10,
        most: [2, 3, 4, 5, 6, 6, 7, 8, 8, 9, 9, 9, 9, 10, 11],
    },
];

impl HdmiQuantisers {
    fn rate_control(&self, bits_per_component: u32) -> RateControl {
        let mut ranges = [(0, 0, 0); RANGES];
        for (index, range) in ranges.iter_mut().enumerate() {
            let least = match index == RANGES - 1 {
                true => self.last_least,
                false => HDMI_LEAST_QP[index],
            };
            *range = (least, self.most[index], HDMI_BPG_OFFSETS[index]);
        }
        let half = self.bits_per_pixel / 2;
        RateControl {
            bits_per_pixel: self.bits_per_pixel,
            bits_per_component,
            transmit_delay: (RATE_BUFFER_HALF + half) / self.bits_per_pixel,
            first_line_offset: HDMI_FIRST_LINE_OFFSET,
            initial_offset: self.initial_offset,
            flatness: HDMI_FLATNESS,
            limits: HDMI_LIMITS,
            ranges,
        }
    }
}

const PRE_SCR: [RateControl; 11] = [
    RateControl {
        bits_per_pixel: 6,
        bits_per_component: 8,
        transmit_delay: 683,
        first_line_offset: 15,
        initial_offset: 6144,
        flatness: (3, 13),
        limits: (11, 11),
        ranges: [
            (0, 2, 0),
            (1, 4, -2),
            (3, 6, -2),
            (4, 6, -4),
            (5, 7, -6),
            (5, 7, -6),
            (6, 7, -6),
            (6, 8, -8),
            (7, 9, -8),
            (8, 10, -10),
            (9, 11, -10),
            (10, 12, -12),
            (10, 13, -12),
            (12, 14, -12),
            (15, 15, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 8,
        bits_per_component: 8,
        transmit_delay: 512,
        first_line_offset: 12,
        initial_offset: 6144,
        flatness: (3, 12),
        limits: (11, 11),
        ranges: [
            (0, 4, 2),
            (0, 4, 0),
            (1, 5, 0),
            (1, 6, -2),
            (3, 7, -4),
            (3, 7, -6),
            (3, 7, -8),
            (3, 8, -8),
            (3, 9, -8),
            (3, 10, -10),
            (5, 11, -10),
            (5, 12, -12),
            (5, 13, -12),
            (7, 13, -12),
            (13, 15, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 8,
        bits_per_component: 10,
        transmit_delay: 512,
        first_line_offset: 12,
        initial_offset: 6144,
        flatness: (7, 16),
        limits: (15, 15),
        ranges: [
            (0, 4, 2),
            (4, 8, 0),
            (5, 9, 0),
            (5, 10, -2),
            (7, 11, -4),
            (7, 11, -6),
            (7, 11, -8),
            (7, 12, -8),
            (7, 13, -8),
            (7, 14, -10),
            (9, 15, -10),
            (9, 16, -12),
            (9, 17, -12),
            (11, 17, -12),
            (17, 19, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 8,
        bits_per_component: 12,
        transmit_delay: 512,
        first_line_offset: 12,
        initial_offset: 6144,
        flatness: (11, 20),
        limits: (19, 19),
        ranges: [
            (0, 12, 2),
            (4, 12, 0),
            (9, 13, 0),
            (9, 14, -2),
            (11, 15, -4),
            (11, 15, -6),
            (11, 15, -8),
            (11, 16, -8),
            (11, 17, -8),
            (11, 18, -10),
            (13, 19, -10),
            (13, 20, -12),
            (13, 21, -12),
            (15, 21, -12),
            (21, 23, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 10,
        bits_per_component: 8,
        transmit_delay: 410,
        first_line_offset: 12,
        initial_offset: 5632,
        flatness: (3, 12),
        limits: (11, 11),
        ranges: [
            (0, 3, 2),
            (0, 4, 0),
            (1, 5, 0),
            (2, 6, -2),
            (3, 7, -4),
            (3, 7, -6),
            (3, 7, -8),
            (3, 8, -8),
            (3, 9, -8),
            (3, 9, -10),
            (5, 10, -10),
            (5, 11, -10),
            (5, 12, -12),
            (7, 13, -12),
            (13, 15, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 10,
        bits_per_component: 10,
        transmit_delay: 410,
        first_line_offset: 12,
        initial_offset: 5632,
        flatness: (7, 16),
        limits: (15, 15),
        ranges: [
            (0, 7, 2),
            (4, 8, 0),
            (5, 9, 0),
            (6, 10, -2),
            (7, 11, -4),
            (7, 11, -6),
            (7, 11, -8),
            (7, 12, -8),
            (7, 13, -8),
            (7, 13, -10),
            (9, 14, -10),
            (9, 15, -10),
            (9, 16, -12),
            (11, 17, -12),
            (17, 19, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 10,
        bits_per_component: 12,
        transmit_delay: 410,
        first_line_offset: 12,
        initial_offset: 5632,
        flatness: (11, 20),
        limits: (19, 19),
        ranges: [
            (0, 11, 2),
            (4, 12, 0),
            (9, 13, 0),
            (10, 14, -2),
            (11, 15, -4),
            (11, 15, -6),
            (11, 15, -8),
            (11, 16, -8),
            (11, 17, -8),
            (11, 17, -10),
            (13, 18, -10),
            (13, 19, -10),
            (13, 20, -12),
            (15, 21, -12),
            (21, 23, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 12,
        bits_per_component: 8,
        transmit_delay: 341,
        first_line_offset: 15,
        initial_offset: 2048,
        flatness: (3, 12),
        limits: (11, 11),
        ranges: [
            (0, 2, 2),
            (0, 4, 0),
            (1, 5, 0),
            (1, 6, -2),
            (3, 7, -4),
            (3, 7, -6),
            (3, 7, -8),
            (3, 8, -8),
            (3, 9, -8),
            (3, 10, -10),
            (5, 11, -10),
            (5, 12, -12),
            (5, 13, -12),
            (7, 13, -12),
            (13, 15, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 12,
        bits_per_component: 10,
        transmit_delay: 341,
        first_line_offset: 15,
        initial_offset: 2048,
        flatness: (7, 16),
        limits: (15, 15),
        ranges: [
            (0, 2, 2),
            (2, 5, 0),
            (3, 7, 0),
            (4, 8, -2),
            (6, 9, -4),
            (7, 10, -6),
            (7, 11, -8),
            (7, 12, -8),
            (7, 13, -8),
            (7, 14, -10),
            (9, 15, -10),
            (9, 16, -12),
            (9, 17, -12),
            (11, 17, -12),
            (17, 19, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 12,
        bits_per_component: 12,
        transmit_delay: 341,
        first_line_offset: 15,
        initial_offset: 2048,
        flatness: (11, 20),
        limits: (19, 19),
        ranges: [
            (0, 6, 2),
            (4, 9, 0),
            (7, 11, 0),
            (8, 12, -2),
            (10, 13, -4),
            (11, 14, -6),
            (11, 15, -8),
            (11, 16, -8),
            (11, 17, -8),
            (11, 18, -10),
            (13, 19, -10),
            (13, 20, -12),
            (13, 21, -12),
            (15, 21, -12),
            (21, 23, -12),
        ],
    },
    RateControl {
        bits_per_pixel: 15,
        bits_per_component: 8,
        transmit_delay: 273,
        first_line_offset: 15,
        initial_offset: 2048,
        flatness: (3, 12),
        limits: (11, 11),
        ranges: [
            (0, 0, 10),
            (0, 1, 8),
            (0, 1, 6),
            (0, 2, 4),
            (1, 2, 2),
            (1, 3, 0),
            (1, 4, -2),
            (2, 4, -4),
            (3, 4, -6),
            (3, 5, -8),
            (4, 6, -10),
            (5, 7, -10),
            (5, 8, -12),
            (7, 13, -12),
            (13, 15, -12),
        ],
    },
];

/// The picture `width` by `height` compressed as `panel` takes it, with the rate control
/// derived from DSC 1.1's pre-SCR parameters; `None` for bits per pixel and component the
/// parameters do not cover, or slices that do not fit.
pub fn configure(panel: &DscPanel, width: u32, height: u32) -> Option<Dsc> {
    let control = PRE_SCR.iter().find(|control| {
        control.bits_per_pixel == panel.bits_per_pixel
            && control.bits_per_component == panel.bits_per_component
    })?;
    derive(panel, control, (width, height))
}

/// The picture `width` by `height` compressed as an HDMI 2.1 sink takes it, `panel` holding the
/// slices chosen for it, with DSC 1.2's rate control for 8 bits a component and 9 to 12 bits a
/// pixel; `None` for others, or slices that do not fit.
pub fn configure_for_hdmi(panel: &DscPanel, width: u32, height: u32) -> Option<Dsc> {
    if panel.bits_per_component != 8 {
        return None;
    }
    let quantisers = HDMI_QUANTISERS
        .iter()
        .find(|row| row.bits_per_pixel == panel.bits_per_pixel)?;
    let control = quantisers.rate_control(panel.bits_per_component);
    let dsc = derive(panel, &control, (width, height))?;
    Some(Dsc {
        line_buffer_depth: HDMI_LINE_BUFFER_DEPTH,
        ..dsc
    })
}

fn derive(panel: &DscPanel, control: &RateControl, (width, height): (u32, u32)) -> Option<Dsc> {
    if panel.slice_width == 0 || panel.slice_height == 0 || panel.slice_count == 0 {
        return None;
    }
    let bits_per_pixel = panel.bits_per_pixel << 4;
    let bits_per_component = panel.bits_per_component;
    let mux_word_size = if bits_per_component <= 10 { 48 } else { 64 };
    let groups_per_line = panel.slice_width.div_ceil(PIXELS_PER_GROUP);
    let chunk_bytes = (panel.slice_width * bits_per_pixel).div_ceil(8 * 16);
    let mut extra_mux_bits = 3 * (mux_word_size + (4 * bits_per_component + 4) - 2);
    let slice_bits = 8 * chunk_bytes * panel.slice_height;
    while extra_mux_bits > 0 && (slice_bits - extra_mux_bits) % mux_word_size != 0 {
        extra_mux_bits -= 1;
    }
    let mut initial_scale = 8 * MODEL_SIZE / (MODEL_SIZE - control.initial_offset);
    if groups_per_line + 8 < initial_scale {
        initial_scale = groups_per_line + 8;
    }
    let scale_decrement_interval = match initial_scale > 8 {
        true => groups_per_line / (initial_scale - 8),
        false => SCALE_DECREMENT_INTERVAL_MAX,
    };
    let transmit_bits = (control.transmit_delay * bits_per_pixel + 8) / 16;
    let final_offset = (MODEL_SIZE + extra_mux_bits).checked_sub(transmit_bits)?;
    if final_offset >= MODEL_SIZE {
        return None;
    }
    let final_scale = MODEL_SIZE * 8 / (MODEL_SIZE - final_offset);
    let next_line_bpg_offset = match panel.slice_height > 1 {
        true => (control.first_line_offset << 11).div_ceil(panel.slice_height - 1),
        false => 0,
    };
    let groups_total = groups_per_line * panel.slice_height;
    let slice_bpg_offset =
        ((MODEL_SIZE - control.initial_offset + extra_mux_bits) << 11).div_ceil(groups_total);
    let scale_increment_interval = match final_scale > 9 {
        true => {
            (final_offset << 11) / ((next_line_bpg_offset + slice_bpg_offset) * (final_scale - 9))
        }
        false => 0,
    };
    let minimum_buffer = MODEL_SIZE - control.initial_offset
        + (control.transmit_delay * bits_per_pixel).div_ceil(16)
        + groups_per_line * control.first_line_offset;
    let decoder_delay = (minimum_buffer * 16).div_ceil(bits_per_pixel);
    let mut buffer_thresholds = BUFFER_THRESHOLDS.map(|threshold| threshold >> 6);
    if panel.bits_per_pixel == 6 {
        buffer_thresholds[12] = 7936 >> 6;
        buffer_thresholds[13] = 8000 >> 6;
    }
    Some(Dsc {
        panel: *panel,
        width,
        height,
        bits_per_pixel_x16: bits_per_pixel,
        line_buffer_depth: bits_per_component + 1,
        chunk_bytes,
        initial_transmit_delay: control.transmit_delay,
        initial_decode_delay: decoder_delay - control.transmit_delay,
        initial_scale,
        scale_increment_interval,
        scale_decrement_interval,
        first_line_bpg_offset: control.first_line_offset,
        next_line_bpg_offset,
        slice_bpg_offset,
        initial_offset: control.initial_offset,
        final_offset,
        flatness_min_qp: control.flatness.0,
        flatness_max_qp: control.flatness.1,
        model_size: MODEL_SIZE,
        quant_increment_limits: control.limits,
        buffer_thresholds,
        ranges: control.ranges.map(|(min_qp, max_qp, bpg_offset)| Range {
            min_qp,
            max_qp,
            bpg_offset,
        }),
    })
}

impl Dsc {
    /// The flatness detection threshold: 2 at 8 bits a component, doubling with each bit.
    pub fn flatness_threshold(&self) -> u32 {
        2 << (self.panel.bits_per_component - 8)
    }

    /// The lines the encoder buffers before it sends (Qualcomm's rule): the sub-stream
    /// multiplexer's delay, the initial transmit delay and the encoder's own pipeline, in
    /// lines of a slice, plus one in command mode; `encoders` share the picture's width.
    pub fn initial_lines(&self, command_mode: bool, encoders: u32) -> u32 {
        let multiplexer_delay = if self.panel.bits_per_component < 10 {
            84
        } else {
            92
        };
        let mut pixels = multiplexer_delay * 3 + self.initial_transmit_delay + 47;
        if self.width / encoders.max(1) / self.panel.slice_width > 1 {
            pixels += multiplexer_delay * 3;
        }
        pixels.div_ceil(self.panel.slice_width) + u32::from(command_mode)
    }

    /// The picture parameter set, as `drm`'s and the spec's byte layout has it.
    pub fn pps(&self) -> [u8; PPS_BYTES] {
        let mut bytes = [0u8; PPS_BYTES];
        let put16 = |bytes: &mut [u8; PPS_BYTES], at: usize, value: u32| {
            bytes[at..at + 2].copy_from_slice(&(value as u16).to_be_bytes());
        };
        bytes[0] = 1 << 4 | (self.panel.version_minor & 0xf);
        bytes[3] = (self.panel.bits_per_component << 4 | self.line_buffer_depth) as u8;
        bytes[4] = ((self.bits_per_pixel_x16 >> 8) & 0x3) as u8
            | 1 << 4
            | u8::from(self.panel.block_prediction) << 5;
        bytes[5] = self.bits_per_pixel_x16 as u8;
        put16(&mut bytes, 6, self.height);
        put16(&mut bytes, 8, self.width);
        put16(&mut bytes, 10, self.panel.slice_height);
        put16(&mut bytes, 12, self.panel.slice_width);
        put16(&mut bytes, 14, self.chunk_bytes);
        put16(&mut bytes, 16, self.initial_transmit_delay & 0x3ff);
        put16(&mut bytes, 18, self.initial_decode_delay);
        bytes[21] = self.initial_scale as u8;
        put16(&mut bytes, 22, self.scale_increment_interval);
        put16(&mut bytes, 24, self.scale_decrement_interval & 0xfff);
        bytes[27] = self.first_line_bpg_offset as u8;
        put16(&mut bytes, 28, self.next_line_bpg_offset);
        put16(&mut bytes, 30, self.slice_bpg_offset);
        put16(&mut bytes, 32, self.initial_offset);
        put16(&mut bytes, 34, self.final_offset);
        bytes[36] = self.flatness_min_qp as u8;
        bytes[37] = self.flatness_max_qp as u8;
        put16(&mut bytes, 38, self.model_size);
        bytes[40] = EDGE_FACTOR as u8;
        bytes[41] = self.quant_increment_limits.0 as u8;
        bytes[42] = self.quant_increment_limits.1 as u8;
        bytes[43] = (TARGET_OFFSETS.1 | TARGET_OFFSETS.0 << 4) as u8;
        for (index, threshold) in self.buffer_thresholds.iter().enumerate() {
            bytes[44 + index] = *threshold as u8;
        }
        for (index, range) in self.ranges.iter().enumerate() {
            let value = u32::from(range.min_qp) << 11
                | u32::from(range.max_qp) << 6
                | (range.bpg_offset as u8 & 0x3f) as u32;
            put16(&mut bytes, 58 + index * 2, value);
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANEL: DscPanel = DscPanel {
        slice_width: 540,
        slice_height: 40,
        slice_count: 2,
        bits_per_component: 8,
        bits_per_pixel: 8,
        version_minor: 1,
        block_prediction: true,
        compression_mode_command: false,
    };

    #[test]
    fn an_hdmi_picture_gets_dsc_1_2_s_rate_control_at_each_bit_rate() {
        let expected = [
            (9, 455, 790, 28, 2247, 16, 170, 4337),
            (10, 410, 736, 25, 2480, 18, 187, 4332),
            (11, 372, 832, 15, 1760, 45, 307, 4340),
            (12, 341, 912, 10, 1481, 160, 426, 4340),
        ];
        for (bits_per_pixel, transmit, decode, scale, increment, decrement, slice, last) in expected
        {
            let panel = DscPanel {
                slice_width: 960,
                slice_height: 96,
                slice_count: 8,
                bits_per_pixel,
                version_minor: 2,
                ..PANEL
            };
            let dsc = configure_for_hdmi(&panel, 7680, 4320).unwrap();
            assert_eq!(dsc.chunk_bytes, 120 * bits_per_pixel);
            assert_eq!(dsc.initial_transmit_delay, transmit);
            assert_eq!(dsc.initial_decode_delay, decode);
            assert_eq!(dsc.initial_scale, scale);
            assert_eq!(dsc.scale_increment_interval, increment);
            assert_eq!(dsc.scale_decrement_interval, decrement);
            assert_eq!(dsc.next_line_bpg_offset, 324);
            assert_eq!(dsc.slice_bpg_offset, slice);
            assert_eq!(dsc.final_offset, last);
            assert_eq!(dsc.pps()[..4], [0x12, 0, 0, 0x8b]);
        }
        assert_eq!(configure_for_hdmi(&PANEL, 1080, 2400), None);
    }

    #[test]
    fn an_8_bit_8_bpp_picture_gets_the_spec_s_rate_control() {
        let dsc = configure(&PANEL, 1080, 2400).unwrap();
        assert_eq!(dsc.chunk_bytes, 540);
        assert_eq!(dsc.initial_transmit_delay, 512);
        assert_eq!(dsc.initial_scale, 32);
        assert_eq!(dsc.scale_decrement_interval, 180 / 24);
        assert_eq!(dsc.buffer_thresholds[0], 14);
        assert_eq!(
            dsc.ranges[0],
            Range {
                min_qp: 0,
                max_qp: 4,
                bpg_offset: 2
            }
        );
        let pps = dsc.pps();
        assert_eq!(pps[0], 0x11);
        assert_eq!(pps[3], 0x89);
        assert_eq!(pps[5], 128);
        assert_eq!(pps[6..10], [0x09, 0x60, 0x04, 0x38]);
        assert_eq!(pps[58..60], [0x01, 0x02]);
        assert_eq!(
            configure(
                &DscPanel {
                    bits_per_pixel: 9,
                    ..PANEL
                },
                1080,
                2400
            ),
            None
        );
    }
}
