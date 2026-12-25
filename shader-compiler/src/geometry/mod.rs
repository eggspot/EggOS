//! What stands between the vertices of a draw and the triangles a GPU fills, as compute shaders
//! that are the same on every GPU: tessellation, geometry shaders, captured vertices, cull
//! distances, task shaders and mesh shaders. The back ends only know vertex, fragment and compute
//! shaders.
//!
//! [`expand`] and [`expand_mesh`] turn a pipeline into steps, compute shaders, and a last draw.
//! All of them find what they need in the draw block, [`DRAW_BLOCK_BYTES`] of memory bound as the
//! descriptor table [`DRAW_TABLE`]. For a draw the driver
//! 1. writes the block's [`given`] part, copying what is only known on the GPU into it;
//! 2. runs the first step as one group;
//! 3. runs every other step with the counts of groups at [`left::STEPS`] and 16 bytes further for
//!    each, after a barrier for memory, caches of constants and indirect arguments;
//! 4. after such a barrier draws with the arguments at [`left::DRAW`]: indices of 32 bits with a
//!    restart at all ones, in a buffer that starts at the block's [`given::HEAP`], or none, as
//!    [`LastDraw`] says;
//! 5. runs all of it again with more memory where [`left::IS_TOO_MUCH`] says so: nothing was
//!    drawn or captured then, and [`left::NEEDED`] is how much the steps so far asked for.
//!
//! The fragment shader goes through [`after_expansion`] first.

mod assembly;
mod block;
mod capture;
mod culling;
mod emission;
mod fetch;
mod layout;
mod mesh;
mod patches;
mod plan;
mod tessellator;
#[cfg(test)]
mod tests;
mod vertices;

pub use assembly::Assembly;
pub use block::{DRAW_BLOCK_BYTES, DRAW_TABLE, given, left};

use crate::attributes::Attribute;
use crate::builder::Builder;
use crate::ir::{InputPlace, Interpolation, Kind, Shader, SystemValue, Topology, Varying, slot};
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::vec::Vec;

/// A pipeline that starts with vertices. Its shaders went through [`crate::passes::lower`], so
/// that the slots they write are known.
#[derive(Debug, Clone, Copy)]
pub struct Pipeline<'a> {
    pub vertex: &'a Shader,
    pub control: Option<&'a Shader>,
    pub evaluation: Option<&'a Shader>,
    pub geometry: Option<&'a Shader>,
    pub attributes: &'a [Attribute],
    pub assembly: Assembly,
    /// Whether the index at [`given::RESTART`] starts a new strip.
    pub has_restart: bool,
    /// Whether flat values come from a primitive's last vertex, not its first.
    pub provokes_last: bool,
    /// Whether anything is drawn at the end, not only captured.
    pub rasterises: bool,
    /// Whether the fragment shader wants the primitive's number.
    pub gives_primitive_number: bool,
    /// Whether the program counts the primitives, by [`given::COUNTED`].
    pub counts_primitives: bool,
    /// Whether the GPU leaves out primitives by their cull distances itself.
    pub has_cull_distances: bool,
}

/// A pipeline that starts with task or mesh shaders.
#[derive(Debug, Clone, Copy)]
pub struct MeshPipeline<'a> {
    pub task: Option<&'a Shader>,
    pub mesh: &'a Shader,
    pub rasterises: bool,
    pub has_cull_distances: bool,
}

/// The bytes a draw takes from its heap at most, for each thing it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeapNeeds {
    /// For each vertex of each instance, each corner that indices list for an instance, and
    /// each primitive of each instance that isn't a patch.
    pub vertex: u64,
    pub listed_vertex: u64,
    pub primitive: u64,
    /// For each patch, and what it may take more once it is divided as finely as can be.
    pub patch: u64,
    pub divided_patch: u64,
    /// For each task, each group of a mesh shader, and for any draw at all.
    pub task: u64,
    pub mesh: u64,
    pub draw: u64,
}

/// What a pipeline becomes.
#[derive(Debug, Clone, PartialEq)]
pub struct Expanded {
    /// The compute shaders, in their order.
    pub steps: Vec<Shader>,
    pub needs: HeapNeeds,
    /// The draw after them, where there is one.
    pub last: Option<LastDraw>,
}

/// The draw that is left for the GPU's own hardware.
#[derive(Debug, Clone, PartialEq)]
pub struct LastDraw {
    /// Its vertex shader, which takes no attributes.
    pub vertex: Shader,
    /// Points, lines or triangles, or strips of them.
    pub topology: Topology,
    pub has_indices: bool,
}

impl Pipeline<'_> {
    /// Whether the GPU can't draw it as it is.
    pub fn needs_expansion(&self) -> bool {
        let before = self.evaluation.unwrap_or(self.vertex);
        self.evaluation.is_some() || self.geometry.is_some() || self.follows(before)
    }

    /// Whether primitives go through a step of their own after `before`, a shader with no
    /// geometry shader after it.
    fn follows(&self, before: &Shader) -> bool {
        let culls =
            !self.has_cull_distances && before.outputs.iter().any(culling::is_cull_distance);
        !before.captures.is_empty() || self.counts_primitives || culls
    }

    /// How many streams of vertices it has.
    fn streams(&self) -> u8 {
        let mut last = 0;
        if let Some(geometry) = self.geometry {
            geometry.body.for_each(&mut |operation| {
                if let Kind::EmitVertex { stream } = operation.kind {
                    last = last.max(stream);
                }
            });
        }
        last + 1
    }
}

/// The steps and the last draw of `pipeline`.
pub fn expand(pipeline: &Pipeline) -> Expanded {
    plan::expand(pipeline)
}

/// The steps and the last draw of `pipeline`, whose draws are counts of groups.
pub fn expand_mesh(pipeline: &MeshPipeline) -> Expanded {
    plan::expand_mesh(pipeline)
}

/// The primitive's number as an output of a vertex and an input of a fragment.
fn primitive_number() -> Varying {
    Varying {
        float: false,
        interpolation: Interpolation::Flat,
        ..Varying::float(slot::PRIMITIVE_ID, 1)
    }
}

struct NumberReader;

impl Rewriter for NumberReader {
    fn rewrite(&mut self, _builder: &mut Builder, kind: Kind) -> Option<Kind> {
        Some(match kind {
            Kind::System(SystemValue::PrimitiveId) => Kind::ReadInput {
                slot: slot::PRIMITIVE_ID,
                component: 0,
                index: None,
                vertex: None,
                place: InputPlace::Declared,
            },
            kind => kind,
        })
    }
}

/// `fragment` for the last draw: what a primitive gives, its number too, comes from its vertices.
pub fn after_expansion(fragment: &Shader) -> Shader {
    let mut shader = fragment.clone();
    for input in &mut shader.inputs {
        if input.per_primitive {
            *input = fetch::as_flat(*input);
        }
    }
    let mut wants_number = false;
    shader.body.for_each(&mut |operation| {
        wants_number |= operation.kind == Kind::System(SystemValue::PrimitiveId);
    });
    let number = primitive_number();
    if wants_number && !shader.inputs.iter().any(|one| one.slot == number.slot) {
        shader.inputs.push(number);
    }
    rewrite(&mut shader, &mut NumberReader);
    shader
}
