//! Joins the stages of a program: gives everything they share its place, writes the shaders, and
//! tells the program where each of its names went.

use super::interface::{COUNTER_LAYOUT, DEFAULT_LAYOUT, Side, is_flat};
use super::{
    Emitted, Found, FoundKind, LinkOptions, Parsed, Plan, Settings, Unit, components, emit,
    interface, is_wide, parsed, slots,
};
use crate::ir::{Capture, Shader, Stage, slot};
use crate::passes::drop_unused_varyings;
use crate::source::tree::Name;
use crate::source::types::{
    ImageType, Layout, Marks, Member, Numeric, Scalar, Shape, Struct, Type,
};
use crate::spirv::{self, compile_own};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const MOST_ATTRIBUTES: usize = 16;
const MOST_COLOURS: usize = 8;
const MOST_LOCATIONS: usize = 64;
const MOST_LEAVES: usize = 1 << 16;
const CAPTURE_BUFFERS: usize = 4;
/// How far apart the numbers of the structs of two writings are.
const STRUCTS_APART: u32 = 1 << 20;
const STAGES: u32 = 16;

type Linked<T> = Result<T, String>;

/// What a uniform is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniformType {
    Numeric(Numeric),
    /// A texture with its sampler.
    Texture(ImageType),
    /// A storage image.
    Image(ImageType),
    Counter,
}

/// How a value lies in a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Lying {
    pub offset: u32,
    /// The bytes from one element to the next, 0 when it is no array.
    pub array_stride: u32,
    /// The bytes from one vector of a matrix to the next, 0 when it is none.
    pub matrix_stride: u32,
    pub is_row_major: bool,
}

/// Where a uniform is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniformPlace {
    /// In the block of all uniforms outside blocks.
    Default(Lying),
    /// In block `block` of the program's list.
    Block { block: usize, at: Lying },
    /// Element `first` on of a binding.
    Binding {
        binding: u32,
        first: u32,
        /// The unit it starts with, as the program says.
        unit: Option<u32>,
    },
    /// In an atomic counter buffer.
    Counter { buffer: u32, offset: u32 },
}

/// A uniform, or a variable of a storage block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uniform {
    pub name: String,
    pub of: UniformType,
    /// How many elements it has when it is an array; 0 for one as long as its buffer.
    pub length: Option<u32>,
    pub place: UniformPlace,
    /// The first of its locations, one for each element; none in blocks and for counters.
    pub location: Option<u32>,
    /// A bit for each stage that uses it, by the stage's number.
    pub stages: u32,
    /// The elements of the outermost array it is in in a storage block, and their distance.
    pub outer: (u32, u32),
}

/// A uniform or storage block, or one element of an array of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub name: String,
    pub is_storage: bool,
    pub binding: u32,
    /// Which element of the binding it is.
    pub element: u32,
    /// The block of element 0, which the variables name.
    pub first: usize,
    /// The least bytes its buffer has.
    pub bytes: u32,
    /// The binding point it starts with.
    pub unit: u32,
    pub stages: u32,
}

/// A buffer of atomic counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CounterBuffer {
    pub binding: u32,
    pub bytes: u32,
    pub stages: u32,
}

/// A vertex attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub of: Numeric,
    pub length: Option<u32>,
    /// Its first location as the program knows it.
    pub location: u32,
    /// Its first slot in the shader; a vector of more than 128 bits takes two.
    pub slot: u32,
}

/// A colour a fragment shader gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub name: String,
    pub of: Numeric,
    pub length: Option<u32>,
    pub location: u32,
    /// 1 for the second source of blending.
    pub index: u32,
}

/// An output written to a buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    pub name: String,
    pub of: Numeric,
    pub length: Option<u32>,
    pub buffer: u32,
    pub offset: u32,
}

/// A uniform that picks a function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubroutineUniform {
    pub stage: Stage,
    pub name: String,
    pub location: u32,
    /// Where the number of the function goes in the default block.
    pub offset: u32,
    /// The functions it may pick, with their numbers.
    pub functions: Vec<(u32, String)>,
}

/// A program: its shaders, in the pipeline's order, and where everything is.
#[derive(Debug, Clone, Default)]
pub struct Program {
    pub shaders: Vec<Shader>,
    pub uniforms: Vec<Uniform>,
    /// What the block of the uniforms outside blocks holds at first.
    pub default_block: Vec<u8>,
    pub blocks: Vec<Block>,
    pub storage_variables: Vec<Uniform>,
    pub counter_buffers: Vec<CounterBuffer>,
    pub attributes: Vec<Attribute>,
    pub outputs: Vec<Output>,
    pub captured: Vec<Captured>,
    pub subroutines: Vec<SubroutineUniform>,
}

/// A name one or more stages declare.
struct Shared {
    found: Found,
    stages: u32,
}

/// One number, vector, matrix or resource of a uniform, or an array of them.
struct Leaf {
    name: String,
    of: Type,
    length: Option<u32>,
    offset: u32,
    stride: u32,
    layout: Layout,
    index: u32,
    path: Vec<u32>,
}

fn said(stage: Stage) -> &'static str {
    match stage {
        Stage::Vertex => "vertex",
        Stage::TessellationControl => "tessellation control",
        Stage::TessellationEvaluation => "tessellation evaluation",
        Stage::Geometry => "geometry",
        Stage::Fragment => "fragment",
        Stage::Compute => "compute",
        _ => "other",
    }
}

fn bit(stage: Stage) -> u32 {
    1 << stage as u32
}

/// Goes through the parts of `of`, whose name has `[]` for each array around it first.
fn walk(leaves: &mut Vec<Leaf>, leaf: Leaf, open: &[Option<u32>]) -> Linked<()> {
    if leaves.len() >= MOST_LEAVES {
        return Err("the program has too many uniforms".into());
    }
    let Leaf {
        name,
        of,
        offset,
        layout,
        index,
        path,
        ..
    } = leaf;
    if let (Some((first, rest)), true) = (open.split_first(), path.len() < MOST_LEAVES) {
        let mut path = path;
        let Some(member) = first else {
            let Type::Array(element, length) = &of else {
                return Err(format!("'{name}' has no elements"));
            };
            let stride = layout.stride(element);
            for number in 0..length.unwrap_or(1) {
                let inner = Leaf {
                    name: name.replacen("[]", &format!("[{number}]"), 1),
                    of: (**element).clone(),
                    length: None,
                    offset: offset + number * stride,
                    stride: 0,
                    layout,
                    index: index * length.unwrap_or(1) + number,
                    path: [&path[..], &[number]].concat(),
                };
                walk(leaves, inner, rest)?;
            }
            return Ok(());
        };
        path.push(*member);
        let inner = Leaf {
            name,
            of,
            length: None,
            offset,
            stride: 0,
            layout,
            index,
            path,
        };
        return walk(leaves, inner, rest);
    }
    match &of {
        Type::Array(element, length) => {
            let is_nested = matches!(&**element, Type::Array(..) | Type::Struct(_));
            let stride = layout.stride(element);
            if !is_nested {
                leaves.push(Leaf {
                    name: format!("{name}[0]"),
                    of: (**element).clone(),
                    length: Some(length.unwrap_or(0)),
                    offset,
                    stride,
                    layout,
                    index: index * length.unwrap_or(1),
                    path,
                });
                return Ok(());
            }
            for number in 0..length.unwrap_or(1) {
                let inner = Leaf {
                    name: format!("{name}[{number}]"),
                    of: (**element).clone(),
                    length: None,
                    offset: offset + number * stride,
                    stride: 0,
                    layout,
                    index: index * length.unwrap_or(1) + number,
                    path: [&path[..], &[number]].concat(),
                };
                walk(leaves, inner, &[])?;
            }
        }
        Type::Struct(inner) => {
            let offsets = layout.offsets(inner);
            for (number, (member, own)) in (0..).zip(inner.members.iter().zip(offsets)) {
                let part = Leaf {
                    name: format!("{name}.{}", member.name),
                    of: member.of.clone(),
                    length: None,
                    offset: offset + own,
                    stride: 0,
                    layout: layout.of(member),
                    index,
                    path: [&path[..], &[number]].concat(),
                };
                walk(leaves, part, &[])?;
            }
        }
        _ => leaves.push(Leaf {
            name,
            of,
            length: None,
            offset,
            stride: 0,
            layout,
            index,
            path,
        }),
    }
    Ok(())
}

fn leaves_of(
    name: &str,
    of: &Type,
    layout: Layout,
    offset: u32,
    path: &[Option<u32>],
) -> Linked<Vec<Leaf>> {
    let mut leaves = Vec::new();
    let whole = Leaf {
        name: name.into(),
        of: of.clone(),
        length: None,
        offset,
        stride: 0,
        layout,
        index: 0,
        path: Vec::new(),
    };
    walk(&mut leaves, whole, path)?;
    Ok(leaves)
}

impl Leaf {
    fn lying(&self) -> Lying {
        let matrix = match self.of.numeric() {
            Some(Numeric {
                of,
                shape: Shape::Matrix { vectors, length },
            }) => {
                let (_, stored) = self.layout.stored(vectors, length);
                self.layout.matrix_stride(of, stored)
            }
            _ => 0,
        };
        Lying {
            offset: self.offset,
            array_stride: self.stride,
            matrix_stride: matrix,
            is_row_major: matrix != 0 && self.layout.is_interleaved,
        }
    }

    fn uniform_type(&self) -> UniformType {
        match &self.of {
            Type::Numeric(numeric) => UniformType::Numeric(*numeric),
            Type::Image(image) if image.is_storage => UniformType::Image(*image),
            Type::Image(image) => UniformType::Texture(*image),
            _ => UniformType::Counter,
        }
    }
}

/// Puts the numbers `bits` of a value where they lie.
fn write_value(bytes: &mut [u8], of: &Type, layout: Layout, offset: u32, bits: &mut &[u64]) {
    let mut put = |at: u32, scalar: Scalar| {
        let Some((first, rest)) = bits.split_first() else {
            return;
        };
        *bits = rest;
        let count = scalar.bytes() as usize;
        let at = at as usize;
        if let Some(place) = bytes.get_mut(at..at + count) {
            place.copy_from_slice(&first.to_le_bytes()[..count]);
        }
    };
    match of {
        Type::Numeric(numeric) => {
            let size = numeric.of.bytes();
            let (vectors, length) = match numeric.shape {
                Shape::Matrix { vectors, length } => (vectors, length),
                _ => (1, numeric.count() as u8),
            };
            let (_, stored) = layout.stored(vectors, length);
            let stride = layout.matrix_stride(numeric.of, stored);
            for vector in 0..u32::from(vectors) {
                for place in 0..u32::from(length) {
                    let at = match layout.is_interleaved && numeric.is_matrix() {
                        true => place * stride + vector * size,
                        false => vector * stride + place * size,
                    };
                    put(offset + at, numeric.of);
                }
            }
        }
        Type::Array(element, length) => {
            let stride = layout.stride(element);
            for index in 0..length.unwrap_or(0) {
                write_value(bytes, element, layout, offset + index * stride, bits);
            }
        }
        Type::Struct(inner) => {
            for (member, own) in inner.members.iter().zip(layout.offsets(inner)) {
                write_value(bytes, &member.of, layout.of(member), offset + own, bits);
            }
        }
        _ => {}
    }
}

/// What all stages declare under one name, once each, in the order they do.
fn shared(stages: &[Emitted], wanted: impl Fn(&Found) -> bool) -> Linked<Vec<Shared>> {
    let mut all: Vec<Shared> = Vec::new();
    let mut places: BTreeMap<Name, usize> = BTreeMap::new();
    for emitted in stages {
        for found in emitted.found.iter().filter(|found| wanted(found)) {
            let Some(&index) = places.get(&found.key) else {
                places.insert(found.key.clone(), all.len());
                all.push(Shared {
                    found: found.clone(),
                    stages: bit(emitted.stage),
                });
                continue;
            };
            let before = &mut all[index];
            let is_like = match (&before.found.of, &found.of) {
                (Type::Array(a, x), Type::Array(b, y)) if before.found.is_open || found.is_open => {
                    let is_longer = !found.is_open || before.found.is_open && y > x;
                    let is_like = a.is_like(b);
                    if is_longer {
                        before.found.of = found.of.clone();
                        before.found.is_open &= found.is_open;
                    }
                    is_like
                }
                (a, b) => a.is_like(b),
            };
            if !is_like {
                return Err(format!(
                    "'{}' isn't the same in the {} shader as before it",
                    found.key,
                    said(emitted.stage)
                ));
            }
            before.stages |= bit(emitted.stage);
            before.found.is_used |= found.is_used;
            before.found.location = before.found.location.or(found.location);
            if before.found.value.is_none() {
                before.found.value.clone_from(&found.value);
            }
            for (word, number) in &found.marks.layout {
                if number.is_some() && before.found.marks.number(word).is_none() {
                    before.found.marks.layout.push((word.clone(), *number));
                }
            }
        }
    }
    Ok(all)
}

/// Finds free runs of locations.
struct Locations {
    taken: Vec<bool>,
}

impl Locations {
    fn new() -> Self {
        Self { taken: Vec::new() }
    }

    fn take(&mut self, first: u32, count: u32) {
        let end = first.saturating_add(count).min(1 << 20) as usize;
        if self.taken.len() < end {
            self.taken.resize(end, false);
        }
        for taken in self.taken.iter_mut().take(end).skip(first as usize) {
            *taken = true;
        }
    }

    fn find(&mut self, count: u32) -> u32 {
        let mut first = 0;
        for (at, &taken) in self.taken.iter().enumerate() {
            if taken {
                first = at + 1;
            } else if at + 1 - first >= count as usize {
                break;
            }
        }
        let first = crate::ir::number(first);
        self.take(first, count);
        first
    }
}

/// What two values in one slot have to have in common.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Company {
    is_flat: bool,
    is_integer: bool,
    is_linear: bool,
    is_centroid: bool,
    is_sample: bool,
}

/// The locations between two stages, a bit for each component taken.
struct Lanes {
    taken: [u8; MOST_LOCATIONS],
    company: [Option<Company>; MOST_LOCATIONS],
}

impl Lanes {
    fn new() -> Self {
        Self {
            taken: [0; MOST_LOCATIONS],
            company: [None; MOST_LOCATIONS],
        }
    }

    fn take(&mut self, location: u32, count: u32, components: u8) -> bool {
        let first = location as usize;
        match self.taken.get_mut(first..first + count as usize) {
            Some(lanes) => {
                for lane in lanes {
                    *lane |= components;
                }
                true
            }
            None => false,
        }
    }

    /// A place for a value of this type; one vector may share its slot with others like it.
    fn find(&mut self, of: &Type, marks: &Marks) -> Option<(u32, u32)> {
        let single = of
            .numeric()
            .filter(|numeric| !numeric.is_matrix() && !is_wide(numeric.of) && numeric.count() < 4);
        let Some(numeric) = single else {
            let count = slots(of) as usize;
            let first = (0..=MOST_LOCATIONS.checked_sub(count)?).find(|&first| {
                self.taken[first..first + count]
                    .iter()
                    .all(|&lane| lane == 0)
            })?;
            let first = crate::ir::number(first);
            self.take(first, slots(of), 0b1111);
            return Some((first, 0));
        };
        let company = Company {
            is_flat: is_flat(of, marks),
            is_integer: numeric.of.is_integer(),
            is_linear: marks.has("noperspective"),
            is_centroid: marks.has("centroid"),
            is_sample: marks.has("sample"),
        };
        let lanes = (1u8 << numeric.count()) - 1;
        for location in 0..MOST_LOCATIONS {
            let is_alike = match self.company[location] {
                Some(own) => own == company,
                None => self.taken[location] == 0,
            };
            let free = (0..=4 - numeric.count())
                .find(|component| self.taken[location] & lanes << component == 0);
            if let (true, Some(component)) = (is_alike, free) {
                self.taken[location] |= lanes << component;
                self.company[location] = Some(company);
                return Some((crate::ir::number(location), component));
            }
        }
        None
    }
}

/// A value between stages without the array of vertices around it.
fn passed(found: &Found, side: Side, stage: Stage) -> Type {
    match (&found.of, side.is_per_vertex(stage)) {
        (Type::Array(element, _), true) => (**element).clone(),
        (of, _) => of.clone(),
    }
}

/// The part of an output a captured name means: its type and its first slot.
fn find_captured(emitted: &Emitted, name: &str) -> Option<(Target, Marks)> {
    let own = [
        ("gl_Position", slot::POSITION, 4, None),
        ("gl_PointSize", slot::POINT_SIZE, 1, None),
        ("gl_ClipDistance", slot::CLIP_DISTANCE, 1, Some(3)),
        ("gl_CullDistance", slot::CULL_DISTANCE, 1, Some(4)),
        ("gl_Layer", slot::LAYER, 1, None),
        ("gl_ViewportIndex", slot::VIEWPORT, 1, None),
        ("gl_PrimitiveID", slot::PRIMITIVE_ID, 1, None),
    ];
    let (base, rest) = name.split_at(name.find('[').unwrap_or(name.len()));
    if let Some(&(_, first, count, number)) = own.iter().find(|(known, ..)| *known == base) {
        let marks = match emitted.redeclared.get(base) {
            Some((_, marks)) => marks.clone(),
            None => Marks::default(),
        };
        let float = |count| Type::vector(Scalar::Float, count);
        let length = number.map(|number| emitted.lengths.get(&number).copied().unwrap_or(1));
        let index = match rest.is_empty() {
            true => None,
            false => Some(rest.strip_prefix('[')?.strip_suffix(']')?.parse().ok()?),
        };
        let (of, component) = match (length, index) {
            (Some(length), None) => (Type::array(float(1), Some(length)), 0),
            (Some(length), Some(index)) if index < length => (float(1), index),
            (None, None) => (float(count), 0),
            _ => return None,
        };
        let target = Target {
            of,
            key: None,
            slot: first.into(),
            component,
            is_packed: length.is_some(),
        };
        return Some((target, marks));
    }
    let (found, rest) = emitted
        .found
        .iter()
        .filter(|found| matches!(found.kind, FoundKind::Varying(side) if side.is_output))
        .filter_map(|found| {
            let rest = name.strip_prefix(&*found.key)?;
            let is_whole = rest.is_empty() || rest.starts_with(['.', '[']);
            is_whole.then_some((found, rest))
        })
        .max_by_key(|(found, _)| found.key.len())?;
    let mut of = found.of.clone();
    let mut further = 0;
    let mut rest = rest;
    while !rest.is_empty() {
        if let Some(inner) = rest.strip_prefix('[') {
            let (index, after) = inner.split_once(']')?;
            let index: u32 = index.parse().ok()?;
            let Type::Array(element, Some(length)) = &of else {
                return None;
            };
            if index >= *length {
                return None;
            }
            further += index * slots(element);
            of = (**element).clone();
            rest = after;
        } else {
            let inner = rest.strip_prefix('.')?;
            let end = inner.find(['.', '[']).unwrap_or(inner.len());
            let Type::Struct(whole) = &of else {
                return None;
            };
            let at = whole
                .members
                .iter()
                .position(|member| *member.name == inner[..end])?;
            further += whole.members[..at]
                .iter()
                .map(|member| slots(&member.of))
                .sum::<u32>();
            of = whole.members[at].of.clone();
            rest = &inner[end..];
        }
    }
    let target = Target {
        of,
        key: Some(found.key.clone()),
        slot: further,
        component: 0,
        is_packed: false,
    };
    Some((target, found.marks.clone()))
}

/// What a captured name means.
struct Target {
    of: Type,
    /// The output it is in, whose place `slot` counts from; `None` for the pipeline's own.
    key: Option<Name>,
    slot: u32,
    component: u32,
    is_packed: bool,
}

/// A value to capture with where it goes.
struct Request {
    name: String,
    target: Target,
    buffer: u32,
    offset: u32,
    stream: u32,
}

/// Every value the last stage before the rasteriser writes to buffers, and the bytes a vertex
/// takes in each.
fn requests(emitted: &Emitted, options: &LinkOptions<'_>) -> Linked<(Vec<Request>, [u32; 4])> {
    let mut requests = Vec::new();
    let mut strides = emitted.capture.strides;
    let mut ends = [0u32; CAPTURE_BUFFERS];
    let mut add = |ends: &mut [u32; CAPTURE_BUFFERS],
                   name: &str,
                   given: Option<(u32, u32)>,
                   buffer: usize|
     -> Linked<()> {
        let Some((target, marks)) = find_captured(emitted, name) else {
            return Err(format!("captured '{name}' is no output"));
        };
        let (buffer, offset) = given.unwrap_or((crate::ir::number(buffer), 0));
        let Some(end) = ends.get_mut(buffer as usize) else {
            return Err("there are four capture buffers".into());
        };
        let is_wide = target.of.has(&is_wide);
        let start = match given {
            Some(_) => offset,
            None if is_wide => end.next_multiple_of(8),
            None => *end,
        };
        let bytes = 4 * components(&target.of);
        *end = (*end).max(start.saturating_add(bytes));
        requests.push(Request {
            name: name.into(),
            target,
            buffer,
            offset: start,
            stream: marks.number("stream").unwrap_or(0),
        });
        Ok(())
    };
    let mut buffer = 0;
    for name in options.captures {
        if *name == "gl_NextBuffer" {
            buffer += 1;
            continue;
        }
        if let Some(count) = name.strip_prefix("gl_SkipComponents") {
            let count: u32 = count.parse().unwrap_or(0);
            match ends.get_mut(buffer) {
                Some(end) if (1..=4).contains(&count) => *end += 4 * count,
                _ => return Err(format!("'{name}' can't be captured")),
            }
            continue;
        }
        add(&mut ends, name, None, buffer)?;
        buffer += usize::from(options.captures_apart);
    }
    let outputs = emitted
        .found
        .iter()
        .filter(|found| matches!(found.kind, FoundKind::Varying(side) if side.is_output))
        .map(|found| (&found.key, &found.marks));
    let own = emitted
        .redeclared
        .iter()
        .map(|(name, (_, marks))| (name, marks));
    for (name, marks) in outputs.chain(own) {
        if let Some(offset) = marks.number("xfb_offset") {
            let buffer = marks.number("xfb_buffer").unwrap_or(0);
            add(&mut ends, name, Some((buffer, offset)), 0)?;
        }
    }
    for (stride, end) in strides.iter_mut().zip(ends) {
        *stride = (*stride).max(end);
    }
    Ok((requests, strides))
}

impl Request {
    /// What the shader's form says for it, a slot at a time.
    fn captures(&self, plan: &Plan, stage: Stage) -> Vec<Capture> {
        let mut captures = Vec::new();
        let first = match &self.target.key {
            None => (self.target.slot, self.target.component),
            Some(key) => match plan.slots.get(&(stage, true, key.clone())) {
                Some(&(location, component)) => {
                    let own = if self.target.slot == 0 { component } else { 0 };
                    (location + self.target.slot, own)
                }
                None => return captures,
            },
        };
        let mut offset = self.offset;
        let mut put = |slot: u32, component: u32, count: u32| {
            let mut at = 4 * slot + component;
            let end = at + count;
            while at < end {
                let run = (4 - at % 4).min(end - at);
                captures.push(Capture {
                    slot: (at / 4) as u16,
                    component: (at % 4) as u8,
                    components: run as u8,
                    buffer: self.buffer as u8,
                    offset,
                    stream: self.stream as u8,
                });
                offset += 4 * run;
                at += run;
            }
        };
        if self.target.is_packed {
            put(first.0, first.1, components(&self.target.of));
        } else {
            place_vectors(&self.target.of, first.0, first.1, &mut put);
        }
        captures
    }
}

/// Calls `put` for each vector of a value with its slot, component and components.
fn place_vectors(of: &Type, slot: u32, component: u32, put: &mut dyn FnMut(u32, u32, u32)) -> u32 {
    match of {
        Type::Numeric(numeric) => {
            let (vectors, length) = match numeric.shape {
                Shape::Matrix { vectors, length } => (u32::from(vectors), u32::from(length)),
                _ => (1, numeric.count()),
            };
            let count = length * (1 + u32::from(is_wide(numeric.of)));
            let each = count.div_ceil(4);
            for vector in 0..vectors {
                put(slot + vector * each, component, count);
            }
        }
        Type::Array(element, length) => {
            let mut next = slot;
            for _ in 0..length.unwrap_or(0) {
                next = place_vectors(element, next, component, put);
            }
        }
        Type::Struct(whole) => {
            let mut next = slot;
            for member in &whole.members {
                next = place_vectors(&member.of, next, 0, put);
            }
        }
        _ => {}
    }
    slot + slots(of)
}

/// Gives what the stages hand on its slots.
fn pass_on(
    stages: &[Emitted],
    plan: &mut Plan,
    options: &LinkOptions<'_>,
    captured: &[Request],
) -> Linked<()> {
    let varyings = |emitted: &Emitted, wants_output: bool| -> Vec<(Found, Side)> {
        emitted
            .found
            .iter()
            .filter_map(|found| match found.kind {
                FoundKind::Varying(side) if side.is_output == wants_output => {
                    Some((found.clone(), side))
                }
                _ => None,
            })
            .collect()
    };
    let too_many = || String::from("too much goes from stage to stage");
    let first = &stages[0];
    for (found, _) in varyings(first, false).iter().filter(|(own, _)| own.is_used) {
        if first.stage == Stage::Vertex || found.key.starts_with("gl_") {
            continue;
        }
        if !options.is_separable {
            return Err(format!(
                "nothing gives the {} shader '{}'",
                said(first.stage),
                found.key
            ));
        }
    }
    let last = stages.len() - 1;
    for at in 0..=stages.len() {
        let producer = at.checked_sub(1).map(|before| &stages[before]);
        let consumer = stages.get(at);
        let mut outputs = producer.map_or(Vec::new(), |stage| varyings(stage, true));
        let mut inputs = consumer.map_or(Vec::new(), |stage| varyings(stage, false));
        inputs.retain(|(found, _)| found.is_used);
        let mut lanes = [Lanes::new(), Lanes::new()];
        let mut pairs: Vec<(Option<(Found, Side)>, Option<(Found, Side)>)> = Vec::new();
        for (input, side) in inputs {
            let place = |found: &Found| {
                let component = found.marks.number("component").unwrap_or(0);
                found.location.map(|location| (location, component))
            };
            let given = outputs.iter().position(|(output, other)| {
                other.is_patch == side.is_patch
                    && match (place(&input), place(output)) {
                        (Some(a), Some(b)) => a == b,
                        _ => input.key == output.key,
                    }
            });
            let Some(given) = given else {
                if input.key.starts_with("gl_") {
                    continue;
                }
                let Some(consumer) = consumer else { continue };
                if producer.is_some() {
                    return Err(format!(
                        "nothing before the {} shader gives '{}'",
                        said(consumer.stage),
                        input.key
                    ));
                }
                pairs.push((None, Some((input, side))));
                continue;
            };
            let output = outputs.swap_remove(given);
            if let (Some(producer), Some(consumer)) = (producer, consumer) {
                let a = passed(&output.0, output.1, producer.stage);
                let b = passed(&input, side, consumer.stage);
                let is_open = output.0.is_open || input.is_open;
                let is_like = match (&a, &b) {
                    (Type::Array(a, x), Type::Array(b, y)) if is_open => {
                        let length = (*x).max(*y).unwrap_or(1);
                        for key in [&output.0.key, &input.key] {
                            plan.lengths.insert(key.clone(), length);
                        }
                        a.is_like(b)
                    }
                    _ => a.is_like(&b),
                };
                if !is_like {
                    return Err(format!(
                        "'{}' isn't the same in the {} and the {} shader",
                        input.key,
                        said(producer.stage),
                        said(consumer.stage)
                    ));
                }
            }
            if output.0.is_used {
                pairs.push((Some(output), Some((input, side))));
            }
        }
        for (output, side) in outputs {
            let Some(producer) = producer else { continue };
            let is_captured = captured
                .iter()
                .any(|request| request.target.key.as_ref() == Some(&output.key));
            let is_kept = is_captured && producer.stage != Stage::TessellationControl
                || output.is_used && producer.stage == Stage::TessellationControl
                || output.is_used
                    && options.is_separable
                    && at > last
                    && producer.stage != Stage::Fragment;
            if is_kept {
                pairs.push((Some((output, side)), None));
            }
        }
        let is_edge = producer.is_none() || consumer.is_none();
        let mut waiting = Vec::new();
        for pair in pairs {
            let own = [&pair.0, &pair.1];
            let fixed = own.iter().find_map(|found| {
                let (found, _) = found.as_ref()?;
                let component = found.marks.number("component").unwrap_or(0);
                found.location.map(|location| (location, component))
            });
            let of = match (&pair, producer, consumer) {
                ((_, Some((found, side))), _, Some(consumer)) => {
                    passed(found, *side, consumer.stage)
                }
                ((Some((found, side)), _), Some(producer), _) => {
                    passed(found, *side, producer.stage)
                }
                _ => continue,
            };
            let of = match (&of, own.iter().find_map(|found| found.as_ref())) {
                (Type::Array(element, _), Some((found, _)))
                    if plan.lengths.contains_key(&found.key) =>
                {
                    Type::Array(element.clone(), plan.lengths.get(&found.key).copied())
                }
                _ => of,
            };
            match fixed {
                Some((location, component)) => {
                    let is_patch = own
                        .iter()
                        .flat_map(|own| *own)
                        .any(|(_, side)| side.is_patch);
                    let mask = match of.numeric() {
                        Some(numeric) if !numeric.is_matrix() && !is_wide(numeric.of) => {
                            ((1u32 << numeric.count()) - 1) << component.min(3)
                        }
                        _ => 0b1111,
                    };
                    let lanes = &mut lanes[usize::from(is_patch)];
                    if !lanes.take(location, slots(&of), (mask & 0b1111) as u8) {
                        return Err(too_many());
                    }
                    settle(plan, producer, consumer, &pair, (location, component));
                }
                None => waiting.push((pair, of)),
            }
        }
        if !is_edge {
            waiting.sort_by_key(|(_, of)| core::cmp::Reverse((slots(of), components(of))));
        }
        for (pair, of) in waiting {
            let nothing = Marks::default();
            let last = pair.1.as_ref().or(pair.0.as_ref());
            let (marks, is_patch) = last.map_or((&nothing, false), |(found, side)| {
                (&found.marks, side.is_patch)
            });
            let lanes = &mut lanes[usize::from(is_patch)];
            let place = match is_edge {
                true => {
                    let whole = Type::array(Type::vector(Scalar::Float, 4), Some(slots(&of)));
                    lanes.find(&whole, marks)
                }
                false => lanes.find(&of, marks),
            };
            let place = place.ok_or_else(too_many)?;
            settle(plan, producer, consumer, &pair, place);
        }
    }
    Ok(())
}

/// Writes down the place of a value for the stage that gives it and the one that takes it.
fn settle(
    plan: &mut Plan,
    producer: Option<&Emitted>,
    consumer: Option<&Emitted>,
    pair: &(Option<(Found, Side)>, Option<(Found, Side)>),
    place: (u32, u32),
) {
    let ends = [(producer, &pair.0, true), (consumer, &pair.1, false)];
    for (stage, found, is_output) in ends {
        if let (Some(emitted), Some((found, _))) = (stage, found) {
            let key = (emitted.stage, is_output, found.key.clone());
            plan.slots.insert(key, place);
        }
    }
}

fn numeric_and_length(of: &Type) -> (Numeric, Option<u32>) {
    let numeric = of
        .innermost()
        .numeric()
        .unwrap_or(Numeric::vector(Scalar::Float, 4));
    match of {
        Type::Array(..) => {
            let each = Type::Numeric(numeric).count().unwrap_or(1).max(1);
            (numeric, Some(of.count().unwrap_or(1) / each))
        }
        _ => (numeric, None),
    }
}

/// The locations a vertex attribute or a colour takes: one a vector.
fn vectors(of: &Type) -> u32 {
    let (numeric, length) = numeric_and_length(of);
    let each = match numeric.shape {
        Shape::Matrix { vectors, .. } => u32::from(vectors),
        _ => 1,
    };
    each * length.unwrap_or(1)
}

fn place_attributes(
    vertex: &Emitted,
    plan: &mut Plan,
    options: &LinkOptions<'_>,
) -> Linked<Vec<Attribute>> {
    let mut attributes = Vec::new();
    let mut locations = Locations::new();
    let mut waiting = Vec::new();
    let mut slot = 0;
    let used = vertex
        .found
        .iter()
        .filter(|found| found.kind == FoundKind::Attribute && found.is_used);
    for found in used {
        let asked = options
            .attributes
            .iter()
            .rev()
            .find(|(name, _)| **name == *found.key)
            .map(|&(_, location)| location);
        let location = found.location.or(asked);
        let (of, length) = numeric_and_length(&found.of);
        match location {
            Some(location) => locations.take(location, vectors(&found.of)),
            None => waiting.push((attributes.len(), vectors(&found.of))),
        }
        plan.attributes.insert(found.key.clone(), slot);
        attributes.push(Attribute {
            name: match length {
                Some(_) => format!("{}[0]", found.key),
                None => found.key.to_string(),
            },
            of,
            length,
            location: location.unwrap_or(0),
            slot,
        });
        slot += slots(&found.of);
    }
    waiting.sort_by_key(|&(_, count)| core::cmp::Reverse(count));
    for (index, count) in waiting {
        attributes[index].location = locations.find(count);
    }
    let is_over = locations.taken.len() > MOST_ATTRIBUTES || slot as usize > MOST_LOCATIONS;
    match is_over {
        true => Err("the vertex shader has too many attributes".into()),
        false => Ok(attributes),
    }
}

fn place_colours(
    fragment: &Emitted,
    plan: &mut Plan,
    options: &LinkOptions<'_>,
) -> Linked<Vec<Output>> {
    let mut outputs = Vec::new();
    let mut locations = [Locations::new(), Locations::new()];
    let mut waiting = Vec::new();
    let used = fragment
        .found
        .iter()
        .filter(|found| found.kind == FoundKind::Colour && found.is_used);
    for found in used {
        let asked = options
            .outputs
            .iter()
            .rev()
            .find(|(name, ..)| **name == *found.key)
            .map(|&(_, location, index)| (location, index));
        let own = found
            .location
            .map(|location| (location, found.marks.number("index").unwrap_or(0)));
        let (of, length) = numeric_and_length(&found.of);
        let count = vectors(&found.of);
        match own.or(asked) {
            Some((location, index)) if index < 2 => {
                locations[index as usize].take(location, count);
                plan.colours.insert(found.key.clone(), (location, index));
            }
            Some(_) => return Err(format!("'{}' has no such blend source", found.key)),
            None => waiting.push((found.key.clone(), count)),
        }
        outputs.push((found.key.clone(), of, length));
    }
    for (key, count) in waiting {
        let location = locations[0].find(count);
        plan.colours.insert(key, (location, 0));
    }
    if locations.iter().any(|own| own.taken.len() > MOST_COLOURS) {
        return Err("the fragment shader has too many outputs".into());
    }
    Ok(outputs
        .into_iter()
        .map(|(key, of, length)| {
            let (location, index) = plan.colours.get(&key).copied().unwrap_or((0, 0));
            Output {
                name: match length {
                    Some(_) => format!("{key}[0]"),
                    None => key.to_string(),
                },
                of,
                length,
                location,
                index,
            }
        })
        .collect())
}

/// The type a uniform has in its block.
fn stored(of: &Type) -> Type {
    match of.innermost() {
        Type::Subroutine(_) => of.around(Type::scalar(Scalar::Uint)),
        _ => of.clone(),
    }
}

fn new_struct(number: u32, name: &str, members: Vec<Member>) -> Type {
    Type::Struct(Rc::new(Struct {
        number,
        name: name.into(),
        members,
        methods: Vec::new(),
    }))
}

fn at_offset(name: &Name, of: Type, offset: u32) -> Member {
    Member {
        name: name.clone(),
        of,
        marks: Marks {
            offset: Some(offset),
            ..Marks::default()
        },
    }
}

/// Uniforms on their way to their locations: the declaration each is of, its place in it, and
/// where that declaration wants to be.
struct Unplaced {
    uniform: Uniform,
    root: Name,
    path: Vec<u32>,
    location: Option<u32>,
}

fn give_locations(mut waiting: Vec<Unplaced>) -> Vec<Uniform> {
    let mut locations = Locations::new();
    let mut groups: BTreeMap<Name, Vec<usize>> = BTreeMap::new();
    for (index, own) in waiting.iter().enumerate() {
        if own.location.is_some() {
            groups.entry(own.root.clone()).or_default().push(index);
        }
    }
    for group in groups.values_mut() {
        group.sort_by(|&a, &b| waiting[a].path.cmp(&waiting[b].path));
        let mut next = waiting[group[0]].location.unwrap_or(0);
        for &index in &*group {
            let count = waiting[index].uniform.length.unwrap_or(1);
            waiting[index].uniform.location = Some(next);
            locations.take(next, count);
            next += count;
        }
    }
    waiting
        .into_iter()
        .map(|own| {
            let mut uniform = own.uniform;
            let has_none = matches!(uniform.place, UniformPlace::Counter { .. });
            if uniform.location.is_none() && !has_none {
                uniform.location = Some(locations.find(uniform.length.unwrap_or(1)));
            }
            uniform
        })
        .collect()
}

/// Places the uniforms outside blocks and tells where they went.
fn place_uniforms(
    stages: &[Emitted],
    plan: &mut Plan,
    program: &mut Program,
    first_struct: u32,
) -> Linked<()> {
    let all = shared(stages, |found| {
        found.is_used && matches!(found.kind, FoundKind::Uniform)
    })?;
    let mut waiting = Vec::new();
    let mut members = Vec::new();
    let mut end = 0;
    let mut next = [0u32; 2];
    let mut starts = Vec::new();
    let mut picks: BTreeMap<Stage, Vec<Unplaced>> = BTreeMap::new();
    for Shared {
        found,
        stages: used,
    } in &all
    {
        if let Type::Image(image) = found.of.innermost() {
            let next = &mut next[usize::from(image.is_storage)];
            let binding = *next;
            *next += 1;
            plan.bindings.insert(found.key.clone(), binding);
            let leaves = leaves_of(&found.key, &found.of, DEFAULT_LAYOUT, 0, &found.path)?;
            for leaf in leaves {
                let unit = found.marks.number("binding");
                waiting.push(Unplaced {
                    uniform: Uniform {
                        of: leaf.uniform_type(),
                        length: leaf.length,
                        place: UniformPlace::Binding {
                            binding,
                            first: leaf.index,
                            unit: unit.map(|unit| unit + leaf.index),
                        },
                        location: None,
                        stages: *used,
                        outer: (1, 0),
                        name: leaf.name,
                    },
                    root: found.root.clone(),
                    path: leaf.path,
                    location: found.location,
                });
            }
            continue;
        }
        let of = stored(&found.of);
        let offset = DEFAULT_LAYOUT.place(&of, end);
        end = offset.saturating_add(DEFAULT_LAYOUT.extent(&of).bytes);
        plan.members.insert(
            found.key.clone(),
            (crate::ir::number(members.len()), of.clone()),
        );
        members.push(at_offset(&found.key, of.clone(), offset));
        if let Some(value) = &found.value {
            starts.push((of.clone(), offset, value.clone()));
        }
        let name = match found.of.innermost() {
            Type::Subroutine(_) => &found.root,
            _ => &found.key,
        };
        for leaf in leaves_of(name, &of, DEFAULT_LAYOUT, offset, &found.path)? {
            let own = Unplaced {
                uniform: Uniform {
                    of: leaf.uniform_type(),
                    length: leaf.length,
                    place: UniformPlace::Default(leaf.lying()),
                    location: None,
                    stages: *used,
                    outer: (1, 0),
                    name: leaf.name,
                },
                root: found.root.clone(),
                path: leaf.path,
                location: found.location,
            };
            match found.of.innermost() {
                Type::Subroutine(kind) => {
                    for emitted in stages.iter().filter(|own| bit(own.stage) & used != 0) {
                        let functions = emitted.subroutines.get(kind).cloned().unwrap_or_default();
                        program.subroutines.push(SubroutineUniform {
                            stage: emitted.stage,
                            name: own.uniform.name.clone(),
                            location: 0,
                            offset: leaf.offset,
                            functions: functions
                                .into_iter()
                                .map(|(index, name)| (index, name.to_string()))
                                .collect(),
                        });
                        picks.entry(emitted.stage).or_default().push(Unplaced {
                            uniform: own.uniform.clone(),
                            root: own.root.clone(),
                            path: own.path.clone(),
                            location: own.location,
                        });
                    }
                }
                _ => waiting.push(own),
            }
        }
    }
    for (stage, own) in picks {
        for uniform in give_locations(own) {
            let subroutine = program
                .subroutines
                .iter_mut()
                .find(|own| own.stage == stage && own.name == uniform.name);
            if let (Some(own), Some(location)) = (subroutine, uniform.location) {
                own.location = location;
            }
        }
    }
    if !members.is_empty() {
        plan.default_block = Some(new_struct(first_struct, "uniforms", members));
    }
    program.default_block = alloc::vec![0; end.next_multiple_of(16) as usize];
    for (of, offset, value) in starts {
        let bytes = &mut program.default_block;
        write_value(bytes, &of, DEFAULT_LAYOUT, offset, &mut &*value);
    }
    place_counters(stages, plan, program, &mut waiting, first_struct + 1)?;
    program.uniforms = give_locations(waiting);
    Ok(())
}

fn place_counters(
    stages: &[Emitted],
    plan: &mut Plan,
    program: &mut Program,
    waiting: &mut Vec<Unplaced>,
    first_struct: u32,
) -> Linked<()> {
    let all = shared(stages, |found| {
        found.is_used && matches!(found.kind, FoundKind::Counter { .. })
    })?;
    let mut buffers: BTreeMap<u32, (Vec<Member>, CounterBuffer)> = BTreeMap::new();
    for Shared {
        found,
        stages: used,
    } in &all
    {
        let FoundKind::Counter { binding, offset } = found.kind else {
            continue;
        };
        let words = found.of.around(Type::scalar(Scalar::Uint));
        let bytes = offset.saturating_add(COUNTER_LAYOUT.extent(&words).bytes);
        let (members, buffer) = buffers.entry(binding).or_insert_with(|| {
            let empty = CounterBuffer {
                binding,
                bytes: 0,
                stages: 0,
            };
            (Vec::new(), empty)
        });
        members.push(at_offset(&found.key, words, offset));
        buffer.bytes = buffer.bytes.max(bytes);
        buffer.stages |= used;
        for leaf in leaves_of(&found.key, &found.of, COUNTER_LAYOUT, 0, &found.path)? {
            waiting.push(Unplaced {
                uniform: Uniform {
                    of: UniformType::Counter,
                    length: leaf.length,
                    place: UniformPlace::Counter {
                        buffer: binding,
                        offset: offset + 4 * leaf.index,
                    },
                    location: None,
                    stages: *used,
                    outer: (1, 0),
                    name: leaf.name,
                },
                root: found.root.clone(),
                path: leaf.path,
                location: None,
            });
        }
    }
    for (number, (binding, (members, buffer))) in (first_struct..).zip(buffers) {
        let keys = members.iter().map(|member| member.name.clone()).collect();
        let whole = new_struct(number, "counters", members);
        plan.counters.insert(binding, (whole, keys));
        program.counter_buffers.push(buffer);
    }
    Ok(())
}

/// Places the blocks and tells what is in them.
fn place_blocks(stages: &[Emitted], plan: &mut Plan, program: &mut Program) -> Linked<()> {
    for wants_storage in [false, true] {
        let all = shared(
            stages,
            |found| matches!(found.kind, FoundKind::Block { is_storage, .. } if is_storage == wants_storage),
        )?;
        let first = match wants_storage {
            true => 0,
            false => interface::DEFAULT_BLOCK + 1,
        };
        for (
            binding,
            Shared {
                found,
                stages: used,
            },
        ) in (first..).zip(&all)
        {
            let FoundKind::Block {
                layout,
                has_instance,
                ..
            } = found.kind
            else {
                continue;
            };
            plan.blocks
                .insert((wants_storage, found.key.clone()), binding);
            let Type::Struct(inner) = found.of.innermost() else {
                continue;
            };
            let block = program.blocks.len();
            let count = found.of.around(Type::scalar(Scalar::Uint)).count();
            let whole = Type::Struct(inner.clone());
            let mut bytes = layout.extent(&whole).bytes;
            for (member, offset) in inner.members.iter().zip(layout.offsets(inner)) {
                if let Type::Array(element, None) = &member.of {
                    bytes = bytes.max(offset + layout.of(member).stride(element));
                }
            }
            for element in 0..count.unwrap_or(1) {
                program.blocks.push(Block {
                    name: match has_instance && matches!(found.of, Type::Array(..)) {
                        true => format!("{}[{element}]", found.key),
                        false => found.key.to_string(),
                    },
                    is_storage: wants_storage,
                    binding,
                    element,
                    first: block,
                    bytes,
                    unit: found.marks.number("binding").unwrap_or(0) + element,
                    stages: *used,
                });
            }
            for (member, offset) in inner.members.iter().zip(layout.offsets(inner)) {
                let name = match has_instance {
                    true => format!("{}.{}", found.key, member.name),
                    false => member.name.to_string(),
                };
                let own = layout.of(member);
                let (name, of, outer) = match &member.of {
                    Type::Array(element, length)
                        if wants_storage && element.numeric().is_none() =>
                    {
                        let outer = (length.unwrap_or(0), own.stride(element));
                        (format!("{name}[0]"), (**element).clone(), outer)
                    }
                    of => (name, of.clone(), (1, 0)),
                };
                let variables = match wants_storage {
                    true => &mut program.storage_variables,
                    false => &mut program.uniforms,
                };
                for leaf in leaves_of(&name, &of, own, offset, &[])? {
                    variables.push(Uniform {
                        of: leaf.uniform_type(),
                        length: leaf.length,
                        place: UniformPlace::Block {
                            block,
                            at: leaf.lying(),
                        },
                        location: None,
                        stages: *used,
                        outer,
                        name: leaf.name,
                    });
                }
            }
        }
    }
    Ok(())
}

/// What each stage has to say about how it runs.
fn check_modes(stages: &[Emitted]) -> Linked<()> {
    for emitted in stages {
        let has = |modes: core::ops::RangeInclusive<u32>| {
            emitted.modes.words.range(modes).next().is_some()
        };
        let missing = match emitted.stage {
            Stage::TessellationControl if emitted.modes.vertices == 0 => {
                "the tessellation control shader doesn't say its vertices"
            }
            Stage::TessellationEvaluation if !(has(22..=22) || has(24..=25)) => {
                "the tessellation evaluation shader doesn't say its primitives"
            }
            Stage::Geometry if !has(19..=23) || !has(27..=29) || !has(26..=26) => {
                "the geometry shader doesn't say its primitives and most vertices"
            }
            _ => continue,
        };
        return Err(missing.into());
    }
    let has = |wanted: Stage| stages.iter().any(|emitted| emitted.stage == wanted);
    if has(Stage::Compute) && stages.len() > 1 {
        return Err("a compute shader stands alone".into());
    }
    if has(Stage::TessellationControl) && !has(Stage::TessellationEvaluation) {
        return Err("a tessellation control shader needs an evaluation shader".into());
    }
    Ok(())
}

fn explained(stage: Stage, error: spirv::Error) -> String {
    let what = match error {
        spirv::Error::TooLarge => "is too large".into(),
        spirv::Error::Unsupported(number) => format!("uses something not supported ({number})"),
        spirv::Error::Malformed | spirv::Error::NoEntryPoint => {
            "can't be translated; a function may call itself".into()
        }
    };
    format!("the {} shader {what}", said(stage))
}

/// Joins `units` to a program: what `glLinkProgram` asks.
///
/// # Errors
/// What is wrong, as the program's log says it.
pub fn link(units: &[&Unit], options: &LinkOptions<'_>) -> Result<Program, String> {
    let mut sources: BTreeMap<Stage, Vec<Parsed>> = BTreeMap::new();
    for unit in units {
        let source = parsed(unit).map_err(|found| found.text)?;
        sources.entry(unit.stage).or_default().push(source);
    }
    if sources.is_empty() {
        return Err("the program has no shaders".into());
    }
    let settings = Settings {
        colour_count: options.colour_count,
        clamps_colours: options.clamps_colours,
        is_flat: options.is_flat,
        alpha_test: options.alpha_test,
    };
    let first_struct = |stage: Stage, round: u32| (round * STAGES + stage as u32) * STRUCTS_APART;
    let mut stages = Vec::with_capacity(sources.len());
    for (&stage, own) in &sources {
        let emitted = emit(stage, own, None, settings, first_struct(stage, 0));
        if let Some(found) = emitted.faults.first() {
            let line = found.place.line;
            return Err(format!(
                "{} shader, line {line}: {}",
                said(stage),
                found.text
            ));
        }
        if let Some(name) = emitted.missing.first() {
            return Err(format!("'{name}' is called but has no body"));
        }
        if !emitted.has_main {
            return Err(format!("the {} shader has no main", said(stage)));
        }
        stages.push(emitted);
    }
    check_modes(&stages)?;
    let capturing = stages.iter().rposition(|own| {
        matches!(
            own.stage,
            Stage::Vertex | Stage::TessellationEvaluation | Stage::Geometry
        )
    });
    let mut program = Program::default();
    let mut plan = Plan::default();
    let (captured, strides) = match capturing {
        Some(at) => requests(&stages[at], options)?,
        None => (Vec::new(), [0; 4]),
    };
    for emitted in &mut stages {
        for found in &mut emitted.found {
            let is_output = matches!(found.kind, FoundKind::Varying(side) if side.is_output);
            let is_named = captured
                .iter()
                .any(|request| request.target.key.as_ref() == Some(&found.key));
            found.is_used |= is_output && is_named;
        }
    }
    pass_on(&stages, &mut plan, options, &captured)?;
    for emitted in &stages {
        match emitted.stage {
            Stage::Vertex => program.attributes = place_attributes(emitted, &mut plan, options)?,
            Stage::Fragment => program.outputs = place_colours(emitted, &mut plan, options)?,
            _ => {}
        }
    }
    let own_structs = first_struct(Stage::Vertex, 2);
    place_uniforms(&stages, &mut plan, &mut program, own_structs)?;
    place_blocks(&stages, &mut plan, &mut program)?;
    for request in &captured {
        let (of, length) = numeric_and_length(&request.target.of);
        program.captured.push(Captured {
            name: request.name.clone(),
            of,
            length,
            buffer: request.buffer,
            offset: request.offset,
        });
    }
    for (index, (&stage, own)) in sources.iter().enumerate() {
        let emitted = emit(stage, own, Some(&plan), settings, first_struct(stage, 1));
        if let Some(found) = emitted.faults.first() {
            return Err(found.text.clone());
        }
        let mut shader = compile_own(&emitted.words, stage, &emitted.classes, None)
            .map_err(|error| explained(stage, error))?;
        if capturing == Some(index) && !captured.is_empty() {
            shader.capture_strides = strides;
            for request in &captured {
                shader.captures.extend(request.captures(&plan, stage));
            }
        }
        drop_unused_varyings(&mut shader);
        program.shaders.push(shader);
    }
    Ok(program)
}
