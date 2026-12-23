//! The entry point: what its parameters and its result are to the pipeline, and how its stage
//! runs.

use super::resources::{PARAMETERS, given};
use super::signature::{Leaf, Packing, meaning, pack};
use super::{INPUTS, OUTPUTS, PATCH, is_colour_slot, usage_of};
use crate::dxso::state::semantic_slot;
use crate::ir::{Stage, number};
use crate::source::assemble::Id;
use crate::source::compile::{Compiler, Direction, Function, Symbol};
use crate::source::parse::split_number;
use crate::source::tree::{ExpressionKind, Name, Semantic, TypeName};
use crate::source::types::{Marks, Numeric, Scalar, StreamKind, Type};
use crate::source::value::order::{OUTPUTS as ORDERED_OUTPUTS, WORKGROUP};
use crate::source::value::{Held, Operand, code};
use crate::source::{Place, Result, fault};
use crate::spirv::numbers::{class, decoration};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::ops::Range;

const MOST_NUMBERS: u32 = 128;
const NO_SEMANTIC: &str = "a value that goes in or out of a stage needs a semantic";

/// A register between two stages, as a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Port {
    signature: usize,
    stream: u32,
    register: u32,
    column: u8,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Domain {
    #[default]
    Triangle,
    Quad,
    Line,
}

/// What the partitioning makes of a tessellation factor before it is used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Rounding {
    #[default]
    Kept,
    Whole,
    PowerOfTwo,
}

/// What a hull shader says about its patches.
#[derive(Debug, Clone, Default)]
pub(super) struct Hull {
    domain: Domain,
    rounding: Rounding,
    most_factor: Option<f64>,
    points: u32,
    patch_function: Option<Name>,
}

/// Which signature a value is in, which way it goes, and how many vertices have their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Side {
    signature: usize,
    is_output: bool,
    vertices: Option<u32>,
}

impl Side {
    const fn new(signature: usize, is_output: bool) -> Self {
        Self {
            signature,
            is_output,
            vertices: None,
        }
    }

    fn around(self, of: Type) -> Type {
        match self.vertices {
            Some(count) => Type::array(of, Some(count)),
            None => of,
        }
    }
}

/// A parameter or a result: which of its signature's leaves are its own.
#[derive(Debug, Clone)]
struct Passed {
    /// What one vertex has of it.
    of: Type,
    side: Side,
    leaves: Range<usize>,
}

#[derive(Debug)]
enum Role {
    /// A constant, a resource or a stream.
    Given(Operand),
    Passed {
        arrives: Option<Passed>,
        goes: Option<Passed>,
    },
}

/// What goes in and out of a function the pipeline calls.
#[derive(Debug, Default)]
struct Plan {
    roles: Vec<Role>,
    result: Option<Passed>,
    leaves: [Vec<Leaf>; 3],
}

/// Which numbers of a value go in each register.
fn rows(of: &Type, by_rows: bool, first: u8, cells: &mut Vec<Vec<u8>>) {
    match of {
        Type::Array(element, length) => {
            let step = element.count().unwrap_or(0) as u8;
            for index in 0..length.unwrap_or(0) as u8 {
                rows(element, by_rows, first + index * step, cells);
            }
        }
        Type::Numeric(Numeric {
            shape: crate::source::types::Shape::Matrix { vectors, length },
            ..
        }) => match by_rows {
            true => cells.extend(
                (0..*vectors).map(|row| (0..*length).map(|at| first + row * length + at).collect()),
            ),
            false => cells.extend((0..*length).map(|column| {
                (0..*vectors)
                    .map(|row| first + row * length + column)
                    .collect()
            })),
        },
        of => cells.push((first..).take(of.count().unwrap_or(1) as usize).collect()),
    }
}

/// How the pixels between vertices get a value, as Direct3D's tokens number it.
fn mode_of(marks: &Marks, scalar: Scalar, is_centroid: bool) -> u32 {
    let is_straight = u32::from(marks.has("noperspective"));
    if marks.has("nointerpolation") || scalar != Scalar::Float {
        1
    } else if marks.has("sample") {
        6 + is_straight
    } else if marks.has("centroid") || is_centroid {
        3 + 2 * is_straight
    } else {
        2 + 2 * is_straight
    }
}

/// Collects the values of one parameter or result.
struct Collector<'l> {
    leaves: &'l mut Vec<Leaf>,
    side: Side,
    stream: u32,
    place: Place,
}

impl Collector<'_> {
    /// Adds what is in a value of type `of`. `named` is the semantic it has, counted on over
    /// all that is in it; `step` is the element it is in an array of structs.
    fn add(
        &mut self,
        compiler: &Compiler<'_>,
        of: &Type,
        named: &mut Option<Semantic>,
        marks: &Marks,
        step: u32,
    ) -> Result<()> {
        match of {
            Type::Struct(inner) => {
                for member in &inner.members {
                    let mut own = member.marks.clone();
                    own.words.extend(marks.words.iter().cloned());
                    if member.marks.has("column_major") {
                        own.words.retain(|word| &**word != "row_major");
                    }
                    match named.is_some() {
                        true => self.add(compiler, &member.of, named, &own, 0)?,
                        false => {
                            let mut semantic = member.marks.semantic.clone();
                            self.add(compiler, &member.of, &mut semantic, &own, step)?;
                        }
                    }
                }
                Ok(())
            }
            Type::Array(element, Some(length)) if matches!(of.innermost(), Type::Struct(_)) => {
                for index in 0..*length {
                    self.add(compiler, element, named, marks, step * length + index)?;
                }
                Ok(())
            }
            _ => match named {
                Some(semantic) => self.add_leaf(compiler, of, semantic, marks, step),
                None => fault(self.place, NO_SEMANTIC),
            },
        }
    }

    fn add_leaf(
        &mut self,
        compiler: &Compiler<'_>,
        of: &Type,
        semantic: &mut Semantic,
        marks: &Marks,
        step: u32,
    ) -> Result<()> {
        let (Some(numeric), Some(1..=MOST_NUMBERS)) = (of.innermost().numeric(), of.count()) else {
            let text = alloc::format!("'{}' can't go between stages", of.said());
            return fault(self.place, text);
        };
        let scalar = match numeric.of {
            Scalar::Bool => Scalar::Uint,
            of if of.width().bits() > 32 => {
                return fault(self.place, "64-bit numbers can't go between stages");
            }
            of if of.is_float() => Scalar::Float,
            of if of.is_signed() => Scalar::Int,
            _ => Scalar::Uint,
        };
        let mut cells = Vec::new();
        rows(of, marks.by_rows() == Some(true), 0, &mut cells);
        let count = number(cells.len());
        let (name, extra, is_centroid) = match semantic.name.strip_suffix("_CENTROID") {
            Some(rest) => {
                let (name, index) = split_number(rest);
                (Rc::from(name), index, true)
            }
            None => (semantic.name.clone(), 0, false),
        };
        let index = semantic.index + extra + step * count;
        semantic.index += count;
        let Some(system) = compiler.meaning_of(&name, index, self.side) else {
            let text = alloc::format!("the semantic '{name}{index}' has no meaning here");
            return fault(self.place, text);
        };
        let is_read_apart = system == meaning::PRIMITIVE
            && !self.side.is_output
            && compiler.stage != Stage::Fragment;
        let mut leaf = Leaf {
            of: of.clone(),
            name,
            index,
            system,
            scalar,
            cells,
            places: Vec::new(),
            mode: mode_of(marks, scalar, is_centroid),
            stream: self.stream,
            number: 0,
            has_register: system < meaning::DEPTH && !is_read_apart,
        };
        if compiler.hlsl.is_old {
            compiler.place_old(&mut leaf, self.side);
        }
        self.leaves.push(leaf);
        Ok(())
    }
}

impl Compiler<'_> {
    /// What a semantic of a Direct3D 9 shader means; `None` when it can't be there.
    fn old_meaning(&self, name: &str, index: u32, side: Side) -> Option<u32> {
        let passed = |name: &str| {
            let slot = semantic_slot(usage_of(name)?, index);
            Some(match slot {
                Some(_) => meaning::NONE,
                None => meaning::LOST,
            })
        };
        match (self.stage, side.is_output) {
            (Stage::Vertex, false) => usage_of(name).map(|_| meaning::NONE),
            (Stage::Vertex, true) => match name {
                "POSITION" | "SV_POSITION" if index == 0 => Some(meaning::POSITION),
                "PSIZE" if index == 0 => Some(meaning::POINT_SIZE),
                name => passed(name),
            },
            (_, false) => match name {
                "VPOS" | "SV_POSITION" => Some(meaning::PIXEL),
                "VFACE" | "SV_ISFRONTFACE" => Some(meaning::FACING),
                "TEXCOORD" if self.hlsl.old_state.point_coordinates => {
                    Some(meaning::POINT_COORDINATE)
                }
                "POSITION" => Some(meaning::LOST),
                name => passed(name),
            },
            (_, true) => match name {
                "COLOR" | "SV_TARGET" => Some(meaning::TARGET),
                "DEPTH" | "SV_DEPTH" => Some(meaning::DEPTH),
                _ => None,
            },
        }
    }

    /// What a semantic means where it is; `None` when it can't be there.
    fn meaning_of(&self, name: &str, index: u32, side: Side) -> Option<u32> {
        if self.hlsl.is_old {
            return self.old_meaning(name, index, side);
        }
        let stage = self.stage;
        let is_vertex_input = stage == Stage::Vertex && !side.is_output;
        let is_pixel_input = stage == Stage::Fragment && !side.is_output;
        let is_pixel_output = stage == Stage::Fragment && side.is_output;
        let is_compute = stage == Stage::Compute;
        let is_drawn = side.is_output
            && matches!(
                stage,
                Stage::Vertex | Stage::TessellationEvaluation | Stage::Geometry
            );
        let only = |is_there: bool, system: u32| is_there.then_some(system);
        let or_plain = |is_there: bool, system: u32| match is_there {
            true => Some(system),
            false => Some(meaning::NONE),
        };
        let is_compatible = self.hlsl.is_compatible;
        match name {
            "POSITION" if is_compatible && (is_pixel_input || is_drawn) && index == 0 => {
                Some(meaning::POSITION)
            }
            "VPOS" if is_compatible && is_pixel_input => Some(meaning::PIXEL),
            "VFACE" if is_compatible && is_pixel_input => Some(meaning::FACING),
            "SV_TARGET" | "COLOR" if is_pixel_output => Some(meaning::TARGET),
            "SV_DEPTH" | "DEPTH" if is_pixel_output => Some(meaning::DEPTH),
            "SV_DEPTHGREATEREQUAL" => only(is_pixel_output, meaning::DEPTH_GREATER),
            "SV_DEPTHLESSEQUAL" => only(is_pixel_output, meaning::DEPTH_LESS),
            "SV_STENCILREF" => only(is_pixel_output, meaning::STENCIL),
            "SV_COVERAGE" => only(stage == Stage::Fragment, meaning::COVERAGE),
            _ if is_pixel_output => None,
            "SV_DISPATCHTHREADID" => only(is_compute, meaning::DISPATCH),
            "SV_GROUPID" => only(is_compute, meaning::GROUP),
            "SV_GROUPTHREADID" => only(is_compute, meaning::GROUP_THREAD),
            "SV_GROUPINDEX" => only(is_compute, meaning::GROUP_INDEX),
            _ if is_compute => None,
            "SV_POSITION" => or_plain(!is_vertex_input, meaning::POSITION),
            "SV_CLIPDISTANCE" => or_plain(!is_vertex_input, meaning::CLIP_DISTANCE),
            "SV_CULLDISTANCE" => or_plain(!is_vertex_input, meaning::CULL_DISTANCE),
            "SV_RENDERTARGETARRAYINDEX" => or_plain(is_pixel_input || is_drawn, meaning::LAYER),
            "SV_VIEWPORTARRAYINDEX" => or_plain(is_pixel_input || is_drawn, meaning::VIEWPORT),
            "SV_VERTEXID" => or_plain(is_vertex_input, meaning::VERTEX),
            "SV_INSTANCEID" => or_plain(is_vertex_input, meaning::INSTANCE),
            "SV_PRIMITIVEID" if is_vertex_input => None,
            "SV_PRIMITIVEID" => {
                let is_known = !side.is_output || stage == Stage::Geometry;
                or_plain(is_known, meaning::PRIMITIVE)
            }
            "SV_ISFRONTFACE" => or_plain(is_pixel_input, meaning::FRONT_FACE),
            "SV_SAMPLEINDEX" => only(is_pixel_input, meaning::SAMPLE),
            "SV_TESSFACTOR" | "SV_INSIDETESSFACTOR" if side.signature == PATCH => {
                match (self.hlsl.hull.domain, name) {
                    (Domain::Quad, "SV_TESSFACTOR") => Some(meaning::QUAD_EDGE),
                    (Domain::Quad, _) => Some(meaning::QUAD_INSIDE),
                    (Domain::Triangle, "SV_TESSFACTOR") => Some(meaning::TRIANGLE_EDGE),
                    (Domain::Triangle, _) => Some(meaning::TRIANGLE_INSIDE),
                    (Domain::Line, "SV_TESSFACTOR") => Some(meaning::LINE_DENSITY),
                    (Domain::Line, _) => None,
                }
            }
            "SV_DOMAINLOCATION" => only(stage == Stage::TessellationEvaluation, meaning::DOMAIN),
            "SV_GSINSTANCEID" => only(stage == Stage::Geometry, meaning::GEOMETRY_INSTANCE),
            "SV_OUTPUTCONTROLPOINTID" => {
                only(stage == Stage::TessellationControl, meaning::CONTROL_POINT)
            }
            name if name.starts_with("SV_") => None,
            _ => Some(meaning::NONE),
        }
    }

    /// Puts a value between Direct3D 9's stages where its usage says.
    fn place_old(&self, leaf: &mut Leaf, side: Side) {
        let is_between = (self.stage == Stage::Fragment) != side.is_output;
        if !is_between || leaf.system != meaning::NONE {
            return;
        }
        let Some(usage) = usage_of(&leaf.name) else {
            return;
        };
        leaf.places = (leaf.index..)
            .take(leaf.cells.len())
            .map(|index| (semantic_slot(usage, index).unwrap_or(0).into(), 0))
            .collect();
        leaf.has_register = false;
        let is_colour = leaf.places.iter().any(|&(slot, _)| is_colour_slot(slot));
        if is_colour && self.hlsl.old_state.is_flat {
            leaf.mode = 1;
        }
    }

    /// A tessellation factor as the partitioning uses it.
    pub(super) fn rounded_factor(&mut self, value: &Operand) -> Operand {
        let of = value.of.clone();
        match self.hlsl.hull.rounding {
            Rounding::Kept => value.clone(),
            Rounding::Whole => self.extended(9, of, &[value]),
            Rounding::PowerOfTwo => {
                let power = self.extended(30, of.clone(), &[value]);
                let power = self.extended(9, of.clone(), &[&power]);
                self.extended(29, of, &[&power])
            }
        }
    }

    /// `value` as `width` numbers of type `of`, zeros after its own.
    fn resized(&mut self, value: &Operand, of: Scalar, width: u32) -> Operand {
        let value = self.recast(value, of);
        let count = value.count();
        if count == width {
            return value;
        }
        if count > width {
            let parts: Vec<u8> = (0..width as u8).collect();
            return self.shuffled(&value, &parts);
        }
        let rest = self.zero(&Type::vector(of, width - count));
        self.construct(Type::vector(of, width), &[value, rest])
    }

    /// What `whole` has for a vertex, when each has its own.
    fn of_vertex(
        &mut self,
        whole: Operand,
        vertex: Option<&Operand>,
        place: Place,
    ) -> Result<Operand> {
        match vertex {
            Some(vertex) => self.element(&whole, vertex, place),
            None => Ok(whole),
        }
    }

    fn difference(&mut self, value: u32, base: u32, place: Place) -> Result<Operand> {
        let word = Type::scalar(Scalar::Uint);
        let [value, base] =
            [value, base].map(|number| self.built_in(number, word.clone(), false, &[]));
        self.binary("-", &value, &base, place)
    }

    /// A value the pipeline gives that isn't in a register.
    fn system_value(&mut self, leaf: &Leaf, place: Place) -> Result<Option<Operand>> {
        let word = Type::scalar(Scalar::Uint);
        let three = Type::vector(Scalar::Uint, 3);
        let floats = |count| Type::vector(Scalar::Float, count);
        let single = Numeric::vector(Scalar::Float, 1);
        let is_fragment = self.stage == Stage::Fragment;
        let flat: &[u32] = if is_fragment {
            &[decoration::FLAT]
        } else {
            &[]
        };
        let (number, of, marks) = match leaf.system {
            meaning::VERTEX => return self.difference(42, 4424, place).map(Some),
            meaning::INSTANCE => return self.difference(43, 4425, place).map(Some),
            meaning::PRIMITIVE => (7, word, flat),
            meaning::LAYER => (9, word, flat),
            meaning::VIEWPORT => (10, word, flat),
            meaning::SAMPLE => (18, word, flat),
            meaning::GEOMETRY_INSTANCE | meaning::CONTROL_POINT => (8, word, flat),
            meaning::DOMAIN => (13, floats(3), flat),
            meaning::GROUP => (26, three, flat),
            meaning::GROUP_THREAD => (27, three, flat),
            meaning::DISPATCH => (28, three, flat),
            meaning::GROUP_INDEX => (29, word, flat),
            meaning::POINT_COORDINATE => {
                let given = self.built_in(16, floats(2), false, &[]);
                let given = self.load(&given, place)?;
                let (zero, one) = (self.float(0.0), self.float(1.0));
                return Ok(Some(self.construct(floats(4), &[given, zero, one])));
            }
            meaning::COVERAGE => {
                let given = self.built_in(20, Type::array(word, Some(1)), false, flat);
                let first = self.number(0);
                let given = self.element(&given, &first, place)?;
                return self.load(&given, place).map(Some);
            }
            meaning::FRONT_FACE | meaning::FACING => {
                let given = self.built_in(17, Type::scalar(Scalar::Bool), false, &[]);
                let given = self.load(&given, place)?;
                let (yes, no) = match leaf.system {
                    meaning::FACING => (self.float(1.0), self.float(-1.0)),
                    _ => (self.number(u32::MAX), self.number(0)),
                };
                let of = yes.numeric();
                return Ok(Some(self.operate(code::SELECT, of, &[&given, &yes, &no])));
            }
            meaning::PIXEL => {
                let given = self.built_in(15, floats(4), false, &[]);
                let given = self.load(&given, place)?;
                let half = self.float(0.5);
                return self.binary("-", &given, &half, place).map(Some);
            }
            meaning::POSITION if is_fragment => {
                let given = self.built_in(15, floats(4), false, &[]);
                let given = self.load(&given, place)?;
                let first = self.shuffled(&given, &[0, 1, 2]);
                let inverse = self.part(&given, 3);
                let one = self.float(1.0);
                let depth = self.operate(code::FLOAT_DIVIDE, single, &[&one, &inverse]);
                return Ok(Some(self.construct(floats(4), &[first, depth])));
            }
            _ => return Ok(None),
        };
        let given = self.built_in(number, of, false, marks);
        self.load(&given, place).map(Some)
    }

    /// The variable of a register.
    fn port(&mut self, leaf: &Leaf, row: usize, side: Side) -> Operand {
        if leaf.system == meaning::POSITION {
            let of = side.around(Type::vector(Scalar::Float, 4));
            return self.built_in(0, of, side.is_output, &[]);
        }
        let (register, column) = leaf.places[row];
        let key = Port {
            signature: side.signature,
            stream: leaf.stream,
            register,
            column,
        };
        if let Some(known) = self.hlsl.ports.get(&key) {
            return known.clone();
        }
        let is_second = leaf.system == meaning::TARGET && self.hlsl.is_dual_source && register == 1;
        let of = side.around(Type::vector(leaf.scalar, number(leaf.cells[row].len())));
        let class = match side.is_output {
            true => class::OUTPUT,
            false => class::INPUT,
        };
        let id = self.module.variable(class, of.clone(), None, None);
        let location = if is_second { 0 } else { register };
        self.module.decorate(id, decoration::LOCATION, &[location]);
        self.module
            .decorate(id, decoration::COMPONENT, &[column.into()]);
        if is_second {
            self.module.decorate(id, decoration::INDEX, &[1]);
        }
        if leaf.stream != 0 {
            self.module.decorate(id, decoration::STREAM, &[leaf.stream]);
        }
        let is_between = self.stage == Stage::Fragment && !side.is_output;
        let kinds = [
            (side.signature == PATCH, decoration::PATCH),
            (is_between && leaf.mode == 1, decoration::FLAT),
            (
                is_between && matches!(leaf.mode, 3 | 5),
                decoration::CENTROID,
            ),
            (
                is_between && matches!(leaf.mode, 4 | 5 | 7),
                decoration::NO_PERSPECTIVE,
            ),
            (is_between && leaf.mode >= 6, decoration::SAMPLE),
        ];
        for (_, kind) in kinds.iter().filter(|(is_so, _)| *is_so) {
            self.module.decorate(id, *kind, &[]);
        }
        self.interface.push(id);
        let operand = match side.is_output {
            true => Operand::place(of, id),
            false => Operand::fixed(of, id),
        };
        self.hlsl.ports.insert(key, operand.clone());
        operand
    }

    /// The single numbers of a register that lie in the pipeline's own arrays: distances and
    /// tessellation factors.
    fn singles(
        &mut self,
        leaf: &Leaf,
        row: usize,
        side: Side,
        vertex: Option<&Operand>,
        place: Place,
    ) -> Result<Option<Vec<Operand>>> {
        let float = Type::scalar(Scalar::Float);
        let (whole, first) = match leaf.system {
            meaning::CLIP_DISTANCE | meaning::CULL_DISTANCE => {
                let key = (leaf.system, side.is_output);
                let total = self.hlsl.distances.get(&key).copied().unwrap_or(1);
                let built_in = match leaf.system {
                    meaning::CLIP_DISTANCE => 3,
                    _ => 4,
                };
                let of = side.around(Type::array(float, Some(total)));
                let whole = self.built_in(built_in, of, side.is_output, &[]);
                let whole = self.of_vertex(whole, vertex, place)?;
                let before: usize = leaf.cells[..row].iter().map(Vec::len).sum();
                (whole, leaf.number + number(before))
            }
            meaning::QUAD_EDGE | meaning::TRIANGLE_EDGE | meaning::LINE_DENSITY => {
                let of = Type::array(float, Some(4));
                let whole = self.built_in(11, of, side.is_output, &[decoration::PATCH]);
                (whole, leaf.index + number(row))
            }
            meaning::QUAD_INSIDE | meaning::TRIANGLE_INSIDE => {
                let of = Type::array(float, Some(2));
                let whole = self.built_in(12, of, side.is_output, &[decoration::PATCH]);
                (whole, leaf.index + number(row))
            }
            _ => return Ok(None),
        };
        let mut singles = Vec::new();
        for index in (first..).take(leaf.cells[row].len()) {
            let index = self.number(index);
            singles.push(self.element(&whole, &index, place)?);
        }
        Ok(Some(singles))
    }

    fn read_row(
        &mut self,
        leaf: &Leaf,
        row: usize,
        side: Side,
        vertex: Option<&Operand>,
        place: Place,
    ) -> Result<Operand> {
        let width = number(leaf.cells[row].len());
        if leaf.system == meaning::LOST {
            return Ok(self.zero(&Type::vector(leaf.scalar, width)));
        }
        if !side.is_output
            && let Some(value) = self.system_value(leaf, place)?
        {
            return Ok(self.resized(&value, leaf.scalar, width));
        }
        let value = match self.singles(leaf, row, side, vertex, place)? {
            Some(singles) => {
                let singles = self.loaded(&singles, place)?;
                self.construct(Type::vector(Scalar::Float, width), &singles)
            }
            None => {
                let port = self.port(leaf, row, side);
                let port = self.of_vertex(port, vertex, place)?;
                self.load(&port, place)?
            }
        };
        Ok(self.resized(&value, leaf.scalar, width))
    }

    /// The value of a leaf, of the type the program gave it.
    fn read_leaf(
        &mut self,
        leaf: &Leaf,
        side: Side,
        vertex: Option<&Operand>,
        place: Place,
    ) -> Result<Operand> {
        let own = leaf
            .of
            .innermost()
            .numeric()
            .map_or(leaf.scalar, |of| of.of);
        if is_plain(leaf) {
            let value = self.read_row(leaf, 0, side, vertex, place)?;
            return Ok(self.recast(&value, own));
        }
        let mut numbers = Vec::new();
        for (row, cells) in leaf.cells.iter().enumerate() {
            let value = self.read_row(leaf, row, side, vertex, place)?;
            let value = self.recast(&value, own);
            for (column, &cell) in (0..).zip(cells) {
                numbers.push((cell, self.part(&value, column)));
            }
        }
        numbers.sort_by_key(|(cell, _)| *cell);
        let numbers: Vec<Operand> = numbers.into_iter().map(|(_, value)| value).collect();
        Ok(self.construct(leaf.of.clone(), &numbers))
    }

    /// Keeps a tessellation factor in the bounds the shader gives.
    fn limited_factor(&mut self, value: &Operand, place: Place) -> Result<Operand> {
        let mut value = value.clone();
        if let Some(most) = self.hlsl.hull.most_factor {
            let most = self.float(most);
            let is_over = self.binary(">", &value, &most, place)?;
            value = self.operate(code::SELECT, most.numeric(), &[&is_over, &most, &value]);
        }
        Ok(match self.hlsl.hull.rounding {
            Rounding::PowerOfTwo => self.rounded_factor(&value),
            _ => value,
        })
    }

    fn write_row(
        &mut self,
        leaf: &Leaf,
        row: usize,
        value: &Operand,
        (side, vertex): (Side, Option<&Operand>),
        place: Place,
    ) -> Result<()> {
        let single = match leaf.system {
            meaning::LOST => return Ok(()),
            meaning::LAYER => Some((9, Scalar::Uint)),
            meaning::VIEWPORT => Some((10, Scalar::Uint)),
            meaning::PRIMITIVE => Some((7, Scalar::Uint)),
            meaning::DEPTH | meaning::DEPTH_GREATER | meaning::DEPTH_LESS => {
                Some((22, Scalar::Float))
            }
            meaning::STENCIL => Some((5014, Scalar::Uint)),
            meaning::POINT_SIZE => Some((1, Scalar::Float)),
            _ => None,
        };
        let promise = match leaf.system {
            meaning::DEPTH_GREATER => Some(14),
            meaning::DEPTH_LESS => Some(15),
            _ => None,
        };
        if let Some(mode) = promise {
            self.hlsl.modes.insert(mode, Vec::new());
        }
        if let Some((number, of)) = single {
            let target = self.built_in(number, Type::scalar(of), true, &[]);
            let value = self.resized(value, of, 1);
            return self.store(&target, &value, place);
        }
        if leaf.system == meaning::COVERAGE {
            let of = Type::array(Type::scalar(Scalar::Uint), Some(1));
            let whole = self.built_in(20, of, true, &[]);
            let first = self.number(0);
            let target = self.element(&whole, &first, place)?;
            let value = self.resized(value, Scalar::Uint, 1);
            return self.store(&target, &value, place);
        }
        if let Some(targets) = self.singles(leaf, row, side, vertex, place)? {
            for (index, target) in (0..).zip(&targets) {
                let mut one = self.part(value, index);
                one = self.recast(&one, Scalar::Float);
                if side.signature == PATCH {
                    one = self.limited_factor(&one, place)?;
                }
                self.store(target, &one, place)?;
            }
            return Ok(());
        }
        let port = self.port(leaf, row, side);
        let port = self.of_vertex(port, vertex, place)?;
        let mut value = match leaf.system {
            meaning::POSITION => self.resized(value, Scalar::Float, 4),
            _ => value.clone(),
        };
        let slot = leaf.places.get(row).map_or(0, |&(slot, _)| slot);
        let is_saturated = self.hlsl.is_old
            && self.hlsl.major < 3
            && self.stage == Stage::Vertex
            && leaf.system == meaning::NONE
            && is_colour_slot(slot);
        if is_saturated {
            let of = value.numeric();
            let (zero, one) = (self.repeated(of, 0.0), self.repeated(of, 1.0));
            value = self.extended(81, value.of.clone(), &[&value, &zero, &one]);
        }
        self.store(&port, &value, place)
    }

    /// Writes a value to the registers of its leaves.
    fn write_leaves(
        &mut self,
        value: &Operand,
        leaves: &[Leaf],
        side: Side,
        vertex: Option<&Operand>,
        place: Place,
    ) -> Result<()> {
        let mut first = 0;
        for leaf in leaves {
            for (row, cells) in leaf.cells.iter().enumerate() {
                let mut numbers = Vec::with_capacity(cells.len());
                match is_plain(leaf) && value.of == leaf.of {
                    true => numbers.push(self.recast(value, leaf.scalar)),
                    false => {
                        for &cell in cells {
                            let one = self.part(value, first + u32::from(cell));
                            numbers.push(self.recast(&one, leaf.scalar));
                        }
                    }
                }
                let of = Type::vector(leaf.scalar, number(cells.len()));
                let whole = self.construct(of, &numbers);
                self.write_row(leaf, row, &whole, (side, vertex), place)?;
            }
            first += leaf.of.count().unwrap_or(0);
        }
        Ok(())
    }

    /// The operand a parameter of type `of` starts as: each member of a struct on its own, and
    /// what all vertices have read in place where it can be.
    fn arriving(
        &mut self,
        of: &Type,
        leaves: &mut core::slice::Iter<'_, Leaf>,
        side: Side,
        place: Place,
    ) -> Result<Operand> {
        let whole = side.around(of.clone());
        if let Type::Struct(inner) = of {
            let mut parts = Vec::with_capacity(inner.members.len());
            for member in &inner.members {
                parts.push(self.arriving(&member.of, leaves, side, place)?);
            }
            return Ok(Operand {
                of: whole,
                held: Held::Parts(parts),
            });
        }
        let mut own = Vec::new();
        let mut left = of.count().unwrap_or(0);
        while left > 0 {
            let Some(leaf) = leaves.next() else {
                return fault(place, NO_SEMANTIC);
            };
            left = left.saturating_sub(leaf.of.count().unwrap_or(left));
            own.push(leaf);
        }
        if let ([leaf], Some(_)) = (&own[..], side.vertices)
            && is_read_in_place(leaf)
        {
            let port = self.port(leaf, 0, side);
            return Ok(Operand::fixed(port.of.clone(), port.id()));
        }
        let copy = self.temporary(&whole);
        for vertex in 0..side.vertices.unwrap_or(1) {
            let vertex = side.vertices.map(|_| self.number(vertex));
            let mut values = Vec::with_capacity(own.len());
            for leaf in &own {
                values.push(self.read_leaf(leaf, side, vertex.as_ref(), place)?);
            }
            let value = self.construct(of.clone(), &values);
            let target = self.of_vertex(copy.clone(), vertex.as_ref(), place)?;
            self.store(&target, &value, place)?;
        }
        if let [leaf] = &own[..]
            && self.stage == Stage::Fragment
            && leaf.system == meaning::NONE
            && leaf.scalar == Scalar::Float
        {
            let registers: Vec<(Id, u32)> = (0..leaf.cells.len())
                .map(|row| {
                    (
                        self.port(leaf, row, side).id(),
                        number(leaf.cells[row].len()),
                    )
                })
                .collect();
            self.hlsl.inputs.insert(copy.id(), registers);
        }
        Ok(copy)
    }

    /// Writes a function the pipeline calls, its inputs read before and its outputs written
    /// after.
    fn run(
        &mut self,
        function: &Rc<Function>,
        plan: &Plan,
        vertex: Option<&Operand>,
        place: Place,
    ) -> Result<()> {
        let mut parameters = BTreeMap::new();
        let mut outputs = Vec::new();
        for (formal, role) in function.parameters.iter().zip(&plan.roles) {
            let operand = match role {
                Role::Given(operand) => operand.clone(),
                Role::Passed { arrives, goes } => {
                    let operand = match arrives {
                        Some(passed) => {
                            let own = &plan.leaves[passed.side.signature][passed.leaves.clone()];
                            self.arriving(&passed.of, &mut own.iter(), passed.side, place)?
                        }
                        None => self.temporary(&formal.of),
                    };
                    if let Some(passed) = goes {
                        outputs.push((operand.clone(), passed));
                    }
                    operand
                }
            };
            parameters.insert(formal.name.clone(), Symbol::Operand(operand));
        }
        let result = self.run_here(function, None, parameters, place)?;
        if let Some(passed) = &plan.result {
            outputs.insert(0, (result, passed));
        }
        for (operand, passed) in outputs {
            let value = self.load(&operand, place)?;
            let own = &plan.leaves[passed.side.signature][passed.leaves.clone()];
            self.write_leaves(&value, own, passed.side, vertex, place)?;
        }
        Ok(())
    }
}

/// Whether a leaf is one vector or number in one register.
fn is_plain(leaf: &Leaf) -> bool {
    leaf.cells.len() == 1 && leaf.of.numeric().is_some_and(|of| !of.is_matrix())
}

fn is_read_in_place(leaf: &Leaf) -> bool {
    let is_there = match leaf.system {
        meaning::NONE => true,
        meaning::POSITION => leaf.of.count() == Some(4),
        _ => false,
    };
    is_there && is_plain(leaf) && leaf.of.numeric().is_some_and(|of| of.of == leaf.scalar)
}

/// The words that say what a geometry shader reads, their modes and how many vertices.
const PRIMITIVES: [(&str, u32); 5] = [
    ("point", 19),
    ("line", 20),
    ("lineadj", 21),
    ("triangle", 22),
    ("triangleadj", 23),
];

/// Adds the leaves of a value to the plan.
fn passed(
    compiler: &Compiler<'_>,
    plan: &mut Plan,
    of: &Type,
    semantic: Option<Semantic>,
    marks: &Marks,
    (side, stream, place): (Side, u32, Place),
) -> Result<Passed> {
    let leaves = &mut plan.leaves[side.signature];
    let first = leaves.len();
    let mut collector = Collector {
        leaves,
        side,
        stream,
        place,
    };
    let mut semantic = semantic;
    collector.add(compiler, of, &mut semantic, marks, 0)?;
    let end = collector.leaves.len();
    Ok(Passed {
        of: of.clone(),
        side,
        leaves: first..end,
    })
}

/// Which signature the outputs of the function are in.
fn output_side(compiler: &Compiler<'_>, is_of_patch: bool) -> Side {
    match compiler.stage {
        Stage::TessellationControl if is_of_patch => Side::new(PATCH, true),
        Stage::TessellationControl => Side {
            vertices: Some(compiler.hlsl.hull.points),
            ..Side::new(OUTPUTS, true)
        },
        _ => Side::new(OUTPUTS, true),
    }
}

/// Where a parameter that is read comes from, and what one vertex has of it.
fn input_side(
    compiler: &mut Compiler<'_>,
    parameter: &crate::source::tree::Parameter,
    of: &Type,
) -> (Side, Type) {
    let is_control = compiler.stage == Stage::TessellationControl;
    let patch = match &parameter.of.name {
        TypeName::Named(name) if matches!(&**name, "InputPatch" | "OutputPatch") => Some(name),
        _ => None,
    };
    let mode = PRIMITIVES
        .iter()
        .find(|(word, _)| parameter.qualifiers.has(word))
        .filter(|_| compiler.stage == Stage::Geometry);
    if let Some(&(_, mode)) = mode {
        compiler.hlsl.modes.insert(mode, Vec::new());
    }
    match of {
        Type::Array(element, Some(count)) if patch.is_some() || mode.is_some() => {
            let is_own = is_control && patch.is_some_and(|name| &**name == "OutputPatch");
            let signature = if is_own { OUTPUTS } else { INPUTS };
            let side = Side {
                vertices: Some(*count),
                ..Side::new(signature, is_own)
            };
            (side, (**element).clone())
        }
        of if compiler.stage == Stage::TessellationEvaluation => {
            (Side::new(PATCH, false), of.clone())
        }
        of => (Side::new(INPUTS, false), of.clone()),
    }
}

/// Finds what goes in and out of a function the pipeline calls, and where.
fn plan(compiler: &mut Compiler<'_>, function: &Rc<Function>, is_of_patch: bool) -> Result<Plan> {
    let syntax = &function.syntax;
    let mut plan = Plan::default();
    if function.result != Type::Void {
        let marks = compiler.marks(&syntax.qualifiers, None)?;
        let side = output_side(compiler, is_of_patch);
        let at = (side, 0, syntax.place);
        let semantic = syntax.semantic.clone();
        plan.result = Some(passed(
            compiler,
            &mut plan,
            &function.result,
            semantic,
            &marks,
            at,
        )?);
    }
    for (formal, parameter) in function.parameters.iter().zip(&syntax.parameters) {
        let (qualifiers, declarator) = (&parameter.qualifiers, &parameter.declarator);
        let place = declarator.place;
        let marks = compiler.marks(qualifiers, Some(declarator))?;
        if let Type::Stream(kind, of) = &formal.of {
            let stream = number(compiler.hlsl.streams.len());
            let mode = match kind {
                StreamKind::Points => 27,
                StreamKind::Lines => 28,
                StreamKind::Triangles => 29,
            };
            compiler.hlsl.modes.insert(mode, Vec::new());
            let at = (Side::new(OUTPUTS, true), stream, place);
            passed(compiler, &mut plan, of, None, &marks, at)?;
            compiler.hlsl.streams.push(((**of).clone(), Vec::new()));
            let value = compiler.number(stream);
            plan.roles.push(Role::Given(Operand {
                of: formal.of.clone(),
                ..value
            }));
            continue;
        }
        if qualifiers.has("uniform") || formal.of.has_objects() {
            let operand = given(compiler, declarator, formal.of.clone(), marks, PARAMETERS)?;
            compiler.use_operand(&operand);
            plan.roles.push(Role::Given(operand));
            continue;
        }
        let semantic = &declarator.semantic;
        let arrives = match formal.direction {
            Direction::Out => None,
            _ => {
                let (side, of) = input_side(compiler, parameter, &formal.of);
                let at = (side, 0, place);
                let semantic = semantic.clone();
                Some(passed(compiler, &mut plan, &of, semantic, &marks, at)?)
            }
        };
        let goes = match formal.direction {
            Direction::Out | Direction::InOut => {
                let at = (output_side(compiler, is_of_patch), 0, place);
                let semantic = semantic.clone();
                Some(passed(
                    compiler, &mut plan, &formal.of, semantic, &marks, at,
                )?)
            }
            _ => None,
        };
        plan.roles.push(Role::Passed { arrives, goes });
    }
    place_leaves(compiler, &mut plan, syntax.place)?;
    Ok(plan)
}

/// Gives the leaves of a plan their registers and numbers.
fn place_leaves(compiler: &mut Compiler<'_>, plan: &mut Plan, place: Place) -> Result<()> {
    for (signature, leaves) in plan.leaves.iter_mut().enumerate() {
        let packing = match (compiler.stage, signature) {
            (Stage::Vertex, INPUTS) => Packing::Apart,
            (Stage::Fragment, OUTPUTS) => Packing::Numbered,
            _ => Packing::Together,
        };
        let mut first = 0;
        for own in leaves.chunk_by_mut(|a, b| a.stream == b.stream) {
            first = pack(own, packing, first, place)?;
            for system in [meaning::CLIP_DISTANCE, meaning::CULL_DISTANCE] {
                let mut count = 0;
                for leaf in own.iter_mut().filter(|leaf| leaf.system == system) {
                    leaf.number = count;
                    count += leaf.of.count().unwrap_or(0);
                }
                if count > 8 {
                    return fault(place, "a vertex has at most eight distances of a kind");
                }
                if count > 0 {
                    let key = (system, signature != INPUTS);
                    let total = compiler.hlsl.distances.entry(key).or_default();
                    *total = (*total).max(count);
                }
            }
        }
    }
    Ok(())
}

/// What the attributes before the entry point say.
fn attributes(compiler: &mut Compiler<'_>, function: &Function) -> Result<()> {
    let place = function.syntax.place;
    for attribute in &function.syntax.attributes {
        let arguments = &attribute.arguments;
        let text = match arguments.first().map(|argument| &argument.kind) {
            Some(ExpressionKind::Text(text)) => Some(text.clone()),
            _ => None,
        };
        let numbers = match (&text, &*attribute.name) {
            (None, "maxtessfactor") => Vec::new(),
            (None, _) => arguments
                .iter()
                .map(|argument| compiler.known_number(argument))
                .collect::<Result<Vec<u32>>>()?,
            _ => Vec::new(),
        };
        let mode = match (&*attribute.name, text.as_deref(), &numbers[..]) {
            ("numthreads", _, &[x, y, z]) => {
                compiler.hlsl.modes.insert(17, alloc::vec![x, y, z]);
                None
            }
            ("maxvertexcount" | "outputcontrolpoints", _, &[count]) => {
                compiler.hlsl.hull.points = count;
                compiler.hlsl.modes.insert(26, alloc::vec![count]);
                None
            }
            ("instance", _, &[count]) => {
                compiler.hlsl.modes.insert(0, alloc::vec![count]);
                None
            }
            ("earlydepthstencil", ..) => Some(9),
            ("domain", Some(domain), _) => {
                let (domain, mode) = match domain {
                    "tri" => (Domain::Triangle, 22),
                    "quad" => (Domain::Quad, 24),
                    "isoline" => (Domain::Line, 25),
                    _ => return fault(place, "a domain is \"tri\", \"quad\" or \"isoline\""),
                };
                compiler.hlsl.hull.domain = domain;
                Some(mode)
            }
            ("partitioning", Some(kind), _) => {
                let (rounding, mode) = match kind {
                    "integer" => (Rounding::Whole, 1),
                    "pow2" => (Rounding::PowerOfTwo, 1),
                    "fractional_even" => (Rounding::Kept, 2),
                    "fractional_odd" => (Rounding::Kept, 3),
                    _ => return fault(place, "there is no such partitioning"),
                };
                compiler.hlsl.hull.rounding = rounding;
                Some(mode)
            }
            ("outputtopology", Some(kind), _) => match kind {
                "point" => Some(10),
                "line" => None,
                "triangle_cw" => Some(4),
                "triangle_ccw" => Some(5),
                _ => return fault(place, "there is no such output topology"),
            },
            ("patchconstantfunc", Some(name), _) => {
                compiler.hlsl.hull.patch_function = Some(Rc::from(name));
                None
            }
            ("maxtessfactor", ..) => {
                if let Some(argument) = arguments.first() {
                    let value = compiler.value(argument)?;
                    let value = compiler.recast(&value, Scalar::Float);
                    let bits = value.known().and_then(|bits| bits.first()).copied();
                    let Some(bits) = bits else {
                        return fault(place, "the most tessellation has to be known");
                    };
                    compiler.hlsl.hull.most_factor = Some(f32::from_bits(bits as u32).into());
                }
                None
            }
            _ => None,
        };
        if let Some(mode) = mode {
            compiler.hlsl.modes.insert(mode, Vec::new());
        }
    }
    let needed = match compiler.stage {
        Stage::Compute => Some((17, "numthreads")),
        Stage::Geometry => Some((26, "maxvertexcount")),
        Stage::TessellationControl => Some((26, "outputcontrolpoints")),
        _ => None,
    };
    match needed {
        Some((mode, name)) if !compiler.hlsl.modes.contains_key(&mode) => {
            fault(place, alloc::format!("the entry point needs '[{name}]'"))
        }
        _ => Ok(()),
    }
}

fn function_with_body(compiler: &Compiler<'_>, name: &Name) -> Result<Rc<Function>> {
    let found = compiler.functions.get(name).and_then(|functions| {
        functions
            .iter()
            .find(|function| function.syntax.body.is_some())
    });
    match found {
        Some(function) => Ok(function.clone()),
        None => fault(
            Place::default(),
            alloc::format!("there is no function '{name}'"),
        ),
    }
}

/// Writes the entry point `name`.
pub(super) fn entry(compiler: &mut Compiler<'_>, name: &Name) -> Result<()> {
    let function = function_with_body(compiler, name)?;
    let place = function.syntax.place;
    attributes(compiler, &function)?;
    let own = plan(compiler, &function, false)?;
    for (stream, (_, leaves)) in (0..).zip(&mut compiler.hlsl.streams) {
        let all = own.leaves[OUTPUTS].iter();
        *leaves = all.filter(|leaf| leaf.stream == stream).cloned().collect();
    }
    let patch = match compiler.stage {
        Stage::TessellationControl => {
            let Some(name) = compiler.hlsl.hull.patch_function.clone() else {
                return fault(place, "the entry point needs '[patchconstantfunc]'");
            };
            let function = function_with_body(compiler, &name)?;
            let plan = plan(compiler, &function, true)?;
            Some((function, plan))
        }
        _ => None,
    };
    compiler.hlsl.writing.push(function.id);
    let is_ordered = compiler.hlsl.is_ordered && compiler.stage == Stage::Fragment;
    if is_ordered {
        compiler.hlsl.modes.insert(5366, Vec::new());
    }
    compiler.write_entry(|compiler| {
        if is_ordered {
            compiler.effect(5364, &[]);
        }
        match &patch {
            Some((patch_function, patch)) => {
                let word = Type::scalar(Scalar::Uint);
                let invocation = compiler.built_in(8, word, false, &[]);
                let invocation = compiler.load(&invocation, place)?;
                compiler.run(&function, &own, Some(&invocation), place)?;
                let [group, ordered] =
                    [WORKGROUP, ORDERED_OUTPUTS].map(|word| compiler.module.number(word));
                compiler.effect(224, &[group, group, ordered]);
                let zero = compiler.number(0);
                let is_first = compiler.binary("==", &invocation, &zero, place)?;
                let [first, after] = [(); 2].map(|()| compiler.module.id());
                compiler.branch_if(&is_first, first, after);
                compiler.label(first);
                compiler.run(patch_function, patch, None, place)?;
                compiler.branch(after);
                compiler.label(after);
            }
            None => compiler.run(&function, &own, None, place)?,
        }
        if is_ordered {
            compiler.effect(5365, &[]);
        }
        Ok(())
    })?;
    compiler.hlsl.writing.pop();
    let mut signatures = own.leaves;
    if let Some((_, patch)) = patch {
        let [inputs, _, outputs] = patch.leaves;
        if signatures[INPUTS].iter().all(|leaf| !leaf.has_register) {
            signatures[INPUTS] = inputs;
        }
        signatures[PATCH] = outputs;
    }
    compiler.hlsl.signatures = signatures;
    Ok(())
}

/// Calls a method of a stream of vertices.
pub(super) fn of_stream(
    compiler: &mut Compiler<'_>,
    stream: &Operand,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let known = stream.known().and_then(|bits| bits.first()).copied();
    let Some(known) = known else {
        return fault(place, "this stream isn't known here");
    };
    let opcode = match (name, arguments) {
        ("Append", [vertex]) => {
            let (of, leaves) = compiler.hlsl.streams[known as usize].clone();
            let vertex = compiler.opened(vertex);
            let value = compiler.convert(&vertex, &of, place)?;
            let side = Side::new(OUTPUTS, true);
            compiler.write_leaves(&value, &leaves, side, None, place)?;
            218
        }
        ("RestartStrip", []) => 219,
        _ => return fault(place, alloc::format!("a stream has no '{name}' like this")),
    };
    match known {
        0 => compiler.effect(opcode, &[]),
        known => {
            let known = compiler.module.number(known as u32);
            compiler.effect(opcode + 2, &[known]);
        }
    }
    Ok(Operand::nothing())
}

/// Calls a function that computes an input at another place of the pixel.
pub(super) fn of_input(
    compiler: &mut Compiler<'_>,
    name: &Name,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let (function, given, extra) = match (&**name, arguments) {
        ("EvaluateAttributeAtCentroid", [given]) => (76, given, None),
        ("EvaluateAttributeAtSample", [given, sample]) => {
            let sample = compiler.taken(sample, Scalar::Uint, 1, place)?;
            (77, given, Some(sample))
        }
        ("EvaluateAttributeSnapped", [given, offset]) => {
            let offset = compiler.taken(offset, Scalar::Int, 2, place)?;
            let offset = compiler.recast(&offset, Scalar::Float);
            let sixteenth = compiler.repeated(offset.numeric(), 1.0 / 16.0);
            let of = offset.numeric();
            let offset = compiler.operate(code::FLOAT_MULTIPLY, of, &[&offset, &sixteenth]);
            (78, given, Some(offset))
        }
        _ => return Ok(None),
    };
    const NOT_AN_INPUT: &str = "this needs an input itself, its elements by known numbers";
    let Held::Place(pointer) = &given.held else {
        return fault(place, NOT_AN_INPUT);
    };
    let (whole, index) = match compiler.hlsl.parts.get(&pointer.id) {
        Some(&(whole, _, Some(index))) => (whole, Some(index)),
        Some(_) => return fault(place, NOT_AN_INPUT),
        None => (pointer.id, None),
    };
    let registers = compiler.hlsl.inputs.get(&whole);
    let is_single = registers.is_some_and(|registers| registers.len() == 1);
    let register = if is_single { 0 } else { index.unwrap_or(0) };
    let found = registers.and_then(|registers| registers.get(register as usize));
    let Some(&(port, width)) = found else {
        return fault(place, NOT_AN_INPUT);
    };
    let of = Type::vector(Scalar::Float, width);
    let port = Operand::fixed(of.clone(), port);
    let operands: Vec<&Operand> = core::iter::once(&port).chain(&extra).collect();
    let mut value = compiler.extended(function, of, &operands);
    if let (true, Some(index)) = (is_single && given.count() < width, index) {
        value = compiler.part(&value, index);
    }
    if let Some((parts, _)) = &pointer.parts {
        value = compiler.shuffled(&value, parts);
    }
    match value.count() == given.count() {
        true => Ok(Some(value)),
        false => fault(place, NOT_AN_INPUT),
    }
}
