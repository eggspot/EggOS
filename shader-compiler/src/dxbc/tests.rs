use super::container::{ComponentKind, Container, Element};
use super::{Error, Options, Signatures, StreamOutput, compile, compile_tokens};
use crate::check::check;
use crate::evaluate::compute_words;
use crate::ir::{Shader, Topology, slot};

const VERTEX: u32 = 1;
const HULL: u32 = 3;
const COMPUTE: u32 = 5;

const TEMP: u32 = 0;
const INPUT: u32 = 1;
const OUTPUT: u32 = 2;
const CONTROL_POINT_ID: u32 = 22;
const VIEW: u32 = 30;

const X: u32 = 0;
const Y: u32 = 1;
const Z: u32 = 2;
const W: u32 = 3;

/// The words of a register that is written: its components `mask`.
fn to(file: u32, number: u32, mask: u32) -> Vec<u32> {
    vec![2 | mask << 4 | file << 12 | 1 << 20, number]
}

/// The words of a register that is read, `swizzle` for each place.
fn from(file: u32, number: u32, swizzle: [u32; 4]) -> Vec<u32> {
    let [x, y, z, w] = swizzle;
    let order = x | y << 2 | z << 4 | w << 6;
    vec![2 | 1 << 2 | order << 4 | file << 12 | 1 << 20, number]
}

fn one(number: u32, component: u32) -> Vec<u32> {
    from(TEMP, number, [component; 4])
}

fn number(value: u32) -> Vec<u32> {
    vec![0x4001, value]
}

struct Program {
    words: Vec<u32>,
}

impl Program {
    fn new(kind: u32) -> Self {
        Self {
            words: vec![kind << 16 | 5 << 4, 0],
        }
    }

    fn step(&mut self, opcode: u32, controls: u32, operands: &[Vec<u32>]) {
        let operands = operands.concat();
        let length = operands.len() as u32 + 1;
        self.words.push(opcode | controls << 11 | length << 24);
        self.words.extend(operands);
    }

    /// A compute shader that reads the first view and writes the second one.
    fn compute(temps: u32) -> Self {
        let mut program = Self::new(COMPUTE);
        for view in [0, 1] {
            program.step(157, 0, &[vec![VIEW << 12 | 1 << 20, view]]);
        }
        program.step(104, 0, &[vec![temps]]);
        program.step(155, 0, &[vec![1, 1, 1]]);
        program
    }

    fn read(&mut self, register: u32, component: u32, address: Vec<u32>) {
        let view = from(VIEW, 0, [X; 4]);
        self.step(165, 0, &[to(TEMP, register, 1 << component), address, view]);
    }

    fn write(&mut self, place: u32, value: Vec<u32>) {
        self.step(166, 0, &[to(VIEW, 1, 1), number(4 * place), value]);
    }

    fn finish(mut self) -> Vec<u32> {
        self.step(62, 0, &[]);
        self.words[1] = self.words.len() as u32;
        self.words
    }
}

fn compiled(words: &[u32], signatures: Signatures, options: &Options<'_>) -> Shader {
    let shader = compile_tokens(words, signatures, options).unwrap();
    assert_eq!(check(&shader), Ok(()));
    shader
}

fn computed(program: Program, given: &[u32], count: usize) -> Vec<u32> {
    let words = program.finish();
    let shader = compiled(&words, Signatures::default(), &Options::default());
    compute_words(&shader, given, count)
}

/// Adds up the first four words.
fn sum() -> Program {
    let mut program = Program::compute(2);
    program.step(54, 0, &[to(TEMP, 0, 0b0011), number(0)]);
    program.step(48, 0, &[]);
    program.step(33, 0, &[to(TEMP, 0, 0b0100), one(0, Y), number(4)]);
    program.step(3, 1 << 7, &[one(0, Z)]);
    program.step(41, 0, &[to(TEMP, 0, 0b1000), one(0, Y), number(2)]);
    program.read(1, X, one(0, W));
    program.step(30, 0, &[to(TEMP, 0, 0b0001), one(0, X), one(1, X)]);
    program.step(30, 0, &[to(TEMP, 0, 0b0010), one(0, Y), number(1)]);
    program.step(22, 0, &[]);
    program.write(0, one(0, X));
    program
}

#[test]
fn a_loop_runs_until_its_break() {
    assert_eq!(computed(sum(), &[1, 2, 3, 4, 5], 1), [10]);
}

#[test]
fn a_case_falls_into_the_next_and_the_default_stands_anywhere() {
    let program = || {
        let mut program = Program::compute(2);
        program.read(0, X, number(0));
        program.step(54, 0, &[to(TEMP, 1, 1), number(0)]);
        let add = |program: &mut Program, value: u32| {
            program.step(30, 0, &[to(TEMP, 1, 1), one(1, X), number(value)]);
        };
        program.step(76, 0, &[one(0, X)]);
        program.step(6, 0, &[number(1)]);
        add(&mut program, 1);
        program.step(6, 0, &[number(2)]);
        add(&mut program, 10);
        program.step(2, 0, &[]);
        program.step(10, 0, &[]);
        add(&mut program, 100);
        program.step(2, 0, &[]);
        program.step(6, 0, &[number(3)]);
        add(&mut program, 1000);
        program.step(2, 0, &[]);
        program.step(23, 0, &[]);
        program.write(0, one(1, X));
        program
    };
    for (given, expected) in [(1, 11), (2, 10), (3, 1000), (7, 100)] {
        assert_eq!(computed(program(), &[given], 1), [expected], "{given}");
    }
}

#[test]
fn whole_numbers_follow_direct3ds_rules() {
    let mut program = Program::compute(3);
    for (component, place) in [(X, 0), (Y, 1), (Z, 2)] {
        program.read(0, component, number(4 * place));
    }
    for (register, divisor) in [(1, Y), (2, Z)] {
        let operands = [
            to(TEMP, register, 0b0001),
            to(TEMP, register, 0b0010),
            one(0, X),
            one(0, divisor),
        ];
        program.step(78, 0, &operands);
    }
    let field = [to(TEMP, 0, 0b1000), number(8), number(4), number(0xf0f0)];
    program.step(138, 0, &field);
    program.write(0, one(1, X));
    program.write(1, one(1, Y));
    program.write(2, one(2, X));
    program.write(3, one(2, Y));
    program.write(4, one(0, W));
    assert_eq!(
        computed(program, &[100, 7, 0], 5),
        [14, 2, u32::MAX, u32::MAX, 0x0f]
    );
}

#[test]
fn doubles_take_two_components() {
    let mut program = Program::compute(2);
    let every = [X, Y, Z, W];
    let read = [to(TEMP, 0, 0b1111), number(0), from(VIEW, 0, every)];
    program.step(165, 0, &read);
    let operands = [
        to(TEMP, 1, 0b0011),
        from(TEMP, 0, [X, Y, X, Y]),
        from(TEMP, 0, [Z, W, Z, W]),
    ];
    program.step(191, 0, &operands);
    let write = [to(VIEW, 1, 0b0011), number(0), from(TEMP, 1, every)];
    program.step(166, 0, &write);
    let words = |value: f64| [value.to_bits() as u32, (value.to_bits() >> 32) as u32];
    let given = [words(1.5), words(2.25)].concat();
    assert_eq!(computed(program, &given, 2), words(3.75));
}

fn element(name: &str, system: u32, register: u32, mask: u8) -> Element {
    Element {
        name: name.into(),
        index: 0,
        system,
        kind: ComponentKind::Float,
        register,
        mask,
        used: 0,
        stream: 0,
    }
}

/// Hands on a position, a pair of coordinates and one clip distance.
fn vertex() -> Vec<u32> {
    let mut program = Program::new(VERTEX);
    program.step(95, 0, &[to(INPUT, 0, 0b1111)]);
    program.step(103, 0, &[to(OUTPUT, 0, 0b1111), vec![1]]);
    program.step(101, 0, &[to(OUTPUT, 1, 0b0011)]);
    program.step(103, 0, &[to(OUTPUT, 2, 0b0001), vec![2]]);
    let every = from(INPUT, 0, [X, Y, Z, W]);
    for (register, mask) in [(0, 0b1111), (1, 0b0011), (2, 0b0001)] {
        program.step(54, 0, &[to(OUTPUT, register, mask), every.clone()]);
    }
    program.finish()
}

fn vertex_outputs() -> Vec<Element> {
    vec![
        element("SV_Position", 1, 0, 0b1111),
        element("TEXCOORD", 0, 1, 0b0011),
        element("SV_ClipDistance", 2, 2, 0b0001),
    ]
}

#[test]
fn a_vertex_shaders_registers_become_slots() {
    let signatures = Signatures {
        outputs: vertex_outputs(),
        ..Signatures::default()
    };
    let captures = [StreamOutput {
        stream: 0,
        register: 1,
        component: 0,
        components: 2,
        buffer: 0,
        offset: 4,
    }];
    let options = Options {
        captures: &captures,
        capture_strides: [12, 0, 0, 0],
        ..Options::default()
    };
    let shader = compiled(&vertex(), signatures, &options);
    let components = |slot| {
        let found = shader.outputs.iter().find(|output| output.slot == slot);
        found.map(|output| output.components)
    };
    assert_eq!(components(slot::POSITION), Some(0b1111));
    assert_eq!(components(1), Some(0b0011));
    assert_eq!(components(slot::CLIP_DISTANCE), Some(0b0001));
    assert_eq!(shader.captures.len(), 2);
    assert_eq!(shader.captures[1].offset, 8);
    assert_eq!(shader.capture_strides[0], 12);
}

#[test]
fn a_hull_shader_writes_points_and_factors() {
    let mut program = Program::new(HULL);
    program.step(113, 0, &[]);
    program.step(147, 3, &[]);
    program.step(148, 3, &[]);
    program.step(149, 2, &[]);
    program.step(150, 1, &[]);
    program.step(151, 3, &[]);
    program.step(152, 0, &[vec![16f32.to_bits()]]);
    program.step(114, 0, &[]);
    let point = vec![1 | CONTROL_POINT_ID << 12];
    program.step(95, 0, &[point.clone()]);
    let declared = vec![2 | 0b0111 << 4 | INPUT << 12 | 2 << 20, 3, 0];
    program.step(95, 0, &[declared]);
    program.step(101, 0, &[to(OUTPUT, 0, 0b0111)]);
    program.step(104, 0, &[vec![1]]);
    program.step(54, 0, &[to(TEMP, 0, 0b0001), point]);
    let order = 0b11_10_01_00 << 4;
    let mut place = vec![2 | 1 << 2 | order | INPUT << 12 | 2 << 20 | 2 << 22];
    place.extend(one(0, X));
    place.push(0);
    program.step(54, 0, &[to(OUTPUT, 0, 0b0111), place]);
    program.step(62, 0, &[]);
    program.step(115, 0, &[]);
    for (register, meaning) in [(0, 17), (1, 18), (2, 19), (3, 20)] {
        let declared = [to(OUTPUT, register, 1), vec![meaning]];
        program.step(103, 0, &declared);
    }
    for register in 0..4 {
        let factor = number(4f32.to_bits());
        program.step(54, 0, &[to(OUTPUT, register, 1), factor]);
    }
    let words = program.finish();
    let shader = compiled(&words, Signatures::default(), &Options::default());
    assert_eq!(shader.execution.vertices, 3);
    assert_eq!(shader.execution.input, Topology::Triangles);
    assert!(shader.execution.clockwise);
    for slot in [0, slot::TESS_LEVEL_OUTER, slot::TESS_LEVEL_INNER] {
        assert!(shader.outputs.iter().any(|output| output.slot == slot));
    }
}

fn bytes_of(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn signature(elements: &[Element]) -> Vec<u8> {
    let mut words = vec![elements.len() as u32, 8];
    let mut names = Vec::new();
    let first_name = 8 + 24 * elements.len();
    for element in elements {
        words.extend([
            (first_name + names.len()) as u32,
            element.index,
            element.system,
            3,
            element.register,
            u32::from(element.mask) | u32::from(element.used) << 8,
        ]);
        names.extend_from_slice(element.name.as_bytes());
        names.push(0);
    }
    let mut bytes = bytes_of(&words);
    bytes.extend(names);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes
}

fn file(parts: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let header = 32 + 4 * parts.len();
    let mut offsets = Vec::new();
    let mut body = Vec::new();
    for (name, bytes) in parts {
        offsets.push((header + body.len()) as u32);
        body.extend_from_slice(*name);
        body.extend((bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(bytes);
    }
    let mut words = vec![u32::from_le_bytes(*b"DXBC"), 0, 0, 0, 0, 1];
    words.push((header + body.len()) as u32);
    words.push(parts.len() as u32);
    words.extend(offsets);
    let mut file = bytes_of(&words);
    file.extend(body);
    file
}

#[test]
fn a_file_holds_a_program_and_its_signatures() {
    let whole = file(&[
        (b"OSGN", signature(&vertex_outputs())),
        (b"SHEX", bytes_of(&vertex())),
    ]);
    let container = Container::read(&whole).unwrap();
    assert_eq!(container.outputs().unwrap(), vertex_outputs());
    assert_eq!(container.inputs().unwrap(), []);
    assert!(compile(&whole, &Options::default()).is_ok());
    let empty = file(&[]);
    assert_eq!(
        compile(&empty, &Options::default()).err(),
        Some(Error::NoProgram)
    );
    for length in 0..whole.len() {
        assert!(compile(&whole[..length], &Options::default()).is_err());
    }
}

#[test]
fn a_damaged_program_is_refused_and_never_a_panic() {
    for whole in [sum().finish(), vertex()] {
        for place in 0..whole.len() {
            for bit in 0..32 {
                let mut damaged = whole.clone();
                damaged[place] ^= 1 << bit;
                let _ = compile_tokens(&damaged, Signatures::default(), &Options::default());
            }
        }
    }
}
