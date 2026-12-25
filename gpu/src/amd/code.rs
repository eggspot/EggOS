//! What a compiled shader needs besides its code, as bytes for the cache on disk.

use alloc::vec::Vec;
use eggos_shader_compiler::amd::{
    Compiled, ComputeFacts, FragmentFacts, Passed, StageFacts, UserData, VertexFacts,
};
use eggos_shader_compiler::ir::DepthPromise;

const USER_KINDS: [UserData; 11] = [
    UserData::Table(0),
    UserData::PushConstants,
    UserData::PushConstant(0),
    UserData::Attributes,
    UserData::BaseVertex,
    UserData::BaseInstance,
    UserData::DrawIndex,
    UserData::ViewIndex,
    UserData::WorkgroupCount(0),
    UserData::ScratchLow,
    UserData::ScratchHigh,
];
const ATTRIBUTE_RING: u32 = 11;

fn user_words(data: UserData) -> [u32; 2] {
    let detail = match data {
        UserData::Table(number) | UserData::WorkgroupCount(number) => number.into(),
        UserData::PushConstant(number) => number,
        _ => 0,
    };
    let own = core::mem::discriminant(&data);
    let kind = USER_KINDS
        .iter()
        .position(|kind| core::mem::discriminant(kind) == own)
        .map_or(ATTRIBUTE_RING, |kind| kind as u32);
    [kind, detail]
}

fn user_data(kind: u32, detail: u32) -> UserData {
    match USER_KINDS.get(kind as usize) {
        Some(UserData::Table(_)) => UserData::Table(detail as u8),
        Some(UserData::PushConstant(_)) => UserData::PushConstant(detail),
        Some(UserData::WorkgroupCount(_)) => UserData::WorkgroupCount(detail as u8),
        Some(other) => *other,
        None => UserData::AttributeRing,
    }
}

const PROMISES: [DepthPromise; 4] = [
    DepthPromise::Any,
    DepthPromise::Greater,
    DepthPromise::Less,
    DepthPromise::Unchanged,
];

fn flags(all: &[bool]) -> u32 {
    all.iter().enumerate().fold(0, |mask, (place, &is_set)| {
        mask | u32::from(is_set) << place
    })
}

/// The bytes that [`load`] makes the same of again.
pub(super) fn store(compiled: &Compiled) -> Vec<u8> {
    let mut words = alloc::vec![
        compiled.run_words,
        compiled.scalars.into(),
        compiled.vectors.into(),
        compiled.scratch_bytes,
        compiled.shared_bytes,
        compiled.float_mode.into(),
    ];
    match &compiled.stage {
        StageFacts::Compute(own) => {
            words.push(0);
            words.extend(own.workgroup);
            let [x, y, z] = own.workgroup_place;
            words.push(flags(&[x, y, z, own.has_subgroup]));
        }
        StageFacts::Vertex(own) => {
            words.extend([
                1,
                own.positions.into(),
                own.clip_distances.into(),
                own.cull_distances.into(),
                flags(&[
                    own.has_point_size,
                    own.has_layer,
                    own.has_viewport,
                    own.has_shading_rate,
                    own.has_primitive_number,
                ]),
            ]);
        }
        StageFacts::Fragment(own) => {
            let promise = PROMISES.iter().position(|one| *one == own.depth);
            words.extend([
                2,
                own.inputs,
                promise.unwrap_or(0) as u32,
                flags(&[
                    own.has_depth,
                    own.has_stencil,
                    own.has_sample_mask,
                    own.gives_up,
                    own.has_effects,
                    own.early_tests,
                    own.is_by_sample,
                    own.is_ordered,
                ]),
                own.passed.len() as u32,
            ]);
            let passed = own.passed.iter();
            words.extend(passed.map(|one| u32::from(one.slot) | u32::from(one.is_flat) << 16));
        }
    }
    words.push(compiled.user_data.len() as u32);
    words.extend(compiled.user_data.iter().flat_map(|data| user_words(*data)));
    words.push(compiled.code.len() as u32);
    words.extend(&compiled.code);
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

struct Reader<'a> {
    left: &'a [u8],
}

impl Reader<'_> {
    fn word(&mut self) -> Option<u32> {
        let (first, left) = self.left.split_first_chunk::<4>()?;
        self.left = left;
        Some(u32::from_le_bytes(*first))
    }

    fn many(&mut self) -> Option<Vec<u32>> {
        let count = self.word()? as usize;
        if count > self.left.len() / 4 {
            return None;
        }
        (0..count).map(|_| self.word()).collect()
    }
}

/// The shader that `bytes` hold, if they are whole.
pub(super) fn load(bytes: &[u8]) -> Option<Compiled> {
    let mut reader = Reader { left: bytes };
    let mut next = || reader.word();
    let run_words = next()?;
    let scalars = next()? as u16;
    let vectors = next()? as u16;
    let scratch_bytes = next()?;
    let shared_bytes = next()?;
    let float_mode = next()? as u8;
    let stage = match next()? {
        0 => {
            let workgroup = [next()?, next()?, next()?];
            let own = next()?;
            StageFacts::Compute(ComputeFacts {
                workgroup,
                workgroup_place: [0, 1, 2].map(|axis| own >> axis & 1 != 0),
                has_subgroup: own >> 3 & 1 != 0,
            })
        }
        1 => {
            let [positions, clip_distances, cull_distances] =
                [next()? as u8, next()? as u8, next()? as u8];
            let own = next()?;
            let has = |place: u32| own >> place & 1 != 0;
            StageFacts::Vertex(VertexFacts {
                positions,
                clip_distances,
                cull_distances,
                has_point_size: has(0),
                has_layer: has(1),
                has_viewport: has(2),
                has_shading_rate: has(3),
                has_primitive_number: has(4),
            })
        }
        _ => {
            let inputs = next()?;
            let depth = *PROMISES.get(next()? as usize)?;
            let own = next()?;
            let has = |place: u32| own >> place & 1 != 0;
            let passed = reader.many()?;
            StageFacts::Fragment(FragmentFacts {
                inputs,
                passed: passed
                    .into_iter()
                    .map(|word| Passed {
                        slot: word as u16,
                        is_flat: word >> 16 != 0,
                    })
                    .collect(),
                has_depth: has(0),
                has_stencil: has(1),
                has_sample_mask: has(2),
                gives_up: has(3),
                has_effects: has(4),
                early_tests: has(5),
                depth,
                is_by_sample: has(6),
                is_ordered: has(7),
            })
        }
    };
    let count = reader.word()?;
    let data: Option<Vec<UserData>> = (0..count.min(32))
        .map(|_| Some(user_data(reader.word()?, reader.word()?)))
        .collect();
    let code = reader.many()?;
    reader.left.is_empty().then_some(Compiled {
        code,
        run_words,
        scalars,
        vectors,
        scratch_bytes,
        shared_bytes,
        float_mode,
        user_data: data?,
        stage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shader_comes_back_as_it_was() {
        let fragment = Compiled {
            code: alloc::vec![1, 2, 3],
            run_words: 2,
            scalars: 20,
            vectors: 9,
            scratch_bytes: 16,
            shared_bytes: 0,
            float_mode: 0xC0,
            user_data: alloc::vec![
                UserData::Table(3),
                UserData::PushConstant(7),
                UserData::AttributeRing,
                UserData::ScratchHigh
            ],
            stage: StageFacts::Fragment(FragmentFacts {
                inputs: 0x102,
                passed: alloc::vec![Passed {
                    slot: 5,
                    is_flat: true
                }],
                has_depth: true,
                has_stencil: false,
                has_sample_mask: true,
                gives_up: false,
                has_effects: true,
                early_tests: false,
                depth: DepthPromise::Less,
                is_by_sample: true,
                is_ordered: false,
            }),
        };
        let bytes = store(&fragment);
        assert_eq!(load(&bytes), Some(fragment));
        assert_eq!(load(&bytes[..bytes.len() - 1]), None);
        assert_eq!(load(&[]), None);
    }
}
