//! The shaders every GPU's back end is tried with: what its instructions make of them must be
//! what the evaluator says they mean.

use crate::builder::Builder;
use crate::evaluate::{Group, Host, Memory, read_word, run};
use crate::ir::{
    Access, Alu, AtomicOperation, BindingClass, Combine, Derivative, Few, InputPlace, Kind,
    Ordered, Resource, Scope, Shader, Slot, Space, Stage, SubgroupOperation, SystemValue, Value,
    Varying, Width, slot,
};
use crate::passes::{Bounds, Placement, layout, lower_buffers};
use std::fmt::Debug;

pub(crate) const HIGH: u32 = 0x12;

pub(crate) const TABLE_AT: u32 = 0x100;

pub(crate) const PUSH_CONSTANTS_AT: u32 = 0x800;

pub(crate) const GIVEN_AT: u32 = 0x1000;

pub(crate) const TAKEN_AT: u32 = 0x1_0000;

pub(crate) const CONSTANTS_AT: u32 = 0x3_0000;

const MEMORY_BYTES: usize = 0x4_0000;

const DESCRIPTOR_BYTES: u32 = 16;

/// The bytes each value a lane hands over takes.
const PLACE_BYTES: u32 = 8;

/// The memory both the evaluator and the machine reach.
pub(crate) struct Flat(pub Vec<u8>);

impl Flat {
    pub(crate) fn new(given: &[u32], push_constants: &[u32]) -> Self {
        let mut flat = Self(vec![0; MEMORY_BYTES]);
        let given_bytes = 4 * crate::ir::number(given.len());
        let descriptors = [
            GIVEN_AT,
            HIGH,
            given_bytes,
            0,
            TAKEN_AT,
            HIGH,
            CONSTANTS_AT - TAKEN_AT,
            0,
        ];
        flat.fill(TABLE_AT, &descriptors);
        flat.fill(GIVEN_AT, given);
        flat.fill(PUSH_CONSTANTS_AT, push_constants);
        flat
    }

    pub(crate) fn fill(&mut self, at: u32, words: &[u32]) {
        for (place, word) in (at as usize..).step_by(4).zip(words) {
            self.0[place..place + 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    fn at(memory: Memory, address: u64) -> usize {
        let start = match memory {
            Memory::Table(_) => TABLE_AT,
            Memory::PushConstant => PUSH_CONSTANTS_AT,
            Memory::Global => {
                assert_eq!((address >> 32) as u32, HIGH, "{address:#x} is no memory");
                0
            }
            other => panic!("{other:?} was left"),
        };
        (start + address as u32) as usize
    }

    pub(crate) fn taken(&self) -> &[u8] {
        &self.0[TAKEN_AT as usize..CONSTANTS_AT as usize]
    }

    /// The push constants as words.
    pub(crate) fn push_constants(&self) -> Vec<u32> {
        self.0[PUSH_CONSTANTS_AT as usize..GIVEN_AT as usize]
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
            .collect()
    }

    pub(crate) fn put_constants(&mut self, constants: &[u8]) {
        self.0[CONSTANTS_AT as usize..][..constants.len()].copy_from_slice(constants);
    }
}

impl Host for Flat {
    fn read(&mut self, memory: Memory, address: u64, bytes: &mut [u8]) {
        let at = Self::at(memory, address);
        bytes.copy_from_slice(&self.0[at..at + bytes.len()]);
    }

    fn write(&mut self, memory: Memory, address: u64, bytes: &[u8]) {
        let at = Self::at(memory, address);
        self.0[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
        match value {
            SystemValue::LocalInvocationIndex | SystemValue::LocalInvocationId(0) => lane as u64,
            _ => 0,
        }
    }
}

/// Puts the storage buffers in the one table.
fn place(shader: &mut Shader) {
    let find = |_: BindingClass, _: u32, binding: u32| {
        Some(Placement::Table {
            table: 0,
            offset: binding * DESCRIPTOR_BYTES,
            stride: DESCRIPTOR_BYTES,
            base: None,
        })
    };
    layout(shader, &find).unwrap();
    lower_buffers(shader, Bounds::EachValue);
    crate::check::check(shader).unwrap();
}

/// A shader whose lanes each hand over the values `body` makes.
pub(crate) fn shader_of(lanes: u32, body: &dyn Fn(&mut Builder, Value) -> Vec<Value>) -> Shader {
    let mut shader = Shader::new(Stage::Compute);
    shader.execution.workgroup = [lanes, 1, 1];
    let mut builder = Builder::new(shader);
    let lane = builder.system(SystemValue::LocalInvocationIndex);
    let values = body(&mut builder, lane);
    let row = builder.imul_constant(lane, PLACE_BYTES * crate::ir::number(values.len()));
    for (index, value) in (0..).zip(values) {
        let value = match builder.width(value) {
            Width::Bool => builder.alu_to(Alu::UToU, &[value], Width::W32),
            _ => value,
        };
        let address = builder.iadd_constant(row, index * PLACE_BYTES);
        builder.effect(Kind::Write {
            space: Space::Buffer(Resource::Binding {
                class: BindingClass::Storage,
                set: 0,
                binding: 1,
                index: None,
                divergent: false,
            }),
            address,
            values: Few::new(&[value]),
            alignment: PLACE_BYTES,
            access: Access::default(),
        });
    }
    let mut shader = builder.finish();
    place(&mut shader);
    shader
}

type Body = dyn Fn(&mut Builder, Value) -> Vec<Value>;

/// A shader, and what it is given.
pub(crate) struct Case {
    given: Vec<u32>,
    push_constants: Vec<u32>,
    shared_bytes: u32,
    body: Box<Body>,
}

impl Case {
    fn new(given: Vec<u32>, body: impl Fn(&mut Builder, Value) -> Vec<Value> + 'static) -> Self {
        Self {
            given,
            push_constants: Vec::new(),
            shared_bytes: 0,
            body: Box::new(body),
        }
    }

    /// Has the evaluator and `machine` run it with `lanes` together, and compares what they
    /// hand over.
    pub(crate) fn agree(
        &self,
        lanes: u32,
        name: &dyn Debug,
        machine: &mut dyn FnMut(&Shader, Flat) -> Flat,
    ) {
        let mut shader = shader_of(lanes, &*self.body);
        shader.shared_bytes = self.shared_bytes;
        let mut expected = Flat::new(&self.given, &self.push_constants);
        run(&shader, Group::of(lanes as usize), &[], &mut expected).unwrap();
        let found = machine(&shader, Flat::new(&self.given, &self.push_constants));
        let words = |flat: &Flat| -> Vec<u32> {
            flat.taken()
                .chunks_exact(4)
                .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
                .collect()
        };
        for (at, (found, expected)) in words(&found).iter().zip(words(&expected)).enumerate() {
            assert_eq!(*found, expected, "word {at} on {name:?}");
        }
    }
}

/// The word of what is given at a place that differs by lane.
fn given_at(builder: &mut Builder, index: Value) -> Value {
    let address = builder.imul_constant(index, 4);
    let space = Space::Buffer(Resource::Binding {
        class: BindingClass::Storage,
        set: 0,
        binding: 0,
        index: None,
        divergent: false,
    });
    builder.one(
        Kind::Read {
            space,
            address,
            alignment: 4,
            access: Access::default(),
        },
        Width::W32,
    )
}

/// Sixty-four words with every kind of bits among them.
fn mixed_words() -> Vec<u32> {
    let mut word = 0x9E37_79B9u32;
    let special = [0, 1, 2, 31, 32, 0x7FFF_FFFF, 0x8000_0000, u32::MAX];
    (0..64)
        .map(|index| {
            word = word.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
            match index % 3 {
                0 => special[index / 3 % special.len()],
                1 => word,
                _ => word >> (index % 29),
            }
        })
        .collect()
}

/// Gives `values` as the results of the region that ends here.
fn hand_on(builder: &mut Builder, values: Vec<Value>) {
    builder.effect(Kind::Yield(values));
}

/// A loop each lane goes round as often as its number says.
pub(crate) fn sum_up_to(builder: &mut Builder, count: Value) -> Value {
    let zero = builder.integer(0);
    let (label, carried) = builder.begin_loop(vec![zero, zero]);
    let (index, sum) = (carried.get(0).unwrap(), carried.get(1).unwrap());
    let is_inside = builder.alu(Alu::ULess, &[index, count]);
    builder.begin_if(is_inside);
    let square = builder.alu(Alu::IMul, &[index, index]);
    let more = builder.iadd(sum, square);
    let next = builder.iadd_constant(index, 1);
    builder.branch(label, vec![next, more]);
    builder.end();
    hand_on(builder, vec![sum]);
    builder.end_with([Width::W32]).first
}

pub(crate) fn integer_arithmetic() -> Case {
    let two = [
        Alu::IAdd,
        Alu::ISub,
        Alu::IMul,
        Alu::UMulHigh,
        Alu::SMulHigh,
        Alu::UDiv,
        Alu::SDiv,
        Alu::URem,
        Alu::SRem,
        Alu::And,
        Alu::Or,
        Alu::Xor,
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
    ];
    let one = [
        Alu::INeg,
        Alu::Not,
        Alu::BitCount,
        Alu::BitReverse,
        Alu::FindLowest,
        Alu::FindHighest,
        Alu::FindHighestSigned,
    ];
    Case::new(mixed_words(), move |builder, lane| {
        let further = builder.iadd_constant(lane, 1);
        let mine = given_at(builder, lane);
        let next = given_at(builder, further);
        let shared = [read_word(builder, 5), read_word(builder, 7)];
        let three = builder.integer(3);
        let nonzero = [next, shared[1]].map(|value| builder.alu(Alu::Or, &[value, three]));
        let mut values = Vec::new();
        for alu in two {
            for (a, b) in [
                (mine, nonzero[0]),
                (mine, nonzero[1]),
                (shared[0], nonzero[0]),
                (shared[0], nonzero[1]),
            ] {
                values.push(builder.alu(alu, &[a, b]));
            }
        }
        for alu in one {
            values.push(builder.alu(alu, &[mine]));
            values.push(builder.alu(alu, &[shared[0]]));
        }
        for alu in [Alu::ExtractUnsigned, Alu::ExtractSigned] {
            let (at, count) = (builder.integer(5), builder.integer(9));
            values.push(builder.alu(alu, &[mine, at, count]));
            values.push(builder.alu(alu, &[shared[0], at, count]));
        }
        values
    })
}

pub(crate) fn wide_integers() -> Case {
    Case::new(mixed_words(), move |builder, lane| {
        let further = builder.iadd_constant(lane, 1);
        let mine = given_at(builder, lane);
        let next = given_at(builder, further);
        let shared = [read_word(builder, 5), read_word(builder, 7)];
        let a = builder.alu_to(Alu::Join, &[mine, next], Width::W64);
        let b = builder.alu_to(Alu::Join, &[shared[0], shared[1]], Width::W64);
        let c = builder.alu_to(Alu::Join, &[next, shared[1]], Width::W64);
        let mut values = Vec::new();
        for (one, other) in [(a, b), (b, b), (a, c)] {
            for alu in [
                Alu::IAdd,
                Alu::ISub,
                Alu::IMul,
                Alu::And,
                Alu::Xor,
                Alu::ULess,
                Alu::SLess,
                Alu::IEqual,
                Alu::UMin,
                Alu::SMax,
            ] {
                values.push(builder.alu(alu, &[one, other]));
            }
            let amount = builder.alu_to(Alu::Low, &[other], Width::W32);
            for alu in [Alu::ShiftLeft, Alu::ShiftRight, Alu::ShiftRightSigned] {
                values.push(builder.alu(alu, &[one, amount]));
            }
        }
        values
    })
}

pub(crate) fn small_integers() -> Case {
    Case::new(mixed_words(), move |builder, lane| {
        let mine = given_at(builder, lane);
        let shared = read_word(builder, 4);
        let mut values = Vec::new();
        for width in [Width::W8, Width::W16] {
            let a = builder.alu_to(Alu::UToU, &[mine], width);
            let b = builder.alu_to(Alu::UToU, &[shared], width);
            for alu in [
                Alu::IAdd,
                Alu::IMul,
                Alu::UMax,
                Alu::SMin,
                Alu::ULess,
                Alu::SLess,
                Alu::IEqual,
                Alu::ShiftRight,
                Alu::ShiftRightSigned,
            ] {
                let result = builder.alu(alu, &[a, b]);
                values.push(match builder.width(result) {
                    Width::Bool => result,
                    _ => builder.alu_to(Alu::SToS, &[result], Width::W32),
                });
            }
        }
        values
    })
}

pub(crate) fn exact_floats() -> Case {
    let given: Vec<u32> = (0..64)
        .map(|index| (index as f32 * 0.25 - 6.0).to_bits())
        .collect();
    Case::new(given, |builder, lane| {
        let further = builder.iadd_constant(lane, 1);
        let mine = given_at(builder, lane);
        let next = given_at(builder, further);
        let shared = read_word(builder, 33);
        let mut values = Vec::new();
        for other in [next, shared] {
            for alu in [
                Alu::FAdd,
                Alu::FMul,
                Alu::FMulZero,
                Alu::FMin,
                Alu::FMax,
                Alu::FLess,
                Alu::FLessEqual,
                Alu::FEqual,
                Alu::FNotEqual,
            ] {
                values.push(builder.alu(alu, &[mine, other]));
            }
            values.push(builder.alu(Alu::Fma, &[mine, other, next]));
            let product = builder.fmul(mine, other);
            values.push(builder.fadd(product, next));
            values.push(builder.fsub(next, product));
        }
        for alu in [
            Alu::FNeg,
            Alu::FAbs,
            Alu::FSaturate,
            Alu::FFloor,
            Alu::FCeil,
            Alu::FTruncate,
            Alu::FRoundEven,
            Alu::FFraction,
        ] {
            values.push(builder.alu(alu, &[mine]));
        }
        values.push(builder.alu_to(Alu::FToS, &[mine], Width::W32));
        values.push(builder.alu_to(Alu::FToU, &[mine], Width::W32));
        values.push(builder.alu_to(Alu::SToF, &[lane], Width::W32));
        let double = builder.alu_to(Alu::FToF, &[mine], Width::W64);
        let other = builder.alu_to(Alu::FToF, &[next], Width::W64);
        values.push(builder.fmul(double, other));
        values.push(builder.fadd(double, other));
        values.push(builder.alu(Alu::FLess, &[double, other]));
        values
    })
}

pub(crate) fn parting_lanes() -> Case {
    Case::new(mixed_words(), move |builder, lane| {
        let sum = sum_up_to(builder, lane);
        let shared_count = read_word(builder, 9);
        let shared = sum_up_to(builder, shared_count);
        let one = builder.integer(1);
        let bit = builder.alu(Alu::And, &[lane, one]);
        let is_odd = builder.is_nonzero(bit);
        builder.begin_if(is_odd);
        let tripled = builder.imul_constant(sum, 3);
        hand_on(builder, vec![tripled, is_odd]);
        builder.begin_else();
        let ten = builder.integer(10);
        let is_small = builder.alu(Alu::ULess, &[lane, ten]);
        hand_on(builder, vec![shared, is_small]);
        let met = builder.end_with([Width::W32, Width::Bool]);
        let block = builder.begin_block();
        let five = builder.integer(5);
        let is_early = builder.alu(Alu::ULess, &[lane, five]);
        builder.begin_if(is_early);
        builder.branch(block, vec![five]);
        builder.end();
        hand_on(builder, vec![met.first]);
        let left = builder.end_with([Width::W32]).first;
        vec![sum, shared, met.first, met.get(1).unwrap(), left]
    })
}

pub(crate) fn shared_branch() -> Case {
    Case::new(vec![7; 64], |builder, lane| {
        let word = read_word(builder, 3);
        let seven = builder.integer(7);
        let is_seven = builder.alu(Alu::IEqual, &[word, seven]);
        builder.begin_if(is_seven);
        let mut value = lane;
        for index in 0..8 {
            let more = given_at(builder, value);
            value = builder.iadd_constant(more, index);
        }
        hand_on(builder, vec![value]);
        builder.begin_else();
        hand_on(builder, vec![lane]);
        vec![builder.end_with([Width::W32]).first]
    })
}

pub(crate) fn subgroups() -> Case {
    let combines = [
        Combine::IAdd,
        Combine::IMul,
        Combine::UMin,
        Combine::SMax,
        Combine::Xor,
    ];
    Case::new(mixed_words(), move |builder, lane| {
        let mine = given_at(builder, lane);
        let one = builder.integer(1);
        let bit = builder.alu(Alu::And, &[mine, one]);
        let is_some = builder.is_nonzero(bit);
        let ask = |builder: &mut Builder, operation, value, index, cluster| {
            let kind = Kind::Subgroup {
                operation,
                value: Some(value),
                index,
                cluster,
            };
            let width = builder.width(value);
            builder.one(kind, width)
        };
        let mut values = Vec::new();
        for combine in combines {
            for (operation, cluster) in [
                (SubgroupOperation::Reduce(combine), 0),
                (SubgroupOperation::Reduce(combine), 4),
                (SubgroupOperation::Reduce(combine), 16),
                (SubgroupOperation::Reduce(combine), 32),
                (SubgroupOperation::InclusiveScan(combine), 0),
                (SubgroupOperation::ExclusiveScan(combine), 0),
            ] {
                values.push(ask(builder, operation, mine, None, cluster));
            }
        }
        for operation in [
            SubgroupOperation::QuadSwapHorizontal,
            SubgroupOperation::QuadSwapVertical,
            SubgroupOperation::QuadSwapDiagonal,
            SubgroupOperation::BroadcastFirst,
        ] {
            values.push(ask(builder, operation, mine, None, 0));
        }
        let seven = builder.integer(7);
        let other = builder.alu(Alu::Xor, &[lane, seven]);
        let read = SubgroupOperation::Read;
        values.push(ask(builder, read, mine, Some(seven), 0));
        values.push(ask(builder, read, mine, Some(other), 0));
        for operation in [SubgroupOperation::Any, SubgroupOperation::All] {
            values.push(ask(builder, operation, is_some, None, 0));
        }
        builder.begin_if(is_some);
        let reduce = SubgroupOperation::Reduce(Combine::IAdd);
        let sum = ask(builder, reduce, mine, None, 0);
        let scan = SubgroupOperation::ExclusiveScan(Combine::IAdd);
        let before = ask(builder, scan, mine, None, 0);
        hand_on(builder, vec![sum, before]);
        builder.begin_else();
        hand_on(builder, vec![lane, lane]);
        let met = builder.end_with([Width::W32, Width::W32]);
        values.extend(met.iter());
        values
    })
}

pub(crate) fn many_values() -> Case {
    const COUNT: u32 = 300;
    let given: Vec<u32> = (0..2 * COUNT)
        .map(|index| index.wrapping_mul(0x9E37_79B9))
        .collect();
    Case::new(given, |builder, lane| {
        let held: Vec<Value> = (0..COUNT)
            .map(|index| {
                let place = builder.iadd_constant(lane, index);
                given_at(builder, place)
            })
            .collect();
        let mut mixed = lane;
        for &value in &held {
            let turned = builder.imul_constant(mixed, 31);
            mixed = builder.alu(Alu::Xor, &[turned, value]);
        }
        for &value in held.iter().rev() {
            let turned = builder.imul_constant(mixed, 17);
            mixed = builder.iadd(turned, value);
        }
        vec![mixed]
    })
}

pub(crate) fn many_shared_values() -> Case {
    const COUNT: u32 = 200;
    let given: Vec<u32> = (0..COUNT)
        .map(|index| index.wrapping_mul(0x9E37_79B9))
        .collect();
    Case::new(given, |builder, lane| {
        let held: Vec<Value> = (0..COUNT).map(|index| read_word(builder, index)).collect();
        let zero = builder.integer(0);
        let mut mixed = zero;
        for &value in held.iter().chain(held.iter().rev()) {
            let turned = builder.imul_constant(mixed, 31);
            mixed = builder.alu(Alu::Xor, &[turned, value]);
        }
        let by_lane = builder.iadd(mixed, lane);
        vec![mixed, by_lane]
    })
}

pub(crate) fn arrays_and_push_constants() -> Case {
    let case = Case::new(mixed_words(), |builder, lane| {
        let known = builder.local(Width::W32, 4);
        let changing = builder.local(Width::W32, 4);
        for index in 0..4 {
            let place = builder.integer(index);
            let value = builder.integer(1000 + index * index);
            builder.write_local(known, place, value);
            let value = builder.imul_constant(lane, index + 1);
            builder.write_local(changing, place, value);
        }
        let three = builder.integer(3);
        let place = builder.alu(Alu::And, &[lane, three]);
        let address = builder.imul_constant(place, 4);
        let eight = builder.integer(8);
        let pushed = [eight, address].map(|address| {
            builder.one(
                Kind::Read {
                    space: Space::PushConstant,
                    address,
                    alignment: 4,
                    access: Access {
                        constant: true,
                        ..Access::default()
                    },
                },
                Width::W32,
            )
        });
        vec![
            builder.read_local(known, place),
            builder.read_local(changing, place),
            pushed[0],
            pushed[1],
        ]
    });
    Case {
        push_constants: vec![11, 22, 33, 44],
        ..case
    }
}

pub(crate) fn shared_memory() -> Case {
    let case = Case::new(mixed_words(), |builder, lane| {
        let mine = given_at(builder, lane);
        let address = builder.imul_constant(lane, 4);
        let write = |builder: &mut Builder, address, value| {
            builder.effect(Kind::Write {
                space: Space::Shared,
                address,
                values: Few::new(&[value]),
                alignment: 4,
                access: Access::default(),
            });
        };
        write(builder, address, mine);
        let total_at = builder.integer(500);
        builder.one(
            Kind::Atomic {
                space: Space::Shared,
                operation: AtomicOperation::IAdd,
                address: total_at,
                value: mine,
                compare: None,
            },
            Width::W32,
        );
        builder.effect(Kind::Barrier {
            execution: Some(Scope::Workgroup),
            memory: Scope::Workgroup,
            ordered: Ordered {
                shared: true,
                ..Ordered::default()
            },
        });
        let read = |builder: &mut Builder, address| {
            builder.one(
                Kind::Read {
                    space: Space::Shared,
                    address,
                    alignment: 4,
                    access: Access::default(),
                },
                Width::W32,
            )
        };
        let seven = builder.integer(28);
        let other = builder.alu(Alu::Xor, &[address, seven]);
        vec![read(builder, other), read(builder, total_at)]
    });
    Case {
        shared_bytes: 512,
        ..case
    }
}

/// A shader that hands an attribute on beside the place, and one that shades with it.
pub(crate) fn drawing_shaders() -> (Shader, Shader) {
    const COLOUR: Slot = 0;
    let read = |builder: &mut Builder, slot| {
        let kind = Kind::ReadInput {
            slot,
            component: 0,
            index: None,
            vertex: None,
            place: InputPlace::Declared,
        };
        builder.several(kind, Width::W32, 4)
    };
    let write = |builder: &mut Builder, slot, values: &[Value]| {
        builder.effect(Kind::WriteOutput {
            slot,
            component: 0,
            index: None,
            vertex: None,
            values: Few::new(values),
        });
    };
    let mut shader = Shader::new(Stage::Vertex);
    shader.inputs = vec![Varying::float(0, 4), Varying::float(1, 4)];
    shader.outputs = vec![Varying::float(slot::POSITION, 4), Varying::float(COLOUR, 4)];
    let mut builder = Builder::new(shader);
    let (place, colour) = (read(&mut builder, 0), read(&mut builder, 1));
    write(&mut builder, slot::POSITION, &place);
    write(&mut builder, COLOUR, &colour);
    let vertex = builder.finish();
    let mut shader = Shader::new(Stage::Fragment);
    shader.inputs = vec![Varying::float(COLOUR, 4)];
    shader.outputs = vec![Varying::float(0, 4)];
    let mut builder = Builder::new(shader);
    let colour = read(&mut builder, COLOUR);
    let half = builder.float(0.5, Width::W32);
    let is_clear = builder.alu(Alu::FLess, &[colour[3], half]);
    builder.effect(Kind::Demote(Some(is_clear)));
    let derivative = Derivative {
        vertical: false,
        fine: false,
    };
    let slope = builder.one(Kind::Derivative(derivative, colour[0]), Width::W32);
    let red = builder.fadd(colour[0], slope);
    write(&mut builder, 0, &[red, colour[1], colour[2], colour[3]]);
    (vertex, builder.finish())
}
