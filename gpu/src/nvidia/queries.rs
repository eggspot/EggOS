//! Queries. The engine writes what it has counted so far at the start and at the end; a macro
//! takes one from the other.

use super::encoder::Encoder;
use super::macros::{number, see_memory};
use super::words::{Engine, draw, halves};
use crate::command::{COUNTED, QueryKind, Range};

const REPORT_BYTES: u64 = 16;
const END_OF_SAMPLES: u64 = REPORT_BYTES;
const END_OF_COUNTS: u64 = COUNTED as u64 * REPORT_BYTES;
const READY_AT: u64 = 2 * END_OF_COUNTS;
/// Eleven reports at the start and at the end, and a number that says that all are there.
pub(super) const SLOT_BYTES: u32 = 384;
const _: () = assert!(READY_AT + 8 <= SLOT_BYTES as u64);

/// The stage and the number of what each of [`crate::command::Counted`] is for the engine; the
/// last is counted by a macro.
const COUNTERS: [(u32, u32); COUNTED - 1] = [
    (0x1, 0x01),
    (0x1, 0x03),
    (0x2, 0x05),
    (0x6, 0x07),
    (0x6, 0x09),
    (0x4, 0x0F),
    (0x4, 0x11),
    (0xA, 0x13),
    (0x8, 0x1B),
    (0x9, 0x1D),
];
const PASSED_SAMPLES: (u32, u32) = (0xF, 0x15);
/// The counters of the stages above, in the word that turns them on.
const EVERY_COUNTER: u32 = 0b1_1011_1001_1111;

fn report(encoder: &mut Encoder<'_>, (stage, counter): (u32, u32), to: u64) {
    const ONLY_REPORTS: u32 = 2 | 1 << 2;
    let [low, high] = halves(to);
    let how = ONLY_REPORTS | stage << 12 | counter << 23;
    let words = &mut encoder.words;
    words.run(Engine::Drawing, draw::REPORT, &[high, low, 0, how]);
}

fn write_counts(encoder: &mut Encoder<'_>, to: u64) {
    for (place, counter) in (0..).zip(COUNTERS) {
        report(encoder, counter, to + place * REPORT_BYTES);
    }
    let [low, high] = halves(to + COUNTERS.len() as u64 * REPORT_BYTES);
    encoder.words.call(number::WRITE_DISPATCHED, &[high, low]);
}

/// Turns counting on with the first query of a kind and off with the last.
fn count(encoder: &mut Encoder<'_>, kind: QueryKind, starts: bool) {
    let (running, method, value) = match kind {
        QueryKind::Samples { .. } => (&mut encoder.sample_queries, draw::COUNTS_SAMPLES, 1),
        QueryKind::Pipeline => (&mut encoder.stage_queries, draw::COUNTERS, EVERY_COUNTER),
    };
    let before = *running;
    *running = match starts {
        true => before + 1,
        false => before.saturating_sub(1),
    };
    let is_on = *running > 0;
    if is_on != (before > 0) {
        let value = if is_on { value } else { 0 };
        encoder.words.one(Engine::Drawing, method, value);
    }
}

pub(super) fn begin(encoder: &mut Encoder<'_>, kind: QueryKind, slot: u64) {
    encoder.enter(Engine::Drawing);
    count(encoder, kind, true);
    match kind {
        QueryKind::Samples { .. } => report(encoder, PASSED_SAMPLES, slot),
        QueryKind::Pipeline => write_counts(encoder, slot),
    }
}

pub(super) fn end(encoder: &mut Encoder<'_>, kind: QueryKind, slot: u64) {
    encoder.enter(Engine::Drawing);
    match kind {
        QueryKind::Samples { .. } => report(encoder, PASSED_SAMPLES, slot + END_OF_SAMPLES),
        QueryKind::Pipeline => write_counts(encoder, slot + END_OF_COUNTS),
    }
    count(encoder, kind, false);
    encoder.words.write_word(slot + READY_AT, 1);
}

pub(super) fn reset(encoder: &mut Encoder<'_>, slots: Range) {
    encoder.enter(Engine::Drawing);
    for own in 0..slots.bytes / u64::from(SLOT_BYTES) {
        let ready = slots.address + own * u64::from(SLOT_BYTES) + READY_AT;
        encoder.words.write_word(ready, 0);
        encoder.words.write_word(ready + 4, 0);
    }
}

pub(super) fn read(encoder: &mut Encoder<'_>, kind: QueryKind, slot: u64, to: u64, waits: bool) {
    const IS_NUMBER: u32 = 0;
    const IS_TRUTH: u32 = 1;
    let zeros = encoder.driver.zeros();
    encoder.enter(Engine::Drawing);
    let words = &mut encoder.words;
    if waits {
        words.wait_for_word(Engine::Drawing, slot + READY_AT, 1);
    }
    see_memory(words);
    let (count, end) = match kind {
        QueryKind::Samples { .. } => (1, END_OF_SAMPLES),
        QueryKind::Pipeline => (COUNTED as u64, END_OF_COUNTS),
    };
    let way = match kind {
        QueryKind::Samples { is_exact: false } => IS_TRUTH,
        _ => IS_NUMBER,
    };
    let mut difference = |start: u64, end: u64, to: u64, way: u32| {
        let [start, end, to] = [start, end, to].map(halves);
        let values = [start[1], start[0], end[1], end[0], to[1], to[0], way];
        words.call(number::DIFFERENCE, &values);
    };
    for place in 0..count {
        let own = slot + place * REPORT_BYTES;
        difference(own, own + end, to + place * 8, way);
    }
    difference(zeros, slot + READY_AT, to + count * 8, IS_NUMBER);
}
