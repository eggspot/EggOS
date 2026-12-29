//! The commands of NVIDIA's engines as words: each names a method of an engine by its number and
//! gives values for it, or for it and those after it.

pub(super) use crate::words::halves;
use alloc::vec::Vec;

/// The engines, by the places where a channel has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Engine {
    Drawing = 0,
    Computing = 1,
    Copying = 4,
}

/// What every engine's place takes: the channel answers these itself.
pub(super) mod channel {
    pub(crate) const MEMORY: u32 = 0x28;
    pub(crate) const REFERENCE: u32 = 0x50;
    pub(crate) const SEMAPHORE: u32 = 0x5C;
    pub(crate) const WAIT_FOR_ALL: u32 = 0x78;
}

/// The methods of the engine that draws. Those of a list are the first of it.
pub(super) mod draw {
    pub(crate) const WAIT_FOR_IDLE: u32 = 0x0110;
    pub(crate) const MACRO_CODE: u32 = 0x0114;
    pub(crate) const MACRO_STARTS: u32 = 0x011C;
    pub(crate) const ALIASED_LINE_WIDTH: u32 = 0x020C;
    pub(crate) const EARLY_TESTS: u32 = 0x0210;
    pub(crate) const SHADER_CACHES: u32 = 0x021C;
    pub(crate) const CONSERVATIVE_CONTROL: u32 = 0x0230;
    pub(crate) const INDEX_BYTES: u32 = 0x0238;
    pub(crate) const DRAW_CONTROL: u32 = 0x0260;
    pub(crate) const DRAW_INDICES: u32 = 0x0268;
    pub(crate) const DRAW_VERTICES: u32 = 0x0270;
    pub(crate) const RATE_TABLE: u32 = 0x02CC;
    pub(crate) const SAMPLE_MASK_OUTPUT: u32 = 0x0300;
    pub(crate) const SUBTILES: u32 = 0x0360;
    pub(crate) const RASTERISES: u32 = 0x037C;
    pub(crate) const MACRO_READS_FROM: u32 = 0x0550;
    pub(crate) const MACRO_READS: u32 = 0x0560;
    pub(crate) const MACRO_READS_WAIT: u32 = 0x056C;
    pub(crate) const MACRO_ROOM: u32 = 0x0574;
    pub(crate) const VERTEX_BYTES: u32 = 0x0600;
    pub(crate) const STREAM: u32 = 0x0740;
    pub(crate) const PASSES: u32 = 0x0754;
    pub(crate) const SCRATCH_WINDOW: u32 = 0x077C;
    pub(crate) const SCRATCH: u32 = 0x0790;
    pub(crate) const COLOUR_TARGETS: u32 = 0x0800;
    pub(crate) const VIEWPORTS: u32 = 0x0A00;
    pub(crate) const VIEWPORT_SIDES: u32 = 0x0C00;
    pub(crate) const COUNTERS: u32 = 0x0D68;
    pub(crate) const MOST_CALLS: u32 = 0x0D64;
    pub(crate) const DEPTH_RANGE: u32 = 0x0D7C;
    pub(crate) const CODE_AHEAD: u32 = 0x0D94;
    pub(crate) const STALE_SHADER_CACHES: u32 = 0x0DA4;
    pub(crate) const FILLS: u32 = 0x0DAC;
    pub(crate) const SMOOTH_AREAS: u32 = 0x0DB4;
    pub(crate) const HAS_BIAS: u32 = 0x0DC0;
    pub(crate) const ARRAYS_RESTART: u32 = 0x0DE8;
    pub(crate) const WINDOW_OFFSET: u32 = 0x0DF8;
    pub(crate) const SCISSORS: u32 = 0x0E00;
    pub(crate) const COVERAGE_AFTER_TESTS: u32 = 0x0F1C;
    pub(crate) const BACK_REFERENCE: u32 = 0x0F54;
    pub(crate) const BACK_WRITTEN: u32 = 0x0F58;
    pub(crate) const BACK_READ: u32 = 0x0F5C;
    pub(crate) const NO_VERTICES: u32 = 0x0F84;
    pub(crate) const SAME_WRITTEN: u32 = 0x0F90;
    pub(crate) const DEPTH_BOUNDS: u32 = 0x0F9C;
    pub(crate) const MANY_TARGETS: u32 = 0x0FAC;
    pub(crate) const SAMPLE_MASKS: u32 = 0x0FBC;
    pub(crate) const BLEND_SHORTCUTS: u32 = 0x0FDC;
    pub(crate) const DEPTH_TARGET: u32 = 0x0FE0;
    pub(crate) const AREA: u32 = 0x0FF4;
    pub(crate) const VERTEX_CACHE: u32 = 0x1000;
    pub(crate) const BIAS_BY_FORMAT: u32 = 0x1110;
    pub(crate) const VERTEX_NUMBER_BASE: u32 = 0x1118;
    pub(crate) const STENCIL_COMPRESSION: u32 = 0x111C;
    pub(crate) const COVERAGE_FROM_BEFORE: u32 = 0x1138;
    pub(crate) const FILL_BY_TRIANGLE: u32 = 0x113C;
    pub(crate) const BLEND_BY_FORMAT: u32 = 0x1140;
    pub(crate) const IS_CONSERVATIVE: u32 = 0x1148;
    pub(crate) const HAS_MESHES: u32 = 0x114C;
    pub(crate) const ATTRIBUTES: u32 = 0x1160;
    pub(crate) const SAMPLE_PLACES: u32 = 0x11E0;
    pub(crate) const LAYER_BY_VIEWPORT: u32 = 0x11F0;
    pub(crate) const TARGET_COUNT: u32 = 0x121C;
    pub(crate) const DEPTH_SIZE: u32 = 0x1228;
    pub(crate) const SAMPLERS_BY_IMAGE: u32 = 0x1234;
    pub(crate) const STALE_IMAGES: u32 = 0x1288;
    pub(crate) const DEPTH_TEST: u32 = 0x12CC;
    pub(crate) const SHADES: u32 = 0x12D4;
    pub(crate) const BLEND_BY_TARGET: u32 = 0x12E4;
    pub(crate) const DEPTH_WRITES: u32 = 0x12E8;
    pub(crate) const ALPHA_TEST: u32 = 0x12EC;
    pub(crate) const DEPTH_COMPARE: u32 = 0x130C;
    pub(crate) const BLEND_CONSTANT: u32 = 0x131C;
    pub(crate) const BLEND_ALPHA_ALONE: u32 = 0x133C;
    pub(crate) const ONE_ROP: u32 = 0x135C;
    pub(crate) const BLENDS: u32 = 0x1360;
    pub(crate) const STENCIL_TEST: u32 = 0x1380;
    pub(crate) const STENCIL: u32 = 0x1384;
    pub(crate) const FRONT_REFERENCE: u32 = 0x1394;
    pub(crate) const SATURATES: u32 = 0x13A8;
    pub(crate) const WINDOW_ORIGIN: u32 = 0x13AC;
    pub(crate) const LINE_WIDTHS: u32 = 0x13B0;
    pub(crate) const LINES_BY_SAMPLES: u32 = 0x1418;
    pub(crate) const STALE_SAMPLERS: u32 = 0x1424;
    pub(crate) const STALE_HEADERS: u32 = 0x1428;
    pub(crate) const BASES: u32 = 0x1434;
    pub(crate) const WARP_MARKS: u32 = 0x1450;
    pub(crate) const CLIPPED_DISTANCES: u32 = 0x1510;
    pub(crate) const COUNTS_SAMPLES: u32 = 0x1514;
    pub(crate) const POINT_SIZE: u32 = 0x1518;
    pub(crate) const HIDDEN_COUNTS: u32 = 0x151C;
    pub(crate) const POINT_SPRITES: u32 = 0x1520;
    pub(crate) const HAS_SAMPLES: u32 = 0x1534;
    pub(crate) const HAS_DEPTH_TARGET: u32 = 0x1538;
    pub(crate) const ALPHA_USES: u32 = 0x153C;
    pub(crate) const CONDITION: u32 = 0x1550;
    pub(crate) const SAMPLERS: u32 = 0x155C;
    pub(crate) const BIAS_SLOPE: u32 = 0x156C;
    pub(crate) const SMOOTH_LINES: u32 = 0x1570;
    pub(crate) const HEADERS: u32 = 0x1574;
    pub(crate) const HIDDEN_REGION: u32 = 0x1590;
    pub(crate) const TWO_SIDES: u32 = 0x1594;
    pub(crate) const BACK_STENCIL: u32 = 0x1598;
    pub(crate) const BIAS: u32 = 0x15BC;
    pub(crate) const LAYER: u32 = 0x15CC;
    pub(crate) const SAMPLES: u32 = 0x15D0;
    pub(crate) const EDGE_FLAG: u32 = 0x15E4;
    pub(crate) const POINT_SPRITE_WAY: u32 = 0x1604;
    pub(crate) const MISSING_ATTRIBUTES: u32 = 0x1610;
    pub(crate) const RESTARTS: u32 = 0x1644;
    pub(crate) const VERTEX_NUMBERS: u32 = 0x164C;
    pub(crate) const SMOOTH_POINTS: u32 = 0x1658;
    pub(crate) const POINT_CENTRE: u32 = 0x165C;
    pub(crate) const STIPPLES: u32 = 0x166C;
    pub(crate) const STIPPLE: u32 = 0x1680;
    pub(crate) const PROVOKES_LAST: u32 = 0x1684;
    pub(crate) const TWO_LIGHTS: u32 = 0x1688;
    pub(crate) const HEADER_VERSION: u32 = 0x16A8;
    pub(crate) const COVERAGE_BY_ALPHA: u32 = 0x16B4;
    pub(crate) const DRAWER_VERSION: u32 = 0x1794;
    pub(crate) const DEPTH_LAYER: u32 = 0x179C;
    pub(crate) const INDICES: u32 = 0x17C8;
    pub(crate) const INDEX_SIZE: u32 = 0x17D8;
    pub(crate) const BIAS_CLAMP: u32 = 0x187C;
    pub(crate) const IS_INSTANCED: u32 = 0x1880;
    pub(crate) const HAS_POINT_SIZE: u32 = 0x1910;
    pub(crate) const CULLS: u32 = 0x1918;
    pub(crate) const PIXEL_CENTRE: u32 = 0x1924;
    pub(crate) const SCALES_VIEWPORTS: u32 = 0x192C;
    pub(crate) const DEPTH_CLIP: u32 = 0x193C;
    pub(crate) const CULLED_DISTANCES: u32 = 0x1940;
    pub(crate) const CONDITION_OVERRIDE: u32 = 0x1944;
    pub(crate) const SHAPE_BY_STATE: u32 = 0x1948;
    pub(crate) const WINDOW_CLIP: u32 = 0x194C;
    pub(crate) const HIDDEN_TESTS: u32 = 0x1968;
    pub(crate) const HIDDEN_BOUNDS: u32 = 0x196C;
    pub(crate) const SHAPE: u32 = 0x1970;
    pub(crate) const CLIP_NUMBERS: u32 = 0x197C;
    pub(crate) const HAS_BOUNDS: u32 = 0x19BC;
    pub(crate) const FLOAT_BLEND: u32 = 0x19C0;
    pub(crate) const LOGIC: u32 = 0x19C4;
    pub(crate) const DEPTH_COMPRESSION: u32 = 0x19CC;
    pub(crate) const COLOUR_COMPRESSION: u32 = 0x19E0;
    pub(crate) const WRITTEN: u32 = 0x1A00;
    pub(crate) const REPORT: u32 = 0x1B00;
    pub(crate) const VERTICES: u32 = 0x1C00;
    pub(crate) const BLENDING: u32 = 0x1E00;
    pub(crate) const SHADERS: u32 = 0x2000;
    pub(crate) const CONSTANTS: u32 = 0x2380;
    pub(crate) const CONSTANT_PLACE: u32 = 0x238C;
    pub(crate) const CONSTANT: u32 = 0x2390;
    pub(crate) const CONSTANT_GROUPS: u32 = 0x2410;
    pub(crate) const CLAMPS_COLOURS: u32 = 0x2600;
    pub(crate) const MACRO_WORDS: u32 = 0x3400;
    pub(crate) const MACROS: u32 = 0x3800;
    /// What each kind of request to the caches of all below the shaders keeps.
    pub(crate) const CACHE_WAYS: [u32; 5] = [0x0218, 0x10FC, 0x1290, 0x12D8, 0x12DC];
}

/// The methods of the engine that computes.
pub(super) mod compute {
    pub(crate) const WAIT_FOR_IDLE: u32 = 0x0110;
    pub(crate) const SHADER_CACHES: u32 = 0x021C;
    pub(crate) const STALE_HEADERS: u32 = 0x0244;
    pub(crate) const STALE_DISPATCHES: u32 = 0x0298;
    pub(crate) const SHARED_WINDOW: u32 = 0x02A0;
    pub(crate) const DISPATCH: u32 = 0x02B4;
    pub(crate) const STARTS: u32 = 0x02BC;
    pub(crate) const STARTS_SINCE_AMPERE: u32 = 0x02C0;
    pub(crate) const SCRATCH_SHARE: u32 = 0x02E4;
    pub(crate) const SCRATCH: u32 = 0x0790;
    pub(crate) const SCRATCH_WINDOW: u32 = 0x07B0;
    pub(crate) const STALE_IMAGES: u32 = 0x1288;
    pub(crate) const STALE_SAMPLERS: u32 = 0x1424;
    pub(crate) const CONDITION: u32 = 0x1550;
    pub(crate) const SAMPLERS: u32 = 0x155C;
    pub(crate) const HEADERS: u32 = 0x1574;
    pub(crate) const STALE_SHADER_CACHES: u32 = 0x1698;
}

/// The methods of the engine that copies.
pub(super) mod copy {
    pub(crate) const LAUNCH: u32 = 0x0300;
    pub(crate) const PLACES: u32 = 0x0400;
    pub(crate) const TO: u32 = 0x0408;
    pub(crate) const PITCH_TO: u32 = 0x0414;
    pub(crate) const VALUE: u32 = 0x0700;
    pub(crate) const COMPONENTS: u32 = 0x0708;
}

/// A list of commands as it grows.
#[derive(Debug, Default)]
pub(super) struct Words {
    pub list: Vec<u32>,
}

/// The bytes that one copy moves as lines of a rectangle.
const LINE: u64 = 64 << 10;
const MOST_LINES: u64 = 0x8000;

impl Words {
    const EACH_FOR_THE_NEXT: u32 = 1;
    const IN_THE_HEADER: u32 = 4;
    const REST_FOR_THE_SECOND: u32 = 5;

    fn header(&mut self, kind: u32, engine: Engine, method: u32, count: u32) {
        let place = engine as u32;
        self.list
            .push(kind << 29 | count << 16 | place << 13 | method >> 2);
    }

    /// Values for a method and those after it.
    pub(super) fn run(&mut self, engine: Engine, method: u32, values: &[u32]) {
        self.header(Self::EACH_FOR_THE_NEXT, engine, method, values.len() as u32);
        self.list.extend_from_slice(values);
    }

    /// One value for one method.
    pub(super) fn one(&mut self, engine: Engine, method: u32, value: u32) {
        const MOST_IN_HEADER: u32 = 0x1FFF;
        match value {
            0..=MOST_IN_HEADER => self.header(Self::IN_THE_HEADER, engine, method, value),
            _ => self.run(engine, method, &[value]),
        }
    }

    /// The first value for a method, all others for the one after it.
    pub(super) fn feed(&mut self, engine: Engine, method: u32, values: &[u32]) {
        let count = values.len() as u32;
        self.header(Self::REST_FOR_THE_SECOND, engine, method, count);
        self.list.extend_from_slice(values);
    }

    /// Runs a macro of ours.
    pub(super) fn call(&mut self, number: u32, values: &[u32]) {
        self.feed(Engine::Drawing, draw::MACROS + number * 8, values);
    }

    /// Lets nothing after this start before all before it is done, whichever engine does it.
    pub(super) fn wait_for_all(&mut self, engine: Engine) {
        const EVERY_ENGINE: u32 = 1;
        self.one(engine, channel::WAIT_FOR_ALL, EVERY_ENGINE);
    }

    /// Waits until a word in memory has a value.
    pub(super) fn wait_for_word(&mut self, engine: Engine, at: u64, word: u32) {
        const UNTIL_EQUAL: u32 = 0;
        const OTHERS_RUN: u32 = 1 << 12;
        let [low, high] = halves(at);
        let values = [low, high, word, 0, UNTIL_EQUAL | OTHERS_RUN];
        self.run(engine, channel::SEMAPHORE, &values);
    }

    /// Writes two words of zeros and the time once all before is done, 16 bytes in all.
    pub(super) fn write_time(&mut self, engine: Engine, to: u64) {
        const WRITES: u32 = 1;
        const AFTER_ALL: u32 = 1 << 20;
        const WIDE: u32 = 1 << 24;
        const WITH_TIME: u32 = 1 << 25;
        let [low, high] = halves(to);
        let how = WRITES | AFTER_ALL | WIDE | WITH_TIME;
        self.run(engine, channel::SEMAPHORE, &[low, high, 0, 0, how]);
    }

    /// Has the engine that draws write a word after all before it.
    pub(super) fn write_word(&mut self, to: u64, word: u32) {
        const AFTER_WRITES: u32 = 1 << 4;
        const EVERY_STAGE: u32 = 0xF << 12;
        const ONE_WORD: u32 = 1 << 28;
        let [low, high] = halves(to);
        let how = AFTER_WRITES | EVERY_STAGE | ONE_WORD;
        self.run(Engine::Drawing, draw::REPORT, &[high, low, word, how]);
    }

    fn lines(bytes: u64) -> impl Iterator<Item = (u64, u64, u64)> {
        let mut done = 0;
        core::iter::from_fn(move || {
            let left = bytes - done;
            if left == 0 {
                return None;
            }
            let (line, count) = match left / LINE {
                0 => (left, 1),
                count => (LINE, count.min(MOST_LINES)),
            };
            let own = (done, line, count);
            done += line * count;
            Some(own)
        })
    }

    /// Copies bytes, after the copies before it.
    pub(super) fn copy(&mut self, from: u64, to: u64, bytes: u64) {
        const COPIES: u32 = 2 | 1 << 2 | 1 << 7 | 1 << 8 | 1 << 9;
        for (at, line, count) in Self::lines(bytes) {
            let [from_low, from_high] = halves(from + at);
            let [to_low, to_high] = halves(to + at);
            let pitch = LINE as u32;
            let values = [
                from_high,
                from_low,
                to_high,
                to_low,
                pitch,
                pitch,
                line as u32,
                count as u32,
            ];
            self.run(Engine::Copying, copy::PLACES, &values);
            self.one(Engine::Copying, copy::LAUNCH, COPIES);
        }
    }

    /// Fills whole words with one.
    pub(super) fn fill(&mut self, to: u64, word: u32, bytes: u64) {
        const FROM_THE_VALUE: u32 = 4;
        const FOUR_BYTES: u32 = 3 << 16;
        const FILLS: u32 = 2 | 1 << 2 | 1 << 7 | 1 << 8 | 1 << 9 | 1 << 10;
        self.run(Engine::Copying, copy::VALUE, &[word]);
        let components = [FROM_THE_VALUE | FOUR_BYTES];
        self.run(Engine::Copying, copy::COMPONENTS, &components);
        for (at, line, count) in Self::lines(bytes & !3) {
            let [low, high] = halves(to + at);
            self.run(Engine::Copying, copy::TO, &[high, low]);
            let sizes = [LINE as u32, line as u32 / 4, count as u32];
            self.run(Engine::Copying, copy::PITCH_TO, &sizes);
            self.one(Engine::Copying, copy::LAUNCH, FILLS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_values_go_into_the_header() {
        let mut words = Words::default();
        words.one(Engine::Computing, 0x110, 5);
        words.one(Engine::Drawing, 0x200, 0x2000);
        assert_eq!(words.list, [0x8005_2044, 0x2001_0080, 0x2000]);
    }

    #[test]
    fn copies_have_lines_and_a_rest() {
        let mut words = Words::default();
        words.copy(0x1_0000_0000, 0x2_0000_0000, 0x3_0010);
        assert_eq!(words.list.len(), 20);
        assert_eq!(words.list[7..9], [0x1_0000, 3]);
        assert_eq!(words.list[11..13], [1, 0x3_0000]);
        assert_eq!(words.list[17..19], [0x10, 1]);
        let mut none = Words::default();
        none.copy(0, 0, 0);
        assert!(none.list.is_empty());
    }
}
