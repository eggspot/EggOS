//! Takes a fragment's inputs at a named sample from the sample's standard place in the pixel.

use super::rewrite::{Rewriter, rewrite};
use crate::builder::Builder;
use crate::ir::{InputPlace, Kind, Shader, Value, Width};
use alloc::vec::Vec;

/// The standard places of 1, 2, 4, 8 and 16 samples in sixteenths of a pixel from its corner,
/// the same in Vulkan and Direct3D.
pub const SAMPLE_PLACES: [&[[i8; 2]]; 5] = [
    &[[8, 8]],
    &[[12, 12], [4, 4]],
    &[[6, 2], [14, 6], [2, 10], [10, 14]],
    &[
        [9, 5],
        [7, 11],
        [13, 9],
        [5, 3],
        [3, 13],
        [1, 7],
        [11, 15],
        [15, 1],
    ],
    &[
        [9, 9],
        [7, 5],
        [5, 10],
        [12, 7],
        [3, 6],
        [10, 13],
        [13, 11],
        [11, 3],
        [6, 14],
        [8, 1],
        [4, 2],
        [2, 12],
        [0, 8],
        [15, 4],
        [14, 15],
        [1, 0],
    ],
];

struct Placer {
    places: &'static [[i8; 2]],
}

/// Writes [`InputPlace::Sample`] as an offset from the pixel's centre, for `samples` samples.
pub fn place_samples(shader: &mut Shader, samples: u32) {
    let which = samples.max(1).ilog2().min(4) as usize;
    let places = SAMPLE_PLACES[which];
    rewrite(shader, &mut Placer { places });
}

impl Rewriter for Placer {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::ReadInput {
            slot,
            component,
            index,
            vertex,
            place: InputPlace::Sample(sample),
        } = kind
        else {
            return Some(kind);
        };
        let [x, y] = [0, 1].map(|axis| {
            let offsets: Vec<Value> = self
                .places
                .iter()
                .map(|place| {
                    let offset = f64::from(place[axis]) / 16.0 - 0.5;
                    builder.float(offset, Width::W32)
                })
                .collect();
            crate::formulas::choose(builder, &offsets, sample)
        });
        Some(Kind::ReadInput {
            slot,
            component,
            index,
            vertex,
            place: InputPlace::Offset(x, y),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Stage, Varying};

    #[test]
    fn a_sample_is_read_at_its_place() {
        let mut shader = Shader::new(Stage::Fragment);
        shader.inputs.push(Varying::float(0, 1));
        let mut builder = Builder::new(shader);
        let sample = builder.integer(3);
        let kind = Kind::ReadInput {
            slot: 0,
            component: 0,
            index: None,
            vertex: None,
            place: InputPlace::Sample(sample),
        };
        builder.one(kind, Width::W32);
        let mut shader = builder.finish();
        place_samples(&mut shader, 4);
        let constants = shader.constants();
        let mut found = None;
        shader.body.for_each(&mut |operation| {
            if let Kind::ReadInput {
                place: InputPlace::Offset(x, y),
                ..
            } = operation.kind
            {
                found = Some([x, y].map(|value| constants[value.index()]));
            }
        });
        let bits = |value: f32| Some(u64::from(value.to_bits()));
        assert_eq!(found, Some([bits(0.125), bits(0.375)]));
    }

    #[test]
    fn every_sample_count_has_its_places() {
        for (power, places) in SAMPLE_PLACES.iter().enumerate() {
            assert_eq!(places.len(), 1 << power);
        }
    }
}
