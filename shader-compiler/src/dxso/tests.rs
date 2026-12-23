use super::state::{Comparison, FOG_SLOT, Fog, State, usage};
use super::{Attribute, Compiled, Defined, Error, compile, length};
use crate::check::check;
use crate::ir::{Slot, slot};

const PIXEL_2: u32 = 0xffff_0200;
const VERTEX_1: u32 = 0xfffe_0101;
const VERTEX_2: u32 = 0xfffe_0200;
const END: u32 = 0xffff;

const TEMP: u32 = 0;
const INPUT: u32 = 1;
const CONSTANT: u32 = 2;
const TEXTURE: u32 = 3;
const POSITION: u32 = 4;
const COLOUR: u32 = 5;
const COORDINATE: u32 = 6;
const INTEGER: u32 = 7;
const PIXEL_COLOUR: u32 = 8;
const SAMPLER: u32 = 10;

const MOVE: u32 = 1;
const ADD: u32 = 2;
const MULTIPLY: u32 = 5;
const TIMES_MATRIX: u32 = 20;
const DECLARE: u32 = 31;
const REPEAT: u32 = 38;
const END_REPEAT: u32 = 39;
const DEFINE_INTEGER: u32 = 48;
const TEXTURE_LOAD: u32 = 66;
const DEFINE: u32 = 81;

fn register(file: u32, number: u32) -> u32 {
    1 << 31 | (file & 7) << 28 | (file >> 3) << 11 | number
}

fn to(file: u32, number: u32, mask: u32) -> u32 {
    register(file, number) | mask << 16
}

fn from(file: u32, number: u32) -> u32 {
    register(file, number) | 0b11_10_01_00 << 16
}

fn step(words: &mut Vec<u32>, opcode: u32, operands: &[u32]) {
    words.push(opcode | (operands.len() as u32) << 24);
    words.extend_from_slice(operands);
}

fn compiled(words: &[u32], state: &State) -> Compiled {
    let compiled = compile(words, state).unwrap();
    assert_eq!(check(&compiled.shader), Ok(()));
    compiled
}

fn has_output(compiled: &Compiled, slot: Slot) -> bool {
    compiled
        .shader
        .outputs
        .iter()
        .any(|output| output.slot == slot)
}

fn has_input(compiled: &Compiled, slot: Slot) -> bool {
    compiled
        .shader
        .inputs
        .iter()
        .any(|input| input.slot == slot)
}

/// A texture's colour times a constant.
fn tinted() -> Vec<u32> {
    let mut words = vec![PIXEL_2];
    step(&mut words, DECLARE, &[1 << 31, to(TEXTURE, 0, 0b0011)]);
    step(
        &mut words,
        DECLARE,
        &[1 << 31 | 2 << 27, to(SAMPLER, 0, 0b1111)],
    );
    let floats = [1.0f32, 2.0, 3.0, 4.0].map(f32::to_bits);
    let define = [&[to(CONSTANT, 0, 0b1111)], &floats[..]].concat();
    step(&mut words, DEFINE, &define);
    let whole = to(TEMP, 0, 0b1111);
    let load = [whole, from(TEXTURE, 0), from(SAMPLER, 0)];
    step(&mut words, TEXTURE_LOAD, &load);
    step(
        &mut words,
        MULTIPLY,
        &[whole, from(TEMP, 0), from(CONSTANT, 0)],
    );
    step(
        &mut words,
        MOVE,
        &[to(PIXEL_COLOUR, 0, 0b1111), from(TEMP, 0)],
    );
    words.push(END);
    words
}

/// The position by a matrix, a texture coordinate and a constant colour, in shader model 1.1.
fn moved() -> Vec<u32> {
    let mut words = vec![VERTEX_1];
    for (usage, number) in [(usage::POSITION, 0), (usage::TEXTURE_COORDINATE, 1)] {
        let declared = [1 << 31 | usage, to(INPUT, number, 0b1111)];
        step(&mut words, DECLARE, &declared);
    }
    step(
        &mut words,
        TIMES_MATRIX,
        &[to(POSITION, 0, 0b1111), from(INPUT, 0), from(CONSTANT, 0)],
    );
    step(
        &mut words,
        MOVE,
        &[to(COORDINATE, 0, 0b0011), from(INPUT, 1)],
    );
    step(
        &mut words,
        MOVE,
        &[to(COLOUR, 0, 0b1111), from(CONSTANT, 5)],
    );
    words.push(END);
    words
}

#[test]
fn a_pixel_shader_reads_a_texture_and_a_constant() {
    let compiled = compiled(&tinted(), &State::default());
    assert_eq!(compiled.samplers, 1);
    let bits = [1.0f32, 2.0, 3.0, 4.0].map(f32::to_bits);
    assert_eq!(compiled.defined, [Defined { register: 0, bits }]);
    assert!(!compiled.has_indexed_constants);
    assert!(has_input(&compiled, 0) && has_output(&compiled, 0));
}

#[test]
fn a_vertex_shader_names_its_elements_by_usage() {
    let compiled = compiled(&moved(), &State::default());
    let attribute = |usage, register| Attribute {
        usage,
        index: 0,
        register,
    };
    assert_eq!(
        compiled.attributes,
        [
            attribute(usage::POSITION, 0),
            attribute(usage::TEXTURE_COORDINATE, 1)
        ]
    );
    assert_eq!(compiled.float_constants, 6);
    for slot in [slot::POSITION, 0, 16] {
        assert!(has_output(&compiled, slot), "{slot}");
    }
}

#[test]
fn the_state_adds_its_own_steps() {
    let clipped = State {
        clip_planes: 0b101,
        ..State::default()
    };
    assert!(has_output(
        &compiled(&moved(), &clipped),
        slot::CLIP_DISTANCE
    ));
    let foggy = State {
        alpha_test: Some(Comparison::Greater),
        fog: Fog::Vertex,
        ..State::default()
    };
    assert!(has_input(&compiled(&tinted(), &foggy), FOG_SLOT));
    let far = State {
        fog: Fog::ExponentialSquared,
        fog_uses_w: true,
        ..State::default()
    };
    assert!(!has_input(&compiled(&tinted(), &far), FOG_SLOT));
}

#[test]
fn a_loop_runs_as_often_as_its_constant_says() {
    let mut words = vec![VERTEX_2];
    let define = [to(INTEGER, 0, 0b1111), 3, 0, 0, 0];
    step(&mut words, DEFINE_INTEGER, &define);
    step(&mut words, REPEAT, &[from(INTEGER, 0)]);
    let sum = [to(TEMP, 0, 0b1111), from(TEMP, 0), from(CONSTANT, 1)];
    step(&mut words, ADD, &sum);
    step(&mut words, END_REPEAT, &[]);
    step(&mut words, MOVE, &[to(POSITION, 0, 0b1111), from(TEMP, 0)]);
    words.push(END);
    let whole = compiled(&words, &State::default());
    assert_eq!(whole.float_constants, 2);
    let ends = words.iter().position(|&word| word == END_REPEAT).unwrap();
    words.remove(ends);
    assert_eq!(
        compile(&words, &State::default()).err(),
        Some(Error::Malformed)
    );
}

#[test]
fn a_programs_length_is_found_from_its_words() {
    for mut words in [tinted(), moved()] {
        let count = words.len();
        words.extend([1, 2, 3]);
        assert_eq!(length(&words), Ok(count));
    }
    assert_eq!(length(&[PIXEL_2]), Err(Error::Malformed));
}

#[test]
fn a_damaged_program_is_refused_and_never_a_panic() {
    let state = State::default();
    for whole in [tinted(), moved()] {
        for length in 0..whole.len() {
            assert!(compile(&whole[..length], &state).is_err());
        }
        for place in 0..whole.len() {
            for bit in 0..32 {
                let mut damaged = whole.clone();
                damaged[place] ^= 1 << bit;
                let _ = compile(&damaged, &state);
            }
        }
    }
}
