//! Turns the bindings a program names into places in the descriptor tables and the push
//! constants a command binds: Vulkan's sets, Direct3D's registers under a root signature and
//! OpenGL's units all end here.

use crate::builder::Builder;
use crate::ir::{BindingClass, Kind, Region, Resource, Shader, Space, Value, Width};
use crate::passes::rewrite::Rewriter;

/// Where a binding is found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// In a bound table: a byte offset, and the bytes from one array element to the next. A
    /// root constant can add a byte offset that is only known with the command.
    Table {
        table: u8,
        offset: u32,
        stride: u32,
        /// The byte offset in the push constants of what is added.
        base: Option<u32>,
    },
    /// The buffer's bytes are push constants, from this byte offset on.
    PushConstants { offset: u32 },
    /// The push constants at this byte offset hold the buffer's 64-bit address; nothing checks
    /// its bounds.
    Address { offset: u32 },
}

/// A binding the layout has no place for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownBinding {
    pub class: BindingClass,
    pub set: u32,
    pub binding: u32,
}

/// Gives every binding of `shader` the place `find` names for its class, set and binding.
///
/// # Errors
/// The first binding `find` has no place for, or an image or sampler it puts anywhere but in a
/// table; the shader is not usable then.
pub fn layout(
    shader: &mut Shader,
    find: &dyn Fn(BindingClass, u32, u32) -> Option<Placement>,
) -> Result<(), UnknownBinding> {
    let mut placer = Placer {
        find,
        missing: None,
    };
    super::rewrite::rewrite(shader, &mut placer);
    placer.missing.map_or(Ok(()), Err)
}

struct Placer<'a> {
    find: &'a dyn Fn(BindingClass, u32, u32) -> Option<Placement>,
    missing: Option<UnknownBinding>,
}

impl Placer<'_> {
    fn placement(&mut self, resource: Resource) -> Option<Placement> {
        let Resource::Binding {
            class,
            set,
            binding,
            ..
        } = resource
        else {
            return None;
        };
        let found = (self.find)(class, set, binding);
        if found.is_none() {
            self.miss(resource);
        }
        found
    }

    fn miss(&mut self, resource: Resource) {
        if let Resource::Binding {
            class,
            set,
            binding,
            ..
        } = resource
        {
            self.missing.get_or_insert(UnknownBinding {
                class,
                set,
                binding,
            });
        }
    }

    fn in_table(&mut self, builder: &mut Builder, resource: &mut Resource) {
        let Resource::Binding {
            class,
            index,
            divergent,
            ..
        } = *resource
        else {
            return;
        };
        match self.placement(*resource) {
            Some(Placement::Table {
                table,
                offset,
                stride,
                base,
            }) => {
                let mut place = match index {
                    Some(index) => {
                        let bytes = builder.imul_constant(index, stride);
                        builder.iadd_constant(bytes, offset)
                    }
                    None => builder.integer(offset),
                };
                if let Some(base) = base {
                    let base = push_constant(builder, base, Width::W32);
                    place = builder.iadd(place, base);
                }
                *resource = Resource::Table {
                    class,
                    table,
                    offset: place,
                    divergent,
                };
            }
            Some(_) => self.miss(*resource),
            None => {}
        }
    }

    fn memory(&mut self, builder: &mut Builder, space: &mut Space, address: &mut Value) {
        let Space::Buffer(resource) = space else {
            return;
        };
        if !matches!(resource, Resource::Binding { .. }) {
            return;
        }
        match self.placement(*resource) {
            Some(Placement::PushConstants { offset }) => {
                *address = builder.iadd_constant(*address, offset);
                *space = Space::PushConstant;
            }
            Some(Placement::Address { offset }) => {
                let base = push_constant(builder, offset, Width::W64);
                *address = far_address(builder, base, *address);
                *space = Space::Global;
            }
            Some(Placement::Table { .. }) => self.in_table(builder, resource),
            None => {}
        }
    }
}

/// The push constant at `offset`.
fn push_constant(builder: &mut Builder, offset: u32, width: Width) -> Value {
    let address = builder.integer(offset);
    builder.one(
        Kind::Read {
            space: Space::PushConstant,
            address,
            alignment: 4,
            access: crate::ir::Access::default(),
        },
        width,
    )
}

/// `base` and the 32-bit `offset` after it.
pub(super) fn far_address(builder: &mut Builder, base: Value, offset: Value) -> Value {
    let offset = builder.alu_to(crate::ir::Alu::UToU, &[offset], Width::W64);
    builder.iadd(base, offset)
}

impl Rewriter for Placer<'_> {
    fn rewrite(&mut self, builder: &mut Builder, mut kind: Kind) -> Option<Kind> {
        match &mut kind {
            Kind::Read { space, address, .. }
            | Kind::Write { space, address, .. }
            | Kind::Atomic { space, address, .. } => self.memory(builder, space, address),
            Kind::BufferSize(resource) => self.in_table(builder, resource),
            Kind::Sample(sample) => {
                self.in_table(builder, &mut sample.image);
                if let Some(sampler) = &mut sample.sampler {
                    self.in_table(builder, sampler);
                }
            }
            Kind::ReadImage(access)
            | Kind::WriteImage(access, _)
            | Kind::AtomicImage { image: access, .. } => {
                self.in_table(builder, &mut access.image);
            }
            Kind::QueryImage { image, .. } => self.in_table(builder, image),
            Kind::RayQuery(query) => {
                if let crate::ir::RayQuery::Start { structure, .. } = &mut **query {
                    self.in_table(builder, structure);
                }
            }
            Kind::TraceRay(trace) => self.in_table(builder, &mut trace.structure),
            _ => {}
        }
        Some(kind)
    }
}

/// The bindings `region` uses, each once, in order.
pub fn bindings_of(region: &Region) -> alloc::vec::Vec<(BindingClass, u32, u32)> {
    let mut found = alloc::vec::Vec::new();
    region.for_each(&mut |operation| {
        operation.kind.resources(&mut |resource| {
            if let Resource::Binding {
                class,
                set,
                binding,
                ..
            } = *resource
            {
                found.push((class, set, binding));
            }
        });
    });
    found.sort_unstable();
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::check;
    use crate::evaluate::{read_word, write_word};
    use crate::ir::Stage;

    #[test]
    fn a_binding_nobody_placed_is_named() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let word = read_word(&mut builder, 0);
        write_word(&mut builder, 0, word);
        let mut shader = builder.finish();
        let bindings = bindings_of(&shader.body);
        assert_eq!(bindings.len(), 2);
        let (class, set, binding) = bindings[1];
        let result = layout(&mut shader, &|_, _, wanted| {
            (wanted != binding).then_some(Placement::Address { offset: 8 })
        });
        assert_eq!(
            result,
            Err(UnknownBinding {
                class,
                set,
                binding
            })
        );
    }

    #[test]
    fn a_table_place_counts_the_array_index_and_the_root_s_offset() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let index = read_word(&mut builder, 0);
        let resource = Resource::Binding {
            class: BindingClass::Uniform,
            set: 3,
            binding: 7,
            index: Some(index),
            divergent: true,
        };
        let size = builder.one(Kind::BufferSize(resource), Width::W32);
        write_word(&mut builder, 0, size);
        let mut shader = builder.finish();
        layout(&mut shader, &|class, set, _| match (class, set) {
            (BindingClass::Uniform, 3) => Some(Placement::Table {
                table: 2,
                offset: 48,
                stride: 16,
                base: Some(4),
            }),
            _ => Some(Placement::PushConstants { offset: 0 }),
        })
        .unwrap();
        assert_eq!(check(&shader), Ok(()));
        let mut tables = 0;
        shader.body.for_each(&mut |operation| {
            if let Kind::BufferSize(resource) = &operation.kind {
                assert!(matches!(
                    resource,
                    Resource::Table {
                        table: 2,
                        divergent: true,
                        ..
                    }
                ));
                tables += 1;
            }
        });
        assert_eq!(tables, 1);
    }
}
