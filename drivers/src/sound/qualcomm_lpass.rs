//! The MSM8916's low-power audio subsystem (LPASS, #234) as the DragonBoard 410c's HDMI audio
//! needs it: the LPAIF's quaternary MI2S port sends interleaved 16-bit stereo at 48 kHz over
//! I2S to the ADV7533 bridge, fed by a read DMA channel that loops over a ring in memory. The
//! port's bit clock is the global clock controller's AUX I2S root, an M/N divider of the
//! 19.2 MHz crystal (2/25 for 1.536 MHz); the audio bus clocks are its LPASS branches; the
//! board's I/O mux hands the quaternary port the secondary MI2S pins, which run their
//! `sec_mi2s` function.

use super::{FRAME_BYTES, PcmFormat};
use crate::dma::DmaMemory;
use crate::gpio::qualcomm as tlmm;
use crate::io::RegisterIo;

/// The device tree `compatible` string of the LPASS's audio interface.
pub const COMPATIBLE: &[u8] = b"qcom,apq8016-lpass-cpu";

/// The device tree `compatible` string of the DragonBoard 410c's sound card, whose registers
/// are the microphone and speaker I/O muxes.
pub const SOUND_CARD_COMPATIBLE: &[u8] = b"qcom,apq8016-sbc-sndcard";

/// The device tree `compatible` string of the MSM8916's pin controller.
pub const PINCTRL_COMPATIBLE: &[u8] = b"qcom,msm8916-pinctrl";

/// The bytes of the ring a [`LpassPlayer`] plays, which must lie below 4 GiB.
pub const RING_BYTES: usize = 16 * 1024;

/// The quaternary MI2S port, wired to the ADV7533.
pub const QUATERNARY: usize = 3;

/// The pins of the secondary MI2S lines the quaternary port drives, and their function.
pub const I2S_PINS: [u32; 4] = [112, 117, 118, 119];

/// The TLMM function number of the secondary MI2S lines on those pins.
pub const I2S_PIN_FUNCTION: u32 = 1;

/// The format the port plays.
pub const FORMAT: PcmFormat = PcmFormat {
    rate: 48_000,
    channels: 2,
};

const PERIOD_BYTES: u32 = 4 * 1024;
const I2S_PIN_MILLIAMPS: u32 = 8;
const I2S_CONTROL: usize = 0x1000;
const I2S_STRIDE: usize = 0x1000;
const SPEAKER_ENABLED: u32 = 1 << 14;
const SPEAKER_MODE_SHIFT: u32 = 10;
const FIRST_DATA_LINE: u32 = 1;
const READ_DMA: usize = 0x8400;
const DMA_STRIDE: usize = 0x1000;
const DMA_CONTROL: usize = 0x00;
const DMA_BASE: usize = 0x04;
const DMA_BUFFER: usize = 0x08;
const DMA_CURRENT: usize = 0x0c;
const DMA_PERIOD: usize = 0x10;
const BURSTS_OF_FOUR: u32 = 1 << 11;
const INTERFACE_SHIFT: u32 = 4;
const FIRST_I2S_INTERFACE: u32 = 1;
const WATERMARK_EIGHT: u32 = 7 << 1;
const DMA_ENABLED: u32 = 1 << 0;
const PLAYBACK_CHANNEL: usize = 0;
const WORD_BYTES: u32 = 4;

const MICROPHONE_MUX: usize = 0x0;
const QUATERNARY_WORD_SELECT_SLAVE: u32 = 1 << 17;
const PIN_BIT_CLOCK: u32 = 1 << 1;

const ROOT_UPDATE: u32 = 1 << 0;
const ROOT_CONFIGURATION: usize = 0x4;
const ROOT_M: usize = 0x8;
const ROOT_N: usize = 0xc;
const ROOT_D: usize = 0x10;
const DUAL_EDGE: u32 = 2 << 12;
const UNDIVIDED: u32 = 1;
const MN_MASK: u32 = 0xff;
const AUX_I2S_ROOT: usize = 0x1c084;
const BIT_CLOCK_M: u32 = 2;
const BIT_CLOCK_N: u32 = 25;
const AUDIO_BRANCHES: [usize; 4] = [0x1c000, 0x1c004, 0x1c028, 0x1c098];
const BRANCH_ENABLED: u32 = 1 << 0;
const CLOCK_OFF: u32 = 1 << 31;

/// The global clock controller's audio clocks, through its registers in `regs`.
#[derive(Debug)]
pub struct AudioClocks<R: RegisterIo> {
    pub regs: R,
}

impl<R: RegisterIo> AudioClocks<R> {
    fn wait(&self, done: &dyn Fn(&R) -> bool, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        loop {
            if done(&self.regs) {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Runs the quaternary port's bit clock at 1.536 MHz (48 kHz, two 16-bit channels) and the
    /// LPASS's bus clocks: whether they all came up.
    pub fn start(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let n_minus_m = BIT_CLOCK_N - BIT_CLOCK_M;
        let d = BIT_CLOCK_N.clamp(BIT_CLOCK_M, 2 * n_minus_m);
        self.regs.write32(AUX_I2S_ROOT + ROOT_M, BIT_CLOCK_M);
        self.regs
            .write32(AUX_I2S_ROOT + ROOT_N, !n_minus_m & MN_MASK);
        self.regs.write32(AUX_I2S_ROOT + ROOT_D, !d & MN_MASK);
        self.regs
            .write32(AUX_I2S_ROOT + ROOT_CONFIGURATION, UNDIVIDED | DUAL_EDGE);
        let command = self.regs.read32(AUX_I2S_ROOT);
        self.regs.write32(AUX_I2S_ROOT, command | ROOT_UPDATE);
        if !self.wait(
            &|regs| regs.read32(AUX_I2S_ROOT) & ROOT_UPDATE == 0,
            keep_waiting,
        ) {
            return false;
        }
        AUDIO_BRANCHES.into_iter().all(|branch| {
            let value = self.regs.read32(branch);
            self.regs.write32(branch, value | BRANCH_ENABLED);
            self.wait(&|regs| regs.read32(branch) & CLOCK_OFF == 0, keep_waiting)
        })
    }
}

/// Hands the quaternary MI2S port the secondary MI2S pins, its word select taken from the
/// pins, through the board's microphone I/O mux at `regs`.
pub fn route_quaternary_to_pins<R: RegisterIo>(regs: &R) {
    let mux = regs.read32(MICROPHONE_MUX);
    regs.write32(
        MICROPHONE_MUX,
        mux | QUATERNARY_WORD_SELECT_SLAVE | PIN_BIT_CLOCK,
    );
}

/// The LPAIF, through its registers in `regs`.
#[derive(Debug)]
pub struct Lpass<R: RegisterIo> {
    pub regs: R,
}

impl<R: RegisterIo> Lpass<R> {
    fn dma(&self, register: usize) -> usize {
        READ_DMA + PLAYBACK_CHANNEL * DMA_STRIDE + register
    }

    /// Plays the ring of `bytes` (a multiple of `period` bytes, both whole frames) at
    /// `address` (below 4 GiB) on MI2S port `port` from its first data line, round and round.
    pub fn start_playback(&self, port: usize, (address, bytes): (u64, u32), period: u32) {
        let control = I2S_CONTROL + port * I2S_STRIDE;
        self.regs
            .write32(control, FIRST_DATA_LINE << SPEAKER_MODE_SHIFT);
        self.regs.write32(self.dma(DMA_BASE), address as u32);
        self.regs
            .write32(self.dma(DMA_BUFFER), bytes / WORD_BYTES - 1);
        self.regs
            .write32(self.dma(DMA_PERIOD), period / WORD_BYTES - 1);
        let interface = (port as u32 + FIRST_I2S_INTERFACE) << INTERFACE_SHIFT;
        let dma = BURSTS_OF_FOUR | interface | WATERMARK_EIGHT;
        self.regs.write32(self.dma(DMA_CONTROL), dma);
        self.regs.write32(self.dma(DMA_CONTROL), dma | DMA_ENABLED);
        let speaker = self.regs.read32(control);
        self.regs.write32(control, speaker | SPEAKER_ENABLED);
    }

    /// How far into the ring the DMA reads now, in bytes, a whole frame.
    pub fn position(&self) -> usize {
        let current = self.regs.read32(self.dma(DMA_CURRENT));
        let base = self.regs.read32(self.dma(DMA_BASE));
        let offset = current.wrapping_sub(base) as usize;
        offset - offset % FRAME_BYTES
    }
}

/// A ring the DMA plays from and the writer fills ahead of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ring {
    pub bytes: usize,
    /// Where the writer puts the next byte.
    pub written: usize,
}

impl Ring {
    /// How many bytes may be written now that the DMA reads at `reading`, one frame always
    /// kept free so a full ring is told apart from an empty one.
    pub fn room(&self, reading: usize) -> usize {
        let used = (self.written + self.bytes - reading) % self.bytes;
        self.bytes - used - FRAME_BYTES
    }

    /// The places in the ring of the next `count` bytes: one or two pieces.
    pub fn pieces(&self, count: usize) -> [(usize, usize); 2] {
        let first = count.min(self.bytes - self.written);
        [(self.written, first), (0, count - first)]
    }

    /// Moves the writer past `count` bytes.
    pub fn advance(&mut self, count: usize) {
        self.written = (self.written + count) % self.bytes;
    }
}

/// The register blocks a [`LpassPlayer`] works through.
#[derive(Debug)]
pub struct LpassBlocks<R: RegisterIo> {
    /// The audio interface ([`COMPATIBLE`]).
    pub interface: R,
    /// The global clock controller.
    pub clocks: R,
    /// The board's I/O muxes ([`SOUND_CARD_COMPATIBLE`]).
    pub io_mux: R,
    /// The pin controller ([`PINCTRL_COMPATIBLE`]).
    pub pins: R,
}

/// The sound the quaternary MI2S port plays from a ring in `memory`, in [`FORMAT`].
#[derive(Debug)]
pub struct LpassPlayer<R: RegisterIo, M: DmaMemory> {
    lpass: Lpass<R>,
    ring: Ring,
    memory: M,
    write_back: fn(&[u8]),
}

impl<R: RegisterIo, M: DmaMemory> LpassPlayer<R, M> {
    /// Starts the port's clocks and plays the zeroed `memory` (at least [`RING_BYTES`], below
    /// 4 GiB) round and round; `write_back` writes the CPU's cache lines of written samples
    /// back to memory. `None` when a clock stays off or the memory does not fit.
    pub fn start(
        blocks: LpassBlocks<R>,
        memory: M,
        write_back: fn(&[u8]),
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<Self> {
        let address = memory.dma_addr().get();
        if memory.len() < RING_BYTES || u32::try_from(address + RING_BYTES as u64 - 1).is_err() {
            return None;
        }
        for pin in I2S_PINS {
            let place = tlmm::pin_place(PINCTRL_COMPATIBLE, pin)?;
            tlmm::select_function(
                &blocks.pins,
                place.offset,
                I2S_PIN_FUNCTION,
                I2S_PIN_MILLIAMPS,
            );
        }
        let clocks = AudioClocks {
            regs: blocks.clocks,
        };
        if !clocks.start(keep_waiting) {
            return None;
        }
        route_quaternary_to_pins(&blocks.io_mux);
        let lpass = Lpass {
            regs: blocks.interface,
        };
        lpass.start_playback(QUATERNARY, (address, RING_BYTES as u32), PERIOD_BYTES);
        Some(Self {
            lpass,
            ring: Ring {
                bytes: RING_BYTES,
                written: 0,
            },
            memory,
            write_back,
        })
    }

    /// Queues the start of `samples`, whole frames as the ring has room: how many bytes.
    pub fn write(&mut self, samples: &[u8]) -> usize {
        let room = self.ring.room(self.lpass.position() % RING_BYTES);
        let count = samples.len().min(room) / FRAME_BYTES * FRAME_BYTES;
        let mut taken = 0;
        for (at, length) in self.ring.pieces(count) {
            if length == 0 {
                continue;
            }
            // SAFETY: `at + length` stays inside the ring, whose memory this player alone writes.
            let place = unsafe {
                core::slice::from_raw_parts_mut(self.memory.as_mut_ptr().add(at), length)
            };
            place.copy_from_slice(&samples[taken..taken + length]);
            (self.write_back)(place);
            taken += length;
        }
        self.ring.advance(count);
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dma::DmaAddr;
    use crate::dma::fake::HostDma;
    use crate::io::fake::FakeRegs;

    struct RingAt(HostDma, u64);

    // SAFETY: the memory is the `HostDma`'s own; no device reaches the address in a host test.
    unsafe impl DmaMemory for RingAt {
        fn as_mut_ptr(&self) -> *mut u8 {
            self.0.as_mut_ptr()
        }

        fn dma_addr(&self) -> DmaAddr {
            DmaAddr::new(self.1)
        }

        fn len(&self) -> usize {
            self.0.len()
        }
    }

    fn player(address: u64) -> Option<LpassPlayer<FakeRegs, RingAt>> {
        let blocks = LpassBlocks {
            interface: FakeRegs::default(),
            clocks: FakeRegs::default(),
            io_mux: FakeRegs::default(),
            pins: FakeRegs::default(),
        };
        let memory = RingAt(HostDma::zeroed(RING_BYTES / 4096), address);
        LpassPlayer::start(blocks, memory, |_| {}, &mut || false)
    }

    #[test]
    fn the_player_takes_whole_frames_until_its_ring_is_full() {
        let mut player = player(0x9000_0000).unwrap();
        let samples = [7u8; RING_BYTES + 3];
        assert_eq!(player.write(&samples[..FRAME_BYTES + 1]), FRAME_BYTES);
        assert_eq!(player.write(&samples), RING_BYTES - 2 * FRAME_BYTES);
        assert_eq!(player.write(&samples), 0);
        // SAFETY: the ring is the player's, `RING_BYTES` long, and nothing writes it now.
        let ring = unsafe { core::slice::from_raw_parts(player.memory.as_mut_ptr(), RING_BYTES) };
        assert!(
            ring[..RING_BYTES - FRAME_BYTES]
                .iter()
                .all(|&byte| byte == 7)
        );
        assert!(
            ring[RING_BYTES - FRAME_BYTES..]
                .iter()
                .all(|&byte| byte == 0)
        );
    }

    #[test]
    fn a_ring_the_dma_cannot_reach_is_refused() {
        assert!(player((1 << 32) - RING_BYTES as u64).is_some());
        assert!(player((1 << 32) - 4096).is_none());
    }

    #[test]
    fn the_quaternary_port_plays_its_ring_through_read_dma_channel_0() {
        let lpass = Lpass {
            regs: FakeRegs::default(),
        };
        lpass.start_playback(QUATERNARY, (0x9000_0000, 16384), 4096);
        let writes = lpass.regs.writes();
        assert!(writes.contains(&(0x4000, 1 << 10)));
        assert!(writes.contains(&(0x8404, 0x9000_0000)));
        assert!(writes.contains(&(0x8408, 4095)));
        assert!(writes.contains(&(0x8410, 1023)));
        assert!(writes.contains(&(0x8400, 1 << 11 | 4 << 4 | 7 << 1 | 1)));
        assert_eq!(writes.last(), Some(&(0x4000, SPEAKER_ENABLED)));
    }

    #[test]
    fn the_bit_clock_divides_the_crystal_by_two_twenty_fifths() {
        let clocks = AudioClocks {
            regs: FakeRegs::default(),
        };
        assert!(clocks.start(&mut || false));
        let writes = clocks.regs.writes();
        assert!(writes.contains(&(AUX_I2S_ROOT + ROOT_N, 0xe8)));
        assert!(writes.contains(&(AUX_I2S_ROOT + ROOT_D, 0xe6)));
        assert!(writes.contains(&(AUX_I2S_ROOT + ROOT_CONFIGURATION, 0x2001)));
        assert!(writes.contains(&(0x1c098, BRANCH_ENABLED)));
    }

    #[test]
    fn the_ring_keeps_a_frame_free_and_wraps() {
        let mut ring = Ring {
            bytes: 64,
            written: 56,
        };
        assert_eq!(ring.room(0), 4);
        assert_eq!(ring.room(56), 60);
        assert_eq!(ring.pieces(12), [(56, 8), (0, 4)]);
        ring.advance(12);
        assert_eq!(ring.written, 4);
    }
}
