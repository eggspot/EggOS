//! Boot-time benchmarks of the kernel's hot paths (kernel feature `qemu-bench`).
//!
//! Each benchmark runs its body a fixed number of times between two reads of the platform
//! clock and prints one [`MARKER`] line. `cargo xtask bench` boots the kernel in QEMU with
//! `-icount shift=0`, where the guest clock advances exactly 1 ns per instruction executed,
//! so the elapsed time is an instruction count: the same on every host and every run, which
//! is what lets CI compare it against a committed baseline (D27).

use crate::HEAP;
use crate::devices::interrupts::DeviceEvents;
use crate::linux::Errno;
use crate::linux::exec;
use crate::linux::futex::{self, Key};
use crate::memory::{FRAMES, FrameAllocator, Memory};
use crate::process::{self, Process};
use crate::{cpu, input, linux, random, selftest, thread};
use alloc::boxed::Box;
use alloc::sync::Arc;
use core::alloc::{GlobalAlloc, Layout};
use core::fmt::Write;
use core::hint::black_box;
use core::ops::ControlFlow;
use core::sync::atomic::Ordering;
use core::time::Duration;
use eggos_drivers::desktop::protocol::DiscardEvents;
use eggos_drivers::desktop::{Contents, Desktop, WindowId};
use eggos_drivers::display::{Damage, Mode, Rect};
use eggos_drivers::dma::DmaAddr;
use eggos_drivers::dma::DmaMemory;
use eggos_drivers::font::{self, GLYPH_HEIGHT, GLYPH_WIDTH};
use eggos_drivers::input::{Capabilities, RawEvent, SYN_REPORT, event_type};
use eggos_drivers::terminal::{TERM_BACKGROUND, TERM_FOREGROUND, Terminal};
use eggos_drivers::virtio::block::{self as virtio_block, VirtioBlock};
use eggos_drivers::virtio::gpu::{self as virtio_gpu, VirtioGpu};
use eggos_drivers::virtio::input::{self as virtio_input, VirtioInput};
use eggos_drivers::virtio::queue::{self, Buffer, SplitQueue};
use eggos_drivers::virtio::rng as virtio_rng;
use eggos_drivers::virtio::{self, Transport};
use eggos_hal::atomic::AtomicU64;
use eggos_hal::fdt::Fdt;
use eggos_hal::memory::FRAME_SIZE;
use eggos_hal::paging::Attributes;
use eggos_hal::user::{UserContext, UserExit};
use eggos_hal::{MemoryMap, PhysicalRange, Platform};
use eggos_toolkit::text::Text as ToolkitText;
use eggos_toolkit::text_area::Store;
use eggos_toolkit::tree::WidgetTree;
use eggos_toolkit::widget::{Align, Column, Kind, Place, TEXT_AREA_CAPACITY};

/// Starts every benchmark result line. The xtask bench runner parses these lines.
pub const MARKER: &str = "EGGOS-BENCH:";

/// Iterations timed per benchmark, after [`WARMUP_ITERATIONS`] untimed ones (which bring the
/// code into the caches and QEMU's translation-block cache).
pub const ITERATIONS: u64 = 10_000;
const WARMUP_ITERATIONS: u64 = 100;

const LONG_BENCHMARKS: [(&str, u64); 3] = [
    ("image_decode_jpeg_640x480", 20),
    ("toolkit_table_layout_1000_rows", 200),
    ("text_area_wrap_64k", 200),
];

fn iterations_of(name: &str) -> (u64, u64) {
    match LONG_BENCHMARKS.iter().find(|(long, _)| *long == name) {
        Some(&(_, iterations)) => (1, iterations),
        None => (WARMUP_ITERATIONS, ITERATIONS),
    }
}

/// A benchmark: a name and a body that runs the measured operation `n` times, with the
/// kernel's memory ([`Memory`]) for those that need its page tables.
pub type Benchmark<P> = (&'static str, fn(&mut Memory<P>, u64));

/// Every benchmark for platform `P`, in run order.
pub fn all<P: Platform>() -> [Benchmark<P>; 73] {
    [
        ("empty_loop", |_, n| empty_loop(n)),
        ("clock_read", |_, n| clock_read::<P>(n)),
        ("linux_clock_monotonic_read", |_, n| {
            linux_clock_monotonic_read::<P>(n)
        }),
        ("linux_clock_realtime_read", |_, n| {
            linux_clock_realtime_read::<P>(n)
        }),
        ("breakpoint_round_trip", |_, n| {
            breakpoint_round_trip::<P>(n)
        }),
        ("timer_arm", |_, n| timer_arm::<P>(n)),
        ("timer_interrupt_round_trip", |_, n| {
            timer_interrupt_round_trip::<P>(n)
        }),
        ("frame_allocate_untouched", |_, n| {
            frame_allocate_untouched(n)
        }),
        ("frame_free_allocate", |_, n| frame_free_allocate(n)),
        ("frame_contiguous_allocate_free", |_, n| {
            frame_contiguous_allocate_free(n)
        }),
        ("heap_allocate_free_small", |_, n| {
            heap_allocate_free_small(n)
        }),
        ("thread_yield_round_trip", |_, n| {
            thread_yield_round_trip::<P>(n)
        }),
        ("preemption_point_idle", |_, n| {
            preemption_point_idle::<P>(n)
        }),
        ("wait_queue_wake_empty", |_, n| {
            wait_queue_wake_empty::<P>(n)
        }),
        ("thread_wait_wake_round_trip", |_, n| {
            thread_wait_wake_round_trip::<P>(n)
        }),
        ("futex_wake_empty", |_, n| futex_wake_empty::<P>(n)),
        ("futex_wait_wake_round_trip", |_, n| {
            futex_wait_wake_round_trip::<P>(n)
        }),
        ("random_fill_16", |_, n| random_fill::<P, 16>(n)),
        ("random_fill_4096", |_, n| random_fill::<P, 4096>(n)),
        ("virtqueue_submit_one", |_, n| virtqueue_submit_one(n)),
        ("virtqueue_round_trip_fake", |_, n| {
            virtqueue_round_trip_fake(n)
        }),
        ("virtio_gpu_flush_fake", |_, n| virtio_gpu_flush_fake(n)),
        ("virtio_input_poll_idle", |_, n| virtio_input_poll_idle(n)),
        ("virtio_blk_read_fake", |_, n| virtio_blk_read_fake(n)),
        ("fat_read_4k", |_, n| fat_read_4k::<P>(n)),
        ("eggfs_read_4k", |_, n| eggfs_read_4k::<P>(n)),
        ("eggfs_create", |_, n| eggfs_create::<P>(n)),
        ("eggfs_commit", |_, n| eggfs_commit::<P>(n)),
        ("eggfs_lookup_10k", |_, n| eggfs_lookup_10k::<P>(n)),
        ("input_key_to_bytes", |_, n| input_key_to_bytes(n)),
        ("input_event_queue_push_pop", |_, n| {
            input_event_queue_push_pop(n)
        }),
        ("device_tree_walk", |_, n| device_tree_walk(n)),
        ("linux_unix_stream_send_recv", |_, n| {
            linux_unix_stream_send_recv(n)
        }),
        ("wayland_blit_rows", |_, n| wayland_blit_rows(n)),
        ("translate_block_16", |_, n| translate_block_16(n)),
        ("image_decode_jpeg_640x480", |_, n| {
            image_decode_jpeg_640x480(n)
        }),
        ("syscall_round_trip", syscall_round_trip::<P>),
        (
            "process_syscall_round_trip",
            process_syscall_round_trip::<P>,
        ),
        ("process_switch_round_trip", process_switch_round_trip::<P>),
        (
            "fp_process_switch_round_trip",
            fp_process_switch_round_trip::<P>,
        ),
        ("linux_syscall_round_trip", linux_syscall_round_trip::<P>),
        ("linux_exec_load", linux_exec_load::<P>),
        ("linux_execve", linux_execve::<P>),
        ("linux_page_fault", linux_page_fault::<P>),
        ("linux_mmap_munmap", linux_mmap_munmap::<P>),
        ("linux_memfd_map_unmap", linux_memfd_map_unmap::<P>),
        ("linux_file_map_read_unmap", linux_file_map_read_unmap::<P>),
        ("linux_dup3_close", linux_dup3_close::<P>),
        ("linux_dup3_replace", linux_dup3_replace::<P>),
        ("linux_descriptor_lookup", |_, n| linux_descriptor_lookup(n)),
        ("linux_openat_close", linux_openat_close::<P>),
        ("linux_file_read", linux_file_read::<P>),
        ("linux_fork", linux_fork::<P>),
        ("linux_fork_touch", linux_fork_touch::<P>),
        ("linux_vfork_exec", linux_vfork_exec::<P>),
        ("linux_epoll_wake", linux_epoll_wake::<P>),
        ("gfx_glyph_cell", |_, n| gfx_glyph_cell(n)),
        ("gfx_terminal_line", |_, n| gfx_terminal_line(n)),
        ("term_feed_line", |_, n| term_feed_line(n)),
        ("term_scroll_line", |_, n| term_scroll_line(n)),
        ("term_reflow", |_, n| term_reflow(n)),
        ("gfx_compose_four_windows", |_, n| {
            gfx_compose_four_windows(n)
        }),
        ("window_commit_line", |_, n| window_commit_line(n)),
        ("window_hit_test", |_, n| window_hit_test(n)),
        ("toolkit_table_layout_1000_rows", |_, n| {
            toolkit_table_layout_1000_rows(n)
        }),
        ("text_area_wrap_64k", |_, n| text_area_wrap_64k(n)),
        ("block_read_4k_qd8", |_, n| block_read_4k_qd8::<P>(n)),
        ("net_rx_wakeup", |_, n| net_rx_wakeup::<P>(n)),
        ("module_event_wakeup", |_, n| module_event_wakeup::<P>(n)),
        ("net_transmit_builtin_fake", |_, n| net_transmit_builtin_fake(n)),
        ("net_transmit_module_fake", |_, n| net_transmit_module_fake(n)),
        ("math_sin_f64", |_, n| math_sin_f64(n)),
        ("math_exp_f64", |_, n| math_exp_f64(n)),
        ("gfx_zoom_full_frame", |_, n| gfx_zoom_full_frame(n)),
    ]
}

/// Runs `benchmarks` and prints one line per benchmark:
/// `EGGOS-BENCH: <name> iterations=<n> ticks=<clock ticks> frequency=<clock Hz>`.
pub fn run<P: Platform, W: Write>(
    console: &mut W,
    benchmarks: &[Benchmark<P>],
    memory: &mut Memory<P>,
) -> core::fmt::Result {
    let frequency = P::clock_frequency();
    for (name, body) in benchmarks {
        let (warmup, iterations) = iterations_of(name);
        body(memory, warmup);
        let start = P::clock_ticks();
        body(memory, iterations);
        let ticks = P::clock_ticks().wrapping_sub(start);
        writeln!(
            console,
            "{MARKER} {name} iterations={iterations} ticks={ticks} frequency={frequency}"
        )?;
    }
    Ok(())
}

/// How many times a CPU woke from idle: the idle loop counts each wake-up (feature
/// `qemu-bench` only), and `idle_wakeups_per_second` reads it (D220).
pub static IDLE_WAKEUPS: AtomicU64 = AtomicU64::new(0);

const IDLE_WAKEUPS_NAME: &str = "idle_wakeups_per_second";

const IDLE_WAKEUPS_SPAN: Duration = Duration::from_secs(1);

/// Sleeps one second and prints how often a CPU woke from idle meanwhile, as the
/// `idle_wakeups_per_second` benchmark line (D220).
pub fn report_idle_wakeups<P: Platform, W: Write>(console: &mut W) -> core::fmt::Result {
    let before = IDLE_WAKEUPS.load(Ordering::Relaxed);
    thread::sleep::<P>(IDLE_WAKEUPS_SPAN);
    let woken = IDLE_WAKEUPS.load(Ordering::Relaxed).wrapping_sub(before);
    writeln!(
        console,
        "{MARKER} {IDLE_WAKEUPS_NAME} iterations=1 ticks={woken} frequency=1000000000"
    )
}

const QUEUE_DEPTH: usize = 8;

const BLOCK_READ_BYTES: usize = 4096;

fn block_read_4k_qd8<P: Platform>(n: u64) {
    let mut buffers = alloc::vec![0u8; QUEUE_DEPTH * BLOCK_READ_BYTES];
    let sectors_per_read = (BLOCK_READ_BYTES / crate::block::SECTOR_SIZE) as u64;
    let mut read_all = |disk: &mut dyn crate::block::BlockDevice| {
        let spread = (disk.sectors() / sectors_per_read).max(1);
        for i in 0..n {
            let mut reads: [(u64, &mut [u8]); QUEUE_DEPTH] = {
                let mut chunks = buffers.as_chunks_mut::<BLOCK_READ_BYTES>().0.iter_mut();
                core::array::from_fn(|at| {
                    let block = (i * QUEUE_DEPTH as u64 + at as u64 * 37) % spread;
                    (
                        block * sectors_per_read,
                        chunks.next().map_or(&mut [][..], |chunk| &mut chunk[..]),
                    )
                })
            };
            let mut deadline = crate::devices::Deadline::after::<P>(1000);
            black_box(disk.read_many(&mut reads, &mut deadline).ok());
        }
    };
    let free_disk = (0..crate::block::MAX_DISKS)
        .find_map(|index| crate::block::with_disk(index, 1000, |disk, _| read_all(disk)));
    if free_disk.is_none() {
        let mut disk = MemoryDisk(alloc::vec![0u8; 64 * BLOCK_READ_BYTES]);
        read_all(&mut disk);
    }
}

const MATH_INPUT_STEP: f64 = 0.7;
const MATH_INPUT_SPAN: f64 = 100.0;

fn math_sin_f64(n: u64) {
    let mut x = 0.1;
    let mut sum = 0.0;
    for _ in 0..n {
        sum += eggos_math::sin(black_box(x));
        x += MATH_INPUT_STEP;
        if x > MATH_INPUT_SPAN {
            x -= MATH_INPUT_SPAN;
        }
    }
    black_box(sum);
}

fn math_exp_f64(n: u64) {
    let mut x = -50.0;
    let mut sum = 0.0;
    for _ in 0..n {
        sum += eggos_math::exp(black_box(x));
        x += MATH_INPUT_STEP;
        if x > MATH_INPUT_SPAN - 50.0 {
            x -= MATH_INPUT_SPAN;
        }
    }
    black_box(sum);
}

const WAKEUP_PATIENCE_SECONDS: u64 = 1;

fn net_rx_wakeup<P: Platform>(n: u64) {
    static FRAMES: DeviceEvents = DeviceEvents::new();
    static TAKEN: DeviceEvents = DeviceEvents::new();
    if let Err(problem) = raise_and_wake_round_trips::<P>(&FRAMES, &TAKEN, n) {
        panic!("net_rx_wakeup: {problem}");
    }
}

fn module_event_wakeup<P: Platform>(n: u64) {
    static FRAMES: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    static TAKEN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    let host = crate::devices::modules::host::<P>();
    let handle = |kept: &core::sync::atomic::AtomicUsize| match kept.load(Ordering::Acquire) {
        0 => {
            let made = (host.event_new)();
            kept.store(made, Ordering::Release);
            made
        }
        made => made,
    };
    let (frames, taken) = (handle(&FRAMES), handle(&TAKEN));
    if frames == 0 || taken == 0 {
        panic!("module_event_wakeup: the host had no events left");
    }
    let patience_us = WAKEUP_PATIENCE_SECONDS * 1_000_000;
    let frames_seen = (host.event_raised)(frames);
    let Ok(module_thread) = thread::spawn::<P, _>(move || {
        let mut seen = frames_seen;
        for _ in 0..n {
            seen = (host.event_wait)(frames, seen, u64::MAX);
            (host.event_raise)(taken);
        }
    }) else {
        return;
    };
    let mut taken_seen = (host.event_raised)(taken);
    for _ in 0..n {
        (host.event_raise)(frames);
        let raised = (host.event_wait)(taken, taken_seen, patience_us);
        if raised == taken_seen {
            panic!("module_event_wakeup: the module's thread did not answer within a second");
        }
        taken_seen = raised;
    }
    module_thread.join::<P>();
    thread::disable_preemption::<P>();
}

static TRANSMITTED_BYTES: AtomicU64 = AtomicU64::new(0);
const BENCH_FRAME: [u8; 64] = [0x5a; 64];

struct CountingAdapter;

impl crate::net::NetDevice for CountingAdapter {
    fn mac(&self) -> eggos_net::ethernet::MacAddress {
        eggos_net::ethernet::MacAddress([2, 0, 0, 0, 0, 1])
    }

    fn mtu(&self) -> usize {
        1500
    }

    fn is_link_up(&self) -> bool {
        true
    }

    fn receive(&mut self, _frame: &mut [u8]) -> Option<usize> {
        None
    }

    fn transmit(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        TRANSMITTED_BYTES.fetch_add(frame.len() as u64, Ordering::Relaxed);
        Ok(())
    }
}

extern "C" fn counting_link_up(_context: usize) -> bool {
    true
}

extern "C" fn counting_receive(_context: usize, _buffer: *mut u8, _capacity: usize) -> usize {
    0
}

extern "C" fn counting_transmit(_context: usize, _frame: *const u8, bytes: usize) -> bool {
    TRANSMITTED_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    true
}

extern "C" fn counting_set_mtu(_context: usize, _mtu: u32) -> bool {
    false
}

extern "C" fn counting_set_wake(_context: usize, _on: bool) -> bool {
    false
}

fn transmit_frames(device: &mut dyn crate::net::NetDevice, n: u64) {
    for _ in 0..n {
        if device.transmit(black_box(&BENCH_FRAME)).is_err() {
            panic!("the counting adapter refused a frame");
        }
    }
}

fn net_transmit_builtin_fake(n: u64) {
    let mut device: Box<dyn crate::net::NetDevice> = Box::new(CountingAdapter);
    transmit_frames(&mut *device, n);
}

fn net_transmit_module_fake(n: u64) {
    let mut device = crate::devices::modules::network_adapter(
        eggos_drivers::module::abi::NetworkPort {
            context: 0,
            mac: [2, 0, 0, 0, 0, 1],
            mtu: 1500,
            link_up: counting_link_up,
            receive: counting_receive,
            transmit: counting_transmit,
            max_mtu: 1500,
            set_mtu: counting_set_mtu,
            set_wake: counting_set_wake,
        },
    );
    transmit_frames(&mut *device, n);
}

fn raise_and_wake_round_trips<P: Platform>(
    frames: &'static DeviceEvents,
    taken: &'static DeviceEvents,
    n: u64,
) -> Result<(), &'static str> {
    let patience = P::clock_frequency().saturating_mul(WAKEUP_PATIENCE_SECONDS);
    let frames_seen = frames.raised();
    let Ok(network) = thread::spawn::<P, _>(move || {
        let mut seen = frames_seen;
        for _ in 0..n {
            seen = frames.wait::<P>(seen, u64::MAX);
            taken.raise::<P>();
        }
    }) else {
        return Ok(());
    };
    let mut taken_seen = taken.raised();
    for _ in 0..n {
        frames.raise::<P>();
        taken_seen = wait_for_raise::<P>(taken, taken_seen, patience)
            .ok_or("the woken thread did not answer within a second")?;
    }
    network.join::<P>();
    thread::disable_preemption::<P>();
    Ok(())
}

fn wait_for_raise<P: Platform>(events: &DeviceEvents, seen: u64, patience: u64) -> Option<u64> {
    let deadline = P::clock_ticks().saturating_add(patience);
    loop {
        let raised = events.wait::<P>(seen, deadline);
        if raised != seen {
            return Some(raised);
        }
        if P::clock_ticks() >= deadline {
            return None;
        }
    }
}

fn empty_loop(n: u64) {
    for i in 0..n {
        black_box(i);
    }
}

fn clock_read<P: Platform>(n: u64) {
    for _ in 0..n {
        black_box(P::clock_ticks());
    }
}

fn linux_clock_monotonic_read<P: Platform>(n: u64) {
    for _ in 0..n {
        black_box(linux::time::monotonic_nanoseconds::<P>());
    }
}

fn linux_clock_realtime_read<P: Platform>(n: u64) {
    for _ in 0..n {
        black_box(crate::wall_clock::nanoseconds::<P>());
    }
}

fn random_fill<P: Platform, const N: usize>(n: u64) {
    let mut bytes = [0u8; N];
    for _ in 0..n {
        random::fill::<P>(&mut bytes);
        black_box(&mut bytes);
    }
}

#[repr(C, align(4096))]
struct QueueMemory<const BYTES: usize>(core::cell::UnsafeCell<[u8; BYTES]>);

// SAFETY: only the virtqueue benchmarks reach the memory, through raw pointers, one at a time
// on the one CPU the benchmarks run on.
unsafe impl<const BYTES: usize> Sync for QueueMemory<BYTES> {}

const SUBMIT_QUEUE_SIZE: u16 = 16384;
const ROUND_TRIP_QUEUE_SIZE: u16 = virtio_rng::QUEUE_SIZE;
const ROUND_TRIP_BUFFER: usize = 1024;
const ROUND_TRIP_BYTES: usize = 32;

static SUBMIT_QUEUE: QueueMemory<{ queue::memory_size(SUBMIT_QUEUE_SIZE) }> = QueueMemory(
    core::cell::UnsafeCell::new([0; queue::memory_size(SUBMIT_QUEUE_SIZE)]),
);
static ROUND_TRIP_QUEUE: QueueMemory<4096> = QueueMemory(core::cell::UnsafeCell::new([0; 4096]));

fn virtqueue_submit_one(n: u64) {
    let memory = SUBMIT_QUEUE.0.get().cast::<u8>();
    let new_queue = || {
        // SAFETY: the static holds `memory_size(SUBMIT_QUEUE_SIZE)` bytes, page-aligned, which
        // only this benchmark uses; with no device, its address stands for the device's.
        unsafe { SplitQueue::new(memory, DmaAddr::new(memory as u64), SUBMIT_QUEUE_SIZE) }
    };
    let Ok(mut queue) = new_queue() else {
        return;
    };
    let request = [Buffer {
        addr: DmaAddr::new(0x1000),
        len: 64,
        device_writes: true,
    }];
    for _ in 0..n {
        if queue.free_descriptors() == 0 {
            let Ok(fresh) = new_queue() else {
                return;
            };
            queue = fresh;
        }
        black_box(queue.submit(black_box(&request)).ok());
        black_box(queue.should_notify());
    }
}

fn virtqueue_round_trip_fake(n: u64) {
    let memory = ROUND_TRIP_QUEUE.0.get().cast::<u8>();
    let buffer = memory.wrapping_add(ROUND_TRIP_BUFFER);
    // SAFETY: the static holds 4096 page-aligned bytes, the queue's `memory_size` of them first
    // and the request buffer after them, which only this benchmark uses; the fake device reaches
    // them at the CPU's addresses.
    let queue =
        unsafe { SplitQueue::new(memory, DmaAddr::new(memory as u64), ROUND_TRIP_QUEUE_SIZE) };
    let Ok(mut queue) = queue else {
        return;
    };
    // SAFETY: the same ring, set up just above; the device side lives no longer than the queue.
    let mut device = unsafe { queue::DeviceSide::new(memory, ROUND_TRIP_QUEUE_SIZE) };
    let request = [Buffer {
        addr: DmaAddr::new(buffer as u64),
        len: ROUND_TRIP_BYTES as u32,
        device_writes: true,
    }];
    let mut bytes = [0u8; ROUND_TRIP_BYTES];
    for i in 0..n {
        if queue.submit(&request).is_err() {
            return;
        }
        black_box(queue.should_notify());
        if let Some(head) = device.next_available() {
            let (addr, len, _, _) = device.descriptor(head);
            for offset in 0..len as usize {
                let byte = (addr.get() as *mut u8).wrapping_add(offset);
                // SAFETY: the request buffer the driver posted, inside the static.
                unsafe { byte.write_volatile(i as u8) };
            }
            device.put_used(head, len);
        }
        let Some(used) = queue.pop_used() else {
            return;
        };
        for (offset, byte) in bytes.iter_mut().take(used.len as usize).enumerate() {
            // SAFETY: the request buffer, which the fake device handed back.
            *byte = unsafe { buffer.wrapping_add(offset).read_volatile() };
        }
        black_box(&mut bytes);
    }
}

static GPU_CONTROL: QueueMemory<{ virtio_gpu::MEMORY_BYTES }> =
    QueueMemory(core::cell::UnsafeCell::new([0; virtio_gpu::MEMORY_BYTES]));
const GPU_MODE: Mode = Mode::new(64, 64);
static GPU_FRAMEBUFFER: QueueMemory<{ GPU_MODE.bytes() }> =
    QueueMemory(core::cell::UnsafeCell::new([0; GPU_MODE.bytes()]));
const GPU_DAMAGE: Rect = Rect::new(8, 8, 16, 16);

struct StaticDma {
    memory: *mut u8,
    len: usize,
}

impl StaticDma {
    fn of<const BYTES: usize>(memory: &'static QueueMemory<BYTES>) -> Self {
        Self {
            memory: memory.0.get().cast(),
            len: BYTES,
        }
    }
}

impl core::fmt::Debug for StaticDma {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("StaticDma")
    }
}

// SAFETY: made only from a page-aligned static of `len` bytes that one benchmark at a time uses
// on the one CPU the benchmarks run on; the fake device reaches it at the CPU's addresses,
// coherently.
unsafe impl DmaMemory for StaticDma {
    fn as_mut_ptr(&self) -> *mut u8 {
        self.memory
    }
    fn dma_addr(&self) -> DmaAddr {
        DmaAddr::new(self.memory as u64)
    }
    fn len(&self) -> usize {
        self.len
    }
}

#[derive(Debug, Default)]
struct FakeGpu {
    status: core::cell::Cell<u8>,
    device: core::cell::RefCell<Option<queue::DeviceSide>>,
}

const GPU_GET_DISPLAY_INFO: u32 = 0x0100;
const GPU_OK_NODATA: u32 = 0x1100;
const GPU_OK_DISPLAY_INFO: u32 = 0x1101;

impl FakeGpu {
    fn put32(address: u64, value: u32) {
        // SAFETY: a response buffer the driver posted, inside one of the statics.
        unsafe { (address as *mut u32).write_volatile(value.to_le()) }
    }
}

impl Transport for FakeGpu {
    fn device_type(&self) -> u32 {
        virtio::device_type::GPU
    }
    fn status(&self) -> u8 {
        self.status.get()
    }
    fn set_status(&self, status: u8) {
        self.status.set(status);
    }
    fn device_features(&self) -> u64 {
        virtio::feature::VERSION_1
    }
    fn set_driver_features(&self, _: u64) {}
    fn max_queue_size(&self, queue: u16) -> u16 {
        if queue == 0 {
            virtio_gpu::QUEUE_SIZE
        } else {
            0
        }
    }
    fn set_up_queue(
        &self,
        _: u16,
        size: u16,
        addresses: &virtio::QueueAddresses,
    ) -> Result<(), virtio::Error> {
        let memory = addresses.descriptors.get() as *mut u8;
        // SAFETY: the queue the driver set up at the start of `GPU_CONTROL`, which outlives
        // this device.
        *self.device.borrow_mut() = Some(unsafe { queue::DeviceSide::new(memory, size) });
        Ok(())
    }
    fn notify(&self, _: u16) {
        let mut device = self.device.borrow_mut();
        let Some(device) = device.as_mut() else {
            return;
        };
        while let Some(head) = device.next_available() {
            let (request, _, _, next) = device.descriptor(head);
            let (response, len, _, _) = device.descriptor(next);
            // SAFETY: the request the driver posted, inside `GPU_CONTROL`.
            let command = unsafe { (request.get() as *const u32).read_volatile() };
            if u32::from_le(command) == GPU_GET_DISPLAY_INFO {
                Self::put32(response.get(), GPU_OK_DISPLAY_INFO);
                Self::put32(response.get() + 32, GPU_MODE.width);
                Self::put32(response.get() + 36, GPU_MODE.height);
                Self::put32(response.get() + 40, 1);
            } else {
                Self::put32(response.get(), GPU_OK_NODATA);
            }
            device.put_used(head, len);
        }
    }
    fn read_config8(&self, _: usize) -> u8 {
        0
    }
    fn write_config8(&self, _: usize, _: u8) {}
    fn read_config32(&self, _: usize) -> u32 {
        1
    }
}

fn virtio_gpu_flush_fake(n: u64) {
    let control = StaticDma::of(&GPU_CONTROL);
    let Ok(mut gpu) = VirtioGpu::new(FakeGpu::default(), control, &mut || true) else {
        panic!("virtio_gpu_flush_fake: the fake GPU could not be set up");
    };
    let framebuffer = StaticDma::of(&GPU_FRAMEBUFFER);
    if gpu
        .attach_framebuffer(framebuffer, GPU_MODE, &mut || true)
        .is_err()
    {
        panic!("virtio_gpu_flush_fake: the fake GPU refused the framebuffer");
    }
    for _ in 0..n {
        black_box(gpu.flush(black_box(&[GPU_DAMAGE]), &mut || true).ok());
    }
}

static INPUT_MEMORY: QueueMemory<{ virtio_input::MEMORY_BYTES }> =
    QueueMemory(core::cell::UnsafeCell::new([0; virtio_input::MEMORY_BYTES]));

#[derive(Debug, Default)]
struct IdleInputDevice {
    status: core::cell::Cell<u8>,
}

impl Transport for IdleInputDevice {
    fn device_type(&self) -> u32 {
        virtio::device_type::INPUT
    }
    fn status(&self) -> u8 {
        self.status.get()
    }
    fn set_status(&self, status: u8) {
        self.status.set(status);
    }
    fn device_features(&self) -> u64 {
        virtio::feature::VERSION_1
    }
    fn set_driver_features(&self, _: u64) {}
    fn max_queue_size(&self, queue: u16) -> u16 {
        if queue == 0 {
            virtio_input::QUEUE_SIZE
        } else {
            0
        }
    }
    fn set_up_queue(
        &self,
        _: u16,
        _: u16,
        _: &virtio::QueueAddresses,
    ) -> Result<(), virtio::Error> {
        Ok(())
    }
    fn notify(&self, _: u16) {}
    fn read_config8(&self, _: usize) -> u8 {
        0
    }
    fn write_config8(&self, _: usize, _: u8) {}
    fn read_config32(&self, _: usize) -> u32 {
        0
    }
}

fn virtio_input_poll_idle(n: u64) {
    let memory = StaticDma::of(&INPUT_MEMORY);
    let Ok(mut device) = VirtioInput::new(IdleInputDevice::default(), memory, &mut || true) else {
        panic!("virtio_input_poll_idle: the fake input device could not be set up");
    };
    for _ in 0..n {
        black_box(device.poll(black_box(16), &mut |event| {
            black_box(event);
        }));
    }
}

static BLOCK_MEMORY: QueueMemory<{ virtio_block::MEMORY_BYTES }> =
    QueueMemory(core::cell::UnsafeCell::new([0; virtio_block::MEMORY_BYTES]));

const BLOCK_DISK_SECTORS: u32 = 1 << 16;

#[derive(Debug, Default)]
struct InstantDisk {
    status: core::cell::Cell<u8>,
    device: core::cell::RefCell<Option<queue::DeviceSide>>,
}

impl Transport for InstantDisk {
    fn device_type(&self) -> u32 {
        virtio::device_type::BLOCK
    }
    fn status(&self) -> u8 {
        self.status.get()
    }
    fn set_status(&self, status: u8) {
        self.status.set(status);
    }
    fn device_features(&self) -> u64 {
        virtio::feature::VERSION_1
    }
    fn set_driver_features(&self, _: u64) {}
    fn max_queue_size(&self, queue: u16) -> u16 {
        if queue == 0 {
            virtio_block::QUEUE_SIZE
        } else {
            0
        }
    }
    fn set_up_queue(
        &self,
        _: u16,
        size: u16,
        addresses: &virtio::QueueAddresses,
    ) -> Result<(), virtio::Error> {
        let memory = addresses.descriptors.get() as *mut u8;
        // SAFETY: the queue the driver set up at the start of `BLOCK_MEMORY`, which outlives
        // this device.
        *self.device.borrow_mut() = Some(unsafe { queue::DeviceSide::new(memory, size) });
        Ok(())
    }
    fn notify(&self, _: u16) {
        let mut device = self.device.borrow_mut();
        let Some(device) = device.as_mut() else {
            return;
        };
        while let Some(head) = device.next_available() {
            let (_, _, _, data) = device.descriptor(head);
            let (_, len, _, status) = device.descriptor(data);
            let (status, _, _, _) = device.descriptor(status);
            // SAFETY: the status byte the driver posted, inside `BLOCK_MEMORY`.
            unsafe { (status.get() as *mut u8).write_volatile(virtio_block::status::OK) };
            device.put_used(head, len + 1);
        }
    }
    fn read_config8(&self, _: usize) -> u8 {
        0
    }
    fn write_config8(&self, _: usize, _: u8) {}
    fn read_config32(&self, offset: usize) -> u32 {
        match offset {
            virtio_block::config::CAPACITY_OFFSET => BLOCK_DISK_SECTORS,
            _ => 0,
        }
    }
}

fn virtio_blk_read_fake(n: u64) {
    let memory = StaticDma::of(&BLOCK_MEMORY);
    let Ok(mut disk) = VirtioBlock::new(InstantDisk::default(), memory, &mut || true) else {
        panic!("virtio_blk_read_fake: the fake disk could not be set up");
    };
    let mut buffer = [0u8; BLOCK_READ_BYTES];
    if disk.read(0, &mut buffer, &mut || true).is_err() {
        panic!("virtio_blk_read_fake: the fake disk could not be read");
    }
    let sectors = (BLOCK_READ_BYTES / virtio_block::SECTOR_SIZE) as u64;
    for i in 0..n {
        let sector = i % 1024 * sectors;
        black_box(disk.read(black_box(sector), &mut buffer, &mut || true).ok());
        black_box(&mut buffer);
    }
}

const FAT_FILE_CLUSTERS: usize = 4;
const FAT_CLUSTER_BYTES: usize = 4096;

struct MemoryDisk(alloc::vec::Vec<u8>);

impl crate::block::BlockDevice for MemoryDisk {
    fn sectors(&self) -> u64 {
        (self.0.len() / crate::block::SECTOR_SIZE) as u64
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn read(
        &mut self,
        sector: u64,
        buffer: &mut [u8],
        _: &mut crate::devices::Deadline,
    ) -> Result<(), crate::block::BlockError> {
        let start = sector as usize * crate::block::SECTOR_SIZE;
        let bytes = self
            .0
            .get(start..start + buffer.len())
            .ok_or(crate::block::BlockError::OutOfRange)?;
        buffer.copy_from_slice(bytes);
        Ok(())
    }
    fn write(
        &mut self,
        _: u64,
        _: &[u8],
        _: &mut crate::devices::Deadline,
    ) -> Result<(), crate::block::BlockError> {
        Err(crate::block::BlockError::ReadOnly)
    }
}

fn fat_image() -> alloc::vec::Vec<u8> {
    let sector = crate::block::SECTOR_SIZE;
    let data_start = 3 * sector;
    let mut image = alloc::vec![0u8; data_start + FAT_FILE_CLUSTERS * FAT_CLUSTER_BYTES];
    let total = (image.len() / sector) as u16;
    image[..3].copy_from_slice(&[0xeb, 0x3c, 0x90]);
    image[11..13].copy_from_slice(&(sector as u16).to_le_bytes());
    image[13] = (FAT_CLUSTER_BYTES / sector) as u8;
    image[14] = 1;
    image[16] = 1;
    image[17] = 16;
    image[19..21].copy_from_slice(&total.to_le_bytes());
    image[21] = 0xf8;
    image[22] = 1;
    image[510..512].copy_from_slice(&[0x55, 0xaa]);
    let fat = sector;
    image[fat..fat + 9].copy_from_slice(&[0xf8, 0xff, 0xff, 0x03, 0x40, 0x00, 0x05, 0xf0, 0xff]);
    let root = 2 * sector;
    image[root..root + 11].copy_from_slice(b"FILE    BIN");
    image[root + 11] = 0x20;
    image[root + 26] = 2;
    let size = (FAT_FILE_CLUSTERS * FAT_CLUSTER_BYTES) as u32;
    image[root + 28..root + 32].copy_from_slice(&size.to_le_bytes());
    image
}

fn fat_read_4k<P: Platform>(n: u64) {
    use crate::vfs::FileSystem;
    let disk = Box::new(MemoryDisk(fat_image()));
    let sleeping = crate::sync::Sleeping::on::<P>();
    let Ok(fat) =
        crate::vfs::fat::Fat::mount(disk, crate::devices::Deadline::after::<P>, sleeping, (0, 0))
    else {
        panic!("fat_read_4k: the image could not be mounted");
    };
    let Some(file) = fat.lookup(crate::vfs::fat::ROOT, b"file.bin") else {
        panic!("fat_read_4k: the file is missing");
    };
    let mut buffer = [0u8; FAT_CLUSTER_BYTES];
    if fat.read_into(file, 0, &mut buffer) != Ok(FAT_CLUSTER_BYTES) {
        panic!("fat_read_4k: the file could not be read");
    }
    for i in 0..n {
        let offset = (i % FAT_FILE_CLUSTERS as u64) * FAT_CLUSTER_BYTES as u64;
        black_box(fat.read_into(file, black_box(offset), &mut buffer).ok());
        black_box(&mut buffer);
    }
}

type BenchEggFs = crate::vfs::eggfs::EggFs<eggos_eggfs::memory::MemoryDisk>;

type BenchFolder = crate::vfs::eggfs::Folder<eggos_eggfs::memory::MemoryDisk>;

const EGGFS_DISK_BLOCKS: usize = 512;

const EGGFS_FILE_BLOCKS: u64 = 64;

static EGGFS_FOLDER: core::sync::atomic::AtomicPtr<(BenchFolder, u64)> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

fn eggfs_folder<P: Platform>() -> &'static (BenchFolder, u64) {
    use crate::vfs::{FileSystem, NodeKind, WriteAt};
    use core::sync::atomic::Ordering;
    let made = EGGFS_FOLDER.load(Ordering::Acquire);
    if !made.is_null() {
        // SAFETY: a non-null pointer is a leaked `(BenchFolder, u64)`, stored once below and
        // never freed.
        return unsafe { &*made };
    }
    let mut disk = eggos_eggfs::memory::MemoryDisk::new(EGGFS_DISK_BLOCKS);
    let Ok(()) = eggos_eggfs::format(&mut disk, 0) else {
        panic!("eggfs: the memory disk could not be formatted");
    };
    let Ok((volume, _)) = eggos_eggfs::Volume::mount(disk) else {
        panic!("eggfs: the memory disk could not be mounted");
    };
    let sleeping = crate::sync::Sleeping::on::<P>();
    let eggfs: &'static BenchEggFs = Box::leak(Box::new(crate::vfs::eggfs::EggFs::new(
        volume,
        (0, 0),
        sleeping,
    )));
    let Ok(folder) = eggfs.folder(b"home", 0) else {
        panic!("eggfs: no folder");
    };
    let Ok(file) = folder.create(folder.root(), b"file", NodeKind::Regular, 0o644, 0) else {
        panic!("eggfs: the file could not be made");
    };
    let block = [0x5au8; eggos_eggfs::BLOCK_SIZE];
    for _ in 0..EGGFS_FILE_BLOCKS {
        if folder.write(file, WriteAt::End, &block, 0).is_err() {
            panic!("eggfs: the file could not be written");
        }
    }
    if folder.sync().is_err() {
        panic!("eggfs: the file could not be committed");
    }
    let leaked = Box::into_raw(Box::new((folder, file)));
    EGGFS_FOLDER.store(leaked, Ordering::Release);
    // SAFETY: just leaked above, never freed.
    unsafe { &*leaked }
}

fn eggfs_read_4k<P: Platform>(n: u64) {
    use crate::vfs::FileSystem;
    let (folder, file) = eggfs_folder::<P>();
    let mut buffer = [0u8; eggos_eggfs::BLOCK_SIZE];
    for i in 0..n {
        let offset = (i % EGGFS_FILE_BLOCKS) * eggos_eggfs::BLOCK_SIZE as u64;
        black_box(folder.read_into(*file, black_box(offset), &mut buffer).ok());
        black_box(&mut buffer);
    }
}

fn eggfs_create<P: Platform>(n: u64) {
    use crate::vfs::{FileSystem, NodeKind};
    let (folder, _) = eggfs_folder::<P>();
    let root = folder.root();
    for _ in 0..n {
        black_box(
            folder
                .create(root, black_box(b"new"), NodeKind::Regular, 0o644, 1)
                .ok(),
        );
        black_box(folder.remove(root, b"new", false, 1).ok());
    }
    if folder.sync().is_err() {
        panic!("eggfs_create: the changes could not be committed");
    }
}

fn eggfs_commit<P: Platform>(n: u64) {
    use crate::vfs::FileSystem;
    let (folder, file) = eggfs_folder::<P>();
    for i in 0..n {
        black_box(folder.set_modified(*file, i).ok());
        black_box(folder.sync().ok());
    }
}

const EGGFS_BIG_DIRECTORY_NAMES: u64 = 10_000;

static EGGFS_BIG_DIRECTORY: AtomicU64 = AtomicU64::new(0);

fn eggfs_entry_name(index: u64, out: &mut [u8; 8]) -> &[u8] {
    let mut digits = [0u8; 7];
    let mut length = 0;
    let mut value = index;
    loop {
        digits[length] = b'0' + (value % 10) as u8;
        length += 1;
        value /= 10;
        if value == 0 || length == digits.len() {
            break;
        }
    }
    out[0] = b'n';
    for (position, digit) in digits[..length].iter().rev().enumerate() {
        out[1 + position] = *digit;
    }
    &out[..=length]
}

fn eggfs_big_directory<P: Platform>() -> u64 {
    use crate::vfs::{FileSystem, NodeKind};
    let made = EGGFS_BIG_DIRECTORY.load(Ordering::Acquire);
    if made != 0 {
        return made;
    }
    let (folder, file) = eggfs_folder::<P>();
    let Ok(directory) = folder.create(folder.root(), b"big", NodeKind::Directory, 0o755, 0) else {
        panic!("eggfs: the big directory could not be made");
    };
    let mut buffer = [0u8; 8];
    for index in 0..EGGFS_BIG_DIRECTORY_NAMES {
        let name = eggfs_entry_name(index, &mut buffer);
        if folder.link(*file, directory, name, 0).is_err() {
            panic!("eggfs: the big directory could not be filled");
        }
    }
    if folder.sync().is_err() {
        panic!("eggfs: the big directory could not be committed");
    }
    EGGFS_BIG_DIRECTORY.store(directory, Ordering::Release);
    directory
}

fn eggfs_lookup_10k<P: Platform>(n: u64) {
    use crate::vfs::FileSystem;
    let (folder, _) = eggfs_folder::<P>();
    let directory = eggfs_big_directory::<P>();
    let mut buffer = [0u8; 8];
    for i in 0..n {
        let index = i.wrapping_mul(7919) % EGGFS_BIG_DIRECTORY_NAMES;
        let name = eggfs_entry_name(index, &mut buffer);
        black_box(folder.lookup(directory, black_box(name)));
    }
}

struct DiscardingSink;

impl input::InputSink for DiscardingSink {
    fn bytes(&mut self, bytes: &[u8]) {
        black_box(bytes);
    }
    fn room(&self) -> usize {
        usize::MAX
    }
    fn event(&mut self, event: input::InputEvent) {
        black_box(event);
    }
    fn view(&mut self, change: crate::terminal::ViewMove) {
        black_box(change);
    }
}

fn input_key_to_bytes(n: u64) {
    let mut state = input::InputState::new();
    let keyboard = Capabilities {
        keyboard: true,
        ..Capabilities::default()
    };
    let mut report = input::PendingReport::default();
    let timing = input::Timing {
        now: 0,
        repeat_delay: 400,
        repeat_interval: 40,
        slow_keys: 0,
        bounce_keys: 0,
        mouse_keys_tick: 20,
    };
    let syn = RawEvent::new(event_type::SYN, SYN_REPORT, 0);
    for i in 0..n {
        let code = 16 + (i % 10) as u16;
        for event in [
            RawEvent::new(event_type::KEY, code, 1),
            syn,
            RawEvent::new(event_type::KEY, code, 0),
            syn,
        ] {
            state.translate(
                black_box(event),
                &keyboard,
                &mut report,
                None,
                timing,
                &mut DiscardingSink,
            );
        }
    }
}

static BENCH_EVENTS: input::EventQueue<{ input::EVENT_QUEUE_CAPACITY }> = input::EventQueue::new();

fn input_event_queue_push_pop(n: u64) {
    for i in 0..n {
        let event = input::InputEvent::PointerMove {
            x: i as u32 & 1023,
            y: 7,
        };
        black_box(BENCH_EVENTS.push(black_box(event)));
        black_box(BENCH_EVENTS.pop());
    }
}

const BENCH_COLUMNS: u16 = 80;
const BENCH_ROWS: u16 = 24;
const BENCH_STRIDE: usize = BENCH_COLUMNS as usize * GLYPH_WIDTH;

fn bench_terminal(rows: u16) -> Terminal {
    let Some(mut terminal) = Terminal::new(BENCH_COLUMNS, rows) else {
        panic!("terminal benchmark: no memory for an 80-column terminal");
    };
    terminal.set_onlcr(true);
    terminal
}

fn gfx_glyph_cell(n: u64) {
    let mut pixels = alloc::vec![0u32; BENCH_STRIDE * GLYPH_HEIGHT];
    for i in 0..n {
        let column = (i % u64::from(BENCH_COLUMNS)) as usize;
        font::draw_glyph(
            black_box(&mut pixels),
            BENCH_STRIDE,
            column * GLYPH_WIDTH,
            b'!' + (i % 90) as u8,
            TERM_FOREGROUND,
            TERM_BACKGROUND,
            false,
        );
    }
}

fn gfx_terminal_line(n: u64) {
    let mut terminal = bench_terminal(1);
    terminal.feed(b"\x1b[?25l");
    terminal.feed(&[b'x'; BENCH_COLUMNS as usize]);
    let mut pixels = alloc::vec![0u32; BENCH_STRIDE * GLYPH_HEIGHT];
    let mut damage = Damage::new();
    for _ in 0..n {
        terminal.invalidate();
        terminal.render(black_box(&mut pixels), BENCH_STRIDE, 0, 0, &mut damage);
        damage.clear();
    }
}

const SGR_LINE: &[u8] = b"\x1b[1;32meggsh\x1b[0m:\x1b[34m/usr/share\x1b[0m# ls -l --color     README.md Cargo.toml docs kernel drivers hal\r";

fn term_feed_line(n: u64) {
    let mut terminal = bench_terminal(BENCH_ROWS);
    for _ in 0..n {
        terminal.feed(black_box(SGR_LINE));
    }
    black_box(terminal.cursor());
}

fn term_scroll_line(n: u64) {
    let mut terminal = bench_terminal(BENCH_ROWS);
    let mut pixels = alloc::vec![0u32; BENCH_STRIDE * BENCH_ROWS as usize * GLYPH_HEIGHT];
    let mut damage = Damage::new();
    terminal.feed(b"\x1b[24;1H");
    terminal.render(&mut pixels, BENCH_STRIDE, 0, 0, &mut damage);
    for _ in 0..n {
        damage.clear();
        terminal.feed(black_box(b"\nscrolled"));
        terminal.render(black_box(&mut pixels), BENCH_STRIDE, 0, 0, &mut damage);
    }
}

const REFLOW_GRIDS: [(u16, u16); 2] = [(BENCH_COLUMNS, BENCH_ROWS), (100, 30)];

fn term_reflow(n: u64) {
    let mut terminal = bench_terminal(BENCH_ROWS);
    for _ in 0..eggos_drivers::terminal::HISTORY_LINES + usize::from(BENCH_ROWS) {
        terminal.feed(SGR_LINE);
        terminal.feed(b"\n");
    }
    for i in 0..n {
        let (columns, rows) = REFLOW_GRIDS[(i as usize + 1) % 2];
        black_box(terminal.resize(black_box(columns), rows));
    }
}

const BENCH_SCREEN: (u32, u32) = (1280, 800);
const BENCH_WINDOW: (u32, u32) = (656, 400);

struct BenchContents(alloc::vec::Vec<u32>);

impl Contents for BenchContents {
    fn copy_row(&self, _window: WindowId, x: u32, y: u32, out: &mut [u32]) {
        let start = (y * BENCH_WINDOW.0 + x) as usize;
        if let Some(row) = self.0.get(start..start + out.len()) {
            out.copy_from_slice(row);
        }
    }
}

fn bench_desktop(windows: u16) -> (Desktop, alloc::vec::Vec<WindowId>) {
    let Some(mut desktop) = Desktop::new(BENCH_SCREEN.0, BENCH_SCREEN.1) else {
        panic!("window benchmark: no memory for the desktop");
    };
    let ids = (0..windows)
        .map(|client| {
            let Ok(created) = desktop.create(client, 0, 0, BENCH_WINDOW.0, BENCH_WINDOW.1, 0)
            else {
                panic!("window benchmark: the desktop refused a window");
            };
            let _ = desktop.commit(
                client,
                u32::from(created.window),
                &[],
                &mut Damage::new(),
                &mut DiscardEvents,
            );
            created.window
        })
        .collect();
    (desktop, ids)
}

fn bench_screen() -> (alloc::vec::Vec<u32>, BenchContents) {
    let pixels = alloc::vec![0u32; (BENCH_SCREEN.0 * BENCH_SCREEN.1) as usize];
    let contents = (0..BENCH_WINDOW.0 * BENCH_WINDOW.1)
        .map(|at| at * 0x0101)
        .collect();
    (pixels, BenchContents(contents))
}

fn gfx_compose_four_windows(n: u64) {
    let (desktop, ids) = bench_desktop(4);
    let (mut pixels, contents) = bench_screen();
    let Some(top) = desktop.window_rect(ids[3]) else {
        panic!("window benchmark: the top window is not shown");
    };
    let rect = Rect::new(top.x - 40, top.y - 24, 64, 64);
    for _ in 0..n {
        desktop.draw(
            black_box(&mut pixels),
            BENCH_SCREEN.0 as usize,
            rect,
            &contents,
        );
    }
}

fn gfx_zoom_full_frame(n: u64) {
    let (width, height) = BENCH_SCREEN;
    let source: alloc::vec::Vec<u32> = (0..width * height).collect();
    let mut output = alloc::vec![0u32; (width * height) as usize];
    let view = eggos_drivers::desktop::ZoomView {
        level: 2,
        x: width / 4,
        y: height / 4,
    };
    for _ in 0..n {
        eggos_drivers::desktop::magnify_rows(
            black_box(&source),
            black_box(&mut output),
            width,
            view,
            Rect::new(0, 0, width, height),
        );
    }
}

fn wayland_blit_rows(n: u64) {
    use eggos_wayland::blit::{self, Rect as BlitRect};
    const WIDTH: usize = 656;
    const ROWS: usize = 16;
    let source = alloc::vec![0xff20_4060u32; WIDTH * ROWS];
    let mut window = alloc::vec![0u32; WIDTH * ROWS];
    let band = BlitRect::new(0, 0, WIDTH as u32, ROWS as u32);
    for _ in 0..n {
        blit::copy_opaque_rows(
            black_box(&source),
            WIDTH,
            black_box(&mut window),
            WIDTH,
            band,
        );
    }
}

const TRANSLATE_BENCH_PATTERN: [[u8; 3]; 3] =
    [[0x48, 0x01, 0xd8], [0x48, 0x29, 0xca], [0x48, 0x31, 0xf7]];
const TRANSLATE_BENCH_ARITHMETIC: usize = 15;
const TRANSLATE_BENCH_BACK_BRANCH: [u8; 6] = [0x0f, 0x85, 0xcd, 0xff, 0xff, 0xff];
const TRANSLATE_BENCH_BYTES: usize = 3 * TRANSLATE_BENCH_ARITHMETIC + 6 + 1;
const TRANSLATE_BENCH_ADDRESS: u64 = 0x1_4000_1000;

fn translate_bench_code() -> [u8; TRANSLATE_BENCH_BYTES] {
    let mut code = [0u8; TRANSLATE_BENCH_BYTES];
    for index in 0..TRANSLATE_BENCH_ARITHMETIC {
        code[3 * index..3 * index + 3].copy_from_slice(&TRANSLATE_BENCH_PATTERN[index % 3]);
    }
    let branch = 3 * TRANSLATE_BENCH_ARITHMETIC;
    code[branch..branch + 6].copy_from_slice(&TRANSLATE_BENCH_BACK_BRANCH);
    code[branch + 6] = 0xc3;
    code
}

fn translate_block_16(n: u64) {
    use eggos_translate::codegen::{CodegenMode, Flags, form_block, translate_block};
    let code = translate_bench_code();
    let mode = CodegenMode {
        lse: true,
        ..CodegenMode::default()
    };
    for _ in 0..n {
        let block = form_block(
            black_box(&code),
            TRANSLATE_BENCH_ADDRESS,
            TRANSLATE_BENCH_ADDRESS,
        );
        let _ = black_box(translate_block(&block, mode, Flags::ALL));
    }
}

const PHOTO_640X480: &[u8] = include_bytes!("../../image/testdata/photo-640x480.jpg");

fn image_decode_jpeg_640x480(n: u64) {
    let limits = eggos_image::Limits::DEFAULT;
    let mut decoded = None;
    for _ in 0..n {
        decoded = Some(black_box(eggos_image::decode(
            black_box(PHOTO_640X480),
            &limits,
        )));
    }
    assert!(
        decoded.is_none_or(|image| image.is_ok()),
        "image benchmark: the photo does not decode"
    );
}

fn window_commit_line(n: u64) {
    let (mut desktop, ids) = bench_desktop(4);
    let (mut pixels, contents) = bench_screen();
    let band = [Rect::new(0, 192, BENCH_WINDOW.0, GLYPH_HEIGHT as u32)];
    let mut damage = Damage::new();
    for _ in 0..n {
        damage.clear();
        let _ = desktop.commit(3, u32::from(ids[3]), &band, &mut damage, &mut DiscardEvents);
        for &rect in damage.rects() {
            desktop.draw(
                black_box(&mut pixels),
                BENCH_SCREEN.0 as usize,
                rect,
                &contents,
            );
        }
    }
}

fn window_hit_test(n: u64) {
    let (mut desktop, ids) = bench_desktop(8);
    let Some(bottom) = desktop.content_rect(ids[0]) else {
        panic!("window benchmark: the bottom window is not shown");
    };
    let mut damage = Damage::new();
    for i in 0..n {
        let x = bottom.x + 10 + (i % 2) as u32 * 300;
        desktop.pointer_moved(x, bottom.y + 10, &mut damage, &mut DiscardEvents);
        damage.clear();
    }
    black_box(desktop.focused_window());
}

fn bench_table_cell(_data: u32, row: usize, column: usize, out: &mut ToolkitText<64>) {
    let _ = write!(out, "{row}:{column}");
}

const BENCH_TABLE_COLUMNS: [Column; 4] = [
    Column::new("Name", 160, Align::Start),
    Column::new("Size", 80, Align::End),
    Column::new("Kind", 80, Align::Start),
    Column::new("Modified", 120, Align::Start),
];
const BENCH_TABLE_SIZE: (i32, i32) = (400, 300);

fn toolkit_table_layout_1000_rows(n: u64) {
    let mut tree = Box::new(WidgetTree::<2>::new());
    let table = Kind::table("Files", &BENCH_TABLE_COLUMNS, 1000, bench_table_cell, 0);
    let Some(id) = tree.add(None, Place::fill(), table) else {
        panic!("toolkit benchmark: the table does not fit its tree");
    };
    let (width, height) = BENCH_TABLE_SIZE;
    tree.resize(width, height);
    tree.set_scroll(id, 0, 24);
    let mut pixels = alloc::vec![0u32; (width * height) as usize];
    for _ in 0..n {
        tree.resize(width, height);
        tree.render(black_box(&mut pixels), width as u32, height as u32, 1);
    }
    black_box(&pixels);
}

const PANGRAM: &str = "the quick brown fox jumps over the lazy dog ";
const WRAP_BREAK_EVERY: usize = 400;
const WRAP_WIDTH: i32 = 384;

fn text_area_wrap_64k(n: u64) {
    let mut text = alloc::string::String::with_capacity(TEXT_AREA_CAPACITY);
    let mut since_break = 0;
    while text.len() + PANGRAM.len() < TEXT_AREA_CAPACITY {
        text.push_str(PANGRAM);
        since_break += PANGRAM.len();
        if since_break >= WRAP_BREAK_EVERY {
            text.push('\n');
            since_break = 0;
        }
    }
    // SAFETY: every field of `Store` is an integer or an array of integers, so all-zero bytes
    // are a valid value; `set` gives it its text and `wrap_all` its line index before use.
    let mut store = unsafe { Box::<Store>::new_zeroed().assume_init() };
    store.set(&text);
    for _ in 0..n {
        store.wrap_all(black_box(WRAP_WIDTH));
    }
    black_box(store.line_count());
}

const DEVICE_TREE: &[u8] = include_bytes!("../../hal/src/fdt/testdata/qemu-aarch64-virt.dtb");

fn device_tree_walk(n: u64) {
    for _ in 0..n {
        let Ok(tree) = Fdt::new(black_box(DEVICE_TREE)) else {
            return;
        };
        let devices = tree
            .nodes()
            .filter_map(Result::ok)
            .filter(|node| node.enabled && !node.compatible.is_empty())
            .count();
        black_box(devices);
    }
}

fn breakpoint_round_trip<P: Platform>(n: u64) {
    for _ in 0..n {
        P::breakpoint();
    }
}

fn timer_arm<P: Platform>(n: u64) {
    let far = P::clock_ticks()
        .saturating_add(P::clock_frequency().saturating_mul(3600))
        .min(u64::MAX - n);
    for i in 0..n {
        P::set_timer_deadline(far + i);
    }
}

fn timer_interrupt_round_trip<P: Platform>(n: u64) {
    let this = cpu::current::<P>();
    for _ in 0..n {
        let before = this.unseen_by_scheduler();
        P::set_timer_deadline(0);
        while this.unseen_by_scheduler() == before {
            P::wait_for_interrupt();
        }
    }
}

fn frame_allocate_untouched(n: u64) {
    let mut map = MemoryMap::new();
    map.add_ram(PhysicalRange::from_start_length(
        1 << 40,
        2 * n * FRAME_SIZE,
    ));
    let mut frames = FrameAllocator::new(&map, 0);
    for _ in 0..n {
        black_box(frames.allocate());
    }
}

fn frame_free_allocate(n: u64) {
    #[repr(C, align(4096))]
    struct Page(core::mem::MaybeUninit<[u8; FRAME_SIZE as usize]>);
    let mut page = Page(core::mem::MaybeUninit::uninit());
    let mut map = MemoryMap::new();
    map.add_ram(PhysicalRange::from_start_length(
        (&raw mut page).expose_provenance() as u64,
        FRAME_SIZE,
    ));
    let mut frames = FrameAllocator::new(&map, 0);
    let Some(mut frame) = frames.allocate() else {
        return;
    };
    for _ in 0..n {
        // SAFETY: `frame` came from `frames` and nothing uses it; it is `page`, which lives
        // until the end of this function, so the allocator may write its link there.
        unsafe { frames.free(black_box(frame)) };
        frame = frames.allocate().unwrap_or(frame);
    }
    black_box(&mut page);
}

fn frame_contiguous_allocate_free(n: u64) {
    let mut frames = FRAMES.lock();
    let Some(frames) = frames.as_mut() else {
        return;
    };
    for _ in 0..n {
        if let Some(block) = frames.allocate_contiguous(black_box(2)) {
            // SAFETY: allocated just above with order 2 and not used.
            unsafe { frames.free_contiguous(black_box(block), 2) };
        }
    }
}

fn heap_allocate_free_small(n: u64) {
    let layout = Layout::new::<[u64; 4]>();
    for _ in 0..n {
        // SAFETY: the layout has a non-zero size.
        let pointer = unsafe { HEAP.alloc(black_box(layout)) };
        if !pointer.is_null() {
            // SAFETY: allocated just above with `layout` and not used.
            unsafe { HEAP.dealloc(black_box(pointer), layout) };
        }
    }
}

fn thread_yield_round_trip<P: Platform>(n: u64) {
    let Ok(other) = thread::spawn::<P, _>(move || {
        for _ in 0..n {
            thread::yield_now::<P>();
        }
    }) else {
        return;
    };
    for _ in 0..n {
        thread::yield_now::<P>();
    }
    other.join::<P>();
}

fn preemption_point_idle<P: Platform>(n: u64) {
    for _ in 0..n {
        thread::preemption_point::<P>();
    }
}

fn wait_queue_wake_empty<P: Platform>(n: u64) {
    static QUEUE: thread::WaitQueue = thread::WaitQueue::new();
    for _ in 0..n {
        black_box(black_box(&QUEUE).wake_one::<P>());
    }
}

fn thread_wait_wake_round_trip<P: Platform>(n: u64) {
    static TURN: AtomicU64 = AtomicU64::new(0);
    static BOOT: thread::WaitQueue = thread::WaitQueue::new();
    static OTHER: thread::WaitQueue = thread::WaitQueue::new();
    TURN.store(0, Ordering::Relaxed);
    let Ok(other) = thread::spawn::<P, _>(move || {
        for turn in 0..n {
            OTHER.wait_until::<P>(|| TURN.load(Ordering::Relaxed) == 2 * turn + 1);
            TURN.store(2 * turn + 2, Ordering::Relaxed);
            BOOT.wake_one::<P>();
        }
    }) else {
        return;
    };
    for turn in 0..n {
        TURN.store(2 * turn + 1, Ordering::Relaxed);
        OTHER.wake_one::<P>();
        BOOT.wait_until::<P>(|| TURN.load(Ordering::Relaxed) == 2 * turn + 2);
    }
    other.join::<P>();
}

fn futex_wake_empty<P: Platform>(n: u64) {
    const KEY: Key = Key::new(u32::MAX, 0x1000, false);
    for _ in 0..n {
        black_box(futex::wake::<P>(black_box(KEY), u32::MAX, 1));
    }
}

fn futex_wait_wake_round_trip<P: Platform>(n: u64) {
    const BOOT: Key = Key::new(u32::MAX, 0x1000, false);
    const OTHER: Key = Key::new(u32::MAX, 0x2000, false);
    static TURN: AtomicU64 = AtomicU64::new(0);
    fn wait_for_turn<P: Platform>(key: Key, turn: u64) {
        while TURN.load(Ordering::Relaxed) != turn {
            let _ = futex::wait::<P>(key, u32::MAX, u64::MAX, || {
                match TURN.load(Ordering::Relaxed) == turn {
                    true => Err(Errno::EAGAIN),
                    false => Ok(()),
                }
            });
        }
    }
    TURN.store(0, Ordering::Relaxed);
    let Ok(other) = thread::spawn::<P, _>(move || {
        for turn in 0..n {
            wait_for_turn::<P>(OTHER, 2 * turn + 1);
            TURN.store(2 * turn + 2, Ordering::Relaxed);
            futex::wake::<P>(BOOT, u32::MAX, 1);
        }
    }) else {
        return;
    };
    for turn in 0..n {
        TURN.store(2 * turn + 1, Ordering::Relaxed);
        futex::wake::<P>(OTHER, u32::MAX, 1);
        wait_for_turn::<P>(BOOT, 2 * turn + 2);
    }
    other.join::<P>();
}

fn syscall_round_trip<P: Platform>(memory: &mut Memory<P>, n: u64) {
    // SAFETY: `memory.page_tables` are the kernel's tables, active on this CPU, the only one
    // the benchmarks run on.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let mut context = Process::<P>::test_program_context(|program| program.null_syscalls);
    program.with_active(|| {
        let mut calls = 0;
        while calls < n {
            // SAFETY: interrupts are masked, as the kernel runs; the program's address space is
            // active, sharing the kernel's half; nothing here switches threads or address
            // spaces before `run_user` returns. An interrupt in between is not counted.
            if unsafe { P::run_user(&mut context) } == UserExit::Syscall {
                calls += 1;
            }
        }
    });
}

fn process_syscall_round_trip<P: Platform>(memory: &mut Memory<P>, n: u64) {
    // SAFETY: `memory.page_tables` are the kernel's tables, active on this CPU, the only one
    // the benchmarks run on.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let context = Process::<P>::test_program_context(|program| program.null_syscalls);
    let mut calls = 0;
    let Ok(thread) = process::spawn::<P, _>(Arc::new(program), context, move |_, _, exit| {
        if exit == UserExit::Syscall {
            calls += 1;
        }
        if calls < n {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }) else {
        return;
    };
    thread.join::<P>();
}

fn linux_syscall_round_trip<P: Platform>(memory: &mut Memory<P>, n: u64) {
    // SAFETY: as in `process_syscall_round_trip`.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let context = Process::<P>::test_program_context(|program| program.linux_unknown_syscalls);
    let mut linux_thread = Box::new(linux::thread::LinuxThread::first(&program));
    let mut calls = 0;
    let Ok(thread) =
        process::spawn::<P, _>(Arc::new(program), context, move |process, context, exit| {
            if exit == UserExit::Syscall {
                calls += 1;
            }
            if calls < n {
                linux::handle(process, &mut linux_thread, context, exit)
            } else {
                ControlFlow::Break(())
            }
        })
    else {
        return;
    };
    thread.join::<P>();
}

fn linux_exec_load<P: Platform>(memory: &mut Memory<P>, n: u64) {
    let image = selftest::linux_start_only_image::<P>();
    let arguments = selftest::LINUX_START_ARGUMENTS.map(str::as_bytes);
    let environment = selftest::LINUX_START_ENVIRONMENT.map(str::as_bytes);
    for _ in 0..n {
        // SAFETY: as in `process_syscall_round_trip`.
        let mut process = unsafe { Process::<P>::new(&memory.page_tables) }
            .expect("there is memory for a process");
        let context = exec::load(&mut process, &image, b"/bench", &arguments, &environment)
            .expect("the self-test's image loads");
        black_box(context);
    }
}

fn linux_execve<P: Platform>(memory: &mut Memory<P>, n: u64) {
    const PROGRAM: &[u8] = b"/usr/libexec/eggos-selftest";
    let Ok(node) = crate::vfs::resolve(crate::vfs::root(), crate::vfs::root(), PROGRAM) else {
        return;
    };
    let image = node.read(0, node.attributes().size as usize);
    let mut count = [0u8; 20];
    let mut first = count.len();
    let mut left = n;
    loop {
        first -= 1;
        count[first] = b'0' + (left % 10) as u8;
        left /= 10;
        if left == 0 {
            break;
        }
    }
    let arguments: [&[u8]; 3] = [PROGRAM, b"exec-loop", &count[first..]];
    // SAFETY: as in `process_syscall_round_trip`.
    let mut process =
        unsafe { Process::<P>::new(&memory.page_tables) }.expect("there is memory for a process");
    let context = exec::load(&mut process, image, PROGRAM, &arguments, &[])
        .expect("the runtime's self-test program loads");
    let process = Arc::new(process);
    linux::spawn::<P>(process.clone(), context)
        .expect("there is memory for the program's thread")
        .join::<P>();
    assert_eq!(
        process.exit_status(),
        Some(process::ProcessExit::Exited(0)),
        "the exec loop ran to its end"
    );
}

fn linux_fork<P: Platform>(memory: &mut Memory<P>, n: u64) {
    run_process_loop(memory, b"fork-loop", n);
}

fn linux_fork_touch<P: Platform>(memory: &mut Memory<P>, n: u64) {
    run_process_loop(memory, b"fork-touch-loop", n);
}

fn linux_vfork_exec<P: Platform>(memory: &mut Memory<P>, n: u64) {
    run_process_loop(memory, b"spawn-loop", n);
}

fn run_process_loop<P: Platform>(memory: &mut Memory<P>, mode: &[u8], n: u64) {
    const PROGRAM: &[u8] = b"/usr/libexec/eggos-selftest";
    let Ok(node) = crate::vfs::resolve(crate::vfs::root(), crate::vfs::root(), PROGRAM) else {
        return;
    };
    let image = node.read(0, node.attributes().size as usize);
    let mut count = [0u8; 20];
    let mut first = count.len();
    let mut left = n;
    loop {
        first -= 1;
        count[first] = b'0' + (left % 10) as u8;
        left /= 10;
        if left == 0 {
            break;
        }
    }
    let arguments: [&[u8]; 3] = [PROGRAM, mode, &count[first..]];
    // SAFETY: as in `process_syscall_round_trip`.
    let mut process =
        unsafe { Process::<P>::new(&memory.page_tables) }.expect("there is memory for a process");
    let context = exec::load(&mut process, image, PROGRAM, &arguments, &[])
        .expect("the runtime's self-test program loads");
    let process = Arc::new(process);
    linux::spawn::<P>(process.clone(), context)
        .expect("there is memory for the program's thread")
        .join::<P>();
    let session = process.id().get();
    while linux::process_table::TABLE.lock().in_session(session) > 0 {
        thread::yield_now::<P>();
    }
    assert_eq!(
        process.exit_status(),
        Some(process::ProcessExit::Exited(0)),
        "the process loop ran to its end"
    );
}

fn linux_epoll_wake<P: Platform>(memory: &mut Memory<P>, n: u64) {
    use linux::descriptors::{EventFile, FileKind};
    use linux::{epoll, eventfd};
    // SAFETY: as in `process_syscall_round_trip`.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let mut thread = linux::thread::LinuxThread::first(&program);
    let nonblocking = u64::from(eventfd::flag::NONBLOCK);
    let counter_fd =
        eventfd::eventfd2(&program, &thread, 0, nonblocking).expect("a descriptor is free");
    let epoll_fd = epoll::epoll_create1(&program, &thread, 0).expect("a descriptor is free");
    let counter_file = thread.files().file(counter_fd).expect("it was just opened");
    let epoll_file = thread.files().file(epoll_fd).expect("it was just opened");
    let (FileKind::Event(EventFile::EventFd(counter)), FileKind::Event(EventFile::Epoll(epoll))) =
        (counter_file.kind(), epoll_file.kind())
    else {
        unreachable!("eventfd2 and epoll_create1 open these")
    };
    epoll
        .add(&counter_file, counter_fd as u32, epoll::event::IN, 1)
        .expect("there is memory for the item");
    let program = Arc::new(program);
    let mut events = [(0u32, 0u64); 4];
    for _ in 0..n {
        black_box(counter.add(black_box(1)));
        let polled = epoll::wait::<P>(&program, &mut thread, epoll, &mut events, None);
        black_box((polled, counter.take()));
    }
}

const PAGE_FAULT_CHUNK: u64 = 512;

fn linux_page_fault<P: Platform>(memory: &mut Memory<P>, n: u64) {
    const TOP: u64 = 0x1000_0000;
    let mut left = n;
    while left > 0 {
        let pages = left.min(PAGE_FAULT_CHUNK);
        left -= pages;
        // SAFETY: as in `process_syscall_round_trip`.
        let mut program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
            .expect("the test program fits in memory");
        program
            .add_region(TOP - pages * FRAME_SIZE, TOP, Attributes::USER_READ_WRITE)
            .expect("the region is in user space");
        let start = Process::<P>::test_program_context(|program| program.stack_growth).pc();
        let context = UserContext::new(start, TOP - 16);
        let Ok(thread) = linux::spawn::<P>(Arc::new(program), context) else {
            return;
        };
        thread.join::<P>();
    }
}

fn linux_mmap_munmap<P: Platform>(memory: &mut Memory<P>, n: u64) {
    use linux::memory::{map, prot};
    const LENGTH: u64 = 16 * FRAME_SIZE;
    // SAFETY: as in `process_syscall_round_trip`.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let flags = map::PRIVATE | map::ANONYMOUS;
    program.with_active(|| {
        for _ in 0..n {
            let start =
                linux::memory::mmap(&program, 0, LENGTH, prot::READ | prot::WRITE, flags, 0)
                    .expect("16 pages fit");
            linux::memory::munmap(&program, core::hint::black_box(start), LENGTH)
                .expect("the pages were just mapped");
        }
    });
}

fn linux_unix_stream_send_recv(n: u64) {
    use linux::unix_socket::{PeerCredentials, Taken, UnixSocket};
    let (first, second) = UnixSocket::pair(PeerCredentials::NONE);
    let (sending, side) = first.connected().expect("a pair is connected");
    let (receiving, other) = second.connected().expect("a pair is connected");
    let message = [0x5a_u8; 64];
    let mut buffer = [0u8; 64];
    for _ in 0..n {
        let sent = sending
            .send(side, black_box(&message), &mut None)
            .expect("the queue has room");
        let taken = receiving.receive(other, black_box(&mut buffer), true);
        black_box((sent, matches!(taken, Taken::Bytes { count: 64, .. })));
    }
}

fn linux_memfd_map_unmap<P: Platform>(memory: &mut Memory<P>, n: u64) {
    use linux::descriptors::{Descriptors, FileKind, OpenFile, open_flag};
    use linux::memfd::MemoryFile;
    use linux::memory::{MappedFile, map, prot};
    const LENGTH: u64 = 16 * FRAME_SIZE;
    // SAFETY: as in `process_syscall_round_trip`.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let file = MemoryFile::new(0);
    file.allocate(0, LENGTH).expect("16 frames are free");
    let files = Descriptors::with_console_streams();
    let open = alloc::sync::Arc::new(OpenFile::new(FileKind::MemoryFile(file), open_flag::RDWR));
    let fd = files
        .lock()
        .open(alloc::sync::Arc::clone(&open), false, 64)
        .expect("descriptor 3 is free");
    let mapped = MappedFile {
        files: &files,
        fd: u64::from(fd),
    };
    program.with_active(|| {
        for _ in 0..n {
            let start = linux::memory::mmap_file(
                &program,
                0,
                LENGTH,
                prot::READ | prot::WRITE,
                map::SHARED,
                mapped,
                0,
            )
            .expect("16 pages fit");
            linux::memory::munmap(&program, black_box(start), LENGTH)
                .expect("the pages were just mapped");
        }
    });
}

fn linux_file_map_read_unmap<P: Platform>(memory: &mut Memory<P>, n: u64) {
    use linux::descriptors::{Descriptors, FileKind, OpenFile, open_flag};
    use linux::memory::{MappedFile, map, prot};
    const PROGRAM: &[u8] = b"/usr/libexec/eggos-selftest";
    const PAGES: u64 = 16;
    let Ok(node) = crate::vfs::resolve(crate::vfs::root(), crate::vfs::root(), PROGRAM) else {
        return;
    };
    let length = (node.attributes().size / FRAME_SIZE).min(PAGES) * FRAME_SIZE;
    if length == 0 {
        return;
    }
    // SAFETY: as in `process_syscall_round_trip`.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let files = Descriptors::with_console_streams();
    let open = alloc::sync::Arc::new(OpenFile::new(FileKind::Regular(node), open_flag::RDONLY));
    let fd = files
        .lock()
        .open(open, false, 64)
        .expect("descriptor 3 is free");
    let mapped = MappedFile {
        files: &files,
        fd: u64::from(fd),
    };
    let mut word = [0u8; 8];
    program.with_active(|| {
        for _ in 0..n {
            let start =
                linux::memory::mmap_file(&program, 0, length, prot::READ, map::PRIVATE, mapped, 0)
                    .expect("16 pages fit");
            for page in (start..start + length).step_by(FRAME_SIZE as usize) {
                program
                    .read_user_memory(page, &mut word)
                    .expect("the file's pages are read");
            }
            black_box(word);
            linux::memory::munmap(&program, black_box(start), length)
                .expect("the pages were just mapped");
        }
    });
}

fn linux_descriptor_lookup(n: u64) {
    let files = linux::descriptors::Descriptors::with_console_streams();
    for _ in 0..n {
        let file = files
            .file(black_box(1))
            .expect("descriptor 1 is the console");
        black_box(file.is_writable());
    }
}

fn linux_dup3_close<P: Platform>(memory: &mut Memory<P>, n: u64) {
    use linux::descriptors::{self, Descriptors, open_flag};
    // SAFETY: as in `process_syscall_round_trip`.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let files = Descriptors::with_console_streams();
    let flags = u64::from(open_flag::CLOEXEC);
    for _ in 0..n {
        let fd = descriptors::dup3(&program, &files, 1, black_box(3), flags)
            .expect("descriptor 1 is open and 3 below the limit");
        descriptors::close(&files, black_box(fd)).expect("descriptor 3 was just opened");
    }
}

fn linux_dup3_replace<P: Platform>(memory: &mut Memory<P>, n: u64) {
    use linux::descriptors::{self, Descriptors};
    // SAFETY: as in `process_syscall_round_trip`.
    let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    let files = Descriptors::with_console_streams();
    for _ in 0..n {
        let fd = descriptors::dup3(&program, &files, 0, black_box(1), 0)
            .expect("descriptor 0 is open and 1 below the limit");
        black_box(fd);
    }
}

const FILE_BENCH_MEMORY: u64 = 0x1000_0000;

fn process_with_path<P: Platform>(memory: &Memory<P>, path: &[u8]) -> Process<P> {
    // SAFETY: as in `process_syscall_round_trip`.
    let mut program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
        .expect("the test program fits in memory");
    program
        .add_region(
            FILE_BENCH_MEMORY,
            FILE_BENCH_MEMORY + FRAME_SIZE,
            Attributes::USER_READ_WRITE,
        )
        .expect("the region is in user space");
    program
        .write_user_memory(FILE_BENCH_MEMORY, path)
        .expect("the region is writable");
    program
}

fn linux_openat_close<P: Platform>(memory: &mut Memory<P>, n: u64) {
    use linux::stat::at::FDCWD;
    let program = process_with_path(memory, b"/etc/hostname\0");
    let thread = linux::thread::LinuxThread::first(&program);
    for _ in 0..n {
        let fd = linux::files::openat(&program, &thread, FDCWD as u64, FILE_BENCH_MEMORY, 0, 0)
            .expect("/etc/hostname is in the initramfs");
        linux::descriptors::close(thread.files(), black_box(fd)).expect("it was just opened");
    }
}

fn linux_file_read<P: Platform>(memory: &mut Memory<P>, n: u64) {
    use linux::stat::at::FDCWD;
    let program = process_with_path(memory, b"/etc/motd\0");
    let thread = linux::thread::LinuxThread::first(&program);
    let fd = linux::files::openat(&program, &thread, FDCWD as u64, FILE_BENCH_MEMORY, 0, 0)
        .expect("/etc/motd is in the initramfs");
    for _ in 0..n {
        let read = linux::files::pread64(
            &program,
            thread.files(),
            black_box(fd),
            FILE_BENCH_MEMORY + 256,
            64,
            0,
        )
        .expect("the buffer is the program's");
        black_box(read);
    }
}

fn process_switch_round_trip<P: Platform>(memory: &mut Memory<P>, n: u64) {
    let mut threads = [None, None];
    for thread in &mut threads {
        // SAFETY: as in `process_syscall_round_trip`.
        let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
            .expect("the test program fits in memory");
        let context = Process::<P>::test_program_context(|program| program.null_syscalls);
        let mut calls = 0;
        *thread = process::spawn::<P, _>(Arc::new(program), context, move |_, _, exit| {
            if exit == UserExit::Syscall {
                calls += 1;
                thread::yield_now::<P>();
            }
            if calls < n {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        })
        .ok();
    }
    for thread in threads.into_iter().flatten() {
        thread.join::<P>();
    }
}

fn fp_process_switch_round_trip<P: Platform>(memory: &mut Memory<P>, n: u64) {
    let mut threads = [None, None];
    for (number, thread) in threads.iter_mut().enumerate() {
        // SAFETY: as in `process_syscall_round_trip`.
        let program = unsafe { Process::<P>::with_test_program(&memory.page_tables) }
            .expect("the test program fits in memory");
        let context = Process::<P>::test_program_context(|program| program.fp_registers);
        let mut calls = 0;
        *thread = process::spawn::<P, _>(Arc::new(program), context, move |_, context, exit| {
            match exit {
                UserExit::Syscall
                    if context.syscall_number() == eggos_hal::user::TestProgram::SYSCALL_NULL =>
                {
                    calls += 1;
                    thread::yield_now::<P>();
                    context.set_syscall_result(0);
                }
                UserExit::Syscall => context.set_syscall_result(number as u64),
                UserExit::Exception(exception) if process::first_fp_use::<P>(exception.kind) => {}
                _ => return ControlFlow::Break(()),
            }
            if calls < n {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        })
        .ok();
    }
    for thread in threads.into_iter().flatten() {
        thread.join::<P>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interrupt;
    use core::sync::atomic::Ordering;
    use eggos_hal::atomic::AtomicU64;
    use eggos_hal::{ExitStatus, Interrupt};

    struct CountingPlatform;

    static CLOCK: AtomicU64 = AtomicU64::new(0);

    impl Platform for CountingPlatform {
        const ARCH: &'static str = "counting";
        fn console_write(_bytes: &[u8]) {}
        fn console_read(_buffer: &mut [u8]) -> usize {
            unreachable!("not used in tests")
        }
        fn enable_console_input() -> Result<(), &'static str> {
            unreachable!("not used in tests")
        }
        fn exit(_status: ExitStatus) -> ! {
            unreachable!("not used in tests")
        }
        fn restart() -> ! {
            unreachable!("not used in tests")
        }
        fn halt() -> ! {
            unreachable!("not used in tests")
        }
        fn breakpoint() {}
        fn execute_illegal_instruction() -> ! {
            unreachable!("not used in tests")
        }
        fn clock_ticks() -> u64 {
            CLOCK.fetch_add(1, Ordering::Relaxed)
        }
        fn clock_frequency() -> u64 {
            1_000_000_000
        }
        fn set_timer_deadline(_deadline: u64) {}
        fn wait_for_interrupt() {
            interrupt::handle::<Self>(Interrupt::Timer);
        }
        fn interrupt_window() {}
        fn memory_map() -> MemoryMap {
            MemoryMap::new()
        }
        fn physical_memory_offset() -> usize {
            0
        }
        type PageTableFormat = eggos_hal::paging::x86_64::X86_64;
        fn direct_map_offset() -> usize {
            0
        }
        fn kernel_image() -> eggos_hal::paging::KernelImage {
            unreachable!("not used in tests")
        }
        fn physical_memory() -> eggos_hal::MemoryMap {
            eggos_hal::MemoryMap::new()
        }
        fn early_device_regions(_region: &mut dyn FnMut(eggos_hal::PhysicalRange)) {}
        unsafe fn activate_page_tables(_roots: &[u64]) {
            unreachable!("not used in tests")
        }
        unsafe fn switch_address_space(_roots: &[u64]) {}
        fn with_user_access<R>(access: impl FnOnce() -> R) -> R {
            access()
        }
        unsafe fn run_user(
            context: &mut eggos_hal::user::UserContext,
        ) -> eggos_hal::user::UserExit {
            let pc = context.pc();
            if pc == crate::process::TEST_PROGRAM_ADDRESS + 2 {
                let page = context.stack() & !(FRAME_SIZE - 1);
                *context = eggos_hal::user::UserContext::new(pc, page - FRAME_SIZE);
                return context.simulate_exception(eggos_hal::Exception {
                    kind: eggos_hal::ExceptionKind::DataFault,
                    name: "test page fault",
                    code: crate::tests::FAULT_WRITE,
                    pc,
                    address: Some(page),
                });
            }
            let null = eggos_hal::user::TestProgram::SYSCALL_NULL;
            context.simulate_syscall(null, [0; 6], pc);
            UserExit::Syscall
        }
        fn user_test_program() -> eggos_hal::user::TestProgram {
            eggos_hal::user::TestProgram {
                code: &[0; 4],
                checks: 0,
                floating_point: 0,
                null_syscalls: 0,
                spin: 0,
                fp_registers: 0,
                illegal_instruction: 0,
                linux_hello: 0,
                linux_start: 0,
                linux_start_end: 4,
                linux_unknown_syscalls: 0,
                stack_growth: 2,
                linux_thread_pointer: 0,
                linux_poll: 0,
                linux_signals: 0,
                linux_signal_handler: 0,
                linux_fault_handler: 0,
                linux_signal_queue: 0,
                linux_signal_suspend: 0,
                linux_clock: 0,
                linux_stat: 0,
                linux_credentials: 0,
                linux_move_and_discard: 0,
            }
        }
        fn linux_hardware_capabilities() -> [u64; 2] {
            [0, 0]
        }
        fn random_seeds(_seed: &mut dyn FnMut(eggos_hal::random::SeedSource, &[u8])) {}
        fn make_instructions_visible(_start: usize, _length: usize) {}
        fn drop_user_translations(_start: u64, _length: u64) {}
        fn page_fault(
            kind: eggos_hal::ExceptionKind,
            code: u64,
        ) -> Option<eggos_hal::paging::PageFault> {
            crate::tests::page_fault(kind, code)
        }
        unsafe fn prepare_thread(
            _stack_top: usize,
            entry: extern "C" fn(usize) -> !,
            argument: usize,
        ) -> usize {
            thread::host::prepare_thread(entry, argument)
        }
        unsafe fn switch_thread(save: *mut usize, resume: usize) {
            // SAFETY: the caller's guarantees are the host switch's.
            unsafe { thread::host::switch_thread(save, resume) }
        }
        unsafe fn set_user_fp(_on: bool) {}
        unsafe fn save_fp(_state: *mut eggos_hal::fp::FpState) {}
        unsafe fn restore_fp(_state: *const eggos_hal::fp::FpState) {}
        fn cpus(_cpu: &mut dyn FnMut(u64)) {
            unreachable!("not used in tests")
        }
        fn boot_cpu() -> u64 {
            unreachable!("not used in tests")
        }
        unsafe fn start_cpu(
            _cpu: u64,
            _start: &eggos_hal::cpu::CpuStart,
        ) -> Result<(), eggos_hal::cpu::StartCpuError> {
            unreachable!("not used in tests")
        }
        unsafe fn set_cpu_local(block: usize) {
            // SAFETY: the caller's guarantees are the test platform's.
            unsafe { crate::tests::TestPlatform::set_cpu_local(block) }
        }
        fn cpu_local() -> usize {
            crate::tests::TestPlatform::cpu_local()
        }
        fn wake_cpu(_cpu: u64) {
            unreachable!("not used in tests")
        }
    }

    #[test]
    fn prints_one_parsable_line_per_benchmark() {
        let _lock = interrupt::lock_timer_interrupts_for_test();
        let mut memory = page_tables_for_test();
        let _scheduler = thread::host::lock_kernel_state_for_test();
        let mut out = String::new();
        let all = all::<CountingPlatform>();
        let first_machine_only = all
            .iter()
            .position(|(name, _)| *name == "syscall_round_trip")
            .unwrap();
        let (before, rest) = all.split_at(first_machine_only);
        let (machine_only, after) = rest.split_at(20);
        let terminal = &after[..8];
        let benchmarks = &[before, after].concat()[..];
        let [
            (syscall, _),
            (process_syscall, _),
            (process_switch, _),
            (fp_process_switch, _),
            (linux_syscall, _),
            (linux_exec, _),
            (linux_execve, _),
            (linux_page_fault, _),
            (linux_mmap_munmap, _),
            (linux_memfd_map_unmap, _),
            (linux_file_map_read_unmap, _),
            (linux_dup3_close, _),
            (linux_dup3_replace, _),
            (linux_descriptor_lookup, _),
            (linux_openat_close, _),
            (linux_file_read, _),
            (linux_fork, _),
            (linux_fork_touch, _),
            (linux_vfork_exec, _),
            (linux_epoll_wake, _),
        ] = machine_only
        else {
            unreachable!()
        };
        assert_eq!(
            terminal.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            [
                "gfx_glyph_cell",
                "gfx_terminal_line",
                "term_feed_line",
                "term_scroll_line",
                "term_reflow",
                "gfx_compose_four_windows",
                "window_commit_line",
                "window_hit_test"
            ]
        );
        assert_eq!(
            [
                *syscall,
                *process_syscall,
                *process_switch,
                *fp_process_switch,
                *linux_syscall,
                *linux_exec,
                *linux_execve,
                *linux_page_fault,
                *linux_mmap_munmap,
                *linux_memfd_map_unmap,
                *linux_file_map_read_unmap,
                *linux_dup3_close,
                *linux_dup3_replace,
                *linux_descriptor_lookup,
                *linux_openat_close,
                *linux_file_read,
                *linux_fork,
                *linux_fork_touch,
                *linux_vfork_exec,
                *linux_epoll_wake
            ],
            [
                "syscall_round_trip",
                "process_syscall_round_trip",
                "process_switch_round_trip",
                "fp_process_switch_round_trip",
                "linux_syscall_round_trip",
                "linux_exec_load",
                "linux_execve",
                "linux_page_fault",
                "linux_mmap_munmap",
                "linux_memfd_map_unmap",
                "linux_file_map_read_unmap",
                "linux_dup3_close",
                "linux_dup3_replace",
                "linux_descriptor_lookup",
                "linux_openat_close",
                "linux_file_read",
                "linux_fork",
                "linux_fork_touch",
                "linux_vfork_exec",
                "linux_epoll_wake"
            ]
        );
        assert_eq!(
            run::<CountingPlatform, _>(&mut out, benchmarks, &mut memory),
            Ok(())
        );
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), benchmarks.len());
        for (line, (name, _)) in lines.iter().zip(benchmarks) {
            let iterations = iterations_of(name).1;
            let prefix = format!("{MARKER} {name} iterations={iterations} ticks=");
            assert!(line.starts_with(&prefix), "{line}");
            assert!(line.ends_with(" frequency=1000000000"), "{line}");
        }
        let clock_line = lines[1];
        assert!(
            clock_line.contains(&format!("ticks={} ", ITERATIONS + 1)),
            "the clock is read once per iteration and once to end: {clock_line}"
        );
    }

    use crate::tests::TestPlatform;

    #[test]
    fn each_raise_wakes_the_waiting_thread_which_answers_once() {
        static FRAMES: DeviceEvents = DeviceEvents::new();
        static TAKEN: DeviceEvents = DeviceEvents::new();
        let _lock = interrupt::lock_timer_interrupts_for_test();
        let _frames_and_scheduler = thread::host::frames_for_test();
        let (frames_before, taken_before) = (FRAMES.raised(), TAKEN.raised());
        assert_eq!(
            raise_and_wake_round_trips::<TestPlatform>(&FRAMES, &TAKEN, 5),
            Ok(())
        );
        assert_eq!(FRAMES.raised(), frames_before + 5);
        assert_eq!(TAKEN.raised(), taken_before + 5);
    }

    #[test]
    fn a_wait_for_a_raise_gives_up_when_its_time_runs_out() {
        static EVENTS: DeviceEvents = DeviceEvents::new();
        let _lock = interrupt::lock_timer_interrupts_for_test();
        let _scheduler = thread::host::lock_kernel_state_for_test();
        let seen = EVENTS.raised();
        assert_eq!(wait_for_raise::<TestPlatform>(&EVENTS, seen, 0), None);
        EVENTS.raise::<TestPlatform>();
        assert_eq!(
            wait_for_raise::<TestPlatform>(&EVENTS, seen, 0),
            Some(seen + 1)
        );
    }

    fn page_tables_for_test() -> Memory<CountingPlatform> {
        let _frames = thread::host::frames_for_test();
        let mut frames = FRAMES.lock();
        let mut page_tables = crate::paging::PageTables::new(frames.as_mut().unwrap()).unwrap();
        page_tables.mark_active();
        Memory { page_tables }
    }

    #[test]
    fn the_user_mode_benchmarks_run_their_programs_and_free_them() {
        let _lock = interrupt::lock_timer_interrupts_for_test();
        let _frames = thread::host::frames_for_test();
        let mut memory = {
            let mut frames = FRAMES.lock();
            let mut page_tables = crate::paging::PageTables::new(frames.as_mut().unwrap()).unwrap();
            page_tables.mark_active();
            Memory { page_tables }
        };
        thread::start::<crate::tests::TestPlatform>().unwrap();
        let free = || FRAMES.lock().as_ref().unwrap().free_frames();
        let before = free();
        syscall_round_trip::<CountingPlatform>(&mut memory, 5);
        assert_eq!(free(), before);
        process_syscall_round_trip::<CountingPlatform>(&mut memory, 5);
        assert_eq!(free(), before);
        process_switch_round_trip::<CountingPlatform>(&mut memory, 5);
        assert_eq!(free(), before);
        fp_process_switch_round_trip::<CountingPlatform>(&mut memory, 5);
        assert_eq!(free(), before);
        linux_syscall_round_trip::<CountingPlatform>(&mut memory, 5);
        assert_eq!(free(), before);
        linux_exec_load::<CountingPlatform>(&mut memory, 5);
        assert_eq!(free(), before);
        linux_page_fault::<CountingPlatform>(&mut memory, 5);
        assert_eq!(free(), before);
        linux_dup3_close::<CountingPlatform>(&mut memory, 5);
        assert_eq!(free(), before);
        linux_descriptor_lookup(5);
        assert_eq!(free(), before);
    }

    #[test]
    fn frame_benchmarks_run_on_the_host() {
        let _lock = crate::thread::host::lock_kernel_state_for_test();
        frame_allocate_untouched(ITERATIONS);
        frame_free_allocate(ITERATIONS);
        heap_allocate_free_small(ITERATIONS);
        frame_contiguous_allocate_free(ITERATIONS);
    }

    #[test]
    fn timer_interrupt_round_trip_waits_for_each_interrupt() {
        let _lock = interrupt::lock_timer_interrupts_for_test();
        let before = interrupt::timer_interrupts::<CountingPlatform>();
        timer_interrupt_round_trip::<CountingPlatform>(5);
        assert_eq!(
            interrupt::timer_interrupts::<CountingPlatform>(),
            before + 5
        );
    }
}
