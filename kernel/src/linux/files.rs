//! Files (D102): the calls that open, read, seek and list the file system's nodes (`openat`,
//! `open` on x86_64, `openat2` (D170), `read`, `readv` and `pread64` on regular files, `lseek`,
//! `getdents64`),
//! read a symbolic link (`readlinkat`, `readlink` on x86_64, D168), and the working directory
//! (`getcwd`, `chdir`, `fchdir`).
//!
//! Paths are copied from the program first, as Linux copies one before it looks anything up:
//! `EFAULT` if a byte up to the terminating NUL is not the program's memory, `ENAMETOOLONG`
//! if there is no NUL within `PATH_MAX` bytes. Then [`crate::vfs::resolve`] walks them: from
//! the root if absolute; otherwise from the working directory for `AT_FDCWD`, or from the
//! directory descriptor `dirfd` names (`EBADF` if it is not open, `ENOTDIR` if it is not a
//! directory). An absolute path ignores `dirfd`.
//!
//! The working directory belongs to the process: its threads share it ([`WorkingDirectory`],
//! held by each thread as its descriptor table is), and a thread started without
//! `CLONE_FS` gets a copy, as `fork` will.
//!
//! The only file system so far is the read-only initramfs, so opening for writing,
//! truncating or creating fails with `EROFS` as on a read-only Linux mount. A read copies
//! the file's bytes straight from the archive in the kernel image to the program's buffer.

use super::descriptors::{Descriptors, FileKind, OpenFile, Snapshot, open_file_limit, open_flag};
use super::memory_devices::MemoryDevice;
use super::stat::at;
use super::thread::LinuxThread;
use super::{Errno, MAX_RW_COUNT};
use crate::process::Process;
use crate::sync::LeafSpinLock;
use crate::vfs::{self, NAME_MAX, Node, NodeKind, PATH_MAX};
use alloc::sync::Arc;
use core::mem::MaybeUninit;
use eggos_hal::Platform;
use eggos_hal::memory::FRAME_SIZE;

/// A process's working directory, which the threads that share it each hold.
#[derive(Debug)]
pub struct WorkingDirectory(Arc<LeafSpinLock<Node>>);

impl WorkingDirectory {
    /// The root directory, a new process's working directory.
    pub fn at_root() -> Self {
        Self(Arc::new(LeafSpinLock::new_leaf(vfs::root())))
    }

    /// The same working directory, for a thread that shares it (`CLONE_FS`).
    pub fn share(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    /// A working directory of its own, starting where this one is.
    pub fn copy(&self) -> Self {
        Self(Arc::new(LeafSpinLock::new_leaf(self.get())))
    }

    /// The directory.
    #[inline]
    pub fn get(&self) -> Node {
        *self.0.lock()
    }

    /// Changes the directory to `directory`.
    pub fn set(&self, directory: Node) {
        *self.0.lock() = directory;
    }
}

/// The Linux error for a walk's error.
pub fn walk_error(error: vfs::Error) -> Errno {
    match error {
        vfs::Error::NotFound => Errno::ENOENT,
        vfs::Error::NotDirectory => Errno::ENOTDIR,
        vfs::Error::NameTooLong => Errno::ENAMETOOLONG,
        vfs::Error::TooManyLinks => Errno::ELOOP,
    }
}

const PATH_CHUNK: usize = 64;

/// A buffer for a path copied from a program ([`read_path`]): left uninitialized, so a short
/// path costs only the chunk it is read in.
pub type PathBuffer = MaybeUninit<[u8; PATH_MAX]>;

/// Copies the NUL-terminated path at `address` into `buffer` and returns it, without its NUL:
/// see the module documentation. Chunks never cross a page, so no byte past the NUL is read
/// from a page that may not exist.
pub fn read_path<'a, P: Platform>(
    process: &Process<P>,
    address: u64,
    buffer: &'a mut PathBuffer,
) -> Result<&'a [u8], Errno> {
    // SAFETY: `MaybeUninit<[u8; N]>` and `[MaybeUninit<u8>; N]` have the same layout, and
    // neither needs its bytes initialized.
    let bytes = unsafe { &mut *(buffer as *mut PathBuffer).cast::<[MaybeUninit<u8>; PATH_MAX]>() };
    let mut offset = 0;
    while offset < PATH_MAX {
        let at = address.checked_add(offset as u64).ok_or(Errno::EFAULT)?;
        let length = (PATH_MAX - offset)
            .min(PATH_CHUNK)
            .min((FRAME_SIZE - at % FRAME_SIZE) as usize);
        let chunk = &mut bytes[offset..offset + length];
        process
            .read_user_memory_uninit(at, chunk)
            .map_err(|_| Errno::EFAULT)?;
        // SAFETY: `read_user_memory_uninit` returned `Ok`, so it initialized every byte of
        // `chunk`.
        let chunk = unsafe { &*(chunk as *const [MaybeUninit<u8>] as *const [u8]) };
        if let Some(end) = chunk.iter().position(|&byte| byte == 0) {
            // SAFETY: this loop's reads initialized the first `offset + length` bytes of
            // `bytes`, and `end` is below `length`; the slice borrows `buffer` for as long as
            // it lives.
            return Ok(unsafe {
                core::slice::from_raw_parts(bytes.as_ptr().cast::<u8>(), offset + end)
            });
        }
        offset += length;
    }
    Err(Errno::ENAMETOOLONG)
}

/// The root and the directory a relative `path` starts from, given `dirfd`: see the module
/// documentation.
#[inline(always)]
pub fn starting_points(
    thread: &LinuxThread,
    dirfd: u64,
    path: &[u8],
) -> Result<(Node, Node), Errno> {
    let root = vfs::root();
    if path.first() == Some(&b'/') {
        return Ok((root, root));
    }
    if dirfd as u32 as i32 == at::FDCWD {
        return Ok((root, thread.working_directory().get()));
    }
    let file = thread.files().file(dirfd)?;
    match file.kind().node() {
        Some(node) if node.is_directory() => Ok((root, node)),
        _ => Err(Errno::ENOTDIR),
    }
}

/// What `dirfd` and the program's path at `path` name, the path not empty (`ENOENT` if it
/// is).
pub fn lookup<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    dirfd: u64,
    path: u64,
) -> Result<Node, Errno> {
    let mut buffer = PathBuffer::uninit();
    let path = read_path(process, path, &mut buffer)?;
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    let (root, start) = starting_points(thread, dirfd, path)?;
    vfs::resolve_as(root, start, path, process.id().get(), true).map_err(walk_error)
}

/// `openat(dirfd, path, flags, mode)`: opens what `dirfd` and `path` name and returns the
/// lowest free descriptor on it, close-on-exec with `O_CLOEXEC`. As Linux, in this order:
/// `EINVAL` for `O_CREAT` with `O_DIRECTORY`, and for `O_TMPFILE` without write access; the
/// path's errors (module documentation; `ENOENT` for an empty one); with `O_CREAT`, a missing
/// last component is `EROFS` if its directory exists (`EISDIR` for a path ending in `/`);
/// `O_TMPFILE` is `EROFS` in a directory, `ENOTDIR` elsewhere; `EEXIST` for `O_CREAT` with
/// `O_EXCL`; `EISDIR` for a directory with `O_CREAT` or write access; `ENOTDIR` for anything
/// else with `O_DIRECTORY`; `EROFS` for a regular file opened for writing or with `O_TRUNC`;
/// `EMFILE` when every descriptor below the open-file limit is taken. `O_PATH` opens a
/// location only, ignoring the other flags but `O_CLOEXEC`, `O_DIRECTORY` and `O_NOFOLLOW`.
/// A character device (`/dev`, D127) opens its device, `ENXIO` when no driver serves it
/// (`/dev/tty` without a controlling terminal, D168). A
/// socket file (D138) is `ENXIO`, as on Linux: `connect` reaches its socket.
/// A `/proc/<pid>/fd/<n>` link to an end of a pipe opens that pipe again, its reading end for
/// `O_RDONLY` and its writing end for `O_WRONLY`, as Linux's "magic" links do (D173,
/// [`super::pipe::reopen`]); the other links in `/proc` are followed by their text.
/// A symbolic link is followed (D168), unless `O_NOFOLLOW` asks not to for the last component:
/// then it is `ELOOP`, or the link itself with `O_PATH`; `O_NONBLOCK` and `O_APPEND` are
/// kept as status flags, and the other flags (`O_NOCTTY`, `O_LARGEFILE`, `O_SYNC`, ...) are
/// ignored. `mode` matters only to a file created.
pub fn openat<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    dirfd: u64,
    path: u64,
    flags: u64,
    mode: u64,
) -> Result<u64, Errno> {
    open(process, thread, dirfd, path, flags, mode, Links::All)
}

/// `openat2`'s `resolve` flags (`RESOLVE_*`).
pub mod resolve {
    /// Do not cross a mount point.
    pub const NO_XDEV: u64 = 0x01;
    /// Follow no "magic" link (`/proc`'s links to open files): EggOS's `/proc` links are
    /// followed by their text as any link, so there are none to refuse.
    pub const NO_MAGICLINKS: u64 = 0x02;
    /// Follow no symbolic link anywhere in the path: `ELOOP`.
    pub const NO_SYMLINKS: u64 = 0x04;
    /// Stay beneath the starting directory.
    pub const BENEATH: u64 = 0x08;
    /// Walk as if the starting directory were the root.
    pub const IN_ROOT: u64 = 0x10;
    /// Only answer from what is cached, else `EAGAIN`.
    pub const CACHED: u64 = 0x20;
    /// Every flag Linux knows.
    pub const ALL: u64 = NO_XDEV | NO_MAGICLINKS | NO_SYMLINKS | BENEATH | IN_ROOT | CACHED;
}

/// The size of `struct open_how` (`OPEN_HOW_SIZE_VER0`).
pub const OPEN_HOW_SIZE: u64 = 24;

/// `openat2(dirfd, path, how, size)`: [`openat`] with its flags, mode and `resolve` flags in
/// the `struct open_how` at `how`, `size` bytes, extensible as Linux's (D170). As Linux:
/// `EINVAL` for a `size` below 24, `E2BIG` for one above a page or with bytes past 24 that are
/// not zero, `EFAULT`, `EINVAL` for flags above 32 bits, a mode without `O_CREAT` or
/// `O_TMPFILE` or with bits above `07777`, or an unknown `resolve` flag. `RESOLVE_NO_SYMLINKS`
/// refuses every symbolic link with `ELOOP` (a last one with `O_PATH | O_NOFOLLOW` is opened
/// as a location), and it and `RESOLVE_NO_MAGICLINKS` refuse reopening a pipe through its
/// `/proc/<pid>/fd` link, the one magic link (D173), with `ELOOP`;
/// `RESOLVE_CACHED` is `EAGAIN` (nothing is answered from a cache alone), and `RESOLVE_BENEATH`,
/// `RESOLVE_IN_ROOT` and `RESOLVE_NO_XDEV` are `EINVAL` until they are walked.
pub fn openat2<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    dirfd: u64,
    path: u64,
    how: u64,
    size: u64,
) -> Result<u64, Errno> {
    if size < OPEN_HOW_SIZE {
        return Err(Errno::EINVAL);
    }
    if size > FRAME_SIZE {
        return Err(Errno::E2BIG);
    }
    let mut bytes = [0u8; OPEN_HOW_SIZE as usize];
    process
        .read_user_memory(how, &mut bytes)
        .map_err(|_| Errno::EFAULT)?;
    let mut rest = OPEN_HOW_SIZE;
    let mut chunk = [0u8; 64];
    while rest < size {
        let length = (size - rest).min(chunk.len() as u64) as usize;
        let at = how.checked_add(rest).ok_or(Errno::EFAULT)?;
        process
            .read_user_memory(at, &mut chunk[..length])
            .map_err(|_| Errno::EFAULT)?;
        if chunk[..length].iter().any(|&byte| byte != 0) {
            return Err(Errno::E2BIG);
        }
        rest += length as u64;
    }
    let field = |at: usize| u64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap());
    let (flags, mode, walk) = (field(0), field(8), field(16));
    let creates = flags as u32 & open_flag::CREAT != 0
        || flags as u32 & open_flag::TMPFILE == open_flag::TMPFILE;
    if flags >> 32 != 0 || mode & !0o7777 != 0 || (mode != 0 && !creates) {
        return Err(Errno::EINVAL);
    }
    if walk & !resolve::ALL != 0 {
        return Err(Errno::EINVAL);
    }
    if walk & resolve::CACHED != 0 {
        return Err(Errno::EAGAIN);
    }
    if walk & (resolve::BENEATH | resolve::IN_ROOT | resolve::NO_XDEV) != 0 {
        return Err(Errno::EINVAL);
    }
    let links = if walk & resolve::NO_SYMLINKS != 0 {
        Links::None
    } else if walk & resolve::NO_MAGICLINKS != 0 {
        Links::NotMagic
    } else {
        Links::All
    };
    open(process, thread, dirfd, path, flags, mode, links)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Links {
    All,
    NotMagic,
    None,
}

#[inline(always)]
fn open<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    dirfd: u64,
    path: u64,
    flags: u64,
    mode: u64,
    links: Links,
) -> Result<u64, Errno> {
    let links_allowed = links != Links::None;
    let flags = flags as u32;
    let only_path = flags & open_flag::PATH != 0;
    let writes = flags & open_flag::ACCMODE != open_flag::RDONLY;
    if !only_path {
        if flags & open_flag::CREAT != 0 && flags & open_flag::DIRECTORY != 0 {
            return Err(Errno::EINVAL);
        }
        let tmpfile = open_flag::TMPFILE & !open_flag::DIRECTORY;
        if flags & tmpfile != 0
            && (flags & (open_flag::TMPFILE | open_flag::CREAT) != open_flag::TMPFILE || !writes)
        {
            return Err(Errno::EINVAL);
        }
    }
    let mut buffer = PathBuffer::uninit();
    let path = read_path(process, path, &mut buffer)?;
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    let (root, start) = starting_points(thread, dirfd, path)?;
    let caller = process.id().get();
    let follow_last = flags & open_flag::NOFOLLOW == 0;
    let mut created = false;
    let found = vfs::resolve_with_kind(root, start, path, caller, follow_last, links_allowed);
    let (node, kind) = match found {
        Ok(found) => found,
        Err(vfs::Error::NotFound) if !only_path && flags & open_flag::CREAT != 0 => {
            let created_file = super::file_changes::create_file::<P>(
                root,
                start,
                path,
                mode,
                caller,
                links_allowed,
                super::file_changes::umask_of(process),
            );
            match created_file {
                Ok(node) => {
                    created = true;
                    super::file_changes::give_to_creator(process, node);
                    (node, node.kind())
                }
                Err(Errno::EROFS) => return Err(creation_error(caller, root, start, path)),
                Err(error) => return Err(error),
            }
        }
        Err(error) => {
            let magic_allowed = links == Links::All;
            return reopen_described(
                process,
                thread,
                (root, start, path),
                flags,
                error,
                magic_allowed,
            );
        }
    };
    let directory = kind == NodeKind::Directory;
    let file_kind = if only_path {
        if flags & open_flag::DIRECTORY != 0 && !directory {
            return Err(Errno::ENOTDIR);
        }
        FileKind::Path(node)
    } else if flags & open_flag::TMPFILE == open_flag::TMPFILE {
        return Err(match directory {
            true => Errno::EROFS,
            false => Errno::ENOTDIR,
        });
    } else {
        if !created
            && flags & (open_flag::CREAT | open_flag::EXCL) == open_flag::CREAT | open_flag::EXCL
        {
            return Err(Errno::EEXIST);
        }
        if directory && (flags & (open_flag::CREAT | open_flag::TRUNC) != 0 || writes) {
            return Err(Errno::EISDIR);
        }
        if flags & open_flag::DIRECTORY != 0 && !directory {
            return Err(Errno::ENOTDIR);
        }
        if kind == NodeKind::SymbolicLink {
            return Err(Errno::ELOOP);
        }
        let device = match kind {
            NodeKind::CharacterDevice => node.character_device(),
            _ => None,
        };
        if let Some(device) = device {
            open_device(process, node, device, flags)?
        } else if kind == NodeKind::Socket {
            return Err(Errno::ENXIO);
        } else {
            if !directory && (writes || flags & open_flag::TRUNC != 0) {
                super::file_changes::truncate_on_open::<P>(node, flags)?;
            }
            if !directory {
                super::leases::opened(node, process.id().get(), writes);
            }
            if let Some(target) = node.guarded_by_process()
                && !super::ptrace::may_read(process, target)
            {
                return Err(Errno::EACCES);
            }
            super::inotify::changed(node, super::inotify::mask::OPEN);
            match (directory, node.generate().map_err(|_| Errno::EIO)?) {
                (true, _) => FileKind::Directory(node),
                (false, Some(bytes)) => FileKind::Snapshot(Snapshot { node, bytes }),
                (false, None) => FileKind::Regular(node),
            }
        }
    };
    let status = match only_path {
        true => open_flag::PATH,
        false => flags,
    };
    let file = Arc::new(OpenFile::new(file_kind, status));
    let limit = open_file_limit(process);
    let close_on_exec = flags & open_flag::CLOEXEC != 0;
    let opened = thread
        .files()
        .lock()
        .open(Arc::clone(&file), close_on_exec, limit);
    drop(file);
    Ok(u64::from(opened?))
}

#[cold]
fn reopen_described<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    (root, start, path): (Node, Node, &[u8]),
    flags: u32,
    error: vfs::Error,
    magic_allowed: bool,
) -> Result<u64, Errno> {
    let follows = flags & (open_flag::PATH | open_flag::NOFOLLOW) == 0;
    let described = match error {
        vfs::Error::NotFound if follows => {
            vfs::resolve_as(root, start, path, process.id().get(), false)
                .ok()
                .and_then(|node| super::proc::described_file(node, process))
        }
        _ => None,
    };
    let Some(described) = described else {
        return Err(walk_error(error));
    };
    let described = match described {
        Err(_) if !magic_allowed => return Err(Errno::ELOOP),
        described => described?,
    };
    let FileKind::Pipe(end) = described.kind() else {
        return Err(walk_error(error));
    };
    if !magic_allowed {
        return Err(Errno::ELOOP);
    }
    let file = super::pipe::reopen(end, flags)?;
    let limit = open_file_limit(process);
    let close_on_exec = flags & open_flag::CLOEXEC != 0;
    let opened = thread
        .files()
        .lock()
        .open(Arc::clone(&file), close_on_exec, limit);
    drop(file);
    drop(described);
    Ok(u64::from(opened?))
}

fn open_device<P: Platform>(
    process: &Process<P>,
    node: Node,
    device: (u32, u32),
    flags: u32,
) -> Result<FileKind, Errno> {
    use super::process_table::{TABLE, Terminal};
    use super::pseudo_terminal;
    use crate::vfs::devfs;
    match device {
        devfs::WINDOW_DEVICE => super::window::open::<P>(process.id().get()),
        devfs::RENDER_NODE_DEVICE => super::render_node::open::<P>(),
        (devfs::GPU_MAJOR, number) => super::gpu_device::open(number),
        devfs::AGENT_DEVICE => super::agent_channel::open(process),
        devfs::CONSOLE_DEVICE => Ok(FileKind::Console),
        devfs::PTMX_DEVICE => pseudo_terminal::open_controlling_side::<P>(),
        (devfs::PSEUDO_TERMINAL_MAJOR, number) => {
            pseudo_terminal::open_program_side(process, number, flags)
        }
        devfs::TTY_DEVICE => {
            let caller = process.id().get();
            let controlling = TABLE.lock().controlling_terminal_of(caller);
            match controlling {
                Some(Terminal::Console) => Ok(FileKind::Console),
                Some(Terminal::Pseudo(number)) => {
                    pseudo_terminal::open_program_side(process, number, flags | open_flag::NOCTTY)
                }
                None => Err(Errno::ENXIO),
            }
        }
        devfs::DSP_DEVICE => match crate::sound::dsp_open() {
            true => Ok(FileKind::MemoryDevice(MemoryDevice::Sound, node)),
            false => Err(Errno::EBUSY),
        },
        device => match MemoryDevice::of(device) {
            Some(memory_device) => Ok(FileKind::MemoryDevice(memory_device, node)),
            None => Err(Errno::ENXIO),
        },
    }
}

#[cold]
fn creation_error(caller: u32, root: Node, start: Node, path: &[u8]) -> Errno {
    let end = path
        .iter()
        .rposition(|&byte| byte != b'/')
        .map_or(0, |at| at + 1);
    let Some((directory, name)) = vfs::split_last(&path[..end]) else {
        return Errno::ENOENT;
    };
    match vfs::resolve_as(root, start, directory, caller, true) {
        Ok(_) if name.len() > NAME_MAX => Errno::ENAMETOOLONG,
        Ok(directory) if directory.is_directory() && end < path.len() => Errno::EISDIR,
        Ok(directory) if directory.is_directory() => Errno::EROFS,
        Ok(_) => Errno::ENOTDIR,
        Err(error) => walk_error(error),
    }
}

/// `readlinkat(dirfd, path, buffer, size)`: copies the target of the symbolic link `dirfd` and
/// `path` name, the last component not followed, to `buffer`, at most `size` bytes and no NUL,
/// and returns how many (D168; `readlink` on x86_64 from the working directory). As Linux, in
/// this order: `EINVAL` for a `size` (an `int`) that is not positive; the path's errors (module
/// documentation), an empty one naming `dirfd`'s own file (`ENOENT` for `AT_FDCWD`); `EINVAL`
/// for anything but a symbolic link; `ENOENT` for a link that names nothing now (`/proc/<pid>/exe`
/// of a program the kernel built); `EFAULT` if `buffer` is not the program's writable memory.
pub fn readlinkat<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    dirfd: u64,
    path: u64,
    buffer: u64,
    size: u64,
) -> Result<u64, Errno> {
    if size as i32 <= 0 {
        return Err(Errno::EINVAL);
    }
    let caller = process.id().get();
    let mut path_buffer = PathBuffer::uninit();
    let path = read_path(process, path, &mut path_buffer)?;
    let node = if path.is_empty() {
        if dirfd as u32 as i32 == at::FDCWD {
            return Err(Errno::ENOENT);
        }
        let file = thread.files().file(dirfd)?;
        file.kind().node().ok_or(Errno::EINVAL)?
    } else {
        let (root, start) = starting_points(thread, dirfd, path)?;
        vfs::resolve_as(root, start, path, caller, false).map_err(walk_error)?
    };
    if node.kind() != NodeKind::SymbolicLink {
        return Err(Errno::EINVAL);
    }
    if let Some(owner) = node.guarded_by_process()
        && !super::ptrace::may_read(process, owner)
    {
        return Err(Errno::EACCES);
    }
    let target = node.link_target(caller).ok_or(Errno::ENOENT)?;
    let length = target.len().min(size as u32 as usize);
    process
        .write_user_memory(buffer, &target[..length])
        .map_err(|_| Errno::EFAULT)?;
    Ok(length as u64)
}

/// What a regular file's reads take: a node's contents, or those made when it was opened.
#[derive(Debug, Clone, Copy)]
pub enum Contents<'a> {
    /// What [`Node::read`] gives.
    Node(Node),
    /// These bytes ([`FileKind::Snapshot`]).
    Bytes(&'a [u8]),
}

impl<'a> Contents<'a> {
    /// The contents of what `kind` names, if it is a regular file.
    pub fn of(kind: &'a FileKind) -> Option<Self> {
        match kind {
            FileKind::Regular(node) => Some(Self::Node(*node)),
            FileKind::Snapshot(snapshot) => Some(Self::Bytes(&snapshot.bytes)),
            _ => None,
        }
    }

    #[inline]
    fn read(self, offset: u64, length: usize) -> &'a [u8] {
        match self {
            Self::Node(node) => node.read(offset, length),
            Self::Bytes(bytes) => {
                let start =
                    usize::try_from(offset).map_or(bytes.len(), |start| start.min(bytes.len()));
                &bytes[start..bytes.len().min(start.saturating_add(length))]
            }
        }
    }

    fn size(self) -> u64 {
        match self {
            Self::Node(node) => node.attributes().size,
            Self::Bytes(bytes) => bytes.len() as u64,
        }
    }
}

/// Copies up to `count` bytes of a regular file's `contents` from `offset` to the program's memory at
/// `address`, a range that ends within user space, and returns how many it copied: 0 at the
/// end of the file; fewer than asked at its end or at a byte that is not the program's
/// writable memory; `EFAULT` if that is the first. Chunks never cross a page of the program's,
/// so the count is exact.
pub fn copy_out<P: Platform>(
    process: &Process<P>,
    contents: Contents<'_>,
    offset: u64,
    address: u64,
    count: u64,
) -> Result<u64, Errno> {
    let count = count.min(MAX_RW_COUNT);
    if let Contents::Node(node) = contents
        && node.file_system().copies_contents()
    {
        return copy_out_through_buffer(process, node, offset, address, count);
    }
    let mut copied = 0;
    while copied < count {
        let at = address + copied;
        let page_left = FRAME_SIZE - at % FRAME_SIZE;
        let bytes = contents.read(offset + copied, (count - copied).min(page_left) as usize);
        if bytes.is_empty() {
            break;
        }
        if process.write_user_memory(at, bytes).is_err() {
            return match copied {
                0 => Err(Errno::EFAULT),
                _ => Ok(copied),
            };
        }
        copied += bytes.len() as u64;
    }
    Ok(copied)
}

#[inline(never)]
fn copy_out_through_buffer<P: Platform>(
    process: &Process<P>,
    node: Node,
    offset: u64,
    address: u64,
    count: u64,
) -> Result<u64, Errno> {
    let mut chunk = [0u8; FRAME_SIZE as usize];
    let mut copied = 0;
    while copied < count {
        let at = address + copied;
        let wanted = (count - copied).min(FRAME_SIZE - at % FRAME_SIZE) as usize;
        let length =
            match node
                .file_system()
                .read_into(node.id(), offset + copied, &mut chunk[..wanted])
            {
                Ok(0) => break,
                Ok(length) => length,
                Err(_) if copied > 0 => break,
                Err(_) => return Err(Errno::EIO),
            };
        crate::vfs::shared_pages::read_over(node, offset + copied, &mut chunk[..length]);
        if process.write_user_memory(at, &chunk[..length]).is_err() {
            return match copied {
                0 => Err(Errno::EFAULT),
                _ => Ok(copied),
            };
        }
        copied += length as u64;
    }
    if copied > 0 {
        note_read::<P>(node);
    }
    Ok(copied)
}

/// Reads regular file `node` through `file`, its open file description, into the buffers
/// `buffers` lists (base, length), from the description's offset, which moves past what was
/// read: `read` and `readv`. Two calls on one description never read the same bytes: if
/// another moved the offset meanwhile, the read is done again from where it moved to. As
/// Linux: `EFAULT` if nothing could be copied.
pub fn read_regular<P: Platform>(
    process: &Process<P>,
    file: &OpenFile,
    contents: Contents<'_>,
    buffers: impl Iterator<Item = (u64, u64)> + Clone,
) -> Result<u64, Errno> {
    loop {
        let offset = file.offset();
        let mut total = 0;
        for (base, length) in buffers.clone() {
            let length = length.min(MAX_RW_COUNT - total);
            let copied = match copy_out(process, contents, offset + total, base, length) {
                Ok(copied) => copied,
                Err(_) if total > 0 => break,
                Err(error) => return Err(error),
            };
            total += copied;
            if copied < length {
                break;
            }
        }
        if file.move_offset(offset, offset + total) {
            return Ok(total);
        }
    }
}

/// `posix_fadvise`'s advice (`POSIX_FADV_*`), as `fadvise64` takes it.
pub mod advice {
    /// The last advice Linux knows: `POSIX_FADV_NOREUSE`; 0 (`NORMAL`) to it are valid.
    pub const NOREUSE: u64 = 5;
}

/// `fadvise64(fd, offset, length, advice)` (D176): how a program will read a file. EggOS reads
/// file pages when they are first used and keeps no read-ahead to tune, so every valid advice
/// is taken and changes nothing, as Linux's own answer for files it does not cache. As Linux:
/// `EBADF` unless `fd` is open, `ESPIPE` for a pipe, `EINVAL` for a negative length, an
/// unknown advice or a file with no pages (a socket, an event file).
pub fn fadvise64(files: &Descriptors, fd: u64, length: u64, wanted: u64) -> Result<u64, Errno> {
    let file = files.file(fd)?;
    match file.kind() {
        FileKind::Pipe(_) => Err(Errno::ESPIPE),
        FileKind::Socket(_) | FileKind::InetSocket(_) | FileKind::Event(_) => Err(Errno::EINVAL),
        _ if (length as i64) < 0 || wanted > advice::NOREUSE => Err(Errno::EINVAL),
        _ => Ok(0),
    }
}

/// `pread64(fd, buffer, count, offset)`: reads what descriptor `fd` names from `offset`
/// without moving the description's offset. As Linux, in this order: `EINVAL` for a negative
/// offset, `EBADF` unless `fd` is open for reading, `ESPIPE` for the console, `EFAULT` if the
/// buffer does not end within user space, `EISDIR` for a directory, `EFAULT` if nothing could
/// be copied.
pub fn pread64<P: Platform>(
    process: &Process<P>,
    files: &Descriptors,
    fd: u64,
    buffer: u64,
    count: u64,
    offset: u64,
) -> Result<u64, Errno> {
    if (offset as i64) < 0 {
        return Err(Errno::EINVAL);
    }
    let file = files.file(fd)?;
    if !file.is_readable() || matches!(file.kind(), FileKind::Path(_)) {
        return Err(Errno::EBADF);
    }
    if matches!(
        file.kind(),
        FileKind::Console
            | FileKind::PseudoTerminal(_)
            | FileKind::Pipe(_)
            | FileKind::Socket(_)
            | FileKind::InetSocket(_)
            | FileKind::Event(_)
    ) {
        return Err(Errno::ESPIPE);
    }
    if !super::ends_in_user_space::<P>(buffer, count) {
        return Err(Errno::EFAULT);
    }
    if let FileKind::MemoryFile(memory) = file.kind() {
        return super::memfd::pread(process, memory, buffer, count.min(MAX_RW_COUNT), offset);
    }
    if let FileKind::MemoryDevice(device, _) = file.kind() {
        let nonblocking = file.status_flags() & open_flag::NONBLOCK != 0;
        let buffers = core::iter::once((buffer, count));
        return super::memory_devices::read(process, *device, nonblocking, buffers);
    }
    match Contents::of(file.kind()) {
        Some(contents) => copy_out(process, contents, offset, buffer, count),
        None => Err(Errno::EISDIR),
    }
}

/// `lseek`'s `whence` values (`SEEK_*`).
pub mod whence {
    /// From the start.
    pub const SET: u32 = 0;
    /// From the current offset.
    pub const CURRENT: u32 = 1;
    /// From the end.
    pub const END: u32 = 2;
    /// To the next data at or after the offset.
    pub const DATA: u32 = 3;
    /// To the next hole at or after the offset: the end, for a file without holes.
    pub const HOLE: u32 = 4;
}

/// `lseek(fd, offset, whence)` on `file`, which names a node: moves its offset and returns
/// it. As Linux: `EINVAL` for an unknown `whence` or a negative result; for a directory only
/// `SEEK_SET` and `SEEK_CUR` (positions `getdents64` gave), `EINVAL` otherwise; `ENXIO` for
/// `SEEK_DATA` or `SEEK_HOLE` at or past the end; `EBADF` for an `O_PATH` descriptor.
pub fn lseek_node(file: &OpenFile, offset: u64, whence: u64) -> Result<u64, Errno> {
    let (size, directory) = match file.kind() {
        FileKind::Directory(node) => (node.attributes().size, true),
        FileKind::MemoryFile(memory) => (memory.size(), false),
        kind => match Contents::of(kind) {
            Some(contents) => (contents.size(), false),
            None => return Err(Errno::EBADF),
        },
    };
    let offset = offset as i64;
    let size = size as i64;
    let current = file.offset() as i64;
    let target = match whence as u32 {
        whence::SET => Some(offset),
        whence::CURRENT => current.checked_add(offset),
        whence::END if !directory => size.checked_add(offset),
        whence::DATA | whence::HOLE if !directory => {
            if offset < 0 {
                return Err(Errno::EINVAL);
            }
            if offset >= size {
                return Err(Errno::ENXIO);
            }
            Some(match whence as u32 {
                whence::DATA => offset,
                _ => size,
            })
        }
        _ => return Err(Errno::EINVAL),
    };
    match target {
        Some(target) if target >= 0 => {
            file.set_offset(target as u64);
            Ok(target as u64)
        }
        _ => Err(Errno::EINVAL),
    }
}

/// A directory entry's type (`d_type`): a character device.
pub const DT_CHR: u8 = 2;
/// A directory entry's type (`d_type`): a directory.
pub const DT_DIR: u8 = 4;
/// A directory entry's type (`d_type`): a regular file.
pub const DT_REG: u8 = 8;
/// A directory entry's type (`d_type`): a symbolic link.
pub const DT_LNK: u8 = 10;
/// A directory entry's type (`d_type`): a socket.
pub const DT_SOCK: u8 = 12;

/// The size of a `struct linux_dirent64` before its name: inode, next offset, record length
/// and type.
pub const DIRENT_HEADER_SIZE: usize = 19;

/// Writes one `struct linux_dirent64` to the start of `buffer` (inode `inode`, `next` the
/// offset of the entry after it, type `kind`, `name` with its NUL, padded to 8 bytes) and
/// returns its length; `None` if it does not fit.
pub fn pack_dirent(
    buffer: &mut [u8],
    inode: u64,
    next: u64,
    kind: u8,
    name: &[u8],
) -> Option<usize> {
    let length = dirent_length(name);
    let record = buffer.get_mut(..length)?;
    record[0..8].copy_from_slice(&inode.to_ne_bytes());
    record[8..16].copy_from_slice(&next.to_ne_bytes());
    record[16..18].copy_from_slice(&(length as u16).to_ne_bytes());
    record[18] = kind;
    record[DIRENT_HEADER_SIZE..DIRENT_HEADER_SIZE + name.len()].copy_from_slice(name);
    record[DIRENT_HEADER_SIZE + name.len()..].fill(0);
    Some(length)
}

const DIRENT_CHUNK: usize = 512;

fn directory_entry(directory: Node, position: u64) -> Option<(u64, u8, vfs::Name)> {
    match position {
        0 => Some((directory.attributes().file_id, DT_DIR, vfs::Name::new(b"."))),
        1 => Some((
            directory.parent().attributes().file_id,
            DT_DIR,
            vfs::Name::new(b".."),
        )),
        _ => {
            let (name, node, kind) = directory.entry(position - 2)?;
            let kind = match kind {
                NodeKind::Directory => DT_DIR,
                NodeKind::Regular => DT_REG,
                NodeKind::CharacterDevice => DT_CHR,
                NodeKind::Socket => DT_SOCK,
                NodeKind::SymbolicLink => DT_LNK,
            };
            Some((node.attributes().file_id, kind, name))
        }
    }
}

/// `getdents64(fd, entries, count)` on `file`, descriptor `fd`'s: writes as many of the
/// directory's entries from the description's offset (a position: `.` is 0, `..` 1) as fit
/// in `count` bytes at `entries`, moves the offset past them and returns how many bytes it
/// wrote: 0 at the end. As Linux: `EBADF` for an `O_PATH` descriptor, `ENOTDIR` for anything
/// but a directory, `EFAULT` if the buffer does not end within user space, `EINVAL` if the
/// next entry does not fit, `EFAULT` if nothing could be copied. `count` is an `unsigned
/// int`.
pub fn getdents64<P: Platform>(
    process: &Process<P>,
    file: &OpenFile,
    entries: u64,
    count: u64,
) -> Result<u64, Errno> {
    let directory = match file.kind() {
        FileKind::Directory(node) => *node,
        FileKind::Path(_) => return Err(Errno::EBADF),
        _ => return Err(Errno::ENOTDIR),
    };
    let count = u64::from(count as u32);
    if !super::ends_in_user_space::<P>(entries, count) {
        return Err(Errno::EFAULT);
    }
    let mut chunk = [0u8; DIRENT_CHUNK];
    let start = file.offset();
    let mut position = start;
    let mut chunk_start = start;
    let mut written = 0u64;
    let mut gathered = 0;
    let mut failed = false;
    while let Some((inode, kind, name)) = directory_entry(directory, position) {
        let name = name.as_bytes();
        let length = dirent_length(name);
        if written + (gathered + length) as u64 > count {
            break;
        }
        if gathered + length > DIRENT_CHUNK {
            if process
                .write_user_memory(entries + written, &chunk[..gathered])
                .is_err()
            {
                failed = true;
                break;
            }
            written += gathered as u64;
            gathered = 0;
            chunk_start = position;
        }
        gathered += pack_dirent(&mut chunk[gathered..], inode, position + 1, kind, name)
            .expect("a chunk holds the longest entry");
        position += 1;
    }
    if !failed && gathered > 0 {
        match process.write_user_memory(entries + written, &chunk[..gathered]) {
            Ok(()) => written += gathered as u64,
            Err(_) => failed = true,
        }
    }
    if failed {
        position = chunk_start;
    }
    if written == 0 {
        if failed {
            return Err(Errno::EFAULT);
        }
        if directory_entry(directory, position).is_some() {
            return Err(Errno::EINVAL);
        }
    }
    file.set_offset(position);
    Ok(written)
}

fn dirent_length(name: &[u8]) -> usize {
    (DIRENT_HEADER_SIZE + name.len() + 1).next_multiple_of(8)
}

/// `getcwd(buffer, size)`: writes the working directory's absolute path with its NUL to
/// `buffer` and returns its length, NUL included. As Linux: `ERANGE` if `size` bytes are
/// too few, `EFAULT` if the buffer is not the program's writable memory.
pub fn getcwd<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    buffer: u64,
    size: u64,
) -> Result<u64, Errno> {
    let mut path = [0u8; PATH_MAX];
    let directory = thread.working_directory().get();
    let start = directory
        .path_into(&mut path[..PATH_MAX - 1])
        .ok_or(Errno::ENAMETOOLONG)?;
    let length = PATH_MAX - start;
    if length as u64 > size {
        return Err(Errno::ERANGE);
    }
    process
        .write_user_memory(buffer, &path[start..])
        .map_err(|_| Errno::EFAULT)?;
    Ok(length as u64)
}

/// `chdir(path)`: makes what `path` names the working directory. As Linux: the path's errors
/// (module documentation), then `ENOTDIR` if it is not a directory.
pub fn chdir<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    path: u64,
) -> Result<u64, Errno> {
    let node = lookup(process, thread, at::FDCWD as u64, path)?;
    change_directory(thread, node)
}

/// `fchdir(fd)`: makes the directory descriptor `fd` names the working directory. As Linux:
/// `EBADF` if `fd` is not open, `ENOTDIR` if it is not a directory.
pub fn fchdir(thread: &LinuxThread, fd: u64) -> Result<u64, Errno> {
    let file = thread.files().file(fd)?;
    let node = file.kind().node().ok_or(Errno::ENOTDIR)?;
    change_directory(thread, node)
}

fn change_directory(thread: &LinuxThread, node: Node) -> Result<u64, Errno> {
    if !node.is_directory() {
        return Err(Errno::ENOTDIR);
    }
    thread.working_directory().set(node);
    Ok(0)
}

/// Moves `node`'s access time for a read as its mount asks (D534, D562): `relatime` by
/// default, never under `noatime`, on every read under `strictatime`.
pub fn note_read<P: Platform>(node: Node) {
    let now = super::file_changes::now::<P>();
    match vfs::access_times(node) {
        vfs::AccessTimes::Never => {}
        vfs::AccessTimes::Relative => node.file_system().note_read(node.id(), now),
        vfs::AccessTimes::Strict => {
            let _ = node.file_system().set_accessed(node.id(), now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirents_are_packed_with_their_header_name_nul_and_padding() {
        let mut buffer = [0xffu8; 64];
        assert_eq!(
            pack_dirent(&mut buffer, 7, 3, DT_REG, b"hostname"),
            Some(32)
        );
        assert_eq!(u64::from_ne_bytes(buffer[0..8].try_into().unwrap()), 7);
        assert_eq!(u64::from_ne_bytes(buffer[8..16].try_into().unwrap()), 3);
        assert_eq!(u16::from_ne_bytes([buffer[16], buffer[17]]), 32);
        assert_eq!(buffer[18], DT_REG);
        assert_eq!(&buffer[19..27], b"hostname");
        assert!(buffer[27..32].iter().all(|&byte| byte == 0));
        assert_eq!(buffer[32], 0xff);
        assert_eq!(pack_dirent(&mut buffer, 1, 1, DT_DIR, b"."), Some(24));
        assert_eq!(pack_dirent(&mut buffer[..23], 1, 1, DT_DIR, b"."), None);
        let longest = [b'n'; NAME_MAX];
        let mut large = [0u8; DIRENT_CHUNK];
        assert_eq!(pack_dirent(&mut large, 1, 1, DT_REG, &longest), Some(280));
    }
}
