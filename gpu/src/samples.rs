//! Where the samples of a pixel are, and when a shader runs for each of them.

use crate::pipeline::RenderState;
use alloc::borrow::Cow;
use eggos_shader_compiler::ir::Shader;

const ONE: [[u8; 2]; 1] = [[8, 8]];
const TWO: [[u8; 2]; 2] = [[12, 12], [4, 4]];
const FOUR: [[u8; 2]; 4] = [[6, 2], [14, 6], [2, 10], [10, 14]];
const EIGHT: [[u8; 2]; 8] = [
    [9, 5],
    [7, 11],
    [13, 9],
    [5, 3],
    [3, 13],
    [1, 7],
    [11, 15],
    [15, 1],
];
const SIXTEEN: [[u8; 2]; 16] = [
    [9, 9],
    [7, 5],
    [5, 10],
    [12, 7],
    [3, 6],
    [10, 13],
    [13, 11],
    [11, 3],
    [6, 14],
    [8, 1],
    [4, 2],
    [2, 12],
    [0, 8],
    [15, 4],
    [14, 15],
    [1, 0],
];

/// The place of a sample among `count` in its pixel, in sixteenths across and down, as every
/// API has it.
pub(crate) fn usual_place(count: u32, sample: usize) -> [u8; 2] {
    let all: &[[u8; 2]] = match count {
        0 | 1 => &ONE,
        2 => &TWO,
        4 => &FOUR,
        8 => &EIGHT,
        _ => &SIXTEEN,
    };
    all[sample % all.len()]
}

/// The shader as it is run for each sample, where the program wants that and it doesn't say so.
pub(crate) fn for_samples<'a>(
    shader: &'a Shader,
    state: &RenderState,
    samples: u32,
) -> Cow<'a, Shader> {
    let wanted = state.multisampling.shades_samples;
    let is_wanted = wanted.is_some_and(|part| part.get() * samples as f32 > 1.0);
    if !is_wanted || shader.execution.per_sample {
        return Cow::Borrowed(shader);
    }
    let mut own = shader.clone();
    own.execution.per_sample = true;
    Cow::Owned(own)
}
