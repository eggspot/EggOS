//! A GPU for tests: memory and one block, and steps that run one after another.

use super::TABLE;
use crate::check::check;
use crate::evaluate::{self, Component, Group, Host, Memory};
use crate::ir::{Shader, Slot, Stage, SystemValue};
use alloc::collections::BTreeMap;

pub(crate) type Vertex = BTreeMap<(Slot, u8), u32>;

pub(crate) struct Gpu {
    pub memory: Vec<u8>,
    /// Where in it the block is.
    pub block: usize,
    group: [u32; 3],
    groups: [u32; 3],
    workgroup: [u32; 3],
    vertex: u32,
    outputs: Vertex,
}

impl Host for Gpu {
    fn read(&mut self, memory: Memory, address: u64, bytes: &mut [u8]) {
        let start = self.place(memory, address);
        bytes.copy_from_slice(&self.memory[start..start + bytes.len()]);
    }

    fn write(&mut self, memory: Memory, address: u64, bytes: &[u8]) {
        let start = self.place(memory, address);
        self.memory[start..start + bytes.len()].copy_from_slice(bytes);
    }

    fn set_output(&mut self, _lane: usize, to: Component, bits: u64) {
        self.outputs.insert((to.slot, to.component), bits as u32);
    }

    fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
        let lane = lane as u32;
        let [across, down, _] = self.workgroup;
        u64::from(match value {
            SystemValue::VertexIndex => self.vertex,
            SystemValue::WorkgroupId(axis) => self.group[usize::from(axis)],
            SystemValue::WorkgroupCount(axis) => self.groups[usize::from(axis)],
            SystemValue::LocalInvocationIndex => lane,
            SystemValue::LocalInvocationId(0) => lane % across,
            SystemValue::LocalInvocationId(1) => lane / across % down,
            SystemValue::LocalInvocationId(_) => lane / across / down,
            other => panic!("{other:?} isn't known in a step"),
        })
    }
}

impl Gpu {
    /// Memory of so many bytes, all zeros, with the block at `block`.
    pub(crate) fn new(bytes: usize, block: usize) -> Self {
        Self {
            memory: vec![0; bytes],
            block,
            group: [0; 3],
            groups: [1; 3],
            workgroup: [1; 3],
            vertex: 0,
            outputs: Vertex::new(),
        }
    }

    fn place(&self, memory: Memory, address: u64) -> usize {
        match memory {
            Memory::Global => address as usize,
            Memory::Table(TABLE) => self.block + address as usize,
            other => panic!("a step doesn't reach {other:?}"),
        }
    }

    pub(crate) fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.memory[at..at + 4].try_into().unwrap())
    }

    pub(crate) fn float(&self, at: usize) -> f32 {
        f32::from_bits(self.word(at))
    }

    pub(crate) fn set(&mut self, at: usize, word: u32) {
        self.memory[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }

    pub(crate) fn set_floats(&mut self, at: usize, floats: &[f32]) {
        for (place, float) in floats.iter().enumerate() {
            self.set(at + place * 4, float.to_bits());
        }
    }

    /// Changes, or reads, the word at a byte of the block.
    pub(crate) fn give(&mut self, at: u32, word: u32) {
        self.set(self.block + at as usize, word);
    }

    pub(crate) fn left(&self, at: u32) -> u32 {
        self.word(self.block + at as usize)
    }

    pub(crate) fn dispatch(&mut self, step: &Shader, groups: [u32; 3]) {
        assert_eq!(step.stage, Stage::Compute);
        self.groups = groups;
        self.workgroup = step.execution.workgroup;
        let lanes = self.workgroup.iter().product::<u32>() as usize;
        let [across, down, deep] = groups;
        for group in 0..across * down * deep {
            self.group = [group % across, group / across % down, group / across / down];
            evaluate::run(step, Group::of(lanes), &[], self).unwrap();
        }
    }

    /// Runs the steps as a driver does, whose counts of groups are at byte `at` of the block.
    pub(crate) fn run(&mut self, steps: &[Shader], at: u32) {
        for (number, step) in steps.iter().enumerate() {
            check(step).unwrap_or_else(|fault| panic!("step {number}: {fault:?}"));
            let groups = match number {
                0 => [1; 3],
                _ => [0, 4, 8].map(|axis| self.left(at + number as u32 * 16 + axis)),
            };
            self.dispatch(step, groups);
        }
    }

    pub(crate) fn shade(&mut self, vertex: &Shader, number: u32) -> Vertex {
        self.vertex = number;
        self.outputs.clear();
        evaluate::run(vertex, Group::of(1), &[], self).unwrap();
        core::mem::take(&mut self.outputs)
    }
}
