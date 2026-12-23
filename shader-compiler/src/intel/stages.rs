//! How the program of each stage starts and ends: taking what the hardware hands over, and
//! handing on what the shader made.

use super::arguments::{Argument, Layout, Position};
use super::glue::{flag_bits, gather, live_flag, move_words, scratch_lanes, scratch_surface};
use super::images::half_of;
use super::instruction::{
    IntelInstruction, Message, Operand, Piece, SCALAR, Stride, Type, VECTOR, named,
};
use super::memory::{lsc, word_at};
use super::opcodes::{Opcode, Unit};
use super::prepare::{input_of, own};
use super::select::{Pointed, Selector};
use super::{CompileError, Generation, Shape, UserData};
use crate::ir::{Alu, Kind, Ordered, Shader, Slot, Stage, Value, slot};
use crate::machine::{Move, Register, Source};
use alloc::collections::BTreeSet;
use alloc::vec::Vec;

/// The word of the header that says how many threads a workgroup has.
pub(super) const BARRIER_WORD: u32 = 2;
const SCRATCH_WORD: u32 = 5;
/// The first of the header's words with the places of the quads, one after another.
const FIRST_QUAD_WORD: u32 = 10;
/// The word whose lower half says which fragments the thread draws.
const COVERED_WORD: u32 = 15;
/// The first register the thread's last message may be in.
const FIRST_LAST_REGISTER: u16 = 112;
const MOST_COLOURS: Slot = 8;
/// The most bytes of the registers all lanes share.
const MOST_SHARED_BYTES: u16 = 2048;

/// The words of the header with the places of the quads.
pub(super) fn quad_words(shape: Shape) -> impl Iterator<Item = u32> {
    (0..u32::from(shape.lanes / 4)).map(|quad| FIRST_QUAD_WORD + quad)
}

/// The components of each slot a shader writes.
pub(super) struct Written(BTreeSet<(Slot, u8)>);

impl Written {
    pub(super) fn by(shader: &Shader) -> Self {
        let mut written = BTreeSet::new();
        shader.body.for_each(&mut |operation| {
            if let Kind::WriteOutput {
                slot,
                component,
                values,
                ..
            } = &operation.kind
            {
                let components = (*component..).zip(values.as_slice());
                written.extend(components.map(|(component, _)| (*slot, component)));
            }
        });
        Self(written)
    }

    pub(super) fn has(&self, slot: Slot) -> bool {
        self.0.range((slot, 0)..=(slot, u8::MAX)).next().is_some()
    }

    /// The components of `first` and the slot after it.
    pub(super) fn count(&self, first: Slot) -> u8 {
        self.0.range((first, 0)..=(first + 1, u8::MAX)).count() as u8
    }

    /// The place of the first slot that isn't the hardware's own.
    pub(super) fn first_passed(&self) -> u8 {
        let has_distances = self.count(slot::CLIP_DISTANCE) + self.count(slot::CULL_DISTANCE) > 0;
        if has_distances { 4 } else { 2 }
    }
}

/// What the thread was handed that its last messages need again.
struct Handed {
    /// The first two registers, or for vertices the places of what they write.
    header: Option<Register>,
}

impl Selector<'_> {
    /// Writes the whole program.
    pub(super) fn write(&mut self, layout: &Layout, has_scratch: bool) {
        let handed = self.start(layout, has_scratch);
        self.body();
        self.gather_stopped();
        match (self.shader.stage, handed.header) {
            (Stage::Fragment, header) => self.finish_fragment(header),
            (Stage::Vertex, Some(places)) => self.finish_vertex(places),
            (_, Some(header)) => self.finish_compute(header),
            _ => {}
        }
        self.settle();
    }

    /// A word of the registers the thread starts with.
    fn given_word(&self, byte: u32) -> Operand {
        let size = u32::from(self.generation().register_bytes());
        let shared = u32::from(self.shape.shared) * size;
        if byte < shared {
            return Operand::of(Register::fixed(SCALAR, (byte / 4) as u16, 1), Type::U32);
        }
        let unit = (byte - shared) / size;
        Operand::at(
            Register::fixed(VECTOR, unit as u16, 1),
            (byte % size) as u16,
            Type::U32,
            Stride::ONE,
        )
    }

    /// Copies each lane's word out of the registers the thread starts with.
    fn take_row(&mut self, numbers: [u16; 2]) -> Register {
        let Shape { shared, lanes, .. } = self.shape;
        let words = self.generation().register_bytes() / 4;
        let row = self.shape.row();
        let result = self.vector_register(1);
        let mut moves = Vec::new();
        for (part, number) in (0..row).zip(numbers) {
            let to = result.part(part, 1);
            if number >= shared {
                let from = Register::fixed(VECTOR, number - shared, 1);
                moves.push(Move {
                    to,
                    from: Source::Register(from),
                });
                continue;
            }
            let from = Register::fixed(SCALAR, number * u16::from(words), words);
            self.push(IntelInstruction {
                first: part * words,
                ..IntelInstruction::new(
                    Opcode::Mov,
                    lanes / row,
                    Operand::of(to, Type::U32),
                    &[Operand::at(from, 0, Type::U32, Stride::every(1))],
                )
            });
        }
        self.moves(moves);
        result
    }

    /// Copies `count` words from the start of the thread's register `first` on.
    fn take_registers(&mut self, first: u8, count: u8) -> Register {
        let words = self.generation().register_bytes() / 4;
        let from = Register::fixed(SCALAR, u16::from(first * words), count);
        let result = self.aligned_register(count);
        let mut at = 0;
        while at < count {
            let run = (2 * words).min(count - at);
            self.push(move_words(result.part(at, run), from.part(at, run), run));
            at += run;
        }
        result
    }

    /// Takes the hardware's words out of the way and gets ready to reach memory.
    fn start(&mut self, layout: &Layout, has_scratch: bool) -> Handed {
        let reserved = 1 + super::glue::RESERVED_WORDS * 4 / self.register_size();
        let is_crowded = layout.registers + reserved > self.shape.shared;
        if has_scratch && is_crowded && self.shape.shared * self.register_size() < MOST_SHARED_BYTES
        {
            self.error.get_or_insert(CompileError::OutOfRegisters);
        }
        if has_scratch && !is_crowded {
            self.point_to_scratch();
        }
        for (&argument, &place) in &layout.places {
            let register = match place {
                Position::Byte(byte) => {
                    let word = self.given_word(byte);
                    self.join(SCALAR, &[word])
                }
                Position::Row(numbers) => self.take_row(numbers),
            };
            self.arguments.insert(argument, register);
        }
        let header = self.take_header();
        if self.live.is_some() {
            let covered = self.given_word(COVERED_WORD * 4).read_as(Type::U16);
            self.push(IntelInstruction::whole(
                Opcode::Mov,
                1,
                flag_bits(live_flag(self.shape)),
                &[covered],
            ));
        }
        self.take_planes(layout);
        self.take_driver_words(layout);
        if has_scratch && is_crowded {
            self.point_to_scratch();
        }
        self.set_float_control();
        if layout.is_pulled
            && let Some(places) = header
        {
            self.pull_attributes(places);
        }
        Handed { header }
    }

    fn register_size(&self) -> u16 {
        self.generation().register_bytes().into()
    }

    /// Keeps the registers the thread's last messages start from.
    fn take_header(&mut self) -> Option<Register> {
        let words = self.generation().register_bytes() / 4;
        match self.shader.stage {
            Stage::Vertex => Some(self.take_registers(1, self.lanes())),
            Stage::Fragment => self
                .needs_target_header()
                .then(|| self.take_registers(0, 2 * words)),
            _ => Some(self.take_registers(0, words)),
        }
    }

    /// The driver's words, and the full addresses of what they name.
    fn take_driver_words(&mut self, layout: &Layout) {
        let prepared = self.prepared;
        let size = u32::from(self.register_size());
        let first = u32::from(layout.first_words) * size;
        let count = prepared.user_data.len();
        let words: Vec<Operand> = match layout.is_in_memory {
            true => {
                let start = [0, 4].map(|byte| self.given_word(first + byte));
                let start = self.join(SCALAR, &start);
                self.load_from(start, count as u8)
            }
            false => (0..crate::ir::number(count))
                .map(|index| self.given_word(first + index * 4))
                .collect(),
        };
        for ((index, word), &data) in (0..).zip(words).zip(&prepared.user_data) {
            let pointed = match data {
                UserData::Table(table) => Pointed::Table(table),
                UserData::PushConstants => Pointed::PushConstants,
                UserData::Constants => Pointed::Constants,
                _ => {
                    if layout.is_in_memory {
                        let register = self.join(SCALAR, &[word]);
                        self.arguments.insert(Argument::user(index), register);
                    }
                    continue;
                }
            };
            let high = Operand::word(self.options.address_high);
            let address = self.join(SCALAR, &[word, high]);
            self.pointers.push((pointed, address));
        }
    }

    /// Notes where this thread's scratch memory is and where in it each lane's words are.
    fn point_to_scratch(&mut self) {
        const PLACE_BITS: u32 = !0x3FF;
        const TO_MESSAGE: u32 = 4;
        const FIRST_EIGHT: Operand = Operand::Bits(0x7654_3210, Type::U4s);
        const EIGHT: u8 = 8;
        const WORD_SHIFT: u32 = 2;
        let given = self.given_word(SCRATCH_WORD * 4);
        let place = self.shared(Opcode::And, &[given, Operand::word(PLACE_BITS)]);
        let place = Operand::of(place, Type::U32);
        let row = scratch_lanes(self.shape);
        let at = |lane: u8| Operand::at(row, u16::from(lane) * 4, Type::U32, Stride::every(1));
        let lanes = self.lanes();
        self.push(IntelInstruction::whole(
            Opcode::Mov,
            EIGHT,
            at(0),
            &[FIRST_EIGHT],
        ));
        if lanes > EIGHT {
            let operands = [at(0), Operand::word(EIGHT.into())];
            self.push(IntelInstruction {
                is_updated: true,
                ..IntelInstruction::whole(Opcode::Add, EIGHT, at(EIGHT), &operands)
            });
        }
        let operands = [at(0), Operand::word(WORD_SHIFT)];
        self.push(IntelInstruction::whole(
            Opcode::Shl,
            lanes,
            at(0),
            &operands,
        ));
        if self.generation().has_lsc() {
            let surface = Operand::of(scratch_surface(self.shape), Type::U32);
            let operands = [place, Operand::word(TO_MESSAGE)];
            self.push(IntelInstruction::whole(Opcode::Shr, 1, surface, &operands));
        } else {
            self.push(IntelInstruction::whole(
                Opcode::Add,
                lanes,
                at(0),
                &[at(0), place],
            ));
        }
    }

    /// Has the thread keep the numbers too small for a float's full precision where the shader
    /// needs them.
    fn set_float_control(&mut self) {
        const KEEP_DOUBLES: u32 = 1 << 6;
        const KEEP_FLOATS: u32 = 1 << 7;
        const KEEP_HALVES: u32 = 1 << 10;
        let floats = self.shader.floats;
        let mut has_halves = floats.keep_small_others;
        self.shader.body.for_each(&mut |operation| {
            has_halves |= matches!(operation.kind, Kind::Alu { alu: Alu::FToF, .. });
        });
        let mut bits = 0;
        if floats.keep_small_32 {
            bits |= KEEP_FLOATS;
        }
        if floats.keep_small_others {
            bits |= KEEP_DOUBLES;
        }
        if has_halves {
            bits |= KEEP_HALVES;
        }
        if bits == 0 {
            return;
        }
        let control = |stride| Operand::Named {
            number: named::CONTROL,
            byte: 0,
            kind: Type::U32,
            stride,
        };
        self.push(IntelInstruction {
            is_switched: true,
            ..IntelInstruction::whole(
                Opcode::Or,
                1,
                control(Stride::every(1)),
                &[control(Stride::ONE), Operand::word(bits)],
            )
        });
    }

    /// Copies what the hardware computed of each input a fragment shader reads.
    fn take_planes(&mut self, layout: &Layout) {
        const TRIPLES_IN_REGISTER: u32 = 5;
        const TRIPLE_BYTES: u32 = 12;
        const INPUT_BYTES: u32 = 64;
        const COMPONENT_BYTES: u32 = 16;
        let mut used = BTreeSet::new();
        self.shader.body.for_each(&mut |operation| {
            if let Kind::Own(asked) = &operation.kind
                && matches!(asked.number, own::INTERPOLATE | own::PLANE)
            {
                let (input, component, ..) = input_of(asked.detail);
                used.insert((input, component));
            }
        });
        let size = u32::from(self.register_size());
        let first = u32::from(layout.first_inputs) * size;
        for (input, component) in used {
            let (place, part) = (u32::from(input), u32::from(component));
            let bytes = if self.generation().is_xe2() {
                let index = place * 4 + part;
                let at = first
                    + index / TRIPLES_IN_REGISTER * size
                    + index % TRIPLES_IN_REGISTER * TRIPLE_BYTES;
                [at, at + 4, at + 8]
            } else {
                let at = first + place * INPUT_BYTES + part * COMPONENT_BYTES;
                [at + 12, at, at + 4]
            };
            let words = bytes.map(|byte| self.given_word(byte));
            let plane = self.join(SCALAR, &words);
            self.planes.insert((input, component), plane);
        }
    }

    /// Reads the attributes from where the hardware put them, each as four components.
    fn pull_attributes(&mut self, places: Register) {
        const COMPONENTS: u8 = 4;
        let count = crate::ir::number(self.options.attributes.len());
        for attribute in 0..count {
            let mut last = None;
            let mut is_read = [false; COMPONENTS as usize];
            self.shader.body.for_each(&mut |operation| {
                if let Kind::Own(asked) = &operation.kind
                    && asked.number == own::ARGUMENT
                {
                    for component in 0..COMPONENTS {
                        if Argument::attribute(attribute, component).0 == asked.detail {
                            is_read[usize::from(component)] = true;
                            last = last.max(Some(component));
                        }
                    }
                }
            });
            let Some(last) = last else {
                continue;
            };
            let to = self.vector_register(last + 1);
            let message = self.slot_message(attribute, last + 1, false);
            self.push(IntelInstruction::send(
                self.lanes(),
                message,
                Some(to),
                places,
                None,
            ));
            for component in 0..=last {
                if is_read[usize::from(component)] {
                    let argument = Argument::attribute(attribute, component);
                    let word = self.word_of(to, component);
                    self.arguments.insert(argument, word);
                }
            }
        }
    }

    /// The message that writes, or reads, what each vertex has from its group of four words at
    /// `place` on.
    fn slot_message(&self, place: u32, components: u8, is_store: bool) -> Message {
        const GROUP_BYTES: u32 = 16;
        const PLACE_AT: u32 = 4;
        const NEW_PLACE_AT: u32 = 12;
        const COMPONENTS_AT: u32 = 12;
        const WRITE: u32 = 7;
        const READ: u32 = 8;
        const PAST_FIRST_CACHE: u32 = 2 << 16;
        if !self.generation().is_xe2() {
            let operation = if is_store { WRITE } else { READ };
            return Message::new(Unit::Urb, operation | place << PLACE_AT);
        }
        let operation = match is_store {
            true => lsc::STORE_MASKED,
            false => lsc::LOAD_MASKED,
        };
        let components = ((1 << components) - 1) << COMPONENTS_AT;
        let more = lsc::ADDRESS_32 | lsc::DATA_32 | PAST_FIRST_CACHE;
        Message {
            extended: (place * GROUP_BYTES) << NEW_PLACE_AT,
            ..Message::new(Unit::Urb, operation | components | more)
        }
    }

    /// The registers at the end of the thread's, from the first its last message may be in.
    fn last_registers(&self, after: u8, count: u8) -> Register {
        let first = FIRST_LAST_REGISTER - self.shape.shared + u16::from(after);
        Register::fixed(VECTOR, first, count)
    }

    fn output_word(&mut self, slot: Slot, component: u8) -> Operand {
        match self.outputs.get(&(slot, component)) {
            Some(&value) => self.read(value, Type::U32),
            None => Operand::ZERO,
        }
    }

    fn output_words(&mut self, slot: Slot) -> [Operand; 4] {
        [0, 1, 2, 3].map(|component| self.output_word(slot, component))
    }

    /// Has what the thread wrote be there before it ends.
    fn settle_writes(&mut self) {
        let mut has_writes = false;
        self.shader.body.for_each(&mut |operation| {
            has_writes |= matches!(
                operation.kind,
                Kind::Write { .. }
                    | Kind::Atomic { .. }
                    | Kind::WriteImage(..)
                    | Kind::AtomicImage { .. }
            );
        });
        if has_writes && self.generation().has_lsc() {
            let written = Ordered {
                buffers: true,
                ..Ordered::default()
            };
            self.fence(written, true);
        }
    }

    /// What each vertex hands on, in groups of four words.
    fn vertex_slots(&mut self) -> Vec<[Operand; 4]> {
        let header = [
            slot::SHADING_RATE,
            slot::LAYER,
            slot::VIEWPORT,
            slot::POINT_SIZE,
        ];
        let mut slots = alloc::vec![header.map(|slot| self.output_word(slot, 0))];
        slots.push(self.output_words(slot::POSITION));
        let distances: Vec<Value> = [slot::CLIP_DISTANCE, slot::CULL_DISTANCE]
            .into_iter()
            .flat_map(|first| self.outputs.range((first, 0)..=(first + 1, u8::MAX)))
            .map(|(_, &value)| value)
            .collect();
        if !distances.is_empty() {
            let mut eight = [Operand::ZERO; 8];
            for (to, value) in eight.iter_mut().zip(distances) {
                *to = self.read(value, Type::U32);
            }
            let [a, b, c, d, e, f, g, h] = eight;
            slots.extend([[a, b, c, d], [e, f, g, h]]);
        }
        let passed = self.options.passed;
        slots.extend(passed.iter().map(|&slot| self.output_words(slot)));
        slots
    }

    fn finish_vertex(&mut self, places: Register) {
        let slots = self.vertex_slots();
        self.settle_writes();
        let together = if self.generation().is_xe2() { 1 } else { 2 };
        let lanes = self.all_lanes();
        let row = self.shape.row();
        let messages = slots.len().div_ceil(together);
        for (index, run) in slots.chunks(together).enumerate() {
            let is_last = index + 1 == messages;
            let numbers: Vec<Vec<Operand>> = run
                .iter()
                .flatten()
                .map(|&word| alloc::vec![word])
                .collect();
            let place = crate::ir::number(index * together);
            let mut message = self.slot_message(place, 4, true);
            message.is_last = is_last;
            let (first, data) = match is_last {
                true => {
                    let first = self.last_registers(0, row);
                    self.push(move_words(first, places, self.lanes()));
                    let data = self.last_registers(row, numbers.len() as u8 * row);
                    self.fill_payload(data, &numbers, lanes);
                    (first, data)
                }
                false => (places, self.payload(&numbers, lanes)),
            };
            self.push(IntelInstruction::send(
                self.lanes(),
                message,
                None,
                first,
                Some(data),
            ));
        }
    }

    /// The colours a fragment gives that have a target.
    fn colours(&self) -> Vec<u8> {
        let written = Written::by(self.shader);
        (0..MOST_COLOURS)
            .filter(|&colour| self.options.targets[usize::from(colour)] && written.has(colour))
            .map(|colour| colour as u8)
            .collect()
    }

    /// Whether a message for the targets starts with the thread's header.
    fn needs_target_header(&self) -> bool {
        let has_two = Written::by(self.shader).has(slot::SECOND_COLOUR);
        self.generation().is_nine() && (has_two || self.colours().len() > 1)
    }

    fn finish_fragment(&mut self, header: Option<Register>) {
        self.settle_writes();
        let colours = self.colours();
        let Some((&last, before)) = colours.split_last() else {
            self.write_target(None, true, header);
            return;
        };
        for &colour in before {
            self.write_target(Some(colour), false, header);
        }
        self.write_target(Some(last), true, header);
    }

    /// The header of a message for a target, from the one the thread was handed.
    fn target_header(&mut self, header: Register, target: u8, flags: u32) -> Vec<(Piece, Operand)> {
        const EIGHT: u8 = 8;
        const TARGET_WORD: u16 = 2;
        let mut parts: Vec<(Piece, Operand)> = [0, EIGHT]
            .into_iter()
            .map(|word| {
                let byte = u16::from(word) * 4;
                let piece = Piece {
                    byte,
                    kind: Type::U32,
                    every: 1,
                    first: 0,
                    lanes: EIGHT,
                };
                let from = Operand::at(header, byte, Type::U32, Stride::every(1));
                (piece, from)
            })
            .collect();
        if flags != 0 {
            let word = Operand::of(header.part(0, 1), Type::U32);
            let word = self.shared(Opcode::Or, &[word, Operand::word(flags)]);
            parts.push(word_at(0, Operand::of(word, Type::U32)));
        }
        if target > 0 {
            parts.push(word_at(TARGET_WORD, Operand::word(target.into())));
        }
        if let Some(live) = self.live {
            let piece = Piece {
                byte: COVERED_WORD as u16 * 4,
                kind: Type::U16,
                every: 1,
                first: 0,
                lanes: 1,
            };
            parts.push((piece, flag_bits(live)));
        }
        parts
    }

    /// Hands one colour, with the depth, stencil and samples covered, to its target.
    fn write_target(&mut self, target: Option<u8>, is_last: bool, header: Option<Register>) {
        const HEADER_ALPHA: u32 = 1 << 11;
        const HEADER_STENCIL: u32 = 1 << 14;
        let size = self.register_size();
        let lanes = self.all_lanes();
        let row = u16::from(self.lanes()) * 4;
        let number = target.unwrap_or(0);
        let has = |this: &Self, slot: Slot| this.outputs.contains_key(&(slot, 0));
        let has_alpha = self.options.is_alpha_coverage && number > 0;
        let has_stencil = has(self, slot::FRAGMENT_STENCIL);
        let has_samples = has(self, slot::SAMPLE_MASK);
        let has_depth = has(self, slot::FRAGMENT_DEPTH);
        let has_second = Written::by(self.shader).has(slot::SECOND_COLOUR);
        let mut parts = Vec::new();
        let mut byte = 0;
        if let Some(header) = header {
            let mut flags = 0;
            if has_alpha {
                flags |= HEADER_ALPHA;
            }
            if has_stencil {
                flags |= HEADER_STENCIL;
            }
            parts = self.target_header(header, number, flags);
            byte += 2 * size;
        }
        let mut rows = Vec::new();
        if has_alpha {
            rows.push(self.output_word(0, 3));
        }
        for word in rows.drain(..) {
            parts.extend(self.number_parts(byte, &[word], lanes));
            byte += row;
        }
        if has_samples {
            let samples = half_of(self.output_word(slot::SAMPLE_MASK, 0), false);
            parts.push((Self::packed_piece(byte, Type::U16, lanes.1), samples));
            byte += size;
        }
        match target {
            Some(target) => rows.extend(self.output_words(target.into())),
            None => rows.extend([Operand::ZERO; 4]),
        }
        if has_second {
            rows.extend(self.output_words(slot::SECOND_COLOUR));
        }
        if has_depth {
            rows.push(self.output_word(slot::FRAGMENT_DEPTH, 0));
        }
        for word in rows {
            parts.extend(self.number_parts(byte, &[word], lanes));
            byte += row;
        }
        if has_stencil && let Some(&stencil) = self.outputs.get(&(slot::FRAGMENT_STENCIL, 0)) {
            let stencil = Operand::of(self.read_vector(stencil), Type::U8);
            parts.push((Self::packed_piece(byte, Type::U8, lanes.1), stencil));
            byte += size;
        }
        let payload = match is_last {
            true => self.last_registers(0, (byte / size) as u8),
            false => self.aligned_register((byte / 4) as u8),
        };
        self.push(gather(payload, parts));
        let extras = Extras {
            has_alpha,
            has_stencil,
            has_depth,
            has_samples,
            has_second,
        };
        let mut message = self.target_message(target, &extras, is_last);
        message.has_header = header.is_some();
        let own = IntelInstruction {
            opcode: Opcode::SendInOrder,
            ..IntelInstruction::send(self.lanes(), message, None, payload, None)
        };
        let own = self.in_live_lanes(own);
        self.push(own);
    }

    /// Where numbers smaller than a word, one after another, go in a message.
    const fn packed_piece(byte: u16, kind: Type, lanes: u8) -> Piece {
        Piece {
            byte,
            kind,
            every: 1,
            first: 0,
            lanes,
        }
    }

    fn target_message(&self, target: Option<u8>, extras: &Extras, is_last: bool) -> Message {
        const WRITE: u32 = 12 << 14;
        const LAST_TARGET: u32 = 1 << 12;
        const COARSE: u32 = 1 << 18;
        const NO_TARGET: u32 = 1 << 20;
        const ALPHA: u32 = 1 << 15;
        const STENCIL: u32 = 1 << 14;
        const DEPTH: u32 = 1 << 13;
        const SAMPLES: u32 = 1 << 12;
        let generation = self.generation();
        let number = u32::from(target.unwrap_or(0));
        let kind = match (extras.has_second, self.lanes(), generation.is_xe2()) {
            (true, ..) => 2,
            (false, 8, false) => 4,
            _ => 0,
        };
        let mut descriptor = number | kind << 8 | WRITE;
        if is_last {
            descriptor |= LAST_TARGET;
        }
        if self.options.is_coarse {
            descriptor |= COARSE;
        }
        let flag = |is_set: bool, bit: u32| if is_set { bit } else { 0 };
        let common = flag(target.is_none(), NO_TARGET) | flag(extras.has_alpha, ALPHA);
        let extended = if generation.is_xe2() {
            common
                | number << 21
                | flag(extras.has_stencil, STENCIL)
                | flag(extras.has_depth, DEPTH)
                | flag(extras.has_samples, SAMPLES)
        } else if generation >= Generation::Gfx11 {
            common | number << 12
        } else {
            0
        };
        Message {
            extended,
            is_last,
            ..Message::new(Unit::RenderCache, descriptor)
        }
    }

    fn finish_compute(&mut self, header: Register) {
        const KEEP_PLACES: u32 = 1 << 4;
        let last = self.last_registers(0, 1);
        self.push(move_words(last, header, header.size));
        let generation = self.generation();
        let message = match (generation.has_lsc(), generation.is_nine()) {
            (true, _) => Message::new(Unit::Gateway, 0),
            (false, true) => Message::new(Unit::ThreadSpawner, KEEP_PLACES),
            (false, false) => Message::new(Unit::ThreadSpawner, 0),
        };
        let message = Message {
            is_last: true,
            ..message
        };
        self.push(IntelInstruction {
            is_whole: true,
            ..IntelInstruction::send(8, message, None, last, None)
        });
    }

    /// Where the upper left pixel of each lane's quad is along `axis`.
    pub(super) fn quad_place(&mut self, result: Value, axis: u8) {
        const HALF: u32 = 16;
        const LOW: u32 = 0xFFFF;
        let words: Vec<Operand> = quad_words(self.shape)
            .map(|word| Operand::of(self.argument(Argument::header(word)), Type::U32))
            .collect();
        let quads = self.join(SCALAR, &words);
        let from = Operand::at(quads, 0, Type::U32, Stride::of(1, 4, 0));
        let both = Operand::of(self.by_lane(Opcode::Mov, &[from]), Type::U32);
        let place = match axis {
            0 => self.by_lane(Opcode::And, &[both, Operand::word(LOW)]),
            _ => self.by_lane(Opcode::Shr, &[both, Operand::word(HALF)]),
        };
        self.keep(result, place);
    }

    /// An input's component at the first vertex, and how much it differs at the others.
    fn plane_words(&mut self, detail: u32) -> [Operand; 3] {
        let (input, component, ..) = input_of(detail);
        let Some(&plane) = self.planes.get(&(input, component)) else {
            return [Operand::Bits(0, Type::F32); 3];
        };
        let [first, second, third] =
            [0, 1, 2].map(|word| Operand::of(plane.part(word, 1), Type::F32));
        if !self.prepared.has_vertex_values {
            return [first, second, third];
        }
        let [second, third] = [second, third].map(|value| {
            let operands = [value, first.negated()];
            Operand::of(
                self.compute(Opcode::Add, Type::F32, SCALAR, &operands),
                Type::F32,
            )
        });
        [first, second, third]
    }

    pub(super) fn interpolate(&mut self, result: Value, detail: u32, weights: [Value; 2]) {
        let [first, second, third] = self.plane_words(detail);
        let [by_second, by_third] = weights.map(|weight| self.read(weight, Type::F32));
        let operands = [first, second, by_second];
        let sum = self.compute(Opcode::Mad, Type::F32, VECTOR, &operands);
        let operands = [Operand::of(sum, Type::F32), third, by_third];
        let sum = self.compute(Opcode::Mad, Type::F32, VECTOR, &operands);
        self.keep(result, sum);
    }

    pub(super) fn plane(&mut self, result: Value, detail: u32) {
        let (input, component, vertex, is_value) = input_of(detail);
        let has_values = self.prepared.has_vertex_values;
        if vertex == 0 || is_value && has_values {
            let word = match self.planes.get(&(input, component)) {
                Some(&plane) => plane.part(vertex, 1),
                None => self.join(SCALAR, &[Operand::ZERO]),
            };
            self.keep(result, word);
            return;
        }
        let words = self.plane_words(detail);
        let change = words[usize::from(vertex)];
        let register = match is_value {
            true => self.compute(Opcode::Add, Type::F32, SCALAR, &[words[0], change]),
            false => self.join(SCALAR, &[change]),
        };
        self.keep(result, register);
    }
}

/// What a message for a target has besides its colour.
struct Extras {
    has_alpha: bool,
    has_stencil: bool,
    has_depth: bool,
    has_samples: bool,
    has_second: bool,
}
