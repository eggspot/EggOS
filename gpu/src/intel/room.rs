//! How the cache that all of the GPU shares is divided: room for vertices between stages, for
//! memory that workgroups share, and for everything else.

use super::words::register;
use eggos_gpu_abi::intel::family;
use eggos_shader_compiler::intel::Generation;

/// The room at its start that constants wait in, for vertices and for fragments.
pub(super) const CONSTANTS_KB: u32 = 32;

/// What decides the shares.
#[derive(Debug, Clone, Copy)]
pub(super) struct Cache {
    pub generation: Generation,
    pub family: u32,
    pub banks: u32,
    pub slices: u32,
    pub subslices: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Shares {
    /// The register that divides the cache, and what goes in it.
    pub register: Option<(u32, u32)>,
    pub vertex_kb: u32,
}

impl Cache {
    /// `has_shared` where workgroups share memory, which had to come out of the cache before
    /// Ice Lake.
    pub(super) fn shares(self, has_shared: bool) -> Shares {
        const FULL_WAYS: u32 = 1 << 9;
        const FIXED_KB: u32 = 768;
        let banks = self.banks.max(1);
        let word = |vertices: u32, others: u32| vertices << 1 | others << 25;
        match self.generation {
            Generation::Gfx9Small | Generation::Gfx9 => {
                const MOST_KB: u32 = 1008;
                let is_small = banks == 1;
                let vertices = match (has_shared, is_small) {
                    (true, _) => 16,
                    (false, true) => 32,
                    (false, false) => 48,
                };
                let way_kb = if is_small { 4 } else { 2 };
                Shares {
                    register: Some((
                        register::CACHE_SHARES,
                        word(vertices, 48) | u32::from(has_shared),
                    )),
                    vertex_kb: (vertices * banks * way_kb).min(MOST_KB) / self.slices.max(1),
                }
            }
            Generation::Gfx11 => {
                const REPORTS_ERRORS: u32 = 1 << 9;
                const WHOLE_WAYS: u32 = 1 << 10;
                Shares {
                    register: Some((
                        register::CACHE_SHARES,
                        word(32, 64) | REPORTS_ERRORS | WHOLE_WAYS,
                    )),
                    vertex_kb: 32 * banks * 4,
                }
            }
            Generation::Gfx12 if self.family != family::IRIS_XE_MAX => Shares {
                register: Some((register::CACHE_SHARES_TWELVE, word(32, 88))),
                vertex_kb: 32 * banks * 4,
            },
            Generation::Gfx12 | Generation::Gfx12Half => Shares {
                register: Some((register::CACHE_SHARES_TWELVE, FULL_WAYS)),
                vertex_kb: FIXED_KB,
            },
            Generation::Xe2 => Shares {
                register: None,
                vertex_kb: FIXED_KB,
            },
            Generation::Xe3 => Shares {
                register: None,
                vertex_kb: 600,
            },
        }
    }

    /// The most vertices that may wait between stages.
    fn most_vertices(self) -> u32 {
        match self.generation {
            Generation::Gfx9Small if self.subslices < 3 => 352,
            Generation::Gfx9Small => 704,
            Generation::Gfx9 if self.subslices < 3 => 928,
            Generation::Gfx9 => 1856,
            Generation::Gfx11 => 2384,
            Generation::Gfx12 => 3576,
            Generation::Gfx12Half => 3832,
            Generation::Xe2 => 4800,
            Generation::Xe3 => 5888,
        }
    }

    /// How many vertices of `units` times 64 bytes there is room for.
    pub(super) fn vertices(self, vertex_kb: u32, units: u32) -> u32 {
        const UNITS_IN_KB: u32 = 16;
        let units = units.max(1);
        let room = (vertex_kb.saturating_sub(CONSTANTS_KB)) * UNITS_IN_KB / units;
        let count = room.min(self.most_vertices());
        match units {
            0..9 => count / 8 * 8,
            _ => count,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vertices_of_known_chips_have_their_room() {
        let skylake = Cache {
            generation: Generation::Gfx9,
            family: family::SKYLAKE,
            banks: 4,
            slices: 1,
            subslices: 3,
        };
        assert_eq!(skylake.shares(false).vertex_kb, 384);
        assert_eq!(skylake.shares(true).vertex_kb, 128);
        assert_eq!(skylake.shares(true).register.unwrap().1 & 1, 1);
        assert_eq!(skylake.vertices(384, 1), 1856);
        assert_eq!(skylake.vertices(384, 5), 1120);
        let tiger = Cache {
            generation: Generation::Gfx12,
            family: family::TIGER_LAKE,
            banks: 8,
            slices: 1,
            subslices: 6,
        };
        assert_eq!(tiger.shares(true).vertex_kb, 1024);
        assert_eq!(tiger.vertices(1024, 2), 3576);
    }
}
