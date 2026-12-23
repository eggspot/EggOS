//! Turns the functions of a [`Module`] into the one form: arithmetic, control flow, memory and
//! calls. What a language means by the functions it only declares is its own: [`Language`].

use super::{BinaryOperation, Constant, Function, Global, Instruction, Malformed, Module, Step};
use super::{Marks, Type, Variable};
use crate::builder::Builder;
use crate::formulas::{as_index, choose, is_not_a_number, truncated_remainder};
use crate::ir::{Access, Alu, AtomicOperation, Few, Kind, Label, Local, Space, Value, Width};
use crate::structure::{Blocks, Exit, structure};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec::Vec;

const MOST_CALLS: usize = 64;
const MOST_WRITTEN_FUNCTIONS: u32 = 1 << 14;
const MOST_VALUES: usize = 1 << 25;
/// The most numbers one value or variable has.
const MOST_CELLS: usize = 1 << 20;
const MOST_DEPTH: u32 = 32;

/// Why a module can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Malformed,
    /// It uses the thing of this number in its language, which isn't known here.
    Unsupported(u32),
    TooLarge,
}

impl From<Malformed> for Error {
    fn from(_: Malformed) -> Self {
        Error::Malformed
    }
}

/// What a pointer points to.
#[derive(Debug, Clone)]
pub(crate) enum Pointer {
    /// A cell of local arrays: each width has one, and a cell is at its place in the whole
    /// variable in the one of its width.
    Cells {
        arrays: Rc<[(Width, Local)]>,
        cell: Value,
    },
    Memory {
        space: Space,
        address: Value,
        access: Access,
    },
}

/// What a value of a function stands for.
#[derive(Debug, Clone)]
pub(crate) enum Meaning<O> {
    /// The numbers it is made of, in order.
    Values(Rc<[Value]>),
    Pointer(Pointer),
    Function(usize),
    /// Something only the language knows.
    Object(O),
}

/// A call of a function that is only declared.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Call<'a> {
    pub name: &'a str,
    pub arguments: &'a [u32],
    /// The types of the arguments.
    pub parameters: &'a [u32],
    /// The type it gives back, and the number of the value.
    pub result: u32,
    pub number: Option<u32>,
    pub marks: Marks,
}

pub(crate) type Given<O> = Result<Option<Meaning<O>>, Error>;

/// What a language adds to LLVM's.
pub(crate) trait Language: Sized {
    type Object: Clone + core::fmt::Debug;

    /// Whether the declared function `name` works on the memory its arguments point to by
    /// address.
    fn takes_memory(name: &str) -> bool;

    /// What the variable of number `number` stands for, when it is no memory.
    fn variable(
        lower: &mut Lower<'_, Self>,
        number: u32,
        variable: &Variable,
    ) -> Option<Self::Object>;

    /// The part of `object`, a `base`, that `indices` name.
    fn element(
        lower: &mut Lower<'_, Self>,
        builder: &mut Builder,
        object: &Self::Object,
        base: u32,
        indices: &[u32],
    ) -> Result<Self::Object, Error>;

    /// Writes what a declared function does; what it gives back.
    fn call(
        lower: &mut Lower<'_, Self>,
        builder: &mut Builder,
        call: &Call<'_>,
    ) -> Given<Self::Object>;
}

/// What a type's size is counted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Cells,
    Bytes,
}

/// The function being written.
#[derive(Debug)]
struct Frame<'a, O> {
    function: Option<&'a Function>,
    /// What its own values stand for, parameters first.
    meanings: Vec<Option<Meaning<O>>>,
    /// Their types, where the module has a number for them.
    types: Vec<Option<u32>>,
    around: Option<Label>,
    returned: Vec<Local>,
    phis: BTreeMap<u32, Vec<Local>>,
    /// The cells taken out of its aggregates.
    extracted: BTreeSet<(u32, usize)>,
}

impl<O> Default for Frame<'_, O> {
    fn default() -> Self {
        Self {
            function: None,
            meanings: Vec::new(),
            types: Vec::new(),
            around: None,
            returned: Vec::new(),
            phis: BTreeMap::new(),
            extracted: BTreeSet::new(),
        }
    }
}

/// A module being turned into a shader.
pub(crate) struct Lower<'a, L: Language> {
    pub module: &'a Module,
    pub language: L,
    variables: BTreeMap<u32, Meaning<L::Object>>,
    /// The variables that need an address, by function (or [`NO_FUNCTION`]) and number.
    in_memory: BTreeSet<(usize, u32)>,
    frame: Frame<'a, L::Object>,
    calls: Vec<usize>,
    written_functions: u32,
    depth: u32,
    error: Option<Error>,
}

const NO_FUNCTION: usize = usize::MAX;

/// The scalars of a phi or a returned value go through local arrays of one element.
fn write_locals(builder: &mut Builder, locals: &[Local], values: &[Value]) -> Result<(), Error> {
    if locals.len() != values.len() {
        return Err(Error::Malformed);
    }
    let first = builder.integer(0);
    for (&local, &value) in locals.iter().zip(values) {
        if builder.shader().locals[local.0 as usize].width != builder.width(value) {
            return Err(Error::Malformed);
        }
        builder.write_local(local, first, value);
    }
    Ok(())
}

fn read_locals(builder: &mut Builder, locals: &[Local]) -> Vec<Value> {
    let first = builder.integer(0);
    locals
        .iter()
        .map(|&local| builder.read_local(local, first))
        .collect()
}

/// The width of an address in `space`.
fn address_width(space: Space) -> Width {
    match space {
        Space::Global => Width::W64,
        _ => Width::W32,
    }
}

/// `values` in pieces of `widths`, the same bits in all.
pub(crate) fn regroup(
    builder: &mut Builder,
    values: &[Value],
    widths: &[Width],
) -> Result<Vec<Value>, Error> {
    if values.len() == widths.len()
        && values
            .iter()
            .zip(widths)
            .all(|(&value, &width)| builder.width(value) == width)
    {
        return Ok(values.to_vec());
    }
    let least = values
        .iter()
        .map(|&value| builder.width(value))
        .chain(widths.iter().copied())
        .min()
        .filter(|&width| width != Width::Bool)
        .ok_or(Error::Malformed)?;
    let mut pieces = Vec::new();
    for &value in values {
        let mut parts = alloc::vec![value];
        while builder.width(parts[0]) != least {
            parts = parts
                .iter()
                .flat_map(|&part| [(Alu::Low, part), (Alu::High, part)])
                .map(|(half, part)| builder.alu(half, &[part]))
                .collect();
        }
        pieces.extend(parts);
    }
    let mut rest = &pieces[..];
    let mut whole = Vec::with_capacity(widths.len());
    for width in widths {
        let count = (width.bits() / least.bits()) as usize;
        let (parts, after) = rest.split_at_checked(count).ok_or(Error::Malformed)?;
        rest = after;
        let mut parts = parts.to_vec();
        while parts.len() > 1 {
            parts = parts
                .chunks_exact(2)
                .map(|halves| builder.alu(Alu::Join, halves))
                .collect();
        }
        whole.push(parts[0]);
    }
    match rest.is_empty() {
        true => Ok(whole),
        false => Err(Error::Malformed),
    }
}

/// The runs of up to four numbers next to each other in memory that one operation moves.
fn runs(places: &[(u32, Width)]) -> impl Iterator<Item = &[(u32, Width)]> {
    let mut rest = places;
    core::iter::from_fn(move || {
        let &(first, width) = rest.first()?;
        let count = (0..)
            .zip(rest)
            .take(4)
            .take_while(|&(place, &(at, of))| of == width && at == first + place * width.bytes())
            .count();
        let (run, after) = rest.split_at(count);
        rest = after;
        Some(run)
    })
}

/// The numbers at `places`, bytes after `address`. What is 64 bits wide is read as halves.
pub(crate) fn read_memory(
    builder: &mut Builder,
    space: Space,
    address: Value,
    access: Access,
    places: &[(u32, Width)],
) -> Vec<Value> {
    if let (Space::Constants, Some(first)) = (space, builder.known(address)) {
        return known_data(builder, first as usize, places);
    }
    let mut values = Vec::with_capacity(places.len());
    for run in runs(places) {
        let (at, width) = run[0];
        let (part, count) = match width {
            Width::W64 => (Width::W32, 2 * run.len()),
            Width::Bool => (Width::W32, run.len()),
            _ => (width, run.len()),
        };
        let mut found = Vec::with_capacity(count);
        for first in (0..count).step_by(4) {
            let address = builder.iadd_constant(address, at + first as u32 * part.bytes());
            let kind = Kind::Read {
                space,
                address,
                alignment: part.bytes(),
                access,
            };
            found.extend(builder.several(kind, part, (count - first).min(4)));
        }
        match width {
            Width::W64 => values.extend(
                found
                    .chunks_exact(2)
                    .map(|halves| builder.alu(Alu::Join, halves)),
            ),
            Width::Bool => values.extend(found.iter().map(|&value| builder.is_nonzero(value))),
            _ => values.extend(found),
        }
    }
    values
}

/// Numbers of the shader's own data, from byte `first` on.
fn known_data(builder: &mut Builder, first: usize, places: &[(u32, Width)]) -> Vec<Value> {
    places
        .iter()
        .map(|&(at, width)| {
            let mut bits = [0; 8];
            let data = &builder.shader().constant_data;
            let from = first.saturating_add(at as usize).min(data.len());
            for (to, &byte) in bits
                .iter_mut()
                .take(width.bytes() as usize)
                .zip(&data[from..])
            {
                *to = byte;
            }
            builder.constant(u64::from_le_bytes(bits), width)
        })
        .collect()
}

/// Puts `values` to `places`, bytes after `address`.
pub(crate) fn write_memory(
    builder: &mut Builder,
    space: Space,
    address: Value,
    access: Access,
    places: &[(u32, Width)],
    values: &[Value],
) {
    let mut rest = values;
    for run in runs(places) {
        let (at, width) = run[0];
        let Some((these, after)) = rest.split_at_checked(run.len()) else {
            return;
        };
        rest = after;
        let mut parts = Vec::with_capacity(2 * these.len());
        for &value in these {
            match width {
                Width::W64 => {
                    parts.push(builder.alu(Alu::Low, &[value]));
                    parts.push(builder.alu(Alu::High, &[value]));
                }
                Width::Bool => parts.push(builder.alu_to(Alu::UToU, &[value], Width::W32)),
                _ => parts.push(value),
            }
        }
        let bytes = builder.width(parts[0]).bytes();
        for (chunk, values) in (0..).zip(parts.chunks(4)) {
            let address = builder.iadd_constant(address, at + 4 * chunk * bytes);
            builder.effect(Kind::Write {
                space,
                address,
                values: Few::new(values),
                alignment: bytes,
                access,
            });
        }
    }
}

fn add(builder: &mut Builder, sum: Option<Value>, more: Value) -> Option<Value> {
    Some(match sum {
        Some(sum) => builder.iadd(sum, more),
        None => more,
    })
}

/// `value`, an integer of `width`, with its sign.
fn with_sign(value: u64, width: Width) -> i64 {
    let above = 64 - width.bits();
    ((value << above) as i64) >> above
}

impl<'a, L: Language> Lower<'a, L> {
    pub fn new(module: &'a Module, language: L) -> Self {
        Self {
            module,
            language,
            variables: BTreeMap::new(),
            in_memory: find_memory::<L>(module),
            frame: Frame::default(),
            calls: Vec::new(),
            written_functions: 0,
            depth: 0,
            error: None,
        }
    }

    /// Gives every variable of the module its place, with what it starts with.
    ///
    /// # Errors
    /// When one is larger than any sensible shader's.
    pub fn declare_variables(&mut self, builder: &mut Builder) -> Result<(), Error> {
        const SHARED: u32 = 3;
        let module = self.module;
        for (number, global) in (0..).zip(&module.globals) {
            let Global::Variable(variable) = global else {
                continue;
            };
            if let Some(object) = L::variable(self, number, variable) {
                self.variables.insert(number, Meaning::Object(object));
                continue;
            }
            if variable.name.starts_with("llvm.") || variable.name.starts_with("dx.") {
                continue;
            }
            let initial = variable.initial.and_then(|value| self.constant_at(value));
            let pointer = match (variable.space, initial) {
                (SHARED, _) => {
                    let (size, alignment) = self.layout(variable.of)?;
                    let shared = &mut builder.shader_mut().shared_bytes;
                    let first = shared.next_multiple_of(alignment);
                    *shared = first.checked_add(size).ok_or(Error::TooLarge)?;
                    Pointer::Memory {
                        space: Space::Shared,
                        address: builder.integer(first),
                        access: Access::default(),
                    }
                }
                (_, Some((of, constant))) if variable.is_constant => {
                    let first = self.constant_data(builder, of, constant)?;
                    Pointer::Memory {
                        space: Space::Constants,
                        address: builder.integer(first),
                        access: Access::default(),
                    }
                }
                (_, initial) => {
                    let pointer = self.allocate(builder, variable.of, (NO_FUNCTION, number))?;
                    if let Some((of, constant)) = initial {
                        let values = self.constant_values(builder, of, constant)?;
                        self.store_values(builder, &pointer, of, &values)?;
                    }
                    pointer
                }
            };
            self.variables.insert(number, Meaning::Pointer(pointer));
        }
        Ok(())
    }

    /// The constant of number `number` and its type.
    fn constant_at(&self, number: u32) -> Option<(u32, &'a Constant)> {
        match self.module.globals.get(number as usize) {
            Some(Global::Constant { of, constant }) => Some((*of, constant)),
            Some(_) => None,
            None => {
                let function = self.frame.function?;
                let own = number as usize - self.module.globals.len();
                let own = own.checked_sub(function.parameters.len())?;
                let (of, constant) = function.constants.get(own)?;
                Some((*of, constant))
            }
        }
    }

    /// The bits of a constant number.
    pub fn known(&self, number: u32) -> Result<u64, Error> {
        match self.constant_at(number) {
            Some((of, Constant::Bits(bits))) => {
                Ok(bits & self.width(of).map_or(u64::MAX, Width::mask))
            }
            Some((_, Constant::Null | Constant::Undefined)) => Ok(0),
            _ => Err(Error::Malformed),
        }
    }

    /// Whether nothing is said about value `number`.
    pub fn is_undefined(&self, number: u32) -> bool {
        matches!(self.constant_at(number), Some((_, Constant::Undefined)))
    }

    /// Whether the function being written takes cell `cell` out of its value `number`.
    pub fn takes_cell(&self, number: Option<u32>, cell: usize) -> bool {
        number.is_some_and(|number| self.frame.extracted.contains(&(number, cell)))
    }

    /// The width of the single number a type is.
    pub fn width(&self, of: u32) -> Result<Width, Error> {
        match self.module.of(of).ok_or(Error::Malformed)? {
            Type::Float(width) => Ok(*width),
            Type::Integer(bits) => Width::from_bits(*bits).ok_or(Error::Unsupported(*bits)),
            Type::Pointer { .. } => Ok(Width::W64),
            _ => Err(Error::Malformed),
        }
    }

    /// The widths of the numbers a type is made of.
    pub fn widths(&self, of: u32) -> Result<Vec<Width>, Error> {
        let count = self.module.cells(of)?;
        if count > MOST_CELLS {
            return Err(Error::TooLarge);
        }
        let mut widths = Vec::with_capacity(count);
        self.add_widths(of, &mut widths)?;
        Ok(widths)
    }

    fn add_widths(&self, of: u32, widths: &mut Vec<Width>) -> Result<(), Error> {
        match self.module.of(of).ok_or(Error::Malformed)? {
            Type::Void => {}
            Type::Array { element, count } | Type::Vector { element, count } => {
                let first = widths.len();
                if *count > 0 {
                    self.add_widths(*element, widths)?;
                }
                let one = widths.len() - first;
                for place in first..first + one * (count.saturating_sub(1) as usize) {
                    widths.push(widths[place]);
                }
            }
            Type::Struct { fields, .. } => {
                for &field in fields {
                    self.add_widths(field, widths)?;
                }
            }
            _ => widths.push(self.width(of)?),
        }
        Ok(())
    }

    /// The bytes a type takes, and what its address is a multiple of.
    pub fn layout(&self, of: u32) -> Result<(u32, u32), Error> {
        self.module.cells(of)?;
        self.measure_layout(of)
    }

    fn measure_layout(&self, of: u32) -> Result<(u32, u32), Error> {
        let times = |size: u32, count: u64| {
            u32::try_from(u64::from(size).saturating_mul(count)).map_err(|_| Error::TooLarge)
        };
        match self.module.of(of).ok_or(Error::Malformed)? {
            Type::Void => Ok((0, 1)),
            Type::Array { element, count } => {
                let (size, alignment) = self.measure_layout(*element)?;
                Ok((times(size, *count)?, alignment))
            }
            Type::Vector { element, count } => {
                let (size, _) = self.measure_layout(*element)?;
                let size = times(size, *count)?
                    .max(1)
                    .checked_next_power_of_two()
                    .ok_or(Error::TooLarge)?;
                Ok((size, size))
            }
            Type::Struct { fields, is_packed } => {
                let (mut size, mut most) = (0u32, 1);
                for &field in fields {
                    let (bytes, alignment) = self.measure_layout(field)?;
                    if !is_packed {
                        size = size.next_multiple_of(alignment);
                        most = most.max(alignment);
                    }
                    size = size.checked_add(bytes).ok_or(Error::TooLarge)?;
                }
                Ok((size.next_multiple_of(most), most))
            }
            _ => {
                let bytes = self.width(of)?.bytes();
                Ok((bytes, bytes))
            }
        }
    }

    /// Where each number of a type is in memory, bytes from its start.
    pub fn places(&self, of: u32) -> Result<Vec<(u32, Width)>, Error> {
        if self.module.cells(of)? > MOST_CELLS {
            return Err(Error::TooLarge);
        }
        let mut places = Vec::new();
        self.add_places(of, 0, &mut places)?;
        Ok(places)
    }

    fn add_places(&self, of: u32, first: u32, places: &mut Vec<(u32, Width)>) -> Result<(), Error> {
        match self.module.of(of).ok_or(Error::Malformed)? {
            Type::Void => {}
            Type::Array { element, count } | Type::Vector { element, count } => {
                let (size, _) = self.measure_layout(*element)?;
                for index in 0..*count {
                    self.add_places(*element, first + index as u32 * size, places)?;
                }
            }
            Type::Struct { fields, .. } => {
                for index in 0..fields.len() as u32 {
                    let (field, before) = self.part(Unit::Bytes, of, index)?;
                    self.add_places(field, first + before as u32, places)?;
                }
            }
            _ => places.push((first, self.width(of)?)),
        }
        Ok(())
    }

    fn measure(&self, unit: Unit, of: u32) -> Result<u64, Error> {
        Ok(match unit {
            Unit::Cells => self.module.cells(of)? as u64,
            Unit::Bytes => u64::from(self.layout(of)?.0),
        })
    }

    /// The type of part `index` of a type, and what comes before it.
    fn part(&self, unit: Unit, of: u32, index: u32) -> Result<(u32, u64), Error> {
        let (part, cells) = self.module.part(of, index)?;
        if unit == Unit::Cells {
            return Ok((part, cells as u64));
        }
        let before = match self.module.of(of) {
            Some(Type::Struct { fields, is_packed }) => {
                let mut size = 0u32;
                for (place, &field) in (0..=index).zip(fields) {
                    let (bytes, alignment) = self.measure_layout(field)?;
                    if !is_packed {
                        size = size.next_multiple_of(alignment);
                    }
                    if place < index {
                        size = size.checked_add(bytes).ok_or(Error::TooLarge)?;
                    }
                }
                u64::from(size)
            }
            _ => u64::from(index) * u64::from(self.measure_layout(part)?.0),
        };
        Ok((part, before))
    }

    /// The numbers of a constant, `None` for one nothing is said about.
    fn constant_cells(
        &self,
        of: u32,
        constant: &Constant,
        depth: u32,
        cells: &mut Vec<(Width, Option<u64>)>,
    ) -> Result<(), Error> {
        if depth > MOST_DEPTH || cells.len() > MOST_CELLS {
            return Err(Error::TooLarge);
        }
        match constant {
            Constant::Null => cells.extend(self.widths(of)?.iter().map(|&width| (width, Some(0)))),
            Constant::Undefined => {
                cells.extend(self.widths(of)?.iter().map(|&width| (width, None)));
            }
            Constant::Bits(bits) => {
                let width = self.width(of)?;
                cells.push((width, Some(bits & width.mask())));
            }
            Constant::Data(bits) => {
                let widths = self.widths(of)?;
                if widths.len() != bits.len() {
                    return Err(Error::Malformed);
                }
                cells.extend(
                    widths
                        .iter()
                        .zip(bits)
                        .map(|(&width, bits)| (width, Some(bits & width.mask()))),
                );
            }
            Constant::Parts(parts) => {
                let first = cells.len();
                for (index, &part) in (0..).zip(parts) {
                    let (expected, _) = self.module.part(of, index)?;
                    let (found, constant) = self.constant_at(part).ok_or(Error::Malformed)?;
                    if found != expected {
                        return Err(Error::Malformed);
                    }
                    self.constant_cells(found, constant, depth + 1, cells)?;
                }
                if cells.len() - first != self.module.cells(of)? {
                    return Err(Error::Malformed);
                }
            }
            Constant::Cast { value, .. } => {
                let (from, constant) = self.constant_at(*value).ok_or(Error::Malformed)?;
                if self.widths(from)? != self.widths(of)? {
                    return Err(Error::Malformed);
                }
                self.constant_cells(from, constant, depth + 1, cells)?;
            }
            Constant::Element { .. } | Constant::Other => return Err(Error::Malformed),
        }
        Ok(())
    }

    fn constant_values(
        &self,
        builder: &mut Builder,
        of: u32,
        constant: &Constant,
    ) -> Result<Vec<Value>, Error> {
        let mut cells = Vec::new();
        self.constant_cells(of, constant, 0, &mut cells)?;
        Ok(cells
            .into_iter()
            .map(|(width, bits)| match bits {
                Some(bits) => builder.constant(bits, width),
                None => builder.undefined(width),
            })
            .collect())
    }

    /// Appends a constant to the shader's own data; where it starts.
    fn constant_data(
        &self,
        builder: &mut Builder,
        of: u32,
        constant: &Constant,
    ) -> Result<u32, Error> {
        let mut cells = Vec::new();
        self.constant_cells(of, constant, 0, &mut cells)?;
        let places = self.places(of)?;
        let (size, alignment) = self.layout(of)?;
        let data = &mut builder.shader_mut().constant_data;
        let first = data.len().next_multiple_of(alignment as usize);
        data.resize(first + size as usize, 0);
        for ((at, width), (_, bits)) in places.into_iter().zip(cells) {
            let bytes = bits.unwrap_or(0).to_le_bytes();
            let at = first + at as usize;
            let count = width.bytes() as usize;
            data[at..at + count].copy_from_slice(&bytes[..count]);
        }
        Ok(crate::ir::number(first))
    }

    /// Memory for a variable of an invocation's own.
    fn allocate(
        &self,
        builder: &mut Builder,
        of: u32,
        named: (usize, u32),
    ) -> Result<Pointer, Error> {
        if self.in_memory.contains(&named) {
            let (size, alignment) = self.layout(of)?;
            let address = scratch(builder, size, alignment)?;
            return Ok(Pointer::Memory {
                space: Space::Scratch,
                address,
                access: Access::default(),
            });
        }
        let widths = self.widths(of)?;
        let length = crate::ir::number(widths.len()).max(1);
        let distinct: BTreeSet<Width> = widths.into_iter().collect();
        let arrays = distinct
            .into_iter()
            .map(|width| (width, builder.local(width, length)))
            .collect();
        Ok(Pointer::Cells {
            arrays,
            cell: builder.integer(0),
        })
    }

    /// Writes a call of the function of number `function` from outside any function; what it
    /// gives back.
    ///
    /// # Errors
    /// When the module can't be used.
    pub fn run(
        &mut self,
        builder: &mut Builder,
        function: u32,
        arguments: Vec<Meaning<L::Object>>,
    ) -> Result<(), Error> {
        match self.module.globals.get(function as usize) {
            Some(&Global::Function(place)) => self.inline(builder, place, arguments).map(|_| ()),
            _ => Err(Error::Malformed),
        }
    }

    /// The types of the parameters of the function of number `function`.
    pub fn parameters(&self, function: u32) -> &'a [u32] {
        match self.module.globals.get(function as usize) {
            Some(&Global::Function(place)) => &self.module.functions[place].parameters,
            _ => &[],
        }
    }

    /// Writes the function at `place` here; the numbers it gives back.
    fn inline(
        &mut self,
        builder: &mut Builder,
        place: usize,
        arguments: Vec<Meaning<L::Object>>,
    ) -> Result<Vec<Value>, Error> {
        let module = self.module;
        let function = module.functions.get(place).ok_or(Error::Malformed)?;
        self.written_functions += 1;
        if self.calls.len() >= MOST_CALLS || self.written_functions > MOST_WRITTEN_FUNCTIONS {
            return Err(Error::TooLarge);
        }
        if self.calls.contains(&place)
            || function.blocks.is_empty()
            || function.parameters.len() != arguments.len()
        {
            return Err(Error::Malformed);
        }
        let steps = || function.blocks.iter().flatten();
        let mut extracted = BTreeSet::new();
        let mut phis = BTreeMap::new();
        for step in steps() {
            match &step.instruction {
                &Instruction::ExtractValue {
                    value,
                    first,
                    count,
                } => extracted.extend((first..first + count.min(MOST_CELLS)).map(|at| (value, at))),
                &Instruction::Phi { of, .. } => {
                    let locals = self
                        .widths(of)?
                        .into_iter()
                        .map(|width| builder.local(width, 1))
                        .collect();
                    phis.insert(step.result.ok_or(Error::Malformed)?, locals);
                }
                _ => {}
            }
        }
        let mut types: Vec<Option<u32>> = function
            .parameters
            .iter()
            .chain(function.constants.iter().map(|(of, _)| of))
            .map(|&of| Some(of))
            .collect();
        types.extend(
            steps()
                .filter(|step| step.result.is_some())
                .map(|step| step.of),
        );
        let mut meanings: Vec<_> = arguments.into_iter().map(Some).collect();
        meanings.resize_with(types.len(), || None);
        let successors: Vec<Vec<usize>> = function
            .blocks
            .iter()
            .map(|block| match block.last().map(|step| &step.instruction) {
                Some(&Instruction::Jump(to)) => alloc::vec![to],
                Some(&Instruction::Branch { yes, no, .. }) => alloc::vec![yes, no],
                Some(Instruction::Switch { cases, default, .. }) => core::iter::once(*default)
                    .chain(cases.iter().map(|&(_, to)| to))
                    .collect(),
                _ => Vec::new(),
            })
            .collect();
        let returned = match module.of(function.result) {
            Some(Type::Void) => Vec::new(),
            _ => self
                .widths(function.result)?
                .into_iter()
                .map(|width| builder.local(width, 1))
                .collect(),
        };
        let frame = Frame {
            function: Some(function),
            meanings,
            types,
            around: Some(builder.begin_block()),
            returned,
            phis,
            extracted,
        };
        let outer = core::mem::replace(&mut self.frame, frame);
        self.calls.push(place);
        let is_structured = structure(&successors, builder, self).is_ok();
        self.calls.pop();
        let frame = core::mem::replace(&mut self.frame, outer);
        builder.end();
        match self.error {
            Some(error) => Err(error),
            None if is_structured => Ok(read_locals(builder, &frame.returned)),
            None => Err(Error::Malformed),
        }
    }

    fn own(&self, number: u32) -> Option<usize> {
        (number as usize).checked_sub(self.module.globals.len())
    }

    /// What value `number` stands for.
    pub fn meaning(
        &mut self,
        builder: &mut Builder,
        number: u32,
    ) -> Result<Meaning<L::Object>, Error> {
        if let Some((of, constant)) = self.constant_at(number) {
            self.depth += 1;
            let meaning = match self.depth > MOST_DEPTH {
                true => Err(Error::Malformed),
                false => self.constant(builder, of, constant),
            };
            self.depth -= 1;
            return meaning;
        }
        match self.own(number) {
            Some(own) => self.frame.meanings.get(own).and_then(Option::as_ref),
            None => match self.module.globals[number as usize] {
                Global::Function(place) => return Ok(Meaning::Function(place)),
                _ => self.variables.get(&number),
            },
        }
        .cloned()
        .ok_or(Error::Malformed)
    }

    fn constant(
        &mut self,
        builder: &mut Builder,
        of: u32,
        constant: &Constant,
    ) -> Result<Meaning<L::Object>, Error> {
        let is_pointer = matches!(self.module.of(of), Some(Type::Pointer { .. }));
        match constant {
            Constant::Element {
                base,
                pointer,
                indices,
            } => self.element(builder, *base, *pointer, indices),
            Constant::Cast { value, .. } if is_pointer => self.meaning(builder, *value),
            Constant::Null | Constant::Undefined if is_pointer => {
                Ok(Meaning::Pointer(Pointer::Memory {
                    space: Space::Global,
                    address: builder.constant(0, Width::W64),
                    access: Access::default(),
                }))
            }
            _ => {
                let values = self.constant_values(builder, of, constant)?;
                Ok(Meaning::Values(values.into()))
            }
        }
    }

    /// The numbers value `number` is made of; an address for a pointer.
    pub fn values(&mut self, builder: &mut Builder, number: u32) -> Result<Rc<[Value]>, Error> {
        match self.meaning(builder, number)? {
            Meaning::Values(values) => Ok(values),
            Meaning::Pointer(Pointer::Memory {
                space: Space::Global,
                address,
                ..
            }) => Ok(Rc::from([address])),
            _ => Err(Error::Malformed),
        }
    }

    /// The only number of value `number`.
    pub fn single(&mut self, builder: &mut Builder, number: u32) -> Result<Value, Error> {
        match *self.values(builder, number)? {
            [value] => Ok(value),
            _ => Err(Error::Malformed),
        }
    }

    pub fn pointer(&mut self, builder: &mut Builder, number: u32) -> Result<Pointer, Error> {
        match self.meaning(builder, number)? {
            Meaning::Pointer(pointer) => Ok(pointer),
            _ => Err(Error::Malformed),
        }
    }

    /// The type a pointer type points to.
    pub fn target(&self, of: u32) -> Result<u32, Error> {
        match self.module.of(of) {
            Some(&Type::Pointer { to: Some(to), .. }) => Ok(to),
            _ => Err(Error::Malformed),
        }
    }

    fn element(
        &mut self,
        builder: &mut Builder,
        base: u32,
        pointer: u32,
        indices: &[u32],
    ) -> Result<Meaning<L::Object>, Error> {
        Ok(Meaning::Pointer(match self.meaning(builder, pointer)? {
            Meaning::Object(object) => {
                return L::element(self, builder, &object, base, indices).map(Meaning::Object);
            }
            Meaning::Pointer(Pointer::Cells { arrays, cell }) => Pointer::Cells {
                arrays,
                cell: self.step(builder, Unit::Cells, cell, base, indices)?,
            },
            Meaning::Pointer(Pointer::Memory {
                space,
                address,
                access,
            }) => Pointer::Memory {
                space,
                address: self.step(builder, Unit::Bytes, address, base, indices)?,
                access,
            },
            _ => return Err(Error::Malformed),
        }))
    }

    /// `first` moved to the part of a `base` that `indices` name.
    fn step(
        &mut self,
        builder: &mut Builder,
        unit: Unit,
        first: Value,
        base: u32,
        indices: &[u32],
    ) -> Result<Value, Error> {
        let width = builder.width(first);
        let mut of = base;
        let mut known = 0i64;
        let mut further = None;
        for (level, &index) in indices.iter().enumerate() {
            let value = self.single(builder, index)?;
            let is_struct = level > 0 && matches!(self.module.of(of), Some(Type::Struct { .. }));
            if is_struct {
                let index = builder.known(value).ok_or(Error::Malformed)?;
                let index = u32::try_from(index).map_err(|_| Error::Malformed)?;
                let (part, before) = self.part(unit, of, index)?;
                of = part;
                known = known.wrapping_add(before as i64);
                continue;
            }
            if level > 0 {
                of = match self.module.of(of) {
                    Some(&(Type::Array { element, .. } | Type::Vector { element, .. })) => element,
                    _ => return Err(Error::Malformed),
                };
            }
            let size = self.measure(unit, of)?;
            match builder.known(value) {
                Some(bits) => {
                    let index = with_sign(bits, builder.width(value));
                    known = known.wrapping_add(index.wrapping_mul(size as i64));
                }
                None => {
                    let index = as_index(builder, value, width);
                    let size = u32::try_from(size).map_err(|_| Error::TooLarge)?;
                    let more = builder.imul_constant(index, size);
                    further = add(builder, further, more);
                }
            }
        }
        let mut place = first;
        if let Some(further) = further {
            place = builder.iadd(place, further);
        }
        if known != 0 {
            let known = builder.constant(known as u64, width);
            place = builder.iadd(place, known);
        }
        Ok(place)
    }

    /// The numbers of the `of` at `pointer`.
    pub fn load_values(
        &self,
        builder: &mut Builder,
        pointer: &Pointer,
        of: u32,
    ) -> Result<Vec<Value>, Error> {
        match pointer {
            Pointer::Cells { arrays, cell } => (0..)
                .zip(self.widths(of)?)
                .map(|(place, width)| {
                    let local = array_of(arrays, width)?;
                    let index = builder.iadd_constant(*cell, place);
                    Ok(builder.read_local(local, index))
                })
                .collect(),
            &Pointer::Memory {
                space,
                address,
                access,
            } => {
                let places = self.places(of)?;
                Ok(read_memory(builder, space, address, access, &places))
            }
        }
    }

    /// Puts `values`, those of an `of`, where `pointer` points.
    pub fn store_values(
        &self,
        builder: &mut Builder,
        pointer: &Pointer,
        of: u32,
        values: &[Value],
    ) -> Result<(), Error> {
        match pointer {
            Pointer::Cells { arrays, cell } => write_cells(builder, arrays, *cell, values),
            &Pointer::Memory {
                space,
                address,
                access,
            } => {
                let places = self.places(of)?;
                write_memory(builder, space, address, access, &places, values);
                Ok(())
            }
        }
    }

    fn store(&mut self, builder: &mut Builder, pointer: u32, value: u32) -> Result<(), Error> {
        let to = self.pointer(builder, pointer)?;
        let values = match (self.meaning(builder, value)?, &to) {
            (Meaning::Values(values), _) => values,
            (Meaning::Pointer(Pointer::Memory { address, .. }), _) => {
                Rc::from([as_address(builder, address, Width::W64)])
            }
            _ => return Err(Error::Malformed),
        };
        match to {
            Pointer::Cells { arrays, cell } => write_cells(builder, &arrays, cell, &values),
            Pointer::Memory {
                space,
                address,
                access,
            } => {
                let places = match self.type_of(value) {
                    Some(of) => self.places(of)?,
                    None => (0..)
                        .zip(&*values)
                        .map(|(place, &value)| {
                            let width = builder.width(value);
                            (place * width.bytes(), width)
                        })
                        .collect(),
                };
                write_memory(builder, space, address, access, &places, &values);
                Ok(())
            }
        }
    }

    /// The type of a value of the function being written.
    fn type_of(&self, number: u32) -> Option<u32> {
        match self.constant_at(number) {
            Some((of, _)) => Some(of),
            None => self.frame.types.get(self.own(number)?).copied().flatten(),
        }
    }

    fn block(&mut self, builder: &mut Builder, block: usize) -> Result<Exit, Error> {
        let function = self.frame.function.ok_or(Error::Malformed)?;
        let (end, steps) = function.blocks[block]
            .split_last()
            .ok_or(Error::Malformed)?;
        for step in steps {
            if builder.shader().widths.len() > MOST_VALUES {
                return Err(Error::TooLarge);
            }
            let is_exact = step.marks.fast == 0 && uses_floats(&step.instruction);
            let was_exact = builder.set_exact(is_exact);
            let meaning = self.instruction(builder, step);
            builder.set_exact(was_exact);
            if let (Some(meaning), Some(number)) = (meaning?, step.result) {
                let own = self.own(number).ok_or(Error::Malformed)?;
                *self.frame.meanings.get_mut(own).ok_or(Error::Malformed)? = Some(meaning);
            }
        }
        self.exit(builder, end)
    }

    fn exit(&mut self, builder: &mut Builder, end: &Step) -> Result<Exit, Error> {
        Ok(match &end.instruction {
            &Instruction::Jump(to) => Exit::Goto(to),
            &Instruction::Branch { condition, yes, no } => {
                let condition = self.single(builder, condition)?;
                if builder.width(condition) != Width::Bool {
                    return Err(Error::Malformed);
                }
                Exit::Branch { condition, yes, no }
            }
            Instruction::Switch {
                value,
                cases,
                default,
            } => {
                let value = self.single(builder, *value)?;
                let mut numbers = BTreeSet::new();
                let mut kept = Vec::with_capacity(cases.len());
                for &(number, to) in cases {
                    let number = self.known(number)? & builder.width(value).mask();
                    if numbers.insert(number) {
                        kept.push((number, to));
                    }
                }
                Exit::Switch {
                    value,
                    cases: kept,
                    default: *default,
                }
            }
            Instruction::Return(value) => {
                if let Some(value) = value {
                    let values = self.values(builder, *value)?;
                    write_locals(builder, &self.frame.returned, &values)?;
                }
                self.frame.around.map_or(Exit::Return, Exit::Leave)
            }
            _ => Exit::Unreachable,
        })
    }

    fn hand_to_phis(&mut self, builder: &mut Builder, from: usize, to: usize) -> Result<(), Error> {
        let function = self.frame.function.ok_or(Error::Malformed)?;
        let mut handed = Vec::new();
        for step in &function.blocks[to] {
            let Instruction::Phi { sources, .. } = &step.instruction else {
                continue;
            };
            let &(source, _) = sources
                .iter()
                .find(|(_, block)| *block == from)
                .ok_or(Error::Malformed)?;
            let values = match self.meaning(builder, source)? {
                Meaning::Values(values) => values,
                Meaning::Pointer(Pointer::Memory { address, .. }) => {
                    Rc::from([as_address(builder, address, Width::W64)])
                }
                _ => return Err(Error::Unsupported(0)),
            };
            handed.push((step.result.ok_or(Error::Malformed)?, values));
        }
        for (number, values) in handed {
            let locals = self.frame.phis.get(&number).ok_or(Error::Malformed)?;
            write_locals(builder, locals, &values)?;
        }
        Ok(())
    }

    fn phi(
        &mut self,
        builder: &mut Builder,
        of: u32,
        number: u32,
    ) -> Result<Meaning<L::Object>, Error> {
        let locals = self.frame.phis.get(&number).ok_or(Error::Malformed)?;
        let values = read_locals(builder, locals);
        if !matches!(self.module.of(of), Some(Type::Pointer { .. })) {
            return Ok(Meaning::Values(values.into()));
        }
        let (space, access) = self
            .memory_behind(builder, number, &mut BTreeSet::new())
            .unwrap_or((Space::Global, Access::default()));
        Ok(Meaning::Pointer(Pointer::Memory {
            space,
            address: as_address(builder, values[0], address_width(space)),
            access,
        }))
    }

    /// The memory a pointer a phi chose is in, found through what it was made from: a phi may
    /// come before its last source is written.
    fn memory_behind(
        &mut self,
        builder: &mut Builder,
        number: u32,
        seen: &mut BTreeSet<u32>,
    ) -> Option<(Space, Access)> {
        if !seen.insert(number) {
            return None;
        }
        let function = self.frame.function?;
        let made = function
            .blocks
            .iter()
            .flatten()
            .find(|step| step.result == Some(number));
        let sources = match made.map(|step| &step.instruction) {
            Some(Instruction::Phi { sources, .. }) => {
                sources.iter().map(|&(source, _)| source).collect()
            }
            Some(&Instruction::Element { pointer, .. }) => alloc::vec![pointer],
            Some(&(Instruction::Cast { value, .. } | Instruction::Copy(value))) => {
                alloc::vec![value]
            }
            Some(&Instruction::Select { a, b, .. }) => alloc::vec![a, b],
            _ => {
                return match self.pointer(builder, number).ok()? {
                    Pointer::Memory { space, access, .. } => Some((space, access)),
                    Pointer::Cells { .. } => None,
                };
            }
        };
        sources
            .into_iter()
            .find_map(|source| self.memory_behind(builder, source, seen))
    }

    fn instruction(&mut self, builder: &mut Builder, step: &Step) -> Given<L::Object> {
        let values: Vec<Value> = match &step.instruction {
            &Instruction::Binary {
                operation,
                a,
                b,
                is_float,
            } => {
                let (a, b) = (self.values(builder, a)?, self.values(builder, b)?);
                pairs(&a, &b)?
                    .map(|(a, b)| binary(builder, operation, is_float, a, b))
                    .collect::<Result<_, _>>()?
            }
            &Instruction::Negate(value) => self
                .values(builder, value)?
                .iter()
                .map(|&value| builder.alu(Alu::FNeg, &[value]))
                .collect(),
            &Instruction::Cast {
                operation,
                value,
                to,
            } => return self.cast(builder, operation, value, to).map(Some),
            Instruction::Element {
                base,
                pointer,
                indices,
            } => return self.element(builder, *base, *pointer, indices).map(Some),
            &Instruction::Select { condition, a, b } => {
                return self.select(builder, condition, a, b).map(Some);
            }
            &Instruction::ExtractElement { vector, index } => {
                let vector = self.values(builder, vector)?;
                let index = self.single(builder, index)?;
                if vector.is_empty() {
                    return Err(Error::Malformed);
                }
                alloc::vec![choose(builder, &vector, index)]
            }
            &Instruction::InsertElement {
                vector,
                element,
                index,
            } => {
                let mut vector = self.values(builder, vector)?.to_vec();
                let element = self.single(builder, element)?;
                let index = self.single(builder, index)?;
                match builder.known(index) {
                    Some(known) => {
                        let place = usize::try_from(known).map_err(|_| Error::Malformed)?;
                        *vector.get_mut(place).ok_or(Error::Malformed)? = element;
                    }
                    None => {
                        let index = as_index(builder, index, Width::W32);
                        for (place, value) in (0..).zip(&mut vector) {
                            let place = builder.integer(place);
                            let is_this = builder.alu(Alu::IEqual, &[index, place]);
                            *value = builder.select(is_this, element, *value);
                        }
                    }
                }
                vector
            }
            &Instruction::Shuffle { a, b, mask } => {
                let mut from = self.values(builder, a)?.to_vec();
                from.extend_from_slice(&self.values(builder, b)?);
                let (of, constant) = self.constant_at(mask).ok_or(Error::Malformed)?;
                let mut cells = Vec::new();
                self.constant_cells(of, constant, 0, &mut cells)?;
                let any = *from.first().ok_or(Error::Malformed)?;
                cells
                    .into_iter()
                    .map(|(_, place)| match place {
                        Some(place) => from.get(place as usize).copied().ok_or(Error::Malformed),
                        None => Ok(any),
                    })
                    .collect::<Result<_, _>>()?
            }
            &Instruction::Compare { predicate, a, b } => {
                let mut sides = Vec::with_capacity(2);
                for side in [a, b] {
                    sides.push(match self.meaning(builder, side)? {
                        Meaning::Pointer(Pointer::Memory { address, .. }) => Rc::from([address]),
                        Meaning::Values(values) => values,
                        _ => return Err(Error::Malformed),
                    });
                }
                pairs(&sides[0], &sides[1])?
                    .map(|(a, b)| compare(builder, predicate, a, b))
                    .collect::<Result<_, _>>()?
            }
            &Instruction::ExtractValue {
                value,
                first,
                count,
            } => self
                .values(builder, value)?
                .get(first..first + count)
                .ok_or(Error::Malformed)?
                .to_vec(),
            &Instruction::InsertValue { into, value, first } => {
                let mut whole = self.values(builder, into)?.to_vec();
                let part = self.values(builder, value)?;
                whole
                    .get_mut(first..first + part.len())
                    .ok_or(Error::Malformed)?
                    .copy_from_slice(&part);
                whole
            }
            &Instruction::Phi { of, .. } => {
                let number = step.result.ok_or(Error::Malformed)?;
                return self.phi(builder, of, number).map(Some);
            }
            &Instruction::Allocate { of } => {
                let place = self.calls.last().copied().ok_or(Error::Malformed)?;
                let number = step.result.ok_or(Error::Malformed)?;
                let pointer = self.allocate(builder, of, (place, number))?;
                return Ok(Some(Meaning::Pointer(pointer)));
            }
            &Instruction::Load { of, pointer } => {
                return self.load(builder, of, pointer).map(Some);
            }
            &Instruction::Store { pointer, value } => {
                self.store(builder, pointer, value)?;
                return Ok(None);
            }
            &Instruction::Modify {
                operation,
                pointer,
                value,
            } => {
                let value = self.single(builder, value)?;
                let (operation, value) = modification(builder, operation, value)?;
                alloc::vec![self.atomic(builder, operation, pointer, value, None)?]
            }
            &Instruction::CompareExchange {
                pointer,
                compare,
                new,
            } => {
                let compare = self.single(builder, compare)?;
                let new = self.single(builder, new)?;
                let operation = AtomicOperation::CompareExchange;
                let before = self.atomic(builder, operation, pointer, new, Some(compare))?;
                let is_changed = builder.alu(Alu::IEqual, &[before, compare]);
                alloc::vec![before, is_changed]
            }
            Instruction::Fence => return Ok(None),
            &Instruction::Copy(value) => return self.meaning(builder, value).map(Some),
            Instruction::Call {
                function,
                arguments,
                result,
            } => return self.call(builder, step, *function, arguments, *result),
            _ => return Err(Error::Malformed),
        };
        Ok(Some(Meaning::Values(values.into())))
    }

    fn atomic(
        &mut self,
        builder: &mut Builder,
        operation: AtomicOperation,
        pointer: u32,
        value: Value,
        compare: Option<Value>,
    ) -> Result<Value, Error> {
        let Pointer::Memory { space, address, .. } = self.pointer(builder, pointer)? else {
            return Err(Error::Malformed);
        };
        let width = builder.width(value);
        let kind = Kind::Atomic {
            space,
            operation,
            address,
            value,
            compare,
        };
        Ok(builder.one(kind, width))
    }

    fn load(
        &mut self,
        builder: &mut Builder,
        of: u32,
        pointer: u32,
    ) -> Result<Meaning<L::Object>, Error> {
        let from = match self.meaning(builder, pointer)? {
            Meaning::Pointer(from) => from,
            object @ Meaning::Object(_) => return Ok(object),
            _ => return Err(Error::Malformed),
        };
        let values = self.load_values(builder, &from, of)?;
        Ok(match (self.module.of(of), &values[..]) {
            (Some(Type::Pointer { .. }), &[address]) => Meaning::Pointer(Pointer::Memory {
                space: Space::Global,
                address,
                access: Access::default(),
            }),
            _ => Meaning::Values(values.into()),
        })
    }

    fn select(
        &mut self,
        builder: &mut Builder,
        condition: u32,
        a: u32,
        b: u32,
    ) -> Result<Meaning<L::Object>, Error> {
        let conditions = self.values(builder, condition)?;
        let first = *conditions.first().ok_or(Error::Malformed)?;
        match (self.meaning(builder, a)?, self.meaning(builder, b)?) {
            (Meaning::Values(a), Meaning::Values(b)) => {
                if conditions.len() != 1 && conditions.len() != a.len() {
                    return Err(Error::Malformed);
                }
                let values: Vec<Value> = pairs(&a, &b)?
                    .enumerate()
                    .map(|(place, (a, b))| {
                        let condition = conditions.get(place).copied().unwrap_or(first);
                        builder.select(condition, a, b)
                    })
                    .collect();
                Ok(Meaning::Values(values.into()))
            }
            (
                Meaning::Pointer(Pointer::Memory {
                    space,
                    address: a,
                    access,
                }),
                Meaning::Pointer(Pointer::Memory {
                    space: other,
                    address: b,
                    ..
                }),
            ) if space == other => Ok(Meaning::Pointer(Pointer::Memory {
                space,
                address: builder.select(first, a, b),
                access,
            })),
            _ => Err(Error::Malformed),
        }
    }

    fn cast(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        value: u32,
        to: u32,
    ) -> Result<Meaning<L::Object>, Error> {
        const TO_INTEGER: u32 = 9;
        const TO_POINTER: u32 = 10;
        const SAME_BITS: u32 = 11;
        let given = match self.meaning(builder, value)? {
            Meaning::Values(values) => values,
            Meaning::Pointer(Pointer::Memory { address, .. }) if operation == TO_INTEGER => {
                let address = as_address(builder, address, self.width(to)?);
                return Ok(Meaning::Values(Rc::from([address])));
            }
            other => return Ok(other),
        };
        if operation == TO_POINTER {
            let [address] = *given else {
                return Err(Error::Malformed);
            };
            return Ok(Meaning::Pointer(Pointer::Memory {
                space: Space::Global,
                address: as_address(builder, address, Width::W64),
                access: Access::default(),
            }));
        }
        let widths = self.widths(to)?;
        if operation == SAME_BITS {
            let values = regroup(builder, &given, &widths)?;
            return Ok(Meaning::Values(values.into()));
        }
        if given.len() != widths.len() {
            return Err(Error::Malformed);
        }
        let values: Vec<Value> = given
            .iter()
            .zip(widths)
            .map(|(&value, width)| convert(builder, operation, value, width))
            .collect::<Result<_, _>>()?;
        Ok(Meaning::Values(values.into()))
    }

    fn call(
        &mut self,
        builder: &mut Builder,
        step: &Step,
        function: u32,
        arguments: &[u32],
        result: u32,
    ) -> Given<L::Object> {
        let Meaning::Function(place) = self.meaning(builder, function)? else {
            return Err(Error::Malformed);
        };
        let module = self.module;
        let called = &module.functions[place];
        if called.blocks.is_empty() {
            let call = Call {
                name: &called.name,
                arguments,
                parameters: &called.parameters,
                result,
                number: step.result,
                marks: step.marks,
            };
            return L::call(self, builder, &call);
        }
        let given = arguments
            .iter()
            .map(|&argument| self.meaning(builder, argument))
            .collect::<Result<_, _>>()?;
        let values = self.inline(builder, place, given)?;
        Ok(Some(match (module.of(result), &values[..]) {
            (Some(Type::Pointer { .. }), &[address]) => Meaning::Pointer(Pointer::Memory {
                space: Space::Global,
                address,
                access: Access::default(),
            }),
            _ => Meaning::Values(values.into()),
        }))
    }
}

impl<L: Language> Blocks for Lower<'_, L> {
    fn write(&mut self, builder: &mut Builder, block: usize) -> Exit {
        if self.error.is_some() {
            return Exit::Unreachable;
        }
        self.block(builder, block).unwrap_or_else(|error| {
            self.error = Some(error);
            Exit::Unreachable
        })
    }

    fn jump(&mut self, builder: &mut Builder, from: usize, to: usize) {
        if self.error.is_none() {
            self.error = self.hand_to_phis(builder, from, to).err();
        }
    }
}

/// The address of `size` new bytes of an invocation's own memory.
pub(crate) fn scratch(builder: &mut Builder, size: u32, alignment: u32) -> Result<Value, Error> {
    let bytes = &mut builder.shader_mut().scratch_bytes;
    let first = bytes.next_multiple_of(alignment);
    *bytes = first.checked_add(size).ok_or(Error::TooLarge)?;
    Ok(builder.integer(first))
}

fn as_address(builder: &mut Builder, address: Value, width: Width) -> Value {
    match builder.width(address) == width {
        true => address,
        false => builder.alu_to(Alu::UToU, &[address], width),
    }
}

fn array_of(arrays: &[(Width, Local)], width: Width) -> Result<Local, Error> {
    arrays
        .iter()
        .find(|(of, _)| *of == width)
        .map(|&(_, local)| local)
        .ok_or(Error::Malformed)
}

fn write_cells(
    builder: &mut Builder,
    arrays: &[(Width, Local)],
    first: Value,
    values: &[Value],
) -> Result<(), Error> {
    for (place, &value) in (0..).zip(values) {
        let local = array_of(arrays, builder.width(value))?;
        let index = builder.iadd_constant(first, place);
        builder.write_local(local, index, value);
    }
    Ok(())
}

fn pairs<'v>(
    a: &'v [Value],
    b: &'v [Value],
) -> Result<impl Iterator<Item = (Value, Value)> + 'v, Error> {
    match a.len() == b.len() {
        true => Ok(a.iter().copied().zip(b.iter().copied())),
        false => Err(Error::Malformed),
    }
}

fn uses_floats(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::Binary { is_float: true, .. }
            | Instruction::Compare {
                predicate: 0..=15,
                ..
            }
    )
}

fn binary(
    builder: &mut Builder,
    operation: BinaryOperation,
    is_float: bool,
    a: Value,
    b: Value,
) -> Result<Value, Error> {
    let width = builder.width(a);
    if width != builder.width(b) {
        return Err(Error::Malformed);
    }
    if is_float {
        let minus_zero = 1 << (width.bits() - 1);
        return Ok(match operation {
            BinaryOperation::Add => builder.fadd(a, b),
            BinaryOperation::Subtract if builder.known(a) == Some(minus_zero) => {
                builder.alu(Alu::FNeg, &[b])
            }
            BinaryOperation::Subtract => builder.fsub(a, b),
            BinaryOperation::Multiply => builder.fmul(a, b),
            BinaryOperation::DivideSigned => builder.alu(Alu::FDiv, &[a, b]),
            BinaryOperation::RemainderSigned => truncated_remainder(builder, a, b),
            _ => return Err(Error::Malformed),
        });
    }
    let alu = match operation {
        BinaryOperation::Add | BinaryOperation::Subtract if width == Width::Bool => Alu::Xor,
        BinaryOperation::Multiply if width == Width::Bool => Alu::And,
        BinaryOperation::Add => Alu::IAdd,
        BinaryOperation::Subtract => Alu::ISub,
        BinaryOperation::Multiply => Alu::IMul,
        BinaryOperation::DivideUnsigned => Alu::UDiv,
        BinaryOperation::DivideSigned => Alu::SDiv,
        BinaryOperation::RemainderUnsigned => Alu::URem,
        BinaryOperation::RemainderSigned => Alu::SRem,
        BinaryOperation::ShiftLeft => Alu::ShiftLeft,
        BinaryOperation::ShiftRight => Alu::ShiftRight,
        BinaryOperation::ShiftRightSigned => Alu::ShiftRightSigned,
        BinaryOperation::And => Alu::And,
        BinaryOperation::Or => Alu::Or,
        BinaryOperation::Xor => Alu::Xor,
    };
    Ok(builder.alu(alu, &[a, b]))
}

fn compare(builder: &mut Builder, predicate: u32, a: Value, b: Value) -> Result<Value, Error> {
    if builder.width(a) != builder.width(b) {
        return Err(Error::Malformed);
    }
    let (alu, is_swapped, is_negated) = match predicate {
        0 | 15 => return Ok(builder.truth(predicate == 15)),
        1 => (Alu::FEqual, false, false),
        2 => (Alu::FLess, true, false),
        3 => (Alu::FLessEqual, true, false),
        4 => (Alu::FLess, false, false),
        5 => (Alu::FLessEqual, false, false),
        6 | 9 => {
            let below = builder.alu(Alu::FLess, &[a, b]);
            let above = builder.alu(Alu::FLess, &[b, a]);
            let differ = builder.alu(Alu::Or, &[below, above]);
            return Ok(match predicate {
                6 => differ,
                _ => builder.not(differ),
            });
        }
        7 | 8 => {
            let [a, b] = [a, b].map(|value| is_not_a_number(builder, value));
            let is_either = builder.alu(Alu::Or, &[a, b]);
            return Ok(match predicate {
                8 => is_either,
                _ => builder.not(is_either),
            });
        }
        10 => (Alu::FLessEqual, false, true),
        11 => (Alu::FLess, false, true),
        12 => (Alu::FLessEqual, true, true),
        13 => (Alu::FLess, true, true),
        14 => (Alu::FNotEqual, false, false),
        32 => (Alu::IEqual, false, false),
        33 => (Alu::INotEqual, false, false),
        34 => (Alu::ULess, true, false),
        35 => (Alu::ULess, false, true),
        36 => (Alu::ULess, false, false),
        37 => (Alu::ULess, true, true),
        38 => (Alu::SLess, true, false),
        39 => (Alu::SLess, false, true),
        40 => (Alu::SLess, false, false),
        41 => (Alu::SLess, true, true),
        _ => return Err(Error::Malformed),
    };
    let sides = match is_swapped {
        true => [b, a],
        false => [a, b],
    };
    let found = builder.alu(alu, &sides);
    Ok(match is_negated {
        true => builder.not(found),
        false => found,
    })
}

fn convert(
    builder: &mut Builder,
    operation: u32,
    value: Value,
    width: Width,
) -> Result<Value, Error> {
    let mut value = value;
    let alu = match operation {
        0 | 1 => Alu::UToU,
        2 => Alu::SToS,
        3 => Alu::FToU,
        4 => Alu::FToS,
        5 | 6 => {
            let (widen, alu) = match operation {
                5 => (Alu::UToU, Alu::UToF),
                _ => (Alu::SToS, Alu::SToF),
            };
            if builder.width(value) == Width::Bool {
                value = builder.alu_to(widen, &[value], Width::W32);
            }
            alu
        }
        7 | 8 => Alu::FToF,
        _ => return Err(Error::Unsupported(operation)),
    };
    Ok(builder.alu_to(alu, &[value], width))
}

/// What an atomic change by LLVM's number is, with the value it takes.
fn modification(
    builder: &mut Builder,
    number: u32,
    value: Value,
) -> Result<(AtomicOperation, Value), Error> {
    Ok(match number {
        0 => (AtomicOperation::Exchange, value),
        1 => (AtomicOperation::IAdd, value),
        2 => (AtomicOperation::IAdd, builder.alu(Alu::INeg, &[value])),
        3 => (AtomicOperation::And, value),
        5 => (AtomicOperation::Or, value),
        6 => (AtomicOperation::Xor, value),
        7 => (AtomicOperation::SMax, value),
        8 => (AtomicOperation::SMin, value),
        9 => (AtomicOperation::UMax, value),
        10 => (AtomicOperation::UMin, value),
        11 => (AtomicOperation::FAdd, value),
        _ => return Err(Error::Unsupported(number)),
    })
}

/// The variables something works on by address: what an atomic change or a function of the
/// language is given, what is chosen among while the shader runs, what is stored itself and what
/// is read as numbers of another width.
fn find_memory<L: Language>(module: &Module) -> BTreeSet<(usize, u32)> {
    let globals = module.globals.len();
    let key = |function: usize, number: u32| match (number as usize) < globals {
        true => (NO_FUNCTION, number),
        false => (function, number),
    };
    let is_pointer = |of: u32| matches!(module.of(of), Some(Type::Pointer { .. }));
    let mut made: BTreeMap<(usize, u32), &Instruction> = BTreeMap::new();
    let mut calls: BTreeMap<usize, Vec<(usize, &[u32])>> = BTreeMap::new();
    let mut waiting = Vec::new();
    for (place, function) in module.functions.iter().enumerate() {
        for step in function.blocks.iter().flatten() {
            if let Some(number) = step.result {
                made.insert((place, number), &step.instruction);
            }
            let mut needs = |number: u32| waiting.push(key(place, number));
            match &step.instruction {
                Instruction::Modify { pointer, .. }
                | Instruction::CompareExchange { pointer, .. } => needs(*pointer),
                Instruction::Phi { of, sources } if is_pointer(*of) => {
                    sources.iter().for_each(|&(source, _)| needs(source));
                }
                Instruction::Select { a, b, .. } => {
                    needs(*a);
                    needs(*b);
                }
                Instruction::Store { value, .. } => needs(*value),
                Instruction::Cast {
                    operation: 9 | 12,
                    value,
                    ..
                } => needs(*value),
                Instruction::Call {
                    function,
                    arguments,
                    ..
                } => {
                    let Some(&Global::Function(called)) = module.globals.get(*function as usize)
                    else {
                        continue;
                    };
                    let of = &module.functions[called];
                    if !of.blocks.is_empty() {
                        calls.entry(called).or_default().push((place, arguments));
                    } else if L::takes_memory(&of.name) {
                        arguments.iter().for_each(|&argument| needs(argument));
                    }
                }
                _ => {}
            }
        }
    }
    for (&(place, number), instruction) in &made {
        if let &&Instruction::Cast {
            operation: 11,
            value,
            to,
        } = instruction
            && let Some(&Type::Pointer { to: Some(to), .. }) = module.of(to)
            && has_other_widths(module, &made, (place, value), to)
        {
            waiting.push((place, number));
        }
    }
    let mut found = BTreeSet::new();
    while let Some(named @ (place, number)) = waiting.pop() {
        if !found.insert(named) || place == NO_FUNCTION {
            continue;
        }
        let function = &module.functions[place];
        let own = number as usize - globals;
        if own < function.parameters.len() {
            for &(caller, arguments) in calls.get(&place).into_iter().flatten() {
                if let Some(&argument) = arguments.get(own) {
                    waiting.push(key(caller, argument));
                }
            }
            continue;
        }
        match made.get(&named) {
            Some(&&Instruction::Element { pointer, .. }) => waiting.push(key(place, pointer)),
            Some(&&(Instruction::Cast { value, .. } | Instruction::Copy(value))) => {
                waiting.push(key(place, value));
            }
            Some(&&Instruction::Select { a, b, .. }) => {
                waiting.extend([key(place, a), key(place, b)]);
            }
            Some(Instruction::Phi { sources, .. }) => {
                waiting.extend(sources.iter().map(|&(source, _)| key(place, source)));
            }
            _ => {}
        }
    }
    found
}

/// Whether what the pointer `from` comes from has no numbers as wide as those of `to`. A pointer
/// to bytes is how a whole variable is named, not how it is read.
fn has_other_widths(
    module: &Module,
    made: &BTreeMap<(usize, u32), &Instruction>,
    (place, mut from): (usize, u32),
    to: u32,
) -> bool {
    fn widths(module: &Module, of: u32, depth: u32, found: &mut BTreeSet<u32>) {
        match module.of(of) {
            Some(Type::Float(width)) => {
                found.insert(width.bits());
            }
            Some(Type::Integer(bits)) => {
                found.insert(*bits);
            }
            Some(Type::Array { element, .. } | Type::Vector { element, .. })
                if depth < MOST_DEPTH =>
            {
                widths(module, *element, depth + 1, found);
            }
            Some(Type::Struct { fields, .. }) if depth < MOST_DEPTH => {
                for &field in fields {
                    widths(module, field, depth + 1, found);
                }
            }
            _ => {}
        }
    }
    if module.of(to) == Some(&Type::Integer(8)) {
        return false;
    }
    for _ in 0..MOST_CALLS {
        match made.get(&(place, from)) {
            Some(&&Instruction::Element { pointer, .. }) => from = pointer,
            Some(&&(Instruction::Cast { value, .. } | Instruction::Copy(value))) => from = value,
            Some(&&Instruction::Allocate { of }) => {
                let (mut has, mut wants) = (BTreeSet::new(), BTreeSet::new());
                widths(module, of, 0, &mut has);
                widths(module, to, 0, &mut wants);
                return !wants.is_subset(&has);
            }
            _ => return false,
        }
    }
    false
}
