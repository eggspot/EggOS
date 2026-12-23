use super::{Error, Options, compile, compile_bitcode};
use crate::bitcode::writer::{Writer, signed};
use crate::check::check;
use crate::evaluate::compute_words;

const COMPUTE: u32 = 5;

mod of {
    pub const VOID: u64 = 0;
    pub const NUMBER: u64 = 1;
    pub const BYTE: u64 = 2;
    pub const TRUTH: u64 = 3;
    pub const BYTE_POINTER: u64 = 4;
    pub const HANDLE: u64 = 5;
    pub const LOADED: u64 = 6;
    pub const MAIN: u64 = 7;
    pub const CREATE_HANDLE: u64 = 8;
    pub const LOAD: u64 = 9;
    pub const STORE: u64 = 10;
    pub const VIEW: u64 = 11;
    pub const VIEW_POINTER: u64 = 12;
}

/// The functions, by the numbers they have as values.
const FUNCTIONS: [(u64, &str); 4] = [
    (of::MAIN, "main"),
    (of::CREATE_HANDLE, "dx.op.createHandle"),
    (of::LOAD, "dx.op.bufferLoad.i32"),
    (of::STORE, "dx.op.bufferStore.i32"),
];
const NUMBERS: [i64; 7] = [0, 1, 4, 11, 57, 68, 69];
const FIRST_CONSTANT: u64 = FUNCTIONS.len() as u64;
const BYTE_ONE: u64 = FIRST_CONSTANT + NUMBERS.len() as u64;
const FALSE: u64 = BYTE_ONE + 1;
const UNDEFINED: u64 = BYTE_ONE + 2;
const NO_VIEW: u64 = BYTE_ONE + 3;
const FIRST_OWN: u64 = BYTE_ONE + 4;

fn constant(number: i64) -> u64 {
    let place = NUMBERS.iter().position(|&known| known == number);
    FIRST_CONSTANT + place.unwrap() as u64
}

fn write_types(writer: &mut Writer) {
    writer.begin(17);
    writer.record(2, &[]);
    for bits in [32, 8, 1] {
        writer.record(7, &[bits]);
    }
    writer.record(8, &[of::BYTE, 0]);
    writer.record(20, &[0, of::BYTE_POINTER]);
    writer.record(20, &[&[0], &[of::NUMBER; 5][..]].concat());
    writer.record(21, &[0, of::VOID]);
    let handle = [
        0,
        of::HANDLE,
        of::NUMBER,
        of::BYTE,
        of::NUMBER,
        of::NUMBER,
        of::TRUTH,
    ];
    writer.record(21, &handle);
    let load = [
        0,
        of::LOADED,
        of::NUMBER,
        of::HANDLE,
        of::NUMBER,
        of::NUMBER,
    ];
    writer.record(21, &load);
    let mut store = vec![0, of::VOID, of::NUMBER, of::HANDLE];
    store.extend([of::NUMBER; 6]);
    store.push(of::BYTE);
    writer.record(21, &store);
    writer.record(20, &[0, of::NUMBER]);
    writer.record(8, &[of::VIEW, 0]);
    writer.end();
}

fn write_constants(writer: &mut Writer) {
    writer.begin(11);
    writer.record(1, &[of::NUMBER]);
    for number in NUMBERS {
        writer.record(4, &[signed(number)]);
    }
    writer.record(1, &[of::BYTE]);
    writer.record(4, &[signed(1)]);
    writer.record(1, &[of::TRUTH]);
    writer.record(2, &[]);
    writer.record(1, &[of::NUMBER]);
    writer.record(3, &[]);
    writer.record(1, &[of::VIEW_POINTER]);
    writer.record(3, &[]);
    writer.end();
}

/// Metadata being written; each entry gives back its number, counted from one.
struct Notes<'w> {
    writer: &'w mut Writer,
    count: u64,
}

impl Notes<'_> {
    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    fn text(&mut self, text: &str) -> u64 {
        self.writer.text(1, &[], text);
        self.next()
    }

    fn value(&mut self, of: u64, value: u64) -> u64 {
        self.writer.record(2, &[of, value]);
        self.next()
    }

    fn number(&mut self, number: i64) -> u64 {
        self.value(of::NUMBER, constant(number))
    }

    fn node(&mut self, parts: &[u64]) -> u64 {
        self.writer.record(3, parts);
        self.next()
    }

    fn named(&mut self, name: &str, node: u64) {
        self.writer.text(4, &[], name);
        self.writer.record(10, &[node - 1]);
    }

    /// A raw view that is written, at register `register`.
    fn view(&mut self, register: i64) -> u64 {
        const RAW: i64 = 11;
        let own = self.number(register);
        let variable = self.value(of::VIEW_POINTER, NO_VIEW);
        let name = self.text("view");
        let [zero, one, kind] = [0, 1, RAW].map(|number| self.number(number));
        self.node(&[
            own, variable, name, zero, own, one, kind, zero, zero, zero, 0,
        ])
    }
}

fn write_metadata(writer: &mut Writer) {
    const THREADS: i64 = 4;
    writer.begin(15);
    let mut notes = Notes { writer, count: 0 };
    let views = [notes.view(0), notes.view(1)];
    let views = notes.node(&views);
    let resources = notes.node(&[0, views, 0, 0]);
    notes.named("dx.resources", resources);
    let one = notes.number(1);
    let threads = notes.node(&[one; 3]);
    let tag = notes.number(THREADS);
    let properties = notes.node(&[tag, threads]);
    let main = notes.value(of::MAIN, 0);
    let name = notes.text("main");
    let entry = notes.node(&[main, name, 0, resources, properties]);
    notes.named("dx.entryPoints", entry);
    writer.end();
}

/// A function's body: values are named by number and written as the distance back to them.
struct Body<'w> {
    writer: &'w mut Writer,
    next: u64,
}

impl Body<'_> {
    fn made(&mut self) -> u64 {
        self.next += 1;
        self.next - 1
    }

    fn call(&mut self, function: u64, arguments: &[u64]) {
        const IS_EXPLICIT: u64 = 1 << 15;
        let of = FUNCTIONS[function as usize].0;
        let mut values = vec![0, IS_EXPLICIT, of, self.next - function];
        values.extend(arguments.iter().map(|&argument| self.next - argument));
        self.writer.record(34, &values);
    }

    fn handle(&mut self, register: i64) -> u64 {
        let register = constant(register);
        self.call(1, &[constant(57), BYTE_ONE, register, register, FALSE]);
        self.made()
    }

    fn add(&mut self, a: u64, b: u64) -> u64 {
        self.writer.record(2, &[self.next - a, self.next - b, 0]);
        self.made()
    }

    /// A value that is `first` from block 0 and `again` from block 1.
    fn joined(&mut self, first: u64, again: u64) -> u64 {
        let back = |value: u64| signed(self.next as i64 - value as i64);
        let values = [of::NUMBER, back(first), 0, back(again), 1];
        self.writer.record(16, &values);
        self.made()
    }
}

/// Adds up the whole numbers from one to the first word given.
fn sum() -> Vec<u8> {
    const SIGNED_LESS: u64 = 40;
    let mut writer = Writer::new();
    writer.begin(8);
    writer.record(1, &[1]);
    write_types(&mut writer);
    for (place, (of, _)) in FUNCTIONS.into_iter().enumerate() {
        writer.record(8, &[of, 0, u64::from(place > 0), 0]);
    }
    write_constants(&mut writer);
    write_metadata(&mut writer);
    writer.begin(12);
    writer.record(1, &[3]);
    let mut body = Body {
        writer: &mut writer,
        next: FIRST_OWN,
    };
    let [zero, one] = [0, 1].map(constant);
    let given = body.handle(0);
    let taken = body.handle(1);
    body.call(2, &[constant(68), given, zero, UNDEFINED]);
    let loaded = body.made();
    body.writer.record(26, &[body.next - loaded, 0]);
    let last = body.made();
    body.writer.record(11, &[1]);
    let first = body.next;
    let number = body.joined(zero, first + 2);
    let total = body.joined(zero, first + 3);
    let number = body.add(number, one);
    let total = body.add(total, number);
    let compared = [body.next - number, body.next - last, SIGNED_LESS];
    body.writer.record(28, &compared);
    let goes_on = body.made();
    body.writer.record(11, &[1, 2, body.next - goes_on]);
    let none = UNDEFINED;
    let stored = [constant(69), taken, zero, none, total, none, none, none];
    body.call(3, &[&stored[..], &[BYTE_ONE]].concat());
    body.writer.record(10, &[]);
    writer.end();
    writer.begin(14);
    for (place, (_, name)) in FUNCTIONS.into_iter().enumerate() {
        writer.text(1, &[place as u64], name);
    }
    writer.end();
    writer.end();
    writer.bytes
}

#[test]
fn a_loop_with_joined_values_runs() {
    let shader = compile_bitcode(COMPUTE, &sum(), &Options::default()).unwrap();
    assert_eq!(check(&shader), Ok(()));
    assert_eq!(shader.execution.workgroup, [1; 3]);
    for (given, expected) in [(4, 10), (1, 1), (100, 5050)] {
        assert_eq!(compute_words(&shader, &[given], 1), [expected]);
    }
}

#[test]
fn an_entry_point_is_found_by_its_name() {
    let named = |entry| {
        let options = Options {
            entry: Some(entry),
            ..Options::default()
        };
        compile_bitcode(COMPUTE, &sum(), &options).err()
    };
    assert_eq!(named("main"), None);
    assert_eq!(named("other"), Some(Error::NoProgram));
    assert!(compile(&sum(), &Options::default()).is_err());
}

#[test]
fn a_damaged_module_is_refused_and_never_a_panic() {
    let whole = sum();
    for length in 0..whole.len() {
        let _ = compile_bitcode(COMPUTE, &whole[..length], &Options::default());
    }
    for bit in 0..8 * whole.len() {
        let mut damaged = whole.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        let _ = compile_bitcode(COMPUTE, &damaged, &Options::default());
    }
}
