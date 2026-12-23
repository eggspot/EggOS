//! Follows what each instruction starts and waits for, and fails where one reads or writes a
//! register another still needs: from generation 12 on the hardware doesn't look itself.

use super::super::instruction::{FLAG, IntelInstruction, Operand, Pipe, Token, named};
use super::super::opcodes::Opcode;
use super::super::scoreboard::{assumed_pipe, pipe_of};
use super::super::{Generation, Shape};
use std::collections::BTreeMap;

const PIPES: [Pipe; 4] = [Pipe::Float, Pipe::Integer, Pipe::Long, Pipe::Math];
/// How many instructions of its pipe later a result is surely there.
const DEPTH: u32 = 10;
const LONG_DEPTH: u32 = 14;

/// Something instructions wait for each other over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Thing {
    Register(u32),
    Flag(u16),
    Accumulator,
    Address,
}

/// An instruction that isn't known to be done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Started {
    by: By,
    is_whole: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// The pipe, and its number among those of the pipe.
    Pipe(usize, u32),
    Token(u8),
}

#[derive(Debug, Clone, Default)]
struct Owed {
    writers: Vec<Started>,
    readers: Vec<Started>,
}

pub(super) struct Watch {
    shape: Shape,
    counts: [u32; PIPES.len()],
    owed: BTreeMap<Thing, Owed>,
    /// Whether the control register was written and nothing waited since.
    is_switching: bool,
}

impl Watch {
    pub(super) fn new(shape: Shape) -> Self {
        Self {
            shape,
            counts: [0; PIPES.len()],
            owed: BTreeMap::new(),
            is_switching: false,
        }
    }

    fn things(&self, operand: &Operand, own: &IntelInstruction) -> Vec<Thing> {
        let size = u32::from(self.shape.generation.register_bytes());
        match operand {
            Operand::Region(region) if region.register.file == FLAG => {
                vec![Thing::Flag(region.register.at())]
            }
            Operand::Region(region) if region.register.file > FLAG => vec![Thing::Address],
            Operand::Region(region) => {
                let (first, end) = match own.opcode.is_send() {
                    true => {
                        let first = self.shape.byte_of(region.register);
                        (first, first + self.shape.bytes(region.register))
                    }
                    false => IntelInstruction::bytes_of(operand, own.lanes, self.shape).unwrap(),
                };
                (first / size..end.div_ceil(size))
                    .map(Thing::Register)
                    .collect()
            }
            Operand::Named { number, .. } if *number == named::ACCUMULATOR => {
                vec![Thing::Accumulator]
            }
            Operand::Indirect { .. } => vec![Thing::Address],
            _ => Vec::new(),
        }
    }

    /// What is done once an instruction has waited.
    fn wait(&mut self, own: &IntelInstruction) {
        let generation = self.shape.generation;
        let wait = own.wait;
        let pipe = match wait.pipe {
            Pipe::None => assumed_pipe(own, generation),
            named => named,
        };
        let covers = |index: usize| pipe == Pipe::All || PIPES[index] == pipe;
        let sees_whole = own.is_whole || generation >= Generation::Xe2;
        let counts = self.counts;
        for owed in self.owed.values_mut() {
            let is_done = |started: &Started, is_writer: bool| {
                if started.is_whole && !sees_whole {
                    return false;
                }
                match (started.by, wait.token) {
                    (By::Pipe(index, number), _) => {
                        let back = counts[index] - number;
                        wait.distance > 0 && covers(index) && back >= wait.distance.into()
                    }
                    (By::Token(started), Some((Token::Read, number))) => {
                        started == number && !is_writer
                    }
                    (By::Token(started), Some((_, number))) => started == number,
                    _ => false,
                }
            };
            owed.writers.retain(|started| !is_done(started, true));
            owed.readers.retain(|started| !is_done(started, false));
        }
    }

    fn is_near(&self, started: &Started) -> bool {
        match started.by {
            By::Token(_) => true,
            By::Pipe(index, number) => {
                let depth = if index == 2 { LONG_DEPTH } else { DEPTH };
                self.counts[index] - number <= depth
            }
        }
    }

    /// Goes past `own`, which reads the registers `reached` by address.
    pub(super) fn pass(&mut self, own: &IntelInstruction, reached: &[u32]) {
        let generation = self.shape.generation;
        if !generation.is_xe() {
            return;
        }
        if self.is_switching {
            assert!(
                own.opcode == Opcode::Sync && own.wait.distance == 1,
                "{own:?}"
            );
        }
        self.wait(own);
        let mut reads: Vec<Thing> = own
            .operands
            .iter()
            .flat_map(|operand| self.things(operand, own))
            .chain(reached.iter().copied().map(Thing::Register))
            .collect();
        reads.extend(
            own.predicate
                .map(|predicate| Thing::Flag(predicate.flag.at())),
        );
        let mut writes = self.things(&own.result, own);
        if own.opcode != Opcode::Sel {
            writes.extend(own.compared.map(|compared| Thing::Flag(compared.flag.at())));
        }
        if own.opcode == Opcode::Mach {
            reads.push(Thing::Accumulator);
            writes.push(Thing::Accumulator);
        }
        if let Some(message) = &own.message
            && (message.descriptor_by.is_some() || message.extended_by.is_some())
        {
            reads.push(Thing::Address);
        }
        let pipe = pipe_of(own, generation);
        let index = PIPES.iter().position(|&one| one == pipe);
        for (thing, is_write) in reads
            .iter()
            .map(|thing| (thing, false))
            .chain(writes.iter().map(|thing| (thing, true)))
        {
            let Some(owed) = self.owed.get(thing) else {
                continue;
            };
            let is_early = owed.writers.iter().any(|started| self.is_near(started));
            assert!(!is_early, "{thing:?} isn't written yet: {owed:?}, {own:?}");
            let is_read = is_write
                && owed.readers.iter().any(|started| {
                    let is_same = matches!(started.by, By::Pipe(one, _) if Some(one) == index);
                    !is_same && self.is_near(started)
                });
            assert!(!is_read, "{thing:?} is still read: {owed:?}, {own:?}");
        }
        let by = match (index, own.wait.token) {
            (Some(index), _) => {
                let number = self.counts[index];
                self.counts[index] += 1;
                By::Pipe(index, number)
            }
            (None, Some((Token::Set, number))) => By::Token(number),
            _ => {
                let is_last = own.message.as_ref().is_some_and(|message| message.is_last);
                let is_plain = own.opcode.is_jump() || matches!(own.opcode, Opcode::Sync);
                assert!(is_last || is_plain, "{own:?} has no number");
                self.is_switching = false;
                return;
            }
        };
        let started = Started {
            by,
            is_whole: own.is_whole,
        };
        for thing in reads {
            self.owed.entry(thing).or_default().readers.push(started);
        }
        for thing in writes {
            let readers = match by {
                By::Pipe(..) => Vec::new(),
                By::Token(_) => vec![started],
            };
            let writers = vec![started];
            self.owed.insert(thing, Owed { writers, readers });
        }
        self.is_switching =
            matches!(own.result, Operand::Named { number, .. } if number == named::CONTROL);
    }

    /// The thread ends: nothing may follow a change of how it computes without a wait.
    pub(super) fn end(&self) {
        assert!(!self.is_switching);
    }
}
