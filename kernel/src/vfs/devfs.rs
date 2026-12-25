//! The device files (`/dev`, D127, D168): a read-only directory of character devices and links,
//! mounted on `/dev` at boot when the root file system has that directory. Opening a device
//! asks it for an open file description ([`crate::linux::files::openat`]).
//!
//! It holds Linux's memory devices `null`, `zero`, `full`, `random` and `urandom`
//! ([`crate::linux::memory_devices`]), `console` and `tty` (the console, and the caller's
//! controlling terminal, which is the console or none), the links `fd`, `stdin`, `stdout` and
//! `stderr` into `/proc/self/fd`, `window`, the window server's device (docs/windows.md), and
//! `agent`, the agent channel (D136, docs/mcp.md), only while a virtio console gave the kernel
//! one, the directory `shm`, which the boot mounts a memory file system on for POSIX shared
//! memory (`shm_open`, D169), and the pseudo-terminals (D187): `ptmx`, which makes one, and the
//! directory `pts`, which lists the program side of each one whose controlling side is open
//! ([`crate::linux::pseudo_terminal`]), and `__properties__`, Android's property area: a
//! read-only regular file of the kernel's property service ([`crate::linux::properties`], D188),
//! `android_log`, the Android log, a read-only regular file of records, and the directory
//! `socket` with `logdw`, the socket Android programs log to ([`crate::linux::android_log`]).
//! Each device has Linux's number and mode. The disks no file system holds are `vda` to `vdd`
//! (D192), by the place their driver installed them at: regular files of root's, as large as
//! the disk, read and written whole ([`crate::block::read_at`]); a mounted disk's file is
//! listed, but reading or writing it fails. `rtc0` is the real-time clock's device, a regular
//! file whose `ioctl`s read and set the clock and its alarm, on a machine with one
//! ([`crate::linux::rtc_device`], D194). The directory `dri` holds `renderD128`, the GPU's render node
//! ([`crate::linux::render_node`], D415), on a machine whose GPU takes 3D commands. `sound` is
//! the sound output, a regular file of root's that takes interleaved 16-bit stereo frames at
//! the device's rate, as much as the device has room for, and gives the sound server
//! `/dev/dsp`'s samples when read (D773, D776); `dsp` is OSS's sound device (D776).

use super::{
    Attributes, DirectoryEntry, FileSystem, Name, Node, NodeKind, Refused, StorageError, Usage,
    WriteAt, magic,
};
use crate::block::{self, MAX_DISKS, SECTOR_SIZE, WholeDiskError};
use crate::linux::{android_log, properties, pseudo_terminal};
use alloc::vec::Vec;
use core::fmt::Write;

const ROOT: u64 = 1;

/// The window server's node, its inode number on the device files' file system.
pub const WINDOW: u64 = 6;

/// The window server's device number (major, minor), from Linux's range for local use.
pub const WINDOW_DEVICE: (u32, u32) = (240, 0);

/// The agent channel's node.
pub const AGENT: u64 = 7;

/// The agent channel's device number (major, minor), next to the window server's.
pub const AGENT_DEVICE: (u32, u32) = (240, 1);

/// `/dev/null`'s device number.
pub const NULL_DEVICE: (u32, u32) = (1, 3);

/// `/dev/zero`'s device number.
pub const ZERO_DEVICE: (u32, u32) = (1, 5);

/// `/dev/full`'s device number.
pub const FULL_DEVICE: (u32, u32) = (1, 7);

/// `/dev/random`'s device number.
pub const RANDOM_DEVICE: (u32, u32) = (1, 8);

/// `/dev/urandom`'s device number.
pub const URANDOM_DEVICE: (u32, u32) = (1, 9);

/// `/dev/kmsg`'s device number (D224).
pub const KMSG_DEVICE: (u32, u32) = (1, 11);

/// `/dev/tty`'s device number: the caller's controlling terminal.
pub const TTY_DEVICE: (u32, u32) = (5, 0);

/// `/dev/console`'s device number.
pub const CONSOLE_DEVICE: (u32, u32) = (5, 1);

/// `/dev/ptmx`'s node.
pub const PTMX: u64 = 20;

/// `/dev/ptmx`'s device number: a new pseudo-terminal's controlling side.
pub const PTMX_DEVICE: (u32, u32) = (5, 2);

/// The major device number of `/dev/pts/<n>`, whose minor is `n`.
pub const PSEUDO_TERMINAL_MAJOR: u32 = 136;

const PTS: u64 = 21;

const FIRST_PSEUDO_TERMINAL: u64 = 0x100;

/// The node of `/dev/pts/<number>`.
pub const fn pseudo_terminal_node(number: u32) -> u64 {
    FIRST_PSEUDO_TERMINAL + number as u64
}

fn pseudo_terminal_of(node: u64) -> Option<u32> {
    let number = node.checked_sub(FIRST_PSEUDO_TERMINAL)?;
    (number < u64::from(pseudo_terminal::MAX_PSEUDO_TERMINALS)).then_some(number as u32)
}

fn pseudo_terminal_name(number: u32) -> Name {
    let mut text = NameText::default();
    let _ = write!(text, "{number}");
    Name::new(&text.bytes[..text.length])
}

#[derive(Default)]
struct NameText {
    bytes: [u8; 10],
    length: usize,
}

impl Write for NameText {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.length + text.len();
        let room = self
            .bytes
            .get_mut(self.length..end)
            .ok_or(core::fmt::Error)?;
        room.copy_from_slice(text.as_bytes());
        self.length = end;
        Ok(())
    }
}

fn parse_number(name: &[u8]) -> Option<u32> {
    if name.is_empty() || name.len() > 9 || (name.len() > 1 && name[0] == b'0') {
        return None;
    }
    name.iter().try_fold(0u32, |number, &digit| {
        digit
            .is_ascii_digit()
            .then(|| number * 10 + u32::from(digit - b'0'))
    })
}

const NULL: u64 = 8;

const ZERO: u64 = 9;

const FULL: u64 = 10;

const RANDOM: u64 = 11;

const URANDOM: u64 = 12;

const TTY: u64 = 13;

const CONSOLE: u64 = 14;

const FD: u64 = 15;

const STDIN: u64 = 16;

const STDOUT: u64 = 17;

const STDERR: u64 = 18;

const SHM: u64 = 19;

const PROPERTIES: u64 = 22;

const SOCKETS: u64 = 23;

const LOG_WRITER: u64 = 24;

const ANDROID_LOG: u64 = 25;

const DEVICE: (u32, u32) = (0, 5);

const FIRST_DISK: u64 = 0x1_0000;

const RTC: u64 = 30;

const KMSG: u64 = 31;

const DRI: u64 = 32;

/// `/dev/dri/renderD128`'s node: the GPU's render node (D415).
pub const RENDER_NODE: u64 = 33;

/// `/dev/dri/renderD128`'s device number: DRM's major and its first render minor.
pub const RENDER_NODE_DEVICE: (u32, u32) = (226, 128);

const RENDER_NODE_NAME: &[u8] = b"renderD128";

/// `/dev/sound`'s node: the sound output, which the sound server writes frames to (D773).
pub const SOUND: u64 = 34;

/// `/dev/dsp`'s node: OSS's sound device, for programs that play through it (D776).
pub const DSP: u64 = 35;

/// `/dev/dsp`'s device number, Linux's OSS major and its first `dsp` minor.
pub const DSP_DEVICE: (u32, u32) = (14, 3);

/// `/dev/gpu`, the directory of the GPUs that work for programs (#240).
const GPUS: u64 = 36;

/// `/dev/gpu/none`'s node: memory and timelines without a GPU.
pub const NO_GPU: u64 = 37;

const FIRST_GPU: u64 = 0x3_0000;
const MOST_GPUS: u64 = 64;

/// The major device number of the GPUs, whose minor is a GPU's number, and the minor of
/// `/dev/gpu/none`.
pub const GPU_MAJOR: u32 = 241;
pub const NO_GPU_MINOR: u32 = 255;

/// The node of `/dev/gpu/<number>`.
pub const fn gpu_node(number: usize) -> u64 {
    FIRST_GPU + number as u64
}

fn gpu_of(node: u64) -> Option<usize> {
    let number = node.checked_sub(FIRST_GPU).filter(|&own| own < MOST_GPUS)?;
    usize::try_from(number).ok()
}

fn gpu_name(number: usize) -> Name {
    let mut digits = [0; 3];
    let mut start = digits.len();
    let mut left = number;
    loop {
        start -= 1;
        digits[start] = b'0' + (left % 10) as u8;
        left /= 10;
        if left == 0 || start == 0 {
            break;
        }
    }
    Name::new(&digits[start..])
}

const FILES: [(&[u8], u64); 25] = [
    (eggos_android_properties::AREA_NAME, PROPERTIES),
    (b"agent", AGENT),
    (eggos_android_log::LOG_NAME, ANDROID_LOG),
    (b"console", CONSOLE),
    (b"dri", DRI),
    (b"dsp", DSP),
    (b"fd", FD),
    (b"full", FULL),
    (b"gpu", GPUS),
    (b"kmsg", KMSG),
    (b"null", NULL),
    (b"ptmx", PTMX),
    (b"pts", PTS),
    (b"random", RANDOM),
    (b"rtc0", RTC),
    (b"shm", SHM),
    (eggos_android_log::SOCKETS_NAME, SOCKETS),
    (b"sound", SOUND),
    (b"stderr", STDERR),
    (b"stdin", STDIN),
    (b"stdout", STDOUT),
    (b"tty", TTY),
    (b"urandom", URANDOM),
    (b"window", WINDOW),
    (b"zero", ZERO),
];

const LINKS: [(u64, &[u8]); 4] = [
    (FD, b"/proc/self/fd"),
    (STDIN, b"/proc/self/fd/0"),
    (STDOUT, b"/proc/self/fd/1"),
    (STDERR, b"/proc/self/fd/2"),
];

/// Whether `node` is `/dev/__properties__`, the property area.
pub fn is_property_area(node: Node) -> bool {
    node.file_system().device() == DEVICE && node.id() == PROPERTIES
}

/// Whether `node` is `/dev/socket/logdw`, Android's log socket, which the kernel takes
/// datagrams on itself.
pub fn is_log_writer(node: Node) -> bool {
    node.file_system().device() == DEVICE && node.id() == LOG_WRITER
}

/// Whether `node` is `/dev/rtc0`, the real-time clock device (D194).
pub fn is_rtc(node: Node) -> bool {
    node.file_system().device() == DEVICE && node.id() == RTC
}

/// The disk `node` is, as a block device (D562): its index among the disks.
pub fn disk_index(node: Node) -> Option<usize> {
    (node.file_system().device() == DEVICE)
        .then(|| disk_of(node.id()))
        .flatten()
}

/// Whether `node` is `/dev/android_log`, the Android log.
pub fn is_android_log(node: Node) -> bool {
    node.file_system().device() == DEVICE && node.id() == ANDROID_LOG
}

fn is_listed(node: u64) -> bool {
    match disk_of(node) {
        Some(index) => block::facts(index).present,
        None if node == RTC => crate::wall_clock::has_clock(),
        None if node == DRI => crate::rendering::is_present(),
        None if node == SOUND || node == DSP => crate::sound::is_present(),
        None => node != AGENT || crate::agent_channel::is_present(),
    }
}

fn disk_of(node: u64) -> Option<usize> {
    node.checked_sub(FIRST_DISK)
        .and_then(|index| usize::try_from(index).ok())
        .filter(|&index| index < MAX_DISKS)
}

const fn disk_node(index: usize) -> u64 {
    FIRST_DISK + index as u64
}

fn listed_disks() -> impl Iterator<Item = (Name, u64)> {
    (0..MAX_DISKS)
        .map(|index| (index, block::facts(index)))
        .filter(|(_, facts)| facts.present)
        .map(|(index, facts)| (Name::new(facts.name.as_bytes()), disk_node(index)))
}

fn refused(error: WholeDiskError) -> Refused {
    match error {
        WholeDiskError::Unavailable => Refused::Busy,
        WholeDiskError::ReadOnly => Refused::ReadOnly,
        WholeDiskError::Full => Refused::NoSpace,
        WholeDiskError::NoMemory | WholeDiskError::Device => Refused::Storage,
    }
}

fn listed() -> impl Iterator<Item = (Name, u64)> {
    FILES
        .iter()
        .filter(|(_, node)| is_listed(*node))
        .map(|&(name, node)| (Name::new(name), node))
        .chain(listed_disks())
}

fn link_of(node: u64) -> Option<&'static [u8]> {
    LINKS
        .iter()
        .find(|&&(link, _)| link == node)
        .map(|&(_, target)| target)
}

fn kind_of(node: u64) -> NodeKind {
    match node {
        ROOT | SHM | PTS | SOCKETS | DRI | GPUS => NodeKind::Directory,
        PROPERTIES | ANDROID_LOG | RTC | SOUND => NodeKind::Regular,
        _ if disk_of(node).is_some() => NodeKind::Regular,
        LOG_WRITER => NodeKind::Socket,
        _ if link_of(node).is_some() => NodeKind::SymbolicLink,
        _ => NodeKind::CharacterDevice,
    }
}

/// The device files' file system.
#[derive(Debug, Default)]
pub struct DeviceFiles;

impl FileSystem for DeviceFiles {
    fn root(&self) -> u64 {
        ROOT
    }

    fn device(&self) -> (u32, u32) {
        DEVICE
    }

    fn usage(&self) -> Usage {
        Usage::without_blocks(magic::TMPFS, true)
    }

    fn kind(&self, node: u64) -> NodeKind {
        kind_of(node)
    }

    fn attributes(&self, node: u64) -> Attributes {
        let directory = kind_of(node) == NodeKind::Directory;
        Attributes {
            kind: self.kind(node),
            permissions: match node {
                ROOT | PTS | SOCKETS | DRI | GPUS => 0o755,
                SHM => 0o1777,
                PROPERTIES | ANDROID_LOG => 0o444,
                LOG_WRITER => 0o222,
                AGENT | CONSOLE | RTC | SOUND => 0o600,
                KMSG => 0o644,
                _ if disk_of(node).is_some() => 0o600,
                _ if link_of(node).is_some() => 0o777,
                _ if pseudo_terminal_of(node).is_some() => 0o620,
                _ => 0o666,
            },
            file_id: node,
            links: if directory { 2 } else { 1 },
            owner: 0,
            group: 0,
            size: match (node, disk_of(node)) {
                (PROPERTIES, _) => properties::size(),
                (ANDROID_LOG, _) => android_log::size(),
                (SOUND, _) => 1 << 40,
                (_, Some(index)) => block::facts(index)
                    .sectors
                    .saturating_mul(SECTOR_SIZE as u64),
                _ => 0,
            },
            modified: 0,
        }
    }

    fn lookup(&self, directory: u64, name: &[u8]) -> Option<u64> {
        match directory {
            ROOT => listed()
                .find(|(file, _)| file.as_bytes() == name)
                .map(|(_, node)| node),
            PTS => parse_number(name)
                .filter(|&number| pseudo_terminal::is_listed(number))
                .map(pseudo_terminal_node),
            SOCKETS if name == eggos_android_log::WRITER_NAME => Some(LOG_WRITER),
            DRI if name == RENDER_NODE_NAME => Some(RENDER_NODE),
            GPUS if name == eggos_gpu_abi::NO_GPU.as_bytes() => Some(NO_GPU),
            GPUS => parse_number(name)
                .map(|number| number as usize)
                .filter(|&number| number < crate::gpu::count())
                .map(gpu_node),
            _ => None,
        }
    }

    fn parent(&self, node: u64) -> u64 {
        match (node, pseudo_terminal_of(node)) {
            (_, Some(_)) => PTS,
            (LOG_WRITER, None) => SOCKETS,
            (RENDER_NODE, None) => DRI,
            (NO_GPU, None) => GPUS,
            _ if gpu_of(node).is_some() => GPUS,
            (_, None) => ROOT,
        }
    }

    fn name(&self, node: u64) -> Name {
        if let Some(number) = pseudo_terminal_of(node) {
            return pseudo_terminal_name(number);
        }
        if node == LOG_WRITER {
            return Name::new(eggos_android_log::WRITER_NAME);
        }
        if node == RENDER_NODE {
            return Name::new(RENDER_NODE_NAME);
        }
        if node == NO_GPU {
            return Name::new(eggos_gpu_abi::NO_GPU.as_bytes());
        }
        if let Some(number) = gpu_of(node) {
            return gpu_name(number);
        }
        if let Some(index) = disk_of(node) {
            return Name::new(block::facts(index).name.as_bytes());
        }
        Name::new(
            FILES
                .iter()
                .find(|&&(_, file)| file == node)
                .map_or(&[][..], |(name, _)| name),
        )
    }

    fn read(&self, _node: u64, _offset: u64, _length: usize) -> &[u8] {
        &[]
    }

    fn copies_contents(&self) -> bool {
        true
    }

    fn read_into(&self, node: u64, offset: u64, buffer: &mut [u8]) -> Result<usize, StorageError> {
        if let Some(index) = disk_of(node) {
            return block::read_at(index, offset, buffer).map_err(|_| StorageError);
        }
        Ok(match node {
            SOUND => crate::sound::take_dsp(buffer),
            PROPERTIES => properties::read_into(offset, buffer),
            ANDROID_LOG => android_log::read_into(offset, buffer),
            _ => 0,
        })
    }

    fn is_node_writable(&self, node: u64) -> bool {
        node == RTC || node == SOUND || disk_of(node).is_some()
    }

    fn write(
        &self,
        node: u64,
        at: WriteAt,
        bytes: &[u8],
        _now: u64,
    ) -> Result<(usize, u64), Refused> {
        if node == SOUND {
            return Ok((crate::sound::write(bytes), 0));
        }
        let (Some(index), WriteAt::Offset(offset)) = (disk_of(node), at) else {
            return Err(Refused::ReadOnly);
        };
        let written = block::write_at(index, offset, bytes).map_err(refused)?;
        Ok((written, offset + written as u64))
    }

    fn sync(&self) -> Result<(), StorageError> {
        let mut result = Ok(());
        for index in (0..MAX_DISKS).filter(|&index| block::facts(index).present) {
            match block::flush(index) {
                Ok(()) | Err(WholeDiskError::Unavailable) => {}
                Err(_) => result = Err(StorageError),
            }
        }
        result
    }

    fn character_device(&self, node: u64) -> Option<(u32, u32)> {
        match node {
            WINDOW => Some(WINDOW_DEVICE),
            AGENT => Some(AGENT_DEVICE),
            NULL => Some(NULL_DEVICE),
            ZERO => Some(ZERO_DEVICE),
            FULL => Some(FULL_DEVICE),
            RANDOM => Some(RANDOM_DEVICE),
            URANDOM => Some(URANDOM_DEVICE),
            KMSG => Some(KMSG_DEVICE),
            RENDER_NODE => Some(RENDER_NODE_DEVICE),
            NO_GPU => Some((GPU_MAJOR, NO_GPU_MINOR)),
            _ if gpu_of(node).is_some() => gpu_of(node).map(|own| (GPU_MAJOR, own as u32)),
            DSP => Some(DSP_DEVICE),
            TTY => Some(TTY_DEVICE),
            CONSOLE => Some(CONSOLE_DEVICE),
            PTMX => Some(PTMX_DEVICE),
            _ => pseudo_terminal_of(node).map(|number| (PSEUDO_TERMINAL_MAJOR, number)),
        }
    }

    fn link_target(&self, node: u64, _caller: u32) -> Option<Vec<u8>> {
        link_of(node).map(<[u8]>::to_vec)
    }

    fn entry(&self, directory: u64, position: u64) -> Option<DirectoryEntry> {
        let position = usize::try_from(position).ok()?;
        match directory {
            ROOT => {
                let (name, node) = listed().nth(position)?;
                Some(DirectoryEntry {
                    name,
                    node,
                    kind: kind_of(node),
                })
            }
            PTS => {
                let number = pseudo_terminal::listed(position)?;
                Some(DirectoryEntry {
                    name: pseudo_terminal_name(number),
                    node: pseudo_terminal_node(number),
                    kind: NodeKind::CharacterDevice,
                })
            }
            SOCKETS if position == 0 => Some(DirectoryEntry {
                name: Name::new(eggos_android_log::WRITER_NAME),
                node: LOG_WRITER,
                kind: NodeKind::Socket,
            }),
            DRI if position == 0 => Some(DirectoryEntry {
                name: Name::new(RENDER_NODE_NAME),
                node: RENDER_NODE,
                kind: NodeKind::CharacterDevice,
            }),
            GPUS if position <= crate::gpu::count() => {
                let (name, node) = match position.checked_sub(1) {
                    None => (Name::new(eggos_gpu_abi::NO_GPU.as_bytes()), NO_GPU),
                    Some(number) => (gpu_name(number), gpu_node(number)),
                };
                Some(DirectoryEntry {
                    name,
                    node,
                    kind: NodeKind::CharacterDevice,
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(files: &DeviceFiles) -> Vec<Vec<u8>> {
        (0..)
            .map_while(|position| files.entry(ROOT, position))
            .map(|entry| entry.name.as_bytes().to_vec())
            .collect()
    }

    #[test]
    fn only_character_devices_have_device_numbers() {
        let files = DeviceFiles;
        let last = FIRST_PSEUDO_TERMINAL + u64::from(pseudo_terminal::MAX_PSEUDO_TERMINALS) + 8;
        for node in 0..last {
            if files.character_device(node).is_some() {
                assert_eq!(files.kind(node), NodeKind::CharacterDevice, "node {node}");
            }
        }
    }

    #[test]
    fn the_directory_lists_the_window_device_and_its_number() {
        let files = DeviceFiles;
        let _guard = crate::agent_channel::tests_lock();
        crate::agent_channel::uninstall();
        assert_eq!(files.lookup(ROOT, b"window"), Some(WINDOW));
        assert_eq!(files.lookup(ROOT, b"ttyS0"), None);
        assert_eq!(files.kind(WINDOW), NodeKind::CharacterDevice);
        assert_eq!(files.character_device(WINDOW), Some(WINDOW_DEVICE));
        assert_eq!(files.character_device(ROOT), None);
        assert_eq!(files.attributes(WINDOW).permissions, 0o666);
        assert_eq!(
            names(&files),
            [
                &b"__properties__"[..],
                b"android_log",
                b"console",
                b"fd",
                b"full",
                b"kmsg",
                b"null",
                b"ptmx",
                b"pts",
                b"random",
                b"shm",
                b"socket",
                b"stderr",
                b"stdin",
                b"stdout",
                b"tty",
                b"urandom",
                b"window",
                b"zero"
            ]
        );
    }

    #[test]
    fn the_memory_devices_and_terminals_have_linux_s_numbers_and_modes() {
        let files = DeviceFiles;
        for (name, device, permissions) in [
            (&b"null"[..], (1, 3), 0o666),
            (b"zero", (1, 5), 0o666),
            (b"full", (1, 7), 0o666),
            (b"random", (1, 8), 0o666),
            (b"urandom", (1, 9), 0o666),
            (b"kmsg", (1, 11), 0o644),
            (b"tty", (5, 0), 0o666),
            (b"console", (5, 1), 0o600),
            (b"ptmx", (5, 2), 0o666),
        ] {
            let node = files.lookup(ROOT, name).unwrap();
            assert_eq!(files.character_device(node), Some(device));
            assert_eq!(files.kind(node), NodeKind::CharacterDevice);
            assert_eq!(files.attributes(node).permissions, permissions);
            assert_eq!(files.name(node).as_bytes(), name);
        }
    }

    #[test]
    fn the_property_area_is_a_read_only_regular_file_of_root_s() {
        let files = DeviceFiles;
        let node = files.lookup(ROOT, b"__properties__").unwrap();
        assert_eq!(files.kind(node), NodeKind::Regular);
        assert_eq!(files.character_device(node), None);
        let attributes = files.attributes(node);
        assert_eq!(
            (attributes.permissions, attributes.owner, attributes.group),
            (0o444, 0, 0)
        );
        assert!(attributes.size >= eggos_android_properties::SMALLEST_AREA as u64);
        let mut header = [0; 16];
        assert_eq!(files.read_into(node, 0, &mut header).ok(), Some(16));
        assert_eq!(
            &header[8..12],
            &eggos_android_properties::MAGIC.to_ne_bytes()
        );
    }

    #[test]
    fn only_the_disks_and_the_clock_can_be_opened_for_writing() {
        let files = DeviceFiles;
        assert!(!files.is_writable());
        for index in 0..MAX_DISKS {
            assert!(files.is_node_writable(disk_node(index)));
        }
        assert!(files.is_node_writable(RTC));
        for node in [PROPERTIES, ANDROID_LOG, ROOT, SHM, WINDOW] {
            assert!(!files.is_node_writable(node));
        }
    }

    #[test]
    fn the_android_log_is_a_read_only_file_and_its_socket_is_in_the_socket_folder() {
        let files = DeviceFiles;
        let log = files.lookup(ROOT, b"android_log").unwrap();
        assert_eq!(files.kind(log), NodeKind::Regular);
        assert_eq!(files.attributes(log).permissions, 0o444);
        let sockets = files.lookup(ROOT, b"socket").unwrap();
        assert_eq!(files.kind(sockets), NodeKind::Directory);
        let writer = files.lookup(sockets, b"logdw").unwrap();
        assert_eq!(files.kind(writer), NodeKind::Socket);
        assert_eq!(files.attributes(writer).permissions, 0o222);
        assert_eq!(files.parent(writer), sockets);
        assert_eq!(files.name(writer).as_bytes(), b"logdw");
        assert_eq!(files.lookup(sockets, b"logdr"), None);
        let entry = files.entry(sockets, 0).unwrap();
        assert_eq!((entry.name.as_bytes(), entry.node), (&b"logdw"[..], writer));
        assert!(files.entry(sockets, 1).is_none());
    }

    #[test]
    fn the_render_node_is_drm_s_first_render_minor_in_dri() {
        let files = DeviceFiles;
        assert_eq!(files.kind(DRI), NodeKind::Directory);
        assert_eq!(files.lookup(DRI, b"renderD128"), Some(RENDER_NODE));
        assert_eq!(files.lookup(DRI, b"card0"), None);
        assert_eq!(files.parent(RENDER_NODE), DRI);
        assert_eq!(files.name(RENDER_NODE).as_bytes(), b"renderD128");
        assert_eq!(files.kind(RENDER_NODE), NodeKind::CharacterDevice);
        assert_eq!(files.character_device(RENDER_NODE), Some((226, 128)));
        assert_eq!(files.attributes(RENDER_NODE).permissions, 0o666);
        let entry = files.entry(DRI, 0).unwrap();
        assert_eq!(
            (entry.name.as_bytes(), entry.node),
            (&b"renderD128"[..], RENDER_NODE)
        );
        assert!(files.entry(DRI, 1).is_none());
    }

    #[test]
    fn gpus_are_listed_after_the_one_that_is_none() {
        let files = DeviceFiles;
        let gpus = files.lookup(ROOT, b"gpu").unwrap();
        assert_eq!(files.kind(gpus), NodeKind::Directory);
        let none = files.lookup(gpus, b"none").unwrap();
        assert_eq!(files.character_device(none), Some((241, 255)));
        assert_eq!(files.parent(none), gpus);
        let entry = files.entry(gpus, 0).unwrap();
        assert_eq!((entry.name.as_bytes(), entry.node), (&b"none"[..], none));
        assert_eq!(files.lookup(gpus, b"63"), None);
        assert_eq!(files.name(gpu_node(12)).as_bytes(), b"12");
        assert_eq!(files.parent(gpu_node(3)), gpus);
        assert_eq!(files.character_device(gpu_node(3)), Some((241, 3)));
    }

    #[test]
    fn pts_lists_numbers_by_name_and_finds_nothing_else() {
        let files = DeviceFiles;
        let pts = files.lookup(ROOT, b"pts").unwrap();
        assert_eq!(files.kind(pts), NodeKind::Directory);
        assert_eq!(files.attributes(pts).permissions, 0o755);
        for name in [&b"07"[..], b"x", b"", b"4294967296", b"64"] {
            assert_eq!(files.lookup(pts, name), None, "{name:?}");
        }
        assert_eq!(parse_number(b"0"), Some(0));
        assert_eq!(parse_number(b"63"), Some(63));
        assert_eq!(parse_number(b"6a"), None);
        let node = pseudo_terminal_node(12);
        assert_eq!(files.name(node).as_bytes(), b"12");
        assert_eq!(files.parent(node), pts);
        assert_eq!(files.kind(node), NodeKind::CharacterDevice);
        assert_eq!(files.character_device(node), Some((136, 12)));
        assert_eq!(files.attributes(node).permissions, 0o620);
        assert_eq!(pseudo_terminal_of(pseudo_terminal_node(64)), None);
    }

    #[test]
    fn the_standard_streams_are_links_into_proc_self_fd() {
        let files = DeviceFiles;
        for (name, target) in [
            (&b"fd"[..], &b"/proc/self/fd"[..]),
            (b"stdin", b"/proc/self/fd/0"),
            (b"stdout", b"/proc/self/fd/1"),
            (b"stderr", b"/proc/self/fd/2"),
        ] {
            let node = files.lookup(ROOT, name).unwrap();
            assert_eq!(files.kind(node), NodeKind::SymbolicLink);
            assert_eq!(files.link_target(node, 7), Some(target.to_vec()));
            assert_eq!(files.character_device(node), None);
            assert_eq!(files.attributes(node).permissions, 0o777);
        }
        assert_eq!(files.link_target(NULL, 7), None);
    }

    #[test]
    fn the_agent_channel_is_listed_only_while_there_is_one() {
        let files = DeviceFiles;
        let _guard = crate::agent_channel::tests_lock();
        crate::agent_channel::uninstall();
        assert_eq!(files.lookup(ROOT, b"agent"), None);
        assert!(!names(&files).contains(&b"agent".to_vec()));
        crate::agent_channel::install_fake();
        assert_eq!(files.lookup(ROOT, b"agent"), Some(AGENT));
        let entry = files.entry(ROOT, 1).unwrap();
        assert_eq!((entry.name.as_bytes(), entry.node), (&b"agent"[..], AGENT));
        assert_eq!(files.character_device(AGENT), Some(AGENT_DEVICE));
        assert_eq!(files.attributes(AGENT).permissions, 0o600);
        assert_eq!(files.name(AGENT).as_bytes(), b"agent");
        crate::agent_channel::uninstall();
    }
}
