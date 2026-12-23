//! Says what each instruction waits for. From generation 12 on the GPU no longer keeps
//! instructions from reading a register before it is written: it runs its pipes side by side
//! and leaves it to the compiler to say how far back in one the last needed instruction is, and
//! which of the numbered messages under way must be done.

use super::instruction::{FLAG, IntelInstruction, Operand, Pipe, Token, Wait, named};
use super::opcodes::{Opcode, function};
use super::{Generation, Shape};
use crate::machine::follow::{Follower, follow};
use crate::machine::{Program, Step};
use alloc::vec::Vec;

const PIPES: usize = 4;
/// The most instructions a wait counts back.
const FURTHEST: u8 = 7;
/// Instructions after which the result of one is there without waiting.
const DEPTH: u8 = 10;
const LONG_DEPTH: u8 = 14;
const NEVER: u8 = u8::MAX;
/// Registers, flags, the accumulator and the address registers.
const GENERAL: usize = 256;
const FLAGS: usize = GENERAL;
const ACCUMULATOR: usize = FLAGS + 16;
const ADDRESS: usize = ACCUMULATOR + 1;
const PLACES: usize = ADDRESS + 1;

/// What is still under way for one register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending {
    /// How many instructions of each pipe started since the last that wrote it.
    written: [u8; PIPES],
    read: [u8; PIPES],
    /// Whether what wrote it ran for every lane.
    is_whole: bool,
    /// The messages that write it, and those that read it.
    results: u32,
    operands: u32,
}

impl Pending {
    const NONE: Self = Self {
        written: [NEVER; PIPES],
        read: [NEVER; PIPES],
        is_whole: false,
        results: 0,
        operands: 0,
    };
}

#[derive(Clone)]
struct Board {
    shape: Shape,
    places: Vec<Pending>,
    /// The messages that run for every lane.
    whole: u32,
    /// How many messages there were, which gives the next its number.
    count: u8,
}

const fn index_of(pipe: Pipe) -> Option<usize> {
    match pipe {
        Pipe::None | Pipe::All => None,
        Pipe::Float => Some(0),
        Pipe::Integer => Some(1),
        Pipe::Long => Some(2),
        Pipe::Math => Some(3),
    }
}

/// Whether it is given to another unit and done at any time later.
fn is_unordered(own: &IntelInstruction, generation: Generation) -> bool {
    own.opcode.is_send() || own.opcode == Opcode::Math && generation < Generation::Xe2
}

/// The pipe that runs it.
pub(super) fn pipe_of(own: &IntelInstruction, generation: Generation) -> Pipe {
    if own.opcode.is_jump() || matches!(own.opcode, Opcode::Sync | Opcode::Nop) {
        return Pipe::None;
    }
    if is_unordered(own, generation) {
        return Pipe::None;
    }
    if generation < Generation::Gfx12Half {
        return Pipe::Float;
    }
    if own.opcode == Opcode::Math {
        return Pipe::Math;
    }
    let is_wide = |operand: &Operand| operand.kind().bytes() == 8;
    let is_word = |operand: &Operand| !operand.kind().is_float() && operand.kind().bytes() == 4;
    let multiplies_words = match own.opcode {
        Opcode::Mul | Opcode::Mach => own.operands.iter().all(is_word),
        Opcode::Mad => own.operands[1..].iter().all(is_word),
        _ => false,
    };
    if is_wide(&own.result) || own.operands.iter().any(is_wide) || multiplies_words {
        return Pipe::Long;
    }
    match own.result.kind().is_float() {
        true => Pipe::Float,
        false => Pipe::Integer,
    }
}

/// The pipe a wait without one is about.
pub(super) fn assumed_pipe(own: &IntelInstruction, generation: Generation) -> Pipe {
    if generation < Generation::Gfx12Half {
        return Pipe::Float;
    }
    if own.opcode.is_send() {
        return Pipe::None;
    }
    let kinds = || own.operands.iter().map(|operand| operand.kind());
    if kinds().any(|kind| kind.bytes() == 8) {
        return Pipe::Long;
    }
    match kinds().any(|kind| !kind.is_float()) {
        true => Pipe::Integer,
        false => Pipe::Float,
    }
}

impl Board {
    fn new(shape: Shape) -> Self {
        Self {
            shape,
            places: alloc::vec![Pending::NONE; PLACES],
            whole: 0,
            count: 0,
        }
    }

    /// The places an operand or the result covers.
    fn covered(&self, operand: &Operand, own: &IntelInstruction) -> (usize, usize) {
        let size = u32::from(self.shape.generation.register_bytes());
        match operand {
            Operand::Region(region) if region.register.file == FLAG => {
                let at = FLAGS + usize::from(region.register.at());
                (at, at + 1)
            }
            Operand::Region(region) if region.register.file > FLAG => (ADDRESS, ADDRESS + 1),
            Operand::Region(region) => {
                let bytes = match own.opcode.is_send() {
                    true => {
                        let first = self.shape.byte_of(region.register);
                        Some((first, first + self.shape.bytes(region.register)))
                    }
                    false => IntelInstruction::bytes_of(operand, own.lanes, self.shape),
                };
                bytes.map_or((0, 0), |(first, end)| {
                    ((first / size) as usize, end.div_ceil(size) as usize)
                })
            }
            Operand::Named { number, .. } if *number == named::ACCUMULATOR => {
                (ACCUMULATOR, ACCUMULATOR + 1)
            }
            Operand::Indirect { .. } => (ADDRESS, ADDRESS + 1),
            _ => (0, 0),
        }
    }

    fn reads(&self, own: &IntelInstruction) -> Vec<(usize, usize)> {
        let mut reads: Vec<_> = own
            .operands
            .iter()
            .map(|operand| self.covered(operand, own))
            .collect();
        if own
            .operands
            .iter()
            .any(|operand| matches!(operand, Operand::Indirect { .. }))
        {
            reads.push((0, GENERAL));
        }
        if let Some(predicate) = own.predicate {
            let at = FLAGS + usize::from(predicate.flag.at());
            reads.push((at, at + 1));
        }
        if own.opcode == Opcode::Mach {
            reads.push((ACCUMULATOR, ACCUMULATOR + 1));
        }
        if let Some(message) = &own.message
            && (message.descriptor_by.is_some() || message.extended_by.is_some())
        {
            reads.push((ADDRESS, ADDRESS + 1));
        }
        reads
    }

    fn writes(&self, own: &IntelInstruction) -> Vec<(usize, usize)> {
        let mut writes = alloc::vec![self.covered(&own.result, own)];
        if let Some(compared) = own.compared {
            let at = FLAGS + usize::from(compared.flag.at());
            writes.push((at, at + 1));
        }
        if own.opcode == Opcode::Mach {
            writes.push((ACCUMULATOR, ACCUMULATOR + 1));
        }
        writes
    }

    fn tokens(&self) -> u8 {
        match self.shape.generation {
            Generation::Xe3 => 32,
            _ => 16,
        }
    }

    fn settle(&mut self, tokens: u32, is_written: bool) {
        for place in &mut self.places {
            if is_written {
                place.results &= !tokens;
            }
            place.operands &= !tokens;
        }
    }
}

/// What one instruction has to wait for.
#[derive(Default)]
struct Needs {
    distances: [Option<u8>; PIPES],
    /// Whether one of these ran for every lane.
    is_whole: bool,
    results: u32,
    operands: u32,
}

impl Needs {
    /// The one wait for all the pipes in it.
    fn ordered(&self, generation: Generation) -> Option<(u8, Pipe)> {
        let mut found: Option<(u8, Pipe)> = None;
        for (distance, pipe) in
            self.distances
                .iter()
                .zip([Pipe::Float, Pipe::Integer, Pipe::Long, Pipe::Math])
        {
            let Some(distance) = distance else {
                continue;
            };
            found = Some(match found {
                None => (*distance, pipe),
                Some((least, _)) => (least.min(*distance), Pipe::All),
            });
        }
        found.map(|(distance, pipe)| {
            let pipe = match generation < Generation::Gfx12Half {
                true => Pipe::None,
                false => pipe,
            };
            (distance.min(FURTHEST), pipe)
        })
    }
}

fn sync(wait: Wait) -> IntelInstruction {
    IntelInstruction {
        wait,
        ..IntelInstruction::sync(function::NOTHING)
    }
}

impl Follower<IntelInstruction> for Board {
    fn meet(&mut self, other: &Self) -> bool {
        let mut is_changed = false;
        for (mine, other) in self.places.iter_mut().zip(&other.places) {
            let before = *mine;
            for (mine, &other) in mine.written.iter_mut().zip(&other.written) {
                *mine = (*mine).min(other);
            }
            for (mine, &other) in mine.read.iter_mut().zip(&other.read) {
                *mine = (*mine).min(other);
            }
            mine.is_whole |= other.is_whole;
            mine.results |= other.results;
            mine.operands |= other.operands;
            is_changed |= before != *mine;
        }
        let whole = self.whole | other.whole;
        is_changed |= whole != self.whole;
        self.whole = whole;
        is_changed
    }

    fn pass(&mut self, own: &mut IntelInstruction, before: &mut Vec<IntelInstruction>) -> bool {
        let generation = self.shape.generation;
        let pipe = pipe_of(own, generation);
        let own_pipe = index_of(pipe);
        let (reads, writes) = (self.reads(own), self.writes(own));
        let mut needs = Needs::default();
        let mut note = |place: &Pending, ages: &[u8; PIPES], skips: Option<usize>| {
            for (index, &age) in ages.iter().enumerate() {
                let depth = if index == 2 { LONG_DEPTH } else { DEPTH };
                if age >= depth || Some(index) == skips {
                    continue;
                }
                let distance = needs.distances[index].get_or_insert(NEVER);
                *distance = (*distance).min(age + 1);
                needs.is_whole |= place.is_whole;
            }
        };
        let mut tokens = (0u32, 0u32);
        for &(first, end) in &reads {
            for place in &self.places[first..end] {
                note(place, &place.written, None);
                tokens.0 |= place.results;
            }
        }
        for &(first, end) in &writes {
            for place in &self.places[first..end] {
                note(place, &place.written, None);
                note(place, &place.read, own_pipe);
                tokens.0 |= place.results;
                tokens.1 |= place.operands;
            }
        }
        (needs.results, needs.operands) = (tokens.0, tokens.1 & !tokens.0);
        let is_masked = !own.is_whole && generation < Generation::Xe2;
        let mut ordered = needs.ordered(generation);
        if let Some((distance, pipe)) = ordered
            && is_masked
            && needs.is_whole
        {
            before.push(sync(Wait {
                distance,
                pipe,
                token: None,
            }));
            ordered = None;
        }
        self.settle(needs.results, true);
        self.settle(needs.operands, false);
        let mut waits: Vec<(Token, u8)> = Vec::new();
        for number in 0..self.tokens() {
            if needs.results >> number & 1 != 0 {
                waits.push((Token::Written, number));
            } else if needs.operands >> number & 1 != 0 {
                waits.push((Token::Read, number));
            }
        }
        let gets_token = is_unordered(own, generation)
            && !own.message.as_ref().is_some_and(|message| message.is_last);
        let assumed = assumed_pipe(own, generation);
        let is_new = generation >= Generation::Xe2;
        let mut wait = Wait::default();
        if gets_token {
            let number = self.count % self.tokens();
            self.count = (self.count + 1) % self.tokens();
            self.settle(1 << number, true);
            wait.token = Some((Token::Set, number));
            if let Some((distance, pipe)) = ordered {
                let pipe = match (is_new, pipe) {
                    (true, Pipe::Float | Pipe::Integer) => Some(pipe),
                    (true, _) => Some(Pipe::All),
                    (false, Pipe::None) => Some(Pipe::None),
                    (false, pipe) => (pipe == assumed).then_some(pipe),
                };
                match pipe {
                    Some(pipe) => (wait.distance, wait.pipe) = (distance, pipe),
                    None => before.push(sync(Wait {
                        distance,
                        pipe: ordered.map_or(Pipe::None, |(_, pipe)| pipe),
                        token: None,
                    })),
                }
            }
            for places in [&reads, &writes] {
                for &(first, end) in places {
                    for place in &mut self.places[first..end] {
                        place.operands |= 1 << number;
                    }
                }
            }
            for &(first, end) in &writes {
                for place in &mut self.places[first..end] {
                    *place = Pending {
                        results: 1 << number,
                        ..Pending::NONE
                    };
                }
            }
            match own.is_whole {
                true => self.whole |= 1 << number,
                false => self.whole &= !(1 << number),
            }
        } else {
            if let Some((distance, pipe)) = ordered {
                (wait.distance, wait.pipe) = (distance, pipe);
            }
            let fits = |token: Token, number: u8| {
                let is_seen = !is_masked || self.whole >> number & 1 == 0;
                let is_together = match (ordered, is_new, token) {
                    (None, ..) => true,
                    (Some((_, pipe)), false, Token::Written) => {
                        pipe == Pipe::None || pipe == assumed
                    }
                    (Some(_), false, _) => false,
                    (Some((_, Pipe::All)), true, token) => token == Token::Written,
                    (Some((_, pipe)), true, _) => pipe == assumed,
                };
                is_seen && is_together && own.opcode != Opcode::Sync
            };
            if let Some(index) = waits
                .iter()
                .position(|&(token, number)| fits(token, number))
            {
                wait.token = Some(waits.remove(index));
            }
        }
        for token in waits {
            before.push(sync(Wait {
                token: Some(token),
                ..Wait::default()
            }));
        }
        if own.opcode != Opcode::Sync {
            own.wait = wait;
        }
        if let Some(index) = own_pipe {
            for place in &mut self.places {
                for ages in [&mut place.written, &mut place.read] {
                    ages[index] = ages[index].saturating_add(1);
                }
            }
            for &(first, end) in &reads {
                for place in &mut self.places[first..end] {
                    place.read[index] = 0;
                }
            }
            for &(first, end) in &writes {
                for place in &mut self.places[first..end] {
                    *place = Pending {
                        is_whole: own.is_whole,
                        ..Pending::NONE
                    };
                    place.written[index] = 0;
                }
            }
        }
        true
    }
}

/// Gives every message its number and every instruction what it waits for.
pub(super) fn put_waits(program: &mut Program<IntelInstruction>, shape: Shape) {
    if !shape.generation.is_xe() {
        return;
    }
    follow(program, Board::new(shape));
    settle_control(program, shape.generation);
}

/// Has a change of how the thread computes wait for all before it, and all after it wait for
/// the change.
fn settle_control(program: &mut Program<IntelInstruction>, generation: Generation) {
    let last_of = |pipe: Pipe| Wait {
        distance: 1,
        pipe: match generation < Generation::Gfx12Half {
            true => Pipe::None,
            false => pipe,
        },
        token: None,
    };
    for block in &mut program.blocks {
        let mut index = 0;
        while index < block.steps.len() {
            if let Step::Own(own) = &mut block.steps[index]
                && matches!(own.result, Operand::Named { number, .. } if number == named::CONTROL)
            {
                own.wait = last_of(Pipe::All);
                let wait = last_of(pipe_of(own, generation));
                index += 1;
                block.steps.insert(index, Step::Own(sync(wait)));
            }
            index += 1;
        }
    }
}
