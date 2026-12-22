//! DisplayPort link training (VESA DisplayPort 1.4, 3.5.1.2; D446): the source sends training
//! pattern 1 until every lane's clock recovers, raising each lane's voltage swing and
//! pre-emphasis as the sink asks, then pattern 2 until every lane's channel equalises, symbols
//! lock and the lanes align; then the link carries pixels. DisplayPort 2.0's 128b/132b links
//! ([`train_128b132b`]) equalise on transmitter presets instead, then switch the clock to data.
//! The sink's DPCD and the source's port are both reached through [`Link`], so the algorithm is
//! tested on the host against a sink of its own.

/// The DPCD registers training reads and writes.
pub mod dpcd {
    pub const LINK_BW_SET: u32 = 0x100;
    pub const LANE_COUNT_SET: u32 = 0x101;
    pub const TRAINING_PATTERN_SET: u32 = 0x102;
    pub const TRAINING_LANE0_SET: u32 = 0x103;
    pub const LANE0_1_STATUS: u32 = 0x202;
    pub const ADJUST_REQUEST_LANE0_1: u32 = 0x206;
    pub const SINK_STATUS: u32 = 0x205;
    pub const MAIN_LINK_CHANNEL_CODING_SET: u32 = 0x108;
    pub const TRAINING_AUX_RD_INTERVAL_128B132B: u32 = 0x2216;
}

const PATTERN_1: u8 = 1;
const PATTERN_2: u8 = 2;
const PATTERN_OFF: u8 = 0;
const SCRAMBLING_DISABLED: u8 = 1 << 5;
const CLOCK_RECOVERY_DONE: u8 = 1;
const CHANNEL_EQUALIZED: u8 = 1 << 1;
const SYMBOL_LOCKED: u8 = 1 << 2;
const INTERLANE_ALIGNED: u8 = 1;
const MAX_LEVEL: u8 = 3;
const MAX_SWING_REACHED: u8 = 1 << 2;
const MAX_PRE_EMPHASIS_REACHED: u8 = 1 << 5;
const CLOCK_RECOVERY_TRIES: usize = 5;
const EQUALIZATION_TRIES: usize = 5;

/// A lane's drive: its voltage swing and pre-emphasis levels, 0 to 3 each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Drive {
    pub swing: u8,
    pub pre_emphasis: u8,
}

/// A link: the source port's patterns and drive, and the sink's DPCD.
pub trait Link {
    /// Sends training pattern `pattern` (1 or 2), or pixels with 0.
    fn send_pattern(&mut self, pattern: u8);
    /// Drives every lane at `drive` (the levels the sink asked for, the highest of its lanes').
    fn set_drive(&mut self, drive: Drive);
    /// Drives every lane at 128b/132b transmitter preset `preset` (0 to 15, DisplayPort 2.0).
    fn set_preset(&mut self, _preset: u8) {}
    /// Waits the time the sink needs between a pattern's change and its status (100 µs for
    /// clock recovery, 400 µs for equalisation at the DPCD's default).
    fn pause(&mut self, microseconds: u32);
    /// Reads the sink's DPCD from `address`.
    fn read(&mut self, address: u32, out: &mut [u8]) -> bool;
    /// Writes the sink's DPCD at `address`.
    fn write(&mut self, address: u32, bytes: &[u8]) -> bool;
}

/// Why training failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrainingError {
    /// The sink did not answer its DPCD.
    NoAnswer,
    /// A lane's clock did not recover at the highest drive.
    ClockRecovery,
    /// The lanes did not equalise, lock and align.
    Equalization,
}

fn lane_status(status: &[u8; 2], lane: usize) -> u8 {
    (status[lane / 2] >> (4 * (lane % 2))) & 0xf
}

fn asked_drive(adjust: &[u8; 2], lanes: usize) -> Drive {
    (0..lanes).fold(Drive::default(), |drive, lane| {
        let request = (adjust[lane / 2] >> (4 * (lane % 2))) & 0xf;
        Drive {
            swing: drive.swing.max(request & 0x3),
            pre_emphasis: drive.pre_emphasis.max(request >> 2 & 0x3),
        }
    })
}

fn lane_set(drive: Drive) -> u8 {
    let mut set = drive.swing | drive.pre_emphasis << 3;
    if drive.swing == MAX_LEVEL {
        set |= MAX_SWING_REACHED;
    }
    if drive.pre_emphasis == MAX_LEVEL {
        set |= MAX_PRE_EMPHASIS_REACHED;
    }
    set
}

fn write_drive(link: &mut dyn Link, drive: Drive, lanes: usize) -> Result<(), TrainingError> {
    link.set_drive(drive);
    let set = [lane_set(drive); 4];
    link.write(dpcd::TRAINING_LANE0_SET, &set[..lanes])
        .then_some(())
        .ok_or(TrainingError::NoAnswer)
}

fn status(link: &mut dyn Link) -> Result<([u8; 2], u8, [u8; 2]), TrainingError> {
    let mut bytes = [0u8; 6];
    if !link.read(dpcd::LANE0_1_STATUS, &mut bytes) {
        return Err(TrainingError::NoAnswer);
    }
    Ok(([bytes[0], bytes[1]], bytes[2], [bytes[4], bytes[5]]))
}

/// Where the DPCD says how the lanes fare, [`link_holds`]'s three bytes.
pub const LANE_STATUS: u32 = dpcd::LANE0_1_STATUS;

/// Whether the sink's `status` says all `lanes` lanes of a trained link still lock and align,
/// one in 128b/132b coding when `uhbr`.
pub fn link_holds(status: &[u8; 3], lanes: usize, uhbr: bool) -> bool {
    let (state, aligned) = match uhbr {
        true => (
            CHANNEL_EQUALIZED | SYMBOL_LOCKED,
            EQ_INTERLANE_ALIGNED | CDS_INTERLANE_ALIGNED,
        ),
        false => (
            CLOCK_RECOVERY_DONE | CHANNEL_EQUALIZED | SYMBOL_LOCKED,
            INTERLANE_ALIGNED,
        ),
    };
    let lane_states = [status[0], status[1]];
    status[2] & aligned == aligned
        && (0..lanes.clamp(1, 4)).all(|lane| lane_status(&lane_states, lane) & state == state)
}

/// Trains a link of `lanes` lanes (1, 2 or 4) at link rate code `rate` (0x06, 0x0a, 0x14 or
/// 0x1e): the drive it settled on.
pub fn train(link: &mut dyn Link, lanes: usize, rate: u8) -> Result<Drive, TrainingError> {
    let lanes = lanes.clamp(1, 4);
    let answered =
        link.write(dpcd::LINK_BW_SET, &[rate]) && link.write(dpcd::LANE_COUNT_SET, &[lanes as u8]);
    if !answered {
        return Err(TrainingError::NoAnswer);
    }
    let mut drive = Drive::default();
    link.send_pattern(PATTERN_1);
    link.write(
        dpcd::TRAINING_PATTERN_SET,
        &[PATTERN_1 | SCRAMBLING_DISABLED],
    )
    .then_some(())
    .ok_or(TrainingError::NoAnswer)?;
    write_drive(link, drive, lanes)?;
    let mut tries = 0;
    loop {
        link.pause(100);
        let (lane_states, _, adjust) = status(link)?;
        if (0..lanes).all(|lane| lane_status(&lane_states, lane) & CLOCK_RECOVERY_DONE != 0) {
            break;
        }
        let asked = asked_drive(&adjust, lanes);
        if asked == drive {
            tries += 1;
            if tries >= CLOCK_RECOVERY_TRIES || drive.swing == MAX_LEVEL {
                return Err(TrainingError::ClockRecovery);
            }
        } else {
            tries = 0;
        }
        drive = asked;
        write_drive(link, drive, lanes)?;
    }
    link.send_pattern(PATTERN_2);
    link.write(
        dpcd::TRAINING_PATTERN_SET,
        &[PATTERN_2 | SCRAMBLING_DISABLED],
    )
    .then_some(())
    .ok_or(TrainingError::NoAnswer)?;
    for _ in 0..EQUALIZATION_TRIES {
        link.pause(400);
        let (lane_states, align, adjust) = status(link)?;
        if link_holds(&[lane_states[0], lane_states[1], align], lanes, false) {
            link.send_pattern(PATTERN_OFF);
            link.write(dpcd::TRAINING_PATTERN_SET, &[PATTERN_OFF])
                .then_some(())
                .ok_or(TrainingError::NoAnswer)?;
            return Ok(drive);
        }
        drive = asked_drive(&adjust, lanes);
        write_drive(link, drive, lanes)?;
    }
    link.send_pattern(PATTERN_OFF);
    let _ = link.write(dpcd::TRAINING_PATTERN_SET, &[PATTERN_OFF]);
    Err(TrainingError::Equalization)
}

const CODING_128B132B: u8 = 1 << 1;
const PATTERN_2_CDS: u8 = 3;
const INTRA_HOP_PENDING: u8 = 1 << 3;
const EQ_INTERLANE_ALIGNED: u8 = 1 << 2;
const CDS_INTERLANE_ALIGNED: u8 = 1 << 3;
const LINK_TRAINING_FAILED: u8 = 1 << 4;
const PRESET_MASK: u8 = 0xf;
const INTERVAL_IN_MILLISECONDS: u8 = 1 << 7;
const INTERVAL_MASK: u8 = 0x7f;
const INTRA_HOP_TRIES: usize = 500;
const EQUALIZATION_TRIES_128B132B: usize = 20;
const ALIGNMENT_TRIES: usize = 200;
const CDS_TRIES: usize = 20;
const ALIGNMENT_PAUSE_US: u32 = 2000;

fn wait_intra_hop(link: &mut dyn Link) -> Result<(), TrainingError> {
    for _ in 0..INTRA_HOP_TRIES {
        let mut status = [0u8];
        if !link.read(dpcd::SINK_STATUS, &mut status) {
            return Err(TrainingError::NoAnswer);
        }
        if status[0] & INTRA_HOP_PENDING == 0 {
            return Ok(());
        }
        link.pause(1000);
    }
    Err(TrainingError::NoAnswer)
}

fn aux_read_interval_us(link: &mut dyn Link) -> u32 {
    let mut interval = [INTERVAL_MASK];
    let _ = link.read(dpcd::TRAINING_AUX_RD_INTERVAL_128B132B, &mut interval);
    let unit_ms = match interval[0] & INTERVAL_IN_MILLISECONDS != 0 {
        true => 1,
        false => 2,
    };
    (u32::from(interval[0] & INTERVAL_MASK) + 1) * unit_ms * 1000
}

fn asked_preset(adjust: &[u8; 2], lanes: usize) -> u8 {
    (0..lanes)
        .map(|lane| (adjust[lane / 2] >> (4 * (lane % 2))) & PRESET_MASK)
        .max()
        .unwrap_or(0)
}

fn write_preset(link: &mut dyn Link, preset: u8, lanes: usize) -> Result<(), TrainingError> {
    link.set_preset(preset);
    let set = [preset & PRESET_MASK; 4];
    link.write(dpcd::TRAINING_LANE0_SET, &set[..lanes])
        .then_some(())
        .ok_or(TrainingError::NoAnswer)
}

fn set_pattern(link: &mut dyn Link, pattern: u8) -> Result<(), TrainingError> {
    link.write(dpcd::TRAINING_PATTERN_SET, &[pattern])
        .then_some(())
        .ok_or(TrainingError::NoAnswer)
}

/// Trains a 128b/132b link (DisplayPort 2.0, 3.5.2.16) of `lanes` lanes at UHBR rate code
/// `rate` (0x01 for 10 Gbps, 0x04 for 13.5, 0x02 for 20): the channel coding set, the
/// equalisation phase on pattern 1 then 2 with the transmitter presets the sink asks for until
/// every lane equalises and the lanes align, then the clock data switch until every lane's
/// symbols lock; the preset it settled on.
pub fn train_128b132b(link: &mut dyn Link, lanes: usize, rate: u8) -> Result<u8, TrainingError> {
    let lanes = lanes.clamp(1, 4);
    let answered = link.write(dpcd::MAIN_LINK_CHANNEL_CODING_SET, &[CODING_128B132B])
        && link.write(dpcd::LINK_BW_SET, &[rate])
        && link.write(dpcd::LANE_COUNT_SET, &[lanes as u8]);
    if !answered {
        return Err(TrainingError::NoAnswer);
    }
    wait_intra_hop(link)?;
    link.send_pattern(PATTERN_1);
    set_pattern(link, PATTERN_1)?;
    let mut interval = aux_read_interval_us(link);
    let (_, _, adjust) = status(link)?;
    let mut preset = asked_preset(&adjust, lanes);
    write_preset(link, preset, lanes)?;
    link.send_pattern(PATTERN_2);
    set_pattern(link, PATTERN_2)?;
    let mut equalized = false;
    for _ in 0..EQUALIZATION_TRIES_128B132B {
        link.pause(interval);
        interval = aux_read_interval_us(link);
        let (lane_states, align, adjust) = status(link)?;
        if align & LINK_TRAINING_FAILED != 0 {
            break;
        }
        if (0..lanes).all(|lane| lane_status(&lane_states, lane) & CHANNEL_EQUALIZED != 0) {
            equalized = true;
            break;
        }
        preset = asked_preset(&adjust, lanes);
        write_preset(link, preset, lanes)?;
    }
    let aligned = equalized
        && (0..ALIGNMENT_TRIES).any(|_| {
            link.pause(ALIGNMENT_PAUSE_US);
            status(link).is_ok_and(|(_, align, _)| {
                align & LINK_TRAINING_FAILED == 0 && align & EQ_INTERLANE_ALIGNED != 0
            })
        });
    if !aligned {
        link.send_pattern(PATTERN_OFF);
        let _ = set_pattern(link, PATTERN_OFF);
        return Err(TrainingError::Equalization);
    }
    set_pattern(link, PATTERN_2_CDS)?;
    let switched = (0..CDS_TRIES).any(|_| {
        link.pause(ALIGNMENT_PAUSE_US);
        status(link).is_ok_and(|(lane_states, align, _)| {
            let aligned = EQ_INTERLANE_ALIGNED | CDS_INTERLANE_ALIGNED;
            align & LINK_TRAINING_FAILED == 0
                && align & aligned == aligned
                && (0..lanes).all(|lane| lane_status(&lane_states, lane) & SYMBOL_LOCKED != 0)
        })
    });
    link.send_pattern(PATTERN_OFF);
    set_pattern(link, PATTERN_OFF)?;
    if !switched {
        return Err(TrainingError::Equalization);
    }
    wait_intra_hop(link)?;
    Ok(preset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_holds_while_every_lane_it_uses_locks_and_aligns() {
        assert!(link_holds(&[0x77, 0x77, 0x81], 4, false));
        assert!(link_holds(&[0x77, 0x00, 0x01], 2, false));
        assert!(!link_holds(&[0x77, 0x07, 0x01], 4, false));
        assert!(!link_holds(&[0x77, 0x77, 0x00], 4, false));
        assert!(!link_holds(&[0, 0, 0], 1, false));
        assert!(link_holds(&[0x66, 0x66, 0x0c], 4, true));
        assert!(!link_holds(&[0x66, 0x66, 0x04], 4, true));
    }

    struct FakeLink {
        registers: [u8; 0x300],
        needs_swing: u8,
        patterns: Vec<u8>,
        drive: Drive,
    }

    impl Link for FakeLink {
        fn send_pattern(&mut self, pattern: u8) {
            self.patterns.push(pattern);
        }

        fn set_drive(&mut self, drive: Drive) {
            self.drive = drive;
        }

        fn pause(&mut self, _microseconds: u32) {}

        fn read(&mut self, address: u32, out: &mut [u8]) -> bool {
            let pattern = self.registers[dpcd::TRAINING_PATTERN_SET as usize] & 0x3;
            let swing = self.registers[dpcd::TRAINING_LANE0_SET as usize] & 0x3;
            let lanes = self.registers[dpcd::LANE_COUNT_SET as usize] as usize;
            let mut lane = 0u8;
            if pattern >= PATTERN_1 && swing >= self.needs_swing {
                lane |= CLOCK_RECOVERY_DONE;
            }
            if pattern == PATTERN_2 && lane != 0 {
                lane |= CHANNEL_EQUALIZED | SYMBOL_LOCKED;
            }
            let both = lane | lane << 4;
            self.registers[0x202] = both;
            self.registers[0x203] = if lanes > 2 { both } else { 0 };
            self.registers[0x204] = u8::from(pattern == PATTERN_2 && lane != 0);
            let asked = self.needs_swing | self.needs_swing << 4;
            self.registers[0x206] = asked;
            self.registers[0x207] = asked;
            let at = address as usize;
            out.copy_from_slice(&self.registers[at..at + out.len()]);
            true
        }

        fn write(&mut self, address: u32, bytes: &[u8]) -> bool {
            let at = address as usize;
            self.registers[at..at + bytes.len()].copy_from_slice(bytes);
            true
        }
    }

    #[test]
    fn training_raises_the_swing_the_sink_asks_and_ends_on_pixels() {
        let mut sink = FakeLink {
            registers: [0; 0x300],
            needs_swing: 2,
            patterns: Vec::new(),
            drive: Drive::default(),
        };
        let drive = train(&mut sink, 4, 0x14).unwrap();
        assert_eq!(drive.swing, 2);
        assert_eq!(sink.drive.swing, 2);
        assert_eq!(sink.patterns, [PATTERN_1, PATTERN_2, PATTERN_OFF]);
        assert_eq!(sink.registers[dpcd::LINK_BW_SET as usize], 0x14);
        assert_eq!(sink.registers[dpcd::LANE_COUNT_SET as usize], 4);
        assert_eq!(
            sink.registers[dpcd::TRAINING_PATTERN_SET as usize],
            PATTERN_OFF
        );
    }

    #[test]
    fn a_lane_whose_clock_never_recovers_fails_training() {
        let mut sink = FakeLink {
            registers: [0; 0x300],
            needs_swing: 4,
            patterns: Vec::new(),
            drive: Drive::default(),
        };
        assert_eq!(train(&mut sink, 2, 0x0a), Err(TrainingError::ClockRecovery));
    }

    struct Uhbr {
        registers: Vec<u8>,
        needs_preset: u8,
        preset: u8,
        patterns: Vec<u8>,
    }

    impl Link for Uhbr {
        fn send_pattern(&mut self, pattern: u8) {
            self.patterns.push(pattern);
        }

        fn set_drive(&mut self, _drive: Drive) {}

        fn set_preset(&mut self, preset: u8) {
            self.preset = preset;
        }

        fn pause(&mut self, _microseconds: u32) {}

        fn read(&mut self, address: u32, out: &mut [u8]) -> bool {
            let pattern = self.registers[dpcd::TRAINING_PATTERN_SET as usize];
            let preset = self.registers[dpcd::TRAINING_LANE0_SET as usize];
            let equalized = pattern >= PATTERN_2 && preset >= self.needs_preset;
            let mut lane = 0u8;
            if equalized {
                lane |= CHANNEL_EQUALIZED;
            }
            if pattern == PATTERN_2_CDS {
                lane |= SYMBOL_LOCKED;
            }
            self.registers[0x202] = lane | lane << 4;
            self.registers[0x203] = lane | lane << 4;
            let mut align = 0;
            if equalized {
                align |= EQ_INTERLANE_ALIGNED;
            }
            if pattern == PATTERN_2_CDS {
                align |= CDS_INTERLANE_ALIGNED;
            }
            self.registers[0x204] = align;
            let asked = self.needs_preset | self.needs_preset << 4;
            self.registers[0x206] = asked;
            self.registers[0x207] = asked;
            let at = address as usize;
            out.copy_from_slice(&self.registers[at..at + out.len()]);
            true
        }

        fn write(&mut self, address: u32, bytes: &[u8]) -> bool {
            let at = address as usize;
            self.registers[at..at + bytes.len()].copy_from_slice(bytes);
            true
        }
    }

    #[test]
    fn a_128b132b_link_equalizes_on_the_asked_preset_then_switches_to_data() {
        let mut sink = Uhbr {
            registers: vec![0; 0x2300],
            needs_preset: 7,
            preset: 0,
            patterns: Vec::new(),
        };
        assert_eq!(train_128b132b(&mut sink, 4, 0x01), Ok(7));
        assert_eq!(sink.preset, 7);
        assert_eq!(
            sink.registers[dpcd::MAIN_LINK_CHANNEL_CODING_SET as usize],
            CODING_128B132B
        );
        assert_eq!(sink.registers[dpcd::LINK_BW_SET as usize], 0x01);
        assert_eq!(sink.patterns, [PATTERN_1, PATTERN_2, PATTERN_OFF]);
        assert_eq!(
            sink.registers[dpcd::TRAINING_PATTERN_SET as usize],
            PATTERN_OFF
        );
    }

    #[test]
    fn a_128b132b_sink_that_reports_failure_ends_training() {
        let mut sink = Uhbr {
            registers: vec![0; 0x2300],
            needs_preset: 16,
            preset: 0,
            patterns: Vec::new(),
        };
        assert_eq!(
            train_128b132b(&mut sink, 2, 0x02),
            Err(TrainingError::Equalization)
        );
        assert_eq!(sink.patterns.last(), Some(&PATTERN_OFF));
    }
}
