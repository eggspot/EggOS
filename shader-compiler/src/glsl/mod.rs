//! GLSL, OpenGL's and OpenGL ES's shading language, from its first version to its last.
//!
//! A program is compiled twice. The first time finds what each stage uses; [`link`] then gives
//! every uniform, block and value between stages its place, and the second time writes the
//! shaders with those places.

pub(crate) mod builtin;
mod finish;
pub(crate) mod functions;
mod groups;
pub(crate) mod interface;
mod link;
pub(crate) mod prelude;
mod textures;
pub(crate) mod types;

#[cfg(test)]
mod tests;

pub use interface::{COMMON_SET, COUNTER_SET, DEFAULT_BLOCK, IMAGE_SET};
pub use link::{
    Attribute, Block, Captured, CounterBuffer, Lying, Output, Program, SubroutineUniform, Uniform,
    UniformPlace, UniformType, link,
};

use crate::dxso::state::Comparison;
use crate::ir::{BindingClass, Stage};
use crate::source::assemble::Id;
use crate::source::compile::Compiler;
use crate::source::preprocess::Preprocessor;
use crate::source::tree::{FunctionSyntax, Item, Name};
use crate::source::types::{Layout, Marks, Rule, Scalar, Shape, Type};
use crate::source::value::{Held, Operand};
use crate::source::{Dialect, Fault, Place, Result, fault, parse};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use interface::{Known, Side};

const DEFAULT_VERSION: &str = "110";
const DEFAULT_EMBEDDED_VERSION: &str = "100";
const LAST_WITH_OLD_NAMES: u32 = 130;
/// The most elements an array of the language's own has.
const MOST_OWN_ELEMENTS: u32 = 8;

/// The extensions whose names and functions are known here.
const EXTENSIONS: &[&str] = &[
    "GL_AMD_gpu_shader_half_float",
    "GL_AMD_gpu_shader_int16",
    "GL_AMD_vertex_shader_layer",
    "GL_AMD_vertex_shader_viewport_index",
    "GL_ANDROID_extension_pack_es31a",
    "GL_ARB_arrays_of_arrays",
    "GL_ARB_compatibility",
    "GL_ARB_compute_shader",
    "GL_ARB_conservative_depth",
    "GL_ARB_cull_distance",
    "GL_ARB_derivative_control",
    "GL_ARB_draw_buffers",
    "GL_ARB_draw_instanced",
    "GL_ARB_enhanced_layouts",
    "GL_ARB_explicit_attrib_location",
    "GL_ARB_explicit_uniform_location",
    "GL_ARB_fragment_coord_conventions",
    "GL_ARB_fragment_layer_viewport",
    "GL_ARB_fragment_shader_interlock",
    "GL_ARB_gpu_shader5",
    "GL_ARB_gpu_shader_fp64",
    "GL_ARB_gpu_shader_int64",
    "GL_ARB_sample_shading",
    "GL_ARB_separate_shader_objects",
    "GL_ARB_shader_atomic_counter_ops",
    "GL_ARB_shader_atomic_counters",
    "GL_ARB_shader_ballot",
    "GL_ARB_shader_bit_encoding",
    "GL_ARB_shader_clock",
    "GL_ARB_shader_draw_parameters",
    "GL_ARB_shader_group_vote",
    "GL_ARB_shader_image_load_store",
    "GL_ARB_shader_image_size",
    "GL_ARB_shader_precision",
    "GL_ARB_shader_stencil_export",
    "GL_ARB_shader_storage_buffer_object",
    "GL_ARB_shader_subroutine",
    "GL_ARB_shader_texture_image_samples",
    "GL_ARB_shader_texture_lod",
    "GL_ARB_shader_viewport_layer_array",
    "GL_ARB_shading_language_420pack",
    "GL_ARB_shading_language_packing",
    "GL_ARB_sparse_texture2",
    "GL_ARB_sparse_texture_clamp",
    "GL_ARB_stencil_texturing",
    "GL_ARB_tessellation_shader",
    "GL_ARB_texture_cube_map_array",
    "GL_ARB_texture_gather",
    "GL_ARB_texture_multisample",
    "GL_ARB_texture_query_levels",
    "GL_ARB_texture_query_lod",
    "GL_ARB_texture_rectangle",
    "GL_ARB_uniform_buffer_object",
    "GL_ARB_vertex_attrib_64bit",
    "GL_ARB_viewport_array",
    "GL_EXT_blend_func_extended",
    "GL_EXT_clip_cull_distance",
    "GL_EXT_conservative_depth",
    "GL_EXT_demote_to_helper_invocation",
    "GL_EXT_draw_buffers",
    "GL_EXT_frag_depth",
    "GL_EXT_geometry_point_size",
    "GL_EXT_geometry_shader",
    "GL_EXT_geometry_shader4",
    "GL_EXT_gpu_shader4",
    "GL_EXT_gpu_shader5",
    "GL_EXT_primitive_bounding_box",
    "GL_EXT_separate_shader_objects",
    "GL_EXT_shader_explicit_arithmetic_types",
    "GL_EXT_shader_explicit_arithmetic_types_float16",
    "GL_EXT_shader_explicit_arithmetic_types_float32",
    "GL_EXT_shader_explicit_arithmetic_types_float64",
    "GL_EXT_shader_explicit_arithmetic_types_int16",
    "GL_EXT_shader_explicit_arithmetic_types_int32",
    "GL_EXT_shader_explicit_arithmetic_types_int64",
    "GL_EXT_shader_explicit_arithmetic_types_int8",
    "GL_EXT_shader_implicit_conversions",
    "GL_EXT_shader_integer_mix",
    "GL_EXT_shader_io_blocks",
    "GL_EXT_shader_texture_lod",
    "GL_EXT_shadow_samplers",
    "GL_EXT_tessellation_point_size",
    "GL_EXT_tessellation_shader",
    "GL_EXT_texture_array",
    "GL_EXT_texture_buffer",
    "GL_EXT_texture_cube_map_array",
    "GL_EXT_texture_shadow_lod",
    "GL_KHR_shader_subgroup_arithmetic",
    "GL_KHR_shader_subgroup_ballot",
    "GL_KHR_shader_subgroup_basic",
    "GL_KHR_shader_subgroup_clustered",
    "GL_KHR_shader_subgroup_quad",
    "GL_KHR_shader_subgroup_shuffle",
    "GL_KHR_shader_subgroup_shuffle_relative",
    "GL_KHR_shader_subgroup_vote",
    "GL_NV_image_formats",
    "GL_NV_shader_noperspective_interpolation",
    "GL_OES_EGL_image_external",
    "GL_OES_EGL_image_external_essl3",
    "GL_OES_geometry_point_size",
    "GL_OES_geometry_shader",
    "GL_OES_gpu_shader5",
    "GL_OES_primitive_bounding_box",
    "GL_OES_sample_variables",
    "GL_OES_shader_image_atomic",
    "GL_OES_shader_io_blocks",
    "GL_OES_shader_multisample_interpolation",
    "GL_OES_standard_derivatives",
    "GL_OES_tessellation_point_size",
    "GL_OES_tessellation_shader",
    "GL_OES_texture_3D",
    "GL_OES_texture_buffer",
    "GL_OES_texture_cube_map_array",
    "GL_OES_texture_storage_multisample_2d_array",
];

/// How a source is read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// It is for OpenGL ES, whatever its version says or leaves out.
    pub is_embedded: bool,
    /// Macros defined before the source starts.
    pub macros: Vec<(String, String)>,
}

/// A source that was found to be right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    stage: Stage,
    source: String,
    options: Options,
}

impl Unit {
    /// The stage it is for.
    pub fn stage(&self) -> Stage {
        self.stage
    }
}

/// What [`link`] is told beside the sources.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinkOptions<'a> {
    /// The locations the program asked for its vertex attributes.
    pub attributes: &'a [(&'a str, u32)],
    /// The colour and the blend source the program asked for its fragment outputs.
    pub outputs: &'a [(&'a str, u32, u32)],
    /// The outputs of the last stage before the rasteriser that are written to buffers.
    pub captures: &'a [&'a str],
    /// Each of them goes to a buffer of its own.
    pub captures_apart: bool,
    /// Its stages may run with those of other programs.
    pub is_separable: bool,
    /// How many targets `gl_FragColor` goes to.
    pub colour_count: u32,
    /// The older versions' vertex colours are kept between 0 and 1.
    pub clamps_colours: bool,
    /// The older versions' colours are one vertex's over the whole primitive.
    pub is_flat: bool,
    /// The fixed pipeline's test of a fragment's alpha.
    pub alpha_test: Option<Comparison>,
}

/// The part of [`LinkOptions`] a stage is written with.
#[derive(Debug, Clone, Copy, Default)]
struct Settings {
    colour_count: u32,
    clamps_colours: bool,
    is_flat: bool,
    alpha_test: Option<Comparison>,
}

/// A source after its parser.
struct Parsed {
    items: Vec<Item>,
    is_compatibility: bool,
}

/// How a stage runs, as its layouts say.
#[derive(Debug, Default, Clone)]
pub(crate) struct Modes {
    /// The vertices of the primitive a geometry shader takes.
    pub input_vertices: u32,
    /// The vertices of an output patch, or the most a geometry shader makes.
    pub vertices: u32,
    pub workgroup: [u32; 3],
    /// Each execution mode with its numbers.
    pub words: BTreeMap<u32, Vec<u32>>,
}

/// Where the values a stage captures go when a declaration doesn't say.
#[derive(Debug, Default, Clone, Copy)]
struct CaptureDefaults {
    buffer: u32,
    stream: u32,
    strides: [u32; 4],
}

/// What a declaration was found to be.
#[derive(Debug, Clone, Copy, PartialEq)]
enum FoundKind {
    Uniform,
    Counter {
        binding: u32,
        offset: u32,
    },
    Block {
        is_storage: bool,
        layout: Layout,
        has_instance: bool,
    },
    Varying(Side),
    Attribute,
    Colour,
}

/// Something a stage declares that the linker has to place.
#[derive(Debug, Clone)]
struct Found {
    kind: FoundKind,
    /// Its name; `[]` stands for each dimension of a struct's array around it.
    key: Name,
    of: Type,
    marks: Marks,
    is_used: bool,
    /// The length was left open.
    is_open: bool,
    /// The declaration it is a part of, and the location that has.
    root: Name,
    location: Option<u32>,
    /// The members and dimensions between the two.
    path: Vec<Option<u32>>,
    /// The bits it starts with.
    value: Option<Rc<[u64]>>,
}

impl Found {
    fn new(kind: FoundKind, key: Name, of: Type, marks: Marks) -> Self {
        Self {
            kind,
            root: key.clone(),
            key,
            is_open: matches!(of, Type::Array(_, None)),
            of,
            is_used: false,
            location: marks.number("location"),
            marks,
            path: Vec::new(),
            value: None,
        }
    }
}

/// Where everything of a program goes.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// The struct of the uniforms outside blocks.
    default_block: Option<Type>,
    /// Each of its members, by the uniform's key.
    members: BTreeMap<Name, (u32, Type)>,
    /// The bindings of textures and images.
    bindings: BTreeMap<Name, u32>,
    /// The bindings of blocks; the first tells storage blocks from uniform ones.
    blocks: BTreeMap<(bool, Name), u32>,
    /// The struct of each counter buffer, and its members' keys.
    counters: BTreeMap<u32, (Type, Vec<Name>)>,
    /// The location and the component of what goes between stages.
    slots: BTreeMap<(Stage, bool, Name), (u32, u32)>,
    /// The lengths of arrays between stages that were left open.
    lengths: BTreeMap<Name, u32>,
    attributes: BTreeMap<Name, u32>,
    /// The location and the blend source of each fragment output.
    colours: BTreeMap<Name, (u32, u32)>,
}

/// What the compiler keeps of a GLSL stage while it writes it.
#[derive(Debug)]
pub(crate) struct State<'a> {
    pub plan: Option<&'a Plan>,
    settings: Settings,
    /// The items of the language's own source.
    pub prelude: Rc<[Item]>,
    /// The arrays at the end of storage blocks: the block and the member they are.
    pub open_arrays: BTreeMap<Id, (Id, u32)>,
    pub modes: Modes,
    pub is_compatibility: bool,
    /// What the program says about the language's own names.
    pub redeclared: BTreeMap<Name, (Type, Marks)>,
    /// `gl_in` and `gl_out`.
    pub per_vertex: BTreeMap<bool, Operand>,
    /// The older versions' values between stages.
    pub passed: BTreeMap<(Name, bool), Operand>,
    pub clip_vertex: Option<Operand>,
    pub broadcast: Option<Operand>,
    pub colours: Option<Operand>,
    pub second_colour: Option<Operand>,
    first_colour: Option<Operand>,
    /// The functions a subroutine uniform of each type may pick, with their numbers.
    pub subroutines: BTreeMap<Name, Vec<(u32, Rc<FunctionSyntax>)>>,
    uniform_layout: Layout,
    storage_layout: Layout,
    capture: CaptureDefaults,
    /// Where the next counter of each buffer goes.
    counter_ends: BTreeMap<u32, u32>,
    counter_blocks: BTreeMap<u32, Id>,
    default_block: Option<Id>,
    known: BTreeMap<(Known, Name), Operand>,
    found: Vec<Found>,
    /// Which of `found` each id is.
    owners: BTreeMap<Id, usize>,
    /// The functions that name each of `found`.
    uses: BTreeSet<(Id, usize)>,
    /// Who calls whom, and where first.
    calls: BTreeMap<(Id, Id), Place>,
}

impl Default for State<'_> {
    fn default() -> Self {
        Self {
            plan: None,
            settings: Settings::default(),
            prelude: Rc::from([]),
            open_arrays: BTreeMap::new(),
            modes: Modes::default(),
            is_compatibility: false,
            redeclared: BTreeMap::new(),
            per_vertex: BTreeMap::new(),
            passed: BTreeMap::new(),
            clip_vertex: None,
            broadcast: None,
            colours: None,
            second_colour: None,
            first_colour: None,
            subroutines: BTreeMap::new(),
            uniform_layout: interface::DEFAULT_LAYOUT,
            storage_layout: Layout {
                rule: Rule::Std430,
                is_interleaved: false,
            },
            capture: CaptureDefaults::default(),
            counter_ends: BTreeMap::new(),
            counter_blocks: BTreeMap::new(),
            default_block: None,
            known: BTreeMap::new(),
            found: Vec::new(),
            owners: BTreeMap::new(),
            uses: BTreeSet::new(),
            calls: BTreeMap::new(),
        }
    }
}

impl State<'_> {
    /// The length the program gives one of the language's own arrays.
    pub fn declared_length(&self, name: &str) -> Option<u32> {
        match self.redeclared.get(name) {
            Some((Type::Array(_, length), _)) => *length,
            _ => None,
        }
    }

    /// Whether the stage before gives `name`; true while that isn't known.
    pub fn is_given(&self, name: &str) -> bool {
        self.plan.is_none_or(|plan| {
            plan.slots
                .contains_key(&(Stage::Fragment, false, Rc::from(name)))
        })
    }

    /// Keeps that function `caller` calls `callee`.
    pub fn called(&mut self, caller: Id, callee: Id, place: Place) {
        self.calls.entry((caller, callee)).or_insert(place);
    }

    fn record(&mut self, found: Found, id: Id) {
        self.owners.insert(id, self.found.len());
        self.found.push(found);
    }

    /// Makes `part` count as a use of the block `whole` is.
    fn belongs(&mut self, part: Id, whole: Id) {
        if let Some(&owner) = self.owners.get(&whole) {
            self.owners.insert(part, owner);
        }
    }

    /// The functions `main` calls, the ones those call, and so on.
    pub fn reached(&self) -> BTreeSet<Id> {
        let mut reached = BTreeSet::from([0]);
        let mut next = alloc::vec![0];
        while let Some(caller) = next.pop() {
            for (&(_, callee), _) in self.calls.range((caller, 0)..=(caller, Id::MAX)) {
                if reached.insert(callee) {
                    next.push(callee);
                }
            }
        }
        reached
    }
}

impl Compiler<'_> {
    /// Keeps that the function being written uses what `operand` is.
    pub(crate) fn use_operand(&mut self, operand: &Operand) {
        match &operand.held {
            Held::Place(pointer) => {
                if let Some(&owner) = self.glsl.owners.get(&pointer.id) {
                    self.glsl.uses.insert((self.code.function, owner));
                }
                if let Some(&owner) = self.hlsl.owners.get(&pointer.id) {
                    self.hlsl.uses.insert((self.code.function, owner));
                }
            }
            Held::Parts(parts) => {
                for part in parts {
                    self.use_operand(part);
                }
            }
            _ => {}
        }
    }

    /// The variable of the block of all uniforms outside blocks.
    fn default_block(&mut self, of: Option<&Type>) -> Id {
        if let Some(id) = self.glsl.default_block {
            return id;
        }
        let of = of.cloned().unwrap_or(Type::Void);
        let layout = Some(interface::DEFAULT_LAYOUT);
        let id = self
            .module
            .variable(crate::spirv::numbers::class::UNIFORM, of, layout, None);
        let numbers = [
            (
                crate::spirv::numbers::decoration::DESCRIPTOR_SET,
                COMMON_SET,
            ),
            (crate::spirv::numbers::decoration::BINDING, DEFAULT_BLOCK),
        ];
        for (kind, number) in numbers {
            self.module.decorate(id, kind, &[number]);
        }
        self.glsl.default_block = Some(id);
        id
    }
}

/// The slots of four components a value between stages takes.
fn slots(of: &Type) -> u32 {
    match of {
        Type::Numeric(numeric) => {
            let wide = 1 + u32::from(numeric.of.width().bits() == 64);
            match numeric.shape {
                Shape::Scalar => 1,
                Shape::Vector(count) => (wide * u32::from(count)).div_ceil(4),
                Shape::Matrix { vectors, length } => {
                    u32::from(vectors) * (wide * u32::from(length)).div_ceil(4)
                }
            }
        }
        Type::Array(element, length) => slots(element).saturating_mul(length.unwrap_or(1)),
        Type::Struct(of) => of
            .members
            .iter()
            .fold(0, |sum, member| sum.saturating_add(slots(&member.of))),
        _ => 1,
    }
}

/// The 32-bit components a value takes when nothing is between them.
fn components(of: &Type) -> u32 {
    of.scalars()
        .iter()
        .map(|scalar| 1 + u32::from(scalar.width().bits() == 64))
        .sum()
}

fn parsed(unit: &Unit) -> Result<Parsed> {
    let mut preprocessor = Preprocessor::new(Dialect::Glsl, None);
    let is_embedded = unit.options.is_embedded;
    let version = match is_embedded {
        true => DEFAULT_EMBEDDED_VERSION,
        false => DEFAULT_VERSION,
    };
    preprocessor.define("__VERSION__", version);
    if is_embedded {
        preprocessor.define("GL_ES", "1");
        preprocessor.define("GL_FRAGMENT_PRECISION_HIGH", "1");
    }
    for name in EXTENSIONS {
        preprocessor.define(name, "1");
    }
    for (name, body) in &unit.options.macros {
        preprocessor.define(name, body);
    }
    preprocessor.read("0", &unit.source)?;
    for (name, behaviour) in &preprocessor.extensions {
        if &**behaviour == "require" && !EXTENSIONS.contains(&&**name) {
            let text = alloc::format!("extension '{name}' isn't supported");
            return fault(Place::default(), text);
        }
    }
    let (number, profile) = match &preprocessor.version {
        Some((number, profile)) => (*number, profile.as_deref()),
        None => (0, None),
    };
    let has_extension = preprocessor
        .extensions
        .iter()
        .any(|(name, _)| &**name == "GL_ARB_compatibility");
    Ok(Parsed {
        items: parse::parse(Dialect::Glsl, core::mem::take(&mut preprocessor.output))?,
        is_compatibility: !is_embedded
            && profile != Some("es")
            && (number <= LAST_WITH_OLD_NAMES || profile == Some("compatibility") || has_extension),
    })
}

/// What writing a stage once gave.
struct Emitted {
    stage: Stage,
    words: Vec<u32>,
    classes: BTreeMap<Id, BindingClass>,
    found: Vec<Found>,
    modes: Modes,
    capture: CaptureDefaults,
    redeclared: BTreeMap<Name, (Type, Marks)>,
    /// The lengths of the pipeline's own output arrays, by their numbers.
    lengths: BTreeMap<u32, u32>,
    subroutines: BTreeMap<Name, Vec<(u32, Name)>>,
    /// The functions that are called but have no body, and whether there is a `main`.
    missing: Vec<Name>,
    has_main: bool,
    faults: Vec<Fault>,
}

/// Finds what has to be known before the first function: how the stage runs, and the functions
/// its subroutines are.
fn scan(compiler: &mut Compiler<'_>, sources: &[Parsed]) {
    let mut functions = Vec::new();
    for item in sources.iter().flat_map(|source| &source.items) {
        match item {
            Item::Qualify(_, qualifiers, names) if names.is_empty() => {
                let is_mode = qualifiers.has("in") || qualifiers.has("out");
                if let (true, Ok(marks)) = (is_mode, compiler.marks(qualifiers, None)) {
                    interface::set_modes(compiler, &marks);
                }
            }
            Item::Function(syntax)
                if syntax.body.is_some() && !syntax.qualifiers.subroutines.is_empty() =>
            {
                let marks = compiler.marks(&syntax.qualifiers, None).unwrap_or_default();
                functions.push((marks.number("index"), syntax.clone()));
            }
            _ => {}
        }
    }
    let mut taken: BTreeSet<u32> = functions.iter().filter_map(|(index, _)| *index).collect();
    for (index, syntax) in functions {
        let index = index.unwrap_or_else(|| {
            let free = (0..).find(|index| !taken.contains(index)).unwrap_or(0);
            taken.insert(free);
            free
        });
        for kind in &syntax.qualifiers.subroutines {
            let own = compiler.glsl.subroutines.entry(kind.clone()).or_default();
            own.push((index, syntax.clone()));
        }
    }
}

/// Writes a stage from its sources; without a plan only to find what it has and what is wrong.
fn emit(
    stage: Stage,
    sources: &[Parsed],
    plan: Option<&Plan>,
    settings: Settings,
    first_struct: u32,
) -> Emitted {
    let state = State {
        plan,
        settings,
        is_compatibility: sources.iter().any(|source| source.is_compatibility),
        ..State::default()
    };
    let hlsl = crate::hlsl::State::default();
    let mut compiler = Compiler::new(Dialect::Glsl, stage, state, hlsl);
    compiler.structs = first_struct;
    scan(&mut compiler, sources);
    compiler.glsl.modes.workgroup = compiler.glsl.modes.workgroup.map(|size| size.max(1));
    for source in sources {
        compiler.scopes = alloc::vec![BTreeMap::new()];
        compiler.glsl.uniform_layout = interface::DEFAULT_LAYOUT;
        for item in &source.items {
            let done = interface::item(&mut compiler, item);
            compiler.note(done);
        }
    }
    let main = compiler.functions.get("main").and_then(|functions| {
        functions
            .iter()
            .find(|function| function.syntax.body.is_some() && function.parameters.is_empty())
            .cloned()
    });
    if let Some(main) = &main {
        let done = compiler.write_entry(|compiler| {
            compiler.call(main, None, Vec::new(), Place::default())?;
            compiler.finish_stage()
        });
        compiler.note(done);
    }
    let mut lengths = BTreeMap::new();
    let own: Vec<(u32, bool, Operand)> = compiler
        .built_ins
        .iter()
        .map(|(&(number, is_output), operand)| (number, is_output, operand.clone()))
        .chain(
            compiler
                .glsl
                .colours
                .iter()
                .map(|colours| (u32::MAX, false, colours.clone())),
        )
        .collect();
    for (number, is_output, operand) in own {
        if let Type::Array(element, length) = &operand.of {
            let used = compiler.lengths.get(&operand.id()).copied();
            let length = length.unwrap_or(used.unwrap_or(1).clamp(1, MOST_OWN_ELEMENTS));
            let of = Type::Array(element.clone(), Some(length));
            compiler.module.retype(operand.id(), of);
            if is_output {
                lengths.insert(number, length);
            }
        }
    }
    let reached = compiler.glsl.reached();
    let missing = compiler
        .functions
        .values()
        .flatten()
        .filter(|function| function.syntax.body.is_none() && reached.contains(&function.id))
        .map(|function| function.name.clone())
        .collect();
    let used: BTreeSet<usize> = compiler
        .glsl
        .uses
        .iter()
        .filter(|(function, _)| reached.contains(function))
        .map(|&(_, index)| index)
        .collect();
    let mut found = core::mem::take(&mut compiler.glsl.found);
    for (&id, &index) in &compiler.glsl.owners {
        let own = &mut found[index];
        own.is_used |= used.contains(&index);
        if let (true, Some(&used)) = (own.is_open, compiler.lengths.get(&id))
            && let Type::Array(element, _) = &own.of
        {
            own.of = Type::Array(element.clone(), Some(used.clamp(1, own_limit(&own.key))));
        }
    }
    let modes = core::mem::take(&mut compiler.glsl.modes);
    for (&mode, numbers) in &modes.words {
        compiler.module.mode(mode, numbers);
    }
    if stage == Stage::Compute {
        compiler.module.mode(17, &modes.workgroup);
    }
    Emitted {
        stage,
        classes: core::mem::take(&mut compiler.classes),
        found,
        modes,
        capture: compiler.glsl.capture,
        redeclared: core::mem::take(&mut compiler.glsl.redeclared),
        lengths,
        subroutines: core::mem::take(&mut compiler.glsl.subroutines)
            .into_iter()
            .map(|(kind, functions)| {
                let named =
                    |(index, syntax): (u32, Rc<FunctionSyntax>)| (index, syntax.name.clone());
                (kind, functions.into_iter().map(named).collect())
            })
            .collect(),
        missing,
        has_main: main.is_some(),
        faults: core::mem::take(&mut compiler.faults),
        words: compiler.finish(),
    }
}

/// The most elements an array gets whose length only its uses say.
fn own_limit(name: &str) -> u32 {
    match name.starts_with("gl_") {
        true => MOST_OWN_ELEMENTS,
        false => 1 << 12,
    }
}

/// Whether `source` is right for `stage`: what `glCompileShader` asks.
///
/// # Errors
/// All that is wrong with it.
pub fn check(
    source: &str,
    stage: Stage,
    options: &Options,
) -> core::result::Result<Unit, Vec<Fault>> {
    let unit = Unit {
        stage,
        source: source.into(),
        options: options.clone(),
    };
    let parsed = parsed(&unit).map_err(|found| alloc::vec![found])?;
    let settings = Settings::default();
    let emitted = emit(stage, core::slice::from_ref(&parsed), None, settings, 0);
    match emitted.faults.is_empty() {
        true => Ok(unit),
        false => Err(emitted.faults),
    }
}

/// Whether numbers of this kind take two components of a slot.
fn is_wide(of: Scalar) -> bool {
    of.width().bits() == 64
}
