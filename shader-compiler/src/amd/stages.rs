//! What comes before and after a shader's own work in each stage.

use super::arguments::{Argument, Layout};
use super::instruction::{
    Across, AmdInstruction, Details, FLAT_SCRATCH, M0, Operand, SCALAR, VECTOR,
};
use super::opcodes::Opcode;
use super::select::Selector;
use super::waits::{FOR_SHARED, FOR_STORES};
use super::{ColourExport, Generation, Pointed, UserData, keeps_words_in_shared};
use crate::ir::{Kind, Slot, Space, Stage, Value, slot};
use crate::machine::{Move, Register, Source};
use alloc::vec::Vec;

const ZERO: Operand = Operand::small(0);
const ONE: Operand = Operand::Code(242);
const FIRST_POSITION: u8 = 12;
const PRIMITIVE_TARGET: u8 = 20;
const FIRST_PARAMETER: u8 = 32;
const DEPTH_TARGET: u8 = 8;
const NO_TARGET: u8 = 9;
/// The first of two targets for the two colours blended with each other, from generation 11.
const FIRST_PAIRED_TARGET: u8 = 21;
const COLOURS: Slot = 8;
/// The bytes an attribute takes in the ring.
const ATTRIBUTE_BYTES: i32 = 16;

/// Up to four words that leave the shader.
#[derive(Clone, Copy)]
struct Export {
    target: u8,
    /// A bit for each word that counts.
    components: u8,
    words: [Operand; 4],
    is_packed: bool,
}

/// What a wave's lanes of vertices or primitives are counted in.
#[derive(Clone, Copy)]
struct CountField {
    at: u32,
    bits: u32,
}

const WAVE_VERTICES: CountField = CountField { at: 0, bits: 8 };
const WAVE_PRIMITIVES: CountField = CountField { at: 8, bits: 8 };
const WAVE_NUMBER: CountField = CountField { at: 24, bits: 4 };
const GROUP_VERTICES: CountField = CountField { at: 12, bits: 9 };
const GROUP_PRIMITIVES: CountField = CountField { at: 22, bits: 9 };

impl Selector<'_> {
    /// Writes the whole program.
    pub(super) fn write(&mut self, layout: &Layout) {
        match self.shader.stage {
            Stage::Fragment => self.write_fragment(layout),
            Stage::Vertex if self.is_before(Generation::Gfx11) => {
                self.start(layout);
                self.body();
                self.finish_vertex(None);
                self.end();
            }
            Stage::Vertex => self.write_primitives(layout),
            _ => {
                self.start(layout);
                self.body();
                self.end();
            }
        }
        self.settle();
    }

    fn end(&mut self) {
        self.push(AmdInstruction::new(Opcode::SEndpgm, None, &[]));
    }

    /// Takes the hardware's words out of the way and gets ready to reach memory.
    fn start(&mut self, layout: &Layout) {
        let mut moves = Vec::with_capacity(layout.places.len());
        for (&argument, &place) in &layout.places {
            let to = match argument.is_shared() {
                true => self.scalar_register(1),
                false => self.vector_register(1),
            };
            self.arguments.insert(argument, to);
            moves.push(Move {
                to,
                from: Source::Register(place),
            });
        }
        self.moves(moves);
        if layout.places.contains_key(&Argument::SCRATCH_OFFSET) {
            self.point_to_scratch();
        }
        for (place, &data) in (0..).zip(&self.prepared.user_data) {
            let pointed = match data {
                UserData::Table(table) => Pointed::Table(table),
                UserData::PushConstants => Pointed::PushConstants,
                UserData::Attributes => Pointed::Attributes,
                UserData::AttributeRing => Pointed::AttributeRing,
                _ => continue,
            };
            let low = self.argument(Argument::user(place));
            self.point(pointed, low);
        }
        let mut has_constants = false;
        self.shader.body.for_each(&mut |operation| {
            has_constants |= matches!(
                operation.kind,
                Kind::Read {
                    space: Space::Constants,
                    ..
                }
            );
        });
        if has_constants {
            self.point_to_constants();
        }
    }

    fn user_word(&self, data: UserData) -> Operand {
        let place = self
            .prepared
            .user_data
            .iter()
            .position(|known| *known == data);
        place.map_or(ZERO, |place| {
            self.argument(Argument::user(crate::ir::number(place)))
        })
    }

    /// Adds the wave's place to the address of the scratch memory, where the hardware doesn't.
    fn point_to_scratch(&mut self) {
        const LOW_REGISTER: i32 = 0xF814;
        const HIGH_REGISTER: i32 = 0xF815;
        let low = self.user_word(UserData::ScratchLow);
        let high = self.user_word(UserData::ScratchHigh);
        let offset = self.argument(Argument::SCRATCH_OFFSET);
        let is_named = self.generation() == Generation::Gfx9;
        let to = match is_named {
            true => [FLAT_SCRATCH.part(0, 1), FLAT_SCRATCH.part(1, 1)],
            false => [self.scalar_register(1), self.scalar_register(1)],
        };
        self.push(AmdInstruction::new(
            Opcode::SAddU32,
            Some(to[0]),
            &[low, offset],
        ));
        self.push(AmdInstruction::new(
            Opcode::SAddcU32,
            Some(to[1]),
            &[high, ZERO],
        ));
        if !is_named {
            for (from, number) in to.into_iter().zip([LOW_REGISTER, HIGH_REGISTER]) {
                self.push(AmdInstruction {
                    details: Details::number(number),
                    ..AmdInstruction::new(Opcode::SSetregB32, None, &[from.into()])
                });
            }
        }
    }

    /// The four words of an output, those nothing wrote as `missing` has them.
    fn output(&mut self, slot: Slot, missing: [Operand; 4]) -> [Operand; 4] {
        let mut words = missing;
        for (component, word) in (0..).zip(&mut words) {
            if let Some(&value) = self.outputs.get(&(slot, component)) {
                *word = self.words(value)[0];
            }
        }
        words
    }

    fn output_word(&mut self, slot: Slot) -> Option<Operand> {
        let value: Value = *self.outputs.get(&(slot, 0))?;
        Some(self.words(value)[0])
    }

    fn export(&mut self, export: Export, is_last: bool) {
        let Export {
            target,
            components,
            words,
            is_packed,
        } = export;
        let mut operands = [Operand::None; 4];
        let is_first = |place: usize| is_packed && place < 2;
        for (place, operand) in operands.iter_mut().enumerate() {
            if components >> place & 1 != 0 || is_first(place) {
                *operand = self.to_vector(words[place]).into();
            }
        }
        let must_be_valid = self.generation() == Generation::Gfx10 && target == FIRST_POSITION;
        self.push(AmdInstruction {
            details: Details {
                attribute: target,
                components,
                is_last,
                is_packed,
                is_updated: must_be_valid,
                ..Details::NONE
            },
            ..AmdInstruction::new(Opcode::Exp, None, &operands)
        });
    }

    /// Exports one after another, the last marked.
    fn export_all(&mut self, exports: &[Export]) {
        for (place, &export) in exports.iter().enumerate() {
            self.export(export, place + 1 == exports.len());
        }
    }

    fn write_fragment(&mut self, layout: &Layout) {
        let exec = self.exec();
        let has_live = self.live.is_some();
        if has_live {
            self.live = Some(self.saved(exec));
        }
        if self.is_whole_quad {
            let whole = self.by_lanes(Opcode::SWqmB32, Opcode::SWqmB64);
            self.push(AmdInstruction::new(whole, Some(exec), &[exec.into()]));
        }
        self.start(layout);
        let primitive_mask = self.argument(Argument::PRIMITIVE_MASK);
        self.set_flag(M0, primitive_mask);
        self.body();
        self.finish_fragment();
        self.end();
        if let Some(early_end) = self.flow.early_end() {
            self.begin(early_end);
            let nothing = self.no_export();
            self.export(nothing, true);
            self.end();
        }
    }

    const fn no_export(&self) -> Export {
        let target = match self.is_before(Generation::Gfx11) {
            true => NO_TARGET,
            false => 0,
        };
        Export {
            target,
            components: 0,
            words: [Operand::None; 4],
            is_packed: false,
        }
    }

    fn finish_fragment(&mut self) {
        let is_paired = self
            .outputs
            .keys()
            .any(|&(slot, _)| slot == slot::SECOND_COLOUR);
        let is_swizzled = is_paired && !self.is_before(Generation::Gfx11);
        if let Some(live) = self.live {
            self.set_exec(live.into());
        }
        if is_swizzled {
            let whole = self.by_lanes(Opcode::SWqmB32, Opcode::SWqmB64);
            let exec = self.exec();
            self.push(AmdInstruction::new(whole, Some(exec), &[exec.into()]));
        }
        let mut exports = Vec::new();
        let depth = [
            slot::FRAGMENT_DEPTH,
            slot::FRAGMENT_STENCIL,
            slot::SAMPLE_MASK,
        ]
        .map(|slot| self.output_word(slot));
        if depth.iter().any(Option::is_some) {
            let mut export = Export {
                target: DEPTH_TARGET,
                ..self.no_export()
            };
            for (place, word) in depth.into_iter().enumerate() {
                if let Some(word) = word {
                    export.components |= 1 << place;
                    export.words[place] = word;
                }
            }
            exports.push(export);
        }
        let mut target = 0;
        if is_paired {
            let format = self.options.colours[0];
            let pair = [0, slot::SECOND_COLOUR].map(|slot| {
                let words = self.output(slot, [ZERO; 4]);
                self.coloured(format, words)
            });
            let pair = match is_swizzled {
                true => self.swizzled(pair),
                false => pair,
            };
            let first = if is_swizzled { FIRST_PAIRED_TARGET } else { 0 };
            for (target, export) in (first..).zip(pair) {
                exports.push(Export { target, ..export });
            }
        } else {
            for colour in 0..COLOURS {
                let format = self.options.colours[usize::from(colour)];
                let is_written = (0..4).any(|place| self.outputs.contains_key(&(colour, place)));
                if format == ColourExport::None {
                    continue;
                }
                let mut export = self.no_export();
                if is_written {
                    let words = self.output(colour, [ZERO, ZERO, ZERO, ONE]);
                    export = self.coloured(format, words);
                }
                exports.push(Export { target, ..export });
                target += 1;
            }
        }
        if exports.is_empty() {
            exports.push(self.no_export());
        }
        self.export_all(&exports);
    }

    /// A colour as the target's format takes it.
    fn coloured(&mut self, format: ColourExport, words: [Operand; 4]) -> Export {
        let plain = |components: u8, words: [Operand; 4]| Export {
            target: 0,
            components,
            words,
            is_packed: false,
        };
        let packing = match format {
            ColourExport::None => return self.no_export(),
            ColourExport::Red32 => return plain(1, words),
            ColourExport::RedGreen32 => return plain(3, words),
            ColourExport::RedAlpha32 if self.generation() == Generation::Gfx9 => {
                return plain(9, words);
            }
            ColourExport::RedAlpha32 => {
                return plain(3, [words[0], words[3], Operand::None, Operand::None]);
            }
            ColourExport::All32 => return plain(0xF, words),
            ColourExport::Half => Opcode::VCvtPkrtzF16F32,
            ColourExport::Unorm16 => Opcode::VCvtPknormU16F32,
            ColourExport::Snorm16 => Opcode::VCvtPknormI16F32,
            ColourExport::Uint16 => Opcode::VCvtPkU16U32,
            ColourExport::Sint16 => Opcode::VCvtPkI16I32,
        };
        let low = self.vector(packing, 1, &words[..2]).into();
        let high = self.vector(packing, 1, &words[2..]).into();
        let is_old = self.is_before(Generation::Gfx11);
        Export {
            target: 0,
            components: if is_old { 0xF } else { 3 },
            words: [low, high, Operand::None, Operand::None],
            is_packed: is_old,
        }
    }

    /// Two colours as the blender takes them from generation 11 on: the first target has both
    /// colours of each row's left pixel, the second those of its right one.
    fn swizzled(&mut self, pair: [Export; 2]) -> [Export; 2] {
        const LEFT_PIXELS: u32 = 0x5555_5555;
        let (size, bits) = (self.mask_units(), Operand::Literal(LEFT_PIXELS));
        let left = self.join(SCALAR, &alloc::vec![bits; usize::from(size)]);
        let [mut first, mut second] = pair;
        let other = Details {
            across: Some(Across::quad([1, 0, 3, 2])),
            ..Details::NONE
        };
        for place in 0..4 {
            if first.components >> place & 1 == 0 {
                continue;
            }
            let own = [first.words[place], second.words[place]].map(|word| self.to_vector(word));
            let across =
                own.map(|word| self.compute(Opcode::VMovB32, VECTOR, 1, &[word.into()], other));
            let choose = |this: &mut Self, right: Register, on_left: Register| {
                let operands = [right.into(), on_left.into(), left.into()];
                this.vector(Opcode::VCndmaskB32, 1, &operands).into()
            };
            first.words[place] = choose(self, across[1], own[0]);
            second.words[place] = choose(self, own[1], across[0]);
        }
        [first, second]
    }

    /// Whether the shader writes memory others may read.
    fn writes_memory(&self) -> bool {
        let mut writes = false;
        self.shader.body.for_each(&mut |operation| {
            writes |= matches!(
                operation.kind,
                Kind::Write {
                    space: Space::Global | Space::Buffer(_),
                    ..
                } | Kind::Atomic { .. }
                    | Kind::WriteImage(..)
                    | Kind::AtomicImage { .. }
            );
        });
        writes
    }

    /// The words of the slots the fragment shader reads, in its order.
    fn passed_words(&mut self, primitive: Option<Register>) -> Vec<[Operand; 4]> {
        let options = self.options;
        options
            .passed
            .iter()
            .map(|&slot| {
                let mut missing = [ZERO; 4];
                if slot == slot::PRIMITIVE_ID {
                    missing[0] = match primitive {
                        Some(primitive) => primitive.into(),
                        None => self.argument(Argument::PRIMITIVE),
                    };
                }
                self.output(slot, missing)
            })
            .collect()
    }

    fn positions(&mut self) -> Vec<Export> {
        const LAYER_AND_VIEWPORT: usize = 2;
        const SHADING_RATE: usize = 1;
        const RATE_AT: i16 = 2;
        const VIEWPORT_AT: i16 = 16;
        let mut all = alloc::vec![self.output(slot::POSITION, [ZERO, ZERO, ZERO, ONE])];
        let mut components = alloc::vec![0xF_u8];
        let size = self.output_word(slot::POINT_SIZE);
        let layer = self.output_word(slot::LAYER);
        let viewport = self.output_word(slot::VIEWPORT);
        let rate = self.output_word(slot::SHADING_RATE);
        let mut others = [ZERO; 4];
        let mut mask = 0u8;
        if let Some(size) = size {
            others[0] = size;
            mask |= 1;
        }
        if let Some(rate) = rate.filter(|_| !self.is_before(Generation::Gfx10_3)) {
            let operands = [Operand::small(RATE_AT), rate];
            let moved = match self.generation() {
                Generation::Gfx10_3 => {
                    let across = self.vector(Opcode::VAndB32, 1, &[Operand::small(4), rate]);
                    let down = self.vector(Opcode::VAndB32, 1, &[Operand::small(1), rate]);
                    let down = [down.into(), Operand::small(4), across.into()];
                    self.vector(Opcode::VLshlOrB32, 1, &down)
                }
                _ => self.vector(Opcode::VLshlrevB32, 1, &operands),
            };
            others[SHADING_RATE] = moved.into();
            mask |= 1 << SHADING_RATE;
        }
        if layer.is_some() || viewport.is_some() {
            let layer = layer.unwrap_or(ZERO);
            others[LAYER_AND_VIEWPORT] = match viewport {
                None => layer,
                Some(viewport) => {
                    let operands = [viewport, Operand::small(VIEWPORT_AT), layer];
                    self.vector(Opcode::VLshlOrB32, 1, &operands).into()
                }
            };
            mask |= 1 << LAYER_AND_VIEWPORT;
        }
        if mask != 0 {
            all.push(others);
            components.push(mask);
        }
        let distances = self.distances();
        for four in distances.chunks(4) {
            let mut words = [ZERO; 4];
            words[..four.len()].copy_from_slice(four);
            all.push(words);
            components.push((1 << four.len()) - 1);
        }
        (FIRST_POSITION..)
            .zip(all)
            .zip(components)
            .map(|((target, words), components)| Export {
                target,
                components,
                words,
                is_packed: false,
            })
            .collect()
    }

    /// The clip distances, then the cull distances.
    fn distances(&mut self) -> Vec<Operand> {
        let mut words = Vec::new();
        for first in [slot::CLIP_DISTANCE, slot::CULL_DISTANCE] {
            for slot in first..first + 2 {
                for component in 0..4 {
                    if let Some(&value) = self.outputs.get(&(slot, component)) {
                        words.push(self.words(value)[0]);
                    }
                }
            }
        }
        words
    }

    /// Hands on what a vertex shader wrote; from generation 11 on through the ring, whose
    /// lanes `ring` names.
    fn finish_vertex(&mut self, ring: Option<&Ring>) {
        let positions = self.positions();
        let passed = self.passed_words(ring.and_then(|ring| ring.primitive));
        let mut must_wait = self.writes_memory() && passed.is_empty();
        if let Some(ring) = ring
            && !passed.is_empty()
        {
            self.store_attributes(ring, &passed);
            must_wait = true;
        }
        if must_wait {
            self.wait_for_memory(FOR_STORES);
        }
        self.export_all(&positions);
        if ring.is_none() {
            for (target, words) in (FIRST_PARAMETER..).zip(passed) {
                self.export(
                    Export {
                        target,
                        components: 0xF,
                        words,
                        is_packed: false,
                    },
                    false,
                );
            }
        }
    }

    fn store_attributes(&mut self, ring: &Ring, passed: &[[Operand; 4]]) {
        const OFFSET_MASK: u32 = 0x7FFF;
        const OFFSET_SHIFT: i16 = 9;
        let pointer = self.pointer(Pointed::AttributeRing);
        let descriptor = self.scalar_register(4);
        self.push(AmdInstruction::new(
            Opcode::SLoadDwordx4,
            Some(descriptor),
            &[pointer.into()],
        ));
        let offset = self.argument(Argument::RING_OFFSET);
        let offset = [offset, Operand::Literal(OFFSET_MASK)];
        let offset = self.scalar(Opcode::SAndB32, 1, &offset);
        let offset = [offset.into(), Operand::small(OFFSET_SHIFT)];
        let offset = self.scalar(Opcode::SLshlB32, 1, &offset);
        let data: Vec<Register> = passed
            .iter()
            .map(|words| self.join(VECTOR, words))
            .collect();
        self.set_exec(ring.lanes.into());
        for (place, data) in (0..).zip(data) {
            self.push(AmdInstruction {
                details: Details {
                    has_index: true,
                    ..Details::number(place * ATTRIBUTE_BYTES)
                },
                ..AmdInstruction::new(
                    Opcode::BufferStoreDwordx4,
                    None,
                    &[
                        descriptor.into(),
                        ring.vertex.into(),
                        offset.into(),
                        data.into(),
                    ],
                )
            });
        }
        self.set_exec(ring.vertices.into());
    }

    /// A count the hardware packs with others.
    fn count(&mut self, word: Argument, field: CountField) -> Register {
        let word = self.argument(word);
        let field = Operand::Literal(field.at | field.bits << 16);
        self.scalar(Opcode::SBfeU32, 1, &[word, field])
    }

    /// The first `count` lanes.
    fn first_lanes(&mut self, count: Operand) -> Register {
        let above = self.scalar(Opcode::SLshlB64, 2, &[Operand::small(-1), count]);
        let not = self.by_lanes(Opcode::SNotB32, Opcode::SNotB64);
        let size = self.mask_units();
        self.scalar(not, size, &[above.part(0, size).into()])
    }

    /// Skips to `mark` with a wave that has no lanes for what follows.
    fn skip_without_lanes(&mut self, mark: super::flow::Mark) {
        self.jump(Opcode::SCbranchExecz, mark);
        self.goes(mark);
        let next = self.mark_ahead();
        self.goes(next);
        self.begin(next);
    }

    /// A vertex shader that hands on its primitives itself, as generation 11 and later want.
    fn write_primitives(&mut self, layout: &Layout) {
        const ASK_FOR_ROOM: i32 = 9;
        const PRIMITIVES_AT: i16 = 12;
        const LANES_AT_ONCE: i16 = 8;
        self.set_exec(Operand::small(-1));
        self.start(layout);
        let number = self.count(Argument::WAVE_COUNTS, WAVE_NUMBER);
        let is_asked = self.mark_ahead();
        let asks = self.mark_ahead();
        self.test(Opcode::SCmpEqU32, &[number.into(), ZERO]);
        self.jump(Opcode::SCbranchScc0, is_asked);
        self.goes(is_asked);
        self.goes(asks);
        self.begin(asks);
        let vertices = self.count(Argument::GROUP_COUNTS, GROUP_VERTICES);
        let primitives = self.count(Argument::GROUP_COUNTS, GROUP_PRIMITIVES);
        let room = [primitives.into(), Operand::small(PRIMITIVES_AT)];
        let room = self.scalar(Opcode::SLshlB32, 1, &room);
        let room = self.scalar(Opcode::SOrB32, 1, &[room.into(), vertices.into()]);
        self.set_flag(M0, room.into());
        self.push(AmdInstruction {
            details: Details::number(ASK_FOR_ROOM),
            ..AmdInstruction::new(Opcode::SSendmsg, None, &[])
        });
        self.goes(is_asked);
        self.begin(is_asked);

        let has_primitive_number = keeps_words_in_shared(self.shader, self.options);
        let primitives = self.count(Argument::WAVE_COUNTS, WAVE_PRIMITIVES);
        let lanes = self.first_lanes(primitives.into());
        self.set_exec(lanes.into());
        let after_primitives = self.mark_ahead();
        self.skip_without_lanes(after_primitives);
        let connections = self.argument(Argument::PRIMITIVE_EXPORT);
        if has_primitive_number {
            self.share_primitive_number(connections);
        }
        self.export(
            Export {
                target: PRIMITIVE_TARGET,
                components: 1,
                words: [connections, Operand::None, Operand::None, Operand::None],
                is_packed: false,
            },
            true,
        );
        self.goes(after_primitives);
        self.begin(after_primitives);
        if has_primitive_number {
            self.wait_for_memory(FOR_SHARED);
            self.meet_workgroup();
        }

        let vertices = self.count(Argument::WAVE_COUNTS, WAVE_VERTICES);
        let lanes = self.first_lanes(vertices.into());
        let rounded = [vertices.into(), Operand::small(LANES_AT_ONCE - 1)];
        let rounded = self.scalar(Opcode::SAddU32, 1, &rounded);
        let rounded = [rounded.into(), Operand::small(-LANES_AT_ONCE)];
        let rounded = self.scalar(Opcode::SAndB32, 1, &rounded);
        let ring_lanes = self.first_lanes(rounded.into());
        self.set_exec(ring_lanes.into());
        let lane = self.lane_number();
        let first = [number.into(), Operand::small(self.lanes() as i16)];
        let first = self.scalar(Opcode::SMulI32, 1, &first);
        let vertex = self.vector(Opcode::VAddNcU32, 1, &[first.into(), lane.into()]);
        self.set_exec(lanes.into());
        let end = self.mark_ahead();
        self.skip_without_lanes(end);
        let primitive = has_primitive_number.then(|| {
            let address = [Operand::small(2), vertex.into()];
            let address = self.vector(Opcode::VLshlrevB32, 1, &address);
            self.vector(Opcode::DsReadB32, 1, &[address.into()])
        });
        self.body();
        self.finish_vertex(Some(&Ring {
            vertex,
            vertices: lanes,
            lanes: ring_lanes,
            primitive,
        }));
        self.goes(end);
        self.begin(end);
        self.end();
    }

    /// Leaves a primitive's number where the vertex that stands for it finds it.
    fn share_primitive_number(&mut self, connections: Operand) {
        let bits = match self.generation() {
            Generation::Gfx12 => 8,
            _ => PLACE_BITS_APART,
        };
        let vertex = match self.options.provokes_last {
            true => i16::from(self.options.primitive_vertices.max(1)) - 1,
            false => 0,
        };
        let place = [
            connections,
            Operand::small(vertex * PLACE_BITS_APART),
            Operand::small(bits),
        ];
        let place = self.vector(Opcode::VBfeU32, 1, &place);
        let address = self.vector(Opcode::VLshlrevB32, 1, &[Operand::small(2), place.into()]);
        let number = self.argument(Argument::PRIMITIVE);
        self.push(AmdInstruction::new(
            Opcode::DsWriteB32,
            None,
            &[address.into(), number],
        ));
    }

    /// An input worked out from its vertices and two weights.
    pub(super) fn interpolate(&mut self, result: Value, detail: u32, weights: [Value; 2]) {
        let named = attribute_of(detail);
        let [across, down] = weights.map(|weight| self.read_vector(weight));
        if self.is_before(Generation::Gfx11) {
            let first = self.compute(Opcode::VInterpP1F32, VECTOR, 1, &[across.into()], named);
            let to = self.vector_register(1);
            self.moves(alloc::vec![Move {
                to,
                from: Source::Register(first),
            }]);
            self.push(AmdInstruction {
                details: Details {
                    is_updated: true,
                    ..named
                },
                ..AmdInstruction::new(Opcode::VInterpP2F32, Some(to), &[down.into()])
            });
            self.keep(result, to);
            return;
        }
        let vertices = self.compute(Opcode::LdsParamLoad, VECTOR, 1, &[], named);
        let operands = [vertices.into(), across.into(), vertices.into()];
        let half = self.vector(Opcode::VInterpP10F32, 1, &operands);
        let operands = [vertices.into(), down.into(), half.into()];
        let register = self.vector(Opcode::VInterpP2F32Inreg, 1, &operands);
        self.keep(result, register);
    }

    /// An input as one of the primitive's vertices has it.
    pub(super) fn plane(&mut self, result: Value, detail: u32) {
        /// The hardware's codes for the first vertex and how the others differ from it.
        const CODES: [u16; 3] = [2, 0, 1];
        let vertex = (detail >> 16) as u16;
        let named = attribute_of(detail);
        if self.is_before(Generation::Gfx11) {
            let code = Operand::Code(CODES[usize::from(vertex.min(2))]);
            let register = self.compute(Opcode::VInterpMovF32, VECTOR, 1, &[code], named);
            self.keep(result, register);
            return;
        }
        let vertices = self.compute(Opcode::LdsParamLoad, VECTOR, 1, &[], named);
        let details = Details {
            across: Some(Across::quad([vertex; 4])),
            ..Details::NONE
        };
        let register = self.compute(Opcode::VMovB32, VECTOR, 1, &[vertices.into()], details);
        self.keep(result, register);
    }
}

/// How far apart the vertices' places are in a primitive's word.
const PLACE_BITS_APART: i16 = 9;

/// Where a vertex shader's lanes put what they hand on.
struct Ring {
    /// Each lane's vertex.
    vertex: Register,
    /// The lanes with a vertex.
    vertices: Register,
    /// The same, up to a multiple of what the ring takes at once.
    lanes: Register,
    /// The number of the primitive each vertex stands for.
    primitive: Option<Register>,
}

const fn attribute_of(detail: u32) -> Details {
    Details {
        attribute: detail as u8,
        channel: (detail >> 8) as u8,
        ..Details::NONE
    }
}
