//! Writes a [`Shader`] an operation at a time: what the front ends and the lowering passes use.
//! Arithmetic on constants is computed as it is written.

use crate::ir::{
    Alu, Few, Kind, Label, Local, LocalArray, Operation, Region, Results, Shader, SystemValue,
    Value, Width,
};
use alloc::vec::Vec;

enum Open {
    Then(Value),
    Otherwise(Value, Region),
    Block(Label),
    Loop {
        label: Label,
        initial: Vec<Value>,
        parameters: Results,
    },
}

/// A shader being written, and the regions open in it.
pub struct Builder {
    shader: Shader,
    regions: Vec<Region>,
    open: Vec<Open>,
    exact: bool,
    known: Vec<Option<u64>>,
}

impl core::fmt::Debug for Builder {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Builder")
            .field("shader", &self.shader)
            .field("open", &self.open.len())
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Goes on writing `shader`, whose body is replaced.
    pub fn new(shader: Shader) -> Self {
        Self {
            shader,
            regions: alloc::vec![Region::default()],
            open: Vec::new(),
            exact: false,
            known: Vec::new(),
        }
    }

    /// The bits of `value` when it was written here and is a constant.
    pub fn known(&self, value: Value) -> Option<u64> {
        self.known.get(value.index()).copied().flatten()
    }

    /// The finished shader; a missing last return is added.
    ///
    /// # Panics
    /// With a region still open.
    pub fn finish(mut self) -> Shader {
        assert!(self.open.is_empty(), "every region is closed");
        if !self.is_ended() {
            self.effect(Kind::Return);
        }
        self.shader.body = self.regions.pop().unwrap_or_default();
        self.shader
    }

    /// What is written so far, except the body.
    pub fn shader(&self) -> &Shader {
        &self.shader
    }

    /// The same, to declare inputs, outputs and memory.
    pub fn shader_mut(&mut self) -> &mut Shader {
        &mut self.shader
    }

    /// Whether arithmetic written from here on is exact; what it was before.
    pub fn set_exact(&mut self, exact: bool) -> bool {
        core::mem::replace(&mut self.exact, exact)
    }

    /// The width of `value`.
    pub fn width(&self, value: Value) -> Width {
        self.shader.width(value)
    }

    fn region(&mut self) -> &mut Region {
        let last = self.regions.len() - 1;
        &mut self.regions[last]
    }

    /// Whether the open region has its terminator; what follows would never run.
    pub fn is_ended(&self) -> bool {
        self.regions
            .last()
            .is_some_and(|region| region.end().is_some())
    }

    /// Adds `operation`, unless the region has ended.
    pub fn push(&mut self, operation: Operation) {
        if !self.is_ended() {
            self.region().operations.push(operation);
        }
    }

    /// Adds an operation that defines nothing.
    pub fn effect(&mut self, kind: Kind) {
        self.push(Operation::effect(kind));
    }

    /// Adds an operation that defines values of `widths`.
    pub fn define(&mut self, kind: Kind, widths: impl IntoIterator<Item = Width>) -> Results {
        let results = self.shader.define(widths);
        self.push(Operation { results, kind });
        results
    }

    /// Adds an operation that defines one value of `width`.
    pub fn one(&mut self, kind: Kind, width: Width) -> Value {
        self.define(kind, [width]).first
    }

    /// Adds an operation that defines `count` values of `width`.
    pub fn several(&mut self, kind: Kind, width: Width, count: usize) -> Vec<Value> {
        self.define(kind, core::iter::repeat_n(width, count))
            .iter()
            .collect()
    }

    /// The constant `bits`.
    pub fn constant(&mut self, bits: u64, width: Width) -> Value {
        let bits = bits & width.mask();
        let value = self.one(Kind::Constant(bits), width);
        self.known.resize(value.index() + 1, None);
        self.known[value.index()] = Some(bits);
        value
    }

    /// The 32-bit integer `value`.
    pub fn integer(&mut self, value: u32) -> Value {
        self.constant(u64::from(value), Width::W32)
    }

    /// The truth value `value`.
    pub fn truth(&mut self, value: bool) -> Value {
        self.constant(u64::from(value), Width::Bool)
    }

    /// `value` as a float of `width`.
    ///
    /// # Panics
    /// For a width no float has.
    pub fn float(&mut self, value: f64, width: Width) -> Value {
        self.constant(crate::fold::float_bits(value, width), width)
    }

    /// A value nobody relies on.
    pub fn undefined(&mut self, width: Width) -> Value {
        self.one(Kind::Undefined, width)
    }

    /// Arithmetic whose result has `width`.
    pub fn alu_to(&mut self, alu: Alu, arguments: &[Value], width: Width) -> Value {
        debug_assert_eq!(arguments.len(), alu.arity());
        let mut known = [(0, width); 3];
        let all_known = arguments.iter().zip(&mut known).all(|(&argument, known)| {
            let bits = self.known(argument);
            *known = (bits.unwrap_or(0), self.width(argument));
            bits.is_some()
        });
        if all_known {
            let bits = crate::fold::fold(alu, &known[..arguments.len()], width);
            return self.constant(bits, width);
        }
        let exact = self.exact;
        self.one(
            Kind::Alu {
                alu,
                arguments: Few::new(arguments),
                exact,
            },
            width,
        )
    }

    /// Arithmetic whose result has the width of its arguments, or is a truth value for a
    /// comparison.
    pub fn alu(&mut self, alu: Alu, arguments: &[Value]) -> Value {
        let width = self.natural_width(alu, arguments);
        self.alu_to(alu, arguments, width)
    }

    /// The width [`Self::alu`] gives its result.
    pub(crate) fn natural_width(&self, alu: Alu, arguments: &[Value]) -> Width {
        match alu {
            _ if alu.is_comparison() => Width::Bool,
            Alu::Select => self.width(arguments[1]),
            Alu::FExponent
            | Alu::BitCount
            | Alu::FindLowest
            | Alu::FindHighest
            | Alu::FindHighestSigned => Width::W32,
            Alu::Join => twice(self.width(arguments[0])),
            Alu::Low | Alu::High => half(self.width(arguments[0])),
            _ => self.width(arguments[0]),
        }
    }

    /// `a + b`, floats.
    pub fn fadd(&mut self, a: Value, b: Value) -> Value {
        self.alu(Alu::FAdd, &[a, b])
    }

    /// `a - b`, floats.
    pub fn fsub(&mut self, a: Value, b: Value) -> Value {
        let negated = self.alu(Alu::FNeg, &[b]);
        self.alu(Alu::FAdd, &[a, negated])
    }

    /// `a * b`, floats.
    pub fn fmul(&mut self, a: Value, b: Value) -> Value {
        self.alu(Alu::FMul, &[a, b])
    }

    /// `a + b`, integers.
    pub fn iadd(&mut self, a: Value, b: Value) -> Value {
        self.alu(Alu::IAdd, &[a, b])
    }

    /// `value + amount`, integers.
    pub fn iadd_constant(&mut self, value: Value, amount: u32) -> Value {
        if amount == 0 {
            return value;
        }
        let width = self.width(value);
        let amount = self.constant(u64::from(amount), width);
        self.iadd(value, amount)
    }

    /// `value * amount`, integers.
    pub fn imul_constant(&mut self, value: Value, amount: u32) -> Value {
        if amount == 1 {
            return value;
        }
        let width = self.width(value);
        let amount = self.constant(u64::from(amount), width);
        self.alu(Alu::IMul, &[value, amount])
    }

    /// `a` when `condition` is true, else `b`.
    pub fn select(&mut self, condition: Value, a: Value, b: Value) -> Value {
        self.alu(Alu::Select, &[condition, a, b])
    }

    /// Whether `condition` is false.
    pub fn not(&mut self, condition: Value) -> Value {
        self.alu(Alu::Not, &[condition])
    }

    /// Whether `value` isn't zero.
    pub fn is_nonzero(&mut self, value: Value) -> Value {
        let width = self.width(value);
        if width == Width::Bool {
            return value;
        }
        let zero = self.constant(0, width);
        self.alu(Alu::INotEqual, &[value, zero])
    }

    /// The dot product of `a` and `b`, floats.
    pub fn dot(&mut self, a: &[Value], b: &[Value]) -> Value {
        let products: Vec<Value> = a.iter().zip(b).map(|(&a, &b)| self.fmul(a, b)).collect();
        self.sum(&products)
    }

    /// The sum of `values`, floats; there is at least one.
    pub fn sum(&mut self, values: &[Value]) -> Value {
        let mut sum = values[0];
        for &value in &values[1..] {
            sum = self.fadd(sum, value);
        }
        sum
    }

    /// `value` between `low` and `high`, floats.
    pub fn fclamp(&mut self, value: Value, low: Value, high: Value) -> Value {
        let raised = self.alu(Alu::FMax, &[value, low]);
        self.alu(Alu::FMin, &[raised, high])
    }

    /// One of the values the pipeline gives; a truth value or 32 bits.
    pub fn system(&mut self, value: SystemValue) -> Value {
        let width = match value {
            SystemValue::FrontFacing | SystemValue::HelperInvocation => Width::Bool,
            _ => Width::W32,
        };
        self.one(Kind::System(value), width)
    }

    /// A new local array.
    pub fn local(&mut self, width: Width, length: u32) -> Local {
        let local = Local(crate::ir::number(self.shader.locals.len()));
        self.shader.locals.push(LocalArray { width, length });
        local
    }

    /// The element of `local` at `index`.
    pub fn read_local(&mut self, local: Local, index: Value) -> Value {
        let width = self.shader.locals[local.0 as usize].width;
        self.one(Kind::ReadLocal { local, index }, width)
    }

    /// Changes the element of `local` at `index`.
    pub fn write_local(&mut self, local: Local, index: Value, value: Value) {
        self.effect(Kind::WriteLocal {
            local,
            index,
            value,
        });
    }

    /// Starts a region written on its own, not yet part of an operation.
    pub(crate) fn enter(&mut self) {
        self.regions.push(Region::default());
    }

    /// Finishes the region [`Self::enter`] started.
    pub(crate) fn leave(&mut self) -> Region {
        self.yield_unless_ended();
        self.regions.pop().unwrap_or_default()
    }

    /// Opens what runs when `condition` is true.
    pub fn begin_if(&mut self, condition: Value) {
        self.open.push(Open::Then(condition));
        self.regions.push(Region::default());
    }

    /// Goes on to what runs when the condition is false.
    ///
    /// # Panics
    /// When no `if` is open.
    pub fn begin_else(&mut self) {
        self.yield_unless_ended();
        let region = self.regions.pop().unwrap_or_default();
        let Some(Open::Then(condition)) = self.open.pop() else {
            panic!("an else follows an if");
        };
        self.open.push(Open::Otherwise(condition, region));
        self.regions.push(Region::default());
    }

    /// Opens a block a branch can leave.
    pub fn begin_block(&mut self) -> Label {
        let label = self.shader.label();
        self.open.push(Open::Block(label));
        self.regions.push(Region::default());
        label
    }

    /// Opens a loop a branch goes round again, starting with these values; its parameters.
    pub fn begin_loop(&mut self, initial: Vec<Value>) -> (Label, Results) {
        let label = self.shader.label();
        let widths: Vec<Width> = initial.iter().map(|&value| self.width(value)).collect();
        let parameters = self.shader.define(widths);
        self.open.push(Open::Loop {
            label,
            initial,
            parameters,
        });
        self.regions.push(Region::default());
        (label, parameters)
    }

    /// Ends the open region by leaving the block or going round the loop `label` names.
    pub fn branch(&mut self, label: Label, values: Vec<Value>) {
        self.effect(Kind::Branch { label, values });
    }

    fn yield_unless_ended(&mut self) {
        if !self.is_ended() {
            self.effect(Kind::Yield(Vec::new()));
        }
    }

    /// Closes the innermost open region, whose results have `widths`.
    ///
    /// # Panics
    /// When none is open.
    pub fn end_with(&mut self, widths: impl IntoIterator<Item = Width>) -> Results {
        self.yield_unless_ended();
        let body = self.regions.pop().unwrap_or_default();
        let kind = match self.open.pop().expect("a region is open") {
            Open::Then(condition) => Kind::If {
                condition,
                then: body,
                otherwise: Region {
                    operations: alloc::vec![Operation::effect(Kind::Yield(Vec::new()))],
                },
            },
            Open::Otherwise(condition, then) => Kind::If {
                condition,
                then,
                otherwise: body,
            },
            Open::Block(label) => Kind::Block { label, body },
            Open::Loop {
                label,
                initial,
                parameters,
            } => Kind::Loop {
                label,
                initial,
                parameters,
                body,
            },
        };
        self.define(kind, widths)
    }

    /// Closes the innermost open region, which has no results.
    pub fn end(&mut self) {
        self.end_with([]);
    }
}

fn twice(width: Width) -> Width {
    match width {
        Width::W8 => Width::W16,
        Width::W16 => Width::W32,
        _ => Width::W64,
    }
}

fn half(width: Width) -> Width {
    match width {
        Width::W64 => Width::W32,
        Width::W32 => Width::W16,
        _ => Width::W8,
    }
}
