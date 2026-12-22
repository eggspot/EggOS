use super::{Error, Specialisation, compile};
use crate::check::check;
use crate::evaluate::compute_words;
use crate::ir::{Shader, Stage, slot};

const VOID: u32 = 1;
const FUNCTION: u32 = 2;
const UINT: u32 = 3;
const FLOAT: u32 = 4;
const BOOL: u32 = 5;
const WORDS: u32 = 6;
const BLOCK: u32 = 7;
const BLOCK_POINTER: u32 = 8;
const GIVEN: u32 = 9;
const TAKEN: u32 = 10;
const WORD_POINTER: u32 = 11;
const MAIN: u32 = 12;
const ZERO: u32 = 13;

/// A module being written: a compute shader with a buffer of words given and one taken.
struct Assembly {
    annotations: Vec<u32>,
    globals: Vec<u32>,
    functions: Vec<u32>,
    main: Vec<u32>,
    next: u32,
}

fn put(list: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
    list.push((operands.len() as u32 + 1) << 16 | u32::from(opcode));
    list.extend_from_slice(operands);
}

impl Assembly {
    fn new() -> Self {
        let mut assembly = Self {
            annotations: Vec::new(),
            globals: Vec::new(),
            functions: Vec::new(),
            main: Vec::new(),
            next: ZERO + 1,
        };
        for (id, binding) in [(GIVEN, 0), (TAKEN, 1)] {
            put(&mut assembly.annotations, 71, &[id, 34, 0]);
            put(&mut assembly.annotations, 71, &[id, 33, binding]);
        }
        put(&mut assembly.annotations, 71, &[WORDS, 6, 4]);
        put(&mut assembly.annotations, 71, &[BLOCK, 2]);
        put(&mut assembly.annotations, 72, &[BLOCK, 0, 35, 0]);
        let globals = &mut assembly.globals;
        put(globals, 19, &[VOID]);
        put(globals, 33, &[FUNCTION, VOID]);
        put(globals, 21, &[UINT, 32, 0]);
        put(globals, 22, &[FLOAT, 32]);
        put(globals, 20, &[BOOL]);
        put(globals, 29, &[WORDS, UINT]);
        put(globals, 30, &[BLOCK, WORDS]);
        put(globals, 32, &[BLOCK_POINTER, 12, BLOCK]);
        put(globals, 59, &[BLOCK_POINTER, GIVEN, 12]);
        put(globals, 59, &[BLOCK_POINTER, TAKEN, 12]);
        put(globals, 32, &[WORD_POINTER, 12, UINT]);
        put(globals, 43, &[UINT, ZERO, 0]);
        assembly
    }

    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    fn global(&mut self, opcode: u16, operands: &[u32]) -> u32 {
        let id = self.id();
        put(&mut self.globals, opcode, &[&[id], operands].concat());
        id
    }

    fn constant(&mut self, value: u32) -> u32 {
        let id = self.id();
        put(&mut self.globals, 43, &[UINT, id, value]);
        id
    }

    fn step(&mut self, opcode: u16, of: u32, operands: &[u32]) -> u32 {
        let id = self.id();
        put(&mut self.main, opcode, &[&[of, id], operands].concat());
        id
    }

    fn read(&mut self, index: u32) -> u32 {
        let index = self.constant(index);
        let place = self.step(65, WORD_POINTER, &[GIVEN, ZERO, index]);
        self.step(61, UINT, &[place])
    }

    fn write(&mut self, index: u32, value: u32) {
        let index = self.constant(index);
        let place = self.step(65, WORD_POINTER, &[TAKEN, ZERO, index]);
        put(&mut self.main, 62, &[place, value]);
    }

    fn finish(self, model: u32, interface: &[u32]) -> Vec<u32> {
        let mut words = vec![0x0723_0203, 0x0001_0600, 0, self.next + 1, 0];
        let name = u32::from_le_bytes(*b"main");
        let entry = [&[model, MAIN, name, 0], interface].concat();
        put(&mut words, 15, &entry);
        if model == 5 {
            put(&mut words, 16, &[MAIN, 17, 1, 1, 1]);
        }
        words.extend(self.annotations);
        words.extend(self.globals);
        words.extend(self.functions);
        put(&mut words, 54, &[VOID, MAIN, 0, FUNCTION]);
        put(&mut words, 248, &[self.next]);
        words.extend(self.main);
        put(&mut words, 253, &[]);
        put(&mut words, 56, &[]);
        words
    }

    fn compute(self) -> Vec<u32> {
        self.finish(5, &[])
    }
}

fn compiled(words: &[u32], stage: Stage, specialisations: &[Specialisation]) -> Shader {
    let shader = compile(words, stage, "main", specialisations).unwrap();
    assert_eq!(check(&shader), Ok(()));
    shader
}

fn computed(words: &[u32], given: &[u32], count: usize) -> Vec<u32> {
    compute_words(&compiled(words, Stage::Compute, &[]), given, count)
}

/// Calls a function twice that adds up the numbers below its argument.
fn sums() -> Vec<u32> {
    let mut assembly = Assembly::new();
    let one = assembly.constant(1);
    let of = assembly.global(33, &[UINT, UINT]);
    let [sum, end, entry, head, body, after] = [(); 6].map(|()| assembly.id());
    let [count, total, more, next, larger] = [(); 5].map(|()| assembly.id());
    let list = &mut assembly.functions;
    put(list, 54, &[UINT, sum, 0, of]);
    put(list, 55, &[UINT, end]);
    put(list, 248, &[entry]);
    put(list, 249, &[head]);
    put(list, 248, &[head]);
    put(list, 245, &[UINT, count, ZERO, entry, next, body]);
    put(list, 245, &[UINT, total, ZERO, entry, larger, body]);
    put(list, 176, &[BOOL, more, count, end]);
    put(list, 246, &[after, body, 0]);
    put(list, 250, &[more, body, after]);
    put(list, 248, &[body]);
    put(list, 128, &[UINT, larger, total, count]);
    put(list, 128, &[UINT, next, count, one]);
    put(list, 249, &[head]);
    put(list, 248, &[after]);
    put(list, 254, &[total]);
    put(list, 56, &[]);
    for index in 0..2 {
        let end = assembly.read(index);
        let answer = assembly.step(57, UINT, &[sum, end]);
        assembly.write(index, answer);
    }
    assembly.compute()
}

#[test]
fn a_function_with_a_loop_is_written_where_it_is_called() {
    assert_eq!(computed(&sums(), &[5, 100], 2), [10, 4950]);
}

#[test]
fn a_switch_hands_each_case_s_value_on() {
    let build = || {
        let mut assembly = Assembly::new();
        let numbers = [10, 20, 30].map(|number| assembly.constant(number));
        let value = assembly.read(0);
        let [first, second, default, after, chosen] = [(); 5].map(|()| assembly.id());
        let list = &mut assembly.main;
        put(list, 247, &[after, 0]);
        put(list, 251, &[value, default, 3, first, 7, second]);
        for (label, target) in [(first, second), (second, after), (default, after)] {
            put(list, 248, &[label]);
            put(list, 249, &[target]);
        }
        put(list, 248, &[after]);
        put(
            list,
            245,
            &[UINT, chosen, numbers[1], second, numbers[2], default],
        );
        assembly.write(0, chosen);
        assembly.compute()
    };
    let words = build();
    for (given, expected) in [(3, 20), (7, 20), (8, 30), (0, 30)] {
        assert_eq!(computed(&words, &[given], 1), [expected]);
    }
}

#[test]
fn a_row_major_matrix_is_read_by_column() {
    let mut assembly = Assembly::new();
    let vector = assembly.global(23, &[FLOAT, 3]);
    let matrix = assembly.global(24, &[vector, 2]);
    let holder = assembly.global(30, &[matrix]);
    let pointer = assembly.global(32, &[2, holder]);
    let column_pointer = assembly.global(32, &[2, vector]);
    let variable = assembly.id();
    put(&mut assembly.globals, 59, &[pointer, variable, 2]);
    let annotations = &mut assembly.annotations;
    put(annotations, 71, &[holder, 2]);
    put(annotations, 72, &[holder, 0, 35, 0]);
    put(annotations, 72, &[holder, 0, 4]);
    put(annotations, 72, &[holder, 0, 7, 16]);
    put(annotations, 71, &[variable, 34, 0]);
    put(annotations, 71, &[variable, 33, 0]);
    let one = assembly.constant(1);
    let place = assembly.step(65, column_pointer, &[variable, ZERO, one]);
    let column = assembly.step(61, vector, &[place]);
    for index in 0..3 {
        let part = assembly.step(81, FLOAT, &[column, index]);
        let bits = assembly.step(124, UINT, &[part]);
        assembly.write(index, bits);
    }
    let given: Vec<u32> = (0..12).collect();
    assert_eq!(computed(&assembly.compute(), &given, 3), [1, 5, 9]);
}

#[test]
fn a_specialised_constant_reaches_what_is_computed_from_it() {
    let mut assembly = Assembly::new();
    let five = assembly.constant(5);
    let [special, sum] = [(); 2].map(|()| assembly.id());
    put(&mut assembly.annotations, 71, &[special, 1, 42]);
    put(&mut assembly.globals, 50, &[UINT, special, 1]);
    put(&mut assembly.globals, 52, &[UINT, sum, 128, special, five]);
    assembly.write(0, sum);
    let words = assembly.compute();
    assert_eq!(computed(&words, &[], 1), [6]);
    let given = [Specialisation { id: 42, bits: 30 }];
    let shader = compiled(&words, Stage::Compute, &given);
    assert_eq!(compute_words(&shader, &[], 1), [35]);
}

#[test]
fn a_variable_keeps_what_an_index_known_late_wrote() {
    let mut assembly = Assembly::new();
    let four = assembly.constant(4);
    let array = assembly.global(28, &[UINT, four]);
    let array_pointer = assembly.global(32, &[7, array]);
    let word_pointer = assembly.global(32, &[7, UINT]);
    let empty = assembly.id();
    put(&mut assembly.globals, 46, &[array, empty]);
    let variable = assembly.step(59, array_pointer, &[7, empty]);
    let index = assembly.read(0);
    let value = assembly.read(1);
    let place = assembly.step(65, word_pointer, &[variable, index]);
    put(&mut assembly.main, 62, &[place, value]);
    let whole = assembly.step(61, array, &[variable]);
    for index in 0..4 {
        let part = assembly.step(81, UINT, &[whole, index]);
        assembly.write(index, part);
    }
    assert_eq!(computed(&assembly.compute(), &[2, 77], 4), [0, 0, 77, 0]);
}

#[test]
fn a_vertex_shader_s_outputs_are_declared() {
    let mut assembly = Assembly::new();
    let two = assembly.constant(2);
    let vector = assembly.global(23, &[FLOAT, 4]);
    let pair = assembly.global(28, &[vector, two]);
    let per_vertex = assembly.global(30, &[vector, FLOAT]);
    let block_pointer = assembly.global(32, &[3, per_vertex]);
    let pair_pointer = assembly.global(32, &[3, pair]);
    let vector_pointer = assembly.global(32, &[3, vector]);
    let [block, colours, zeros] = [(); 3].map(|()| assembly.id());
    put(&mut assembly.globals, 59, &[block_pointer, block, 3]);
    put(&mut assembly.globals, 59, &[pair_pointer, colours, 3]);
    put(&mut assembly.globals, 46, &[vector, zeros]);
    let annotations = &mut assembly.annotations;
    put(annotations, 72, &[per_vertex, 0, 11, 0]);
    put(annotations, 72, &[per_vertex, 1, 11, 1]);
    put(annotations, 71, &[per_vertex, 2]);
    put(annotations, 71, &[colours, 30, 3]);
    let position = assembly.step(65, vector_pointer, &[block, ZERO]);
    put(&mut assembly.main, 62, &[position, zeros]);
    let words = assembly.finish(0, &[block, colours]);
    let shader = compiled(&words, Stage::Vertex, &[]);
    let declared: Vec<_> = shader
        .outputs
        .iter()
        .map(|output| (output.slot, output.components, output.slots))
        .collect();
    assert_eq!(
        declared,
        [
            (slot::POSITION, 15, 1),
            (slot::POINT_SIZE, 1, 1),
            (3, 15, 2),
            (4, 15, 1),
        ]
    );
}

#[test]
fn a_missing_entry_point_is_named() {
    let words = sums();
    let result = compile(&words, Stage::Fragment, "main", &[]);
    assert_eq!(result, Err(Error::NoEntryPoint));
}

#[test]
fn a_damaged_module_is_refused_and_never_a_panic() {
    let whole = sums();
    for length in 0..whole.len() {
        let _ = compile(&whole[..length], Stage::Compute, "main", &[]);
    }
    for place in 0..whole.len() {
        for change in [0, 1, 3, whole[place] ^ 1, whole[place] + 1, u32::MAX] {
            let mut damaged = whole.clone();
            damaged[place] = change;
            let _ = compile(&damaged, Stage::Compute, "main", &[]);
        }
    }
}
