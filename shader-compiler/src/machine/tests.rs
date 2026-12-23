use super::allocate::{Mover, OutOfRegisters, Scratch, allocate};
use super::moves::{Ordered, order};
use super::schedule::{Order, Timing, schedule};
use super::{File, Instruction, Move, Place, Program, Register, Role, Source, Step};
use alloc::collections::BTreeMap;

const OWN: u8 = 0;
const UNIFORM: u8 = 1;

/// A machine that adds, with registers for each of two lanes and some both share.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Toy {
    /// The sum of the arguments and a number, to each unit of the result.
    Add {
        to: Register,
        from: Vec<Register>,
        number: u32,
    },
    /// Runs the block given for the lanes whose register is not zero, else the next.
    Jump {
        when: Register,
        to: u32,
    },
    Go {
        to: u32,
    },
    Show(Register),
    Store {
        slot: u32,
        from: Register,
    },
    Load {
        slot: u32,
        to: Register,
    },
}

impl Instruction for Toy {
    fn registers(&self, visit: &mut dyn FnMut(Register, Role)) {
        let mut copy = self.clone();
        copy.registers_mut(&mut |register, role| visit(*register, role));
    }

    fn registers_mut(&mut self, visit: &mut dyn FnMut(&mut Register, Role)) {
        match self {
            Toy::Add { to, from, .. } => {
                for from in from {
                    visit(from, Role::Use);
                }
                visit(to, Role::Define);
            }
            Toy::Jump { when: from, .. } | Toy::Show(from) | Toy::Store { from, .. } => {
                visit(from, Role::Use);
            }
            Toy::Load { to, .. } => visit(to, Role::Define),
            Toy::Go { .. } => {}
        }
    }

    fn is_repeatable(&self) -> bool {
        matches!(self, Toy::Add { from, .. } if from.is_empty())
    }
}

struct Simple;

impl Mover<Toy> for Simple {
    fn move_to(&mut self, to: Register, from: Source, steps: &mut Vec<Toy>) {
        for unit in 0..to.size {
            let to = to.part(unit, 1);
            steps.push(match from {
                Source::Register(from) => Toy::Add {
                    to,
                    from: vec![from.part(unit, 1)],
                    number: 0,
                },
                Source::Bits(number) => Toy::Add {
                    to,
                    from: Vec::new(),
                    number,
                },
            });
        }
    }

    fn swap(&mut self, a: Register, b: Register, steps: &mut Vec<Toy>) {
        let spare = Register::fixed(a.file + 2, 0, 1);
        for (to, from) in [(spare, a), (a, b), (b, spare)] {
            self.move_to(to, Source::Register(from), steps);
        }
    }

    fn store(
        &mut self,
        slot: u32,
        from: Register,
        _: &mut Scratch<'_>,
        steps: &mut Vec<Step<Toy>>,
    ) {
        steps.push(Step::Own(Toy::Store { slot, from }));
    }

    fn load(&mut self, slot: u32, to: Register, _: &mut Scratch<'_>, steps: &mut Vec<Step<Toy>>) {
        steps.push(Step::Own(Toy::Load { slot, to }));
    }
}

/// Runs a program for one lane and gives back what it shows.
fn shown(program: &Program<Toy>) -> Vec<u32> {
    let mut registers: BTreeMap<(u8, Place), u32> = BTreeMap::new();
    let mut slots: BTreeMap<(u8, u32), u32> = BTreeMap::new();
    let mut shown = Vec::new();
    let mut at = 0;
    let mut steps_left = 10_000;
    while let Some(block) = program.blocks.get(at) {
        at += 1;
        for step in &block.steps {
            steps_left -= 1;
            assert!(steps_left > 0, "the program doesn't end");
            let read = |registers: &BTreeMap<(u8, Place), u32>, from: Register, unit: u8| {
                let one = from.part(unit, 1);
                *registers
                    .get(&(one.file, one.place))
                    .unwrap_or_else(|| panic!("{one:?} is read before it is written"))
            };
            match step {
                Step::Moves(moves) => {
                    let mut written = Vec::new();
                    for one in moves {
                        for unit in 0..one.to.size {
                            let value = match one.from {
                                Source::Register(from) => read(&registers, from, unit),
                                Source::Bits(bits) => bits,
                            };
                            written.push((one.to.part(unit, 1), value));
                        }
                    }
                    for (to, value) in written {
                        registers.insert((to.file, to.place), value);
                    }
                }
                Step::Own(Toy::Add { to, from, number }) => {
                    let sum = from
                        .iter()
                        .flat_map(|&from| (0..from.size).map(move |unit| (from, unit)))
                        .fold(*number, |sum, (from, unit)| {
                            sum.wrapping_add(read(&registers, from, unit))
                        });
                    for unit in 0..to.size {
                        let to = to.part(unit, 1);
                        registers.insert((to.file, to.place), sum + u32::from(unit));
                    }
                }
                Step::Own(Toy::Jump { when, to }) => {
                    if read(&registers, *when, 0) != 0 {
                        at = *to as usize;
                    }
                }
                Step::Own(Toy::Go { to }) => at = *to as usize,
                Step::Own(Toy::Show(from)) => {
                    shown.extend((0..from.size).map(|unit| read(&registers, *from, unit)));
                }
                Step::Own(Toy::Store { slot, from }) => {
                    for unit in 0..from.size {
                        let value = read(&registers, *from, unit);
                        slots.insert((from.file, slot + u32::from(unit)), value);
                    }
                }
                Step::Own(Toy::Load { slot, to }) => {
                    for unit in 0..to.size {
                        let to = to.part(unit, 1);
                        let value = slots[&(to.file, slot + u32::from(unit))];
                        registers.insert((to.file, to.place), value);
                    }
                }
            }
        }
    }
    shown
}

const fn files(units: u16) -> [File; 2] {
    [
        File {
            units,
            is_uniform: false,
        },
        File {
            units,
            is_uniform: true,
        },
    ]
}

fn add(program: &mut Program<Toy>, to: Register, from: &[Register], number: u32) {
    program.push(Step::Own(Toy::Add {
        to,
        from: from.to_vec(),
        number,
    }));
}

/// A program that keeps `count` values of one, two and four units until its end.
fn crowded(count: u32) -> Program<Toy> {
    let mut program = Program::new();
    let mut kept = Vec::new();
    for number in 0..count {
        let size = [1, 2, 4][number as usize % 3];
        let to = program.define(OWN, size, size.min(2));
        let from: Vec<Register> = kept.last().copied().into_iter().collect();
        add(&mut program, to, &from, number + 1);
        kept.push(to);
    }
    for (number, from) in kept.iter().enumerate() {
        if number % 2 == 0 {
            program.push(Step::Own(Toy::Show(*from)));
        }
    }
    for pair in kept.windows(2) {
        let sum = program.define(OWN, 1, 1);
        add(&mut program, sum, pair, 0);
        program.push(Step::Own(Toy::Show(sum)));
    }
    program
}

/// Counts down from `turns` with two values changing places at each turn.
fn exchanging(turns: u32) -> Program<Toy> {
    let mut program = Program::new();
    let [a, b, left] = [0; 3].map(|_| program.define(OWN, 1, 1));
    let start = |to, bits| Move {
        to,
        from: Source::Bits(bits),
    };
    program.push(Step::Moves(vec![
        start(a, 7),
        start(b, 9),
        start(left, turns),
    ]));
    let entry = program.current();
    let body = program.begin(1);
    program.follow(entry, body);
    program.push(Step::Own(Toy::Show(a)));
    let next = program.define(OWN, 1, 1);
    add(&mut program, next, &[left], u32::MAX);
    program.push(Step::Moves(vec![
        Move {
            to: a,
            from: Source::Register(b),
        },
        Move {
            to: b,
            from: Source::Register(a),
        },
        Move {
            to: left,
            from: Source::Register(next),
        },
    ]));
    program.push(Step::Own(Toy::Jump {
        when: next,
        to: body,
    }));
    let end = program.begin(0);
    program.follow(body, body);
    program.follow(body, end);
    program.push(Step::Own(Toy::Show(b)));
    program
}

fn assert_allocated(mut program: Program<Toy>, units: u16) -> super::allocate::Taken {
    let wanted = shown(&program);
    let taken = allocate(&mut program, &files(units), &mut Simple).unwrap();
    assert_eq!(shown(&program), wanted);
    assert!(taken.units.iter().all(|&used| used <= units));
    taken
}

#[test]
fn a_program_shows_the_same_with_few_registers() {
    for units in [8, 12, 24, 200] {
        for count in [3, 10, 40] {
            assert_allocated(crowded(count), units);
        }
    }
    assert_eq!(assert_allocated(crowded(40), 200).slots, [0, 0]);
    assert!(assert_allocated(crowded(40), 12).slots[0] > 0);
}

#[test]
fn values_that_change_places_need_no_third_register_when_none_is_free() {
    let taken = assert_allocated(exchanging(5), 4);
    assert!(taken.units[0] <= 4);
    assert_allocated(exchanging(1), 3);
}

#[test]
fn a_program_that_can_t_fit_is_refused() {
    let mut program = Program::new();
    let from = [0; 3].map(|_| program.define(OWN, 2, 1));
    for from in from {
        add(&mut program, from, &[], 1);
    }
    let sum = program.define(OWN, 1, 1);
    let read = program.define(OWN, 1, 1);
    add(&mut program, read, &[], 1);
    add(&mut program, sum, &[from[0], from[1], from[2], read], 0);
    program.push(Step::Own(Toy::Show(sum)));
    let refused = allocate(&mut program, &files(4), &mut Simple);
    assert_eq!(refused, Err(OutOfRegisters));
}

/// A value set before a branch and used only on its second side.
fn used_on_one_side(file: u8) -> (Program<Toy>, Register, Register) {
    let mut program = Program::new();
    let early = program.define(file, 1, 1);
    add(&mut program, early, &[], 3);
    let when = program.define(OWN, 1, 1);
    add(&mut program, when, &[], 0);
    let head = program.current();
    let first = program.begin(0);
    let other = program.define(file, 1, 1);
    add(&mut program, other, &[], 4);
    program.push(Step::Own(Toy::Show(other)));
    let second = program.begin(0);
    program.push(Step::Own(Toy::Show(early)));
    program.follow(head, first);
    program.follow(head, second);
    program.pass(first, second);
    (program, early, other)
}

#[test]
fn shared_registers_outlive_the_other_side_of_a_branch() {
    for (file, is_shared) in [(OWN, false), (UNIFORM, true)] {
        let (program, early, other) = used_on_one_side(file);
        let live = super::liveness::liveness(&program, &files(8));
        let spans = |register: Register| match register.place {
            Place::Virtual { number, .. } => live.virtuals[number as usize].clone(),
            Place::Fixed(_) => unreachable!(),
        };
        let meet = spans(early).iter().any(|&(start, end)| {
            spans(other)
                .iter()
                .any(|&(from, until)| start < until && from < end)
        });
        assert_eq!(meet, is_shared);
    }
}

#[test]
fn moves_made_together_read_before_they_write() {
    let register = |at| Register::fixed(OWN, at, 1);
    let sources: [&[u16]; 5] = [
        &[1, 2, 0],
        &[1, 0, 3, 2],
        &[0, 0, 1, 2],
        &[3, 3, 3, 3],
        &[1, 2, 3, 4, 0, 2],
    ];
    for sources in sources {
        let moves: Vec<Move> = (0..)
            .zip(sources)
            .map(|(to, &from)| Move {
                to: register(to),
                from: Source::Register(register(from)),
            })
            .collect();
        let mut held: Vec<u16> = (0..8).collect();
        for one in order(&moves) {
            match one {
                Ordered::Swap(a, b) => held.swap(usize::from(a.at()), usize::from(b.at())),
                Ordered::Move(Move {
                    to,
                    from: Source::Register(from),
                }) => {
                    for unit in 0..usize::from(to.size) {
                        held[usize::from(to.at()) + unit] = held[usize::from(from.at()) + unit];
                    }
                }
                Ordered::Move(_) => unreachable!(),
            }
        }
        assert_eq!(&held[..sources.len()], sources);
    }
}

struct SlowLoads;

impl Timing<Toy> for SlowLoads {
    fn latency(&self, instruction: &Toy) -> u32 {
        match instruction {
            Toy::Load { .. } => 20,
            _ => 1,
        }
    }

    fn order(&self, instruction: &Toy) -> Order {
        match instruction {
            Toy::Load { .. } => Order {
                reads: 1,
                writes: 0,
            },
            Toy::Store { .. } => Order {
                reads: 0,
                writes: 1,
            },
            Toy::Show(_) => Order {
                reads: 0,
                writes: 2,
            },
            _ => Order::default(),
        }
    }

    fn is_jump(&self, instruction: &Toy) -> bool {
        matches!(instruction, Toy::Jump { .. } | Toy::Go { .. })
    }
}

#[test]
fn a_slow_load_starts_before_what_doesn_t_wait_for_it() {
    let mut program = Program::new();
    let value = program.define(OWN, 1, 1);
    add(&mut program, value, &[], 5);
    program.push(Step::Own(Toy::Store {
        slot: 0,
        from: value,
    }));
    let mut sum = program.define(OWN, 1, 1);
    add(&mut program, sum, &[value], 1);
    for number in 0..6 {
        let next = program.define(OWN, 1, 1);
        add(&mut program, next, &[sum], number);
        sum = next;
    }
    let loaded = program.define(OWN, 1, 1);
    program.push(Step::Own(Toy::Load {
        slot: 0,
        to: loaded,
    }));
    let all = program.define(OWN, 1, 1);
    add(&mut program, all, &[loaded, sum], 0);
    program.push(Step::Own(Toy::Show(all)));
    let wanted = shown(&program);
    schedule(&mut program, &files(32), &SlowLoads);
    assert_eq!(shown(&program), wanted);
    let place = program.blocks[0]
        .steps
        .iter()
        .position(|step| matches!(step, Step::Own(Toy::Load { .. })));
    assert_eq!(place, Some(2));
}

#[test]
fn a_scheduled_program_still_shows_the_same() {
    for units in [8, 40] {
        let mut program = crowded(20);
        let wanted = shown(&program);
        schedule(&mut program, &files(units), &SlowLoads);
        assert_eq!(shown(&program), wanted);
        let mut program = exchanging(4);
        let wanted = shown(&program);
        schedule(&mut program, &files(units), &SlowLoads);
        assert_eq!(shown(&program), wanted);
    }
}
