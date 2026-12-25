//! What programs and the kernel say to each other about GPUs, the same for all of them: the
//! calls on `/dev/gpu/<number>`, one device for each GPU, and on `/dev/gpu/none`, which has
//! memory and timelines to share but no GPU. Every opener has an address space of its own.
//!
//! A program gets memory and maps it for itself and for the GPU, at GPU addresses it chooses. It
//! writes the GPU's own commands there and submits where they are to a queue. A timeline is a
//! number that only grows: a submission waits until timelines have reached numbers and makes
//! others reach some when it is done. Memory and timelines go to other programs as files.
//!
//! The calls are `ioctl`s whose arguments are the structures here, all of whole words without
//! gaps, so that a call reads the same on every architecture. A handle is a number of the
//! opener's; zero is none.

#![cfg_attr(not(test), no_std)]

pub mod adreno;
pub mod amd;
pub mod apple;
pub mod intel;
pub mod mali;
pub mod nvidia;

/// The directory of the devices, and the name of the one without a GPU.
pub const DIRECTORY: &str = "/dev/gpu";
pub const NO_GPU: &str = "none";

/// The version of these calls.
pub const VERSION: u32 = 1;

const TYPE: u32 = b'G' as u32;
const WRITES: u32 = 1 << 30;
const READS: u32 = 2 << 30;

const fn call(number: u32, bytes: usize) -> u32 {
    WRITES | READS | (bytes as u32) << 16 | TYPE << 8 | number
}

/// A structure that is the argument of a call.
///
/// # Safety
/// Every pattern of bits is a value of it, and it has no bytes between its fields.
pub unsafe trait Argument: Copy {
    /// The number of its call.
    const CALL: u32;
}

macro_rules! arguments {
    ($($(#[$note:meta])* $number:literal $name:ident {
        $($(#[$field_note:meta])* $field:ident: $kind:ty,)*
    })*) => {
        $(
            $(#[$note])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq)]
            #[repr(C)]
            pub struct $name {
                $($(#[$field_note])* pub $field: $kind,)*
            }

            // SAFETY: its fields are whole numbers, or arrays of them, that fill it: a test checks.
            unsafe impl Argument for $name {
                const CALL: u32 = call($number, size_of::<$name>());
            }
        )*

        #[cfg(test)]
        const SIZES: &[(&str, usize, usize, u32)] = &[$(
            (
                stringify!($name),
                size_of::<$name>(),
                0 $(+ size_of::<$kind>())*,
                $name::CALL,
            ),
        )*];
    };
}

/// Which driver a GPU has.
pub mod driver {
    pub const NONE: u32 = 0;
    pub const INTEL: u32 = 1;
    pub const AMD: u32 = 2;
    pub const NVIDIA: u32 = 3;
    pub const ADRENO: u32 = 4;
    pub const MALI: u32 = 5;
    pub const APPLE: u32 = 6;
}

/// The bytes of a GPU's name.
pub const NAME_BYTES: usize = 64;
/// How many facts of its own a driver tells.
pub const FACTS: usize = 64;

/// Which work a queue takes. The first three are in this order in [`Info::queues`] too.
pub mod queue_kind {
    /// Drawing, and all that the others do.
    pub const DRAWING: u32 = 0;
    /// Compute shaders and copies.
    pub const COMPUTE: u32 = 1;
    pub const COPYING: u32 = 2;
    pub const DECODING: u32 = 3;
    pub const ENCODING: u32 = 4;
    pub const COUNT: usize = 5;
}

/// Where memory is.
pub mod placement {
    /// The GPU's own memory, if it has some.
    pub const LOCAL: u32 = 0;
    /// The GPU's own memory where the program can reach it too.
    pub const LOCAL_MAPPED: u32 = 1;
    /// The machine's memory, written by the program and read by the GPU: not cached for either.
    pub const UPLOAD: u32 = 2;
    /// The machine's memory, cached for the program.
    pub const READBACK: u32 = 3;
}

/// How memory is mapped for the GPU.
pub mod access {
    pub const READ: u32 = 1;
    pub const WRITE: u32 = 1 << 1;
    pub const EXECUTE: u32 = 1 << 2;
    /// The GPU keeps what it reads in step with other devices and the program.
    pub const COHERENT: u32 = 1 << 3;
    /// A mapping that reads zeros and drops writes, with no memory.
    pub const NOTHING: u32 = 1 << 4;
    /// The driver's own kind of page, eight bits from here on.
    pub const KIND_SHIFT: u32 = 24;
}

/// What became of a queue's work.
pub mod queue_state {
    pub const RUNNING: u32 = 0;
    /// The GPU stopped and was started again because of what this queue ran.
    pub const GUILTY: u32 = 1;
    /// The same, because of another's work.
    pub const INNOCENT: u32 = 2;
    /// The GPU is gone.
    pub const LOST: u32 = 3;
}

arguments! {
    /// What the GPU is.
    0x00 Info {
        version: u32,
        /// One of [`driver`].
        driver: u32,
        /// What PCI, or the machine's description, calls it.
        vendor: u32,
        device: u32,
        revision: u32,
        /// How many queues of each kind the GPU runs side by side.
        queues: [u32; queue_kind::COUNT],
        /// The bytes of the GPU's own memory, of what of it programs can reach, and of the
        /// machine's memory that it may use.
        local_bytes: u64,
        mapped_bytes: u64,
        shared_bytes: u64,
        /// The addresses a program may choose from.
        address_start: u64,
        address_end: u64,
        /// The least size, and boundary, of a mapping; the size with which the GPU is fastest.
        page_bytes: u32,
        large_page_bytes: u32,
        /// How often a second the GPU's clock ticks, and which bits of it count.
        clock_frequency: u64,
        clock_bits: u32,
        padding: u32,
        /// Where it is on PCI: domain, bus, device and function, eight bits each but the first.
        bus_place: u64,
        /// Numbers whose meaning is the driver's own module's.
        facts: [u32; FACTS],
        /// UTF-8, zeros at its end.
        name: [u8; NAME_BYTES],
    }

    /// Gets memory.
    0x01 CreateMemory {
        bytes: u64,
        /// One of [`placement`].
        placement: u32,
        /// Out: its handle.
        handle: u32,
        /// Out: the offset at which `mmap` maps it, or all ones where it can't.
        map_offset: u64,
    }

    /// Lets go of memory, a timeline or a queue.
    0x02 Close {
        handle: u32,
        padding: u32,
    }

    /// Maps memory for the GPU, or takes a mapping away where `handle` is zero and `access` isn't
    /// [`access::NOTHING`]. Work already submitted may still use what was there.
    0x03 Bind {
        handle: u32,
        /// Bits of [`access`].
        access: u32,
        offset: u64,
        bytes: u64,
        address: u64,
    }

    /// Makes a queue.
    0x04 CreateQueue {
        /// One of [`queue_kind`].
        kind: u32,
        /// From 0, for work that can wait, over 1, as most is, to 2; 3 asks for a permission.
        priority: u32,
        /// Out.
        handle: u32,
        padding: u32,
    }

    /// Hands a queue work.
    0x05 Submit {
        queue: u32,
        command_count: u32,
        wait_count: u32,
        signal_count: u32,
        /// The program's addresses of arrays of [`Commands`], [`Point`] and [`Point`].
        commands: u64,
        waits: u64,
        signals: u64,
    }

    /// Makes a timeline that is at `value`.
    0x06 CreateTimeline {
        value: u64,
        /// Out.
        handle: u32,
        padding: u32,
    }

    /// Makes a timeline reach a number, by the program itself.
    0x07 Signal {
        handle: u32,
        padding: u32,
        value: u64,
    }

    /// Waits until timelines have reached numbers.
    0x08 Wait {
        /// The program's address of an array of [`Point`].
        points: u64,
        count: u32,
        /// One for all of them, zero for any.
        waits_for_all: u32,
        /// When to give up, in nanoseconds of the monotonic clock.
        deadline: u64,
        /// Out: the first that was reached.
        reached: u32,
        padding: u32,
    }

    /// Reads where a timeline is.
    0x09 ReadTimeline {
        handle: u32,
        padding: u32,
        /// Out.
        value: u64,
    }

    /// Makes a file of memory or a timeline that another program can open.
    0x0A Export {
        handle: u32,
        /// Out.
        file: i32,
    }

    /// Opens such a file.
    0x0B Import {
        file: i32,
        /// Out.
        handle: u32,
        /// Out: the memory's bytes and the offset at which `mmap` maps it; zero for a timeline.
        bytes: u64,
        map_offset: u64,
    }

    /// Reads what became of a queue.
    0x0C ReadQueue {
        handle: u32,
        /// Out: one of [`queue_state`].
        state: u32,
        /// Out: the address the GPU couldn't reach, where that was why.
        fault_address: u64,
    }

    /// Reads the GPU's clock and the machine's together.
    0x0D ReadClocks {
        /// Out: ticks of the GPU, and nanoseconds of the monotonic clock.
        gpu: u64,
        machine: u64,
    }

    /// Says how much memory programs have now.
    0x0E ReadUse {
        /// Out: the bytes of the GPU's own and of the machine's memory in use by all programs,
        /// and by this opener.
        local: u64,
        shared: u64,
        own_local: u64,
        own_shared: u64,
    }
}

/// Commands to run: where they start, 64 bits, and how many bytes they have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Commands {
    pub address: u64,
    pub bytes: u32,
    /// The driver's own.
    pub flags: u32,
}

/// A number on a timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Point {
    pub handle: u32,
    pub padding: u32,
    pub value: u64,
}

/// The most of each that one submission or wait has.
pub const MOST_COMMANDS: u32 = 1024;
pub const MOST_POINTS: u32 = 256;

impl Info {
    /// Nothing known yet.
    pub const EMPTY: Self = Self {
        version: VERSION,
        driver: driver::NONE,
        vendor: 0,
        device: 0,
        revision: 0,
        queues: [0; queue_kind::COUNT],
        local_bytes: 0,
        mapped_bytes: 0,
        shared_bytes: 0,
        address_start: 0,
        address_end: 0,
        page_bytes: 4096,
        large_page_bytes: 4096,
        clock_frequency: 0,
        clock_bits: 64,
        padding: 0,
        bus_place: 0,
        facts: [0; FACTS],
        name: [0; NAME_BYTES],
    };

    /// Names the GPU.
    pub fn set_name(&mut self, name: &str) {
        self.name = [0; NAME_BYTES];
        let mut end = name.len().min(NAME_BYTES);
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        self.name[..end].copy_from_slice(&name.as_bytes()[..end]);
    }

    pub fn name(&self) -> &str {
        let end = self
            .name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(NAME_BYTES);
        core::str::from_utf8(&self.name[..end]).unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_have_no_gaps_and_calls_of_their_own() {
        for &(name, size, sum, own) in SIZES {
            assert_eq!(size, sum, "{name}");
            assert!(size.is_multiple_of(8), "{name}");
            assert_eq!(own >> 16 & 0x3FFF, size as u32, "{name}");
            let same = SIZES
                .iter()
                .filter(|(.., other)| other & 0xFF == own & 0xFF);
            assert_eq!(same.count(), 1, "{name}");
        }
        assert_eq!((size_of::<Commands>(), size_of::<Point>()), (16, 16));
    }

    #[test]
    fn a_name_that_is_too_long_ends_with_a_whole_character() {
        let mut info = Info::EMPTY;
        let long = "é".repeat(40);
        info.set_name(&long);
        assert_eq!(info.name(), "é".repeat(32));
        info.set_name("a GPU");
        assert_eq!(info.name(), "a GPU");
    }
}
