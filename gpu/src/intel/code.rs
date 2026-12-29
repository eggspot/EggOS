//! What a compiled shader needs besides its code, as bytes for the cache on disk.

use crate::stored::{PROMISES, Reader, flags};
use alloc::vec::Vec;
use eggos_shader_compiler::intel::{
    Compiled, ComputeFacts, FragmentFacts, Passed, StageFacts, UserData, VertexFacts,
};

fn user_words(data: UserData) -> [u32; 2] {
    match data {
        UserData::Table(number) => [0, number.into()],
        UserData::PushConstants => [1, 0],
        UserData::PushConstant(place) => [2, place],
        UserData::Constants => [3, 0],
        UserData::BaseVertex => [4, 0],
        UserData::BaseInstance => [5, 0],
        UserData::DrawIndex => [6, 0],
        UserData::ViewIndex => [7, 0],
        UserData::WorkgroupCount(axis) => [8, axis.into()],
    }
}

fn user_data(kind: u32, detail: u32) -> Option<UserData> {
    Some(match kind {
        0 => UserData::Table(detail as u8),
        1 => UserData::PushConstants,
        2 => UserData::PushConstant(detail),
        3 => UserData::Constants,
        4 => UserData::BaseVertex,
        5 => UserData::BaseInstance,
        6 => UserData::DrawIndex,
        7 => UserData::ViewIndex,
        8 => UserData::WorkgroupCount(detail as u8),
        _ => return None,
    })
}

/// The bytes that [`load`] makes the same of again.
pub(super) fn store(compiled: &Compiled) -> Vec<u8> {
    let mut words = alloc::vec![
        compiled.first_constant,
        compiled.lanes.into(),
        compiled.first_words.into(),
        compiled.scratch_bytes,
        compiled.shared_bytes,
    ];
    match &compiled.stage {
        StageFacts::Compute(own) => {
            words.push(0);
            words.extend(own.workgroup);
            words.push(flags(&[
                own.is_in_memory,
                own.has_thread_number,
                own.has_barrier,
            ]));
        }
        StageFacts::Vertex(own) => {
            words.extend([
                1,
                own.clip_distances.into(),
                own.cull_distances.into(),
                own.first_passed.into(),
                own.slots.into(),
                flags(&[
                    own.is_pulled,
                    own.has_vertex_number,
                    own.has_instance_number,
                    own.has_point_size,
                    own.has_layer,
                    own.has_viewport,
                    own.has_shading_rate,
                ]),
                own.components.len() as u32,
            ]);
            words.extend(own.components.iter().copied().map(u32::from));
        }
        StageFacts::Fragment(own) => {
            let promise = PROMISES.iter().position(|one| *one == own.depth);
            words.extend([
                2,
                own.ways.into(),
                own.first_inputs.into(),
                promise.unwrap_or(0) as u32,
                flags(&[
                    own.starts_with_depth,
                    own.starts_with_w,
                    own.starts_with_coverage,
                    own.has_vertex_values,
                    own.has_depth,
                    own.has_stencil,
                    own.has_sample_mask,
                    own.has_second_colour,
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

/// The shader that `bytes` hold, if they are whole.
pub(super) fn load(bytes: &[u8]) -> Option<Compiled> {
    let mut reader = Reader::of(bytes);
    let first_constant = reader.word()?;
    let lanes = reader.word()? as u8;
    let first_words = reader.word()? as u16;
    let scratch_bytes = reader.word()?;
    let shared_bytes = reader.word()?;
    let stage = match reader.word()? {
        0 => {
            let workgroup = [reader.word()?, reader.word()?, reader.word()?];
            let own = reader.word()?;
            StageFacts::Compute(ComputeFacts {
                workgroup,
                is_in_memory: own & 1 != 0,
                has_thread_number: own >> 1 & 1 != 0,
                has_barrier: own >> 2 & 1 != 0,
            })
        }
        1 => {
            let clip_distances = reader.word()? as u8;
            let cull_distances = reader.word()? as u8;
            let first_passed = reader.word()? as u8;
            let slots = reader.word()? as u8;
            let own = reader.word()?;
            let has = |place: u32| own >> place & 1 != 0;
            let components = reader.many()?;
            StageFacts::Vertex(VertexFacts {
                components: components.into_iter().map(|own| own as u8).collect(),
                is_pulled: has(0),
                has_vertex_number: has(1),
                has_instance_number: has(2),
                clip_distances,
                cull_distances,
                has_point_size: has(3),
                has_layer: has(4),
                has_viewport: has(5),
                has_shading_rate: has(6),
                first_passed,
                slots,
            })
        }
        2 => {
            let ways = reader.word()? as u8;
            let first_inputs = reader.word()? as u16;
            let depth = *PROMISES.get(reader.word()? as usize)?;
            let own = reader.word()?;
            let has = |place: u32| own >> place & 1 != 0;
            let passed = reader.many()?;
            StageFacts::Fragment(FragmentFacts {
                ways,
                starts_with_depth: has(0),
                starts_with_w: has(1),
                starts_with_coverage: has(2),
                passed: passed
                    .into_iter()
                    .map(|word| Passed {
                        slot: word as u16,
                        is_flat: word >> 16 != 0,
                    })
                    .collect(),
                has_vertex_values: has(3),
                first_inputs,
                has_depth: has(4),
                has_stencil: has(5),
                has_sample_mask: has(6),
                has_second_colour: has(7),
                gives_up: has(8),
                has_effects: has(9),
                early_tests: has(10),
                depth,
                is_by_sample: has(11),
                is_ordered: has(12),
            })
        }
        _ => return None,
    };
    const MOST_USER_WORDS: u32 = 128;
    let count = reader.word()?;
    let user_data: Option<Vec<UserData>> = (0..count.min(MOST_USER_WORDS))
        .map(|_| user_data(reader.word()?, reader.word()?))
        .collect();
    let code = reader.many()?;
    reader.is_at_end().then_some(Compiled {
        code,
        first_constant,
        lanes,
        first_words,
        scratch_bytes,
        shared_bytes,
        user_data: user_data?,
        stage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eggos_shader_compiler::ir::DepthPromise;

    fn shader(stage: StageFacts) -> Compiled {
        Compiled {
            code: alloc::vec![1, 2, 3, 4],
            first_constant: 4,
            lanes: 16,
            first_words: 2,
            scratch_bytes: 1024,
            shared_bytes: 0,
            user_data: alloc::vec![
                UserData::Table(3),
                UserData::PushConstant(7),
                UserData::WorkgroupCount(2),
                UserData::Constants,
            ],
            stage,
        }
    }

    #[test]
    fn shaders_come_back_as_they_were() {
        let fragment = StageFacts::Fragment(FragmentFacts {
            ways: 0b1001,
            starts_with_depth: true,
            starts_with_w: false,
            starts_with_coverage: true,
            passed: alloc::vec![Passed {
                slot: 5,
                is_flat: true
            }],
            has_vertex_values: false,
            first_inputs: 9,
            has_depth: true,
            has_stencil: false,
            has_sample_mask: true,
            has_second_colour: false,
            gives_up: true,
            has_effects: false,
            early_tests: true,
            depth: DepthPromise::Less,
            is_by_sample: false,
            is_ordered: true,
        });
        let vertex = StageFacts::Vertex(VertexFacts {
            components: alloc::vec![0b1111, 0b11],
            is_pulled: false,
            has_vertex_number: true,
            has_instance_number: false,
            clip_distances: 3,
            cull_distances: 1,
            has_point_size: true,
            has_layer: false,
            has_viewport: true,
            has_shading_rate: false,
            first_passed: 4,
            slots: 6,
        });
        let compute = StageFacts::Compute(ComputeFacts {
            workgroup: [8, 4, 1],
            is_in_memory: true,
            has_thread_number: false,
            has_barrier: true,
        });
        for stage in [fragment, vertex, compute] {
            let own = shader(stage);
            let bytes = store(&own);
            assert_eq!(load(&bytes), Some(own));
            assert_eq!(load(&bytes[..bytes.len() - 1]), None);
        }
        assert_eq!(load(&[]), None);
    }
}
