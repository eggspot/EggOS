//! Copies acceleration structures: whole ones, as small as they can be, and to and from what a
//! program keeps in a file.

use super::build::{given, leave_groups, own};
use super::memory::{self, SERIALISED_HEADER_BYTES, StructureKind, header, instance, node};
use crate::builder::Builder;
use crate::ir::{Alu, Shader, Value, Width};
use crate::steps::code;
use crate::steps::{self, GROUP, for_all, once};
use alloc::vec::Vec;

/// What a copy is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StructureCopy {
    /// The same structure elsewhere. It never has room it doesn't need, so this is the compact
    /// copy too.
    Whole,
    /// The structure after a header and the addresses of the structures it has instances of.
    Serialise,
    /// The structure back from that, with the addresses the program put there.
    Deserialise,
}

const CHUNK: u32 = 16;
/// Where the copied bytes come from and go to, and how many chunks there are: in the places of
/// two areas and a number that no copy needs otherwise.
const FROM: u32 = own::BOUNDS;
const TO: u32 = own::BOUNDS + 8;
const CHUNKS: u32 = own::DIGITS;
/// The structure whose handles are read or written, and where they are.
const HANDLES: u32 = own::BOUNDS + 16;

/// The steps of a copy from [`given::SOURCE`] to [`given::DESTINATION`], run as those of a build.
pub fn copy_steps(copy: StructureCopy) -> Vec<Shader> {
    let mut steps = alloc::vec![start(copy), copy_body()];
    match copy {
        StructureCopy::Whole => {}
        StructureCopy::Serialise => steps.push(copy_handles(true)),
        StructureCopy::Deserialise => steps.push(copy_handles(false)),
    }
    steps
}

/// Says that `size` bytes go from the address at one byte of the block to the one at another, or
/// nowhere when both are the same.
pub(super) fn size_body(builder: &mut Builder, (from, to): (u32, u32), size: Value) {
    let from = steps::address(builder, from);
    let to = steps::address(builder, to);
    leave_body(builder, [from, to], size);
}

fn leave_body(builder: &mut Builder, [from, to]: [Value; 2], size: Value) {
    steps::leave(builder, FROM, &[from]);
    steps::leave(builder, TO, &[to]);
    let down = builder.integer(CHUNK.trailing_zeros());
    let chunks = builder.alu(Alu::ShiftRight, &[size, down]);
    let chunks = builder.alu_to(Alu::Low, &[chunks], Width::W32);
    let is_same = builder.alu(Alu::IEqual, &[from, to]);
    let zero = builder.integer(0);
    let chunks = builder.select(is_same, zero, chunks);
    steps::leave(builder, CHUNKS, &[chunks]);
    let groups = code::groups_for(builder, chunks, GROUP);
    leave_groups(builder, 1, groups);
}

pub(super) fn copy_body() -> Shader {
    for_all(CHUNKS, |builder, number| {
        let [from, to] = [FROM, TO].map(|at| {
            let start = steps::address(builder, at);
            code::element(builder, start, number, CHUNK)
        });
        let words = code::load(builder, from, 4);
        code::store(builder, to, &words);
    })
}

fn start(copy: StructureCopy) -> Shader {
    once(|builder| {
        let source = steps::address(builder, given::SOURCE);
        let destination = steps::address(builder, given::DESTINATION);
        match copy {
            StructureCopy::Whole => {
                let size = load_wide(builder, source, header::SIZE);
                leave_body(builder, [source, destination], size);
            }
            StructureCopy::Serialise => {
                let size = load_wide(builder, source, header::SIZE);
                let all = load_wide(builder, source, header::SERIALISED_SIZE);
                let handles = load_wide(builder, source, header::HANDLES);
                let name = [0, 1, 2, 3, 4, 5, 6, 7]
                    .map(|word| steps::word(builder, given::IDENTIFIER + word * 4));
                code::store(builder, destination, &name);
                let sizes = code::after_known(builder, destination, 32);
                code::store(builder, sizes, &[all, size, handles]);
                let body = body_after(builder, destination, handles);
                leave_body(builder, [source, body], size);
                size_handles(builder, handles, destination);
            }
            StructureCopy::Deserialise => {
                let size = load_wide(builder, source, 40);
                let handles = load_wide(builder, source, 48);
                let body = body_after(builder, source, handles);
                leave_body(builder, [body, destination], size);
                size_handles(builder, handles, source);
            }
        }
    })
}

fn load_wide(builder: &mut Builder, address: Value, at: u32) -> Value {
    let place = code::after_known(builder, address, at);
    let halves = code::load(builder, place, 2);
    code::join(builder, halves[0], halves[1])
}

/// Where the structure starts in the serialised one at `start`.
fn body_after(builder: &mut Builder, start: Value, handles: Value) -> Value {
    let first = code::after_known(builder, start, SERIALISED_HEADER_BYTES);
    let [handles, _] = code::halves(builder, handles);
    code::element(builder, first, handles, 8)
}

fn size_handles(builder: &mut Builder, handles: Value, serialised: Value) {
    let [handles, _] = code::halves(builder, handles);
    steps::leave(builder, own::LEAVES, &[handles]);
    let first = code::after_known(builder, serialised, SERIALISED_HEADER_BYTES);
    steps::leave(builder, HANDLES, &[first]);
    let groups = code::groups_for(builder, handles, GROUP);
    leave_groups(builder, 2, groups);
}

/// Copies the address each instance has out of the structure at the source, or into the one at
/// the destination.
fn copy_handles(is_out: bool) -> Shader {
    for_all(own::LEAVES, |builder, number| {
        let at = if is_out {
            given::SOURCE
        } else {
            given::DESTINATION
        };
        let structure = steps::address(builder, at);
        let leaves = steps::word(builder, own::LEAVES);
        let nodes = memory::node_count(builder, leaves);
        let after_header = code::after_known(builder, structure, header::BYTES);
        let first = code::element(builder, after_header, nodes, node::BYTES);
        let bytes = StructureKind::Top.leaf_bytes();
        let leaf = code::element(builder, first, number, bytes);
        let own = code::after_known(builder, leaf, instance::STRUCTURE);
        let handles = steps::address(builder, HANDLES);
        let handle = code::element(builder, handles, number, 8);
        let (from, to) = if is_out { (own, handle) } else { (handle, own) };
        let words = code::load(builder, from, 2);
        code::store(builder, to, &words);
    })
}
