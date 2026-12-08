//! Intel mode setting, the values (D447): a mode's transcoder timing registers, the
//! DisplayPort data and link M/N ratios that pace pixels over the link, and the display-9
//! (Skylake to Coffee Lake) PLL's link-rate code. Pure arithmetic, tested on the host; the
//! engine writes them ([`super::intel::DisplayEngine::set_mode`]).

use crate::edid::Timing;

/// The largest value an M or N register holds.
pub const MN_LIMIT: u32 = (1 << 24) - 1;
/// The transfer unit size DisplayPort pacing uses.
pub const TRANSFER_UNIT: u32 = 64;

/// The transcoder's timing registers for `timing`, each a pair of values less one packed
/// high and low: `HTOTAL`, `HBLANK`, `HSYNC`, `VTOTAL`, `VBLANK`, `VSYNC`, then the pipe's
/// `PIPESRC`.
pub fn timing_registers(timing: &Timing) -> [u32; 7] {
    let pair = |high: u32, low: u32| {
        (high.saturating_sub(1) & 0x1fff) << 16 | (low.saturating_sub(1) & 0x1fff)
    };
    let h_total = timing.width + timing.horizontal_blank;
    let v_total = timing.height + timing.vertical_blank;
    let h_sync_start = timing.width + timing.horizontal_sync_offset;
    let v_sync_start = timing.height + timing.vertical_sync_offset;
    [
        pair(h_total, timing.width),
        pair(h_total, timing.width),
        pair(h_sync_start + timing.horizontal_sync_width, h_sync_start),
        pair(v_total, timing.height),
        pair(v_total, timing.height),
        pair(v_sync_start + timing.vertical_sync_width, v_sync_start),
        pair(timing.width, timing.height),
    ]
}

fn reduced(mut m: u64, mut n: u64) -> (u32, u32) {
    while m > u64::from(MN_LIMIT) || n > u64::from(MN_LIMIT) {
        m >>= 1;
        n >>= 1;
    }
    (m as u32, n.max(1) as u32)
}

/// The data and link M/N for `pixel_khz` pixels at `bits_per_pixel` over `lanes` lanes whose
/// symbol clock is `link_khz` (a 2.7 Gbps lane's is 270,000 kHz): data M/N is the payload's
/// share of the link, link M/N the pixel clock over the symbol clock.
pub fn m_n(
    pixel_khz: u32,
    bits_per_pixel: u32,
    link_khz: u32,
    lanes: u32,
) -> ((u32, u32), (u32, u32)) {
    let data = reduced(
        u64::from(pixel_khz) * u64::from(bits_per_pixel),
        u64::from(link_khz) * u64::from(lanes.max(1)) * 8,
    );
    let link = reduced(u64::from(pixel_khz), u64::from(link_khz));
    (data, link)
}

/// The symbol clock in kHz of a lane at link rate code `rate` (DPCD `LINK_BW_SET`): the rate
/// over 10 bits for 8b/10b, over 32 bits for 128b/132b's UHBR rates.
pub fn symbol_clock_khz(rate: u8) -> Option<u32> {
    match rate {
        0x06 => Some(162_000),
        0x0a => Some(270_000),
        0x14 => Some(540_000),
        0x1e => Some(810_000),
        UHBR10 => Some(312_500),
        UHBR13_5 => Some(421_875),
        UHBR20 => Some(625_000),
        _ => None,
    }
}

const UHBR10: u8 = 0x01;
const UHBR13_5: u8 = 0x04;
const UHBR20: u8 = 0x02;

/// Whether link rate code `rate` is one of DisplayPort 2.0's 128b/132b rates.
pub fn is_uhbr(rate: u8) -> bool {
    matches!(rate, UHBR10 | UHBR13_5 | UHBR20)
}

/// The port clock in kHz the PHY's tables name a link at rate code `rate` by: the bit rate
/// over 10 (2.7 Gbps is 270,000, 10 Gbps is 1,000,000).
pub fn port_clock_khz(rate: u8) -> Option<u32> {
    match rate {
        UHBR10 => Some(1_000_000),
        UHBR13_5 => Some(1_350_000),
        UHBR20 => Some(2_000_000),
        rate => symbol_clock_khz(rate),
    }
}

/// The data and link M/N of a 128b/132b link at rate code `rate`: data M/N the payload's share
/// of the lanes' bits (128 in every 132 carry data), link M/N the pixel clock over the 32-bit
/// symbol clock.
pub fn m_n_128b132b(
    pixel_khz: u32,
    bits_per_pixel: u32,
    rate: u8,
    lanes: u32,
) -> Option<((u32, u32), (u32, u32))> {
    let symbol_khz = symbol_clock_khz(rate).filter(|_| is_uhbr(rate))?;
    let data = reduced(
        u64::from(pixel_khz) * u64::from(bits_per_pixel) * 132,
        u64::from(symbol_khz) * u64::from(lanes.max(1)) * 32 * 128,
    );
    let link = reduced(u64::from(pixel_khz), u64::from(symbol_khz));
    Some((data, link))
}

/// Whether `pixel_khz` pixels at `bits_per_pixel` fit a link of `lanes` lanes at
/// `rate_centigbps` (2.70 Gbps is 270), whose 8b/10b coding carries 8 bits in 10 (D464), and
/// whose 128b/132b coding from 10 Gbps carries 128 in 132.
pub fn fits_link(pixel_khz: u32, bits_per_pixel: u32, rate_centigbps: u32, lanes: u32) -> bool {
    let needed = u64::from(pixel_khz) * u64::from(bits_per_pixel);
    let carried = match rate_centigbps >= 1000 {
        true => u64::from(lanes) * u64::from(rate_centigbps) * 10_000 * 128 / 132,
        false => u64::from(lanes) * u64::from(rate_centigbps) * 8_000,
    };
    needed <= carried
}

/// Where a `source`-sized picture sits, scaled to fill as much of a `screen`-sized one as it
/// can while keeping its shape (D464): its size and its top-left corner, centred, the bars
/// on the sides or above and below.
pub fn fitted(source: (u32, u32), screen: (u32, u32)) -> ((u32, u32), (u32, u32)) {
    if source.0 == 0 || source.1 == 0 {
        return (screen, (0, 0));
    }
    let wide_by_height = u64::from(source.0) * u64::from(screen.1) / u64::from(source.1);
    let size = match wide_by_height <= u64::from(screen.0) {
        true => (wide_by_height as u32, screen.1),
        false => (
            screen.0,
            (u64::from(source.1) * u64::from(screen.0) / u64::from(source.0)) as u32,
        ),
    };
    (size, ((screen.0 - size.0) / 2, (screen.1 - size.1) / 2))
}

/// The display-9 PLL's `DPLL_CTRL1` link-rate code for link rate code `rate`.
pub fn skylake_link_rate(rate: u8) -> Option<u32> {
    match rate {
        0x14 => Some(0),
        0x0a => Some(1),
        0x06 => Some(2),
        _ => None,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_picture_fills_the_screen_keeping_its_shape_between_bars() {
        assert_eq!(fitted((1920, 1080), (1920, 1080)), ((1920, 1080), (0, 0)));
        assert_eq!(fitted((1280, 800), (1920, 1080)), ((1728, 1080), (96, 0)));
        assert_eq!(fitted((1920, 1080), (1280, 1024)), ((1280, 720), (0, 152)));
    }

    #[test]
    fn a_mode_fits_a_link_only_within_its_payload() {
        assert!(fits_link(148_500, 24, 270, 2));
        assert!(!fits_link(148_500, 24, 162, 2));
        assert!(fits_link(533_250, 24, 540, 4));
    }
    use super::*;

    fn full_hd() -> Timing {
        Timing {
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
        }
    }

    #[test]
    fn a_mode_s_timings_pack_less_one_high_and_low() {
        let registers = timing_registers(&full_hd());
        assert_eq!(registers[0], (2199 << 16) | 1919);
        assert_eq!(registers[2], ((2008 + 44 - 1) << 16) | 2007);
        assert_eq!(registers[3], (1124 << 16) | 1079);
        assert_eq!(registers[5], ((1084 + 5 - 1) << 16) | 1083);
        assert_eq!(registers[6], (1919 << 16) | 1079);
    }

    #[test]
    fn m_n_pace_pixels_over_the_link() {
        let ((data_m, data_n), (link_m, link_n)) = m_n(148_500, 24, 270_000, 4);
        assert_eq!(u64::from(data_m) * 8_640_000, u64::from(data_n) * 3_564_000);
        assert_eq!(u64::from(link_m) * 270_000, u64::from(link_n) * 148_500);
        assert!(data_m <= MN_LIMIT && data_n <= MN_LIMIT);
        assert_eq!(symbol_clock_khz(0x0a), Some(270_000));
        assert_eq!(skylake_link_rate(0x14), Some(0));
    }

    #[test]
    fn uhbr_rates_run_32_bit_symbols_and_carry_128_bits_in_132() {
        assert!(is_uhbr(0x01) && is_uhbr(0x04) && is_uhbr(0x02) && !is_uhbr(0x14));
        assert_eq!(symbol_clock_khz(0x01), Some(312_500));
        assert_eq!(port_clock_khz(0x02), Some(2_000_000));
        assert_eq!(port_clock_khz(0x14), Some(540_000));
        let ((data_m, data_n), (link_m, link_n)) =
            m_n_128b132b(533_250, 24, 0x01, 4).unwrap();
        let share = f64::from(data_m) / f64::from(data_n);
        assert!((share - 533_250.0 * 24.0 * 132.0 / (312_500.0 * 4.0 * 32.0 * 128.0)).abs() < 1e-6);
        assert_eq!((link_m, link_n), (533_250, 312_500));
        assert_eq!(m_n_128b132b(148_500, 24, 0x14, 4), None);
        assert!(fits_link(1_066_500, 30, 1000, 4));
        assert!(!fits_link(1_066_500, 30, 810, 4));
    }
}
