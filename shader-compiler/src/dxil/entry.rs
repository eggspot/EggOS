//! What a module says about its entry point beside the code: how it is run, what goes in and
//! out of it and the resources it uses.

use super::{Class, Dxil, Form, Options};
use crate::bitcode::Module;
use crate::bitcode::lower::Error;
use crate::builder::Builder;
use crate::dxbc::container::{ComponentKind, Element};
use crate::dxbc::declare::{Cell, Given, Registers, add_varying, interpolation};
use crate::ir::{
    Access, Capture, DepthPromise, Dimension, Execution, ImageShape, Interpolation, Slot, Spacing,
    Stage, Topology, Varying, Width, slot,
};
use alloc::string::String;
use alloc::vec::Vec;

/// The property of a hull shader.
const HULL: u32 = 3;
const MOST_ELEMENTS: usize = 256;
const MOST_ROWS: u32 = 64;
/// How far after the last register of its own a primitive's output goes when nothing says where
/// the next stage reads it.
const FIRST_PRIMITIVE_REGISTER: u32 = 32;

/// The meanings a signature's elements have to the pipeline.
pub(super) mod semantic {
    pub const ARBITRARY: u32 = 0;
    pub const VERTEX_ID: u32 = 1;
    pub const INSTANCE_ID: u32 = 2;
    pub const POSITION: u32 = 3;
    pub const LAYER: u32 = 4;
    pub const VIEWPORT: u32 = 5;
    pub const CLIP_DISTANCE: u32 = 6;
    pub const CULL_DISTANCE: u32 = 7;
    pub const PRIMITIVE_ID: u32 = 10;
    pub const SAMPLE_INDEX: u32 = 12;
    pub const IS_FRONT_FACE: u32 = 13;
    pub const COVERAGE: u32 = 14;
    pub const TARGET: u32 = 16;
    pub const DEPTH: u32 = 17;
    pub const DEPTH_LESS_EQUAL: u32 = 18;
    pub const DEPTH_GREATER_EQUAL: u32 = 19;
    pub const STENCIL: u32 = 20;
    pub const OUTER_FACTOR: u32 = 25;
    pub const INNER_FACTOR: u32 = 26;
    pub const BARYCENTRICS: u32 = 28;
    pub const SHADING_RATE: u32 = 29;
    pub const CULL_PRIMITIVE: u32 = 30;
}

/// Which signature an element belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Input,
    Output,
    /// What a whole patch has, or each primitive of a mesh shader.
    Whole,
}

/// One element of a signature.
#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub name: String,
    pub meaning: u32,
    /// The semantic's number, for each row.
    pub numbers: Vec<u32>,
    pub kind: ComponentKind,
    pub mode: u32,
    pub rows: u32,
    pub columns: u8,
    /// Where it is in the registers; nowhere for what the pipeline takes another way.
    pub register: Option<u32>,
    pub first_component: u8,
    pub stream: u32,
    /// The first of its rows among those of the whole signature.
    pub first_row: u32,
    /// Where each component is, four to a row.
    pub cells: Vec<Option<Cell>>,
}

impl Entry {
    pub fn cell(&self, row: u32, column: u8) -> Option<Cell> {
        self.cells
            .get((4 * row + u32::from(column)) as usize)
            .copied()
            .flatten()
    }
}

/// The resources one declaration covers.
#[derive(Debug, Clone, Copy)]
pub(super) struct Range {
    pub class: Class,
    pub id: u32,
    /// The number of the global variable that stands for it.
    pub variable: Option<u32>,
    pub set: u32,
    pub first: u32,
    pub is_array: bool,
    pub form: Form,
    pub access: Access,
    pub is_ordered: bool,
    pub is_signed: bool,
}

/// How the shader is run, beyond what [`Execution`] has.
#[derive(Debug, Clone, Default)]
pub(super) struct Properties {
    /// The function that computes what the whole patch has.
    pub patch_function: Option<u32>,
    /// The bits of the greatest tessellation factor allowed.
    pub most_factor: Option<u32>,
    pub rounds_factors: bool,
    pub kind: Option<u32>,
    pub payload_bytes: Option<u32>,
}

/// The entry point a caller asked for.
pub(super) struct EntryPoint<'a> {
    /// None for a hull shader that hands its control points on as they are.
    pub function: Option<u32>,
    signatures: Option<&'a [Option<u32>]>,
    properties: Vec<(u32, Option<u32>)>,
}

/// The name of a function without what its mangled form has around it.
fn plain_name(name: &str) -> &str {
    let name = name.strip_prefix('\u{1}').unwrap_or(name);
    let name = name.strip_prefix('?').unwrap_or(name);
    name.split('@').next().unwrap_or(name)
}

impl<'a> EntryPoint<'a> {
    /// The entry point called `name`, or the only one.
    pub fn find(module: &'a Module, name: Option<&str>) -> Option<Self> {
        let nodes = module.named.get("dx.entryPoints")?;
        nodes.iter().find_map(|&node| {
            let node = module.node(Some(node))?;
            let part = |index: usize| node.get(index).copied().flatten();
            let function = module.value(part(0));
            let found = module.text(part(1)).unwrap_or("");
            if name.is_some_and(|name| name != found && name != plain_name(found)) {
                return None;
            }
            let properties: Vec<_> = module
                .node(part(4))
                .unwrap_or(&[])
                .chunks_exact(2)
                .filter_map(|pair| Some((module.number(pair[0])?, pair[1])))
                .collect();
            if function.is_none() && !properties.iter().any(|&(tag, _)| tag == HULL) {
                return None;
            }
            Some(Self {
                function,
                signatures: module.node(part(2)),
                properties,
            })
        })
    }

    fn numbers(module: &Module, node: Option<u32>) -> Vec<u32> {
        module.node(node).map_or_else(Vec::new, |parts| {
            parts
                .iter()
                .map(|&part| module.number(part).unwrap_or(0))
                .collect()
        })
    }

    /// The properties, those about how the shader is run put into `execution`.
    pub fn properties(&self, module: &Module, execution: &mut Execution) -> Properties {
        const FORCE_EARLY_TESTS: u32 = 8;
        let mut found = Properties::default();
        for &(tag, value) in &self.properties {
            let number = module.number(value);
            let list = Self::numbers(module, value);
            let threads = |list: Option<&Option<u32>>| {
                let given = Self::numbers(module, list.copied().flatten());
                match given[..] {
                    [x, y, z] => [x.max(1), y.max(1), z.max(1)],
                    _ => [1; 3],
                }
            };
            let parts = module.node(value).unwrap_or(&[]);
            match (tag, &list[..]) {
                (0, _) => {
                    execution.early_tests = number.unwrap_or(0) & FORCE_EARLY_TESTS != 0;
                }
                (1, &[input, most, _, output, instances, ..]) => {
                    execution.input = match input {
                        1 => Topology::Points,
                        2 => Topology::Lines,
                        6 => Topology::LinesAdjacency,
                        7 => Topology::TrianglesAdjacency,
                        _ => Topology::Triangles,
                    };
                    execution.output = match output {
                        1 => Topology::Points,
                        3 => Topology::LineStrip,
                        _ => Topology::TriangleStrip,
                    };
                    execution.vertices = most;
                    execution.invocations = instances.max(1);
                }
                (2, &[domain, ..]) => execution.input = patch_domain(domain),
                (HULL, &[_, _, points, domain, partitioning, output, most, ..]) => {
                    found.patch_function = module.value(parts[0]);
                    execution.vertices = points;
                    execution.input = patch_domain(domain);
                    execution.spacing = match partitioning {
                        3 => Spacing::FractionalOdd,
                        4 => Spacing::FractionalEven,
                        _ => Spacing::Equal,
                    };
                    found.rounds_factors = partitioning == 2;
                    execution.point_mode = output == 1;
                    execution.clockwise = output == 3;
                    found.most_factor = (most != 0).then_some(most);
                }
                (4, _) => execution.workgroup = threads(Some(&value)),
                (8, _) => found.kind = number,
                (9, &[_, vertices, primitives, output, payload, ..]) => {
                    execution.workgroup = threads(parts.first());
                    execution.vertices = vertices;
                    execution.primitives = primitives;
                    execution.output = match output {
                        1 => Topology::Lines,
                        _ => Topology::Triangles,
                    };
                    found.payload_bytes = Some(payload);
                }
                (10, &[_, payload, ..]) => {
                    execution.workgroup = threads(parts.first());
                    found.payload_bytes = Some(payload);
                }
                (6, _) => found.payload_bytes = number,
                (11, &[size, ..]) => execution.subgroup_size = size,
                (23, &[least, most, preferred, ..]) => {
                    execution.subgroup_size = match (preferred, least == most) {
                        (0, true) => least,
                        (preferred, _) => preferred,
                    };
                }
                _ => {}
            }
        }
        found
    }

    /// The elements of one of the entry point's signatures.
    pub fn signature(&self, module: &Module, side: Side) -> Result<Vec<Entry>, Error> {
        let index = match side {
            Side::Input => 0,
            Side::Output => 1,
            Side::Whole => 2,
        };
        let list = self
            .signatures
            .and_then(|signatures| signatures.get(index).copied().flatten());
        let nodes = module.node(list).unwrap_or(&[]);
        if nodes.len() > MOST_ELEMENTS {
            return Err(Error::TooLarge);
        }
        let mut entries = Vec::with_capacity(nodes.len());
        let mut first_row = 0;
        for &node in nodes {
            let parts = module.node(node).ok_or(Error::Malformed)?;
            let part = |index: usize| parts.get(index).copied().flatten();
            let number = |index: usize| module.number(part(index)).ok_or(Error::Malformed);
            let (rows, columns) = (number(6)?, number(7)?);
            if rows == 0 || rows > MOST_ROWS || !(1..=4).contains(&columns) {
                return Err(Error::Malformed);
            }
            let first_component = number(9)? as u8;
            let further = Self::numbers(module, part(10));
            let stream = further
                .chunks_exact(2)
                .find(|pair| pair[0] == 0)
                .map_or(0, |pair| pair[1]);
            entries.push(Entry {
                name: String::from(module.text(part(1)).unwrap_or("")),
                meaning: number(3)?,
                numbers: Self::numbers(module, part(4)),
                kind: match number(2)? {
                    2 | 4 | 6 => ComponentKind::Signed,
                    1 | 3 | 5 | 7 => ComponentKind::Unsigned,
                    _ => ComponentKind::Float,
                },
                mode: number(5)?,
                rows,
                columns: columns as u8,
                register: number(8).ok().filter(|&register| register < MOST_ROWS),
                first_component: match first_component < 4 {
                    true => first_component,
                    false => 0,
                },
                stream: stream & 3,
                first_row,
                cells: Vec::new(),
            });
            first_row += rows;
        }
        Ok(entries)
    }
}

fn patch_domain(domain: u32) -> Topology {
    match domain {
        1 => Topology::Isolines,
        3 => Topology::Quads,
        _ => Topology::Triangles,
    }
}

/// The form of a resource by its kind.
pub(super) fn form_of(kind: u32, stride: u32) -> Option<Form> {
    let (dimension, arrayed, multisampled) = match kind {
        1 => (Dimension::One, false, false),
        2 | 17 => (Dimension::Two, false, false),
        3 => (Dimension::Two, false, true),
        4 => (Dimension::Three, false, false),
        5 => (Dimension::Cube, false, false),
        6 => (Dimension::One, true, false),
        7 | 18 => (Dimension::Two, true, false),
        8 => (Dimension::Two, true, true),
        9 => (Dimension::Cube, true, false),
        10 | 15 => (Dimension::Buffer, false, false),
        11 => return Some(Form::Raw),
        12 => return Some(Form::Structured(stride)),
        13 => return Some(Form::Constants),
        14 => return Some(Form::Sampler),
        16 => return Some(Form::AccelerationStructure),
        _ => return None,
    };
    Some(Form::Image(ImageShape {
        dimension,
        arrayed,
        multisampled,
    }))
}

/// Whether a component type is a signed integer.
pub(super) fn is_signed(component: u32) -> bool {
    matches!(component, 2 | 4 | 6)
}

/// The resources a module declares.
pub(super) fn ranges(module: &Module) -> Result<Vec<Range>, Error> {
    let Some(&node) = module
        .named
        .get("dx.resources")
        .and_then(|nodes| nodes.first())
    else {
        return Ok(Vec::new());
    };
    let lists = module.node(Some(node)).ok_or(Error::Malformed)?;
    let classes = [
        Class::Sampled,
        Class::Storage,
        Class::Constants,
        Class::Sampler,
    ];
    let mut ranges = Vec::new();
    for (class, &list) in classes.into_iter().zip(lists) {
        for &node in module.node(list).unwrap_or(&[]) {
            let parts = module.node(node).ok_or(Error::Malformed)?;
            let part = |index: usize| parts.get(index).copied().flatten();
            let number = |index: usize| module.number(part(index)).ok_or(Error::Malformed);
            let tags = module
                .node(part(match class {
                    Class::Storage => 10,
                    _ => 8,
                }))
                .unwrap_or(&[]);
            let tag = |wanted: u32| {
                tags.chunks_exact(2)
                    .find(|pair| module.number(pair[0]) == Some(wanted))
                    .and_then(|pair| module.number(pair[1]))
            };
            let kind = match class {
                Class::Sampled | Class::Storage => number(6)?,
                Class::Constants => 13,
                Class::Sampler => 14,
            };
            let is_set = |index: usize| class == Class::Storage && number(index).unwrap_or(0) != 0;
            ranges.push(Range {
                class,
                id: number(0)?,
                variable: module.value(part(1)),
                set: number(3)?,
                first: number(4)?,
                is_array: number(5)? > 1,
                form: form_of(kind, tag(1).unwrap_or(0)).ok_or(Error::Unsupported(kind))?,
                access: Access {
                    coherent: is_set(7),
                    ..Access::default()
                },
                is_ordered: is_set(9),
                is_signed: tag(0).is_some_and(is_signed),
            });
        }
    }
    Ok(ranges)
}

impl Dxil<'_> {
    /// Finds the slot of every component that goes in and out, and declares it.
    pub(super) fn declare(&mut self, builder: &mut Builder) -> Result<(), Error> {
        for side in [Side::Input, Side::Output, Side::Whole] {
            let mut entries = core::mem::take(self.entries_mut(side));
            for place in 0..entries.len() {
                let cells = self.cells_of(side, &entries, place)?;
                entries[place].cells = cells;
                self.declare_entry(builder, side, &entries[place], place);
            }
            *self.entries_mut(side) = entries;
        }
        let rows = |entries: &[Entry]| {
            entries
                .last()
                .map_or(0, |entry| entry.first_row + entry.rows)
        };
        if self.stage == Stage::Mesh {
            let corners = match builder.shader().execution.output {
                Topology::Lines => 0b11,
                _ => 0b111,
            };
            builder.shader_mut().outputs.push(Varying {
                interpolation: Interpolation::Flat,
                float: false,
                per_primitive: true,
                ..Varying::float(slot::PRIMITIVE_INDICES, corners)
            });
        }
        self.streams = (0..4)
            .map(|stream| Self::registers(&self.outputs, stream))
            .collect();
        self.output_cells = builder.local(Width::W32, 4 * rows(&self.outputs).max(1));
        self.whole_cells = builder.local(Width::W32, 4 * rows(&self.whole).max(1));
        self.capture(builder);
        Ok(())
    }

    fn entries_mut(&mut self, side: Side) -> &mut Vec<Entry> {
        match side {
            Side::Input => &mut self.inputs,
            Side::Output => &mut self.outputs,
            Side::Whole => &mut self.whole,
        }
    }

    fn cells_of(
        &self,
        side: Side,
        entries: &[Entry],
        place: usize,
    ) -> Result<Vec<Option<Cell>>, Error> {
        let entry = &entries[place];
        let before: u32 = entries[..place]
            .iter()
            .filter(|other| other.meaning == entry.meaning && other.stream == entry.stream)
            .map(|other| other.rows * u32::from(other.columns))
            .sum();
        let mut cells = Vec::with_capacity(4 * entry.rows as usize);
        for row in 0..entry.rows {
            for column in 0..4 {
                cells.push(match column < entry.columns {
                    true => {
                        let number = before + row * u32::from(entry.columns) + u32::from(column);
                        self.cell(side, entry, row, column, number)?
                    }
                    false => None,
                });
            }
        }
        Ok(cells)
    }

    /// Where a component is; `number` counts the components of the same meaning.
    fn cell(
        &self,
        side: Side,
        entry: &Entry,
        row: u32,
        column: u8,
        number: u32,
    ) -> Result<Option<Cell>, Error> {
        let is_input = side == Side::Input;
        let slot = |slot: Slot, component: u8| Cell::Slot { slot, component };
        let distance = |first: Slot| {
            let number = number & 7;
            slot(first + number as Slot / 4, number as u8 % 4)
        };
        Ok(Some(match entry.meaning {
            semantic::ARBITRARY => {
                let Some(register) = entry.register else {
                    return Ok(None);
                };
                let component = entry.first_component + column;
                let register = register + row;
                if component > 3 || register >= MOST_ROWS {
                    return Err(Error::Malformed);
                }
                match (side, self.stage) {
                    (Side::Whole, Stage::Mesh) => self.next_place(entry, row, column).unwrap_or(
                        slot((register + FIRST_PRIMITIVE_REGISTER) as Slot, component),
                    ),
                    (Side::Whole, _) => slot(slot::FIRST_PATCH + register as Slot, component),
                    _ => slot(register as Slot, component),
                }
            }
            semantic::VERTEX_ID => Cell::Given(Given::VertexId),
            semantic::INSTANCE_ID => Cell::Given(Given::InstanceId),
            semantic::POSITION if is_input && self.stage == Stage::Fragment => {
                Cell::Given(Given::Position(column))
            }
            semantic::POSITION => slot(slot::POSITION, column),
            semantic::LAYER => slot(slot::LAYER, 0),
            semantic::VIEWPORT => slot(slot::VIEWPORT, 0),
            semantic::CLIP_DISTANCE => distance(slot::CLIP_DISTANCE),
            semantic::CULL_DISTANCE => distance(slot::CULL_DISTANCE),
            semantic::PRIMITIVE_ID if is_input => Cell::Given(Given::PrimitiveId),
            semantic::PRIMITIVE_ID => slot(slot::PRIMITIVE_ID, 0),
            semantic::SAMPLE_INDEX => Cell::Given(Given::SampleIndex),
            semantic::IS_FRONT_FACE => Cell::Given(Given::IsFrontFace),
            semantic::COVERAGE => slot(slot::SAMPLE_MASK, 0),
            semantic::TARGET => {
                let first = entry.numbers.first().copied().unwrap_or(0);
                match first + row {
                    1 if self.options.common.is_dual_source => slot(slot::SECOND_COLOUR, column),
                    target if target < 8 => slot(target as Slot, column),
                    _ => return Err(Error::Malformed),
                }
            }
            semantic::DEPTH..=semantic::DEPTH_GREATER_EQUAL => slot(slot::FRAGMENT_DEPTH, 0),
            semantic::STENCIL => slot(slot::FRAGMENT_STENCIL, 0),
            semantic::OUTER_FACTOR => slot(slot::TESS_LEVEL_OUTER, row as u8 & 3),
            semantic::INNER_FACTOR => slot(slot::TESS_LEVEL_INNER, row as u8 & 1),
            semantic::BARYCENTRICS => Cell::Given(match entry.mode {
                4 | 5 | 7 => Given::LinearBarycentric(column),
                _ => Given::Barycentric(column),
            }),
            semantic::SHADING_RATE if is_input => Cell::Given(Given::ShadingRate),
            semantic::SHADING_RATE => slot(slot::SHADING_RATE, 0),
            semantic::CULL_PRIMITIVE => slot(slot::CULL_PRIMITIVE, 0),
            other => return Err(Error::Unsupported(other)),
        }))
    }

    /// Where the next stage reads a component of the same semantic.
    fn next_place(&self, entry: &Entry, row: u32, column: u8) -> Option<Cell> {
        let number = *entry.numbers.get(row as usize)?;
        let next = self.options.next_inputs.iter().find(|next: &&Element| {
            next.index == number && next.name.eq_ignore_ascii_case(&entry.name)
        })?;
        let first = next.mask.trailing_zeros() as u8;
        Some(Cell::Slot {
            slot: Slot::try_from(next.register).ok()?,
            component: (first + column).min(3),
        })
    }

    fn declare_entry(&mut self, builder: &mut Builder, side: Side, entry: &Entry, place: usize) {
        let is_fragment = self.stage == Stage::Fragment;
        let (mut interpolation, sampling) = interpolation(entry.mode);
        let is_float = entry.kind == ComponentKind::Float;
        if !is_float || is_fragment && side == Side::Output {
            interpolation = Interpolation::Flat;
        }
        if side == Side::Input && self.per_vertex.contains(&(place as u32)) {
            interpolation = Interpolation::PerVertex;
        }
        let is_written = match side {
            Side::Input => false,
            Side::Output => true,
            Side::Whole => self.stage != Stage::TessellationEvaluation,
        };
        for (cell, place) in entry.cells.iter().zip(0u32..) {
            let row = place / 4;
            let &Some(Cell::Slot { slot, component }) = cell else {
                if *cell == Some(Cell::Given(Given::SampleIndex)) {
                    builder.shader_mut().execution.per_sample = true;
                }
                continue;
            };
            let is_indexed = !is_written && entry.meaning == semantic::ARBITRARY;
            let per_primitive = match side {
                Side::Input => {
                    is_fragment && slot < 64 && self.options.primitive_inputs >> slot & 1 != 0
                }
                Side::Output => false,
                Side::Whole => self.stage == Stage::Mesh,
            };
            let varying = Varying {
                interpolation,
                sampling,
                slots: match is_indexed {
                    true => (entry.rows - row) as u16,
                    false => 1,
                },
                signed: entry.kind == ComponentKind::Signed,
                float: is_float,
                per_primitive,
                ..Varying::float(slot, 1 << component)
            };
            let shader = builder.shader_mut();
            add_varying(
                match is_written {
                    true => &mut shader.outputs,
                    false => &mut shader.inputs,
                },
                varying,
            );
        }
        if side == Side::Output {
            let depth = &mut builder.shader_mut().execution.depth;
            match entry.meaning {
                semantic::DEPTH_LESS_EQUAL => *depth = DepthPromise::Less,
                semantic::DEPTH_GREATER_EQUAL => *depth = DepthPromise::Greater,
                _ => {}
            }
        }
    }

    /// The components of a stream's outputs, or of the whole patch, by the row and column they
    /// are kept at until they are written.
    pub(super) fn registers(entries: &[Entry], stream: u32) -> Registers {
        let mut registers = Registers::default();
        for entry in entries.iter().filter(|entry| entry.stream == stream) {
            for row in 0..entry.rows {
                for column in 0..4 {
                    if let Some(cell) = entry.cell(row, column) {
                        registers.set(entry.first_row + row, column, cell);
                    }
                }
            }
        }
        registers
    }

    fn capture(&self, builder: &mut Builder) {
        let Options { common, .. } = self.options;
        for wanted in common.captures {
            for place in 0..wanted.components {
                let component = wanted.component + place;
                let cell = self
                    .outputs
                    .iter()
                    .filter(|entry| entry.stream == u32::from(wanted.stream))
                    .find_map(|entry| {
                        let row = wanted.register.checked_sub(entry.register?)?;
                        let column = component.checked_sub(entry.first_component)?;
                        entry.cell(row, column).filter(|_| column < 4)
                    });
                if let Some(Cell::Slot { slot, component }) = cell {
                    builder.shader_mut().captures.push(Capture {
                        slot,
                        component,
                        components: 1,
                        buffer: wanted.buffer,
                        offset: wanted.offset + 4 * u32::from(place),
                        stream: wanted.stream,
                    });
                }
            }
        }
        if !common.captures.is_empty() {
            builder.shader_mut().capture_strides = common.capture_strides;
        }
    }
}
