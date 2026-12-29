//! What a compiled shader needs besides its code, as bytes for the cache on disk.

use crate::stored::{PROMISES, Reader, flags};
use alloc::vec::Vec;
use eggos_shader_compiler::nvidia::{
    Compiled, ComputeFacts, FragmentFacts, StageFacts, UserData, VertexFacts,
};

const HEADER_WORDS: usize = 32;

fn user_words(data: UserData) -> [u32; 2] {
    match data {
        UserData::Table { table, is_high } => [u32::from(is_high), table.into()],
        UserData::Constants { is_high } => [2 + u32::from(is_high), 0],
        UserData::BaseVertex => [4, 0],
        UserData::BaseInstance => [5, 0],
        UserData::DrawIndex => [6, 0],
        UserData::ViewIndex => [7, 0],
        UserData::WorkgroupCount(axis) => [8, axis.into()],
    }
}

fn user_data(kind: u32, detail: u32) -> Option<UserData> {
    Some(match kind {
        0 | 1 => UserData::Table {
            table: detail as u8,
            is_high: kind == 1,
        },
        2 | 3 => UserData::Constants { is_high: kind == 3 },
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
        compiled.registers.into(),
        compiled.barriers.into(),
        compiled.scratch_bytes,
        compiled.shared_bytes,
    ];
    match compiled.stage {
        StageFacts::Compute(own) => {
            words.push(0);
            words.extend(own.workgroup);
            words.push(own.has_barrier.into());
        }
        StageFacts::Vertex(own) => words.extend([
            1,
            own.clip_distances.into(),
            own.cull_distances.into(),
            flags(&[
                own.has_point_size,
                own.has_layer,
                own.has_viewport,
                own.has_shading_rate,
            ]),
        ]),
        StageFacts::Fragment(own) => {
            let promise = PROMISES.iter().position(|one| *one == own.depth);
            words.extend([
                2,
                own.colours,
                promise.unwrap_or(0) as u32,
                flags(&[
                    own.has_depth,
                    own.has_sample_mask,
                    own.gives_up,
                    own.has_effects,
                    own.reads_coverage,
                    own.early_tests,
                    own.is_by_sample,
                ]),
            ]);
        }
    }
    words.push(compiled.user_data.len() as u32);
    words.extend(compiled.user_data.iter().flat_map(|data| user_words(*data)));
    let header = compiled.header.as_ref().map_or(&[][..], |own| &own[..]);
    for part in [header, &compiled.code] {
        words.push(part.len() as u32);
        words.extend(part);
    }
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// The shader that `bytes` hold, if they are whole.
pub(super) fn load(bytes: &[u8]) -> Option<Compiled> {
    const MOST_USER_WORDS: u32 = 128;
    let mut reader = Reader::of(bytes);
    let first_constant = reader.word()?;
    let registers = reader.word()? as u16;
    let barriers = reader.word()? as u8;
    let scratch_bytes = reader.word()?;
    let shared_bytes = reader.word()?;
    let stage = match reader.word()? {
        0 => StageFacts::Compute(ComputeFacts {
            workgroup: [reader.word()?, reader.word()?, reader.word()?],
            has_barrier: reader.word()? != 0,
        }),
        1 => {
            let clip_distances = reader.word()? as u8;
            let cull_distances = reader.word()? as u8;
            let own = reader.word()?;
            let has = |place: u32| own >> place & 1 != 0;
            StageFacts::Vertex(VertexFacts {
                clip_distances,
                cull_distances,
                has_point_size: has(0),
                has_layer: has(1),
                has_viewport: has(2),
                has_shading_rate: has(3),
            })
        }
        2 => {
            let colours = reader.word()?;
            let depth = *PROMISES.get(reader.word()? as usize)?;
            let own = reader.word()?;
            let has = |place: u32| own >> place & 1 != 0;
            StageFacts::Fragment(FragmentFacts {
                colours,
                has_depth: has(0),
                has_sample_mask: has(1),
                gives_up: has(2),
                has_effects: has(3),
                reads_coverage: has(4),
                early_tests: has(5),
                depth,
                is_by_sample: has(6),
            })
        }
        _ => return None,
    };
    let count = reader.word()?;
    let user_data: Option<Vec<UserData>> = (0..count.min(MOST_USER_WORDS))
        .map(|_| user_data(reader.word()?, reader.word()?))
        .collect();
    let header = reader.many()?;
    let header = match header.len() {
        0 => None,
        _ => Some(<[u32; HEADER_WORDS]>::try_from(header).ok()?),
    };
    let code = reader.many()?;
    reader.is_at_end().then_some(Compiled {
        code,
        header,
        first_constant,
        registers,
        barriers,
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

    #[test]
    fn stored_shaders_come_back() {
        let compute = StageFacts::Compute(ComputeFacts {
            workgroup: [8, 4, 1],
            has_barrier: true,
        });
        let vertex = StageFacts::Vertex(VertexFacts {
            clip_distances: 3,
            cull_distances: 0x80,
            has_point_size: false,
            has_layer: true,
            has_viewport: false,
            has_shading_rate: true,
        });
        let fragment = StageFacts::Fragment(FragmentFacts {
            colours: 0xF0F,
            has_depth: true,
            has_sample_mask: false,
            gives_up: true,
            has_effects: false,
            reads_coverage: true,
            early_tests: false,
            depth: DepthPromise::Less,
            is_by_sample: true,
        });
        for stage in [compute, vertex, fragment] {
            let own = Compiled {
                code: alloc::vec![1, 2, 3, 4, 5],
                header: (stage != compute).then_some([7; HEADER_WORDS]),
                first_constant: 4,
                registers: 20,
                barriers: 2,
                scratch_bytes: 32,
                shared_bytes: 0,
                user_data: alloc::vec![
                    UserData::Table {
                        table: 3,
                        is_high: true,
                    },
                    UserData::Constants { is_high: false },
                    UserData::WorkgroupCount(2),
                ],
                stage,
            };
            let bytes = store(&own);
            assert_eq!(load(&bytes), Some(own));
            assert_eq!(load(&bytes[..bytes.len() - 4]), None);
        }
    }
}
