//! The window server (D127): the windows programs open through `/dev/window` (docs/windows.md),
//! on the desktop the kernel draws ([`crate::terminal`]), whose state and drawing are
//! [`eggos_drivers::desktop::Desktop`]'s. In the kernel for v0.3.0 (D126); the contract is what
//! stays when it moves to user space.
//!
//! Each open of `/dev/window` is a client ([`Connection`]) with an event queue
//! ([`EventQueue`]); closing its last descriptor destroys its windows. A window's pixels are a
//! [`PixelBuffer`]: physically contiguous frames the server owns, zeroed, which the client maps
//! with `mmap` at the offset `Create` and `SetSize` return ([`Process::map_lent_frames`]) and
//! the compositor reads through the direct map. A window may instead show a GPU buffer's
//! frames ([`GpuPicture`], D461), which the compositor reads the same way, so a GL or Vulkan
//! program's frame reaches the screen with no copy of its own. A client's buffers, those its windows show and
//! those its process still maps, hold at most [`CLIENT_PIXEL_LIMIT`] bytes together, every
//! client's at most [`PIXEL_MEMORY_SHARE`] of memory, and none takes the free frames below the
//! reserve programs leave the kernel (D155). `Commit`
//! composes the rectangles it names into the framebuffer during the call, under the display's
//! and the screen's locks, and has the drawing thread flush them. Requests, reads and polls
//! never allocate but for a window's buffer and a client's queue; composing never does.
//!
//! [`Process::map_lent_frames`]: crate::process::Process::map_lent_frames

use crate::memory::FRAMES;
use crate::process::LentFrames;
use crate::sync::LeafSpinLock;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use eggos_drivers::desktop::protocol::{
    ELEMENT_TEXT_CAPACITY, EventRecord, EventSink, MAX_CLIENTS, MAX_WINDOWS, WindowError,
};
use eggos_drivers::desktop::{
    ContentLayout, Desktop, EventQueue, KERNEL_CLIENT, WindowId, colour, slot_of,
};
use eggos_hal::Platform;
use eggos_hal::atomic::AtomicU64;
use eggos_hal::memory::FRAME_SIZE;

/// The most bytes of pixel buffers one client holds at once: those its windows show and those
/// its process still maps after a resize or a destroy (32 MiB, eight buffers of a maximised
/// window on a 1280x800 screen).
pub const CLIENT_PIXEL_LIMIT: u64 = 32 << 20;

/// Every client's pixel buffers together hold at most `1 / PIXEL_MEMORY_SHARE` of memory: a
/// quarter (D155).
pub const PIXEL_MEMORY_SHARE: u64 = 4;

static PINNED_PIXELS: AtomicU64 = AtomicU64::new(0);

/// The pixels of one window: `width` by `height` `0x00RRGGBB` pixels, rows packed, in
/// physically contiguous frames the server owns, freed when the last holder lets go (the
/// window and every process that maps them), counted against its client's
/// [`CLIENT_PIXEL_LIMIT`] until then.
pub struct PixelBuffer {
    physical: u64,
    order: u32,
    width: u32,
    height: u32,
    frame_offset: usize,
    owner: Arc<Client>,
}

impl core::fmt::Debug for PixelBuffer {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PixelBuffer")
            .field("physical", &self.physical)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

impl PixelBuffer {
    /// A zeroed buffer of `width` by `height` pixels for `owner`; `None` without contiguous
    /// frames for it (at most 4 MiB, the frame allocator's largest block, above the reserve
    /// programs leave the kernel) or when it would take `owner` past [`CLIENT_PIXEL_LIMIT`] or
    /// every client past [`PIXEL_MEMORY_SHARE`] of memory.
    pub fn new(width: u32, height: u32, owner: &Arc<Client>) -> Option<Arc<Self>> {
        let bytes = u64::from(width) * u64::from(height) * 4;
        let frames = bytes.div_ceil(FRAME_SIZE).max(1);
        let order = frames.next_power_of_two().trailing_zeros();
        let block = FRAME_SIZE << order;
        if !owner.pin(block, crate::memory::share_of_memory(PIXEL_MEMORY_SHARE)) {
            return None;
        }
        let allocated = {
            let mut allocator = FRAMES.lock();
            allocator.as_mut().and_then(|allocator| {
                Some((
                    allocator.allocate_contiguous_for_user(order)?,
                    allocator.physical_memory_offset(),
                ))
            })
        };
        let Some((physical, frame_offset)) = allocated else {
            owner.unpin(block);
            return None;
        };
        let buffer = Self {
            physical,
            order,
            width,
            height,
            frame_offset,
            owner: Arc::clone(owner),
        };
        // SAFETY: the block was just allocated, so nothing else uses it, and the allocator
        // reaches it through `frame_offset`, the direct map's offset.
        unsafe { eggos_hal::memory::zero(buffer.base().cast(), (FRAME_SIZE << order) as usize) };
        Some(Arc::new(buffer))
    }

    fn base(&self) -> *mut u32 {
        (self.physical as usize).wrapping_add(self.frame_offset) as *mut u32
    }

    /// Its size in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Writes `row` into row `y` from its first column, as much as fits (D442).
    pub fn write_row(&self, y: u32, row: &[u32]) {
        if y >= self.height {
            return;
        }
        let count = row.len().min(self.width as usize);
        let at = y as usize * self.width as usize;
        // SAFETY: row `y`, columns `0..count`, are inside the buffer's frames, which stay
        // allocated while `self` lives; a program mapping them may write them meanwhile, so the
        // copy goes through raw pointers only, from `row`, which is not in the buffer.
        unsafe { ptr::copy_nonoverlapping(row.as_ptr(), self.base().wrapping_add(at), count) };
    }

    /// Copies pixels `x..x + out.len()` of row `y` into `out`; what lies outside the buffer is
    /// the window background.
    pub fn copy_row(&self, x: u32, y: u32, out: &mut [u32]) {
        if y >= self.height || x >= self.width {
            out.fill(colour::current().window_background);
            return;
        }
        let count = out.len().min((self.width - x) as usize);
        out[count..].fill(colour::current().window_background);
        let at = y as usize * self.width as usize + x as usize;
        // SAFETY: row `y`, columns `x..x + count`, are inside the buffer's frames, which stay
        // allocated while `self` lives. A program that maps them may write them meanwhile:
        // the copy goes through raw pointers only, as kernel copies of user memory do (D94),
        // into `out`, which is not in the buffer.
        unsafe { ptr::copy_nonoverlapping(self.base().wrapping_add(at), out.as_mut_ptr(), count) };
    }
}

/// What a window shows, row by row: its [`PixelBuffer`], or a [`GpuPicture`] (D461).
pub trait WindowPixels {
    /// Copies pixels `x..x + out.len()` of row `y` into `out`; what lies outside is the window
    /// background.
    fn copy_row(&self, x: u32, y: u32, out: &mut [u32]);
}

impl WindowPixels for PixelBuffer {
    fn copy_row(&self, x: u32, y: u32, out: &mut [u32]) {
        PixelBuffer::copy_row(self, x, y, out);
    }
}

/// Memory a GPU leaves pictures in for windows to show.
pub trait PictureMemory: core::fmt::Debug + Send + Sync {
    /// Whether the kernel reaches it.
    fn is_reached(&self) -> bool;
    fn bytes(&self) -> u64;
    /// Reads whole pixels from byte `offset` on into `out`; whether they are all there.
    fn read_pixels(&self, offset: u64, out: &mut [u32]) -> bool;
}

impl PictureMemory for crate::rendering::Buffer {
    fn is_reached(&self) -> bool {
        self.is_in_guest_memory()
    }

    fn bytes(&self) -> u64 {
        self.size()
    }

    fn read_pixels(&self, offset: u64, out: &mut [u32]) -> bool {
        crate::rendering::Buffer::read_pixels(self, offset, out)
    }
}

impl PictureMemory for crate::gpu::SharedMemory {
    fn is_reached(&self) -> bool {
        self.is_mappable()
    }

    fn bytes(&self) -> u64 {
        crate::gpu::SharedMemory::bytes(self)
    }

    fn read_pixels(&self, offset: u64, out: &mut [u32]) -> bool {
        crate::gpu::SharedMemory::read_pixels(self, offset, out)
    }
}

/// A GPU buffer's frame a window shows in place of its own pixels (`SHOW_GPU_BUFFER`, D461):
/// `width` by `height` `0x00RRGGBB` pixels from byte `offset` of the buffer's guest memory,
/// rows `stride` bytes apart, read where the GPU left them.
#[derive(Debug)]
pub struct GpuPicture {
    buffer: Arc<dyn PictureMemory>,
    width: u32,
    height: u32,
    stride: u32,
    offset: u64,
}

impl GpuPicture {
    /// The picture, or `None` when it does not lie inside the buffer's guest memory: a host
    /// blob, a stride shorter than a row or not a whole number of pixels, or rows past the end.
    pub fn new(
        buffer: Arc<dyn PictureMemory>,
        width: u32,
        height: u32,
        stride: u32,
        offset: u64,
    ) -> Option<Self> {
        let row = u64::from(width) * 4;
        let last_row_end = u64::from(height.checked_sub(1)?)
            .checked_mul(u64::from(stride))?
            .checked_add(offset)?
            .checked_add(row)?;
        let fits = buffer.is_reached()
            && width > 0
            && u64::from(stride) >= row
            && stride.is_multiple_of(4)
            && offset.is_multiple_of(4)
            && last_row_end <= buffer.bytes();
        fits.then_some(Self {
            buffer,
            width,
            height,
            stride,
            offset,
        })
    }

    /// Its size in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

impl WindowPixels for GpuPicture {
    fn copy_row(&self, x: u32, y: u32, out: &mut [u32]) {
        if y >= self.height || x >= self.width {
            out.fill(colour::current().window_background);
            return;
        }
        let count = out.len().min((self.width - x) as usize);
        out[count..].fill(colour::current().window_background);
        let at = self.offset + u64::from(y) * u64::from(self.stride) + u64::from(x) * 4;
        if !self.buffer.read_pixels(at, &mut out[..count]) {
            out[..count].fill(colour::current().window_background);
        }
    }
}

impl LentFrames for PixelBuffer {
    fn frame_at(&self, offset: u64) -> u64 {
        self.physical + offset
    }

    fn length(&self) -> u64 {
        (u64::from(self.width) * u64::from(self.height) * 4).next_multiple_of(FRAME_SIZE)
    }
}

impl Drop for PixelBuffer {
    fn drop(&mut self) {
        let mut allocator = FRAMES.lock();
        let allocator = allocator
            .as_mut()
            .expect("the buffer came from the frame allocator");
        // SAFETY: the block came from `allocate_contiguous` with this order on this allocator
        // (`new`), and this is the last holder: no window shows it and no process maps it.
        unsafe { allocator.free_contiguous(self.physical, self.order) };
        self.owner.unpin(FRAME_SIZE << self.order);
    }
}

/// One client of the server: an open description of `/dev/window`, its number, its event
/// queue, the bytes of pixel buffers it holds, the process that opened it and whether the
/// desktop said it is not responding when it last looked (D222).
#[derive(Debug)]
pub struct Client {
    id: u16,
    queue: LeafSpinLock<EventQueue>,
    pinned: AtomicU64,
    process: u32,
    not_responding: AtomicBool,
}

impl Client {
    /// Its number, the one the desktop knows it by: its slot in the low bits, and above them a
    /// generation that grows with every client the kernel connects, so no later client, even
    /// after the desktop restarts, has the number of one still connected.
    pub fn id(&self) -> u16 {
        self.id
    }

    /// The id of the process that opened it: the one `End app` ends (D222).
    pub fn process(&self) -> u32 {
        self.process
    }

    /// When its oldest unread event was queued, or when it last read while events still waited
    /// (D222); `None` when none waits.
    pub fn unread_since(&self) -> Option<u32> {
        self.queue.lock().unread_since()
    }

    /// Whether the desktop said its windows are not responding when it last looked.
    pub fn seen_not_responding(&self) -> bool {
        self.not_responding.load(Ordering::Relaxed)
    }

    /// Records what the desktop says of its windows now.
    pub fn set_seen_not_responding(&self, not_responding: bool) {
        self.not_responding.store(not_responding, Ordering::Relaxed);
    }

    /// The bytes of pixel buffers it holds.
    pub fn pinned_bytes(&self) -> u64 {
        self.pinned.load(Ordering::Relaxed)
    }

    fn pin(&self, bytes: u64, every_client_limit: u64) -> bool {
        let own = self
            .pinned
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |pinned| {
                pinned
                    .checked_add(bytes)
                    .filter(|&total| total <= CLIENT_PIXEL_LIMIT)
            })
            .is_ok();
        if !own {
            return false;
        }
        let everyone = PINNED_PIXELS
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |all| {
                all.checked_add(bytes)
                    .filter(|&total| total <= every_client_limit)
            })
            .is_ok();
        if !everyone {
            self.pinned.fetch_sub(bytes, Ordering::Relaxed);
        }
        everyone
    }

    fn unpin(&self, bytes: u64) {
        self.pinned.fetch_sub(bytes, Ordering::Relaxed);
        PINNED_PIXELS.fetch_sub(bytes, Ordering::Relaxed);
    }

    /// Whether an event waits to be read.
    pub fn has_events(&self) -> bool {
        !self.queue.lock().is_empty()
    }

    /// Takes the oldest records, as many as `records` holds, at `now_ms` on the monotonic clock;
    /// returns how many.
    pub fn take_events(&self, records: &mut [EventRecord], now_ms: u32) -> usize {
        let mut queue = self.queue.lock();
        let mut taken = 0;
        while taken < records.len()
            && let Some(record) = queue.pop()
        {
            records[taken] = record;
            taken += 1;
        }
        if taken > 0 {
            queue.note_read(now_ms);
        }
        taken
    }
}

/// What `/dev/window`'s open file description holds: the client, which closing the last
/// descriptor on it disconnects.
pub struct Connection {
    client: Arc<Client>,
    disconnect: fn(&Arc<Client>),
}

impl Connection {
    /// The client.
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }
}

impl core::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_tuple("Connection")
            .field(&self.client.id)
            .finish()
    }
}

impl PartialEq for Connection {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.client, &other.client)
    }
}

impl Eq for Connection {}

impl Drop for Connection {
    fn drop(&mut self) {
        (self.disconnect)(&self.client);
    }
}

#[derive(Debug)]
struct Attached {
    window: WindowId,
    serial: u32,
    buffer: Arc<PixelBuffer>,
    picture: Option<Arc<GpuPicture>>,
}

/// The buffer each window shows, by slot, and the serial numbers that make their offsets.
#[derive(Debug)]
pub struct Buffers {
    slots: [Option<Attached>; MAX_WINDOWS],
    next_serial: u32,
}

const OFFSET_SLOT_SHIFT: u32 = 32;

impl Buffers {
    /// None.
    pub const fn new() -> Self {
        Self {
            slots: [const { None }; MAX_WINDOWS],
            next_serial: 0,
        }
    }

    /// Makes `buffer` window `window`'s, in place of the one it had and of any picture it
    /// showed, and returns the offset that maps it.
    pub fn attach(&mut self, window: WindowId, buffer: Arc<PixelBuffer>) -> u64 {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1);
        let slot = slot_of(window);
        self.slots[slot] = Some(Attached {
            window,
            serial,
            buffer,
            picture: None,
        });
        ((slot as u64) << OFFSET_SLOT_SHIFT | u64::from(serial)) * FRAME_SIZE
    }

    /// Window `window`'s buffer, if it has one.
    pub fn of(&self, window: WindowId) -> Option<&PixelBuffer> {
        self.slots[slot_of(window)]
            .as_ref()
            .filter(|attached| attached.window == window)
            .map(|attached| &*attached.buffer)
    }

    /// Has window `window` show `picture` in place of its buffer's pixels, or its buffer again
    /// for `None` (D461); `false` when the window has no buffer.
    pub fn show_picture(&mut self, window: WindowId, picture: Option<Arc<GpuPicture>>) -> bool {
        let attached = self.slots[slot_of(window)]
            .as_mut()
            .filter(|attached| attached.window == window);
        match attached {
            Some(attached) => {
                attached.picture = picture;
                true
            }
            None => false,
        }
    }

    /// What window `window` shows: the picture it was given, or its buffer.
    pub fn pixels(&self, window: WindowId) -> Option<&dyn WindowPixels> {
        let attached = self.slots[slot_of(window)]
            .as_ref()
            .filter(|attached| attached.window == window)?;
        Some(match attached.picture.as_deref() {
            Some(picture) => picture,
            None => &*attached.buffer,
        })
    }

    /// What window `window` shows, shared, so it outlives the screen's lock.
    pub fn shared_pixels(&self, window: WindowId) -> Option<Arc<dyn WindowPixels>> {
        let attached = self.slots[slot_of(window)]
            .as_ref()
            .filter(|attached| attached.window == window)?;
        Some(match attached.picture.as_ref() {
            Some(picture) => Arc::clone(picture) as Arc<dyn WindowPixels>,
            None => Arc::clone(&attached.buffer) as Arc<dyn WindowPixels>,
        })
    }

    /// Window `window`'s buffer, shared, so it outlives the screen's lock.
    pub fn shared(&self, window: WindowId) -> Option<Arc<PixelBuffer>> {
        self.slots[slot_of(window)]
            .as_ref()
            .filter(|attached| attached.window == window)
            .map(|attached| Arc::clone(&attached.buffer))
    }

    /// The buffer `offset` maps, and its window.
    pub fn at_offset(&self, offset: u64) -> Option<(WindowId, Arc<PixelBuffer>)> {
        if !offset.is_multiple_of(FRAME_SIZE) {
            return None;
        }
        let index = offset / FRAME_SIZE;
        let slot = usize::try_from(index >> OFFSET_SLOT_SHIFT).ok()?;
        let attached = self.slots.get(slot)?.as_ref()?;
        (u64::from(attached.serial) == index & u64::from(u32::MAX))
            .then(|| (attached.window, Arc::clone(&attached.buffer)))
    }

    /// Lets go of the buffers of windows the desktop no longer has.
    pub fn release_unused(&mut self, desktop: &Desktop) {
        for slot in &mut self.slots {
            if slot
                .as_ref()
                .is_some_and(|attached| desktop.window_rect(attached.window).is_none())
            {
                *slot = None;
            }
        }
    }
}

impl Default for Buffers {
    fn default() -> Self {
        Self::new()
    }
}

/// The server's clients, by number.
#[derive(Debug)]
pub struct Clients {
    slots: [Option<Arc<Client>>; MAX_CLIENTS],
}

const CLIENT_SLOT_BITS: u32 = MAX_CLIENTS.trailing_zeros();
const CLIENT_GENERATIONS: u16 = (KERNEL_CLIENT >> CLIENT_SLOT_BITS) + 1;

static NEXT_CLIENT_GENERATION: AtomicU16 = AtomicU16::new(0);

fn client_number(slot: usize) -> u16 {
    let generation =
        NEXT_CLIENT_GENERATION.fetch_add(1, Ordering::Relaxed) % (CLIENT_GENERATIONS - 1);
    generation << CLIENT_SLOT_BITS | slot as u16
}

fn client_slot(id: u16) -> usize {
    usize::from(id) & (MAX_CLIENTS - 1)
}

impl Clients {
    /// None.
    pub const fn new() -> Self {
        Self {
            slots: [const { None }; MAX_CLIENTS],
        }
    }

    fn add(&mut self, queue: EventQueue, process: u32) -> Option<Arc<Client>> {
        let slot = self.slots.iter().position(Option::is_none)?;
        let client = Arc::new(Client {
            id: client_number(slot),
            queue: LeafSpinLock::new_leaf(queue),
            pinned: AtomicU64::new(0),
            process,
            not_responding: AtomicBool::new(false),
        });
        self.slots[slot] = Some(Arc::clone(&client));
        Some(client)
    }

    fn get(&self, id: u16) -> Option<&Arc<Client>> {
        self.slots[client_slot(id)]
            .as_ref()
            .filter(|client| client.id == id)
    }

    /// Every client.
    pub fn each(&self) -> impl Iterator<Item = &Arc<Client>> {
        self.slots.iter().flatten()
    }

    /// The process that opened client `id`, if it is one of these.
    pub fn process_of(&self, id: u16) -> Option<u32> {
        self.get(id).map(|client| client.process)
    }

    /// Whether `client` is one of these clients (not one of a desktop that stopped).
    pub fn has(&self, client: &Arc<Client>) -> bool {
        self.get(client.id)
            .is_some_and(|known| Arc::ptr_eq(known, client))
    }

    fn remove(&mut self, client: &Arc<Client>) {
        if self.has(client) {
            self.slots[client_slot(client.id)] = None;
        }
    }
}

impl Default for Clients {
    fn default() -> Self {
        Self::new()
    }
}

/// The [`EventSink`] that stamps events with the time and queues them for their clients.
#[derive(Debug)]
pub struct Queues<'a> {
    clients: &'a Clients,
    time_ms: u32,
    sent: bool,
}

impl<'a> Queues<'a> {
    /// Queues for `clients`' events at `time_ms` on the monotonic clock.
    pub fn new(clients: &'a Clients, time_ms: u32) -> Self {
        Self {
            clients,
            time_ms,
            sent: false,
        }
    }

    /// Whether an event was queued.
    pub fn sent(&self) -> bool {
        self.sent
    }
}

impl EventSink for Queues<'_> {
    fn send(&mut self, client: u16, mut record: EventRecord) {
        if let Some(target) = self.clients.get(client) {
            record.time_ms = self.time_ms;
            target.queue.lock().push(record);
            self.sent = true;
        }
    }

    fn room(&self, client: u16) -> usize {
        self.clients
            .get(client)
            .map_or(0, |target| target.queue.lock().room())
    }
}

const CAPTURE_CHUNK_PIXELS: usize = 256;

/// Copies rows `first_row..first_row + rows` of a window's content as `layout` says the
/// desktop shows it, `layout.width` pixels a row, packed `0x00RRGGBB` pixels in the machine's
/// byte order: the buffer's pixels from `pixels` (the window background where it has none),
/// the fill around them. Hands `put` each piece with its byte offset from the first row's
/// start, and stops at its first error.
pub fn copy_content_rows<E>(
    layout: &ContentLayout,
    pixels: Option<&dyn WindowPixels>,
    first_row: u32,
    rows: u32,
    put: &mut impl FnMut(usize, &[u8]) -> Result<(), E>,
) -> Result<(), E> {
    let mut chunk = [0u32; CAPTURE_CHUNK_PIXELS];
    let mut bytes = [0u8; CAPTURE_CHUNK_PIXELS * 4];
    let row_bytes = layout.width as usize * 4;
    for row in 0..rows {
        let y = first_row + row;
        let mut x = 0;
        while x < layout.width {
            let count = (layout.width - x).min(CAPTURE_CHUNK_PIXELS as u32) as usize;
            let out = &mut chunk[..count];
            layout.copy_row(x, y, out, &mut |column, line, out| match pixels {
                Some(buffer) => buffer.copy_row(column, line, out),
                None => out.fill(colour::current().window_background),
            });
            for (pixel, place) in out.iter().zip(bytes.as_chunks_mut::<4>().0.iter_mut()) {
                place.copy_from_slice(&pixel.to_ne_bytes());
            }
            put(
                row as usize * row_bytes + x as usize * 4,
                &bytes[..count * 4],
            )?;
            x += count as u32;
        }
    }
    Ok(())
}

/// The monotonic clock in milliseconds, wrapping at 2^32 as the records carry it.
pub fn time_ms<P: Platform>() -> u32 {
    (u128::from(P::clock_ticks()) * 1000 / u128::from(P::clock_frequency().max(1))) as u32
}

/// Why a request failed, as the window server sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerError {
    /// A request the desktop refused.
    Refused(WindowError),
    /// No display, so no server (`ENXIO`).
    NoServer,
    /// Every client slot is taken (`ENFILE`).
    NoClientSlot,
    /// No memory for a buffer or a queue (`ENOMEM`).
    OutOfMemory,
}

impl From<WindowError> for ServerError {
    fn from(error: WindowError) -> Self {
        Self::Refused(error)
    }
}

/// Connects a new client for process `process`; `disconnect` is called with it when its last
/// descriptor closes.
pub fn connect(disconnect: fn(&Arc<Client>), process: u32) -> Result<Connection, ServerError> {
    let queue = EventQueue::new().ok_or(ServerError::OutOfMemory)?;
    let client = crate::terminal::with_clients(|clients| clients.add(queue, process))
        .ok_or(ServerError::NoServer)?
        .ok_or(ServerError::NoClientSlot)?;
    Ok(Connection { client, disconnect })
}

/// Destroys `client`'s windows and forgets it; nothing if it was a client of a desktop that
/// stopped since, whose windows went with it.
pub fn disconnect<P: Platform>(client: &Arc<Client>) {
    let current = crate::terminal::with_clients(|clients| clients.has(client)).unwrap_or(false);
    if !current {
        return;
    }
    crate::terminal::with_windows::<P, _>(|desktop, buffers, damage, events| {
        desktop.destroy_client(client.id, damage, events);
        desktop.forget_client(client.id, damage);
        buffers.release_unused(desktop);
    });
    crate::terminal::with_clients(|clients| clients.remove(client));
}

/// Queries waiting at once for an app's answer (`GET_TREE`, `ACT_ON_ELEMENT`, D161).
pub const MAX_QUERIES: usize = 8;

/// What a query asks the app whose window it names: an element tree, or an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryRequest {
    pub window: u32,
    pub kind: u32,
    pub element: u32,
    pub action: u32,
    pub text_length: usize,
    pub text: [u8; ELEMENT_TEXT_CAPACITY],
}

/// An app's answer: its outcome and, for a tree, the tree's bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryAnswer {
    pub outcome: u32,
    pub tree: Vec<u8>,
}

#[derive(Debug)]
struct PendingQuery {
    serial: u32,
    owner: u16,
    request: QueryRequest,
    answer: Option<QueryAnswer>,
}

#[derive(Debug)]
struct Queries {
    slots: [Option<PendingQuery>; MAX_QUERIES],
    next_serial: u32,
}

static QUERIES: LeafSpinLock<Option<Box<Queries>>> = LeafSpinLock::new_leaf(None);

/// Records a query for `owner`'s app before its `Query` record is sent and returns its
/// serial; `None` when [`MAX_QUERIES`] already wait.
pub fn start_query(owner: u16, request: QueryRequest) -> Option<u32> {
    let mut queries = QUERIES.lock();
    let queries = queries.get_or_insert_with(|| {
        Box::new(Queries {
            slots: [const { None }; MAX_QUERIES],
            next_serial: 1,
        })
    });
    let slot = queries.slots.iter().position(Option::is_none)?;
    let serial = queries.next_serial;
    queries.next_serial = queries.next_serial.wrapping_add(1).max(1);
    queries.slots[slot] = Some(PendingQuery {
        serial,
        owner,
        request,
        answer: None,
    });
    Some(serial)
}

fn with_query<R>(serial: u32, work: impl FnOnce(&mut Option<PendingQuery>) -> R) -> Option<R> {
    let mut queries = QUERIES.lock();
    let slot = queries
        .as_mut()?
        .slots
        .iter_mut()
        .find(|slot| slot.as_ref().is_some_and(|query| query.serial == serial))?;
    Some(work(slot))
}

/// Whether query `serial` has its answer (or is gone).
pub fn query_answered(serial: u32) -> bool {
    with_query(serial, |slot| {
        slot.as_ref().is_none_or(|query| query.answer.is_some())
    })
    .unwrap_or(true)
}

/// Forgets query `serial` and returns its answer, if the app gave one.
pub fn finish_query(serial: u32) -> Option<QueryAnswer> {
    with_query(serial, |slot| slot.take().and_then(|query| query.answer)).flatten()
}

/// What query `serial` asks of `owner`'s app; `None` for no such query of its, or one it
/// answered already.
pub fn read_query(owner: u16, serial: u32) -> Option<QueryRequest> {
    with_query(serial, |slot| {
        slot.as_ref()
            .filter(|query| query.owner == owner && query.answer.is_none())
            .map(|query| query.request)
    })
    .flatten()
}

/// Gives query `serial` of `owner`'s app its answer; `false` for no such query waiting (it
/// was answered already, or its asker stopped waiting).
pub fn answer_query(owner: u16, serial: u32, answer: QueryAnswer) -> bool {
    with_query(serial, |slot| match slot {
        Some(query) if query.owner == owner && query.answer.is_none() => {
            query.answer = Some(answer);
            true
        }
        _ => false,
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::host::frames_for_test;

    fn tree_request(window: u32) -> QueryRequest {
        QueryRequest {
            window,
            kind: 0,
            element: 0,
            action: 0,
            text_length: 0,
            text: [0; ELEMENT_TEXT_CAPACITY],
        }
    }

    #[test]
    fn a_query_is_read_and_answered_by_its_owner_only_once_then_finished_by_its_asker() {
        let serial = start_query(700, tree_request(5)).unwrap();
        assert!(!query_answered(serial));
        assert_eq!(read_query(701, serial), None, "another client's");
        assert_eq!(read_query(700, serial).map(|query| query.window), Some(5));
        let answer = QueryAnswer {
            outcome: 0,
            tree: alloc::vec![1, 2, 3],
        };
        assert!(!answer_query(701, serial, answer.clone()));
        assert!(answer_query(700, serial, answer.clone()));
        assert!(!answer_query(700, serial, answer.clone()), "answered once");
        assert_eq!(read_query(700, serial), None);
        assert!(query_answered(serial));
        assert_eq!(finish_query(serial), Some(answer));
        assert_eq!(finish_query(serial), None);
        assert!(query_answered(serial), "a finished query waits for nothing");
        let late = start_query(700, tree_request(5)).unwrap();
        assert_ne!(late, serial);
        assert_eq!(finish_query(late), None, "the asker stopped waiting");
        assert!(!answer_query(
            700,
            late,
            QueryAnswer {
                outcome: 0,
                tree: alloc::vec![]
            }
        ));
    }

    fn free() -> u64 {
        FRAMES.lock().as_ref().unwrap().free_frames()
    }

    fn client(clients: &mut Clients) -> Arc<Client> {
        clients.add(EventQueue::new().unwrap(), 1).unwrap()
    }

    #[test]
    fn a_buffer_reads_its_rows_and_the_window_background_outside_them() {
        let _frames = frames_for_test();
        let mut clients = Clients::new();
        let owner = client(&mut clients);
        let buffer = PixelBuffer::new(4, 2, &owner).unwrap();
        assert_eq!(buffer.size(), (4, 2));
        assert_eq!(buffer.length(), FRAME_SIZE);
        let mut row = [7u32; 6];
        buffer.copy_row(2, 1, &mut row);
        assert_eq!(
            row,
            [
                0,
                0,
                colour::WINDOW_BACKGROUND,
                colour::WINDOW_BACKGROUND,
                colour::WINDOW_BACKGROUND,
                colour::WINDOW_BACKGROUND
            ]
        );
        let mut row = [7u32; 3];
        buffer.copy_row(0, 2, &mut row);
        assert_eq!(row, [colour::WINDOW_BACKGROUND; 3]);
        buffer.copy_row(9, 0, &mut row);
        assert_eq!(row, [colour::WINDOW_BACKGROUND; 3]);
    }

    #[test]
    fn a_client_s_buffers_are_capped_and_counted_until_their_last_holder_lets_go() {
        let _frames = frames_for_test();
        let before = free();
        let mut clients = Clients::new();
        let owner = client(&mut clients);
        let other = client(&mut clients);
        assert!(owner.pin(CLIENT_PIXEL_LIMIT - 2 * FRAME_SIZE, u64::MAX));
        let first = PixelBuffer::new(32, 32, &owner).unwrap();
        let second = PixelBuffer::new(32, 32, &owner).unwrap();
        assert_eq!(owner.pinned_bytes(), CLIENT_PIXEL_LIMIT);
        assert!(PixelBuffer::new(1, 1, &owner).is_none());
        let theirs = PixelBuffer::new(1, 1, &other).unwrap();
        assert_eq!(other.pinned_bytes(), FRAME_SIZE);
        let kept = Arc::clone(&first);
        drop(first);
        assert!(
            PixelBuffer::new(1, 1, &owner).is_none(),
            "a mapping still holds it"
        );
        drop(kept);
        let third = PixelBuffer::new(1, 1, &owner).unwrap();
        drop((second, third, theirs));
        owner.unpin(CLIENT_PIXEL_LIMIT - 2 * FRAME_SIZE);
        assert_eq!((owner.pinned_bytes(), other.pinned_bytes()), (0, 0));
        assert!(!owner.pin(CLIENT_PIXEL_LIMIT + 1, u64::MAX));
        assert_eq!(free(), before);
    }

    #[test]
    fn every_client_s_buffers_together_stay_within_their_share_of_memory() {
        let _frames = frames_for_test();
        let mut clients = Clients::new();
        let first = client(&mut clients);
        let second = client(&mut clients);
        let limit = PINNED_PIXELS.load(Ordering::Relaxed) + 3 * FRAME_SIZE;
        assert!(first.pin(2 * FRAME_SIZE, limit));
        assert!(
            !second.pin(2 * FRAME_SIZE, limit),
            "past every client's share"
        );
        assert_eq!(second.pinned_bytes(), 0, "a refused pin takes nothing");
        assert!(second.pin(FRAME_SIZE, limit));
        assert!(!first.pin(FRAME_SIZE, limit));
        first.unpin(2 * FRAME_SIZE);
        assert!(second.pin(2 * FRAME_SIZE, limit));
        second.unpin(3 * FRAME_SIZE);
        assert_eq!((first.pinned_bytes(), second.pinned_bytes()), (0, 0));
    }

    #[test]
    fn buffers_are_found_by_their_window_and_offset_until_replaced_or_released() {
        let _frames = frames_for_test();
        let before = free();
        let mut clients = Clients::new();
        let owner = client(&mut clients);
        let mut desktop = Desktop::new(1280, 800).unwrap();
        let created = desktop.create(owner.id(), 0, 0, 10, 10, 0).unwrap();
        let mut buffers = Buffers::new();
        let first = PixelBuffer::new(created.width, created.height, &owner).unwrap();
        let first_offset = buffers.attach(created.window, Arc::clone(&first));
        let second = PixelBuffer::new(created.width, created.height, &owner).unwrap();
        let second_offset = buffers.attach(created.window, Arc::clone(&second));
        assert_ne!(first_offset, second_offset);
        assert!(buffers.at_offset(first_offset).is_none(), "replaced");
        let (window, found) = buffers.at_offset(second_offset).unwrap();
        assert_eq!(window, created.window);
        assert!(Arc::ptr_eq(&found, &second));
        assert!(buffers.at_offset(second_offset + 1).is_none());
        assert!(buffers.at_offset(second_offset + FRAME_SIZE).is_none());
        assert!(core::ptr::eq(buffers.of(created.window).unwrap(), &*second));
        assert!(
            buffers.of(created.window + (1 << 6)).is_none(),
            "another generation"
        );
        drop((first, found, second));
        buffers.release_unused(&desktop);
        assert!(
            buffers.of(created.window).is_some(),
            "the window still has it"
        );
        desktop
            .destroy(
                owner.id(),
                u32::from(created.window),
                &mut eggos_drivers::display::Damage::new(),
                &mut eggos_drivers::desktop::protocol::DiscardEvents,
            )
            .unwrap();
        buffers.release_unused(&desktop);
        assert!(buffers.of(created.window).is_none());
        assert_eq!(owner.pinned_bytes(), 0);
        assert_eq!(free(), before);
    }

    #[test]
    fn a_capture_copies_the_content_rows_at_the_content_width() {
        let _frames = frames_for_test();
        let before = free();
        let mut clients = Clients::new();
        let owner = client(&mut clients);
        let mut desktop = Desktop::new(1280, 800).unwrap();
        let created = desktop.create(owner.id(), 0, 0, 300, 4, 0).unwrap();
        desktop
            .commit(
                owner.id(),
                u32::from(created.window),
                &[],
                &mut eggos_drivers::display::Damage::new(),
                &mut eggos_drivers::desktop::protocol::DiscardEvents,
            )
            .unwrap();
        let mut buffers = Buffers::new();
        let buffer = PixelBuffer::new(created.width, created.height, &owner).unwrap();
        buffers.attach(created.window, Arc::clone(&buffer));
        let shared = buffers.shared(created.window).unwrap();
        assert!(Arc::ptr_eq(&shared, &buffer));
        assert!(buffers.shared(created.window + (1 << 6)).is_none());
        let layout = desktop.content_layout(u32::from(created.window)).unwrap();
        assert_eq!(
            (layout.width, layout.height),
            (created.width, created.height)
        );
        let mut copied = alloc::vec::Vec::new();
        copy_content_rows::<()>(&layout, Some(&*shared), 1, 2, &mut |offset, bytes| {
            assert_eq!(offset, copied.len());
            copied.extend_from_slice(bytes);
            Ok(())
        })
        .unwrap();
        assert_eq!(copied.len(), 2 * layout.width as usize * 4);
        assert!(
            copied.iter().all(|&byte| byte == 0),
            "a new buffer is zeroed"
        );
        let mut pieces = 0;
        let stopped = copy_content_rows(&layout, None, 0, 1, &mut |_, bytes| {
            pieces += 1;
            assert!(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| *pixel == colour::WINDOW_BACKGROUND.to_ne_bytes()
                        || *pixel == layout.fill.to_ne_bytes())
            );
            Err("full")
        });
        assert_eq!((stopped, pieces), (Err("full"), 1));
        desktop
            .set_state(
                owner.id(),
                u32::from(created.window),
                1,
                &mut eggos_drivers::display::Damage::new(),
                &mut eggos_drivers::desktop::protocol::DiscardEvents,
            )
            .unwrap();
        buffers.release_unused(&desktop);
        assert!(
            buffers.shared(created.window).is_some(),
            "a minimised window keeps its buffer"
        );
        drop((buffer, shared, buffers));
        assert_eq!(owner.pinned_bytes(), 0);
        assert_eq!(free(), before);
    }

    #[test]
    fn client_numbers_carry_a_generation_so_a_restarted_desktop_never_reuses_one() {
        let mut first = Clients::new();
        let old = client(&mut first);
        let mut restarted = Clients::new();
        let new = client(&mut restarted);
        assert_eq!(client_slot(old.id()), client_slot(new.id()));
        assert_ne!(old.id(), new.id());
        assert!(restarted.has(&new) && !restarted.has(&old));
        restarted.remove(&old);
        assert!(
            restarted.has(&new),
            "an old client's going leaves the new one"
        );
        let ids: alloc::vec::Vec<u16> = (0..3000).map(|_| client_number(MAX_CLIENTS - 1)).collect();
        assert!(ids.iter().all(|&id| id != KERNEL_CLIENT));
        restarted.remove(&new);
        assert!(!restarted.has(&new));
    }
    #[test]
    fn a_client_s_unread_clock_restarts_when_it_reads_and_stops_when_nothing_waits() {
        use eggos_drivers::desktop::protocol::event;
        let mut clients = Clients::new();
        let owner = client(&mut clients);
        assert_eq!(owner.unread_since(), None);
        assert_eq!(clients.process_of(owner.id()), Some(1));
        let key = EventRecord::new(event::KEY, 0, 30, 1, 0, 0);
        Queues::new(&clients, 1000).send(owner.id(), key);
        Queues::new(&clients, 1400).send(owner.id(), key);
        assert_eq!(owner.unread_since(), Some(1000));
        let mut records = [EventRecord::default(); 1];
        assert_eq!(owner.take_events(&mut records, 1700), 1);
        assert_eq!(owner.unread_since(), Some(1700), "the last read's time");
        assert_eq!(owner.take_events(&mut records, 1800), 1);
        assert_eq!(owner.unread_since(), None);
        assert_eq!(owner.take_events(&mut records, 1900), 0);
        Queues::new(&clients, 2500).send(owner.id(), key);
        assert_eq!(owner.unread_since(), Some(2500));
        assert!(!owner.seen_not_responding());
        owner.set_seen_not_responding(true);
        assert!(owner.seen_not_responding());
        assert_eq!(clients.each().count(), 1);
    }
}
