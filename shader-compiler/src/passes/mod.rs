//! What is done to a [`crate::ir::Shader`] between its front end and its back end: arrays
//! turned into values, dead code dropped, known results computed, bindings laid out in tables,
//! and what a GPU lacks written with what it has.

mod buffers;
mod clean;
mod flatten;
mod layout;
mod lower;
mod promote;
mod rewrite;
mod scopes;
mod simplify;
mod tails;
mod varyings;

pub use buffers::{BUFFER_DESCRIPTOR_BYTES, Bounds, lower_buffers};
pub use clean::remove_dead;
pub use flatten::flatten_small_branches;
pub use layout::{Placement, UnknownBinding, bindings_of, layout};
pub use lower::{Ability, Machine, Offsets, lower};
pub use promote::promote_locals;
pub use scopes::repair_scopes;
pub use simplify::simplify;
pub use tails::nest_exits;
pub use varyings::drop_unused_varyings;

use crate::ir::Shader;

const MOST_ROUNDS: usize = 8;

/// Makes `shader` smaller without changing what it computes: what every front end calls once
/// its shader is written.
pub fn optimise(shader: &mut Shader) {
    promote_locals(shader);
    for _ in 0..MOST_ROUNDS {
        let mut is_changed = simplify(shader);
        is_changed |= remove_dead(shader);
        is_changed |= nest_exits(shader);
        is_changed |= flatten_small_branches(shader);
        if !is_changed {
            break;
        }
        promote_locals(shader);
    }
}
