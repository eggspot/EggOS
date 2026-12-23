use super::*;
use crate::check::check;
use crate::evaluate::{
    Component, Group, Host, InputAt, Memory, compute_words, read_word, run, write_word,
};
use crate::fold::{float_value, fold};
use crate::ir::{Access, LocalArray, Stage};

/// Adds, multiplies and compares 32-bit numbers, and little else.
struct Bare;

/// The same with doubles that add, multiply and compare.
struct WithDoubles;

fn has_bare(alu: Alu, from: Width, to: Width) -> bool {
    let is_small = |width| matches!(width, Width::W8 | Width::W16 | Width::W32);
    match alu {
        Alu::UToU | Alu::SToS => is_small(from) && is_small(to),
        Alu::FToF => matches!(
            (from, to),
            (Width::W16, Width::W32) | (Width::W32, Width::W16)
        ),
        Alu::And | Alu::Or | Alu::Xor | Alu::Not | Alu::Select if from == Width::Bool => true,
        Alu::IEqual | Alu::INotEqual if from == Width::Bool => true,
        Alu::IAdd
        | Alu::IMul
        | Alu::And
        | Alu::Or
        | Alu::Xor
        | Alu::Not
        | Alu::ShiftLeft
        | Alu::ShiftRight
        | Alu::ShiftRightSigned
        | Alu::ULess
        | Alu::SLess
        | Alu::IEqual
        | Alu::INotEqual
        | Alu::Select
        | Alu::FAdd
        | Alu::FMul
        | Alu::Fma
        | Alu::FLess
        | Alu::FLessEqual
        | Alu::FEqual
        | Alu::FNotEqual
        | Alu::FReciprocal
        | Alu::FInverseSqrt
        | Alu::FExp2
        | Alu::FLog2
        | Alu::FSin
        | Alu::FCos
        | Alu::FToS
        | Alu::FToU
        | Alu::SToF
        | Alu::UToF => from == Width::W32 && matches!(to, Width::W32 | Width::Bool),
        _ => false,
    }
}

fn is_guarded(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::ShiftLeft
            | Alu::ShiftRight
            | Alu::ShiftRightSigned
            | Alu::FToS
            | Alu::FToU
            | Alu::UDiv
            | Alu::URem
            | Alu::SDiv
            | Alu::SRem
    )
}

fn ability(has: bool, alu: Alu) -> Ability {
    match (has, is_guarded(alu)) {
        (false, _) => Ability::No,
        (true, true) => Ability::InRange,
        (true, false) => Ability::Yes,
    }
}

fn reaches_words(space: &Space, width: Width, alignment: u32) -> bool {
    matches!(space, Space::Buffer(_)) || width == Width::W32 && alignment >= 4
}

fn combines_integers(operation: AtomicOperation) -> bool {
    !matches!(
        operation,
        AtomicOperation::FAdd | AtomicOperation::FMin | AtomicOperation::FMax
    )
}

impl Machine for Bare {
    fn computes(&self, alu: Alu, from: Width, to: Width) -> Ability {
        ability(has_bare(alu, from, to), alu)
    }

    fn reaches(&self, space: &Space, width: Width, alignment: u32) -> bool {
        reaches_words(space, width, alignment)
    }

    fn combines(&self, _: &Space, operation: AtomicOperation, width: Width) -> bool {
        width == Width::W32 && combines_integers(operation)
    }
}

impl Machine for WithDoubles {
    fn computes(&self, alu: Alu, from: Width, to: Width) -> Ability {
        let is_double = match alu {
            Alu::FToF => matches!(
                (from, to),
                (Width::W64, Width::W32) | (Width::W32, Width::W64)
            ),
            Alu::FToS | Alu::FToU => from == Width::W64 && to == Width::W32,
            Alu::SToF | Alu::UToF => from == Width::W32 && to == Width::W64,
            Alu::FAdd | Alu::FMul | Alu::Fma | Alu::FLess | Alu::FEqual | Alu::FNotEqual => {
                from == Width::W64
            }
            Alu::UDiv | Alu::URem | Alu::SDiv | Alu::SRem => from == Width::W32,
            _ => false,
        };
        ability(is_double || has_bare(alu, from, to), alu)
    }

    fn reaches(&self, space: &Space, width: Width, alignment: u32) -> bool {
        let is_part = matches!(space, Space::Shared) && alignment >= width.bytes();
        is_part && width != Width::Bool || reaches_words(space, width, alignment)
    }
}

/// Fails when `shader` does something `machine` doesn't.
fn assert_only_what_is_there(shader: &Shader, machine: &dyn Machine) {
    assert_eq!(check(shader), Ok(()));
    shader
        .body
        .for_each(&mut |operation| match &operation.kind {
            Kind::Alu {
                alu: Alu::Join | Alu::Low | Alu::High,
                ..
            } => {}
            Kind::Alu { alu, arguments, .. } => {
                let place = usize::from(*alu == Alu::Select);
                let from = shader.width(arguments.as_slice()[place]);
                let to = shader.width(operation.results.first);
                assert_ne!(
                    machine.computes(*alu, from, to),
                    Ability::No,
                    "{alu:?} from {from:?} to {to:?}"
                );
            }
            Kind::Read {
                space, alignment, ..
            } => {
                let widths: Vec<Width> = operation
                    .results
                    .iter()
                    .map(|value| shader.width(value))
                    .collect();
                assert!(
                    widths
                        .iter()
                        .all(|&width| machine.reaches(space, width, *alignment)),
                    "a read of {widths:?} at {alignment} in {space:?}"
                );
            }
            Kind::Atomic {
                space,
                operation,
                value,
                ..
            } => assert!(machine.combines(space, *operation, shader.width(*value))),
            _ => {}
        });
}

fn given(builder: &mut Builder, place: u32, width: Width) -> Value {
    let low = read_word(builder, 2 * place);
    match width {
        Width::Bool => {
            let one = builder.integer(1);
            let lowest = builder.alu(Alu::And, &[low, one]);
            builder.is_nonzero(lowest)
        }
        Width::W64 => {
            let high = read_word(builder, 2 * place + 1);
            builder.alu(Alu::Join, &[low, high])
        }
        Width::W32 => low,
        _ => builder.alu_to(Alu::UToU, &[low], width),
    }
}

fn take(builder: &mut Builder, place: u32, value: Value) {
    let halves = match builder.width(value) {
        Width::W64 => [Alu::Low, Alu::High].map(|alu| builder.alu(alu, &[value])),
        Width::Bool => {
            let [one, zero] = [1, 0].map(|number| builder.integer(number));
            [builder.select(value, one, zero), zero]
        }
        Width::W32 => [value, builder.integer(0)],
        _ => [
            builder.alu_to(Alu::UToU, &[value], Width::W32),
            builder.integer(0),
        ],
    };
    for (half, value) in (0..).zip(halves) {
        write_word(builder, 2 * place + half, value);
    }
}

/// The widths of `alu`'s arguments when it works on `width`.
fn argument_widths(alu: Alu, width: Width) -> Vec<Width> {
    match alu {
        Alu::Select => vec![Width::Bool, width, width],
        Alu::ShiftLeft | Alu::ShiftRight | Alu::ShiftRightSigned | Alu::FLoadExponent => {
            vec![width, Width::W32]
        }
        Alu::ExtractUnsigned | Alu::ExtractSigned => vec![width, Width::W32, Width::W32],
        _ => vec![width; alu.arity()],
    }
}

struct Trial {
    shader: Shader,
    alu: Alu,
    widths: Vec<Width>,
    to: Width,
}

impl Trial {
    fn new(alu: Alu, width: Width, to: Option<Width>, machine: &dyn Machine) -> Self {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let widths = argument_widths(alu, width);
        let arguments: Vec<Value> = (0..)
            .zip(&widths)
            .map(|(place, &width)| given(&mut builder, place, width))
            .collect();
        let to = to.unwrap_or_else(|| builder.natural_width(alu, &arguments));
        let value = builder.alu_to(alu, &arguments, to);
        take(&mut builder, 0, value);
        let mut shader = builder.finish();
        lower(&mut shader, machine);
        assert_only_what_is_there(&shader, machine);
        Self {
            shader,
            alu,
            widths,
            to,
        }
    }

    fn compute(&self, arguments: &[u64]) -> (u64, u64) {
        let words: Vec<u32> = arguments
            .iter()
            .flat_map(|&bits| [bits as u32, (bits >> 32) as u32])
            .collect();
        let found = compute_words(&self.shader, &words, 2);
        let known: Vec<(u64, Width)> = arguments
            .iter()
            .zip(&self.widths)
            .map(|(&bits, &width)| (bits & width.mask(), width))
            .collect();
        let found = u64::from(found[1]) << 32 | u64::from(found[0]);
        (found, fold(self.alu, &known, self.to))
    }

    /// Runs it on `arguments`; `error` is how far off a float may be, as a part of itself.
    fn assert(&self, arguments: &[u64], error: f64) {
        let (found, expected) = self.compute(arguments);
        if found == expected {
            return;
        }
        let is_float = matches!(self.alu, Alu::FToF | Alu::SToF | Alu::UToF)
            || self.alu.is_float() && self.to != Width::Bool && self.alu != Alu::FExponent;
        assert!(
            is_float,
            "{:?} of {arguments:x?} is {expected:x}, not {found:x}",
            self.alu
        );
        let [found_float, expected_float] =
            [found, expected].map(|bits| float_value(bits, self.to));
        let least = float_value(1, self.to);
        let is_near = (found_float - expected_float).abs()
            <= error * expected_float.abs() + if error > 0.0 { 2.0 * least } else { 0.0 };
        assert!(
            is_near || found_float.is_nan() && expected_float.is_nan(),
            "{:?} of {arguments:x?} is {expected_float:e}, not {found_float:e}",
            self.alu
        );
    }
}

/// Numbers that look arbitrary but are the same each time.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn special(width: Width) -> Vec<u64> {
    let all = width.mask();
    let mut bits = vec![0, 1, 2, 3, 7, all, all - 1, all >> 1, (all >> 1) + 1];
    if matches!(width, Width::W16 | Width::W32 | Width::W64) {
        for value in [
            1.0,
            -1.0,
            0.5,
            1.5,
            -2.5,
            3.75,
            100.0,
            f64::INFINITY,
            f64::NAN,
        ] {
            bits.push(crate::fold::float_bits(value, width));
        }
        let fraction = floats::Format::of(width).fraction;
        bits.push((1 << fraction) - 1);
        bits.push(1 << fraction);
        bits.push(crate::fold::float_bits(f64::NEG_INFINITY, width));
        bits.push(floats::Format::of(width).infinity() - 1);
    }
    bits
}

/// Every pair of special arguments, then arbitrary ones.
fn arguments(widths: &[Width]) -> Vec<Vec<u64>> {
    let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
    let lists: Vec<Vec<u64>> = widths.iter().map(|&width| special(width)).collect();
    let mut all = Vec::new();
    let second = lists.get(1).cloned().unwrap_or_else(|| vec![0]);
    for &a in &lists[0] {
        for &b in &second {
            let mut one = vec![a, b];
            if let Some(third) = lists.get(2) {
                one.push(third[numbers.next() as usize % third.len()]);
            }
            one.truncate(widths.len());
            all.push(one);
        }
    }
    for round in 0..200 {
        let near = numbers.next();
        all.push(
            widths
                .iter()
                .map(|width| {
                    let bits = match round % 2 {
                        0 => numbers.next(),
                        _ => near ^ numbers.next() >> 50,
                    };
                    bits >> (64 - width.bits())
                })
                .collect(),
        );
    }
    all
}

const INTEGER: [Alu; 32] = [
    Alu::Select,
    Alu::IAdd,
    Alu::ISub,
    Alu::IMul,
    Alu::UMulHigh,
    Alu::SMulHigh,
    Alu::UDiv,
    Alu::SDiv,
    Alu::URem,
    Alu::SRem,
    Alu::INeg,
    Alu::And,
    Alu::Or,
    Alu::Xor,
    Alu::Not,
    Alu::ShiftLeft,
    Alu::ShiftRight,
    Alu::ShiftRightSigned,
    Alu::UMin,
    Alu::UMax,
    Alu::SMin,
    Alu::SMax,
    Alu::ULess,
    Alu::SLess,
    Alu::IEqual,
    Alu::INotEqual,
    Alu::BitCount,
    Alu::BitReverse,
    Alu::FindLowest,
    Alu::FindHighest,
    Alu::FindHighestSigned,
    Alu::ExtractUnsigned,
];

/// What is right to the last bit, whatever computes it.
const EXACT_FLOAT: [Alu; 18] = [
    Alu::FAdd,
    Alu::FMul,
    Alu::FMulZero,
    Alu::FNeg,
    Alu::FAbs,
    Alu::FSaturate,
    Alu::FMin,
    Alu::FMax,
    Alu::FFloor,
    Alu::FCeil,
    Alu::FTruncate,
    Alu::FRoundEven,
    Alu::FFraction,
    Alu::FSignificand,
    Alu::FExponent,
    Alu::FLess,
    Alu::FLessEqual,
    Alu::FEqual,
];

#[test]
fn integers_of_every_width_come_from_those_of_32_bits() {
    let widths = [Width::W8, Width::W16, Width::W32, Width::W64];
    for alu in INTEGER.into_iter().chain([Alu::ExtractSigned]) {
        for width in widths {
            let trial = Trial::new(alu, width, None, &Bare);
            for arguments in arguments(&trial.widths) {
                trial.assert(&arguments, 0.0);
            }
        }
    }
}

#[test]
fn floats_of_every_width_come_from_those_of_32_bits() {
    for alu in EXACT_FLOAT.into_iter().chain([Alu::FNotEqual]) {
        for width in [Width::W16, Width::W32, Width::W64] {
            let trial = Trial::new(alu, width, None, &Bare);
            for arguments in arguments(&trial.widths) {
                trial.assert(&arguments, 0.0);
            }
        }
    }
}

#[test]
fn doubles_without_hardware_are_rounded_once() {
    for alu in [Alu::Fma, Alu::FDiv, Alu::FReciprocal, Alu::FSqrt] {
        let trial = Trial::new(alu, Width::W64, None, &Bare);
        for arguments in arguments(&trial.widths) {
            trial.assert(&arguments, 0.0);
        }
    }
}

#[test]
fn a_hidden_bit_of_a_product_decides_a_fused_sum() {
    let trial = Trial::new(Alu::Fma, Width::W64, None, &Bare);
    let near_one = 1.0 + f64::EPSILON;
    for (a, b, c) in [
        (near_one, near_one, -1.0),
        (near_one, near_one, -near_one),
        (near_one, 1.0 - f64::EPSILON, -1.0),
        (3.0, 1.0 / 3.0, -1.0),
        (1e200, 1e200, f64::NEG_INFINITY),
        (1e-200, 1e-200, 1.0),
        (1e-200, -1e-200, 1.0),
        (0.0, -5.0, 0.0),
        (2.0, 2.0, -4.0),
    ] {
        trial.assert(&[a, b, c].map(f64::to_bits), 0.0);
    }
}

#[test]
fn approximate_functions_stay_near() {
    let machines: [&dyn Machine; 2] = [&Bare, &WithDoubles];
    for machine in machines {
        for (alu, width, error) in [
            (Alu::FDiv, Width::W16, 1e-3),
            (Alu::FDiv, Width::W32, 4e-7),
            (Alu::FDiv, Width::W64, 1e-15),
            (Alu::FReciprocal, Width::W64, 1e-15),
            (Alu::FSqrt, Width::W16, 1e-3),
            (Alu::FSqrt, Width::W32, 4e-7),
            (Alu::FSqrt, Width::W64, 1e-15),
            (Alu::FInverseSqrt, Width::W64, 1e-15),
            (Alu::FLoadExponent, Width::W16, 1e-3),
            (Alu::FLoadExponent, Width::W32, 4e-7),
            (Alu::FLoadExponent, Width::W64, 1e-15),
        ] {
            let trial = Trial::new(alu, width, None, machine);
            let least = float_value(1 << floats::Format::of(width).fraction, width);
            for arguments in arguments(&trial.widths) {
                let divisor = float_value(arguments[arguments.len() - 1] & width.mask(), width);
                let has_small_divisor = divisor.abs() < least && divisor != 0.0;
                if alu == Alu::FDiv && width == Width::W32 && has_small_divisor {
                    continue;
                }
                trial.assert(&arguments, error);
            }
        }
    }
}

#[test]
fn functions_of_doubles_are_as_near_as_single_floats() {
    for alu in [Alu::FExp2, Alu::FLog2, Alu::FSin, Alu::FCos] {
        for width in [Width::W16, Width::W64] {
            let trial = Trial::new(alu, width, None, &Bare);
            for value in [0.3, 1.25, 2.0, 7.5] {
                trial.assert(&[crate::fold::float_bits(value, width)], 2e-3);
            }
        }
    }
}

#[test]
fn doubles_that_only_add_and_multiply_are_whole_again() {
    for alu in EXACT_FLOAT.into_iter().chain([Alu::FNotEqual]) {
        let trial = Trial::new(alu, Width::W64, None, &WithDoubles);
        for arguments in arguments(&trial.widths) {
            trial.assert(&arguments, 0.0);
        }
    }
}

#[test]
fn numbers_keep_their_value_in_another_width() {
    let whole = [Width::Bool, Width::W8, Width::W16, Width::W32, Width::W64];
    let floats = [Width::W16, Width::W32, Width::W64];
    let machines: [&dyn Machine; 2] = [&Bare, &WithDoubles];
    for machine in machines {
        let mut pairs = Vec::new();
        for from in whole {
            for to in whole {
                pairs.extend([(Alu::UToU, from, to), (Alu::SToS, from, to)]);
            }
            for float in floats {
                pairs.extend([(Alu::UToF, from, float), (Alu::SToF, from, float)]);
                if from != Width::Bool {
                    pairs.extend([(Alu::FToU, float, from), (Alu::FToS, float, from)]);
                }
            }
        }
        for from in floats {
            pairs.extend(floats.map(|to| (Alu::FToF, from, to)));
        }
        for (alu, from, to) in pairs {
            let trial = Trial::new(alu, from, Some(to), machine);
            let is_through_single = alu == Alu::FToF && from == Width::W64 && to == Width::W16;
            let error = if is_through_single { 1e-3 } else { 0.0 };
            for arguments in arguments(&trial.widths) {
                trial.assert(&arguments, error);
            }
        }
    }
}

/// What `shader` computes from `words` before and after it is lowered for `machine`.
fn assert_same_words(shader: &Shader, machine: &dyn Machine, words: &[u32], count: usize) {
    let expected = compute_words(shader, words, count);
    let mut lowered = shader.clone();
    lower(&mut lowered, machine);
    assert_only_what_is_there(&lowered, machine);
    assert_eq!(compute_words(&lowered, words, count), expected);
}

#[test]
fn memory_of_whole_words_holds_values_anywhere() {
    let layouts: [&[Width]; 6] = [
        &[Width::W8],
        &[Width::W16, Width::W8],
        &[Width::W8; 4],
        &[Width::W16; 4],
        &[Width::W32, Width::W64],
        &[Width::W64, Width::Bool, Width::W16],
    ];
    let machines: [&dyn Machine; 2] = [&Bare, &WithDoubles];
    for (machine, space) in machines
        .into_iter()
        .flat_map(|machine| [Space::Shared, Space::Scratch].map(|space| (machine, space)))
    {
        for widths in layouts {
            for (at, alignment) in [(0, 8), (4, 4), (2, 2), (6, 2), (1, 1), (3, 1), (5, 1)] {
                let mut shader = Shader::new(Stage::Compute);
                shader.shared_bytes = 32;
                shader.scratch_bytes = 32;
                let mut builder = Builder::new(shader);
                for word in 0..8 {
                    let address = builder.integer(4 * word);
                    let old = read_word(&mut builder, 20 + word);
                    builder.effect(Kind::Write {
                        space,
                        address,
                        values: Few::new(&[old]),
                        alignment: 4,
                        access: Access::default(),
                    });
                }
                let base = read_word(&mut builder, 28);
                let address = builder.iadd_constant(base, at);
                let values: Vec<Value> = (0..)
                    .zip(widths)
                    .map(|(place, &width)| given(&mut builder, place, width))
                    .collect();
                builder.effect(Kind::Write {
                    space,
                    address,
                    values: Few::new(&values),
                    alignment,
                    access: Access::default(),
                });
                let read = builder.define(
                    Kind::Read {
                        space,
                        address,
                        alignment,
                        access: Access::default(),
                    },
                    widths.iter().copied(),
                );
                for (place, value) in (0..).zip(read.iter()) {
                    take(&mut builder, place, value);
                }
                for word in 0..8 {
                    let address = builder.integer(4 * word);
                    let kind = Kind::Read {
                        space,
                        address,
                        alignment: 4,
                        access: Access::default(),
                    };
                    let now = builder.one(kind, Width::W32);
                    write_word(&mut builder, 8 + word, now);
                }
                let mut numbers = Numbers(77);
                let mut words: Vec<u32> = (0..28).map(|_| numbers.next() as u32).collect();
                words.push(0);
                assert_same_words(&builder.finish(), machine, &words, 16);
            }
        }
    }
}

/// Lanes with inputs and outputs that name their own place.
#[derive(Default)]
struct Slots {
    written: Vec<(usize, Component, u64)>,
}

impl Host for Slots {
    fn read(&mut self, _: Memory, _: u64, bytes: &mut [u8]) {
        bytes.fill(0);
    }

    fn write(&mut self, _: Memory, _: u64, _: &[u8]) {}

    fn input(&mut self, _: usize, from: Component, _: InputAt) -> u64 {
        u64::from(from.slot) * 10 + u64::from(from.component)
    }

    fn set_output(&mut self, lane: usize, to: Component, bits: u64) {
        self.written.push((lane, to, bits));
    }

    fn system(&mut self, lane: usize, _: SystemValue) -> u64 {
        lane as u64
    }
}

fn written_by(shader: &Shader, lanes: usize) -> Vec<(usize, Component, u64)> {
    let mut slots = Slots::default();
    run(shader, Group::of(lanes), &[], &mut slots).unwrap();
    slots.written.sort_unstable();
    slots.written
}

#[test]
fn slots_chosen_by_a_lane_are_found_one_by_one() {
    let mut shader = Shader::new(Stage::Vertex);
    let declared = Varying {
        slots: 4,
        ..Varying::float(3, 0b1111)
    };
    shader.inputs.push(declared);
    shader.outputs.push(declared);
    let mut builder = Builder::new(shader);
    let lane = builder.system(SystemValue::VertexIndex);
    let read = builder.several(
        Kind::ReadInput {
            slot: 3,
            component: 1,
            index: Some(lane),
            vertex: None,
            place: crate::ir::InputPlace::Declared,
        },
        Width::W32,
        2,
    );
    builder.effect(Kind::WriteOutput {
        slot: 3,
        component: 2,
        index: Some(lane),
        vertex: None,
        values: Few::new(&read),
    });
    let shader = builder.finish();
    let mut lowered = shader.clone();
    lower(&mut lowered, &Bare);
    assert_eq!(check(&lowered), Ok(()));
    lowered.body.for_each(&mut |operation| {
        assert!(!matches!(
            operation.kind,
            Kind::ReadInput { index: Some(_), .. } | Kind::WriteOutput { index: Some(_), .. }
        ));
    });
    let written = written_by(&lowered, 4);
    assert_eq!(written.len(), 8);
    assert_eq!(written, written_by(&shader, 4));
}

#[test]
fn any_pixel_of_a_quad_is_read_through_its_neighbours() {
    let mut shader = Shader::new(Stage::Vertex);
    shader.outputs.push(Varying::float(0, 0b0001));
    let mut builder = Builder::new(shader);
    let lane = builder.system(SystemValue::VertexIndex);
    let hundred = builder.imul_constant(lane, 100);
    let three = builder.integer(3);
    let next = builder.iadd_constant(lane, 1);
    let next = builder.alu(Alu::And, &[next, three]);
    let read = builder.one(
        Kind::Subgroup {
            operation: SubgroupOperation::QuadRead,
            value: Some(hundred),
            index: Some(next),
            cluster: 0,
        },
        Width::W32,
    );
    builder.effect(Kind::WriteOutput {
        slot: 0,
        component: 0,
        index: None,
        vertex: None,
        values: Few::new(&[read]),
    });
    let mut shader = builder.finish();
    lower(&mut shader, &Bare);
    let found: Vec<u64> = written_by(&shader, 4)
        .into_iter()
        .map(|(_, _, bits)| bits)
        .collect();
    assert_eq!(found, [100, 200, 300, 0]);
}

#[test]
fn every_lane_s_float_reaches_the_sum() {
    let mut shader = Shader::new(Stage::Vertex);
    shader.shared_bytes = 4;
    shader.outputs.push(Varying::float(0, 0b0001));
    let mut builder = Builder::new(shader);
    let lane = builder.system(SystemValue::VertexIndex);
    let float = builder.alu_to(Alu::UToF, &[lane], Width::W32);
    let address = builder.integer(0);
    let atomic = |operation| Kind::Atomic {
        space: Space::Shared,
        operation,
        address,
        value: float,
        compare: None,
    };
    builder.one(atomic(AtomicOperation::FAdd), Width::W32);
    let sum = builder.one(atomic(AtomicOperation::Load), Width::W32);
    builder.effect(Kind::WriteOutput {
        slot: 0,
        component: 0,
        index: None,
        vertex: None,
        values: Few::new(&[sum]),
    });
    let mut shader = builder.finish();
    lower(&mut shader, &Bare);
    assert_only_what_is_there(&shader, &Bare);
    for (_, _, bits) in written_by(&shader, 6) {
        assert_eq!(f32::from_bits(bits as u32), 15.0);
    }
}

#[test]
fn a_local_array_is_left_alone() {
    let mut shader = Shader::new(Stage::Compute);
    shader.locals.push(LocalArray {
        width: Width::W16,
        length: 3,
    });
    let mut builder = Builder::new(shader);
    let index = read_word(&mut builder, 0);
    let value = given(&mut builder, 1, Width::W16);
    builder.write_local(crate::ir::Local(0), index, value);
    let back = builder.read_local(crate::ir::Local(0), index);
    take(&mut builder, 0, back);
    assert_same_words(&builder.finish(), &Bare, &[2, 0, 0xabcd_1234], 2);
}
