//! The kernel's side of a GPU, as `eggos-gpu-abi` says it.

use crate::driver::{GpuError, Memory, MemoryPlace, Moment, Timeline};
use crate::system::{File, Lock, System, SystemError};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::{
    self as abi, Argument, Bind, Close, Commands, CreateMemory, CreateQueue, CreateTimeline,
    Export, Import, Info, Point, ReadClocks, ReadQueue, ReadTimeline, ReadUse, Signal, Submit,
    Wait, placement, queue_state,
};

/// An open device.
pub struct Kernel {
    system: Arc<dyn System>,
    file: File,
    info: Info,
    /// The GPU addresses nobody has, as starts and ends.
    addresses: Lock<Addresses>,
}

impl core::fmt::Debug for Kernel {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Kernel")
            .field("name", &self.info.name())
            .finish_non_exhaustive()
    }
}

/// Ranges that are free, by where they start.
#[derive(Debug, Default)]
pub(crate) struct Addresses {
    free: BTreeMap<u64, u64>,
}

impl Addresses {
    pub(crate) fn of(start: u64, end: u64) -> Self {
        Self {
            free: BTreeMap::from([(start, end)]),
        }
    }

    /// The lowest free range of `bytes` bytes at a multiple of `alignment`.
    pub(crate) fn take(&mut self, bytes: u64, alignment: u64) -> Option<u64> {
        let (from, end, start) = self.free.iter().find_map(|(&from, &end)| {
            let start = from.checked_next_multiple_of(alignment)?;
            (start.checked_add(bytes)? <= end).then_some((from, end, start))
        })?;
        self.free.remove(&from);
        if from < start {
            self.free.insert(from, start);
        }
        if start + bytes < end {
            self.free.insert(start + bytes, end);
        }
        Some(start)
    }

    pub(crate) fn give_back(&mut self, start: u64, bytes: u64) {
        let (mut start, mut end) = (start, start + bytes);
        if let Some(after) = self.free.remove(&end) {
            end = after;
        }
        if let Some((&before, &before_end)) = self.free.range(..start).next_back()
            && before_end == start
        {
            self.free.remove(&before);
            start = before;
        }
        self.free.insert(start, end);
    }
}

/// What a [`crate::driver::Driver`] does alike whose memory has one address and needs no
/// notice taken of it.
macro_rules! memory_calls {
    () => {
        fn import(
            &self,
            file: $crate::system::File,
            _bytes: u64,
        ) -> Result<$crate::driver::Memory, $crate::driver::GpuError> {
            let memory = self.kernel.import(file)?;
            let access = eggos_gpu_abi::access::READ | eggos_gpu_abi::access::WRITE;
            self.kernel.place(memory, access)
        }

        fn reserve(&self, bytes: u64) -> Result<u64, $crate::driver::GpuError> {
            self.kernel.reserve_empty(bytes)
        }

        fn bind(
            &self,
            address: u64,
            bytes: u64,
            memory: Option<(&$crate::driver::Memory, u64)>,
        ) -> Result<(), $crate::driver::GpuError> {
            self.kernel.bind_part(address, bytes, memory)
        }
    };
}
pub(crate) use memory_calls;

/// The parts of a driver that only hand on to the kernel, for one whose lists are `$list` with
/// their `calls`.
macro_rules! kernel_calls {
    ($list:ty) => {
        fn export(
            &self,
            memory: &$crate::driver::Memory,
        ) -> Result<$crate::system::File, $crate::driver::GpuError> {
            self.kernel.export(memory.handle)
        }

        fn create_queue(
            &self,
            queue_kind: u32,
            priority: u32,
        ) -> Result<$crate::driver::Queue, $crate::driver::GpuError> {
            let queue = self.kernel.create_queue(queue_kind, priority);
            queue.map($crate::driver::Queue)
        }

        fn close_queue(&self, queue: $crate::driver::Queue) {
            self.kernel.close(queue.0);
        }

        fn submit(
            &self,
            queue: $crate::driver::Queue,
            commands: &[&$crate::driver::Native],
            waits: &[$crate::driver::Moment],
            signals: &[$crate::driver::Moment],
        ) -> Result<(), $crate::driver::GpuError> {
            let mut calls = alloc::vec::Vec::new();
            for native in commands {
                let list =
                    native
                        .downcast_ref::<$list>()
                        .ok_or($crate::driver::GpuError::Invalid(
                            "a list of another driver",
                        ))?;
                calls.extend_from_slice(&list.calls);
            }
            self.kernel.submit(queue.0, &calls, waits, signals)
        }

        fn create_timeline(
            &self,
            value: u64,
        ) -> Result<$crate::driver::Timeline, $crate::driver::GpuError> {
            self.kernel.create_timeline(value)
        }

        fn close_timeline(&self, timeline: $crate::driver::Timeline) {
            self.kernel.close(timeline.0);
        }

        fn read_timeline(
            &self,
            timeline: $crate::driver::Timeline,
        ) -> Result<u64, $crate::driver::GpuError> {
            self.kernel.read_timeline(timeline)
        }

        fn signal(&self, moment: $crate::driver::Moment) -> Result<(), $crate::driver::GpuError> {
            self.kernel.signal(moment)
        }

        fn wait(
            &self,
            moments: &[$crate::driver::Moment],
            for_all: bool,
            deadline: u64,
        ) -> Result<(), $crate::driver::GpuError> {
            self.kernel.wait(moments, for_all, deadline)
        }

        fn export_timeline(
            &self,
            timeline: $crate::driver::Timeline,
        ) -> Result<$crate::system::File, $crate::driver::GpuError> {
            self.kernel.export(timeline.0)
        }

        fn import_timeline(
            &self,
            file: $crate::system::File,
        ) -> Result<$crate::driver::Timeline, $crate::driver::GpuError> {
            self.kernel.import_timeline(file)
        }

        fn clocks(&self) -> Result<[u64; 2], $crate::driver::GpuError> {
            self.kernel.clocks()
        }

        fn memory_use(&self) -> [u64; 2] {
            self.kernel.memory_use()
        }
    };
}
pub(crate) use kernel_calls;

/// What the addresses that programs fill piece by piece are multiples of, and the least piece.
const EMPTY_ALIGNMENT: u64 = 64 << 10;
const PAGE: u64 = 4096;

/// The names of the devices there are: each GPU, by number.
pub fn devices(system: &dyn System) -> Vec<String> {
    let mut names = system.names(abi::DIRECTORY);
    names.retain(|name| name != abi::NO_GPU);
    names.sort_unstable();
    names
}

impl Kernel {
    /// Opens a device by its name in the directory of GPUs.
    ///
    /// # Errors
    /// When there is none of that name, or the kernel speaks another version.
    pub fn open(system: Arc<dyn System>, name: &str) -> Result<Self, GpuError> {
        let file = system.open(&format!("{}/{name}", abi::DIRECTORY))?;
        let mut info = Info::EMPTY;
        let answer = control(&*system, file, &mut info);
        if answer.is_err() || info.version != abi::VERSION {
            system.close(file);
            answer?;
            return Err(GpuError::Unsupported("a kernel of another version"));
        }
        let addresses = Addresses::of(info.address_start, info.address_end);
        Ok(Self {
            system,
            file,
            info,
            addresses: Lock::new(addresses),
        })
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    pub fn system(&self) -> &Arc<dyn System> {
        &self.system
    }

    pub fn fact(&self, place: usize) -> u32 {
        self.info.facts[place]
    }

    fn call<T: Argument>(&self, argument: &mut T) -> Result<(), SystemError> {
        control(&*self.system, self.file, argument)
    }

    /// Gets memory and maps it for the program where that is possible, but not for the GPU.
    pub fn create_memory(&self, bytes: u64, place: MemoryPlace) -> Result<Memory, GpuError> {
        let page = u64::from(self.info.page_bytes);
        let bytes = bytes.max(1).next_multiple_of(page);
        let mut made = CreateMemory {
            bytes,
            placement: match place {
                MemoryPlace::Local => placement::LOCAL,
                MemoryPlace::LocalMapped => placement::LOCAL_MAPPED,
                MemoryPlace::Upload | MemoryPlace::Tables => placement::UPLOAD,
                MemoryPlace::Readback => placement::READBACK,
            },
            handle: 0,
            map_offset: 0,
        };
        self.call(&mut made)?;
        self.mapped(made.handle, bytes, place, made.map_offset)
    }

    fn mapped(
        &self,
        handle: u32,
        bytes: u64,
        place: MemoryPlace,
        map_offset: u64,
    ) -> Result<Memory, GpuError> {
        let pointer = match map_offset {
            u64::MAX => core::ptr::null_mut(),
            offset => match self.system.map(self.file, offset, bytes as usize) {
                Ok(pointer) => pointer,
                Err(error) => {
                    self.close(handle);
                    return Err(error.into());
                }
            },
        };
        Ok(Memory {
            handle,
            place,
            bytes,
            address: 0,
            pointer,
        })
    }

    /// Gets memory at an address for the GPU as well.
    pub fn allocate(
        &self,
        bytes: u64,
        place: MemoryPlace,
        access: u32,
    ) -> Result<Memory, GpuError> {
        let memory = self.create_memory(bytes, place)?;
        self.place(memory, access)
    }

    /// Gives memory an address for the GPU.
    pub fn place(&self, mut memory: Memory, access: u32) -> Result<Memory, GpuError> {
        let large = u64::from(self.info.large_page_bytes);
        let alignment = match memory.bytes >= large {
            true => large,
            false => u64::from(self.info.page_bytes),
        };
        let placed = self.reserve(memory.bytes, alignment).and_then(|address| {
            self.bind(address, memory.bytes, memory.handle, 0, access)?;
            Ok(address)
        });
        match placed {
            Ok(address) => {
                memory.address = address;
                Ok(memory)
            }
            Err(error) => {
                self.free(&memory);
                Err(error)
            }
        }
    }

    pub fn free(&self, memory: &Memory) {
        if memory.address != 0 {
            let _ = self.bind(memory.address, memory.bytes, 0, 0, 0);
            self.release(memory.address, memory.bytes);
        }
        self.free_unplaced(memory);
    }

    /// Frees memory that has no address for the GPU any more.
    pub(crate) fn free_unplaced(&self, memory: &Memory) {
        if !memory.pointer.is_null() {
            // SAFETY: `mapped` mapped all of it, and whoever frees memory no longer uses it.
            unsafe { self.system.unmap(memory.pointer, memory.bytes as usize) };
        }
        self.close(memory.handle);
    }

    pub fn close(&self, handle: u32) {
        let _ = self.call(&mut Close { handle, padding: 0 });
    }

    pub fn reserve(&self, bytes: u64, alignment: u64) -> Result<u64, GpuError> {
        self.addresses
            .with(|addresses| addresses.take(bytes, alignment))
            .ok_or(GpuError::OutOfMemory)
    }

    pub fn release(&self, address: u64, bytes: u64) {
        self.addresses
            .with(|addresses| addresses.give_back(address, bytes));
    }

    /// Maps a part of memory for the GPU; no handle and no access takes the mapping away.
    pub fn bind(
        &self,
        address: u64,
        bytes: u64,
        handle: u32,
        offset: u64,
        access: u32,
    ) -> Result<(), GpuError> {
        self.call(&mut Bind {
            handle,
            access,
            offset,
            bytes,
            address,
        })?;
        Ok(())
    }

    /// Addresses where the GPU finds nothing until memory comes.
    pub(crate) fn reserve_empty(&self, bytes: u64) -> Result<u64, GpuError> {
        let bytes = bytes.next_multiple_of(EMPTY_ALIGNMENT);
        let address = self.reserve(bytes, EMPTY_ALIGNMENT)?;
        self.bind_part(address, bytes, None)
            .inspect_err(|_| self.release(address, bytes))?;
        Ok(address)
    }

    pub(crate) fn release_empty(&self, address: u64, bytes: u64) {
        let bytes = bytes.next_multiple_of(EMPTY_ALIGNMENT);
        let _ = self.bind(address, bytes, 0, 0, 0);
        self.release(address, bytes);
    }

    /// Puts memory, or nothing, at a part of such addresses.
    pub(crate) fn bind_part(
        &self,
        address: u64,
        bytes: u64,
        memory: Option<(&Memory, u64)>,
    ) -> Result<(), GpuError> {
        let access = abi::access::READ | abi::access::WRITE;
        let bytes = bytes.next_multiple_of(PAGE);
        match memory {
            Some((memory, offset)) => self.bind(address, bytes, memory.handle, offset, access),
            None => self.bind(address, bytes, 0, 0, access | abi::access::NOTHING),
        }
    }

    pub fn export(&self, handle: u32) -> Result<File, GpuError> {
        let mut made = Export { handle, file: -1 };
        self.call(&mut made)?;
        Ok(File(made.file))
    }

    pub fn import(&self, file: File) -> Result<Memory, GpuError> {
        let mut own = Import {
            file: file.0,
            handle: 0,
            bytes: 0,
            map_offset: 0,
        };
        self.call(&mut own)?;
        if own.bytes == 0 {
            self.close(own.handle);
            return Err(GpuError::Invalid("a file that isn't memory"));
        }
        self.mapped(
            own.handle,
            own.bytes,
            MemoryPlace::LocalMapped,
            own.map_offset,
        )
    }

    pub fn create_queue(&self, kind: u32, priority: u32) -> Result<u32, GpuError> {
        let mut made = CreateQueue {
            kind,
            priority,
            handle: 0,
            padding: 0,
        };
        self.call(&mut made)?;
        Ok(made.handle)
    }

    pub fn submit(
        &self,
        queue: u32,
        commands: &[Commands],
        waits: &[Moment],
        signals: &[Moment],
    ) -> Result<(), GpuError> {
        let waits = points(waits);
        let signals = points(signals);
        let mut rest = commands;
        loop {
            let now = rest.len().min(abi::MOST_COMMANDS as usize);
            let (own, after) = rest.split_at(now);
            let is_first = rest.len() == commands.len();
            let is_last = after.is_empty();
            let waits: &[Point] = if is_first { &waits } else { &[] };
            let signals: &[Point] = if is_last { &signals } else { &[] };
            self.call(&mut Submit {
                queue,
                command_count: own.len() as u32,
                wait_count: waits.len() as u32,
                signal_count: signals.len() as u32,
                commands: own.as_ptr() as u64,
                waits: waits.as_ptr() as u64,
                signals: signals.as_ptr() as u64,
            })
            .map_err(|error| self.lost_or(queue, error))?;
            if is_last {
                return Ok(());
            }
            rest = after;
        }
    }

    fn lost_or(&self, queue: u32, error: SystemError) -> GpuError {
        let mut own = ReadQueue {
            handle: queue,
            state: queue_state::RUNNING,
            fault_address: 0,
        };
        match self.call(&mut own) {
            Ok(()) if own.state != queue_state::RUNNING => GpuError::DeviceLost,
            _ => error.into(),
        }
    }

    pub fn create_timeline(&self, value: u64) -> Result<Timeline, GpuError> {
        let mut made = CreateTimeline {
            value,
            handle: 0,
            padding: 0,
        };
        self.call(&mut made)?;
        Ok(Timeline(made.handle))
    }

    pub fn import_timeline(&self, file: File) -> Result<Timeline, GpuError> {
        let mut own = Import {
            file: file.0,
            handle: 0,
            bytes: 0,
            map_offset: 0,
        };
        self.call(&mut own)?;
        Ok(Timeline(own.handle))
    }

    pub fn read_timeline(&self, timeline: Timeline) -> Result<u64, GpuError> {
        let mut own = ReadTimeline {
            handle: timeline.0,
            padding: 0,
            value: 0,
        };
        self.call(&mut own)?;
        Ok(own.value)
    }

    pub fn signal(&self, moment: Moment) -> Result<(), GpuError> {
        self.call(&mut Signal {
            handle: moment.timeline.0,
            padding: 0,
            value: moment.value,
        })?;
        Ok(())
    }

    pub fn wait(&self, moments: &[Moment], for_all: bool, deadline: u64) -> Result<(), GpuError> {
        const MOST: usize = abi::MOST_POINTS as usize;
        let moments = points(moments);
        if !for_all && moments.len() > MOST {
            return Err(GpuError::Invalid("a wait for any of too many"));
        }
        for own in moments.chunks(MOST) {
            self.call(&mut Wait {
                points: own.as_ptr() as u64,
                count: own.len() as u32,
                waits_for_all: for_all.into(),
                deadline,
                reached: 0,
                padding: 0,
            })?;
        }
        Ok(())
    }

    pub fn clocks(&self) -> Result<[u64; 2], GpuError> {
        let mut own = ReadClocks { gpu: 0, machine: 0 };
        self.call(&mut own)?;
        Ok([own.gpu, own.machine])
    }

    pub fn memory_use(&self) -> [u64; 2] {
        let mut own = ReadUse {
            local: 0,
            shared: 0,
            own_local: 0,
            own_shared: 0,
        };
        match self.call(&mut own) {
            Ok(()) => [own.local, own.shared],
            Err(_) => [0; 2],
        }
    }
}

impl Drop for Kernel {
    fn drop(&mut self) {
        self.system.close(self.file);
    }
}

fn points(moments: &[Moment]) -> Vec<Point> {
    moments
        .iter()
        .map(|moment| Point {
            handle: moment.timeline.0,
            padding: 0,
            value: moment.value,
        })
        .collect()
}

fn control<T: Argument>(
    system: &dyn System,
    file: File,
    argument: &mut T,
) -> Result<(), SystemError> {
    // SAFETY: the argument is the structure that the call names, borrowed until it returns.
    unsafe { system.control(file, T::CALL, core::ptr::from_mut(argument).cast()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_come_back_whole() {
        let mut addresses = Addresses::of(0x1_1000, 0x10_0000);
        let first = addresses.take(0x3000, 0x1000).unwrap();
        let second = addresses.take(0x1_0000, 0x1_0000).unwrap();
        let third = addresses.take(0x1000, 0x1000).unwrap();
        assert_eq!((first, second, third), (0x1_1000, 0x2_0000, 0x1_4000));
        assert_eq!(addresses.take(0x10_0000, 1), None);
        addresses.give_back(first, 0x3000);
        addresses.give_back(second, 0x1_0000);
        addresses.give_back(third, 0x1000);
        assert_eq!(addresses.free, BTreeMap::from([(0x1_1000, 0x10_0000)]));
    }
}
