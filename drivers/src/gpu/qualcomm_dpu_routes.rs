//! The pipes, layer mixers and control paths of each DPU, shared out among the screens it shows
//! at the same time (#199, #236). A mixer reaches 2560 pixels a line and a pipe its chip's own
//! limit, so a wider screen takes two of each, side by side, whose halves the DPU's 3D merge
//! joins on the way to one interface; the SC7180 and SC7280 have no such merge.

use super::qualcomm_dpu::{FIRST_ROUTE, Pipe, Scanout};
use core::sync::atomic::{AtomicU32, Ordering};

const MIXER_WIDTH: u32 = 2560;
const MOST_MIXERS: usize = 6;
const PIPES_AT: usize = 0;
const MIXERS_AT: usize = 8;
const CONTROL_PATHS_AT: usize = 16;

/// What one DPU has for its screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parts {
    mixers: u32,
    merging_pairs: u32,
    pipes: usize,
    control_paths: usize,
    pipe_width: u32,
}

const ALL_MIXERS: u32 = 0b11_1111;
const EVERY_PAIR: u32 = 0b01_0101;

impl Parts {
    /// The parts of the DPU with device tree string `compatible`.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        let full = Self {
            mixers: ALL_MIXERS,
            merging_pairs: EVERY_PAIR,
            pipes: 4,
            control_paths: 6,
            pipe_width: 4096,
        };
        Some(match compatible {
            b"qcom,sdm845-dpu" => Self {
                mixers: 0b111,
                merging_pairs: 0b1,
                control_paths: 5,
                pipe_width: 2560,
                ..full
            },
            b"qcom,sc7180-dpu" => Self {
                mixers: 0b11,
                merging_pairs: 0,
                pipes: 3,
                control_paths: 3,
                pipe_width: 2560,
            },
            b"qcom,sc7280-dpu" => Self {
                mixers: 0b1101,
                merging_pairs: 0,
                pipes: 3,
                control_paths: 4,
                pipe_width: 2400,
            },
            b"qcom,sm8550-dpu" | b"qcom,sm8650-dpu" | b"qcom,x1e80100-dpu" => {
                Self { pipes: 6, ..full }
            }
            b"qcom,sm8150-dpu" | b"qcom,sc8180x-dpu" | b"qcom,sm8250-dpu" | b"qcom,sm8350-dpu"
            | b"qcom,sc8280xp-dpu" | b"qcom,sm8450-dpu" => full,
            _ => return None,
        })
    }

    fn single_width(&self) -> u32 {
        self.pipe_width.min(MIXER_WIDTH)
    }

    fn route(&self, taken: u32, width: u32) -> Option<Scanout> {
        let merged = width > self.single_width();
        if merged && width > 2 * self.single_width() {
            return None;
        }
        let is_free = |at: usize| taken & 1 << at == 0;
        let takes = |at: usize| is_free(at) && (!merged || is_free(at + 1));
        let pipes = self.pipes - usize::from(merged);
        let pipe = (0..pipes).find(|&pipe| takes(PIPES_AT + pipe))?;
        let mixers = match merged {
            true => self.merging_pairs,
            false => self.mixers,
        };
        let mixer =
            (0..MOST_MIXERS).find(|&mixer| mixers & 1 << mixer != 0 && takes(MIXERS_AT + mixer))?;
        let control_path =
            (0..self.control_paths).find(|&path| is_free(CONTROL_PATHS_AT + path))?;
        Some(Scanout {
            pipe: Pipe::Dma(pipe),
            mixer,
            control_path,
            merged,
            ..FIRST_ROUTE
        })
    }

    /// The route for a DPU's first screen, `width` pixels wide.
    pub fn first_route(&self, width: u32) -> Scanout {
        self.route(0, width).unwrap_or(FIRST_ROUTE)
    }

    /// The widest line one interface can show.
    pub fn widest(&self) -> u32 {
        self.widest_beside(0)
    }

    fn widest_beside(&self, taken: u32) -> u32 {
        let single = self.single_width();
        [2 * single, single]
            .into_iter()
            .find(|&width| self.route(taken, width).is_some())
            .unwrap_or(0)
    }
}

fn parts_of(scanout: Scanout) -> u32 {
    let is_split = scanout.merged || scanout.bonded;
    let wide = if is_split { 0b11 } else { 0b1 };
    let pipes = match scanout.pipe {
        Pipe::Dma(pipe) => wide << (PIPES_AT + pipe),
        Pipe::Vig(_) => 0,
    };
    pipes | wide << (MIXERS_AT + scanout.mixer) | 1 << (CONTROL_PATHS_AT + scanout.control_path)
}

/// The routes the screens of one DPU take and give back.
#[derive(Debug)]
pub struct Routes {
    parts: Parts,
    taken: AtomicU32,
}

impl Routes {
    /// The routes of a DPU with `parts` beside the screens `shown` already.
    pub fn beside(parts: Parts, shown: impl IntoIterator<Item = Scanout>) -> Self {
        let taken = shown
            .into_iter()
            .fold(0, |taken, scanout| taken | parts_of(scanout));
        Self {
            parts,
            taken: AtomicU32::new(taken),
        }
    }

    /// The widest line a further screen can have now; 0 when no route is free.
    pub fn widest_free(&self) -> u32 {
        self.parts.widest_beside(self.taken.load(Ordering::Acquire))
    }

    /// Takes a route for a screen `width` pixels wide.
    pub fn take(&self, width: u32) -> Option<Scanout> {
        let mut route = None;
        self.taken
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |taken| {
                route = self.parts.route(taken, width);
                route.map(|route| taken | parts_of(route))
            })
            .ok()?;
        route
    }

    /// Gives back what [`Self::take`] gave.
    pub fn give_back(&self, route: Scanout) {
        self.taken.fetch_and(!parts_of(route), Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::qualcomm_dpu::{EARLY_COMPATIBLE, LATER_COMPATIBLE};

    fn routes(compatible: &[u8], shown: &[Scanout]) -> Routes {
        let parts = Parts::of_compatible(compatible).unwrap();
        Routes::beside(parts, shown.iter().copied())
    }

    #[test]
    fn every_known_dpu_has_its_parts() {
        for compatible in EARLY_COMPATIBLE.iter().chain(&LATER_COMPATIBLE) {
            assert!(Parts::of_compatible(compatible).is_some());
        }
        assert_eq!(Parts::of_compatible(b"qcom,mdp5"), None);
    }

    #[test]
    fn the_sc7280_s_second_screen_takes_mixer_2_as_it_has_no_mixer_1() {
        let routes = routes(b"qcom,sc7280-dpu", &[FIRST_ROUTE]);
        assert_eq!(routes.widest_free(), 2400);
        let second = routes.take(1920).unwrap();
        assert_eq!((second.pipe, second.mixer), (Pipe::Dma(1), 2));
        assert_eq!(second.control_path, 1);
        assert_eq!(routes.take(3840), None);
    }

    #[test]
    fn a_4k_screen_takes_two_mixers_that_merge_beside_a_panel() {
        let panel = Parts::of_compatible(b"qcom,x1e80100-dpu")
            .unwrap()
            .first_route(2880);
        assert!(panel.merged);
        let routes = routes(b"qcom,x1e80100-dpu", &[panel]);
        let first = routes.take(3840).unwrap();
        assert_eq!((first.pipe, first.mixer), (Pipe::Dma(2), 2));
        let second = routes.take(3840).unwrap();
        assert_eq!((second.pipe, second.mixer), (Pipe::Dma(4), 4));
        assert_eq!(routes.widest_free(), 0);
        assert_eq!(routes.take(1920), None);
        routes.give_back(first);
        assert_eq!(routes.widest_free(), 5120);
        assert_eq!(routes.take(3840), Some(first));
    }

    #[test]
    fn a_bonded_panel_keeps_both_of_its_pipes_and_mixers() {
        let panel = Scanout {
            bonded: true,
            ..FIRST_ROUTE
        };
        let routes = routes(b"qcom,sm8250-dpu", &[panel]);
        let second = routes.take(1920).unwrap();
        assert_eq!((second.pipe, second.mixer), (Pipe::Dma(2), 2));
    }
}
