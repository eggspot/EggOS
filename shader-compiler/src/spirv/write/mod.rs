//! Writes a shader as SPIR-V 1.6 for the Vulkan device of a virtual GPU's host. Memory is
//! reached by address, images and samplers through one heap of descriptors that the program's
//! own tables hold the places of, so the host's driver never sees the program's layouts.

mod arithmetic;
mod event;
mod image;
mod interface;
mod memory;
mod module;
mod number;

#[cfg(test)]
mod tests;

pub(crate) use module::{put, text_words};

use super::module::model_of;
use super::types::class;
use crate::ir::{
    BindingClass, FloatRules, Kind, Label, Operation, Region, Results, Shader, Slot, Value, Width,
};
use crate::passes::lower;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use interface::Port;
use memory::Words;
use module::{Id, Module, function_operands, put_result};
use number::code;

/// The descriptor set of the heap.
pub const HEAP_SET: u32 = 0;

/// The bindings of [`HEAP_SET`], each an array as long as the heap. An entry of a program's
/// table for an image or a sampler is its 32-bit place in one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u32)]
pub enum HeapBinding {
    SampledImages = 0,
    StorageImages = 1,
    Samplers = 2,
    /// Texels in a buffer that are only read.
    UniformTexels = 3,
    StorageTexels = 4,
}

/// Where the program's push constants are, and the 64-bit addresses of its tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Root {
    /// Among the host's push constants: the program's from the first byte on, the tables'
    /// addresses from this one on.
    Pushed { tables: u32 },
    /// The host's push constants are the address of memory laid out the same way.
    InMemory { tables: u32 },
}

/// What a module can count on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Host {
    pub root: Root,
    /// How many bytes of push constants the host's pipeline has.
    pub push_constant_bytes: u32,
    /// Whether several views are drawn at once.
    pub views: bool,
    /// Whether 8- and 16-bit integers and half floats work in registers and in memory.
    pub small_types: bool,
    /// Whether doubles do.
    pub doubles: bool,
    /// Whether floats are added, and compared, in memory at once.
    pub atomic_float_add: bool,
    pub atomic_float_extremes: bool,
    /// The treatments of tiny and special floats that can be asked for.
    pub floats: FloatRules,
}

/// Why a shader can't be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unwritable {
    /// A buffer, image or sampler isn't in a table yet, or a buffer isn't reached by address.
    Unplaced,
    /// An image or a sampler in a table without the class it needs.
    WrongClass(BindingClass),
    /// The stage doesn't have this output, input or value.
    NotInStage,
    /// More outputs are captured than the pipeline has places for.
    TooManyOutputs,
}

/// `shader` as a module whose entry point is `main`, for a program whose bindings
/// [`crate::passes::layout`] placed in tables and whose buffers
/// [`crate::passes::lower_buffers`] turned into addresses.
///
/// # Errors
/// When a pass before hasn't placed everything, or the pipeline can't take it.
pub fn write(shader: &Shader, host: &Host) -> Result<Vec<u32>, Unwritable> {
    let mut shader = shader.clone();
    lower(&mut shader, host);
    let mut writer = Writer::new(&shader, host);
    writer.declare();
    writer.body();
    writer.finish()
}

/// A block or a loop being written.
#[derive(Debug)]
struct Construct {
    label: Label,
    is_loop: bool,
    merge: Id,
    /// Where a loop goes round.
    repeat: Id,
    /// The variables a branch to it fills.
    carried: Vec<Id>,
    /// Labels further out that are reached through its end.
    outward: BTreeSet<Label>,
    is_left: bool,
}

struct Writer<'a> {
    shader: &'a Shader,
    host: &'a Host,
    module: Module,
    failure: Option<Unwritable>,
    /// The function's variables.
    locals: Vec<u32>,
    /// What runs before everything else, so all of the shader can use it.
    opening: Vec<u32>,
    main: Vec<u32>,
    /// Each value as bits and as a float, as far as it has been needed.
    views: Vec<[Id; 2]>,
    /// The views made since the function began, to forget at the end of their region.
    log: Vec<(Value, bool)>,
    known: Vec<Option<u64>>,
    constructs: Vec<Construct>,
    /// The variable that says which label is left for, plus one.
    pending: Id,
    /// Whether the block being written still goes on.
    is_open: bool,
    /// Each slot component that has a variable, for inputs and for outputs.
    ports: BTreeMap<(bool, Slot, u8), Port>,
    /// The variables that hold several components.
    shared_ports: BTreeMap<(bool, Slot), Id>,
    /// Outputs that are written a second time, for the capture buffers.
    copies: BTreeMap<(Slot, u8), Vec<Id>>,
    next_copy: u32,
    given: BTreeMap<u32, Id>,
    given_parts: BTreeMap<(u32, u32, u32), Id>,
    tables: BTreeMap<u8, Id>,
    root: Id,
    words: BTreeMap<memory::Area, Words>,
    arrays: Vec<Id>,
    payloads: BTreeMap<(u32, u32), Id>,
    heap: BTreeMap<(HeapBinding, Id), Id>,
    queries: Id,
    has_wide_shared: bool,
    hit_words: u32,
}

impl<'a> Writer<'a> {
    fn new(shader: &'a Shader, host: &'a Host) -> Self {
        let mut has_wide_shared = false;
        let known = shader.constants();
        let mut hit_words = 0;
        shader.body.for_each(&mut |operation| {
            has_wide_shared |= memory::is_wide_shared(shader, &operation.kind);
            hit_words = hit_words.max(memory::hit_words(&known, operation));
        });
        Self {
            shader,
            host,
            module: Module::new(),
            failure: None,
            locals: Vec::new(),
            opening: Vec::new(),
            main: Vec::new(),
            views: alloc::vec![[0; 2]; shader.widths.len()],
            log: Vec::new(),
            known,
            constructs: Vec::new(),
            pending: 0,
            is_open: true,
            ports: BTreeMap::new(),
            shared_ports: BTreeMap::new(),
            copies: BTreeMap::new(),
            next_copy: 0,
            given: BTreeMap::new(),
            given_parts: BTreeMap::new(),
            tables: BTreeMap::new(),
            root: 0,
            words: BTreeMap::new(),
            arrays: Vec::new(),
            payloads: BTreeMap::new(),
            heap: BTreeMap::new(),
            queries: 0,
            has_wide_shared,
            hit_words,
        }
    }

    /// Notes the first reason the module can't be used; what is written afterwards is dropped.
    fn fail(&mut self, why: Unwritable) {
        self.failure.get_or_insert(why);
    }

    fn width(&self, value: Value) -> Width {
        self.shader.width(value)
    }

    /// The width a value of `width` is kept in.
    fn held(&self, width: Width) -> Width {
        match width {
            Width::W8 | Width::W16 if !self.host.small_types => Width::W32,
            _ => width,
        }
    }

    fn bits_type(&mut self, width: Width) -> Id {
        match self.held(width) {
            Width::Bool => self.module.truth(),
            held => self.module.integer(held, false),
        }
    }

    fn step(&mut self, opcode: u16, of: Id, operands: &[u32]) -> Id {
        let id = self.module.id();
        put_result(&mut self.main, opcode, of, id, operands);
        id
    }

    fn act(&mut self, opcode: u16, operands: &[u32]) {
        put(&mut self.main, opcode, operands);
    }

    fn function(&mut self, function: u32, of: Id, arguments: &[Id]) -> Id {
        let operands = function_operands(function, arguments);
        self.step(code::EXT_INST, of, &operands)
    }

    /// Runs `write` where the function begins.
    fn at_start<R>(&mut self, write: impl FnOnce(&mut Self) -> R) -> R {
        core::mem::swap(&mut self.main, &mut self.opening);
        let result = write(self);
        core::mem::swap(&mut self.main, &mut self.opening);
        result
    }

    /// A variable of the function.
    fn local(&mut self, of: Id) -> Id {
        let pointer = self.module.pointer(class::FUNCTION, of);
        let id = self.module.id();
        put_result(
            &mut self.locals,
            code::VARIABLE,
            pointer,
            id,
            &[class::FUNCTION],
        );
        id
    }

    fn view(&mut self, value: Value, is_float: bool) -> Id {
        let place = value.index();
        let [wanted, other] = [is_float, !is_float].map(usize::from);
        let found = self.views[place][wanted];
        if found != 0 {
            return found;
        }
        let width = self.width(value);
        if let Some(bits) = self.known[place] {
            let id = match is_float {
                true => self.module.float_constant(bits, width),
                false => self.module.constant(bits, self.held(width)),
            };
            self.views[place][wanted] = id;
            return id;
        }
        let of = match is_float {
            true => self.module.float(width),
            false => self.bits_type(width),
        };
        let from = self.views[place][other];
        let id = self.step(code::BITCAST, of, &[from]);
        self.views[place][wanted] = id;
        self.log.push((value, is_float));
        id
    }

    /// `value` as an unsigned integer or a truth value.
    fn bits(&mut self, value: Value) -> Id {
        self.view(value, false)
    }

    /// `value` as a float of its own width, which the host must have.
    fn float(&mut self, value: Value) -> Id {
        self.view(value, true)
    }

    fn set_bits(&mut self, value: Value, id: Id) {
        self.views[value.index()] = [id, 0];
    }

    fn set_float(&mut self, value: Value, id: Id) {
        self.views[value.index()] = [0, id];
    }

    /// Forgets the views made since `mark`: the code they are in doesn't lead to what follows.
    fn forget(&mut self, mark: usize) {
        for (value, is_float) in self.log.drain(mark..) {
            self.views[value.index()][usize::from(is_float)] = 0;
        }
    }

    fn begin(&mut self, label: Id) {
        self.act(code::LABEL, &[label]);
        self.is_open = true;
    }

    fn end(&mut self, opcode: u16, operands: &[u32]) {
        self.act(opcode, operands);
        self.is_open = false;
    }

    fn jump(&mut self, label: Id) {
        self.end(code::BRANCH, &[label]);
    }

    /// Variables for values of `widths`.
    fn holders(&mut self, widths: impl Iterator<Item = Width>) -> Vec<Id> {
        widths
            .map(|width| {
                let of = self.bits_type(width);
                self.local(of)
            })
            .collect()
    }

    fn hold(&mut self, holders: &[Id], values: &[Value]) {
        for (&holder, &value) in holders.iter().zip(values) {
            let id = self.bits(value);
            self.act(code::STORE, &[holder, id]);
        }
    }

    fn take(&mut self, holders: &[Id], results: Results) {
        for (&holder, value) in holders.iter().zip(results.iter()) {
            let of = self.bits_type(self.width(value));
            let id = self.step(code::LOAD, of, &[holder]);
            self.set_bits(value, id);
        }
    }

    /// Writes `region`; what it yields goes to `holders` and the code after it is at `after`.
    /// Whether it gets there.
    fn region(&mut self, region: &Region, holders: &[Id], after: Id) -> bool {
        let mark = self.log.len();
        let mut is_yielding = false;
        for operation in &region.operations {
            if !self.is_open {
                break;
            }
            match &operation.kind {
                Kind::Yield(values) => {
                    is_yielding = true;
                    match after {
                        0 => self.end(code::RETURN, &[]),
                        _ => {
                            self.hold(holders, values);
                            self.jump(after);
                        }
                    }
                }
                Kind::Branch { label, values } => self.branch(*label, values),
                Kind::Return => self.end(code::RETURN, &[]),
                Kind::Unreachable => self.end(code::UNREACHABLE, &[]),
                Kind::If {
                    condition,
                    then,
                    otherwise,
                } => self.choice(operation.results, *condition, then, otherwise),
                Kind::Block { label, body } => self.block(operation.results, *label, body),
                Kind::Loop {
                    label,
                    initial,
                    parameters,
                    body,
                } => self.repetition(operation.results, *label, initial, *parameters, body),
                _ => self.operation(operation),
            }
        }
        self.forget(mark);
        is_yielding
    }

    fn choice(&mut self, results: Results, condition: Value, then: &Region, otherwise: &Region) {
        let holders = self.holders(self.widths_of(results));
        let condition = self.bits(condition);
        let [first, second, merge] = [(); 3].map(|()| self.module.id());
        let is_plain = results.count == 0
            && matches!(&*otherwise.operations, [only] if matches!(only.kind, Kind::Yield(_)));
        self.act(code::SELECTION_MERGE, &[merge, 0]);
        let no = match is_plain {
            true => merge,
            false => second,
        };
        self.end(code::BRANCH_CONDITIONAL, &[condition, first, no]);
        self.begin(first);
        let mut is_reached = self.region(then, &holders, merge);
        if is_plain {
            is_reached = true;
        } else {
            self.begin(second);
            is_reached |= self.region(otherwise, &holders, merge);
        }
        self.begin(merge);
        match is_reached {
            true => self.take(&holders, results),
            false => self.end(code::UNREACHABLE, &[]),
        }
    }

    fn widths_of(&self, results: Results) -> alloc::vec::IntoIter<Width> {
        let widths: Vec<Width> = results.iter().map(|value| self.width(value)).collect();
        widths.into_iter()
    }

    fn block(&mut self, results: Results, label: Label, body: &Region) {
        let holders = self.holders(self.widths_of(results));
        let [inside, merge] = [(); 2].map(|()| self.module.id());
        let zero = self.module.word_constant(0);
        self.act(code::SELECTION_MERGE, &[merge, 0]);
        self.end(code::SWITCH, &[zero, inside]);
        self.begin(inside);
        self.constructs.push(Construct {
            label,
            is_loop: false,
            merge,
            repeat: 0,
            carried: holders.clone(),
            outward: BTreeSet::new(),
            is_left: false,
        });
        let is_yielding = self.region(body, &holders, merge);
        self.leave(is_yielding);
        if self.is_open {
            self.take(&holders, results);
        }
    }

    fn repetition(
        &mut self,
        results: Results,
        label: Label,
        initial: &[Value],
        parameters: Results,
        body: &Region,
    ) {
        let holders = self.holders(self.widths_of(results));
        let carried = self.holders(self.widths_of(parameters));
        self.hold(&carried, initial);
        let [head, inside, repeat, merge] = [(); 4].map(|()| self.module.id());
        self.jump(head);
        self.begin(head);
        self.act(code::LOOP_MERGE, &[merge, repeat, 0]);
        self.jump(inside);
        self.begin(inside);
        self.take(&carried, parameters);
        self.constructs.push(Construct {
            label,
            is_loop: true,
            merge,
            repeat,
            carried,
            outward: BTreeSet::new(),
            is_left: false,
        });
        let is_yielding = self.region(body, &holders, merge);
        self.begin(repeat);
        self.jump(head);
        self.leave(is_yielding);
        if self.is_open {
            self.take(&holders, results);
        }
    }

    fn branch(&mut self, label: Label, values: &[Value]) {
        let target = self.target(label);
        let carried = core::mem::take(&mut self.constructs[target].carried);
        self.hold(&carried, values);
        self.constructs[target].carried = carried;
        self.go_to(label, false);
    }

    fn target(&self, label: Label) -> usize {
        self.constructs
            .iter()
            .rposition(|construct| construct.label == label)
            .expect("a branch names a construct around it")
    }

    /// Goes to `label`, whose variables are filled: at once where SPIR-V allows it, else by
    /// leaving the innermost construct with a note of where to go next.
    fn go_to(&mut self, label: Label, is_noted: bool) {
        let target = self.target(label);
        let has_loop_between = self.constructs[target + 1..]
            .iter()
            .any(|construct| construct.is_loop);
        let is_innermost = target + 1 == self.constructs.len();
        let construct = &mut self.constructs[target];
        let direct = match construct.is_loop {
            true if !has_loop_between => Some(construct.repeat),
            false if is_innermost => {
                construct.is_left = true;
                Some(construct.merge)
            }
            _ => None,
        };
        if let Some(to) = direct {
            if is_noted {
                self.note(0);
            }
            return self.jump(to);
        }
        if !is_noted {
            self.note(label.0 + 1);
        }
        let innermost = self.constructs.last_mut();
        if let Some(innermost) = innermost {
            innermost.outward.insert(label);
            let merge = innermost.merge;
            self.jump(merge);
        }
    }

    fn note(&mut self, next: u32) {
        let pending = self.pending();
        let next = self.module.word_constant(next);
        self.act(code::STORE, &[pending, next]);
    }

    fn pending(&mut self) -> Id {
        if self.pending == 0 {
            let word = self.module.word();
            self.pending = self.local(word);
            let [pending, zero] = [self.pending, self.module.word_constant(0)];
            self.at_start(|writer| writer.act(code::STORE, &[pending, zero]));
        }
        self.pending
    }

    /// Ends the innermost construct: goes on to the labels further out that were left for, then
    /// to what follows it.
    fn leave(&mut self, is_yielding: bool) {
        let Some(construct) = self.constructs.pop() else {
            return;
        };
        self.begin(construct.merge);
        let is_reached = is_yielding || construct.is_left;
        let mut left = construct.outward.into_iter().peekable();
        while let Some(label) = left.next() {
            if left.peek().is_none() && !is_reached {
                return self.go_to(label, true);
            }
            let pending = self.pending();
            let [word, truth] = [self.module.word(), self.module.truth()];
            let next = self.step(code::LOAD, word, &[pending]);
            let wanted = self.module.word_constant(label.0 + 1);
            let is_it = self.step(code::I_EQUAL, truth, &[next, wanted]);
            let [away, further] = [(); 2].map(|()| self.module.id());
            self.act(code::SELECTION_MERGE, &[further, 0]);
            self.end(code::BRANCH_CONDITIONAL, &[is_it, away, further]);
            self.begin(away);
            self.go_to(label, true);
            self.begin(further);
        }
        if !is_reached {
            self.end(code::UNREACHABLE, &[]);
        }
    }

    fn body(&mut self) {
        let shader = self.shader;
        self.region(&shader.body, &[], 0);
        if self.is_open {
            self.end(code::RETURN, &[]);
        }
    }

    fn operation(&mut self, operation: &Operation) {
        let results = operation.results;
        match &operation.kind {
            Kind::Constant(_) => {}
            Kind::Undefined => {
                for value in results.iter() {
                    let of = self.bits_type(self.width(value));
                    let zero = self.module.zero(of);
                    self.set_bits(value, zero);
                }
            }
            Kind::Alu {
                alu,
                arguments,
                exact,
            } => self.alu(results.first, *alu, arguments.as_slice(), *exact),
            Kind::ReadInput { .. }
            | Kind::ReadOutput { .. }
            | Kind::WriteOutput { .. }
            | Kind::System(_) => self.passed(&operation.kind, results),
            Kind::ReadLocal { .. }
            | Kind::WriteLocal { .. }
            | Kind::Read { .. }
            | Kind::Write { .. }
            | Kind::Atomic { .. } => self.memory(&operation.kind, results),
            Kind::BufferSize(_) => self.fail(Unwritable::Unplaced),
            Kind::Sample(_)
            | Kind::ReadImage(_)
            | Kind::WriteImage(..)
            | Kind::AtomicImage { .. }
            | Kind::QueryImage { .. } => self.image(&operation.kind, results),
            _ => self.event(&operation.kind, results),
        }
        if self.failure.is_some() {
            for value in results.iter() {
                if self.views[value.index()] == [0; 2] {
                    let of = self.bits_type(self.width(value));
                    let zero = self.module.zero(of);
                    self.set_bits(value, zero);
                }
            }
        }
    }

    fn finish(mut self) -> Result<Vec<u32>, Unwritable> {
        if let Some(why) = self.failure {
            return Err(why);
        }
        let start = self.module.id();
        let mut body = Vec::new();
        put(&mut body, code::LABEL, &[start]);
        body.extend(self.locals);
        body.extend(self.opening);
        body.extend(self.main);
        Ok(self.module.finish(model_of(self.shader.stage), &body))
    }
}
