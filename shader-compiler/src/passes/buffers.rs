//! Writes every access to a buffer resource as a read of its descriptor and a checked access to
//! the GPU's own addresses, so no back end needs buffer descriptors of its own.
//!
//! A buffer's descriptor is [`BUFFER_DESCRIPTOR_BYTES`] bytes: its address in 64 bits, its size
//! in bytes and the bytes from one of its records to the next.

use super::layout::far_address;
use super::rewrite::{Rewriter, rewrite};
use crate::builder::Builder;
use crate::ir::{Access, Alu, Few, Kind, Resource, Shader, Space, Value, Width};
use alloc::vec::Vec;

/// The size of a buffer's entry in a descriptor table.
pub const BUFFER_DESCRIPTOR_BYTES: u32 = 16;

const SIZE_AT: u32 = 8;

/// What an access past a buffer's end does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Bounds {
    /// The program promises there is none.
    Unchecked,
    /// A read gives zeros and a write nothing when any part is past the end.
    Whole,
    /// Each value read or written is checked on its own, as Direct3D asks.
    #[default]
    EachValue,
}

/// Writes the buffer accesses of `shader`, whose bindings are laid out, as accesses to
/// addresses.
pub fn lower_buffers(shader: &mut Shader, bounds: Bounds) {
    rewrite(shader, &mut Lowering { bounds });
}

struct Lowering {
    bounds: Bounds,
}

struct Buffer {
    base: Value,
    size: Value,
}

fn table_read(builder: &mut Builder, table: u8, address: Value, width: Width) -> Value {
    builder.one(
        Kind::Read {
            space: Space::Table(table),
            address,
            alignment: 4,
            access: Access {
                constant: true,
                ..Access::default()
            },
        },
        width,
    )
}

fn descriptor(builder: &mut Builder, resource: &Resource) -> Option<Buffer> {
    let Resource::Table { table, offset, .. } = *resource else {
        return None;
    };
    let base = table_read(builder, table, offset, Width::W64);
    let size_at = builder.iadd_constant(offset, SIZE_AT);
    let size = table_read(builder, table, size_at, Width::W32);
    Some(Buffer { base, size })
}

impl Buffer {
    /// Whether the `bytes` bytes at `offset` are inside.
    fn holds(&self, builder: &mut Builder, offset: Value, bytes: u32) -> Value {
        let last = builder.integer(bytes - 1);
        let rest = builder.alu(Alu::ISub, &[self.size, last]);
        let is_before = builder.alu(Alu::ULess, &[offset, rest]);
        let is_long_enough = builder.alu(Alu::ULess, &[last, self.size]);
        builder.alu(Alu::And, &[is_before, is_long_enough])
    }
}

/// One value of an access: where it is and how it is reached.
#[derive(Clone, Copy)]
struct Part {
    offset: Value,
    alignment: u32,
    access: Access,
}

impl Lowering {
    fn read(
        &self,
        builder: &mut Builder,
        buffer: &Buffer,
        part: Part,
        widths: &[Width],
    ) -> Vec<Value> {
        let bytes = widths.iter().map(|width| width.bytes()).sum();
        let straight = |builder: &mut Builder| -> Vec<Value> {
            let address = far_address(builder, buffer.base, part.offset);
            let kind = Kind::Read {
                space: Space::Global,
                address,
                alignment: part.alignment,
                access: part.access,
            };
            builder
                .define(kind, widths.iter().copied())
                .iter()
                .collect()
        };
        if self.bounds == Bounds::Unchecked {
            return straight(builder);
        }
        let is_inside = buffer.holds(builder, part.offset, bytes);
        builder.begin_if(is_inside);
        let values = straight(builder);
        builder.effect(Kind::Yield(values));
        builder.begin_else();
        let outside = match widths {
            [_, _, ..] if self.bounds == Bounds::EachValue => {
                let mut values = Vec::with_capacity(widths.len());
                let mut at = 0;
                for &width in widths {
                    let one = Part {
                        offset: builder.iadd_constant(part.offset, at),
                        alignment: part.alignment.min(width.bytes()),
                        access: part.access,
                    };
                    values.extend(self.read(builder, buffer, one, &[width]));
                    at += width.bytes();
                }
                values
            }
            _ => widths
                .iter()
                .map(|&width| builder.constant(0, width))
                .collect(),
        };
        builder.effect(Kind::Yield(outside));
        builder.end_with(widths.iter().copied()).iter().collect()
    }

    fn write(&self, builder: &mut Builder, buffer: &Buffer, part: Part, values: &[Value]) {
        let bytes = values
            .iter()
            .map(|&value| builder.width(value).bytes())
            .sum();
        let straight = |builder: &mut Builder| {
            let address = far_address(builder, buffer.base, part.offset);
            builder.effect(Kind::Write {
                space: Space::Global,
                address,
                values: Few::new(values),
                alignment: part.alignment,
                access: part.access,
            });
        };
        if self.bounds == Bounds::Unchecked {
            straight(builder);
            return;
        }
        let is_inside = buffer.holds(builder, part.offset, bytes);
        builder.begin_if(is_inside);
        straight(builder);
        if values.len() > 1 && self.bounds == Bounds::EachValue {
            builder.begin_else();
            let mut at = 0;
            for &value in values {
                let width = builder.width(value);
                let one = Part {
                    offset: builder.iadd_constant(part.offset, at),
                    alignment: part.alignment.min(width.bytes()),
                    access: part.access,
                };
                self.write(builder, buffer, one, &[value]);
                at += width.bytes();
            }
        }
        builder.end();
    }

    fn atomic(&self, builder: &mut Builder, kind: &Kind, widths: &[Width]) -> Option<Vec<Value>> {
        let Kind::Atomic {
            space: Space::Buffer(resource),
            operation,
            address,
            value,
            compare,
        } = kind
        else {
            return None;
        };
        let buffer = descriptor(builder, resource)?;
        let straight = |builder: &mut Builder| -> Vec<Value> {
            let kind = Kind::Atomic {
                space: Space::Global,
                operation: *operation,
                address: far_address(builder, buffer.base, *address),
                value: *value,
                compare: *compare,
            };
            builder
                .define(kind, widths.iter().copied())
                .iter()
                .collect()
        };
        if self.bounds == Bounds::Unchecked {
            return Some(straight(builder));
        }
        let bytes = builder.width(*value).bytes();
        let is_inside = buffer.holds(builder, *address, bytes);
        builder.begin_if(is_inside);
        let values = straight(builder);
        builder.effect(Kind::Yield(values));
        builder.begin_else();
        let zeros = widths
            .iter()
            .map(|&width| builder.constant(0, width))
            .collect();
        builder.effect(Kind::Yield(zeros));
        Some(builder.end_with(widths.iter().copied()).iter().collect())
    }
}

impl Rewriter for Lowering {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        if let Kind::Write {
            space: Space::Buffer(resource),
            address,
            values,
            alignment,
            access,
        } = &kind
            && let Some(buffer) = descriptor(builder, resource)
        {
            let part = Part {
                offset: *address,
                alignment: *alignment,
                access: *access,
            };
            self.write(builder, &buffer, part, values.as_slice());
            return None;
        }
        Some(kind)
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        match kind {
            Kind::Read {
                space: Space::Buffer(resource),
                address,
                alignment,
                access,
            } => {
                let buffer = descriptor(builder, resource)?;
                let part = Part {
                    offset: *address,
                    alignment: *alignment,
                    access: *access,
                };
                Some(self.read(builder, &buffer, part, widths))
            }
            Kind::BufferSize(resource) => {
                descriptor(builder, resource).map(|buffer| alloc::vec![buffer.size])
            }
            Kind::Atomic { .. } => self.atomic(builder, kind, widths),
            _ => None,
        }
    }
}
