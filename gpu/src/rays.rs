//! Structures for rays and the rays themselves, as compute shaders.

use crate::command::{Barrier, BindPoint, Command};
use crate::device::{Device, StepsKey};
use crate::driver::{ComputePipeline, GpuError, MemoryPlace};
use crate::recorder::{Recorder, set_table};
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_shader_compiler::rays::{
    BUILD_BLOCK_BYTES, LAUNCH_GROUP, RAY_TABLE, StructureCopy, StructureKind, given, launch, left,
};

const BLOCK_ALIGNMENT: u64 = 64;

/// A structure for rays to build or to update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StructureBuild {
    pub kind: rays::StructureKind,
    /// The structure to take first and only move, or none to build it anew.
    pub source: Option<u64>,
    pub destination: u64,
    pub scratch: u64,
    pub geometry_count: u32,
    /// The most leaves its memory was measured for.
    pub most_leaves: u32,
}

/// Rays to send, with the tables of shaders: an address, the bytes and those from one record to
/// the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Launch {
    pub ray_generation: u64,
    pub miss: (u64, u32),
    pub hit: (u64, u32),
    pub callable: (u64, u32),
    pub size: LaunchSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchSize {
    Known([u32; 3]),
    /// Three words in memory.
    At(u64),
}

/// A step list and the block it runs with.
struct Job {
    steps: Arc<[Arc<ComputePipeline>]>,
    block: u64,
}

impl Recorder {
    /// Runs jobs side by side: the first steps of all, then the second, with barriers between.
    fn run_jobs(&mut self, jobs: &[Job]) {
        let most = jobs.iter().map(|job| job.steps.len()).max().unwrap_or(0);
        for number in 0..most {
            for job in jobs {
                let Some(step) = job.steps.get(number) else {
                    continue;
                };
                self.commands
                    .push(set_table(RAY_TABLE, job.block, BindPoint::Compute));
                self.commands
                    .push(Command::SetComputePipeline(Arc::clone(step)));
                let arguments = job.block + u64::from(left::STEPS) + number as u64 * 16;
                self.commands.push(match number {
                    0 => Command::Dispatch { groups: [1; 3] },
                    _ => Command::DispatchIndirect { arguments },
                });
            }
            self.commands
                .push(Command::Barrier(Barrier::after_compute()));
        }
        self.restore_compute();
    }

    /// Builds or updates structures. The records of each one's geometries follow each other in
    /// `records`, `rays::geometry::BYTES` each; what only the GPU knows of them is copied from
    /// `ranges`: for each build the address of four words for each geometry, or zero.
    pub fn build_structures(&mut self, builds: &[StructureBuild], records: &[u8], ranges: &[u64]) {
        use eggos_shader_compiler::rays::geometry;
        const RANGE_BYTES: u64 = 16;
        self.attempt(|recorder| {
            let mut jobs = Vec::with_capacity(builds.len());
            let mut next = 0;
            for (number, build) in builds.iter().enumerate() {
                let bytes = build.geometry_count as usize * geometry::BYTES as usize;
                let own = records
                    .get(next..next + bytes)
                    .ok_or(GpuError::Invalid("a build without its geometries"))?;
                next += bytes;
                let place = MemoryPlace::Tables;
                let copied = recorder
                    .scratch
                    .piece(place, bytes.max(4) as u64, BLOCK_ALIGNMENT)?;
                copied.write(0, own);
                if let Some(&range) = ranges.get(number).filter(|&&range| range != 0) {
                    for number in 0..u64::from(build.geometry_count) {
                        let to = number * u64::from(geometry::BYTES) + u64::from(geometry::COUNT);
                        recorder.commands.push(Command::CopyMemory {
                            from: range + number * RANGE_BYTES,
                            to: copied.address() + to,
                            bytes: RANGE_BYTES,
                        });
                    }
                }
                let is_top = build.kind == StructureKind::Top;
                let key = match build.source {
                    Some(_) => StepsKey::Update(is_top),
                    None => StepsKey::Build(is_top),
                };
                let source = build.source.unwrap_or(0);
                let block = recorder.structure_block([build.destination, source])?;
                block.write_address(given::SCRATCH, build.scratch);
                block.write_address(given::GEOMETRIES, copied.address());
                block.write_word(given::GEOMETRY_COUNT, build.geometry_count);
                block.write_word(given::MOST_LEAVES, build.most_leaves);
                jobs.push(Job {
                    steps: recorder.device().own_steps(key)?,
                    block: block.address(),
                });
            }
            if ranges.iter().any(|&range| range != 0) {
                recorder.commands.push(Command::Barrier(Barrier::full()));
            }
            recorder.run_jobs(&jobs);
            Ok(())
        });
    }

    fn structure_block(
        &mut self,
        [destination, source]: [u64; 2],
    ) -> Result<crate::scratch::Piece, GpuError> {
        let block = self.scratch.piece(
            MemoryPlace::Tables,
            BUILD_BLOCK_BYTES.into(),
            BLOCK_ALIGNMENT,
        )?;
        block.write(0, &[0; BUILD_BLOCK_BYTES as usize]);
        block.write_address(given::SELF, block.address());
        block.write_address(given::DESTINATION, destination);
        block.write_address(given::SOURCE, source);
        Ok(block)
    }

    /// Copies a structure, or what a file has of one.
    pub fn copy_structure(&mut self, copy: StructureCopy, from: u64, to: u64) {
        self.attempt(|recorder| {
            let key = StepsKey::CopyStructure(match copy {
                StructureCopy::Whole => 0,
                StructureCopy::Serialise => 1,
                StructureCopy::Deserialise => 2,
            });
            let block = recorder.structure_block([to, from])?;
            let name = recorder.device().serialised_name();
            block.write(given::IDENTIFIER.into(), &name);
            let job = Job {
                steps: recorder.device().own_steps(key)?,
                block: block.address(),
            };
            recorder.run_jobs(&[job]);
            Ok(())
        });
    }

    /// Sends rays with a pipeline of `rays::compile_rays`.
    pub fn trace_rays(&mut self, pipeline: &Arc<ComputePipeline>, sent: &Launch) {
        self.attempt(|recorder| {
            let block = recorder.scratch.piece(
                MemoryPlace::Tables,
                u64::from(launch::BYTES) + 16,
                BLOCK_ALIGNMENT,
            )?;
            block.write(0, &[0; launch::BYTES as usize + 16]);
            block.write_address(launch::RAY_GENERATION, sent.ray_generation);
            for (at, (address, stride)) in [
                (launch::MISS, sent.miss),
                (launch::HIT, sent.hit),
                (launch::CALLABLE, sent.callable),
            ] {
                block.write_address(at, address);
                block.write_word(at + 8, stride);
            }
            recorder.bind_rays_for_compute();
            recorder
                .commands
                .push(set_table(RAY_TABLE, block.address(), BindPoint::Compute));
            recorder
                .commands
                .push(Command::SetComputePipeline(Arc::clone(pipeline)));
            match sent.size {
                LaunchSize::Known(size) => {
                    for (axis, own) in (0..).zip(size) {
                        block.write_word(launch::SIZE + axis * 4, own);
                    }
                    let groups =
                        [0, 1, 2].map(|axis: usize| size[axis].div_ceil(LAUNCH_GROUP[axis]));
                    recorder.commands.push(Command::Dispatch { groups });
                }
                LaunchSize::At(address) => recorder.launch_from_memory(address, block.address())?,
            }
            recorder.restore_compute();
            Ok(())
        });
    }

    /// Sends as many rays as three words in memory say.
    fn launch_from_memory(&mut self, from: u64, block: u64) -> Result<(), GpuError> {
        let steps = self.device().own_steps(StepsKey::SizeLaunch)?;
        let arguments = block + u64::from(launch::BYTES);
        let trace = self.commands.pop();
        let halves = |address: u64| [address as u32, (address >> 32) as u32];
        let own = [halves(from), halves(block), halves(arguments)].concat();
        self.commands
            .push(Command::SetComputePipeline(Arc::clone(&steps[0])));
        self.commands.push(Command::PushConstants {
            point: BindPoint::Compute,
            offset: 0,
            bytes: crate::recorder::words(&own),
        });
        self.commands.push(Command::Dispatch { groups: [1; 3] });
        self.commands.push(Command::Barrier(Barrier::full()));
        self.bind_rays_for_compute();
        self.commands
            .push(set_table(RAY_TABLE, block, BindPoint::Compute));
        self.commands.extend(trace);
        self.commands.push(Command::DispatchIndirect { arguments });
        Ok(())
    }
}

impl Device {
    /// The 32 bytes with which serialised structures say whose they are.
    pub fn serialised_name(&self) -> [u8; 32] {
        const VERSION: u8 = 1;
        let mut name = *b"EggOS structures for rays \0\0\0\0\0\0";
        name[31] = VERSION;
        name
    }
}
