//! `/dev/gpu/<number>` and `/dev/gpu/none` (#240): the calls of `eggos-gpu-abi` on
//! [`crate::gpu::Client`], and `mmap` of the memory they give.

use super::Errno;
use super::descriptors::{FileKind, OpenFile, open_file_limit, open_flag};
use super::thread::LinuxThread;
use super::time;
use crate::gpu::{self, Client, Exported, GpuCallError, MAP_OFFSET_SHIFT, Moment, SharedMemory};
use crate::process::{LentFrames, Placement, Process};
use crate::regions::RegionError;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::mem::MaybeUninit;
use eggos_gpu_abi::{
    Argument, Bind, Close, Commands, CreateMemory, CreateQueue, CreateTimeline, Export, Import,
    Info, MOST_COMMANDS, MOST_POINTS, Point, ReadClocks, ReadQueue, ReadTimeline, ReadUse, Signal,
    Submit, Wait,
};
use eggos_hal::Platform;
use eggos_hal::paging::Attributes;

const NOT_MAPPED: u64 = u64::MAX;

fn errno(error: GpuCallError) -> Errno {
    match error {
        GpuCallError::Invalid => Errno::EINVAL,
        GpuCallError::NoMemory => Errno::ENOMEM,
        GpuCallError::NoHandle => Errno::ENOENT,
        GpuCallError::Lost => Errno::EIO,
        GpuCallError::NoGpu => Errno::ENODEV,
    }
}

/// Opens the device with this minor number.
///
/// # Errors
/// `ENXIO` where there is no such GPU, `ENOMEM` without memory for its address space.
pub fn open(minor: u32) -> Result<FileKind, Errno> {
    if minor == crate::vfs::devfs::NO_GPU_MINOR {
        let client = Client::open(None).map_err(errno)?;
        return Ok(FileKind::Gpu(client, None));
    }
    let own = gpu::gpu(minor as usize).ok_or(Errno::ENXIO)?;
    let client = Client::open(Some(own)).map_err(errno)?;
    Ok(FileKind::Gpu(client, Some(minor)))
}

/// A structure of whole numbers that programs and the kernel both have.
///
/// # Safety
/// Every pattern of bits is a value of it, and it has no bytes between its fields.
unsafe trait Plain: Copy {}

// SAFETY: every argument of a call promises the same.
unsafe impl<T: Argument> Plain for T {}
// SAFETY: 64, 32 and 32 bits.
unsafe impl Plain for Commands {}
// SAFETY: 32, 32 and 64 bits.
unsafe impl Plain for Point {}

fn read<P: Platform, T: Plain>(process: &Process<P>, address: u64) -> Result<T, Errno> {
    let mut own = MaybeUninit::<T>::zeroed();
    // SAFETY: the structure's own bytes, all zeros now, borrowed as long as they are written.
    let bytes =
        unsafe { core::slice::from_raw_parts_mut(own.as_mut_ptr().cast::<u8>(), size_of::<T>()) };
    process
        .read_user_memory(address, bytes)
        .map_err(|_| Errno::EFAULT)?;
    // SAFETY: every pattern of bits is a `T`.
    Ok(unsafe { own.assume_init() })
}

fn write<P: Platform, T: Plain>(process: &Process<P>, address: u64, own: &T) -> Result<u64, Errno> {
    // SAFETY: a `Plain` has no bytes between its fields, so all of them are initialised.
    let bytes = unsafe {
        core::slice::from_raw_parts(core::ptr::from_ref(own).cast::<u8>(), size_of::<T>())
    };
    process
        .write_user_memory(address, bytes)
        .map(|()| 0)
        .map_err(|_| Errno::EFAULT)
}

fn read_all<P: Platform, T: Plain>(
    process: &Process<P>,
    address: u64,
    count: u32,
    most: u32,
) -> Result<Vec<T>, Errno> {
    if count > most {
        return Err(Errno::EINVAL);
    }
    (0..u64::from(count))
        .map(|place| {
            let at = address
                .checked_add(place * size_of::<T>() as u64)
                .ok_or(Errno::EFAULT)?;
            read(process, at)
        })
        .collect()
}

fn moments<P: Platform>(
    process: &Process<P>,
    client: &Client,
    address: u64,
    count: u32,
) -> Result<Vec<Moment>, Errno> {
    read_all::<P, Point>(process, address, count, MOST_POINTS)?
        .into_iter()
        .map(|point| {
            Ok(Moment {
                timeline: client.timeline(point.handle).map_err(errno)?,
                value: point.value,
            })
        })
        .collect()
}

fn map_offset(handle: u32, memory: &SharedMemory) -> u64 {
    match memory.is_mappable() {
        true => u64::from(handle) << MAP_OFFSET_SHIFT,
        false => NOT_MAPPED,
    }
}

/// An `ioctl` on a GPU's device: `ENOTTY` for a call it doesn't know.
///
/// # Errors
/// As the call says; `EFAULT` for an argument that isn't the program's.
pub fn ioctl<P: Platform>(
    process: &Process<P>,
    thread: &LinuxThread,
    client: &Client,
    request: u64,
    address: u64,
) -> Result<u64, Errno> {
    match request as u32 {
        Info::CALL => write(process, address, &client.info()),
        CreateMemory::CALL => {
            let mut own: CreateMemory = read(process, address)?;
            let (handle, memory) = client
                .create_memory(own.bytes, own.placement)
                .map_err(errno)?;
            own.handle = handle;
            own.bytes = memory.bytes();
            own.map_offset = map_offset(handle, &memory);
            write(process, address, &own)
        }
        Close::CALL => {
            let own: Close = read(process, address)?;
            client.close::<P>(own.handle).map(|()| 0).map_err(errno)
        }
        Bind::CALL => {
            let own: Bind = read(process, address)?;
            client.bind(&own).map(|()| 0).map_err(errno)
        }
        CreateQueue::CALL => {
            let mut own: CreateQueue = read(process, address)?;
            own.handle = client.create_queue(own.kind, own.priority).map_err(errno)?;
            write(process, address, &own)
        }
        Submit::CALL => submit(process, client, &read(process, address)?),
        CreateTimeline::CALL => {
            let mut own: CreateTimeline = read(process, address)?;
            own.handle = client.create_timeline(own.value);
            write(process, address, &own)
        }
        Signal::CALL => {
            let own: Signal = read(process, address)?;
            let done = client.signal::<P>(own.handle, own.value);
            done.map(|()| 0).map_err(errno)
        }
        Wait::CALL => {
            let mut own: Wait = read(process, address)?;
            let moments = moments(process, client, own.points, own.count)?;
            if moments.is_empty() {
                return Ok(0);
            }
            let deadline = match own.deadline {
                u64::MAX => u64::MAX,
                nanoseconds => time::tick_at::<P>(nanoseconds),
            };
            let reached = gpu::wait::<P>(&moments, own.waits_for_all != 0, deadline)?;
            own.reached = reached as u32;
            write(process, address, &own)
        }
        ReadTimeline::CALL => {
            let mut own: ReadTimeline = read(process, address)?;
            own.value = client.timeline(own.handle).map_err(errno)?.value();
            write(process, address, &own)
        }
        Export::CALL => {
            let mut own: Export = read(process, address)?;
            let exported = client.export(own.handle).map_err(errno)?;
            let file = Arc::new(OpenFile::new(
                FileKind::GpuExport(exported),
                open_flag::RDWR,
            ));
            let limit = open_file_limit(process);
            let fd = thread.files().lock().open(file, true, limit)?;
            own.file = i32::try_from(fd).map_err(|_| Errno::EMFILE)?;
            write(process, address, &own)
        }
        Import::CALL => {
            let mut own: Import = read(process, address)?;
            let fd = u64::try_from(own.file).map_err(|_| Errno::EBADF)?;
            let file = thread.files().file(fd)?;
            let FileKind::GpuExport(exported) = file.kind() else {
                return Err(Errno::EINVAL);
            };
            own.handle = client.import(exported);
            (own.bytes, own.map_offset) = match exported {
                Exported::Memory(memory) => (memory.bytes(), map_offset(own.handle, memory)),
                Exported::Timeline(_) => (0, 0),
            };
            write(process, address, &own)
        }
        ReadQueue::CALL => {
            let mut own: ReadQueue = read(process, address)?;
            (own.state, own.fault_address) = client.queue_state(own.handle).map_err(errno)?;
            write(process, address, &own)
        }
        ReadClocks::CALL => {
            let own = ReadClocks {
                gpu: client.clock().map_err(errno)?,
                machine: time::monotonic_nanoseconds::<P>(),
            };
            write(process, address, &own)
        }
        ReadUse::CALL => {
            let [local, shared, own_local, own_shared] = client.memory_use();
            let own = ReadUse {
                local,
                shared,
                own_local,
                own_shared,
            };
            write(process, address, &own)
        }
        _ => Err(Errno::ENOTTY),
    }
}

fn submit<P: Platform>(process: &Process<P>, client: &Client, own: &Submit) -> Result<u64, Errno> {
    let commands: Vec<Commands> =
        read_all(process, own.commands, own.command_count, MOST_COMMANDS)?;
    let waits = moments(process, client, own.waits, own.wait_count)?;
    let signals = moments(process, client, own.signals, own.signal_count)?;
    client
        .submit::<P>(own.queue, commands, waits, signals)
        .map(|()| 0)
        .map_err(errno)
}

/// Maps the memory whose offset a call gave.
///
/// # Errors
/// `EINVAL` for an offset or a length that is no memory's.
pub fn map<P: Platform>(
    process: &Process<P>,
    client: &Client,
    placement: Placement,
    length: u64,
    attributes: Attributes,
    offset: u64,
) -> Result<u64, Errno> {
    if offset & ((1 << MAP_OFFSET_SHIFT) - 1) != 0 {
        return Err(Errno::EINVAL);
    }
    let handle = u32::try_from(offset >> MAP_OFFSET_SHIFT).map_err(|_| Errno::EINVAL)?;
    let memory = client.memory(handle).map_err(|_| Errno::EINVAL)?;
    map_memory(process, &memory, placement, length, attributes)
}

/// Maps memory from its first byte on.
///
/// # Errors
/// As for [`map`].
pub fn map_memory<P: Platform>(
    process: &Process<P>,
    memory: &Arc<SharedMemory>,
    placement: Placement,
    length: u64,
    attributes: Attributes,
) -> Result<u64, Errno> {
    if length > memory.bytes() || !memory.is_mappable() {
        return Err(Errno::EINVAL);
    }
    let frames = Arc::clone(memory) as Arc<dyn LentFrames>;
    process
        .map_lent_frames(placement, length, attributes, frames)
        .map_err(|error| match error {
            RegionError::Overlaps => Errno::EEXIST,
            RegionError::Invalid => Errno::EINVAL,
            RegionError::NotCovered
            | RegionError::NoRoom
            | RegionError::OutOfMemory
            | RegionError::NotWritable => Errno::ENOMEM,
        })
}
