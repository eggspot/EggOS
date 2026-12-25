//! A GPU as the graphics interfaces above use it: pipelines from shaders in our own form, memory,
//! images and lists of commands.

use crate::builtin::{self, Fetching, Packing, Written};
use crate::cache::ShaderCache;
use crate::driver::{
    ComputePipeline, Driver, Expansion, Facts, Features, GpuError, Memory, MemoryPlace, Moment,
    Native, Queue, RenderParts, RenderPipeline,
};
use crate::format::Format;
use crate::image::Image;
use crate::pipeline::{
    BlendPart, ColourTarget, DepthStencil, Dynamic, Multisampling, Raster,
    RenderPipelineDescription, Shaders, StencilChange, StencilSide,
};
use crate::recorder::Recorder;
use crate::scratch::ScratchPool;
use crate::system::{Lock, System};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_shader_compiler::geometry::{
    Assembly, Expanded, LastDraw, MeshPipeline, Pipeline, after_expansion, expand, expand_mesh,
};
use eggos_shader_compiler::ir::{Kind, Shader, SystemValue, Topology};
use eggos_shader_compiler::passes::{Bounds, lower_buffers, optimise};
use eggos_shader_compiler::rays::{
    StructureCopy, StructureKind, build_steps, copy_steps, lower_ray_queries, update_steps,
};

/// What a shader's accesses past the end of a buffer do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Robustness(pub Bounds);

/// Where the texels of a rectangle come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum BlitSource {
    Image(Fetching),
    Memory(Packing),
}

/// A pipeline of our own that draws a rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct BlitKey {
    pub source: BlitSource,
    pub written: Written,
    pub format: Format,
    pub samples: u32,
}

/// Steps of our own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum StepsKey {
    Build(bool),
    Update(bool),
    CopyStructure(u8),
    TakeArguments,
    SizeLaunch,
    ToMemory(Packing, Fetching),
}

type Steps = Arc<[Arc<ComputePipeline>]>;

/// A GPU, ready to be used by any number of threads.
#[derive(Debug)]
pub struct Device {
    driver: Arc<dyn Driver>,
    cache: ShaderCache,
    scratch: Arc<ScratchPool>,
    blits: Lock<BTreeMap<BlitKey, Arc<RenderPipeline>>>,
    steps: Lock<BTreeMap<StepsKey, Steps>>,
}

/// Writes a shader so that a driver can take it.
fn prepared(shader: &Shader, robustness: Robustness) -> Shader {
    let mut shader = shader.clone();
    lower_ray_queries(&mut shader);
    lower_buffers(&mut shader, robustness.0);
    optimise(&mut shader);
    shader
}

fn wants_primitive_number(fragment: &Shader) -> bool {
    let mut wants = false;
    fragment.body.for_each(&mut |operation| {
        wants |= operation.kind == Kind::System(SystemValue::PrimitiveId);
    });
    wants
}

/// How the vertices of a last draw are put together.
const fn assembly_of(topology: Topology) -> Assembly {
    match topology {
        Topology::Points => Assembly::Points,
        Topology::Lines => Assembly::Lines,
        Topology::LineStrip => Assembly::LineStrip,
        Topology::TriangleStrip => Assembly::TriangleStrip,
        _ => Assembly::Triangles,
    }
}

impl Device {
    pub fn new(driver: Arc<dyn Driver>, system: Arc<dyn System>) -> Self {
        Self {
            cache: ShaderCache::new(system, driver.facts()),
            scratch: Arc::new(ScratchPool::new(Arc::clone(&driver))),
            driver,
            blits: Lock::new(BTreeMap::new()),
            steps: Lock::new(BTreeMap::new()),
        }
    }

    pub fn driver(&self) -> &Arc<dyn Driver> {
        &self.driver
    }

    pub fn facts(&self) -> &Facts {
        self.driver.facts()
    }

    pub fn cache(&self) -> &ShaderCache {
        &self.cache
    }

    pub(crate) fn scratch(&self) -> &Arc<ScratchPool> {
        &self.scratch
    }

    /// Starts a list of commands.
    pub fn record(self: &Arc<Self>) -> Recorder {
        Recorder::new(Arc::clone(self))
    }

    /// Makes a pipeline of a compute shader, whose resources are in tables already.
    ///
    /// # Errors
    /// When the driver can't compile it.
    pub fn compute_pipeline(
        &self,
        shader: &Shader,
        robustness: Robustness,
    ) -> Result<ComputePipeline, GpuError> {
        self.load_compute(&prepared(shader, robustness))
    }

    fn load_compute(&self, shader: &Shader) -> Result<ComputePipeline, GpuError> {
        Ok(ComputePipeline {
            native: self.driver.load_compute_pipeline(shader, &self.cache)?,
            workgroup: shader.execution.workgroup,
        })
    }

    /// Makes a pipeline that draws.
    ///
    /// # Errors
    /// When there is nothing that gives vertices, or the driver can't compile it.
    pub fn render_pipeline(
        &self,
        description: &RenderPipelineDescription<'_>,
        robustness: Robustness,
    ) -> Result<RenderPipeline, GpuError> {
        let shaders = &description.shaders;
        let ready = |shader: Option<&Shader>| shader.map(|shader| prepared(shader, robustness));
        let fragment = match description.raster.discards_all {
            true => None,
            false => ready(shaders.fragment),
        };
        let has_cull_distances = self.facts().features.has(Features::CULL_DISTANCES);
        let rasterises = !description.raster.discards_all;
        if let Some(mesh) = ready(shaders.mesh) {
            let task = ready(shaders.task);
            let expanded = expand_mesh(&MeshPipeline {
                task: task.as_ref(),
                mesh: &mesh,
                rasterises,
                has_cull_distances,
            });
            return self.expanded_pipeline(description, expanded, fragment, Some(task.is_some()));
        }
        let vertex =
            ready(shaders.vertex).ok_or(GpuError::Invalid("a pipeline without vertices"))?;
        let control = ready(shaders.control);
        let evaluation = ready(shaders.evaluation);
        let geometry = ready(shaders.geometry);
        let whole = Pipeline {
            vertex: &vertex,
            control: control.as_ref(),
            evaluation: evaluation.as_ref(),
            geometry: geometry.as_ref(),
            attributes: &description.attributes,
            assembly: description.assembly,
            has_restart: description.has_restart,
            provokes_last: description.raster.provokes_last,
            rasterises,
            gives_primitive_number: fragment.as_ref().is_some_and(wants_primitive_number),
            counts_primitives: false,
            has_cull_distances,
        };
        let has_fans = self.facts().features.has(Features::TRIANGLE_FANS);
        let is_unusual = match description.assembly {
            Assembly::TriangleFan => !has_fans,
            Assembly::LineLoop
            | Assembly::Quads
            | Assembly::QuadStrip
            | Assembly::LinesAdjacency
            | Assembly::LineStripAdjacency
            | Assembly::TrianglesAdjacency
            | Assembly::TriangleStripAdjacency => true,
            _ => false,
        };
        if whole.needs_expansion() || is_unusual {
            return self.expanded_pipeline(description, expand(&whole), fragment, None);
        }
        let state = description.state();
        let native = self.load_render(&vertex, fragment.as_ref(), &state)?;
        Ok(RenderPipeline {
            native: Some(native),
            state,
            expansion: None,
        })
    }

    /// The same pipeline, which also counts its primitives where the program asks for that.
    ///
    /// # Errors
    /// As for [`Device::render_pipeline`].
    pub fn counting_pipeline(
        &self,
        description: &RenderPipelineDescription<'_>,
        robustness: Robustness,
    ) -> Result<RenderPipeline, GpuError> {
        let shaders = &description.shaders;
        let ready = |shader: Option<&Shader>| shader.map(|shader| prepared(shader, robustness));
        let vertex =
            ready(shaders.vertex).ok_or(GpuError::Invalid("a pipeline without vertices"))?;
        let control = ready(shaders.control);
        let evaluation = ready(shaders.evaluation);
        let geometry = ready(shaders.geometry);
        let fragment = ready(shaders.fragment);
        let expanded = expand(&Pipeline {
            vertex: &vertex,
            control: control.as_ref(),
            evaluation: evaluation.as_ref(),
            geometry: geometry.as_ref(),
            attributes: &description.attributes,
            assembly: description.assembly,
            has_restart: description.has_restart,
            provokes_last: description.raster.provokes_last,
            rasterises: !description.raster.discards_all,
            gives_primitive_number: fragment.as_ref().is_some_and(wants_primitive_number),
            counts_primitives: true,
            has_cull_distances: self.facts().features.has(Features::CULL_DISTANCES),
        });
        self.expanded_pipeline(description, expanded, fragment, None)
    }

    /// Loads the steps and the last draw. `tasks` is there for meshes, and says whether task
    /// shaders start them.
    fn expanded_pipeline(
        &self,
        description: &RenderPipelineDescription<'_>,
        expanded: Expanded,
        fragment: Option<Shader>,
        tasks: Option<bool>,
    ) -> Result<RenderPipeline, GpuError> {
        let steps = self.load_steps(expanded.steps)?;
        let mut state = description.state();
        state.attributes.clear();
        state.dynamic = state.dynamic.without(Dynamic::TOPOLOGY | Dynamic::STRIDES);
        let mut expansion = Expansion {
            steps: steps.to_vec(),
            needs: expanded.needs,
            draws: false,
            has_indices: false,
            is_mesh: tasks.is_some(),
            has_tasks: tasks == Some(true),
            assembly: description.assembly,
            has_restart: description.has_restart,
        };
        let native = match expanded.last {
            None => None,
            Some(LastDraw {
                mut vertex,
                topology,
                has_indices,
            }) => {
                optimise(&mut vertex);
                state.assembly = assembly_of(topology);
                state.has_restart = has_indices;
                expansion.draws = true;
                expansion.has_indices = has_indices;
                let fragment = fragment.as_ref().map(after_expansion);
                Some(self.load_render(&vertex, fragment.as_ref(), &state)?)
            }
        };
        Ok(RenderPipeline {
            native,
            state,
            expansion: Some(expansion),
        })
    }

    fn load_render(
        &self,
        vertex: &Shader,
        fragment: Option<&Shader>,
        state: &crate::pipeline::RenderState,
    ) -> Result<Native, GpuError> {
        let parts = RenderParts {
            vertex,
            fragment,
            state,
        };
        self.driver.load_render_pipeline(&parts, &self.cache)
    }

    fn load_steps(&self, shaders: Vec<Shader>) -> Result<Steps, GpuError> {
        shaders
            .into_iter()
            .map(|mut shader| {
                optimise(&mut shader);
                self.load_compute(&shader).map(Arc::new)
            })
            .collect()
    }

    /// Our own pipeline for `key`, made when it is first asked for.
    pub(crate) fn blit_pipeline(&self, key: BlitKey) -> Result<Arc<RenderPipeline>, GpuError> {
        if let Some(known) = self.blits.with(|blits| blits.get(&key).cloned()) {
            return Ok(known);
        }
        let vertex = builtin::rectangle();
        let fragment = match key.source {
            BlitSource::Image(fetching) => fetching.shader(),
            BlitSource::Memory(packing) => builtin::from_memory(packing, key.written),
        };
        let is_depth = key.format.is_depth_or_stencil();
        let stencil = StencilSide {
            on_pass: StencilChange::Replace,
            on_fail: StencilChange::Replace,
            on_depth_fail: StencilChange::Replace,
            read_mask: 0xFF,
            write_mask: 0xFF,
            ..StencilSide::default()
        };
        let writes_stencil = key.written == Written::Stencil;
        let writes_depth = key.written == Written::Depth;
        let description = RenderPipelineDescription {
            shaders: Shaders {
                vertex: Some(&vertex),
                fragment: Some(&fragment),
                ..Shaders::default()
            },
            attributes: Vec::new(),
            assembly: Assembly::TriangleStrip,
            has_restart: false,
            raster: Raster::default(),
            depth_stencil: DepthStencil {
                depth_compare: writes_depth.then_some(crate::image::Compare::Always),
                writes_depth,
                depth_bounds: None,
                stencil: writes_stencil.then_some([stencil; 2]),
            },
            depth_format: is_depth.then_some(key.format),
            multisampling: Multisampling {
                samples: key.samples,
                ..Multisampling::default()
            },
            targets: match is_depth {
                true => Vec::new(),
                false => alloc::vec![Some(ColourTarget {
                    format: key.format,
                    blend: None::<[BlendPart; 2]>,
                    written: 0xF,
                })],
            },
            logic: None,
            blend_constant: Default::default(),
            views: 0,
            dynamic: Dynamic::NONE,
        };
        let made = Arc::new(self.render_pipeline(&description, Robustness::default())?);
        Ok(self
            .blits
            .with(|blits| Arc::clone(blits.entry(key).or_insert(made))))
    }

    /// Our own steps for `key`, made when they are first asked for.
    pub(crate) fn own_steps(&self, key: StepsKey) -> Result<Steps, GpuError> {
        if let Some(known) = self.steps.with(|steps| steps.get(&key).cloned()) {
            return Ok(known);
        }
        let kind = |is_top: bool| match is_top {
            true => StructureKind::Top,
            false => StructureKind::Bottom,
        };
        let shaders = match key {
            StepsKey::Build(is_top) => build_steps(kind(is_top)),
            StepsKey::Update(is_top) => update_steps(kind(is_top)),
            StepsKey::CopyStructure(0) => copy_steps(StructureCopy::Whole),
            StepsKey::CopyStructure(1) => copy_steps(StructureCopy::Serialise),
            StepsKey::CopyStructure(_) => copy_steps(StructureCopy::Deserialise),
            StepsKey::TakeArguments => alloc::vec![builtin::take_arguments()],
            StepsKey::SizeLaunch => alloc::vec![builtin::size_launch()],
            StepsKey::ToMemory(packing, fetching) => {
                alloc::vec![builtin::to_memory(packing, fetching)]
            }
        };
        let made = self.load_steps(shaders)?;
        Ok(self
            .steps
            .with(|steps| Arc::clone(steps.entry(key).or_insert(made))))
    }

    /// Gets memory.
    ///
    /// # Errors
    /// When there isn't enough.
    pub fn allocate(&self, bytes: u64, place: MemoryPlace) -> Result<Memory, GpuError> {
        self.driver.allocate(bytes, place)
    }

    pub fn free(&self, memory: &Memory) {
        self.driver.free(memory);
    }

    /// Makes an image in memory of its own.
    ///
    /// # Errors
    /// When there can be no such image, or not enough memory.
    pub fn image(
        &self,
        description: &crate::image::ImageDescription,
    ) -> Result<(Image, Memory), GpuError> {
        let layout = self
            .driver
            .image_layout(description)
            .ok_or(GpuError::Unsupported("an image of this kind"))?;
        let memory = self.driver.allocate(layout.bytes, MemoryPlace::Local)?;
        let image = Image {
            address: memory.address,
            description: *description,
            layout,
        };
        Ok((image, memory))
    }

    /// Hands lists to a queue, in order.
    ///
    /// # Errors
    /// When the GPU is lost or memory is used up.
    pub fn submit(
        &self,
        queue: Queue,
        lists: &[&crate::recorder::CommandList],
        waits: &[Moment],
        signals: &[Moment],
    ) -> Result<(), GpuError> {
        let natives: Vec<&Native> = lists.iter().map(|list| list.native()).collect();
        self.driver.submit(queue, &natives, waits, signals)
    }
}
