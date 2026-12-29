//! Queries. The GPU writes how many samples passed so far, or the engine what the stages
//! counted, at the start and at the end; the engine itself takes one from the other.

use super::encoder::{Encoder, Mode};
use super::words::{After, flush, maths, register};
use crate::command::{COUNTED, QueryKind, Range};

/// Eleven counts at the start and at the end, and a word that says that both are there.
pub(super) const SLOT_BYTES: u32 = 192;
const READY_AT: u64 = 184;
const END_OF_SAMPLES: u64 = 8;
const END_OF_COUNTS: u64 = COUNTED as u64 * 8;

/// The register of each of [`crate::command::Counted`].
const COUNTERS: [u32; COUNTED] = [
    0x2310, 0x2318, 0x2320, 0x2328, 0x2330, 0x2338, 0x2340, 0x2348, 0x2300, 0x2308, 0x2290,
];

fn write_counts(encoder: &mut Encoder<'_>, to: u64) {
    encoder.words.finish(flush::FRAGMENTS_DONE);
    for (place, counter) in (0..).zip(COUNTERS) {
        encoder.words.store_register(counter, to + place * 8);
        encoder
            .words
            .store_register(counter + 4, to + place * 8 + 4);
    }
}

pub(super) fn begin(encoder: &mut Encoder<'_>, kind: QueryKind, slot: u64) {
    match kind {
        QueryKind::Samples { .. } => {
            encoder.select(Mode::Drawing);
            encoder.count_samples(true);
            let after = Some((After::PassedSamples, slot));
            encoder.words.flush_then(flush::DEPTH_WAITS, after);
        }
        QueryKind::Pipeline => write_counts(encoder, slot),
    }
}

pub(super) fn end(encoder: &mut Encoder<'_>, kind: QueryKind, slot: u64) {
    match kind {
        QueryKind::Samples { .. } => {
            encoder.select(Mode::Drawing);
            encoder.count_samples(false);
            let after = Some((After::PassedSamples, slot + END_OF_SAMPLES));
            encoder.words.flush_then(flush::DEPTH_WAITS, after);
            let after = Some((After::Number(1), slot + READY_AT));
            encoder.words.flush_then(flush::DEPTH_WAITS, after);
        }
        QueryKind::Pipeline => {
            write_counts(encoder, slot + END_OF_COUNTS);
            encoder.words.store_word(slot + READY_AT, 1);
        }
    }
}

pub(super) fn reset(encoder: &mut Encoder<'_>, slots: Range) {
    encoder.words.finish(0);
    for number in 0..slots.bytes / u64::from(SLOT_BYTES) {
        let slot = slots.address + number * u64::from(SLOT_BYTES);
        encoder.words.store_word(slot + READY_AT, 0);
    }
}

pub(super) fn read(encoder: &mut Encoder<'_>, kind: QueryKind, slot: u64, to: u64, waits: bool) {
    const START: u32 = 0;
    const END: u32 = 1;
    const RESULT: u32 = 2;
    const ONE: u32 = 3;
    const READY: u32 = 4;
    let words = &mut encoder.words;
    words.finish(flush::NEAR_DATA | flush::PLAIN_DATA | flush::FAR_DATA);
    if waits {
        words.wait(slot + READY_AT, 1);
    }
    let (count, end) = match kind {
        QueryKind::Samples { .. } => (1, END_OF_SAMPLES),
        QueryKind::Pipeline => (COUNTED as u64, END_OF_COUNTS),
    };
    words.set_number(ONE, 1);
    for place in 0..count {
        words.load_number(START, slot + place * 8);
        words.load_number(END, slot + end + place * 8);
        words.compute(&maths::difference(RESULT, END, START));
        if kind == (QueryKind::Samples { is_exact: false }) {
            words.set_number(START, 0);
            words.compute(&maths::is_there(RESULT, RESULT, START));
            words.compute(&maths::both(RESULT, RESULT, ONE));
        }
        words.store_number(RESULT, to + place * 8);
    }
    words.set_number(READY, 0);
    words.load_register(register::NUMBERS + READY * 8, slot + READY_AT);
    words.store_number(READY, to + count * 8);
    let seen_again = flush::IMAGES | flush::CONSTANTS | flush::READ_ONLY | flush::VERTICES;
    words.flush(seen_again);
}
