//! What a stage does after the program's own code: clipping by a vertex of the eye's space,
//! colours kept between 0 and 1, one colour written to every target, and the alpha test.

use super::builtin::MOST_COLOURS;
use crate::dxso::state::Comparison;
use crate::ir::Stage;
use crate::source::compile::Compiler;
use crate::source::types::{Scalar, Type};
use crate::source::value::Operand;
use crate::source::{Place, Result};
use alloc::vec::Vec;

const COLOURS: [&str; 4] = [
    "gl_FrontColor",
    "gl_BackColor",
    "gl_FrontSecondaryColor",
    "gl_BackSecondaryColor",
];
const MOST_PLANES: u32 = 8;

fn four() -> Type {
    Type::vector(Scalar::Float, 4)
}

impl Compiler<'_> {
    /// What is still done to a vertex when the program is done with it.
    pub(super) fn finish_vertex(&mut self, place: Place) -> Result<()> {
        if let Some(vertex) = self.glsl.clip_vertex.clone() {
            let distances = self.state("gl_ClipDistance")?;
            let planes = self.state("gl_ClipPlane")?;
            let vertex = self.load(&vertex, place)?;
            for plane in 0..MOST_PLANES {
                let index = self.number(plane);
                let target = self.element(&distances, &index, place)?;
                let plane = self.element(&planes, &index, place)?;
                let plane = self.load(&plane, place)?;
                let distance = self.emitted(
                    crate::source::value::code::DOT,
                    Type::scalar(Scalar::Float),
                    &[vertex.id(), plane.id()],
                );
                self.store(&target, &distance, place)?;
            }
        }
        if !self.glsl.settings.clamps_colours {
            return Ok(());
        }
        let colours: Vec<Operand> = COLOURS
            .iter()
            .filter_map(|&name| self.glsl.passed.get(&(name.into(), true)).cloned())
            .collect();
        for colour in colours {
            let value = self.load(&colour, place)?;
            let zero = self.repeated(value.numeric(), 0.0);
            let one = self.repeated(value.numeric(), 1.0);
            let kept = self.extended(43, four(), &[&value, &zero, &one]);
            self.store(&colour, &kept, place)?;
        }
        Ok(())
    }

    fn finish_fragment(&mut self, place: Place) -> Result<()> {
        let broadcast = self.glsl.broadcast.clone();
        if let Some(colour) = &broadcast {
            let value = self.load(colour, place)?;
            for target in 0..self.glsl.settings.colour_count.clamp(1, MOST_COLOURS) {
                let output = self.colour_output(four(), target, 0);
                self.store(&output, &value, place)?;
            }
        }
        let Some(comparison) = self.glsl.settings.alpha_test else {
            return Ok(());
        };
        let first = match (broadcast, self.glsl.colours.clone()) {
            (Some(colour), _) => Some(colour),
            (None, Some(colours)) => {
                let first = self.number(0);
                Some(self.element(&colours, &first, place)?)
            }
            (None, None) => self.glsl.first_colour.clone(),
        };
        let Some(first) = first.filter(|colour| colour.of == four()) else {
            return Ok(());
        };
        let mark = match comparison {
            Comparison::Always => return Ok(()),
            Comparison::Never => None,
            Comparison::Less => Some("<"),
            Comparison::Equal => Some("=="),
            Comparison::LessEqual => Some("<="),
            Comparison::Greater => Some(">"),
            Comparison::NotEqual => Some("!="),
            Comparison::GreaterEqual => Some(">="),
        };
        let passes = match mark {
            None => self.truth(false),
            Some(mark) => {
                let first = self.load(&first, place)?;
                let alpha = self.part(&first, 3);
                let test = self.state("gl_AlphaTest")?;
                let reference = self.member(&test, "reference", place)?;
                let reference = self.load(&reference, place)?;
                self.binary(mark, &alpha, &reference, place)?
            }
        };
        let [dropped, after] = [(); 2].map(|()| self.module.id());
        self.branch_if(&passes, after, dropped);
        self.label(dropped);
        self.effect(252, &[]);
        self.code.is_ended = true;
        self.label(after);
        Ok(())
    }

    /// What is done once the program's `main` has returned.
    pub(super) fn finish_stage(&mut self) -> Result<()> {
        let place = Place::default();
        match self.stage {
            Stage::Vertex | Stage::TessellationEvaluation => self.finish_vertex(place),
            Stage::Fragment => self.finish_fragment(place),
            _ => Ok(()),
        }
    }
}
