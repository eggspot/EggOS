//! Queries. Each render backend counts the samples that pass in it and writes its own number, so
//! a shader of ours adds them up; the counts of the pipeline come from one place.

use super::encoder::{Encoder, event};
use crate::builtin::push_constant;
use crate::command::{COUNTED, QueryKind, Stages};
use crate::driver::GpuError;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_shader_compiler::amd::Generation;
use eggos_shader_compiler::builder::Builder;
use eggos_shader_compiler::ir::{
    Access, Alu, Execution, Few, Kind, Shader, Space, Stage, Value, Width,
};

/// A slot has room for 24 backends, a start and an end for each.
pub(super) const SLOT_BYTES: u32 = 512;
/// Where a word says that the slot is complete.
const READY_AT: u32 = SLOT_BYTES - 8;
/// The bytes of the pipeline's counts at one moment.
const COUNTS_BYTES: u32 = 14 * 8;
const BACKEND_BYTES: u32 = 16;

/// The place of each of [`crate::command::Counted`] among the numbers that the engine writes.
const COUNTED_PLACES: [u32; COUNTED] = [7, 6, 3, 4, 5, 2, 1, 0, 8, 9, 10];

/// How the engine is told to write its counts of samples.
fn sample_event(generation: Generation) -> u32 {
    const LATE: u32 = 57 | 1 << 8;
    match generation >= Generation::Gfx11 {
        true => LATE,
        false => event::COUNT_SAMPLES,
    }
}

/// Has every backend count, since RDNA 3.
pub(super) fn start(encoder: &mut Encoder<'_>) {
    const CHOOSE: u32 = 56 | 1 << 8;
    const APART: u32 = 2 << 9;
    let backends = u64::from(encoder.driver().backends);
    let low = (backends << 11) as u32;
    let high = (backends >> 21) as u32;
    let where_to = u64::from(APART | low) | u64::from(high) << 32;
    encoder.event_to(CHOOSE, where_to);
}

pub(super) fn begin(encoder: &mut Encoder<'_>, kind: QueryKind, slot: u64) {
    match kind {
        QueryKind::Samples { .. } => {
            encoder.count_samples(true);
            let generation = encoder.words.generation;
            encoder.event_to(sample_event(generation), slot);
        }
        QueryKind::Pipeline => encoder.event_to(event::COUNT_WORK, slot),
    }
}

pub(super) fn end(encoder: &mut Encoder<'_>, kind: QueryKind, slot: u64) {
    match kind {
        QueryKind::Samples { .. } => {
            let generation = encoder.words.generation;
            encoder.event_to(sample_event(generation), slot + 8);
            encoder.count_samples(false);
        }
        QueryKind::Pipeline => {
            encoder.event_to(event::COUNT_WORK, slot + u64::from(COUNTS_BYTES));
        }
    }
    encoder.release(event::ALL_DONE, 1, slot + u64::from(READY_AT), 1);
}

pub(super) fn read(
    encoder: &mut Encoder<'_>,
    kind: QueryKind,
    slot: u64,
    to: u64,
    waits: bool,
) -> Result<(), GpuError> {
    if waits {
        encoder.wait(slot + u64::from(READY_AT), 1, u32::MAX);
        if matches!(kind, QueryKind::Samples { .. }) {
            const IS_WRITTEN: u32 = 1 << 31;
            let backends = encoder.driver().backends;
            for backend in (0..u32::BITS).filter(|backend| backends >> backend & 1 != 0) {
                let end = slot + u64::from(backend * BACKEND_BYTES) + 12;
                encoder.wait(end, IS_WRITTEN, IS_WRITTEN);
            }
        }
    }
    let native = encoder.driver().query_pipeline(kind)?;
    let halves = |address: u64| [address as u32, (address >> 32) as u32];
    let ([from_low, from_high], [to_low, to_high]) = (halves(slot), halves(to));
    encoder.run_own(
        &Arc::clone(&native),
        &[from_low, from_high, to_low, to_high],
    )?;
    let mut barrier = crate::command::Barrier::after_compute();
    barrier.to = Stages::ALL;
    encoder.barrier(&barrier)
}

fn address(builder: &mut Builder, place: u32) -> Value {
    let [low, high] = [place, place + 1].map(|place| push_constant(builder, place));
    builder.alu_to(Alu::Join, &[low, high], Width::W64)
}

fn load(builder: &mut Builder, from: Value, at: u32, count: usize) -> Vec<Value> {
    let further = builder.constant(at.into(), Width::W64);
    let address = builder.iadd(from, further);
    let read = Kind::Read {
        space: Space::Global,
        address,
        alignment: 4,
        access: Access::default(),
    };
    builder.several(read, Width::W32, count)
}

fn difference(builder: &mut Builder, start: [Value; 2], end: [Value; 2]) -> Value {
    let [start, end] = [start, end].map(|halves| builder.alu_to(Alu::Join, &halves, Width::W64));
    builder.alu(Alu::ISub, &[end, start])
}

/// Puts numbers of 64 bits one after another.
fn store(builder: &mut Builder, to: Value, numbers: &[Value]) {
    for (place, pair) in (0..).zip(numbers.chunks(2)) {
        let further = builder.constant(place * 16, Width::W64);
        let address = builder.iadd(to, further);
        builder.effect(Kind::Write {
            space: Space::Global,
            address,
            values: Few::new(pair),
            alignment: 4,
            access: Access::default(),
        });
    }
}

/// The shader that adds up a slot: its results, then one where it was complete.
pub(super) fn reader(kind: QueryKind, backends: u32) -> Shader {
    let mut shader = Shader::new(Stage::Compute);
    shader.execution = Execution {
        workgroup: [1; 3],
        ..Execution::default()
    };
    let mut builder = Builder::new(shader);
    let builder = &mut builder;
    let from = address(builder, 0);
    let to = address(builder, 2);
    let ready = load(builder, from, READY_AT, 1)[0];
    let mut results = Vec::new();
    let mut is_ready = builder.is_nonzero(ready);
    match kind {
        QueryKind::Samples { is_exact } => {
            let mut sum = builder.constant(0, Width::W64);
            for backend in (0..u32::BITS).filter(|backend| backends >> backend & 1 != 0) {
                let own = load(builder, from, backend * BACKEND_BYTES, 4);
                let written = builder.constant(1 << 31, Width::W32);
                let both = builder.alu(Alu::And, &[own[1], own[3]]);
                let both = builder.alu(Alu::And, &[both, written]);
                let both = builder.is_nonzero(both);
                is_ready = builder.alu(Alu::And, &[is_ready, both]);
                let more = difference(builder, [own[0], own[1]], [own[2], own[3]]);
                sum = builder.iadd(sum, more);
            }
            if !is_exact {
                let any = builder.is_nonzero(sum);
                let [none, one] = [0, 1].map(|number| builder.constant(number, Width::W64));
                sum = builder.select(any, one, none);
            }
            results.push(sum);
        }
        QueryKind::Pipeline => {
            for place in COUNTED_PLACES {
                let start = load(builder, from, place * 8, 2);
                let end = load(builder, from, COUNTS_BYTES + place * 8, 2);
                results.push(difference(builder, [start[0], start[1]], [end[0], end[1]]));
            }
        }
    }
    let [none, one] = [0, 1].map(|number| builder.constant(number, Width::W64));
    let ready = builder.select(is_ready, one, none);
    results.push(ready);
    store(builder, to, &results);
    core::mem::replace(builder, Builder::new(Shader::new(Stage::Compute))).finish()
}
