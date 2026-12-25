use super::*;
use crate::tests::TestPlatform as P;
use eggos_drivers::gpu::render::{Findings, Page, Pages, Piece};
use eggos_gpu_abi::{Bind, access, placement};
use std::sync::{Arc as StdArc, Mutex};

/// What the test's GPU was asked, and what it says.
#[derive(Debug, Default)]
struct Seen {
    bound: Vec<(u64, u64, bool)>,
    unbound: Vec<(u64, u64)>,
    submitted: Vec<Vec<Commands>>,
    completed: u64,
    recovered: Vec<u32>,
    stopped: Vec<u32>,
    closed: Vec<u32>,
    spaces: u32,
}

struct TestGpu {
    info: Info,
    seen: StdArc<Mutex<Seen>>,
}

const LOCAL_BYTES: u64 = 1 << 24;

impl RenderDriver for TestGpu {
    fn info(&self) -> &Info {
        &self.info
    }

    fn local_memory(&self) -> Option<LocalMemory> {
        Some(LocalMemory {
            start: 0x10_0000,
            end: LOCAL_BYTES,
            mapped_at: 0xE000_0000,
            mapped_bytes: LOCAL_BYTES / 2,
        })
    }

    fn snoops(&self) -> bool {
        true
    }

    fn create_space(&mut self, _pages: &mut dyn Pages) -> Result<u32, RenderError> {
        let mut seen = self.seen.lock().unwrap();
        seen.spaces += 1;
        Ok(seen.spaces)
    }

    fn close_space(&mut self, _space: u32, _pages: &mut dyn Pages) {
        self.seen.lock().unwrap().spaces -= 1;
    }

    fn bind(
        &mut self,
        _space: u32,
        mut address: u64,
        pieces: &[Piece],
        _access: u32,
        _pages: &mut dyn Pages,
    ) -> Result<(), RenderError> {
        for piece in pieces {
            let own = (address, piece.bytes, piece.is_local);
            self.seen.lock().unwrap().bound.push(own);
            address += piece.bytes;
        }
        Ok(())
    }

    fn unbind(&mut self, _space: u32, address: u64, bytes: u64, _pages: &mut dyn Pages) {
        self.seen.lock().unwrap().unbound.push((address, bytes));
    }

    fn create_queue(
        &mut self,
        _space: u32,
        _kind: u32,
        _priority: u32,
        _pages: &mut dyn Pages,
    ) -> Result<u32, RenderError> {
        Ok(7)
    }

    fn close_queue(&mut self, queue: u32, _pages: &mut dyn Pages) {
        self.seen.lock().unwrap().closed.push(queue);
    }

    fn submit(&mut self, _queue: u32, commands: &[Commands]) -> Result<(), RenderError> {
        self.seen.lock().unwrap().submitted.push(commands.to_vec());
        Ok(())
    }

    fn completed(&mut self, _queue: u32) -> u64 {
        self.seen.lock().unwrap().completed
    }

    fn look(&mut self) -> Findings {
        Findings {
            stopped: core::mem::take(&mut self.seen.lock().unwrap().stopped),
            ..Findings::default()
        }
    }

    fn recover(&mut self, queue: u32) -> Result<(), RenderError> {
        self.seen.lock().unwrap().recovered.push(queue);
        Ok(())
    }

    fn clear_local(&mut self, _start: u64, _bytes: u64) -> bool {
        true
    }

    fn clock(&mut self) -> u64 {
        42
    }

    fn set_busy(&mut self, _is_busy: bool) {}

    fn suspend(&mut self) {}

    fn resume(&mut self) -> Result<(), RenderError> {
        Ok(())
    }
}

static EVENTS: DeviceEvents = DeviceEvents::new();

fn test_gpu() -> (Arc<Gpu>, StdArc<Mutex<Seen>>) {
    let seen = StdArc::new(Mutex::new(Seen::default()));
    let mut info = Info::EMPTY;
    info.queues[0] = 1;
    info.address_start = 0x1000;
    info.address_end = 1 << 40;
    let driver = TestGpu {
        info,
        seen: StdArc::clone(&seen),
    };
    (Gpu::new(Box::new(driver), &EVENTS), seen)
}

const COMMANDS: Commands = Commands {
    address: 0x1000,
    bytes: 64,
    flags: 0,
};

#[test]
fn work_waits_for_its_timelines_and_then_moves_others() {
    let (gpu, seen) = test_gpu();
    let client = Client::open(Some(gpu)).unwrap();
    let queue = client.create_queue(0, 1).unwrap();
    let [before, after] = [client.create_timeline(0), client.create_timeline(5)];
    let moment = |handle: u32, value: u64| Moment {
        timeline: client.timeline(handle).unwrap(),
        value,
    };
    client
        .submit::<P>(
            queue,
            alloc::vec![COMMANDS],
            alloc::vec![moment(before, 3)],
            alloc::vec![moment(after, 9)],
        )
        .unwrap();
    assert!(seen.lock().unwrap().submitted.is_empty());
    client.signal::<P>(before, 2).unwrap();
    client.gpu.as_ref().unwrap().step::<P>();
    assert!(seen.lock().unwrap().submitted.is_empty());
    client.signal::<P>(before, 3).unwrap();
    assert!(client.gpu.as_ref().unwrap().step::<P>());
    assert_eq!(seen.lock().unwrap().submitted, [[COMMANDS]]);
    assert_eq!(client.timeline(after).unwrap().value(), 5);
    seen.lock().unwrap().completed = 1;
    assert!(!client.gpu.as_ref().unwrap().step::<P>());
    assert_eq!(client.timeline(after).unwrap().value(), 9);
    assert_eq!(wait::<P>(&[moment(after, 9)], true, u64::MAX), Ok(0));
}

#[test]
fn a_hung_queue_is_given_up_and_nobody_waits_for_ever() {
    let (gpu, seen) = test_gpu();
    let client = Client::open(Some(Arc::clone(&gpu))).unwrap();
    let queue = client.create_queue(0, 1).unwrap();
    let after = client.create_timeline(0);
    let signals = alloc::vec![Moment {
        timeline: client.timeline(after).unwrap(),
        value: 1,
    }];
    client
        .submit::<P>(queue, alloc::vec![COMMANDS], Vec::new(), signals)
        .unwrap();
    seen.lock().unwrap().stopped.push(7);
    gpu.step::<P>();
    assert_eq!(seen.lock().unwrap().recovered, [7]);
    assert_eq!(client.timeline(after).unwrap().value(), 1);
    assert_eq!(client.queue_state(queue), Ok((queue_state::GUILTY, 0)));
    let again = client.submit::<P>(queue, Vec::new(), Vec::new(), Vec::new());
    assert_eq!(again, Err(GpuCallError::Lost));
}

fn bind(handle: u32, offset: u64, bytes: u64, address: u64) -> Bind {
    Bind {
        handle,
        access: access::READ,
        offset,
        bytes,
        address,
    }
}

#[test]
fn local_memory_is_bound_until_its_mapping_goes() {
    let (gpu, seen) = test_gpu();
    let client = Client::open(Some(Arc::clone(&gpu))).unwrap();
    let left = gpu.free_local.lock().left();
    let (handle, memory) = client.create_memory(0x3_0000, placement::LOCAL).unwrap();
    assert!(memory.is_local() && !memory.is_mappable());
    let (mapped, reached) = client
        .create_memory(0x1_0000, placement::LOCAL_MAPPED)
        .unwrap();
    assert!(reached.is_mappable());
    assert_eq!(
        crate::process::LentFrames::frame_at(&*reached, 0x1000),
        0xE010_1000
    );
    client.bind(&bind(handle, 0, 0x3_0000, 0x10_0000)).unwrap();
    assert_eq!(seen.lock().unwrap().bound, [(0x10_0000, 0x3_0000, true)]);
    for wrong in [
        bind(handle, 0x1000, 0x3_0000, 0x10_0000),
        bind(handle, 0, 0x800, 0x10_0000),
        bind(handle, 0, 0x1000, 0),
    ] {
        assert_eq!(client.bind(&wrong), Err(GpuCallError::Invalid));
    }
    client.close::<P>(handle).unwrap();
    client.close::<P>(mapped).unwrap();
    drop((memory, reached));
    assert_eq!(gpu.free_local.lock().left(), left - 0x3_0000);
    client
        .bind(&Bind {
            access: 0,
            ..bind(0, 0, 0x1_0000, 0x11_0000)
        })
        .unwrap();
    assert_eq!(gpu.free_local.lock().left(), left - 0x3_0000);
    client
        .bind(&Bind {
            access: 0,
            ..bind(0, 0, 0x3_0000, 0x10_0000)
        })
        .unwrap();
    assert_eq!(gpu.free_local.lock().left(), left);
}

#[test]
fn a_program_that_ends_leaves_nothing_behind() {
    let (gpu, seen) = test_gpu();
    let client = Client::open(Some(gpu)).unwrap();
    client.create_queue(0, 1).unwrap();
    assert_eq!(seen.lock().unwrap().spaces, 1);
    drop(client);
    assert_eq!(seen.lock().unwrap().spaces, 0);
    assert_eq!(seen.lock().unwrap().closed, [7]);
}

#[test]
fn the_device_without_a_gpu_only_shares() {
    let client = Client::open(None).unwrap();
    assert_eq!(client.create_queue(0, 1), Err(GpuCallError::NoGpu));
    assert_eq!(client.clock(), Err(GpuCallError::NoGpu));
    let timeline = client.create_timeline(4);
    let other = Client::open(None).unwrap();
    let here = other.import(&client.export(timeline).unwrap());
    client.signal::<P>(timeline, 6).unwrap();
    assert_eq!(other.timeline(here).unwrap().value(), 6);
    assert_eq!(other.memory(here).err(), Some(GpuCallError::Invalid));
    assert!(client.close::<P>(timeline).is_ok());
    assert_eq!(client.close::<P>(timeline), Err(GpuCallError::NoHandle));
}

#[test]
fn a_page_for_a_driver_keeps_what_is_written() {
    let mut memory = alloc::vec![0u64; 512];
    let page = Page {
        physical: 0,
        pointer: memory.as_mut_ptr().cast(),
        bytes: 4096,
    };
    page.write(511, u64::MAX);
    page.write32(3, 9);
    assert_eq!((page.read(1), page.read32(1023)), (9 << 32, u32::MAX));
}
