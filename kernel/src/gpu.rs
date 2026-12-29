//! GPUs that work for programs: `/dev/gpu/<number>`, and `/dev/gpu/none`, which shares memory and
//! timelines without a GPU (#240). The calls are `eggos-gpu-abi`'s ([`crate::linux::gpu_device`]
//! answers them); each GPU's driver is a
//! [`RenderDriver`](eggos_drivers::gpu::render::RenderDriver).
//!
//! Every opener is a [`Client`] with an address space of its own on the GPU. What it submits
//! waits here until the timelines it waits for are there, so that the GPU never waits for a
//! program. One thread for each GPU sleeps until the GPU's interrupt, a submission or a timeline
//! that somebody waits for; it tells timelines what is done, starts what has become ready, and
//! starts the GPU again when it hangs.

mod memory;
#[cfg(test)]
mod tests;
mod timeline;

pub use memory::{KernelPages, SharedMemory};
pub use timeline::{Moment, Timeline, wait};

use crate::devices::interrupts::DeviceEvents;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use eggos_drivers::gpu::render::{LocalMemory, Pause, RenderDriver, RenderError};
use eggos_gpu_abi::{self as abi, Commands, Info, queue_kind, queue_state};
use eggos_hal::Platform;
use eggos_hal::atomic::AtomicU64;
use eggos_hal::paging::MemoryType;
use memory::Ranges;

/// Why a call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuCallError {
    Invalid,
    NoMemory,
    /// There is no such handle.
    NoHandle,
    /// The queue's work was thrown away because the GPU hung.
    Lost,
    /// This device has no GPU.
    NoGpu,
}

impl From<RenderError> for GpuCallError {
    fn from(error: RenderError) -> Self {
        match error {
            RenderError::OutOfMemory => Self::NoMemory,
            RenderError::Invalid | RenderError::Busy => Self::Invalid,
            RenderError::Lost => Self::Lost,
        }
    }
}

/// How long the GPU may work on one submission before it counts as hung.
const MOST_MILLISECONDS: u64 = 10_000;
/// How often a GPU that is at work is looked at even without an interrupt.
const LOOK_MILLISECONDS: u64 = 100;
/// The most submissions of a queue that the GPU has at once.
const MOST_RUNNING: usize = 64;
const LOCAL_PAGE: u64 = 64 << 10;
const LARGE_PAGE: u64 = 2 << 20;

struct Submission {
    commands: Vec<Commands>,
    waits: Vec<Moment>,
    signals: Vec<Moment>,
}

/// A queue as the kernel sees it.
struct Queue {
    waiting: VecDeque<Submission>,
    /// What the GPU has, and when it started on the first, in ticks.
    running: VecDeque<Submission>,
    since: u64,
    completed: u64,
    state: u32,
    fault_address: u64,
    space: u32,
}

/// All that only one thread at a time touches.
struct Work {
    driver: Box<dyn RenderDriver>,
    queues: BTreeMap<u32, Queue>,
    is_busy: bool,
}

/// A GPU.
pub struct Gpu {
    info: Info,
    work: SpinLock<Work>,
    local: Option<LocalMemory>,
    free_local: SpinLock<Ranges>,
    snoops: bool,
    /// What its thread waits for: the GPU's interrupts and everything else that changes.
    events: &'static DeviceEvents,
    shared_bytes: AtomicU64,
}

impl core::fmt::Debug for Gpu {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Gpu")
            .field("name", &self.info.name())
            .finish_non_exhaustive()
    }
}

static GPUS: SpinLock<Vec<Arc<Gpu>>> = SpinLock::new(Vec::new());

/// How many GPUs work for programs.
pub fn count() -> usize {
    GPUS.lock().len()
}

/// GPU `number`.
pub fn gpu(number: usize) -> Option<Arc<Gpu>> {
    GPUS.lock().get(number).cloned()
}

fn wake_all<P: Platform>() {
    let gpus: Vec<Arc<Gpu>> = GPUS.lock().clone();
    for gpu in gpus {
        gpu.events.raise::<P>();
    }
}

/// Offers a GPU to programs and starts its thread. `events` are those its interrupt raises.
pub fn add<P: Platform>(driver: Box<dyn RenderDriver>, events: &'static DeviceEvents) {
    let gpu = Gpu::new(driver, events);
    GPUS.lock().push(Arc::clone(&gpu));
    let _ = crate::thread::spawn::<P, _>(move || gpu.serve::<P>());
}

/// How a driver's thread lets a few microseconds pass.
#[derive(Debug)]
pub struct ThreadPause<P>(core::marker::PhantomData<fn() -> P>);

impl<P> ThreadPause<P> {
    #[expect(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self(core::marker::PhantomData)
    }
}

impl<P: Platform> Pause for ThreadPause<P> {
    fn microseconds(&mut self, count: u32) {
        let ticks = eggos_hal::time::mul_div_ceil(count.into(), P::clock_frequency(), 1_000_000);
        let end = P::clock_ticks().saturating_add(ticks);
        while P::clock_ticks() < end {
            core::hint::spin_loop();
        }
    }
}

fn ticks<P: Platform>(milliseconds: u64) -> u64 {
    eggos_hal::time::mul_div_ceil(milliseconds, P::clock_frequency(), 1000)
}

impl Gpu {
    fn new(driver: Box<dyn RenderDriver>, events: &'static DeviceEvents) -> Arc<Self> {
        let mut info = *driver.info();
        info.version = abi::VERSION;
        let local = driver.local_memory();
        let ranges = local.map_or_else(Ranges::default, |own| Ranges::of(own.start, own.end));
        info.local_bytes = local.map_or(0, |own| own.end - own.start);
        info.mapped_bytes = local.map_or(0, |own| own.mapped_bytes.min(own.end));
        info.shared_bytes = match crate::memory::share_of_memory(2) {
            u64::MAX => 0,
            bytes => bytes,
        };
        Arc::new(Self {
            info,
            snoops: driver.snoops(),
            work: SpinLock::new(Work {
                driver,
                queues: BTreeMap::new(),
                is_busy: false,
            }),
            local,
            free_local: SpinLock::new(ranges),
            events,
            shared_bytes: AtomicU64::new(0),
        })
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    /// Looks after the GPU for as long as the machine runs.
    fn serve<P: Platform>(&self) {
        loop {
            let seen = self.events.raised();
            let is_busy = self.step::<P>();
            let deadline = match is_busy {
                true => P::clock_ticks().saturating_add(ticks::<P>(LOOK_MILLISECONDS)),
                false => u64::MAX,
            };
            self.events.wait::<P>(seen, deadline);
        }
    }

    /// Looks at the GPU once: whether it still has something to do.
    fn step<P: Platform>(&self) -> bool {
        let mut reached = Vec::new();
        let is_busy = {
            let mut work = self.work.lock();
            work.note_findings::<P>(&mut reached);
            work.collect::<P>(&mut reached);
            work.find_hung::<P>(&mut reached);
            work.start_ready::<P>(&mut reached);
            let is_running = work.queues.values().any(|queue| !queue.running.is_empty());
            if is_running != work.is_busy {
                work.is_busy = is_running;
                work.driver.set_busy(is_running);
            }
            is_running
        };
        let has_reached = !reached.is_empty();
        for moment in reached {
            moment.timeline.reach::<P>(moment.value);
        }
        if has_reached {
            wake_all::<P>();
        }
        is_busy
    }

    pub(super) fn give_back_local(&self, start: u64, bytes: u64) {
        self.free_local.lock().give_back(start, bytes);
    }

    fn take_local(self: &Arc<Self>, bytes: u64, is_mapped: bool) -> Option<Arc<SharedMemory>> {
        let own = self.local?;
        let page = if bytes >= LARGE_PAGE {
            LARGE_PAGE
        } else {
            LOCAL_PAGE
        };
        let bytes = bytes.next_multiple_of(LOCAL_PAGE);
        let reached = own.mapped_bytes.min(own.end);
        let start = {
            let mut free = self.free_local.lock();
            match is_mapped {
                true => free.take(bytes, page, reached, false),
                false => free.take(bytes, page, u64::MAX, true),
            }
        }?;
        let mapped_at = (start + bytes <= reached).then(|| own.mapped_at + start);
        if !self.work.lock().driver.clear_local(start, bytes) {
            self.give_back_local(start, bytes);
            return None;
        }
        let gpu = Arc::clone(self);
        Some(SharedMemory::of_gpu(gpu, start, bytes, mapped_at))
    }
}

impl Work {
    fn note_findings<P: Platform>(&mut self, reached: &mut Vec<Moment>) {
        let findings = self.driver.look();
        for fault in findings.faults {
            for queue in self.queues.values_mut() {
                if fault.space.is_none_or(|space| space == queue.space) {
                    queue.fault_address = fault.address;
                }
            }
        }
        for queue in findings.stopped {
            self.give_up::<P>(queue, reached);
        }
    }

    /// Takes note of what the GPU has finished.
    fn collect<P: Platform>(&mut self, reached: &mut Vec<Moment>) {
        for (&number, queue) in &mut self.queues {
            if queue.running.is_empty() {
                continue;
            }
            let completed = self.driver.completed(number);
            while queue.completed < completed {
                queue.completed += 1;
                queue.since = P::clock_ticks();
                if let Some(done) = queue.running.pop_front() {
                    reached.extend(done.signals);
                }
            }
        }
    }

    fn find_hung<P: Platform>(&mut self, reached: &mut Vec<Moment>) {
        let limit = ticks::<P>(MOST_MILLISECONDS);
        let now = P::clock_ticks();
        for (&number, queue) in &mut self.queues {
            if !queue.running.is_empty() && !self.driver.has_started(number) {
                queue.since = now;
            }
        }
        let hung: Vec<u32> = self
            .queues
            .iter()
            .filter(|(_, queue)| !queue.running.is_empty())
            .filter(|(_, queue)| now.saturating_sub(queue.since) > limit)
            .map(|(&number, _)| number)
            .collect();
        for number in hung {
            self.give_up::<P>(number, reached);
        }
    }

    /// Starts the GPU again without the work of `guilty`, whose waiters go on.
    fn give_up<P: Platform>(&mut self, guilty: u32, reached: &mut Vec<Moment>) {
        let recovered = self.driver.recover(guilty);
        for (&number, queue) in &mut self.queues {
            let is_lost = recovered.is_err() || number == guilty;
            if !is_lost {
                queue.since = P::clock_ticks();
                continue;
            }
            queue.state = match recovered {
                Err(_) => queue_state::LOST,
                Ok(()) => queue_state::GUILTY,
            };
            for own in queue.running.drain(..).chain(queue.waiting.drain(..)) {
                reached.extend(own.signals);
            }
            queue.completed = self.driver.completed(number);
        }
    }

    /// Hands the GPU what has nothing left to wait for.
    fn start_ready<P: Platform>(&mut self, reached: &mut Vec<Moment>) {
        for (&number, queue) in &mut self.queues {
            while let Some(first) = queue.waiting.front() {
                let is_ready = first.waits.iter().all(Moment::is_reached);
                if !is_ready || queue.running.len() >= MOST_RUNNING {
                    break;
                }
                if first.commands.is_empty() && queue.running.is_empty() {
                    if let Some(own) = queue.waiting.pop_front() {
                        reached.extend(own.signals);
                    }
                    continue;
                }
                match self.driver.submit(number, &first.commands) {
                    Ok(()) => {}
                    Err(RenderError::Busy) => break,
                    Err(_) => {
                        queue.state = queue_state::LOST;
                        for own in queue.waiting.drain(..) {
                            reached.extend(own.signals);
                        }
                        break;
                    }
                }
                if queue.running.is_empty() {
                    queue.since = P::clock_ticks();
                }
                if let Some(own) = queue.waiting.pop_front() {
                    queue.running.push_back(own);
                }
            }
        }
    }
}

/// What a handle of a client names.
#[derive(Debug, Clone)]
enum Held {
    Memory(Arc<SharedMemory>),
    Timeline(Arc<Timeline>),
    Queue(u32),
}

/// What is mapped for the GPU at an address.
#[derive(Debug)]
struct Mapping {
    bytes: u64,
    /// Kept as long as the GPU may reach it.
    _memory: Option<Arc<SharedMemory>>,
}

#[derive(Debug, Default)]
struct Holdings {
    handles: BTreeMap<u32, Held>,
    next: u32,
    mappings: BTreeMap<u64, Mapping>,
}

/// One opener of a device.
#[derive(Debug)]
pub struct Client {
    /// None for the device without a GPU.
    gpu: Option<Arc<Gpu>>,
    space: Option<u32>,
    holdings: SpinLock<Holdings>,
}

/// What a file that a program exported is of.
#[derive(Debug, Clone)]
pub enum Exported {
    Memory(Arc<SharedMemory>),
    Timeline(Arc<Timeline>),
}

/// The offset at which `mmap` maps the memory of a handle.
pub const MAP_OFFSET_SHIFT: u32 = 40;

impl Client {
    /// Opens a GPU, or the device without one.
    ///
    /// # Errors
    /// Without memory for an address space.
    pub fn open(gpu: Option<Arc<Gpu>>) -> Result<Arc<Self>, GpuCallError> {
        let space = match &gpu {
            Some(gpu) => Some(gpu.work.lock().driver.create_space(&mut KernelPages)?),
            None => None,
        };
        Ok(Arc::new(Self {
            gpu,
            space,
            holdings: SpinLock::new(Holdings::default()),
        }))
    }

    /// What the device is.
    pub fn info(&self) -> Info {
        match &self.gpu {
            Some(gpu) => gpu.info,
            None => {
                let mut info = Info::EMPTY;
                info.set_name("no GPU");
                info
            }
        }
    }

    fn hold(&self, held: Held) -> u32 {
        let mut holdings = self.holdings.lock();
        loop {
            holdings.next = holdings.next.wrapping_add(1).max(1);
            let handle = holdings.next;
            if !holdings.handles.contains_key(&handle) {
                holdings.handles.insert(handle, held);
                return handle;
            }
        }
    }

    fn held(&self, handle: u32) -> Result<Held, GpuCallError> {
        let holdings = self.holdings.lock();
        holdings
            .handles
            .get(&handle)
            .cloned()
            .ok_or(GpuCallError::NoHandle)
    }

    /// The memory of a handle.
    ///
    /// # Errors
    /// When it is none's, or something else's.
    pub fn memory(&self, handle: u32) -> Result<Arc<SharedMemory>, GpuCallError> {
        match self.held(handle)? {
            Held::Memory(memory) => Ok(memory),
            _ => Err(GpuCallError::Invalid),
        }
    }

    /// The timeline of a handle.
    ///
    /// # Errors
    /// As for [`Client::memory`].
    pub fn timeline(&self, handle: u32) -> Result<Arc<Timeline>, GpuCallError> {
        match self.held(handle)? {
            Held::Timeline(timeline) => Ok(timeline),
            _ => Err(GpuCallError::Invalid),
        }
    }

    fn queue(&self, handle: u32) -> Result<(&Arc<Gpu>, u32), GpuCallError> {
        let gpu = self.gpu.as_ref().ok_or(GpuCallError::NoGpu)?;
        match self.held(handle)? {
            Held::Queue(queue) => Ok((gpu, queue)),
            _ => Err(GpuCallError::Invalid),
        }
    }

    /// Gets memory: its handle and itself.
    ///
    /// # Errors
    /// For no bytes, an unknown placement, or without enough memory.
    pub fn create_memory(
        &self,
        bytes: u64,
        placement: u32,
    ) -> Result<(u32, Arc<SharedMemory>), GpuCallError> {
        use abi::placement::{LOCAL, LOCAL_MAPPED, READBACK, UPLOAD};
        if bytes == 0 || placement > READBACK {
            return Err(GpuCallError::Invalid);
        }
        let local = match (&self.gpu, placement) {
            (Some(gpu), LOCAL) => gpu.take_local(bytes, false),
            (Some(gpu), LOCAL_MAPPED) => gpu.take_local(bytes, true),
            _ => None,
        };
        let snoops = self.gpu.as_ref().is_none_or(|gpu| gpu.snoops);
        let memory_type = match (&self.gpu, placement) {
            (None, _) => None,
            (Some(_), READBACK) if snoops => None,
            (Some(_), UPLOAD) => Some(MemoryType::WriteCombining),
            _ if snoops => None,
            _ => Some(MemoryType::WriteCombining),
        };
        let memory = match local {
            Some(memory) => memory,
            None => SharedMemory::of_machine(bytes, memory_type).ok_or(GpuCallError::NoMemory)?,
        };
        if let (Some(gpu), false) = (&self.gpu, memory.is_local()) {
            gpu.shared_bytes
                .fetch_add(memory.bytes(), Ordering::Relaxed);
        }
        let handle = self.hold(Held::Memory(Arc::clone(&memory)));
        Ok((handle, memory))
    }

    /// Lets go of a handle.
    ///
    /// # Errors
    /// When it is none's.
    pub fn close<P: Platform>(&self, handle: u32) -> Result<(), GpuCallError> {
        let held = self
            .holdings
            .lock()
            .handles
            .remove(&handle)
            .ok_or(GpuCallError::NoHandle)?;
        match (held, &self.gpu) {
            (Held::Queue(queue), Some(gpu)) => gpu.close_queue::<P>(queue),
            (Held::Memory(memory), Some(gpu)) if !memory.is_local() => {
                gpu.shared_bytes
                    .fetch_sub(memory.bytes(), Ordering::Relaxed);
            }
            _ => {}
        }
        Ok(())
    }

    /// Maps memory for the GPU, or zeros, or takes a mapping away.
    ///
    /// # Errors
    /// For a range outside the memory or the addresses, or without memory for page tables.
    pub fn bind(&self, bind: &abi::Bind) -> Result<(), GpuCallError> {
        let (Some(gpu), Some(space)) = (&self.gpu, self.space) else {
            return Err(GpuCallError::NoGpu);
        };
        let end = bind.address.checked_add(bind.bytes);
        let page = u64::from(gpu.info.page_bytes);
        let is_whole = [bind.address, bind.bytes, bind.offset]
            .iter()
            .all(|number| number.is_multiple_of(page));
        let is_inside = bind.address >= gpu.info.address_start
            && end.is_some_and(|end| end <= gpu.info.address_end);
        if bind.bytes == 0 || !is_whole || !is_inside {
            return Err(GpuCallError::Invalid);
        }
        let memory = match bind.handle {
            0 => None,
            handle => Some(self.memory(handle)?),
        };
        let pieces = match &memory {
            Some(memory) => {
                let end = bind.offset.checked_add(bind.bytes);
                let is_inside = end.is_some_and(|end| end <= memory.bytes());
                if !is_inside || !memory.is_reached_by(gpu) {
                    return Err(GpuCallError::Invalid);
                }
                memory.pieces(bind.offset, bind.bytes)
            }
            None => alloc::vec![eggos_drivers::gpu::render::Piece {
                start: 0,
                bytes: bind.bytes,
                is_local: false,
            }],
        };
        let is_mapping = memory.is_some() || bind.access & abi::access::NOTHING != 0;
        let mut holdings = self.holdings.lock();
        {
            let mut work = gpu.work.lock();
            let driver = &mut work.driver;
            if is_mapping {
                driver.bind(space, bind.address, &pieces, bind.access, &mut KernelPages)?;
            } else {
                driver.unbind(space, bind.address, bind.bytes, &mut KernelPages);
            }
        }
        let gone = holdings.forget(bind.address, bind.bytes);
        if is_mapping {
            let mapping = Mapping {
                bytes: bind.bytes,
                _memory: memory,
            };
            holdings.mappings.insert(bind.address, mapping);
        }
        drop(holdings);
        drop(gone);
        Ok(())
    }

    /// Makes a queue.
    ///
    /// # Errors
    /// For an unknown kind, or when the GPU has no more.
    pub fn create_queue(&self, kind: u32, priority: u32) -> Result<u32, GpuCallError> {
        const MOST_PRIORITY: u32 = 2;
        let (Some(gpu), Some(space)) = (&self.gpu, self.space) else {
            return Err(GpuCallError::NoGpu);
        };
        let has_kind = gpu
            .info
            .queues
            .get(kind as usize)
            .is_some_and(|&count| count > 0);
        if kind as usize >= queue_kind::COUNT || !has_kind || priority > MOST_PRIORITY {
            return Err(GpuCallError::Invalid);
        }
        let mut work = gpu.work.lock();
        let queue = work
            .driver
            .create_queue(space, kind, priority, &mut KernelPages)?;
        work.queues.insert(
            queue,
            Queue {
                waiting: VecDeque::new(),
                running: VecDeque::new(),
                since: 0,
                completed: 0,
                state: queue_state::RUNNING,
                fault_address: 0,
                space,
            },
        );
        drop(work);
        Ok(self.hold(Held::Queue(queue)))
    }

    /// Hands a queue work.
    ///
    /// # Errors
    /// When the queue's work was thrown away before, and nothing is run on it any more.
    pub fn submit<P: Platform>(
        &self,
        queue: u32,
        commands: Vec<Commands>,
        waits: Vec<Moment>,
        signals: Vec<Moment>,
    ) -> Result<(), GpuCallError> {
        let (gpu, queue) = self.queue(queue)?;
        {
            let mut work = gpu.work.lock();
            let own = work.queues.get_mut(&queue).ok_or(GpuCallError::NoHandle)?;
            if own.state != queue_state::RUNNING {
                return Err(GpuCallError::Lost);
            }
            own.waiting.push_back(Submission {
                commands,
                waits,
                signals,
            });
        }
        gpu.step::<P>();
        gpu.events.raise::<P>();
        Ok(())
    }

    /// Makes a timeline.
    pub fn create_timeline(&self, value: u64) -> u32 {
        self.hold(Held::Timeline(Timeline::new(value)))
    }

    /// Makes a timeline reach a number.
    ///
    /// # Errors
    /// When the handle is no timeline's.
    pub fn signal<P: Platform>(&self, handle: u32, value: u64) -> Result<(), GpuCallError> {
        self.timeline(handle)?.reach::<P>(value);
        wake_all::<P>();
        Ok(())
    }

    /// What a queue's work came to: a state, and the address the GPU couldn't reach.
    ///
    /// # Errors
    /// When the handle is no queue's.
    pub fn queue_state(&self, handle: u32) -> Result<(u32, u64), GpuCallError> {
        let (gpu, queue) = self.queue(handle)?;
        let work = gpu.work.lock();
        let own = work.queues.get(&queue).ok_or(GpuCallError::NoHandle)?;
        Ok((own.state, own.fault_address))
    }

    /// The GPU's clock.
    ///
    /// # Errors
    /// Without a GPU.
    pub fn clock(&self) -> Result<u64, GpuCallError> {
        let gpu = self.gpu.as_ref().ok_or(GpuCallError::NoGpu)?;
        Ok(gpu.work.lock().driver.clock())
    }

    /// Bytes in use of the GPU's own memory and of the machine's, by all and by this client.
    pub fn memory_use(&self) -> [u64; 4] {
        let mut own = [0; 2];
        for held in self.holdings.lock().handles.values() {
            if let Held::Memory(memory) = held {
                own[usize::from(!memory.is_local())] += memory.bytes();
            }
        }
        let [local, shared] = match &self.gpu {
            Some(gpu) => {
                let left = gpu.free_local.lock().left();
                let local = gpu.info.local_bytes.saturating_sub(left);
                [local, gpu.shared_bytes.load(Ordering::Relaxed)]
            }
            None => own,
        };
        [local, shared, own[0], own[1]]
    }

    /// What a handle stands for, to put it into a file.
    ///
    /// # Errors
    /// For a queue, which only its opener has.
    pub fn export(&self, handle: u32) -> Result<Exported, GpuCallError> {
        match self.held(handle)? {
            Held::Memory(memory) => Ok(Exported::Memory(memory)),
            Held::Timeline(timeline) => Ok(Exported::Timeline(timeline)),
            Held::Queue(_) => Err(GpuCallError::Invalid),
        }
    }

    /// Gives what a file is of a handle here.
    pub fn import(&self, exported: &Exported) -> u32 {
        self.hold(match exported {
            Exported::Memory(memory) => {
                if let (Some(gpu), false) = (&self.gpu, memory.is_local()) {
                    gpu.shared_bytes
                        .fetch_add(memory.bytes(), Ordering::Relaxed);
                }
                Held::Memory(Arc::clone(memory))
            }
            Exported::Timeline(timeline) => Held::Timeline(Arc::clone(timeline)),
        })
    }
}

impl Holdings {
    /// Forgets what was mapped in a range, but not what of it lies outside.
    fn forget(&mut self, address: u64, bytes: u64) -> Vec<Mapping> {
        let end = address + bytes;
        let touched: Vec<u64> = self
            .mappings
            .range(..end)
            .filter(|(start, mapping)| *start + mapping.bytes > address)
            .map(|(&start, _)| start)
            .collect();
        let mut gone = Vec::new();
        for start in touched {
            let Some(old) = self.mappings.remove(&start) else {
                continue;
            };
            let old_end = start + old.bytes;
            if start < address {
                let kept = Mapping {
                    bytes: address - start,
                    _memory: old._memory.clone(),
                };
                self.mappings.insert(start, kept);
            }
            if old_end > end {
                let kept = Mapping {
                    bytes: old_end - end,
                    _memory: old._memory.clone(),
                };
                self.mappings.insert(end, kept);
            }
            gone.push(old);
        }
        gone
    }
}

impl Gpu {
    fn close_queue<P: Platform>(&self, queue: u32) {
        let reached = {
            let mut work = self.work.lock();
            work.driver.close_queue(queue, &mut KernelPages);
            work.queues.remove(&queue).map_or_else(Vec::new, |own| {
                own.running
                    .into_iter()
                    .chain(own.waiting)
                    .flat_map(|submission| submission.signals)
                    .collect()
            })
        };
        for moment in reached {
            moment.timeline.reach::<P>(moment.value);
        }
        wake_all::<P>();
    }

    /// Takes away all that a client had, whose program is gone.
    fn close_client(&self, space: u32, queues: &[u32]) {
        let mut work = self.work.lock();
        for &queue in queues {
            work.driver.close_queue(queue, &mut KernelPages);
            if let Some(own) = work.queues.remove(&queue) {
                for submission in own.running.into_iter().chain(own.waiting) {
                    for moment in submission.signals {
                        moment.timeline.reach_quietly(moment.value);
                    }
                }
            }
        }
        work.driver.close_space(space, &mut KernelPages);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let (Some(gpu), Some(space)) = (&self.gpu, self.space) else {
            return;
        };
        let holdings = core::mem::take(&mut *self.holdings.lock());
        let mut queues = Vec::new();
        for held in holdings.handles.values() {
            match held {
                Held::Queue(queue) => queues.push(*queue),
                Held::Memory(memory) if !memory.is_local() => {
                    gpu.shared_bytes
                        .fetch_sub(memory.bytes(), Ordering::Relaxed);
                }
                _ => {}
            }
        }
        gpu.close_client(space, &queues);
    }
}
