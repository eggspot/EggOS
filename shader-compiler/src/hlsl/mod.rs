//! HLSL, Direct3D's shading language, for shader models 1 to 5.1: what `D3DCompile` and
//! `D3DXCompileShader` are given while a program runs.
//!
//! Constant buffers, resources, views and samplers are bindings of their own class, numbered as
//! their registers are, and the set is the register space: the same as the [`crate::dxbc`] front
//! end makes of compiled shaders. For Direct3D 9 the constants, samplers and values between the
//! stages are where the [`crate::dxso`] front end has them.

pub(crate) mod functions;
mod interface;
pub(crate) mod methods;
mod prelude;
mod resources;
mod signature;
mod textures;
pub(crate) mod types;

#[cfg(test)]
mod tests;

pub use resources::{Bound, ConstantBuffer, RegisterSet, StateConstant, Variable};

use crate::builder::Builder;
use crate::dxbc::StreamOutput;
use crate::dxbc::container::Element;
use crate::dxso::Attribute;
use crate::dxso::state::{self, FOG_SLOT, Fog, State as OldState, semantic_slot, usage};
use crate::ir::{Alu, Capture, Few, InputPlace, Kind, Shader, Stage, Value, Varying, Width, slot};
use crate::source::assemble::Id;
use crate::source::compile::{Code, Compiler};
use crate::source::preprocess::{Finder, Preprocessor};
use crate::source::token::Token;
use crate::source::tree::{Item, Name};
use crate::source::types::{ImageType, Type};
use crate::source::value::Operand;
use crate::source::{Dialect, Fault, Place, Result, fault, parse};
use crate::spirv;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;
use interface::{Hull, Port};
use resources::{Block, Global, Pair};
use signature::Leaf;

/// The stage and the shader model a source is compiled for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub stage: Stage,
    pub major: u8,
    pub minor: u8,
}

impl Target {
    /// The target `profile` names, such as `ps_5_0` or `vs_4_0_level_9_3`.
    pub fn read(profile: &str) -> Option<Self> {
        let mut parts = profile.split('_');
        let stage = match parts.next()? {
            "vs" => Stage::Vertex,
            "ps" => Stage::Fragment,
            "gs" => Stage::Geometry,
            "hs" => Stage::TessellationControl,
            "ds" => Stage::TessellationEvaluation,
            "cs" => Stage::Compute,
            _ => return None,
        };
        let major = parts.next()?.parse().ok()?;
        let minor = match parts.next()? {
            "a" | "b" | "sw" => 0,
            minor => minor.parse().ok()?,
        };
        let is_known = match major {
            1..=3 => matches!(stage, Stage::Vertex | Stage::Fragment),
            4 => !matches!(
                stage,
                Stage::TessellationControl | Stage::TessellationEvaluation
            ),
            5 => minor <= 1,
            _ => false,
        };
        is_known.then_some(Self {
            stage,
            major,
            minor,
        })
    }

    /// Whether it is for Direct3D 9.
    pub fn is_old(self) -> bool {
        self.major < 4
    }
}

/// A source and how it is read.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    /// The name errors and included files know it by.
    pub name: &'a str,
    pub text: &'a str,
    /// Macros defined before the source starts.
    pub macros: &'a [(&'a str, &'a str)],
    /// The function to compile.
    pub entry: &'a str,
    pub target: Target,
    /// Matrices lie by rows where the source doesn't say.
    pub by_rows: bool,
    /// Direct3D 9's names mean what they did there in newer targets too.
    pub is_compatible: bool,
}

/// What a pipeline adds to a shader.
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    pub captures: &'a [StreamOutput],
    /// The bytes of a vertex in each capture buffer.
    pub capture_strides: [u32; 4],
    /// Whether the second output is blended with the first.
    pub is_dual_source: bool,
    /// The samples of the targets drawn to.
    pub target_samples: u32,
    /// The state of Direct3D 9, for its shaders.
    pub state: OldState,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            captures: &[],
            capture_strides: [0; 4],
            is_dual_source: false,
            target_samples: 1,
            state: OldState::default(),
        }
    }
}

/// A shader, and what the program that made it can ask about it.
#[derive(Debug, Clone)]
pub struct Compiled {
    pub shader: Shader,
    pub inputs: Vec<Element>,
    pub outputs: Vec<Element>,
    /// What a whole patch has.
    pub patch: Vec<Element>,
    pub buffers: Vec<ConstantBuffer>,
    pub bindings: Vec<Bound>,
    /// Direct3D 9's constants and samplers.
    pub constants: Vec<StateConstant>,
    /// The vertex elements a Direct3D 9 shader reads.
    pub attributes: Vec<Attribute>,
}

/// What the compiler keeps of an HLSL shader while it writes it.
#[derive(Debug, Default)]
pub(crate) struct State<'a> {
    /// Matrices lie by rows from here on.
    pub by_rows: bool,
    /// What runs before the program.
    pub before: Code,
    /// The functions written, and those being written now.
    pub written: BTreeSet<Id>,
    pub writing: Vec<Id>,
    /// Elements of arrays: the array, the index, and its number when that is known.
    pub parts: BTreeMap<Id, (Id, Id, Option<u32>)>,
    /// The indices that may differ between lanes.
    pub varied: BTreeSet<Id>,
    /// Which of the globals each id is.
    pub owners: BTreeMap<Id, usize>,
    /// The functions that name each of the globals.
    pub uses: BTreeSet<(Id, usize)>,
    /// It is for Direct3D 9.
    pub is_old: bool,
    /// It has a view whose accesses are in the order of the primitives.
    pub is_ordered: bool,
    is_compatible: bool,
    major: u8,
    has_prelude: bool,
    is_dual_source: bool,
    target_samples: u32,
    old_state: OldState,
    /// The globals whose samplers compare, by the state of Direct3D 9.
    shadows: &'a [usize],
    globals: Vec<Global>,
    blocks: Vec<Block>,
    pairs: Vec<Pair>,
    /// The buffers of Direct3D 9's integer and truth constants.
    integers: Option<Id>,
    truths: Option<Id>,
    sample_places: Option<Operand>,
    /// How the stage runs, each execution mode with its numbers.
    modes: BTreeMap<u32, Vec<u32>>,
    hull: Hull,
    /// What each of a geometry shader's streams takes.
    streams: Vec<(Type, Vec<Leaf>)>,
    ports: BTreeMap<Port, Operand>,
    /// The variables an input's own copy came from, one for each register.
    inputs: BTreeMap<Id, Vec<(Id, u32)>>,
    /// How many clip and cull distances go in and out.
    distances: BTreeMap<(u32, bool), u32>,
    signatures: [Vec<Leaf>; 3],
}

const INPUTS: usize = 0;
const OUTPUTS: usize = 1;
const PATCH: usize = 2;

fn expanded(source: &Source<'_>, finder: Option<&mut Finder<'_>>) -> Result<Vec<Token>> {
    let mut found;
    let finder: Option<&mut Finder<'_>> = match finder {
        Some(finder) => {
            found = |request: &crate::source::preprocess::Request<'_>| finder(request);
            Some(&mut found)
        }
        None => None,
    };
    let mut preprocessor = Preprocessor::new(Dialect::Hlsl, finder);
    for (name, body) in source.macros {
        preprocessor.define(name, body);
    }
    preprocessor.read(source.name, source.text)?;
    Ok(core::mem::take(&mut preprocessor.output))
}

/// The source with its macros and included files put in: what `D3DPreprocess` gives. Compiled
/// again, it needs neither.
///
/// # Errors
/// When a directive is wrong or a file isn't found.
pub fn preprocess(source: &Source<'_>, finder: Option<&mut Finder<'_>>) -> Result<String> {
    let mut text = String::new();
    let mut at = Place::default();
    for token in expanded(source, finder)? {
        if token.place.file != at.file || token.place.line < at.line {
            text.push_str(&alloc::format!("\n#line {}\n", token.place.line));
        } else if token.place.line > at.line {
            match token.place.line - at.line {
                lines @ 1..=8 => (0..lines).for_each(|_| text.push('\n')),
                _ => text.push_str(&alloc::format!("\n#line {}\n", token.place.line)),
            }
        } else if token.is_spaced {
            text.push(' ');
        }
        at = token.place;
        let order = [
            ("#row_major", "row_major"),
            ("#column_major", "column_major"),
        ]
        .into_iter()
        .find(|(mark, _)| token.is(mark));
        match order {
            Some((_, order)) => {
                text.push_str(&alloc::format!(
                    "\n#pragma pack_matrix({order})\n#line {}\n",
                    at.line
                ));
            }
            None => {
                let needs_space = text.ends_with(|last: char| last.is_alphanumeric())
                    && token.spelled().starts_with(char::is_alphanumeric);
                if needs_space {
                    text.push(' ');
                }
                text.push_str(&token.spelled());
            }
        }
    }
    Ok(text)
}

/// The shader `source` describes, already optimised.
///
/// # Errors
/// All that is wrong with the source.
pub fn compile(
    source: &Source<'_>,
    finder: Option<&mut Finder<'_>>,
    options: &Options<'_>,
) -> core::result::Result<Compiled, Vec<Fault>> {
    let items = expanded(source, finder)
        .and_then(|tokens| parse::parse(Dialect::Hlsl, tokens))
        .map_err(|found| alloc::vec![found])?;
    let first = emit(source, &items, options, &[])?;
    let emitted = match first.settled.shadows.is_empty() {
        true => first,
        false => {
            let shadows = first.settled.shadows;
            emit(source, &items, options, &shadows)?
        }
    };
    finish(source.target, emitted, options).map_err(|found| alloc::vec![found])
}

/// A shader written as instructions, not read yet.
struct Emitted {
    words: Vec<u32>,
    classes: BTreeMap<Id, crate::ir::BindingClass>,
    settled: resources::Settled,
    signatures: [Vec<Leaf>; 3],
}

fn emit(
    source: &Source<'_>,
    items: &[Item],
    options: &Options<'_>,
    shadows: &[usize],
) -> core::result::Result<Emitted, Vec<Fault>> {
    let Target { stage, major, .. } = source.target;
    let state = State {
        by_rows: source.by_rows,
        is_old: source.target.is_old(),
        is_compatible: source.is_compatible,
        major,
        is_dual_source: options.is_dual_source,
        target_samples: options.target_samples,
        old_state: options.state,
        shadows,
        ..State::default()
    };
    let glsl = crate::glsl::State::default();
    let mut compiler = Compiler::new(Dialect::Hlsl, stage, glsl, state);
    resources::start(&mut compiler);
    for item in items {
        let done = resources::item(&mut compiler, item);
        compiler.note(done);
    }
    let entry: Name = source.entry.into();
    let done = interface::entry(&mut compiler, &entry);
    compiler.note(done);
    let settled = resources::settle(&mut compiler);
    let settled = compiler.note(settled);
    let faults = core::mem::take(&mut compiler.faults);
    let (Some(settled), true) = (settled, faults.is_empty()) else {
        return Err(faults);
    };
    let modes = core::mem::take(&mut compiler.hlsl.modes);
    for (mode, numbers) in &modes {
        compiler.module.mode(*mode, numbers);
    }
    compiler.module.mode(4460, &[32]);
    if major >= 4 {
        for bits in [16, 64] {
            compiler.module.mode(4459, &[bits]);
        }
        compiler.module.mode(4461, &[32]);
    }
    Ok(Emitted {
        classes: core::mem::take(&mut compiler.classes),
        signatures: core::mem::take(&mut compiler.hlsl.signatures),
        settled,
        words: compiler.finish(),
    })
}

fn finish(target: Target, emitted: Emitted, options: &Options<'_>) -> Result<Compiled> {
    let mut epilogue = |builder: &mut Builder| add_state(builder, target, &options.state);
    let has_epilogue = target.is_old();
    let read = spirv::compile_own(
        &emitted.words,
        target.stage,
        &emitted.classes,
        has_epilogue.then_some(&mut epilogue as &mut spirv::Epilogue<'_>),
    );
    let mut shader = match read {
        Ok(shader) => shader,
        Err(error) => {
            let text = alloc::format!("the shader can't be translated: {error:?}");
            return fault(Place::default(), text);
        }
    };
    if target.is_old() {
        multiply_as_direct3d_9(&mut shader);
    }
    let [inputs, outputs, patch] = &emitted.signatures;
    capture(&mut shader, outputs, options);
    let attributes = match target.is_old() && target.stage == Stage::Vertex {
        true => signature::attributes(inputs),
        false => Vec::new(),
    };
    let settled = emitted.settled;
    Ok(Compiled {
        shader,
        inputs: signature::elements(inputs),
        outputs: signature::elements(outputs),
        patch: signature::elements(patch),
        buffers: settled.buffers,
        bindings: settled.bindings,
        constants: settled.constants,
        attributes,
    })
}

/// Zero times anything is zero in Direct3D 9.
fn multiply_as_direct3d_9(shader: &mut Shader) {
    shader.body.for_each_mut(&mut |operation| {
        if let Kind::Alu { alu, .. } = &mut operation.kind
            && *alu == Alu::FMul
        {
            *alu = Alu::FMulZero;
        }
    });
}

fn capture(shader: &mut Shader, outputs: &[Leaf], options: &Options<'_>) {
    if options.captures.is_empty() {
        return;
    }
    shader.capture_strides = options.capture_strides;
    for wanted in options.captures {
        for place in 0..wanted.components {
            let component = wanted.component + place;
            let found = outputs
                .iter()
                .filter(|leaf| leaf.stream == u32::from(wanted.stream))
                .find_map(|leaf| leaf.slot(wanted.register, component));
            if let Some((slot, component)) = found {
                shader.captures.push(Capture {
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
}

/// What Direct3D 9's state does after a shader's own code: the alpha test, fog and clip planes.
fn add_state(builder: &mut Builder, target: Target, old: &OldState) {
    let read = |builder: &mut Builder, slot| -> Option<[Value; 4]> {
        let is_whole = builder
            .shader()
            .outputs
            .iter()
            .any(|output| output.slot == slot && output.components == 0xf);
        let whole = Kind::ReadOutput {
            slot,
            component: 0,
            index: None,
            vertex: None,
        };
        is_whole.then(|| {
            let found = builder.several(whole, Width::W32, 4);
            [found[0], found[1], found[2], found[3]]
        })
    };
    if target.stage == Stage::Vertex {
        if old.clip_planes != 0
            && let Some(position) = read(builder, slot::POSITION)
        {
            state::write_clip_distances(builder, old, &position);
        }
        return;
    }
    let has_fog = target.major < 3 && old.fog != Fog::Off;
    if old.alpha_test.is_none() && !has_fog {
        return;
    }
    let Some(mut colour) = read(builder, 0) else {
        return;
    };
    state::test_alpha(builder, old, colour[3]);
    if !has_fog {
        return;
    }
    if old.fog == Fog::Vertex {
        let inputs = &mut builder.shader_mut().inputs;
        if inputs.iter().all(|input| input.slot != FOG_SLOT) {
            inputs.push(Varying::float(FOG_SLOT, 1));
        }
    }
    state::mix_fog(builder, old, &mut colour, |builder| {
        let fog = Kind::ReadInput {
            slot: FOG_SLOT,
            component: 0,
            index: None,
            vertex: None,
            place: InputPlace::Declared,
        };
        builder.one(fog, Width::W32)
    });
    builder.effect(Kind::WriteOutput {
        slot: 0,
        component: 0,
        index: None,
        vertex: None,
        values: Few::new(&colour),
    });
}

/// The number of a Direct3D 9 usage by its semantic's name.
fn usage_of(name: &str) -> Option<u32> {
    const NAMES: [&str; 14] = [
        "POSITION",
        "BLENDWEIGHT",
        "BLENDINDICES",
        "NORMAL",
        "PSIZE",
        "TEXCOORD",
        "TANGENT",
        "BINORMAL",
        "TESSFACTOR",
        "POSITIONT",
        "COLOR",
        "FOG",
        "DEPTH",
        "SAMPLE",
    ];
    let place = NAMES.iter().position(|known| *known == name)?;
    Some(crate::ir::number(place))
}

/// The type a combined image of the older targets has.
fn combined(of: ImageType) -> ImageType {
    ImageType {
        has_sampler: true,
        ..of
    }
}

/// The slot of a colour between the stages of Direct3D 9.
fn is_colour_slot(slot: u32) -> bool {
    let first = semantic_slot(usage::COLOUR, 0).unwrap_or_default();
    (u32::from(first)..=FOG_SLOT.into()).contains(&slot)
}
