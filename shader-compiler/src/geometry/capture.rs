//! Writes captured vertices to the program's buffers, primitive after primitive in the order they
//! were drawn, only whole ones and only as many as every buffer of the stream has room for.

use super::block::{self, Area, Word, given};
use super::emission::Emission;
use super::vertices::{GROUP, into_compute, invocation};
use crate::builder::Builder;
use crate::ir::{Alu, Capture, Shader, Stage, Value, Width};
use crate::steps::code;
use crate::steps::sums::Sums;
use alloc::vec::Vec;

/// Where the counts of primitives, their sums and those of their blocks are.
pub(super) const CAPTURE_AREAS: [Area; 3] =
    [Area::CaptureCounts, Area::CaptureSums, Area::CaptureBlocks];

/// What is captured of a draw, or only counted.
#[derive(Debug, Clone)]
pub(super) struct Capturing {
    pub captures: Vec<Capture>,
    pub strides: [u32; 4],
    pub sums: Sums,
}

struct Buffer {
    address: Value,
    bytes: Value,
    start: Value,
    counter: Value,
}

fn buffer(builder: &mut Builder, number: u8) -> Buffer {
    let at = given::CAPTURE_BUFFERS + u32::from(number) * given::CAPTURE_BUFFER_BYTES;
    Buffer {
        address: block::address(builder, at),
        bytes: block::word(builder, at + 8),
        start: block::word(builder, at + 12),
        counter: block::address(builder, at + 16),
    }
}

impl Capturing {
    pub(super) fn of(shader: &Shader, streams: usize) -> Self {
        Self {
            captures: shader.captures.clone(),
            strides: shader.capture_strides,
            sums: block::sums_of(CAPTURE_AREAS, crate::ir::number(streams), Word::Invocations),
        }
    }

    /// The buffers a stream goes to, each once.
    fn buffers(&self, stream: u8) -> Vec<u8> {
        let mut buffers: Vec<u8> = self
            .captures
            .iter()
            .filter(|capture| capture.stream == stream)
            .map(|capture| capture.buffer)
            .collect();
        buffers.sort_unstable();
        buffers.dedup();
        buffers
    }

    /// The bytes a primitive takes in a buffer, never none.
    fn primitive_bytes(&self, buffer: u8, corners: u32) -> u32 {
        (self.strides[usize::from(buffer)] * corners).max(1)
    }

    /// The step in the middle of the sums: how many primitives of each stream there are, and how
    /// many of them fit.
    pub(super) fn limit(&self, emission: &Emission) -> Shader {
        self.sums.add_all(|builder, totals| {
            for (column, (&stream, &total)) in (0u8..).zip(emission.streams.iter().zip(totals)) {
                let buffers = self.buffers(stream);
                let mut limit = match buffers.is_empty() {
                    true => builder.integer(0),
                    false => total,
                };
                for &number in &buffers {
                    let buffer = buffer(builder, number);
                    let start = builder.alu(Alu::UMin, &[buffer.start, buffer.bytes]);
                    let left = builder.alu(Alu::ISub, &[buffer.bytes, start]);
                    let bytes = self.primitive_bytes(number, emission.corners);
                    let most = code::divide(builder, left, bytes);
                    limit = builder.alu(Alu::UMin, &[limit, most]);
                }
                block::leave_number(builder, Word::CaptureLimit(column), limit);
                for &number in &buffers {
                    let buffer = buffer(builder, number);
                    let bytes = self.primitive_bytes(number, emission.corners);
                    let written = builder.imul_constant(limit, bytes);
                    let end = builder.iadd(buffer.start, written);
                    let is_wanted = is_address(builder, buffer.counter);
                    code::when(builder, is_wanted, |builder| {
                        code::store(builder, buffer.counter, &[end]);
                    });
                }
                let counted = block::address(builder, given::COUNTED + u32::from(stream) * 8);
                let is_wanted = is_address(builder, counted);
                code::when(builder, is_wanted, |builder| {
                    block::count_further(builder, counted, limit);
                    let there_were = code::after_known(builder, counted, 8);
                    block::count_further(builder, there_were, total);
                });
            }
        })
    }

    /// The last step: every invocation copies the primitives that one of the geometry shader's
    /// gave.
    pub(super) fn copy(&self, emission: &Emission) -> Shader {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let own = invocation(&mut builder);
        let count = block::number(&mut builder, Word::Invocations);
        let is_there = code::less(&mut builder, own, count);
        code::when(&mut builder, is_there, |builder| {
            let [counts, sums] = [Area::CaptureCounts, Area::CaptureSums].map(|area| {
                let start = block::area(builder, area);
                let place = code::element(builder, start, own, self.sums.columns * 4);
                code::load(builder, place, emission.streams.len())
            });
            for (column, &stream) in (0u8..).zip(&emission.streams) {
                if self.buffers(stream).is_empty() {
                    continue;
                }
                let [count, sum] = [&counts, &sums].map(|words| words[usize::from(column)]);
                let limit = block::number(builder, Word::CaptureLimit(column));
                code::for_each(builder, count, |builder, number| {
                    let place = builder.iadd(sum, number);
                    let has_room = code::less(builder, place, limit);
                    code::when(builder, has_room, |builder| {
                        let list = emission.listed(builder, own, column.into(), number);
                        let corners = code::load(builder, list, emission.corners as usize);
                        self.copy_primitive(builder, emission, stream, place, &corners);
                    });
                });
            }
        });
        into_compute(builder.finish(), [GROUP, 1, 1])
    }

    fn copy_primitive(
        &self,
        builder: &mut Builder,
        emission: &Emission,
        stream: u8,
        place: Value,
        corners: &[Value],
    ) {
        let vertices = block::area(builder, Area::Emitted);
        let first = builder.imul_constant(place, emission.corners);
        for number in self.buffers(stream) {
            let buffer = buffer(builder, number);
            let start = code::after(builder, buffer.address, buffer.start);
            for (corner, &vertex) in (0..).zip(corners) {
                let record = code::element(builder, vertices, vertex, emission.layout.bytes);
                let place = builder.iadd_constant(first, corner);
                let to = code::element(builder, start, place, self.strides[usize::from(number)]);
                let taken = self
                    .captures
                    .iter()
                    .filter(|capture| capture.stream == stream && capture.buffer == number);
                for capture in taken {
                    copy_components(builder, emission, capture, (record, to));
                }
            }
        }
    }
}

fn is_address(builder: &mut Builder, address: Value) -> Value {
    let [low, high] = code::halves(builder, address);
    let any = builder.alu(Alu::Or, &[low, high]);
    builder.is_nonzero(any)
}

/// Copies what `capture` says of the vertex at `from` to where its bytes start.
fn copy_components(
    builder: &mut Builder,
    emission: &Emission,
    capture: &Capture,
    (from, to): (Value, Value),
) {
    let mut offset = capture.offset;
    for component in capture.component..capture.component + capture.components {
        let Some(bytes) = emission.layout.bytes_of(capture.slot, component) else {
            continue;
        };
        for word in 0..bytes.len() as u32 / Width::W32.bytes() {
            let place = code::after_known(builder, from, bytes.start + word * 4);
            let value = code::load_word(builder, place);
            let place = code::after_known(builder, to, offset);
            code::store(builder, place, &[value]);
            offset += 4;
        }
    }
}
