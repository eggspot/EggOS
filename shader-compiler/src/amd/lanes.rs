//! What lanes do together: ask, share, combine and wait for each other.

use super::Generation;
use super::instruction::{Across, AmdInstruction, Details, EXEC, Operand, SCALAR, VECTOR, WHOLE};
use super::opcodes::{Format, Opcode};
use super::select::{Held, Selector, inline, units};
use super::waits::{FOR_LOADS, FOR_SHARED, FOR_STORES};
use crate::evaluate::identity;
use crate::ir::{Combine, Ordered, Results, Scope, Stage, SubgroupOperation, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

const ZERO: Operand = Operand::small(0);
const ALL_LANES: Operand = Operand::small(-1);
const ROW: u32 = 16;

/// The instruction that combines two numbers of `width`.
const fn combining(combine: Combine, width: Width) -> Opcode {
    let is_half = matches!(width, Width::W16);
    match combine {
        Combine::IAdd => Opcode::VAddNcU32,
        Combine::FAdd if is_half => Opcode::VAddF16,
        Combine::FAdd => Opcode::VAddF32,
        Combine::IMul => Opcode::VMulLoU32,
        Combine::FMul if is_half => Opcode::VMulF16,
        Combine::FMul => Opcode::VMulF32,
        Combine::UMin => Opcode::VMinU32,
        Combine::SMin => Opcode::VMinI32,
        Combine::FMin if is_half => Opcode::VMinF16,
        Combine::FMin => Opcode::VMinF32,
        Combine::UMax => Opcode::VMaxU32,
        Combine::SMax => Opcode::VMaxI32,
        Combine::FMax if is_half => Opcode::VMaxF16,
        Combine::FMax => Opcode::VMaxF32,
        Combine::And => Opcode::VAndB32,
        Combine::Or => Opcode::VOrB32,
        Combine::Xor => Opcode::VXorB32,
    }
}

/// Whether scans of values of `width` are done here.
pub(super) const fn has_scan(combine: Combine, width: Width) -> bool {
    match width {
        Width::W32 => true,
        Width::W16 => matches!(
            combine,
            Combine::FAdd | Combine::FMul | Combine::FMin | Combine::FMax
        ),
        _ => false,
    }
}

/// A scan under way: what each lane has so far, in registers of every lane.
struct Scan {
    combine: Combine,
    width: Width,
    total: Register,
    nothing: Operand,
    /// The lanes that run.
    saved: Register,
}

impl Selector<'_> {
    pub(super) fn subgroup(
        &mut self,
        results: Results,
        operation: SubgroupOperation,
        value: Option<Value>,
        index: Option<Value>,
        cluster: u32,
    ) {
        let result = results.first;
        let Some(value) = value else {
            let mask = self.elected();
            self.hold(result, Held::Mask(mask));
            return;
        };
        match operation {
            SubgroupOperation::Elect => {
                let mask = self.elected();
                self.hold(result, Held::Mask(mask));
            }
            SubgroupOperation::All | SubgroupOperation::Any => {
                let is_all = operation == SubgroupOperation::All;
                let mask = self.mask(value);
                let opcode = match is_all {
                    true => self.by_lanes(Opcode::SAndn2B32, Opcode::SAndn2B64),
                    false => self.by_lanes(Opcode::SAndB32, Opcode::SAndB64),
                };
                let (size, exec) = (self.mask_units(), self.exec());
                self.scalar(opcode, size, &[exec.into(), mask.into()]);
                self.hold_condition(result, is_all);
            }
            SubgroupOperation::AllEqual => self.all_equal(result, value),
            SubgroupOperation::BroadcastFirst => {
                let word = self.read_shared(value);
                let register = self.first_lane(word);
                self.keep(result, register);
            }
            SubgroupOperation::Read => match index {
                Some(index) if self.divergence.differs(index) => {
                    let vector = self.read_vector(value);
                    self.for_each_alike(&[index], |this, lanes| {
                        let register = this.lane_of(vector, lanes[0].into());
                        this.keep(result, register);
                    });
                }
                Some(index) => {
                    let vector = self.read_vector(value);
                    let lane = self.read_shared(index);
                    let register = self.lane_of(vector, lane);
                    self.keep(result, register);
                }
                None => self.unsupported("a lane without a number"),
            },
            SubgroupOperation::Ballot => {
                let mask = self.mask(value);
                let and = self.by_lanes(Opcode::SAndB32, Opcode::SAndB64);
                let (size, exec) = (self.mask_units(), self.exec());
                let ballot = self.scalar(and, size, &[mask.into(), exec.into()]);
                for (unit, value) in (0..).zip(results.iter()) {
                    let register = match unit < size {
                        true => ballot.part(unit, 1),
                        false => self.scalar(Opcode::SMovB32, 1, &[ZERO]),
                    };
                    self.keep(value, register);
                }
            }
            SubgroupOperation::Reduce(combine) => {
                self.reduce(result, combine, value, cluster);
            }
            SubgroupOperation::InclusiveScan(combine) => {
                let scan = self.start_scan(combine, value);
                self.combine_up(&scan);
                self.end_scan(result, &scan);
            }
            SubgroupOperation::ExclusiveScan(combine) => {
                let mut scan = self.start_scan(combine, value);
                scan.total = self.moved_up(&scan);
                self.combine_up(&scan);
                self.end_scan(result, &scan);
            }
            SubgroupOperation::QuadSwapHorizontal => self.in_quad(result, value, [1, 0, 3, 2]),
            SubgroupOperation::QuadSwapVertical => self.in_quad(result, value, [2, 3, 0, 1]),
            SubgroupOperation::QuadSwapDiagonal => self.in_quad(result, value, [3, 2, 1, 0]),
            SubgroupOperation::QuadRead => {
                let lane = index.and_then(|index| self.known[index.index()]);
                match lane {
                    Some(lane) => self.in_quad(result, value, [lane as u16 & 3; 4]),
                    None => self.unsupported("a pixel of the quad chosen while running"),
                }
            }
        }
    }

    /// The first lane that runs, alone.
    fn elected(&mut self) -> Register {
        let find = self.by_lanes(Opcode::SFf1I32B32, Opcode::SFf1I32B64);
        let shift = self.by_lanes(Opcode::SLshlB32, Opcode::SLshlB64);
        let (size, exec) = (self.mask_units(), self.exec());
        let first = self.scalar(find, 1, &[exec.into()]);
        self.scalar(shift, size, &[Operand::small(1), first.into()])
    }

    fn all_equal(&mut self, result: Value, value: Value) {
        let words = self.words(value);
        let (size, exec) = (self.mask_units(), self.exec());
        let or = self.by_lanes(Opcode::SOrB32, Opcode::SOrB64);
        let mut differing: Option<Register> = None;
        for word in words {
            let vector = self.to_vector(word);
            let first = self.first_lane(vector.into());
            let operands = [first.into(), vector.into()];
            let differs = self.compare(Opcode::VCmpNeU32, &operands, Details::NONE);
            differing = Some(match differing {
                None => differs,
                Some(before) => self.scalar(or, size, &[before.into(), differs.into()]),
            });
        }
        let Some(differing) = differing else {
            return;
        };
        let and = self.by_lanes(Opcode::SAndB32, Opcode::SAndB64);
        self.scalar(and, size, &[differing.into(), exec.into()]);
        self.hold_condition(result, true);
    }

    /// What lane `lane` has in `vector`.
    fn lane_of(&mut self, vector: Register, lane: Operand) -> Register {
        let words: Vec<Operand> = (0..vector.size)
            .map(|unit| {
                let operands = [vector.part(unit, 1).into(), lane];
                self.scalar(Opcode::VReadlaneB32, 1, &operands).into()
            })
            .collect();
        match words[..] {
            [Operand::Register(only)] => only,
            _ => self.join(SCALAR, &words),
        }
    }

    /// What the lanes named have, for each lane of a quad.
    fn in_quad(&mut self, result: Value, value: Value, lanes: [u16; 4]) {
        let vector = self.read_vector(value);
        let details = Details {
            across: Some(Across::quad(lanes)),
            ..Details::NONE
        };
        let words: Vec<Operand> = (0..units(self.width(value)))
            .map(|unit| {
                let operands = [vector.part(unit, 1).into()];
                self.compute(Opcode::VMovB32, VECTOR, 1, &operands, details)
                    .into()
            })
            .collect();
        let register = match words[..] {
            [Operand::Register(only)] => only,
            _ => self.join(VECTOR, &words),
        };
        self.keep(result, register);
    }

    /// Writes one instruction's result over a register of every lane.
    fn over(&mut self, opcode: Opcode, to: Register, operands: &[Operand], across: Option<Across>) {
        self.emit(AmdInstruction {
            details: Details {
                across,
                is_updated: true,
                ..Details::NONE
            },
            ..AmdInstruction::new(opcode, Some(to), operands)
        });
    }

    fn start_scan(&mut self, combine: Combine, value: Value) -> Scan {
        let width = self.width(value);
        let bits = identity(combine, width);
        let nothing = inline(bits, Width::W32).unwrap_or(Operand::Literal(bits as u32));
        let given = self.read(value);
        let exec = self.exec();
        let saved = self.saved(exec);
        self.set_exec(ALL_LANES);
        let total = self.compute(Opcode::VMovB32, WHOLE, 1, &[nothing], Details::NONE);
        self.set_exec(saved.into());
        self.over(Opcode::VMovB32, total, &[given], None);
        self.set_exec(ALL_LANES);
        Scan {
            combine,
            width,
            total,
            nothing,
            saved,
        }
    }

    fn end_scan(&mut self, result: Value, scan: &Scan) {
        self.set_exec(scan.saved.into());
        let register = self.vector(Opcode::VMovB32, 1, &[scan.total.into()]);
        self.keep(result, register);
    }

    /// Combines each lane's total with that of the lane `across` names.
    fn combine_across(&mut self, scan: &Scan, across: Across) {
        let opcode = combining(scan.combine, scan.width);
        let total = Operand::from(scan.total);
        let is_direct = opcode.format() == Format::Vop2
            && !(opcode.row().is_half && !self.is_before(Generation::Gfx11));
        if is_direct {
            self.over(opcode, scan.total, &[total, total], Some(across));
            return;
        }
        let other = self.compute(Opcode::VMovB32, WHOLE, 1, &[scan.nothing], Details::NONE);
        self.over(Opcode::VMovB32, other, &[total], Some(across));
        self.over(opcode, scan.total, &[other.into(), total], None);
    }

    /// Only runs the lanes of `rows`, a bit each.
    fn run_rows(&mut self, rows: u32) {
        for unit in 0..self.mask_units() {
            let two = rows >> (2 * u32::from(unit)) & 3;
            let mask = (two & 1) * 0xFFFF | (two >> 1) * 0xFFFF_0000;
            let mask = super::glue::word(mask);
            self.push(AmdInstruction::new(
                Opcode::SMovB32,
                Some(EXEC.part(unit, 1)),
                &[mask],
            ));
        }
    }

    /// Combines each lane's total with those of all before it.
    fn combine_up(&mut self, scan: &Scan) {
        for count in [1, 2, 4, 8] {
            self.combine_across(scan, Across::up(count));
        }
        let opcode = combining(scan.combine, scan.width);
        for row in 1..self.lanes() / ROW {
            let last = Operand::small((row * ROW - 1) as i16);
            let before = self.scalar(Opcode::VReadlaneB32, 1, &[scan.total.into(), last]);
            self.run_rows(1 << row);
            let operands = [before.into(), scan.total.into()];
            self.over(opcode, scan.total, &operands, None);
        }
        self.set_exec(ALL_LANES);
    }

    /// Each lane's total from the lane before it, and nothing for the first.
    fn moved_up(&mut self, scan: &Scan) -> Register {
        let moved = self.compute(Opcode::VMovB32, WHOLE, 1, &[scan.nothing], Details::NONE);
        self.over(
            Opcode::VMovB32,
            moved,
            &[scan.total.into()],
            Some(Across::up(1)),
        );
        for row in 1..self.lanes() / ROW {
            let first = row * ROW;
            let last = Operand::small(first as i16 - 1);
            let before = self.scalar(Opcode::VReadlaneB32, 1, &[scan.total.into(), last]);
            let operands = [before.into(), Operand::small(first as i16)];
            self.over(Opcode::VWritelaneB32, moved, &operands, None);
        }
        moved
    }

    fn reduce(&mut self, result: Value, combine: Combine, value: Value, cluster: u32) {
        let lanes = self.lanes();
        if cluster == 1 {
            let register = self.read_vector(value);
            self.keep(result, register);
            return;
        }
        let scan = self.start_scan(combine, value);
        if cluster == 0 || cluster >= lanes {
            self.combine_up(&scan);
            let last = Operand::small(lanes as i16 - 1);
            let total = self.scalar(Opcode::VReadlaneB32, 1, &[scan.total.into(), last]);
            self.set_exec(scan.saved.into());
            self.keep(result, total);
            return;
        }
        let steps = [
            (2, Across::quad([1, 0, 3, 2])),
            (4, Across::quad([2, 3, 0, 1])),
            (8, Across::HALF_ROW_MIRROR),
            (16, Across::ROW_MIRROR),
        ];
        for (size, across) in steps {
            if cluster >= size {
                self.combine_across(&scan, across);
            }
        }
        if cluster > ROW {
            let opcode = combining(combine, scan.width);
            for pair in 0..lanes / (2 * ROW) {
                let rows = [2 * pair, 2 * pair + 1].map(|row| {
                    let lane = Operand::small((row * ROW) as i16);
                    self.scalar(Opcode::VReadlaneB32, 1, &[scan.total.into(), lane])
                });
                self.run_rows(3 << (2 * pair));
                self.over(Opcode::VMovB32, scan.total, &[rows[0].into()], None);
                let operands = [rows[1].into(), scan.total.into()];
                self.over(opcode, scan.total, &operands, None);
            }
        }
        self.end_scan(result, &scan);
    }

    pub(super) fn wait_for_memory(&mut self, kinds: i32) {
        self.push(AmdInstruction {
            details: Details::number(kinds),
            ..AmdInstruction::new(Opcode::PWaitMemory, None, &[])
        });
    }

    /// Waits until every wave of the workgroup is here.
    pub(super) fn meet_workgroup(&mut self) {
        if self.is_before(Generation::Gfx12) {
            self.push(AmdInstruction::new(Opcode::SBarrier, None, &[]));
            return;
        }
        self.push(AmdInstruction::new(
            Opcode::SBarrierSignal,
            None,
            &[ALL_LANES],
        ));
        self.push(AmdInstruction {
            details: Details::number(-1),
            ..AmdInstruction::new(Opcode::SBarrierWait, None, &[])
        });
    }

    pub(super) fn barrier(&mut self, execution: Option<Scope>, memory: Scope, ordered: Ordered) {
        let is_far = ordered.buffers || ordered.images;
        let mut kinds = 0;
        if is_far {
            kinds |= FOR_LOADS | FOR_STORES;
        }
        if ordered.shared {
            kinds |= FOR_SHARED;
        }
        if kinds != 0 && memory != Scope::Invocation {
            self.wait_for_memory(kinds);
        }
        let [across, down, deep] = self.shader.execution.workgroup;
        let is_together = matches!(
            execution,
            Some(Scope::Workgroup | Scope::QueueFamily | Scope::Device)
        );
        let has_others = across * down * deep > self.lanes();
        if is_together && has_others && self.shader.stage == Stage::Compute {
            self.meet_workgroup();
        }
        if is_far && matches!(memory, Scope::QueueFamily | Scope::Device) {
            self.forget_caches();
        }
    }

    /// The fragment stops counting, where `condition` holds.
    pub(super) fn demote(&mut self, condition: Option<Value>) {
        let Some(live) = self.live else {
            self.unsupported("fragments given up outside a fragment shader");
            return;
        };
        let (size, exec) = (self.mask_units(), self.exec());
        let gone = match condition {
            None => exec,
            Some(condition) => {
                let mask = self.mask(condition);
                let and = self.by_lanes(Opcode::SAndB32, Opcode::SAndB64);
                self.scalar(and, size, &[mask.into(), exec.into()])
            }
        };
        let and_not = self.by_lanes(Opcode::SAndn2B32, Opcode::SAndn2B64);
        self.push(AmdInstruction::new(
            and_not,
            Some(live),
            &[live.into(), gone.into()],
        ));
        if self.flow.is_straight() {
            self.drop_finished_quads(live);
        }
    }

    /// Starts or ends the part that fragments of one place run in the order of their
    /// primitives: the hardware lets the next in once this wave's colours are out.
    pub(super) fn ordered_part(&mut self, is_start: bool) {
        if !is_start {
            self.wait_for_memory(FOR_LOADS | FOR_STORES);
            return;
        }
        let event = match self.is_before(Generation::Gfx12) {
            true => 0,
            false => 2,
        };
        self.push(AmdInstruction {
            details: Details::number(event),
            ..AmdInstruction::new(Opcode::SWaitEvent, None, &[])
        });
    }
}
