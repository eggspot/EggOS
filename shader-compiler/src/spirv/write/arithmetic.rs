//! Arithmetic, and what the host does of it itself.

use super::module::Id;
use super::number::{code, function};
use super::{Host, Writer};
use crate::ir::{Alu, AtomicOperation, SampleKind, Space, Value, Width};
use crate::passes::{Ability, Machine, Offsets};
use crate::spirv::module::decoration;
use alloc::vec::Vec;

impl Host {
    fn has_float(&self, width: Width) -> bool {
        match width {
            Width::W16 => self.small_types,
            Width::W32 => true,
            Width::W64 => self.doubles,
            Width::Bool | Width::W8 => false,
        }
    }

    /// Whether it does `alu` on 8- and 16-bit values kept in 32-bit registers.
    fn does_in_words(alu: Alu, from: Width, to: Width) -> bool {
        match alu {
            Alu::UToU
            | Alu::SToS
            | Alu::Select
            | Alu::And
            | Alu::Or
            | Alu::Xor
            | Alu::IEqual
            | Alu::INotEqual
            | Alu::ULess
            | Alu::UMin
            | Alu::UMax => true,
            Alu::FToF => matches!(
                (from, to),
                (Width::W16, Width::W32) | (Width::W32, Width::W16)
            ),
            _ => false,
        }
    }

    fn does(&self, alu: Alu, from: Width, to: Width) -> bool {
        if from == Width::Bool {
            return matches!(
                alu,
                Alu::Select
                    | Alu::And
                    | Alu::Or
                    | Alu::Xor
                    | Alu::Not
                    | Alu::IEqual
                    | Alu::INotEqual
            );
        }
        if to == Width::Bool && !alu.is_comparison() {
            return false;
        }
        let is_small = |width| matches!(width, Width::W8 | Width::W16);
        if (is_small(from) || is_small(to)) && !self.small_types {
            return Self::does_in_words(alu, from, to);
        }
        match alu {
            Alu::FMulZero | Alu::FLoadExponent | Alu::FSignificand | Alu::FExponent => false,
            Alu::UMulHigh
            | Alu::SMulHigh
            | Alu::BitCount
            | Alu::BitReverse
            | Alu::FindLowest
            | Alu::FindHighest
            | Alu::FindHighestSigned
            | Alu::ExtractUnsigned
            | Alu::ExtractSigned => from == Width::W32,
            Alu::FExp2 | Alu::FLog2 | Alu::FSin | Alu::FCos => {
                from != Width::W64 && self.has_float(from)
            }
            Alu::FToF => self.has_float(from) && self.has_float(to),
            Alu::FToS | Alu::FToU => self.has_float(from),
            Alu::SToF | Alu::UToF => self.has_float(to),
            _ => !alu.is_float() || self.has_float(from),
        }
    }
}

impl Machine for Host {
    fn computes(&self, alu: Alu, from: Width, to: Width) -> Ability {
        let is_left_open = matches!(
            alu,
            Alu::UDiv
                | Alu::URem
                | Alu::SDiv
                | Alu::SRem
                | Alu::ShiftLeft
                | Alu::ShiftRight
                | Alu::ShiftRightSigned
                | Alu::FToS
                | Alu::FToU
                | Alu::ExtractUnsigned
                | Alu::ExtractSigned
        );
        match (self.does(alu, from, to), is_left_open) {
            (false, _) => Ability::No,
            (true, true) => Ability::InRange,
            (true, false) => Ability::Yes,
        }
    }

    fn reaches(&self, space: &Space, width: Width, alignment: u32) -> bool {
        let has_width = match width {
            Width::Bool => false,
            Width::W8 | Width::W16 => self.small_types,
            Width::W32 | Width::W64 => true,
        };
        match space {
            Space::Global | Space::Table(_) => has_width && alignment >= width.bytes(),
            Space::Buffer(_) => true,
            _ => width == Width::W32 && alignment >= 4,
        }
    }

    fn combines(&self, space: &Space, operation: AtomicOperation, _: Width) -> bool {
        match operation {
            _ if *space == Space::Shared => operation_is_whole(operation),
            AtomicOperation::FAdd => self.atomic_float_add,
            AtomicOperation::FMin | AtomicOperation::FMax => self.atomic_float_extremes,
            _ => true,
        }
    }

    fn offsets(&self, kind: SampleKind) -> Offsets {
        Offsets {
            least: -8,
            greatest: 7,
            computed: matches!(kind, SampleKind::Gather(_)),
        }
    }
}

/// The workgroup's memory is an array of integers, so floats there are compared and exchanged.
fn operation_is_whole(operation: AtomicOperation) -> bool {
    !super::memory::is_float(operation)
}

fn float_operation(alu: Alu) -> Option<u16> {
    Some(match alu {
        Alu::FAdd => code::F_ADD,
        Alu::FMul => code::F_MUL,
        Alu::FDiv => code::F_DIV,
        Alu::FNeg => code::F_NEGATE,
        _ => return None,
    })
}

fn float_function(alu: Alu) -> Option<u32> {
    Some(match alu {
        Alu::Fma => function::FMA,
        Alu::FAbs => function::F_ABS,
        Alu::FMin => function::N_MIN,
        Alu::FMax => function::N_MAX,
        Alu::FFloor => function::FLOOR,
        Alu::FCeil => function::CEIL,
        Alu::FTruncate => function::TRUNC,
        Alu::FRoundEven => function::ROUND_EVEN,
        Alu::FFraction => function::FRACT,
        Alu::FSqrt => function::SQRT,
        Alu::FInverseSqrt => function::INVERSE_SQRT,
        Alu::FExp2 => function::EXP2,
        Alu::FLog2 => function::LOG2,
        Alu::FSin => function::SIN,
        Alu::FCos => function::COS,
        _ => return None,
    })
}

fn float_comparison(alu: Alu) -> Option<u16> {
    Some(match alu {
        Alu::FLess => code::F_ORD_LESS_THAN,
        Alu::FLessEqual => code::F_ORD_LESS_THAN_EQUAL,
        Alu::FEqual => code::F_ORD_EQUAL,
        Alu::FNotEqual => code::F_UNORD_NOT_EQUAL,
        _ => return None,
    })
}

fn truth_operation(alu: Alu) -> Option<u16> {
    Some(match alu {
        Alu::And => code::LOGICAL_AND,
        Alu::Or => code::LOGICAL_OR,
        Alu::Xor | Alu::INotEqual => code::LOGICAL_NOT_EQUAL,
        Alu::IEqual => code::LOGICAL_EQUAL,
        Alu::Not => code::LOGICAL_NOT,
        _ => return None,
    })
}

fn integer_operation(alu: Alu) -> Option<u16> {
    Some(match alu {
        Alu::IAdd => code::I_ADD,
        Alu::ISub => code::I_SUB,
        Alu::IMul => code::I_MUL,
        Alu::UDiv => code::U_DIV,
        Alu::SDiv => code::S_DIV,
        Alu::URem => code::U_MOD,
        Alu::SRem => code::S_REM,
        Alu::INeg => code::S_NEGATE,
        Alu::And => code::BITWISE_AND,
        Alu::Or => code::BITWISE_OR,
        Alu::Xor => code::BITWISE_XOR,
        Alu::Not => code::NOT,
        Alu::ShiftLeft => code::SHIFT_LEFT_LOGICAL,
        Alu::ShiftRight => code::SHIFT_RIGHT_LOGICAL,
        Alu::ShiftRightSigned => code::SHIFT_RIGHT_ARITHMETIC,
        Alu::ULess => code::U_LESS_THAN,
        Alu::SLess => code::S_LESS_THAN,
        Alu::IEqual => code::I_EQUAL,
        Alu::INotEqual => code::I_NOT_EQUAL,
        Alu::BitCount => code::BIT_COUNT,
        Alu::BitReverse => code::BIT_REVERSE,
        Alu::ExtractUnsigned => code::BIT_FIELD_U_EXTRACT,
        Alu::ExtractSigned => code::BIT_FIELD_S_EXTRACT,
        Alu::FToS => code::CONVERT_F_TO_S,
        Alu::FToU => code::CONVERT_F_TO_U,
        _ => return None,
    })
}

fn integer_function(alu: Alu) -> Option<u32> {
    Some(match alu {
        Alu::UMin => function::U_MIN,
        Alu::UMax => function::U_MAX,
        Alu::SMin => function::S_MIN,
        Alu::SMax => function::S_MAX,
        Alu::FindLowest => function::FIND_I_LSB,
        Alu::FindHighest => function::FIND_U_MSB,
        Alu::FindHighestSigned => function::FIND_S_MSB,
        _ => return None,
    })
}

impl Writer<'_> {
    fn all_bits(&mut self, values: &[Value]) -> Vec<Id> {
        values.iter().map(|&value| self.bits(value)).collect()
    }

    pub(super) fn all_floats(&mut self, values: &[Value]) -> Vec<Id> {
        values.iter().map(|&value| self.float(value)).collect()
    }

    pub(super) fn extract(&mut self, of: Id, whole: Id, places: &[u32]) -> Id {
        let operands = [&[whole], places].concat();
        self.step(code::COMPOSITE_EXTRACT, of, &operands)
    }

    /// `parts` as one vector of `of`, or the only one of them.
    pub(super) fn compose(&mut self, of: Id, parts: &[Id]) -> Id {
        match *parts {
            [only] => only,
            _ => {
                let vector = self.module.vector(of, parts.len());
                self.step(code::COMPOSITE_CONSTRUCT, vector, parts)
            }
        }
    }

    fn cut(&mut self, id: Id, width: Width) -> Id {
        let word = self.module.word();
        let mask = self.module.constant(width.mask(), Width::W32);
        self.step(code::BITWISE_AND, word, &[id, mask])
    }

    /// The integer `id` of `from` as one of `to`, filled with zeros or with its sign.
    fn resized(&mut self, id: Id, from: Width, to: Width, is_signed: bool) -> Id {
        if from == to {
            return id;
        }
        let [held_from, held_to] = [from, to].map(|width| self.held(width));
        let is_filled = is_signed && to > from;
        let mut id = id;
        if is_filled && held_from != from {
            let word = self.module.word();
            let [first, count] = [0, from.bits()].map(|bits| self.module.word_constant(bits));
            id = self.step(code::BIT_FIELD_S_EXTRACT, word, &[id, first, count]);
        }
        if held_from != held_to {
            let of = self.bits_type(to);
            let opcode = match is_signed {
                true => code::S_CONVERT,
                false => code::U_CONVERT,
            };
            id = self.step(opcode, of, &[id]);
        }
        match held_to != to && (to < from || is_filled) {
            true => self.cut(id, to),
            false => id,
        }
    }

    /// The integer or truth value `value` as 32 bits, filled with zeros or cut.
    pub(super) fn word(&mut self, value: Value) -> Id {
        let id = self.bits(value);
        match self.width(value) {
            Width::Bool => {
                let word = self.module.word();
                let [one, zero] = [1, 0].map(|number| self.module.word_constant(number));
                self.step(code::SELECT, word, &[id, one, zero])
            }
            width => self.resized(id, width, Width::W32, false),
        }
    }

    /// The same with its sign kept.
    pub(super) fn signed_word(&mut self, value: Value) -> Id {
        let id = self.bits(value);
        self.resized(id, self.width(value), Width::W32, true)
    }

    /// Makes `value`, of any width, the 32-bit integer `id`.
    pub(super) fn set_word(&mut self, value: Value, id: Id) {
        let id = match self.width(value) {
            Width::Bool => {
                let truth = self.module.truth();
                let zero = self.module.word_constant(0);
                self.step(code::I_NOT_EQUAL, truth, &[id, zero])
            }
            width => self.resized(id, Width::W32, width, false),
        };
        self.set_bits(value, id);
    }

    fn is_packed_half(&self, width: Width) -> bool {
        width == Width::W16 && !self.host.small_types
    }

    /// The float `value`, of any width, as a 32-bit one.
    pub(super) fn single(&mut self, value: Value) -> Id {
        let width = self.width(value);
        let single = self.module.single();
        if self.is_packed_half(width) {
            let half = self.bits(value);
            let pair = self.module.vector(single, 2);
            let both = self.function(function::UNPACK_HALF2X16, pair, &[half]);
            return self.extract(single, both, &[0]);
        }
        let id = self.float(value);
        match width {
            Width::W32 => id,
            _ => self.step(code::F_CONVERT, single, &[id]),
        }
    }

    /// Makes `value`, a float of any width, the 32-bit float `id`.
    pub(super) fn set_single(&mut self, value: Value, id: Id) {
        let width = self.width(value);
        if self.is_packed_half(width) {
            let zero = self.module.single_constant(0.0);
            let single = self.module.single();
            let both = self.compose(single, &[id, zero]);
            let word = self.module.word();
            let half = self.function(function::PACK_HALF2X16, word, &[both]);
            return self.set_bits(value, half);
        }
        let id = match width {
            Width::W32 => id,
            _ => {
                let of = self.module.float(width);
                self.step(code::F_CONVERT, of, &[id])
            }
        };
        self.set_float(value, id);
    }

    pub(super) fn alu(&mut self, result: Value, alu: Alu, arguments: &[Value], exact: bool) {
        let to = self.width(result);
        let from = self.width(arguments[usize::from(alu == Alu::Select)]);
        if alu.is_float() {
            return self.float_alu(result, alu, arguments, exact);
        }
        if from == Width::Bool
            && let Some(opcode) = truth_operation(alu)
        {
            let of = self.module.truth();
            let arguments = self.all_bits(arguments);
            let id = self.step(opcode, of, &arguments);
            return self.set_bits(result, id);
        }
        let of = self.bits_type(to);
        let id = match alu {
            Alu::Select => {
                let arguments = self.all_bits(arguments);
                self.step(code::SELECT, of, &arguments)
            }
            Alu::FToF => return self.another_float(result, arguments[0]),
            Alu::SToF | Alu::UToF => {
                let opcode = match alu {
                    Alu::SToF => code::CONVERT_S_TO_F,
                    _ => code::CONVERT_U_TO_F,
                };
                let of = self.module.float(to);
                let whole = self.bits(arguments[0]);
                let id = self.step(opcode, of, &[whole]);
                return self.set_float(result, id);
            }
            Alu::FToS | Alu::FToU => {
                let float = self.float(arguments[0]);
                let opcode = integer_operation(alu).unwrap_or(code::CONVERT_F_TO_U);
                self.step(opcode, of, &[float])
            }
            Alu::UToU | Alu::SToS => {
                let id = self.bits(arguments[0]);
                self.resized(id, from, to, alu == Alu::SToS)
            }
            Alu::Low => {
                let id = self.bits(arguments[0]);
                self.resized(id, from, to, false)
            }
            Alu::High => {
                let id = self.bits(arguments[0]);
                let of = self.bits_type(from);
                let half = self.module.word_constant(to.bits());
                let upper = self.step(code::SHIFT_RIGHT_LOGICAL, of, &[id, half]);
                self.resized(upper, from, to, false)
            }
            Alu::Join => self.joined(arguments, from, to),
            Alu::UMulHigh | Alu::SMulHigh => {
                let pair = self.module.pair(of, of);
                let arguments = self.all_bits(arguments);
                let opcode = match alu {
                    Alu::UMulHigh => code::U_MUL_EXTENDED,
                    _ => code::S_MUL_EXTENDED,
                };
                let both = self.step(opcode, pair, &arguments);
                self.extract(of, both, &[1])
            }
            _ => {
                let arguments = self.all_bits(arguments);
                match (integer_operation(alu), integer_function(alu)) {
                    (Some(opcode), _) => self.step(opcode, of, &arguments),
                    (None, Some(function)) => self.function(function, of, &arguments),
                    (None, None) => unreachable!("every operation is written: {alu:?}"),
                }
            }
        };
        self.set_bits(result, id);
    }

    fn joined(&mut self, halves: &[Value], from: Width, to: Width) -> Id {
        let halves = self.all_bits(halves);
        let of = self.bits_type(to);
        if self.held(from) == from {
            let half = self.bits_type(from);
            let both = self.compose(half, &halves);
            return self.step(code::BITCAST, of, &[both]);
        }
        let places = self.module.word_constant(from.bits());
        let upper = self.step(code::SHIFT_LEFT_LOGICAL, of, &[halves[1], places]);
        self.step(code::BITWISE_OR, of, &[halves[0], upper])
    }

    fn another_float(&mut self, result: Value, value: Value) {
        match (self.width(value), self.width(result)) {
            (from, to) if from == to => {
                let id = self.bits(value);
                self.set_bits(result, id);
            }
            (Width::W32, _) => {
                let id = self.float(value);
                self.set_single(result, id);
            }
            (_, Width::W32) => {
                let id = self.single(value);
                self.set_float(result, id);
            }
            (_, to) => {
                let id = self.float(value);
                let of = self.module.float(to);
                let id = self.step(code::F_CONVERT, of, &[id]);
                self.set_float(result, id);
            }
        }
    }

    fn float_alu(&mut self, result: Value, alu: Alu, arguments: &[Value], exact: bool) {
        let width = self.width(arguments[0]);
        let of = self.module.float(width);
        let mut ids = self.all_floats(arguments);
        if let Some(opcode) = float_comparison(alu) {
            let truth = self.module.truth();
            let id = self.step(opcode, truth, &ids);
            return self.set_bits(result, id);
        }
        let constant = |writer: &mut Self, value: f64| {
            let bits = crate::fold::float_bits(value, width);
            writer.module.float_constant(bits, width)
        };
        let id = if let Some(opcode) = float_operation(alu) {
            self.step(opcode, of, &ids)
        } else if let Some(function) = float_function(alu) {
            self.function(function, of, &ids)
        } else if alu == Alu::FSaturate {
            ids.extend([0.0, 1.0].map(|bound| constant(self, bound)));
            self.function(function::N_CLAMP, of, &ids)
        } else {
            let one = constant(self, 1.0);
            self.step(code::F_DIV, of, &[one, ids[0]])
        };
        if alu == Alu::Fma || exact && float_function(alu).is_none() && alu != Alu::FSaturate {
            self.module.decorate(id, decoration::NO_CONTRACTION, &[]);
        }
        self.set_float(result, id);
    }
}
