//! Ray queries as ordinary code: each step of a query walks through the structure where it is
//! asked for.

use super::walk::{self, REPORTED, Ray, Walk, hit};
use crate::builder::Builder;
use crate::ir::{
    Access, HitProperty, Kind, Local, RayQuery, Resource, Shader, Space, Value, Width,
};
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::vec::Vec;

struct Queries([Local; 2]);

/// Writes the ray queries of `shader` with memory and arithmetic only. Its resources have their
/// places: [`crate::passes::layout`] went before. The descriptor of a structure is its address, 64
/// bits.
pub fn lower_ray_queries(shader: &mut Shader) {
    if shader.ray_queries == 0 {
        return;
    }
    let count = core::mem::take(&mut shader.ray_queries);
    let mut wrapper = core::mem::replace(shader, Shader::new(shader.stage));
    let body = core::mem::take(&mut wrapper.body);
    let mut builder = Builder::new(wrapper);
    let mut queries = Queries(walk::locals(&mut builder, count));
    let mut taken = builder.finish();
    taken.body = body;
    rewrite(&mut taken, &mut queries);
    *shader = taken;
}

/// The address of the structure that `resource` names; zero is one without anything in it.
pub(super) fn structure_address(builder: &mut Builder, resource: &Resource) -> Value {
    match *resource {
        Resource::At(address) => address,
        Resource::Table { table, offset, .. } => {
            let read = Kind::Read {
                space: Space::Table(table),
                address: offset,
                alignment: 8,
                access: Access {
                    constant: true,
                    ..Access::default()
                },
            };
            builder.one(read, Width::W64)
        }
        Resource::Binding { .. } => builder.constant(0, Width::W64),
    }
}

/// Component `component` of `property` of the candidate or the closest hit, a word.
fn read_property(
    builder: &mut Builder,
    (walk, is_committed): (Walk, bool),
    property: HitProperty,
    component: u8,
) -> Value {
    let known = walk.known(builder, is_committed);
    if let Some(value) = known.property(builder, property, component) {
        return value;
    }
    let place = match property {
        HitProperty::Kind => hit::KIND,
        HitProperty::Barycentrics => hit::BARYCENTRICS + u32::from(component),
        HitProperty::FrontFace => hit::IS_FRONT,
        HitProperty::CandidateOpaque => hit::IS_OPAQUE,
        _ if is_committed => return known.ray[7],
        _ => hit::DISTANCE,
    };
    walk.hit(builder, is_committed, place)
}

impl Rewriter for Queries {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::RayQuery(query) = &kind else {
            return Some(kind);
        };
        match **query {
            RayQuery::Start {
                query,
                ref structure,
                flags,
                mask,
                ref ray,
            } => {
                let ray = Ray {
                    structure: structure_address(builder, structure),
                    flags,
                    mask,
                    numbers: **ray,
                };
                Walk::of(self.0, query).start(builder, &ray);
            }
            RayQuery::ConfirmTriangle { query } => {
                Walk::of(self.0, query).commit_triangle(builder);
            }
            RayQuery::GenerateIntersection { query, distance } => {
                Walk::of(self.0, query).commit(builder, REPORTED, distance);
            }
            RayQuery::Terminate { query } => Walk::of(self.0, query).terminate(builder),
            RayQuery::Proceed { .. } | RayQuery::Property { .. } => {}
        }
        None
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let Kind::RayQuery(query) = kind else {
            return None;
        };
        match **query {
            RayQuery::Proceed { query } => {
                let walk = Walk::of(self.0, query);
                Some(alloc::vec![walk.proceed(builder)])
            }
            RayQuery::Property {
                query,
                committed,
                property,
            } => {
                let walk = Walk::of(self.0, query);
                let values = (0..).zip(widths).map(|(component, &width)| {
                    let word = read_property(builder, (walk, committed), property, component);
                    match width {
                        Width::Bool => builder.is_nonzero(word),
                        _ => word,
                    }
                });
                Some(values.collect())
            }
            _ => None,
        }
    }
}
