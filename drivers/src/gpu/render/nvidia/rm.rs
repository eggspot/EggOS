//! What the driver asks of GSP-RM, the firmware that manages the GPU: objects in a tree under a
//! client, one for each address space, and questions to them. The places of numbers in what is
//! sent and answered are those of release 535.113.01.

use crate::gpu::nvidia_gsp_display::{
    ALLOC, ALLOC_HEADER_BYTES, ALLOC_STATUS, CONTROL, CONTROL_HEADER_BYTES, CONTROL_STATUS,
    DEVICE_CLASS, DEVICE_PARAMETERS_BYTES, DisplayError, NO_PROCESS, ROOT_CLASS,
    ROOT_PARAMETERS_BYTES, STATIC_INFO, STATIC_INFO_BYTES, alloc_call, answered, control_call,
};
use crate::gpu::nvidia_gsp_queue::Message;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// GSP-RM as others use it too: the screens' driver started it.
pub trait Rm: Send {
    /// Asks it to do something and waits for the answer.
    ///
    /// # Errors
    /// When it doesn't answer.
    fn call(&mut self, function: u32, payload: &[u8]) -> Result<Vec<u8>, &'static str>;
    /// What it said by itself since the last time.
    fn take_events(&mut self) -> Vec<Message>;
}

/// Why GSP-RM didn't do something: what was asked, and the number it answered, or none without
/// an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused {
    pub asked: &'static str,
    pub status: Option<u32>,
}

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_wide(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn word(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..at + 4).map_or(0, |four| {
        u32::from_le_bytes([four[0], four[1], four[2], four[3]])
    })
}

fn wide(bytes: &[u8], at: usize) -> u64 {
    u64::from(word(bytes, at)) | u64::from(word(bytes, at + 4)) << 32
}

/// The names of objects under a client.
const DEVICE: u32 = 0xDE1D_0000;
const SUBDEVICE: u32 = 0x5D1D_0000;
const SPACE: u32 = 0x90F1_0000;

/// The name of channel `number`, and of the objects for an engine's class on it.
pub const fn channel_name(number: u32) -> u32 {
    0xF1F0_0000 | number
}

pub const fn engine_name(channel: u32, place: u32) -> u32 {
    0x9700_0000 | channel << 4 | place
}

/// A client of GSP-RM's, with a device and a part of it, and an address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Client {
    root: u32,
    device: u32,
    subdevice: u32,
}

impl Client {
    /// One of ours.
    pub const fn numbered(number: u32) -> Self {
        Self {
            root: 0xC1D0_0000 | number,
            device: DEVICE,
            subdevice: SUBDEVICE,
        }
    }

    fn alloc(
        self,
        rm: &mut dyn Rm,
        asked: &'static str,
        (parent, object, class): (u32, u32, u32),
        parameters: &[u8],
    ) -> Result<(), Refused> {
        let payload = alloc_call(self.root, parent, object, class, parameters);
        ask(
            rm,
            asked,
            ALLOC,
            &payload,
            (ALLOC_STATUS, ALLOC_HEADER_BYTES),
        )?;
        Ok(())
    }

    fn control(
        self,
        rm: &mut dyn Rm,
        asked: &'static str,
        (object, command): (u32, u32),
        parameters: &[u8],
    ) -> Result<Vec<u8>, Refused> {
        let payload = control_call(self.root, object, command, parameters);
        let place = (CONTROL_STATUS, CONTROL_HEADER_BYTES);
        ask(rm, asked, CONTROL, &payload, place)
    }

    /// Gives an object and all below it up.
    fn free(self, rm: &mut dyn Rm, parent: u32, object: u32) {
        const FREE: u32 = 10;
        let mut payload = [0; 16];
        put(&mut payload, 0, self.root);
        put(&mut payload, 4, parent);
        put(&mut payload, 8, object);
        let _ = rm.call(FREE, &payload);
    }

    /// Makes the client with a device and a part of it.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn open(self, rm: &mut dyn Rm) -> Result<(), Refused> {
        const SUBDEVICE_CLASS: u32 = 0x2080;
        let mut parameters = [0; ROOT_PARAMETERS_BYTES];
        put(&mut parameters, 0, self.root);
        put(&mut parameters, 4, NO_PROCESS);
        let place = (self.root, self.root, ROOT_CLASS);
        self.alloc(rm, "a client", place, &parameters)?;
        let mut parameters = [0; DEVICE_PARAMETERS_BYTES];
        put(&mut parameters, 4, self.root);
        let place = (self.root, self.device, DEVICE_CLASS);
        self.alloc(rm, "a device", place, &parameters)?;
        let place = (self.device, self.subdevice, SUBDEVICE_CLASS);
        self.alloc(rm, "a part of a device", place, &[0; 4])
    }

    pub fn close(self, rm: &mut dyn Rm) {
        self.free(rm, self.root, self.root);
    }

    fn make_space(self, rm: &mut dyn Rm, flags: u32) -> Result<(), Refused> {
        const SPACE_CLASS: u32 = 0x90F1;
        let mut parameters = [0; 48];
        put(&mut parameters, 4, flags);
        let place = (self.device, SPACE, SPACE_CLASS);
        self.alloc(rm, "an address space", place, &parameters)
    }

    /// Makes an address space whose tables are all ours, from their root on.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn make_own_space(self, rm: &mut dyn Rm, root: u64) -> Result<(), Refused> {
        const TABLES_ARE_OURS: u32 = 1 << 3;
        const SET_TABLES: u32 = 0x80_1813;
        const IN_MACHINE: u32 = 1;
        const ROOT_ENTRIES: u32 = 4;
        self.make_space(rm, TABLES_ARE_OURS)?;
        let mut parameters = [0; 32];
        put_wide(&mut parameters, 0, root);
        put(&mut parameters, 8, ROOT_ENTRIES);
        put(&mut parameters, 12, IN_MACHINE);
        put(&mut parameters, 16, SPACE);
        let place = (self.device, SET_TABLES);
        self.control(rm, "an address space's tables", place, &parameters)?;
        Ok(())
    }

    /// Has GSP-RM let go of the tables before they are gone.
    pub fn forget_tables(self, rm: &mut dyn Rm) {
        const UNSET_TABLES: u32 = 0x80_1814;
        let mut parameters = [0; 8];
        put(&mut parameters, 0, SPACE);
        let place = (self.device, UNSET_TABLES);
        let _ = self.control(rm, "giving up tables", place, &parameters);
    }

    /// Makes an address space that GSP-RM uses along with us: it writes its own part, which
    /// starts at [`SHARED_START`], into the tables on the way there.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn make_shared_space(self, rm: &mut dyn Rm, path: [u64; 3]) -> Result<(), Refused> {
        const COPY_TABLES: u32 = 0x90F1_0106;
        const IN_MACHINE: u32 = 4;
        const LEVELS: [(u32, u64); 3] = [(47, 32), (38, 4096), (29, 4096)];
        self.make_space(rm, 0)?;
        let mut parameters = [0; 184];
        put_wide(&mut parameters, 8, SHARED_BYTES);
        put_wide(&mut parameters, 16, SHARED_START);
        put_wide(&mut parameters, 24, SHARED_START + SHARED_BYTES - 1);
        put(&mut parameters, 32, LEVELS.len() as u32);
        for (level, (table, (shift, bytes))) in path.into_iter().zip(LEVELS).enumerate() {
            let at = 40 + level * 24;
            put_wide(&mut parameters, at, table);
            put_wide(&mut parameters, at + 8, bytes);
            put(&mut parameters, at + 16, IN_MACHINE);
            put(&mut parameters, at + 20, shift);
        }
        let place = (SPACE, COPY_TABLES);
        self.control(rm, "a shared address space", place, &parameters)?;
        Ok(())
    }

    /// Makes a channel and lets it run.
    ///
    /// # Errors
    /// When GSP-RM refuses; nothing of the channel is left then.
    pub fn make_channel(self, rm: &mut dyn Rm, own: &ChannelPlaces) -> Result<(), Refused> {
        const BIND: u32 = 0xA06F_0104;
        const SCHEDULE: u32 = 0xA06F_0103;
        let name = channel_name(own.number);
        let place = (self.device, name, own.class);
        self.alloc(rm, "a channel", place, &own.parameters())?;
        let engine = own.engine.to_le_bytes();
        self.control(rm, "a channel's engine", (name, BIND), &engine)
            .and_then(|_| self.control(rm, "a channel's start", (name, SCHEDULE), &[1, 0]))
            .map(|_| ())
            .inspect_err(|_| self.close_channel(rm, own.number))
    }

    pub fn close_channel(self, rm: &mut dyn Rm, number: u32) {
        self.free(rm, self.device, channel_name(number));
    }

    /// Says how much sooner than others' a channel's turn comes, from 0 to 2; GSP-RM may leave
    /// it as it is.
    pub fn set_priority(self, rm: &mut dyn Rm, channel: u32, priority: u32) {
        const SET_PRIORITY: u32 = 0xA06F_0109;
        let place = (channel_name(channel), SET_PRIORITY);
        let _ = self.control(rm, "a channel's priority", place, &priority.to_le_bytes());
    }

    /// Makes an object of a class on a channel. `engine` is the copy engine for one that copies.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn make_engine(
        self,
        rm: &mut dyn Rm,
        channel: u32,
        (place, class): (u32, u32),
        engine: Option<u32>,
    ) -> Result<(), Refused> {
        const VERSION: u32 = 1;
        let own = (channel_name(channel), engine_name(channel, place), class);
        let parameters = engine.map(|engine| {
            let mut bytes = [0; 8];
            put(&mut bytes, 0, VERSION);
            put(&mut bytes, 4, engine);
            bytes
        });
        let parameters = parameters.as_ref().map_or(&[][..], |bytes| &bytes[..]);
        self.alloc(rm, "an engine's object", own, parameters)
    }

    /// Hands GSP-RM the memory in which a channel's drawing state is kept.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn give_context(
        self,
        rm: &mut dyn Rm,
        channel: u32,
        buffers: &[GivenBuffer],
    ) -> Result<(), Refused> {
        const PROMOTE: u32 = 0x2080_012B;
        const DRAWING: u32 = 1;
        const IN_VIDEO_MEMORY: u32 = 4;
        const FIRST: usize = 48;
        const EACH: usize = 32;
        const MOST: usize = 16;
        let mut parameters = [0; FIRST + EACH * MOST];
        put(&mut parameters, 0, DRAWING);
        put(&mut parameters, 12, self.root);
        put(&mut parameters, 16, channel_name(channel));
        put(&mut parameters, 40, buffers.len().min(MOST) as u32);
        for (place, own) in buffers.iter().enumerate().take(MOST) {
            let at = FIRST + place * EACH;
            if let Some((start, bytes)) = own.filled {
                put_wide(&mut parameters, at, start);
                put_wide(&mut parameters, at + 16, bytes);
                put(&mut parameters, at + 24, IN_VIDEO_MEMORY);
                parameters[at + 30] = 1;
            }
            match own.address {
                Some(address) => put_wide(&mut parameters, at + 8, address),
                None => parameters[at + 31] = 1,
            }
            parameters[at + 28..at + 30].copy_from_slice(&own.number.to_le_bytes());
        }
        let place = (self.subdevice, PROMOTE);
        self.control(rm, "a channel's context", place, &parameters)?;
        Ok(())
    }
}

/// The part of a shared address space that is GSP-RM's.
pub const SHARED_START: u64 = 4 << 30;
pub const SHARED_BYTES: u64 = 512 << 20;

/// A buffer of a channel's context, for GSP-RM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GivenBuffer {
    pub number: u16,
    /// Where the channel sees it, if it does.
    pub address: Option<u64>,
    /// Where it is in video memory with its bytes, for one that GSP-RM fills.
    pub filled: Option<(u64, u64)>,
}

/// All that a channel is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelPlaces {
    pub number: u32,
    pub class: u32,
    /// The engine it runs on, by GSP-RM's number.
    pub engine: u32,
    /// The list of commands, by the address the channel has it at, and its entries.
    pub list: u64,
    pub entries: u32,
    /// In video memory: the page that is the channel, and where the list's ends are kept.
    pub instance: u64,
    pub ends: u64,
    /// In the machine's memory: what a stopped copy leaves.
    pub methods: (u64, u64),
    /// Whether the driver itself runs on it.
    pub is_own: bool,
}

pub const INSTANCE_BYTES: u64 = 4096;
pub const ENDS_BYTES: u64 = 512;

impl ChannelPlaces {
    fn parameters(&self) -> [u8; 360] {
        const IS_PRIVILEGED: u32 = 1 << 5;
        const ENDS_IN_PAGE: u32 = 8;
        const PAGE_IS_GIVEN: u32 = 1 << 21;
        const NO_NOTIFIERS: u32 = 1 << 2 | 1 << 4;
        const LIST_HEAD_BYTES: u64 = 0x200;
        const VIDEO_MEMORY: (u32, u32) = (2, 1);
        const MACHINE_MEMORY: (u32, u32) = (1, 0);
        let mut bytes = [0; 360];
        put_wide(&mut bytes, 8, self.list);
        put(&mut bytes, 16, self.entries);
        let place = (self.number % ENDS_IN_PAGE) << 8 | (self.number / ENDS_IN_PAGE) << 12;
        let privilege = if self.is_own { IS_PRIVILEGED } else { 0 };
        put(&mut bytes, 20, place | PAGE_IS_GIVEN | privilege);
        put(&mut bytes, 28, SPACE);
        put(&mut bytes, 128, self.engine);
        for (at, start, length, (kind, caching)) in [
            (144, self.instance, INSTANCE_BYTES, VIDEO_MEMORY),
            (168, self.ends, ENDS_BYTES, VIDEO_MEMORY),
            (192, self.instance, LIST_HEAD_BYTES, VIDEO_MEMORY),
            (216, self.methods.0, self.methods.1, MACHINE_MEMORY),
        ] {
            put_wide(&mut bytes, at, start);
            put_wide(&mut bytes, at + 8, length);
            put(&mut bytes, at + 16, kind);
            put(&mut bytes, at + 20, caching);
        }
        put(&mut bytes, 244, NO_NOTIFIERS | u32::from(self.is_own));
        bytes
    }
}

fn ask(
    rm: &mut dyn Rm,
    asked: &'static str,
    function: u32,
    payload: &[u8],
    (status_at, header): (usize, usize),
) -> Result<Vec<u8>, Refused> {
    let refused = |status| Refused { asked, status };
    let answer = rm.call(function, payload).map_err(|_| refused(None))?;
    match answered(&answer, status_at, header) {
        Ok(own) => Ok(own.to_vec()),
        Err(DisplayError::Refused(status)) => Err(refused(Some(status))),
        Err(_) => Err(refused(None)),
    }
}

/// A run of video memory that programs may have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub start: u64,
    pub end: u64,
}

/// What GSP-RM knows of the GPU from its start on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Static {
    /// GSP-RM's own client.
    pub client: Client,
    pub clusters: u32,
    pub texture_clusters: u32,
    /// The warps of a shader module, and the threads of a warp.
    pub warps: u32,
    pub threads: u32,
    /// All bytes of its memory, and those that programs may have.
    pub bytes: u64,
    pub regions: Vec<Region>,
    pub name: String,
    /// The first of the tables by which the processors reach video memory.
    pub aperture_root: u64,
}

/// Asks for it.
///
/// # Errors
/// When GSP-RM doesn't answer.
pub fn static_info(rm: &mut dyn Rm) -> Result<Static, Refused> {
    let refused = Refused {
        asked: "what it knows of the GPU",
        status: None,
    };
    let answer = rm
        .call(STATIC_INFO, &[0; STATIC_INFO_BYTES])
        .map_err(|_| refused)?;
    if answer.len() < STATIC_INFO_BYTES {
        return Err(refused);
    }
    Ok(read_static(&answer))
}

fn read_static(answer: &[u8]) -> Static {
    const CLUSTERS: usize = 292;
    const TEXTURE_CLUSTERS: usize = 296;
    const MOST_CLUSTERS: usize = 32;
    const REGIONS: usize = 840;
    const REGION_BYTES: usize = 48;
    const MOST_REGIONS: u32 = 16;
    const MODULES: usize = 1708;
    const BYTES: usize = 1752;
    const NAME: core::ops::Range<usize> = 1820..1884;
    const APERTURE_ROOT: usize = 2088;
    const CLIENT: usize = 2152;
    let clusters = word(answer, CLUSTERS);
    let texture_clusters = (0..MOST_CLUSTERS)
        .filter(|cluster| clusters >> cluster & 1 != 0)
        .map(|cluster| word(answer, TEXTURE_CLUSTERS + cluster * 8 + 4).count_ones())
        .sum();
    let regions: Vec<Region> = (0..word(answer, REGIONS).min(MOST_REGIONS) as usize)
        .filter_map(|region| {
            let at = REGIONS + 8 + region * REGION_BYTES;
            let is_kept = wide(answer, at + 16) != 0;
            let [is_compressible, is_shown, is_protected] =
                [28, 29, 30].map(|flag| answer[at + flag] != 0);
            let is_ours = !is_kept && !is_protected && is_compressible && is_shown;
            is_ours.then(|| Region {
                start: wide(answer, at),
                end: wide(answer, at + 8).saturating_add(1),
            })
        })
        .collect();
    let last = regions.iter().map(|region| region.end).max();
    let name = answer[NAME].split(|&byte| byte == 0).next();
    Static {
        client: Client {
            root: word(answer, CLIENT),
            device: word(answer, CLIENT + 4),
            subdevice: word(answer, CLIENT + 8),
        },
        clusters: clusters.count_ones(),
        texture_clusters,
        warps: word(answer, MODULES + 12),
        threads: word(answer, MODULES + 16),
        bytes: wide(answer, BYTES).max(last.unwrap_or(0)),
        regions,
        name: String::from_utf8_lossy(name.unwrap_or(&[])).into_owned(),
        aperture_root: wide(answer, APERTURE_ROOT),
    }
}

/// An engine that channels run on: GSP-RM's number for it, and the list of channels it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Engine {
    pub number: u32,
    pub list: u32,
}

/// The numbers of the engine that draws and of the ones that copy.
pub const DRAWING_ENGINE: u32 = 1;
pub const COPY_ENGINES: core::ops::RangeInclusive<u32> = 9..=0x12;

impl Static {
    fn ask(
        &self,
        rm: &mut dyn Rm,
        asked: &'static str,
        command: u32,
        bytes: usize,
    ) -> Result<Vec<u8>, Refused> {
        let place = (self.client.subdevice, command);
        self.client.control(rm, asked, place, &vec![0; bytes])
    }

    /// The engines there are.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn engines(&self, rm: &mut dyn Rm) -> Result<Vec<Engine>, Refused> {
        const ENGINES: u32 = 0x2080_1112;
        const FIRST: usize = 12;
        const EACH: usize = 100;
        const MOST: u32 = 32;
        let bytes = FIRST + EACH * MOST as usize;
        let answer = self.ask(rm, "the engines", ENGINES, bytes)?;
        let count = word(&answer, 4).min(MOST) as usize;
        let engine = |place: usize| {
            let at = FIRST + place * EACH;
            Engine {
                number: word(&answer, at + 8),
                list: word(&answer, at + 12),
            }
        };
        Ok((0..count).map(engine).collect())
    }

    /// The bytes that a stopped copy may leave.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn method_bytes(&self, rm: &mut dyn Rm) -> Result<u32, Refused> {
        const METHOD_BYTES: u32 = 0x2080_2A08;
        let answer = self.ask(rm, "the size of a stopped copy", METHOD_BYTES, 4)?;
        Ok(word(&answer, 0))
    }

    /// The buffers that a channel's drawing state is kept in.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn context_buffers(&self, rm: &mut dyn Rm) -> Result<Vec<ContextBuffer>, Refused> {
        const CONTEXT_BUFFERS: u32 = 0x2080_0A32;
        const KINDS: usize = 25;
        const ENGINES: usize = 8;
        let bytes = KINDS * ENGINES * 8;
        let answer = self.ask(rm, "the sizes of contexts", CONTEXT_BUFFERS, bytes)?;
        Ok(ContextBuffer::all(|kind| word(&answer, kind * 8)))
    }

    /// The interrupts of an engine by its number among those that interrupt: one for what the
    /// engine waits for, and one for what programs asked to be told.
    ///
    /// # Errors
    /// When GSP-RM refuses.
    pub fn interrupts(&self, rm: &mut dyn Rm) -> Result<Vec<Interrupt>, Refused> {
        const INTERRUPTS: u32 = 0x2080_0A5C;
        const EACH: usize = 16;
        const MOST: u32 = 128;
        const BYTES: usize = 4 + EACH * MOST as usize + 16;
        let answer = self.ask(rm, "the interrupts", INTERRUPTS, BYTES)?;
        let count = word(&answer, 0).min(MOST) as usize;
        let interrupt = |place: usize| {
            let at = 4 + place * EACH;
            Interrupt {
                engine: word(&answer, at) & 0xFFFF,
                waited_for: word(&answer, at + 8),
                asked_for: word(&answer, at + 12),
            }
        };
        Ok((0..count).map(interrupt).collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interrupt {
    pub engine: u32,
    pub waited_for: u32,
    pub asked_for: u32,
}

/// A buffer of the drawing state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBuffer {
    /// GSP-RM's number for it.
    pub number: u16,
    pub bytes: u64,
    /// What its address for the GPU is a multiple of.
    pub alignment: u64,
    /// Whether all channels share one.
    pub is_shared: bool,
    /// Whether GSP-RM fills it.
    pub is_filled: bool,
    pub is_read_only: bool,
}

const REGISTER_MAP: u16 = 10;
const WHOLE_REGISTER_MAP: u16 = 11;

impl ContextBuffer {
    /// All that there are, by the bytes of each kind.
    fn all(bytes_of: impl Fn(usize) -> u32) -> Vec<Self> {
        const MAIN: u16 = 0;
        const ATTRIBUTES: u16 = 5;
        const HEADERS_BYTES: u64 = 64 * 4096;
        const KINDS: [(usize, u16, bool, bool, bool); 8] = [
            (0, MAIN, false, true, false),
            (16, 2, false, true, false),
            (17, 3, true, false, false),
            (13, 4, true, false, false),
            (19, ATTRIBUTES, true, false, false),
            (20, 6, true, false, false),
            (23, 9, true, true, false),
            (24, REGISTER_MAP, true, true, true),
        ];
        let mut all = Vec::new();
        for (kind, number, is_shared, is_filled, is_read_only) in KINDS {
            let mut bytes = u64::from(bytes_of(kind));
            if bytes == 0 {
                continue;
            }
            if number == MAIN {
                bytes = bytes.next_multiple_of(4096) + HEADERS_BYTES;
            }
            let page = match bytes {
                0x20_0000.. => 0x20_0000,
                0x1_0000.. => 0x1_0000,
                _ => 0x1000,
            };
            let alignment = match number {
                ATTRIBUTES => bytes.next_power_of_two(),
                _ => page,
            };
            let own = Self {
                number,
                bytes: bytes.next_multiple_of(4096),
                alignment,
                is_shared,
                is_filled,
                is_read_only,
            };
            all.push(own);
            if number == REGISTER_MAP {
                all.push(Self {
                    number: WHOLE_REGISTER_MAP,
                    ..own
                });
            }
        }
        all
    }

    /// Whether channels of programs have it: one map lets the driver's own do more.
    pub const fn is_for_programs(&self) -> bool {
        self.number != WHOLE_REGISTER_MAP
    }

    /// Whether the channel that fills the shared buffers for the first time sees it.
    pub const fn is_seen_at_first(&self) -> bool {
        self.number != REGISTER_MAP
    }
}

/// What GSP-RM says by itself when a channel stopped: the channel's number.
pub fn stopped_channel(message: &Message) -> Option<u32> {
    const CHANNEL_STOPPED: u32 = 0x1004;
    const BYTES: usize = 20;
    let is_whole = message.function == CHANNEL_STOPPED && message.payload.len() >= BYTES;
    is_whole.then(|| word(&message.payload, 4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_s_numbers_are_where_gsp_rm_has_them() {
        let own = ChannelPlaces {
            number: 19,
            class: 0xC56F,
            engine: DRAWING_ENGINE,
            list: 0xF0_0000_0000,
            entries: 4096,
            instance: 0x1_0000_1000,
            ends: 0x1_0000_0600,
            methods: (0x5000, 0x4000),
            is_own: false,
        };
        let bytes = own.parameters();
        assert_eq!(wide(&bytes, 8), 0xF0_0000_0000);
        assert_eq!(word(&bytes, 20), 3 << 8 | 2 << 12 | 1 << 21);
        assert_eq!(word(&bytes, 28), SPACE);
        assert_eq!(wide(&bytes, 168), 0x1_0000_0600);
        assert_eq!([word(&bytes, 184), word(&bytes, 188)], [2, 1]);
        assert_eq!(wide(&bytes, 216), 0x5000);
        assert_eq!([word(&bytes, 232), word(&bytes, 236)], [1, 0]);
        assert_eq!(word(&bytes, 244), 0b1_0100);
    }

    #[test]
    fn regions_that_are_kept_are_not_for_programs() {
        let mut answer = vec![0; STATIC_INFO_BYTES];
        put(&mut answer, 292, 0b101);
        put(&mut answer, 296 + 4, 0b111);
        put(&mut answer, 296 + 8 + 4, 0b1111);
        put(&mut answer, 296 + 16 + 4, 0b1);
        put(&mut answer, 840, 2);
        put_wide(&mut answer, 848 + 8, (8 << 30) - 1);
        answer[848 + 28..848 + 30].fill(1);
        put_wide(&mut answer, 848 + 48, 8 << 30);
        put_wide(&mut answer, 848 + 48 + 8, (9 << 30) - 1);
        put_wide(&mut answer, 848 + 48 + 16, 1 << 30);
        put_wide(&mut answer, 1752, 9 << 30);
        answer[1820..1824].copy_from_slice(b"AD\0x");
        put_wide(&mut answer, 2088, 0x1234_5000);
        put(&mut answer, 2152, 7);
        let own = read_static(&answer);
        assert_eq!((own.clusters, own.texture_clusters), (2, 4));
        let all = Region {
            start: 0,
            end: 8 << 30,
        };
        assert_eq!(own.regions, [all]);
        assert_eq!((own.bytes, own.name.as_str()), (9 << 30, "AD"));
        assert_eq!(own.aperture_root, 0x1234_5000);
        assert_eq!(own.client.root, 7);
    }

    #[test]
    fn contexts_have_a_buffer_of_each_kind_with_bytes() {
        let bytes = |kind: usize| match kind {
            0 => 0x1234,
            19 => 0x30_0000,
            24 => 0x8_0000,
            _ => 0,
        };
        let all = ContextBuffer::all(bytes);
        let numbers: Vec<u16> = all.iter().map(|own| own.number).collect();
        assert_eq!(numbers, [0, 5, 10, 11]);
        assert_eq!(all[0].bytes, 0x2000 + 0x4_0000);
        assert_eq!(all[1].alignment, 0x40_0000);
        assert!(all[2].is_shared && all[2].is_filled && all[2].is_read_only);
        assert!(!all[3].is_for_programs());
    }
}
