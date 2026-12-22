//! A DesignWare USB3 controller as a device (#239): plugged into a computer, EggOS is the
//! network adapter [`super::network_function`] describes. The controller reports in an event
//! buffer and takes its transfers from descriptors (TRBs) in memory. Each bulk endpoint runs
//! one endless transfer over a ring of slots, a cache line each, holding a TRB the controller
//! writes back and a link to the next slot, so no line is written from both sides at once.

use super::Setup;
use super::dwc3::{DEVICE_CONTROL, DEVICE_RESET, Dwc3};
use super::network_function::{
    Answer, BLOCK_BYTES, BlockReader, BlockWriter, DATA_ENDPOINT, NOTIFY_ENDPOINT, NOTIFY_INTERVAL,
    NOTIFY_PACKET, NetworkFunction, Speed,
};
use super::shared_memory::{copy_in, copy_out, read32, write32, zero};
use crate::dma::DmaMemory;
use crate::io::RegisterIo;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};

const EVENT_ADDRESS_LOW: usize = 0xc400;
const EVENT_ADDRESS_HIGH: usize = 0xc404;
/// The event buffer's size register, whose top bit masks its interrupt.
pub const EVENT_SIZE: usize = 0xc408;
/// The bit of [`EVENT_SIZE`] that masks the interrupt.
pub const EVENT_INTERRUPT_MASKED: u32 = 1 << 31;
const EVENT_COUNT: usize = 0xc40c;
const DEVICE_CONFIGURATION: usize = 0xc700;
const SPEED: u32 = 0x7;
const SPEED_HIGH: u32 = 0;
const SPEED_FULL: u32 = 1;
const SPEED_SUPER: u32 = 4;
const SPEED_SUPER_PLUS: u32 = 5;
const ADDRESS: u32 = 0x7f << 3;
const ADDRESS_SHIFT: u32 = 3;
const RECEIVE_PACKETS: u32 = 0x1f << 17;
const RECEIVE_PACKETS_4: u32 = 4 << 17;
const RUN: u32 = 1 << 31;
const DEVICE_EVENTS: usize = 0xc708;
const REPORT_UNPLUGGED: u32 = 1 << 0;
const REPORT_BUS_RESET: u32 = 1 << 1;
const REPORT_CONNECTED: u32 = 1 << 2;
const DEVICE_STATUS: usize = 0xc70c;
const HALTED: u32 = 1 << 22;
const ENDPOINTS_ON: usize = 0xc720;
const CONTROL_ENDPOINTS_ON: u32 = 0b11;
const ENDPOINT_COMMANDS: usize = 0xc800;
const ENDPOINT_STRIDE: usize = 0x10;

const COMMAND_CONFIGURE: u32 = 1;
const COMMAND_RESOURCE: u32 = 2;
const COMMAND_SET_STALL: u32 = 4;
const COMMAND_CLEAR_STALL: u32 = 5;
const COMMAND_START: u32 = 6;
const COMMAND_UPDATE: u32 = 7;
const COMMAND_END: u32 = 8;
const COMMAND_NEW_CONFIGURATION: u32 = 9;
const COMMAND_ACTIVE: u32 = 1 << 10;
const COMMAND_FORCED: u32 = 1 << 11;
const COMMAND_STATUS_SHIFT: u32 = 12;
const COMMAND_PARAMETER_SHIFT: u32 = 16;
const RESOURCE: u32 = 0x7f;
const COMMAND_POLLS: u32 = 50_000;
const END_TRANSFER_US: u32 = 100;

const KIND_SHIFT: u32 = 1;
const PACKET_SHIFT: u32 = 3;
const FIFO_SHIFT: u32 = 17;
const MODIFY: u32 = 2 << 30;
const REPORT_COMPLETE: u32 = 1 << 8;
const REPORT_PROGRESS: u32 = 1 << 9;
const REPORT_NOT_READY: u32 = 1 << 10;
const INTERVAL_SHIFT: u32 = 16;
const NUMBER_SHIFT: u32 = 25;
const KIND_CONTROL: u32 = 0;
const KIND_BULK: u32 = 2;
const KIND_INTERRUPT: u32 = 3;

const TRB_OWNED: u32 = 1 << 0;
const TRB_LAST: u32 = 1 << 1;
const TRB_CHAIN: u32 = 1 << 2;
const TRB_PAST_SHORT: u32 = 1 << 3;
const TRB_KIND_SHIFT: u32 = 4;
const TRB_REPORT_SHORT: u32 = 1 << 10;
const TRB_REPORT: u32 = 1 << 11;
const TRB_LENGTH: u32 = 0x00ff_ffff;
const TRB_STATUS_SHIFT: u32 = 28;
const TRB_STATUS_SETUP_PENDING: u32 = 2;
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_STATUS_WITHOUT_DATA: u32 = 3;
const TRB_STATUS_AFTER_DATA: u32 = 4;
const TRB_CONTROL_DATA: u32 = 5;
const TRB_LINK: u32 = 8;
const TRB_BYTES: usize = 16;

const EVENT_OF_CONTROLLER: u32 = 1 << 0;
const EVENT_COMPLETE: u32 = 1;
const EVENT_PROGRESS: u32 = 2;
const EVENT_NOT_READY: u32 = 3;
const NOT_READY_FOR_DATA: u32 = 1;
const NOT_READY_FOR_STATUS: u32 = 2;
const CONTROLLER_UNPLUGGED: u32 = 0;
const CONTROLLER_BUS_RESET: u32 = 1;
const CONTROLLER_CONNECTED: u32 = 2;

const EVENTS_AT: usize = 0x0000;
const EVENT_BYTES: usize = 0x1000;
const CONTROL_TRBS_AT: usize = 0x1000;
const SETUP_AT: usize = 0x1040;
const SETUP_BYTES: usize = 8;
const NOTIFY_TRB_AT: usize = 0x1080;
const NOTIFY_BUFFER_AT: usize = 0x10c0;
const CONTROL_BUFFER_AT: usize = 0x1400;
const CONTROL_BUFFER_BYTES: usize = 0x400;
const SEND_RING_AT: usize = 0x2000;
const RECEIVE_RING_AT: usize = 0x2400;
const SLOT_BYTES: usize = 64;
const SLOTS: usize = 5;
const MOST_QUEUED: usize = SLOTS - 1;
const RECEIVE_BLOCKS_AT: usize = 0x4000;
const SEND_BLOCKS_AT: usize = RECEIVE_BLOCKS_AT + SLOTS * BLOCK_BYTES;
/// The DMA memory a device needs.
pub const MEMORY_BYTES: usize = SEND_BLOCKS_AT + SLOTS * BLOCK_BYTES;

const _: () = assert!(CONTROL_BUFFER_AT + CONTROL_BUFFER_BYTES <= SEND_RING_AT);
const _: () = assert!(RECEIVE_RING_AT + SLOTS * SLOT_BYTES <= RECEIVE_BLOCKS_AT);

const CONTROL_OUT: usize = 0;
const CONTROL_IN: usize = 1;
const NOTIFY: usize = NOTIFY_ENDPOINT as usize * 2 + 1;
const RECEIVE: usize = DATA_ENDPOINT as usize * 2;
const SEND: usize = DATA_ENDPOINT as usize * 2 + 1;
const ENDPOINTS: usize = SEND + 1;
const DATA_RESOURCES: u32 = 2;

/// Why the controller could not become a device or send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceError {
    TooLittleMemory,
    TimedOut,
    CommandFailed,
    NoComputer,
    Full,
}

impl DeviceError {
    /// In words.
    pub fn description(self) -> &'static str {
        match self {
            Self::TooLittleMemory => "too little DMA memory for a USB device",
            Self::TimedOut => "the USB controller did not answer in time",
            Self::CommandFailed => "the USB controller refused a command",
            Self::NoComputer => "no computer uses the USB network",
            Self::Full => "the USB network's transmit queue is full",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Setup,
    Data { to_host: bool },
    StatusWanted { after_data: bool },
    Status,
}

/// A controller in device role, with its DMA memory. `pause` waits the microseconds it is
/// given.
#[derive(Debug)]
pub struct Dwc3Device<R: RegisterIo, M: DmaMemory> {
    core: Dwc3<R>,
    memory: M,
    function: NetworkFunction,
    pause: fn(u32),
    speed: Speed,
    stage: Stage,
    setup: Setup,
    event_at: usize,
    resources: [Option<u32>; ENDPOINTS],
    notifications: VecDeque<Vec<u8>>,
    next_to_receive: usize,
    reading: Option<BlockReader>,
    filling: Option<BlockWriter>,
    next_to_send: usize,
    in_flight: usize,
    sequence: u16,
}

fn slot_at(ring: usize, slot: usize) -> usize {
    ring + slot % SLOTS * SLOT_BYTES
}

impl<R: RegisterIo, M: DmaMemory> Dwc3Device<R, M> {
    /// The device `core` becomes, already in device role, with its queues in `memory`
    /// ([`MEMORY_BYTES`]).
    pub fn new(
        core: Dwc3<R>,
        memory: M,
        function: NetworkFunction,
        pause: fn(u32),
    ) -> Result<Self, (DeviceError, M)> {
        if memory.len() < MEMORY_BYTES {
            return Err((DeviceError::TooLittleMemory, memory));
        }
        Ok(Self {
            core,
            memory,
            function,
            pause,
            speed: Speed::High,
            stage: Stage::Setup,
            setup: Setup::get_descriptor(0, 0, 0),
            event_at: 0,
            resources: [None; ENDPOINTS],
            notifications: VecDeque::new(),
            next_to_receive: 0,
            reading: None,
            filling: None,
            next_to_send: 0,
            in_flight: 0,
            sequence: 0,
        })
    }

    /// The memory back, once [`Self::disconnect`] stopped the controller.
    pub fn into_memory(self) -> M {
        self.memory
    }

    fn address(&self, at: usize) -> u64 {
        self.memory.dma_addr().get() + at as u64
    }

    fn update(&self, register: usize, clear: u32, set: u32) {
        let value = self.core.regs.read32(register);
        self.core.regs.write32(register, (value & !clear) | set);
    }

    fn command(
        &self,
        endpoint: usize,
        command: u32,
        parameters: [u32; 2],
    ) -> Result<u32, DeviceError> {
        let at = ENDPOINT_COMMANDS + endpoint * ENDPOINT_STRIDE;
        let regs = &self.core.regs;
        regs.write32(at, 0);
        regs.write32(at + 4, parameters[1]);
        regs.write32(at + 8, parameters[0]);
        fence(Ordering::SeqCst);
        regs.write32(at + 12, command | COMMAND_ACTIVE);
        for _ in 0..COMMAND_POLLS {
            let done = regs.read32(at + 12);
            if done & COMMAND_ACTIVE == 0 {
                return match (done >> COMMAND_STATUS_SHIFT) & 0xf {
                    0 => Ok(done),
                    _ => Err(DeviceError::CommandFailed),
                };
            }
            core::hint::spin_loop();
        }
        Err(DeviceError::TimedOut)
    }

    fn configure(
        &self,
        endpoint: usize,
        kind: u32,
        packet: u16,
        interval: u8,
        action: u32,
    ) -> Result<(), DeviceError> {
        let fifo = if endpoint & 1 == 1 { endpoint / 2 } else { 0 } as u32;
        let reports = match kind {
            KIND_CONTROL => REPORT_COMPLETE | REPORT_NOT_READY,
            _ => REPORT_COMPLETE | REPORT_PROGRESS,
        };
        self.command(
            endpoint,
            COMMAND_CONFIGURE,
            [
                kind << KIND_SHIFT
                    | u32::from(packet) << PACKET_SHIFT
                    | fifo << FIFO_SHIFT
                    | action,
                reports
                    | u32::from(interval.saturating_sub(1)) << INTERVAL_SHIFT
                    | (endpoint as u32) << NUMBER_SHIFT,
            ],
        )
        .map(|_| ())
    }

    fn give_resource(&self, endpoint: usize) -> Result<(), DeviceError> {
        self.command(endpoint, COMMAND_RESOURCE, [1, 0]).map(|_| ())
    }

    fn write_trb(&self, at: usize, buffer: u64, length: u32, control: u32) {
        write32(&self.memory, at, buffer as u32);
        write32(&self.memory, at + 4, (buffer >> 32) as u32);
        write32(&self.memory, at + 8, length);
        fence(Ordering::SeqCst);
        write32(&self.memory, at + 12, control | TRB_OWNED);
        fence(Ordering::SeqCst);
    }

    fn start_transfer(&mut self, endpoint: usize, trb: usize) -> Result<(), DeviceError> {
        let address = self.address(trb);
        let done = self.command(
            endpoint,
            COMMAND_START,
            [(address >> 32) as u32, address as u32],
        )?;
        self.resources[endpoint] = Some((done >> COMMAND_PARAMETER_SHIFT) & RESOURCE);
        Ok(())
    }

    fn end_transfer(&mut self, endpoint: usize) {
        if let Some(resource) = self.resources[endpoint].take() {
            let command = COMMAND_END | COMMAND_FORCED | resource << COMMAND_PARAMETER_SHIFT;
            let _ = self.command(endpoint, command, [0, 0]);
            (self.pause)(END_TRANSFER_US);
        }
    }

    fn expect_setup(&mut self) -> Result<(), DeviceError> {
        self.stage = Stage::Setup;
        self.write_trb(
            CONTROL_TRBS_AT,
            self.address(SETUP_AT),
            SETUP_BYTES as u32,
            TRB_SETUP << TRB_KIND_SHIFT | TRB_LAST | TRB_REPORT | TRB_REPORT_SHORT,
        );
        self.start_transfer(CONTROL_OUT, CONTROL_TRBS_AT)
    }

    fn refuse_request(&mut self) -> Result<(), DeviceError> {
        self.end_transfer(CONTROL_OUT);
        self.end_transfer(CONTROL_IN);
        self.command(CONTROL_OUT, COMMAND_SET_STALL, [0, 0])?;
        self.expect_setup()
    }

    /// Puts the device on the bus, as fast as `super_speed` allows: whether the controller
    /// started before `keep_waiting` gave up.
    pub fn connect(
        &mut self,
        super_speed: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), DeviceError> {
        self.core.regs.write32(DEVICE_CONTROL, DEVICE_RESET);
        while self.core.regs.read32(DEVICE_CONTROL) & DEVICE_RESET != 0 {
            if !keep_waiting() {
                return Err(DeviceError::TimedOut);
            }
            core::hint::spin_loop();
        }
        self.forget_transfers();
        zero(&self.memory, 0, RECEIVE_BLOCKS_AT);
        self.event_at = 0;
        let events = self.address(EVENTS_AT);
        let regs = &self.core.regs;
        regs.write32(EVENT_ADDRESS_LOW, events as u32);
        regs.write32(EVENT_ADDRESS_HIGH, (events >> 32) as u32);
        regs.write32(EVENT_SIZE, EVENT_BYTES as u32);
        regs.write32(EVENT_COUNT, 0);
        let speed = if super_speed { SPEED_SUPER } else { SPEED_HIGH };
        self.update(
            DEVICE_CONFIGURATION,
            SPEED | ADDRESS | RECEIVE_PACKETS,
            speed | RECEIVE_PACKETS_4,
        );
        self.command(CONTROL_OUT, COMMAND_NEW_CONFIGURATION, [0, 0])?;
        for endpoint in [CONTROL_OUT, CONTROL_IN] {
            self.configure(endpoint, KIND_CONTROL, 512, 0, 0)?;
            self.give_resource(endpoint)?;
        }
        self.core.regs.write32(ENDPOINTS_ON, CONTROL_ENDPOINTS_ON);
        self.expect_setup()?;
        self.core.regs.write32(
            DEVICE_EVENTS,
            REPORT_UNPLUGGED | REPORT_BUS_RESET | REPORT_CONNECTED,
        );
        self.update(DEVICE_CONTROL, 0, RUN);
        while self.core.regs.read32(DEVICE_STATUS) & HALTED != 0 {
            if !keep_waiting() {
                return Err(DeviceError::TimedOut);
            }
            core::hint::spin_loop();
        }
        Ok(())
    }

    /// Takes the device off the bus and stops the controller: whether it stopped, after which
    /// it no longer touches its memory.
    pub fn disconnect(&mut self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        for endpoint in 0..ENDPOINTS {
            self.end_transfer(endpoint);
        }
        self.forget_transfers();
        self.core.regs.write32(DEVICE_EVENTS, 0);
        self.core.regs.write32(ENDPOINTS_ON, 0);
        self.acknowledge_events();
        self.update(DEVICE_CONTROL, RUN, 0);
        loop {
            self.acknowledge_events();
            if self.core.regs.read32(DEVICE_STATUS) & HALTED != 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    fn acknowledge_events(&self) {
        let count = self.core.regs.read32(EVENT_COUNT) & 0xffff;
        self.core.regs.write32(EVENT_COUNT, count);
    }

    fn forget_transfers(&mut self) {
        self.function.reset();
        self.resources = [None; ENDPOINTS];
        self.notifications.clear();
        self.stage = Stage::Setup;
        self.forget_blocks();
    }

    fn forget_blocks(&mut self) {
        self.next_to_receive = 0;
        self.reading = None;
        self.filling = None;
        self.next_to_send = 0;
        self.in_flight = 0;
    }

    /// Whether a computer's driver uses the network.
    pub fn is_link_up(&self) -> bool {
        self.function.carries_data()
    }

    fn stop_data(&mut self) {
        self.end_transfer(RECEIVE);
        self.end_transfer(SEND);
        self.forget_blocks();
    }

    fn set_configured(&mut self, configured: bool) -> Result<(), DeviceError> {
        self.stop_data();
        self.end_transfer(NOTIFY);
        self.notifications.clear();
        self.core.regs.write32(ENDPOINTS_ON, CONTROL_ENDPOINTS_ON);
        if !configured {
            return Ok(());
        }
        self.command(
            CONTROL_OUT,
            COMMAND_NEW_CONFIGURATION | DATA_RESOURCES << COMMAND_PARAMETER_SHIFT,
            [0, 0],
        )?;
        let packet = self.speed.bulk_packet();
        let interval = match self.speed {
            Speed::Full => 1,
            _ => NOTIFY_INTERVAL,
        };
        self.configure(NOTIFY, KIND_INTERRUPT, NOTIFY_PACKET, interval, 0)?;
        self.configure(RECEIVE, KIND_BULK, packet, 0, 0)?;
        self.configure(SEND, KIND_BULK, packet, 0, 0)?;
        for endpoint in [NOTIFY, RECEIVE, SEND] {
            self.give_resource(endpoint)?;
        }
        self.core.regs.write32(
            ENDPOINTS_ON,
            CONTROL_ENDPOINTS_ON | 1 << NOTIFY | 1 << RECEIVE | 1 << SEND,
        );
        Ok(())
    }

    fn queue_block(
        &mut self,
        endpoint: usize,
        slot: usize,
        length: usize,
    ) -> Result<(), DeviceError> {
        let (ring, blocks, extra) = match endpoint {
            RECEIVE => (
                RECEIVE_RING_AT,
                RECEIVE_BLOCKS_AT,
                TRB_PAST_SHORT | TRB_REPORT_SHORT,
            ),
            _ => (SEND_RING_AT, SEND_BLOCKS_AT, 0),
        };
        let at = slot_at(ring, slot);
        self.write_trb(
            at + TRB_BYTES,
            self.address(slot_at(ring, slot + 1)),
            0,
            TRB_LINK << TRB_KIND_SHIFT,
        );
        self.write_trb(
            at,
            self.address(blocks + slot % SLOTS * BLOCK_BYTES),
            length as u32,
            TRB_NORMAL << TRB_KIND_SHIFT | TRB_REPORT | extra,
        );
        match self.resources[endpoint] {
            Some(resource) => self
                .command(
                    endpoint,
                    COMMAND_UPDATE | resource << COMMAND_PARAMETER_SHIFT,
                    [0, 0],
                )
                .map(|_| ()),
            None => self.start_transfer(endpoint, at),
        }
    }

    fn start_data(&mut self) -> Result<(), DeviceError> {
        for endpoint in [RECEIVE, SEND] {
            self.command(endpoint, COMMAND_CLEAR_STALL, [0, 0])?;
        }
        for ring in [RECEIVE_RING_AT, SEND_RING_AT] {
            for slot in 0..SLOTS {
                write32(&self.memory, slot_at(ring, slot) + 12, 0);
            }
        }
        for slot in 0..MOST_QUEUED {
            self.queue_block(RECEIVE, slot, BLOCK_BYTES)?;
        }
        self.notifications = self.function.notifications(true, self.speed).into();
        self.send_notification()
    }

    fn send_notification(&mut self) -> Result<(), DeviceError> {
        if self.resources[NOTIFY].is_some() {
            return Ok(());
        }
        let Some(bytes) = self.notifications.pop_front() else {
            return Ok(());
        };
        copy_in(&self.memory, NOTIFY_BUFFER_AT, &bytes);
        self.write_trb(
            NOTIFY_TRB_AT,
            self.address(NOTIFY_BUFFER_AT),
            bytes.len() as u32,
            TRB_NORMAL << TRB_KIND_SHIFT | TRB_LAST | TRB_REPORT,
        );
        self.start_transfer(NOTIFY, NOTIFY_TRB_AT)
    }

    fn control_packet(&self) -> usize {
        match self.speed {
            Speed::Super => 512,
            _ => 64,
        }
    }

    fn send_answer(&mut self, bytes: &[u8]) -> Result<(), DeviceError> {
        let asked = usize::from(self.setup.length);
        let length = bytes.len().min(asked).min(CONTROL_BUFFER_BYTES);
        copy_in(&self.memory, CONTROL_BUFFER_AT, &bytes[..length]);
        let data = TRB_CONTROL_DATA << TRB_KIND_SHIFT;
        let ends = TRB_LAST | TRB_REPORT | TRB_REPORT_SHORT;
        let buffer = self.address(CONTROL_BUFFER_AT);
        let needs_empty_packet =
            length < asked && length > 0 && length.is_multiple_of(self.control_packet());
        if needs_empty_packet {
            self.write_trb(CONTROL_TRBS_AT + TRB_BYTES, buffer, 0, data | ends);
            self.write_trb(CONTROL_TRBS_AT, buffer, length as u32, data | TRB_CHAIN);
        } else {
            self.write_trb(CONTROL_TRBS_AT, buffer, length as u32, data | ends);
        }
        self.stage = Stage::Data { to_host: true };
        self.start_transfer(CONTROL_IN, CONTROL_TRBS_AT)
    }

    fn take_request(&mut self) -> Result<(), DeviceError> {
        let mut bytes = [0u8; SETUP_BYTES];
        copy_out(&self.memory, SETUP_AT, &mut bytes);
        let half = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        self.setup = Setup {
            request_type: bytes[0],
            request: bytes[1],
            value: half(2),
            index: half(4),
            length: half(6),
        };
        let answer = self.function.request(&self.setup, self.speed);
        match answer {
            Answer::Data(bytes) if self.setup.length > 0 => return self.send_answer(&bytes),
            Answer::WantsData => {
                let whole = usize::from(self.setup.length).next_multiple_of(self.control_packet());
                if whole > CONTROL_BUFFER_BYTES {
                    return self.refuse_request();
                }
                self.write_trb(
                    CONTROL_TRBS_AT,
                    self.address(CONTROL_BUFFER_AT),
                    whole as u32,
                    TRB_CONTROL_DATA << TRB_KIND_SHIFT | TRB_LAST | TRB_REPORT | TRB_REPORT_SHORT,
                );
                self.stage = Stage::Data { to_host: false };
                return self.start_transfer(CONTROL_OUT, CONTROL_TRBS_AT);
            }
            Answer::Stall => return self.refuse_request(),
            _ if self.setup.length > 0 && !matches!(answer, Answer::Data(_)) => {
                return self.refuse_request();
            }
            Answer::Data(_) | Answer::Done => {}
            Answer::Address(address) => self.update(
                DEVICE_CONFIGURATION,
                ADDRESS,
                u32::from(address) << ADDRESS_SHIFT,
            ),
            Answer::Configured(configured) => self.set_configured(configured)?,
            Answer::DataEndpoints(on) => {
                self.stop_data();
                if on {
                    self.start_data()?;
                }
            }
            Answer::Halt(address, halts) => {
                let endpoint = usize::from(address & 0xf) * 2 + usize::from(address >> 7);
                let command = if halts {
                    COMMAND_SET_STALL
                } else {
                    COMMAND_CLEAR_STALL
                };
                self.command(endpoint, command, [0, 0])?;
            }
        }
        self.stage = Stage::StatusWanted { after_data: false };
        Ok(())
    }

    fn finish_data(&mut self, to_host: bool) -> Result<(), DeviceError> {
        let left = read32(&self.memory, CONTROL_TRBS_AT + 8);
        if left >> TRB_STATUS_SHIFT == TRB_STATUS_SETUP_PENDING {
            return self.expect_setup();
        }
        if !to_host {
            let asked = usize::from(self.setup.length);
            let whole = asked.next_multiple_of(self.control_packet());
            let received = whole
                .saturating_sub((left & TRB_LENGTH) as usize)
                .min(asked)
                .min(CONTROL_BUFFER_BYTES);
            let mut data = [0u8; CONTROL_BUFFER_BYTES];
            copy_out(&self.memory, CONTROL_BUFFER_AT, &mut data[..received]);
            if !self.function.take_data(&self.setup, &data[..received]) {
                return self.refuse_request();
            }
        }
        self.stage = Stage::StatusWanted { after_data: true };
        Ok(())
    }

    fn control_event(
        &mut self,
        endpoint: usize,
        kind: u32,
        status: u32,
    ) -> Result<(), DeviceError> {
        match (kind, self.stage) {
            (EVENT_COMPLETE, stage) => {
                self.resources[endpoint] = None;
                match stage {
                    Stage::Setup => self.take_request(),
                    Stage::Data { to_host } => self.finish_data(to_host),
                    Stage::Status | Stage::StatusWanted { .. } => self.expect_setup(),
                }
            }
            (EVENT_NOT_READY, Stage::Data { to_host })
                if status & 0x3 == NOT_READY_FOR_DATA && to_host != (endpoint == CONTROL_IN) =>
            {
                self.refuse_request()
            }
            (EVENT_NOT_READY, Stage::StatusWanted { after_data })
                if status & 0x3 == NOT_READY_FOR_STATUS =>
            {
                let kind = match after_data {
                    true => TRB_STATUS_AFTER_DATA,
                    false => TRB_STATUS_WITHOUT_DATA,
                };
                self.write_trb(
                    CONTROL_TRBS_AT,
                    self.address(SETUP_AT),
                    0,
                    kind << TRB_KIND_SHIFT | TRB_LAST | TRB_REPORT | TRB_REPORT_SHORT,
                );
                self.stage = Stage::Status;
                self.start_transfer(endpoint, CONTROL_TRBS_AT)
            }
            _ => Ok(()),
        }
    }

    fn leave_bus(&mut self) -> Result<(), DeviceError> {
        self.stop_data();
        self.end_transfer(NOTIFY);
        self.notifications.clear();
        self.function.reset();
        self.update(DEVICE_CONFIGURATION, ADDRESS, 0);
        match self.stage {
            Stage::Setup => Ok(()),
            _ => self.refuse_request(),
        }
    }

    fn take_speed(&mut self) -> Result<(), DeviceError> {
        self.speed = match self.core.regs.read32(DEVICE_STATUS) & SPEED {
            SPEED_SUPER | SPEED_SUPER_PLUS => Speed::Super,
            SPEED_HIGH => Speed::High,
            SPEED_FULL => Speed::Full,
            _ => Speed::Full,
        };
        let packet = self.control_packet() as u16;
        self.configure(CONTROL_OUT, KIND_CONTROL, packet, 0, MODIFY)?;
        self.configure(CONTROL_IN, KIND_CONTROL, packet, 0, MODIFY)
    }

    fn take_event(&mut self, event: u32) -> Result<(), DeviceError> {
        if event & EVENT_OF_CONTROLLER != 0 {
            return match (event >> 8) & 0x1f {
                CONTROLLER_UNPLUGGED | CONTROLLER_BUS_RESET => self.leave_bus(),
                CONTROLLER_CONNECTED => self.take_speed(),
                _ => Ok(()),
            };
        }
        let endpoint = ((event >> 1) & 0x1f) as usize;
        let kind = (event >> 6) & 0xf;
        match (endpoint, kind) {
            (CONTROL_OUT | CONTROL_IN, _) => {
                self.control_event(endpoint, kind, (event >> 12) & 0xf)
            }
            (NOTIFY, EVENT_COMPLETE) => {
                self.resources[NOTIFY] = None;
                self.send_notification()
            }
            (SEND, EVENT_COMPLETE | EVENT_PROGRESS) => {
                self.reclaim_sent();
                match self.in_flight {
                    0 => self.send_filled(),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    /// Handles what the controller reported since the last call and lets it interrupt again.
    pub fn service(&mut self) {
        loop {
            let count = (self.core.regs.read32(EVENT_COUNT) & 0xffff) as usize;
            if count == 0 {
                break;
            }
            for _ in 0..count.min(EVENT_BYTES) / 4 {
                let event = read32(&self.memory, EVENTS_AT + self.event_at);
                self.event_at = (self.event_at + 4) % EVENT_BYTES;
                if self.take_event(event).is_err() {
                    let _ = self.refuse_request();
                }
            }
            self.core.regs.write32(EVENT_COUNT, count as u32);
        }
        self.core.regs.write32(EVENT_SIZE, EVENT_BYTES as u32);
    }

    fn is_done(&self, ring: usize, slot: usize) -> bool {
        read32(&self.memory, slot_at(ring, slot) + 12) & TRB_OWNED == 0
    }

    fn received_block(&self, slot: usize) -> &[u8] {
        let left = read32(&self.memory, slot_at(RECEIVE_RING_AT, slot) + 8) & TRB_LENGTH;
        let length = BLOCK_BYTES.saturating_sub(left as usize);
        let at = RECEIVE_BLOCKS_AT + slot % SLOTS * BLOCK_BYTES;
        // SAFETY: the block lies inside the memory and the controller gave it back.
        unsafe { core::slice::from_raw_parts(self.memory.as_mut_ptr().add(at), length) }
    }

    /// Copies the next frame the computer sent into the start of `frame`: its length, or
    /// `None` when there is none.
    pub fn receive(&mut self, frame: &mut [u8]) -> Option<usize> {
        while self.is_link_up() && self.resources[RECEIVE].is_some() {
            let slot = self.next_to_receive;
            if self.reading.is_none() {
                if !self.is_done(RECEIVE_RING_AT, slot) {
                    return None;
                }
                let at = RECEIVE_BLOCKS_AT + slot * BLOCK_BYTES;
                self.memory.prepare_for_cpu(at, BLOCK_BYTES);
                self.reading = BlockReader::new(self.received_block(slot));
            }
            if let Some(mut reader) = self.reading.take() {
                let block = self.received_block(slot);
                while let Some(range) = reader.next_frame(block) {
                    let length = range.len();
                    if let Some(room) = frame.get_mut(..length) {
                        room.copy_from_slice(&block[range]);
                        self.reading = Some(reader);
                        return Some(length);
                    }
                }
            }
            self.next_to_receive = (slot + 1) % SLOTS;
            let empty = (slot + MOST_QUEUED) % SLOTS;
            if self.queue_block(RECEIVE, empty, BLOCK_BYTES).is_err() {
                return None;
            }
        }
        None
    }

    fn reclaim_sent(&mut self) {
        while self.in_flight > 0 {
            let oldest = (self.next_to_send + SLOTS - self.in_flight) % SLOTS;
            if !self.is_done(SEND_RING_AT, oldest) {
                return;
            }
            self.in_flight -= 1;
        }
    }

    fn send_filled(&mut self) -> Result<(), DeviceError> {
        let Some(writer) = self.filling.take_if(|writer| !writer.is_empty()) else {
            return Ok(());
        };
        let slot = self.next_to_send;
        let at = SEND_BLOCKS_AT + slot * BLOCK_BYTES;
        let memory = &self.memory;
        let length = writer.finish(
            self.sequence,
            self.speed.bulk_packet(),
            &mut |offset, bytes| copy_in(memory, at + offset, bytes),
        );
        self.sequence = self.sequence.wrapping_add(1);
        self.next_to_send = (slot + 1) % SLOTS;
        self.in_flight += 1;
        self.queue_block(SEND, slot, length)
    }

    /// Sends `frame` to the computer: at once when the bus is idle, otherwise together with
    /// the frames that follow it once the transfer under way is over.
    pub fn transmit(&mut self, frame: &[u8]) -> Result<(), DeviceError> {
        if !self.is_link_up() {
            return Err(DeviceError::NoComputer);
        }
        self.reclaim_sent();
        for _ in 0..2 {
            if self.in_flight == MOST_QUEUED {
                return Err(DeviceError::Full);
            }
            let at = SEND_BLOCKS_AT + self.next_to_send * BLOCK_BYTES;
            let limit = self.function.input_size();
            let memory = &self.memory;
            let writer = self.filling.get_or_insert_with(|| BlockWriter::new(limit));
            let fits = writer.add(frame, &mut |offset, bytes| {
                copy_in(memory, at + offset, bytes);
            });
            if fits {
                return match self.in_flight {
                    0 => self.send_filled(),
                    _ => Ok(()),
                };
            }
            if writer.is_empty() {
                return Err(DeviceError::Full);
            }
            self.send_filled()?;
        }
        Err(DeviceError::Full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dma::fake::HostDma;
    use crate::io::fake::FakeRegs;
    use crate::usb::dwc3::Quirks;

    type Fake = Dwc3Device<FakeRegs, HostDma>;

    fn event_of(endpoint: usize, kind: u32, status: u32) -> u32 {
        (endpoint as u32) << 1 | kind << 6 | status << 12
    }

    fn device() -> Fake {
        let core = Dwc3 {
            regs: FakeRegs::default(),
            ports: 1,
            quirks: Quirks::default(),
        };
        let memory = HostDma::zeroed(MEMORY_BYTES / 4096);
        let function = NetworkFunction::new([2, 0, 0, 0, 0, 1]);
        let mut device = Dwc3Device::new(core, memory, function, |_| ())
            .ok()
            .unwrap();
        device.connect(true, &mut || false).unwrap();
        device
    }

    fn report(device: &mut Fake, event: u32) {
        write32(&device.memory, EVENTS_AT + device.event_at, event);
        device.core.regs.script_reads(EVENT_COUNT, &[4]);
        device.service();
    }

    fn ask(device: &mut Fake, packet: [u8; 8]) {
        copy_in(&device.memory, SETUP_AT, &packet);
        report(device, event_of(CONTROL_OUT, EVENT_COMPLETE, 0));
    }

    fn acknowledge(device: &mut Fake) {
        report(
            device,
            event_of(CONTROL_IN, EVENT_NOT_READY, NOT_READY_FOR_STATUS),
        );
        assert_eq!(device.stage, Stage::Status);
        report(device, event_of(CONTROL_IN, EVENT_COMPLETE, 0));
        assert_eq!(device.stage, Stage::Setup);
    }

    fn configured() -> Fake {
        let mut device = device();
        ask(&mut device, [0, 9, 1, 0, 0, 0, 0, 0]);
        acknowledge(&mut device);
        ask(&mut device, [1, 11, 1, 0, 1, 0, 0, 0]);
        acknowledge(&mut device);
        device
    }

    #[test]
    fn a_descriptor_is_sent_cut_to_what_was_asked() {
        let mut device = device();
        ask(&mut device, [0x80, 6, 0, 1, 0, 0, 8, 0]);
        assert_eq!(device.stage, Stage::Data { to_host: true });
        assert_eq!(read32(&device.memory, CONTROL_TRBS_AT + 8), 8);
        let mut bytes = [0u8; 2];
        copy_out(&device.memory, CONTROL_BUFFER_AT, &mut bytes);
        assert_eq!(bytes, [18, 1]);
    }

    #[test]
    fn an_unknown_request_is_stalled_and_the_next_one_awaited() {
        let mut device = device();
        ask(&mut device, [0x40, 0x99, 0, 0, 0, 0, 0, 0]);
        assert_eq!(device.stage, Stage::Setup);
        let stall = (ENDPOINT_COMMANDS + 12, COMMAND_SET_STALL | COMMAND_ACTIVE);
        assert!(device.core.regs.writes().contains(&stall));
    }

    #[test]
    fn choosing_the_data_setting_brings_the_link_up_and_a_reset_takes_it_down() {
        let mut device = configured();
        assert!(device.is_link_up());
        assert!(!device.is_done(RECEIVE_RING_AT, MOST_QUEUED - 1));
        assert!(device.is_done(RECEIVE_RING_AT, MOST_QUEUED));
        report(&mut device, EVENT_OF_CONTROLLER | CONTROLLER_BUS_RESET << 8);
        assert!(!device.is_link_up());
        assert_eq!(device.transmit(&[0; 60]), Err(DeviceError::NoComputer));
    }

    #[test]
    fn frames_sent_while_a_block_is_under_way_share_the_next_one() {
        let mut device = configured();
        for value in 1..=3u8 {
            assert_eq!(device.transmit(&[value; 60]), Ok(()));
        }
        assert_eq!(device.in_flight, 1);
        let control = slot_at(SEND_RING_AT, 0) + 12;
        write32(&device.memory, control, 0);
        report(&mut device, event_of(SEND, EVENT_PROGRESS, 0));
        assert_eq!((device.in_flight, device.next_to_send), (1, 2));
        let length = read32(&device.memory, slot_at(SEND_RING_AT, 1) + 8) as usize;
        let mut block = alloc::vec![0u8; length];
        copy_out(&device.memory, SEND_BLOCKS_AT + BLOCK_BYTES, &mut block);
        let mut reader = BlockReader::new(&block).unwrap();
        let frames: Vec<u8> = core::iter::from_fn(|| reader.next_frame(&block))
            .map(|range| block[range.start])
            .collect();
        assert_eq!(frames, [2, 3]);
    }

    #[test]
    fn a_received_block_gives_its_frames_and_goes_back_to_the_controller() {
        let mut device = configured();
        let mut block = alloc::vec![0u8; BLOCK_BYTES];
        let mut writer = BlockWriter::new(BLOCK_BYTES);
        let mut put = |at: usize, bytes: &[u8]| {
            block[at..at + bytes.len()].copy_from_slice(bytes);
        };
        assert!(writer.add(&[7; 90], &mut put));
        assert!(writer.add(&[8; 60], &mut put));
        let length = writer.finish(0, 512, &mut put);
        copy_in(&device.memory, RECEIVE_BLOCKS_AT, &block[..length]);
        let slot = slot_at(RECEIVE_RING_AT, 0);
        write32(&device.memory, slot + 8, (BLOCK_BYTES - length) as u32);
        write32(&device.memory, slot + 12, 0);
        let mut frame = [0u8; 1514];
        assert_eq!(device.receive(&mut frame), Some(90));
        assert_eq!(device.receive(&mut frame), Some(60));
        assert_eq!(frame[0], 8);
        assert_eq!(device.receive(&mut frame), None);
        assert!(device.is_done(RECEIVE_RING_AT, 0));
        assert!(!device.is_done(RECEIVE_RING_AT, MOST_QUEUED));
    }
}
