//! What goes in and out of a shader, a component at a time, by the element of its signature.

use super::entry::{Entry, semantic};
use super::{Dxil, resized};
use crate::bitcode::lower::{Call, Error, Lower};
use crate::builder::Builder;
use crate::dxbc::container::ComponentKind;
use crate::dxbc::declare::Cell;
use crate::dxbc::operand::given;
use crate::formulas::{as_index, choose, field};
use crate::ir::{Alu, Few, InputPlace, Kind, Slot, Stage, Value, Width};
use alloc::vec::Vec;

/// Which component an operation names.
struct Named<'e> {
    entry: &'e Entry,
    row: Value,
    column: u8,
}

/// Reads a component; `read` makes the operation from its slot, its component and an index that
/// is added to the slot.
fn read(
    builder: &mut Builder,
    named: &Named<'_>,
    may_index: bool,
    read: &dyn Fn(Slot, u8, Option<Value>) -> Kind,
) -> Value {
    let &Named { entry, row, column } = named;
    let one = |builder: &mut Builder, row: u32| match entry.cell(row, column) {
        Some(Cell::Slot { slot, component }) => {
            builder.one(read(slot, component, None), Width::W32)
        }
        Some(Cell::Given(value)) => given(builder, value),
        None => builder.integer(0),
    };
    if let Some(row) = builder.known(row) {
        return one(builder, row as u32);
    }
    if let (true, semantic::ARBITRARY, Some(Cell::Slot { slot, component })) =
        (may_index, entry.meaning, entry.cell(0, column))
    {
        return builder.one(read(slot, component, Some(row)), Width::W32);
    }
    let rows: Vec<Value> = (0..entry.rows).map(|row| one(builder, row)).collect();
    choose(builder, &rows, row)
}

/// Writes a component of a mesh shader's vertex or primitive.
fn write(builder: &mut Builder, named: &Named<'_>, vertex: Value, value: Value) {
    let &Named { entry, row, column } = named;
    let known = builder.known(row);
    for place in 0..entry.rows {
        let Some(Cell::Slot { slot, component }) = entry.cell(place, column) else {
            continue;
        };
        let kind = Kind::WriteOutput {
            slot,
            component,
            index: None,
            vertex: Some(vertex),
            values: Few::new(&[value]),
        };
        match known {
            Some(known) if known != u64::from(place) => {}
            Some(_) => builder.effect(kind),
            None => {
                let place = builder.integer(place);
                let is_here = builder.alu(Alu::IEqual, &[row, place]);
                builder.begin_if(is_here);
                builder.effect(kind);
                builder.end();
            }
        }
    }
}

impl Lower<'_, Dxil<'_>> {
    pub(super) fn varying(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Vec<Value>, Error> {
        let element = self.fixed(call, 1)? as usize;
        let row = self.integer(builder, call, 2)?;
        let column = self.fixed(call, 3)?;
        if column > 3 {
            return Err(Error::Malformed);
        }
        let column = column as u8;
        let further = match call.arguments.len() {
            0..=4 => None,
            _ => self.said(builder, call, 4)?,
        };
        let place = match operation {
            87 => {
                let mut steps = [4, 5].map(|index| self.scalar(builder, call, index));
                for step in &mut steps {
                    let bits = field(builder, (*step)?, 0, 4, true);
                    let step_float = builder.alu_to(Alu::SToF, &[bits], Width::W32);
                    let sixteenth = builder.float(1.0 / 16.0, Width::W32);
                    *step = Ok(builder.fmul(step_float, sixteenth));
                }
                let [x, y] = steps;
                InputPlace::Offset(x?, y?)
            }
            88 => InputPlace::Sample(further.ok_or(Error::Malformed)?),
            89 => InputPlace::Centroid,
            _ => InputPlace::Declared,
        };
        let last = match operation {
            171 | 172 => Some(self.integer(builder, call, 5)?),
            _ => None,
        };
        let language = &self.language;
        let entries = match operation {
            5 | 103 | 171 => &language.outputs,
            104 | 106 | 172 => &language.whole,
            _ => &language.inputs,
        };
        let entry = entries.get(element).ok_or(Error::Malformed)?;
        let named = Named { entry, row, column };
        let is_float = entry.kind == ComponentKind::Float;
        let is_signed = entry.kind == ComponentKind::Signed;
        if matches!(operation, 5 | 106 | 171 | 172) {
            let value = further.unwrap_or_else(|| builder.integer(0));
            let value = resized(builder, value, Width::W32, is_float, is_signed);
            if let Some(vertex) = last {
                write(builder, &named, vertex, value);
                return Ok(Vec::new());
            }
            let cells = match operation {
                5 => language.output_cells,
                _ => language.whole_cells,
            };
            let first = builder.imul_constant(row, 4);
            let index = builder.iadd_constant(first, 4 * entry.first_row + u32::from(column));
            builder.write_local(cells, index, value);
            return Ok(Vec::new());
        }
        let vertex = match operation {
            4 | 103 | 137 => further.map(|vertex| as_index(builder, vertex, Width::W32)),
            _ => None,
        };
        let is_per_vertex =
            language.stage == Stage::Fragment && language.per_vertex.contains(&(element as u32));
        let vertex = match (vertex, operation) {
            (None, 4) if is_per_vertex => Some(builder.integer(0)),
            _ => vertex,
        };
        let found = read(
            builder,
            &named,
            operation != 103,
            &|slot, component, index| match operation {
                103 => Kind::ReadOutput {
                    slot,
                    component,
                    index,
                    vertex,
                },
                _ => Kind::ReadInput {
                    slot,
                    component,
                    index,
                    vertex,
                    place,
                },
            },
        );
        let width = self.width(call.result)?;
        Ok(alloc::vec![resized(
            builder, found, width, is_float, is_signed
        )])
    }
}
