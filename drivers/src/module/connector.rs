//! A module's side of [`ConnectorPort`]: any [`LateOutput`] registered with the kernel as an
//! output it lights when a screen is plugged in (#236).

use super::abi::{self, ConnectorPort, FramePlace, Host, LinkPort, ProbeCalls};
use crate::edid::Timing;
use crate::gpu::late_output::{FrameMemory, LateEngine, LateOutput, LitLink};
use alloc::boxed::Box;

const SINK_ANSWER_MS: u64 = 100;

struct Output {
    host: &'static Host,
    output: Box<dyn LateOutput>,
    timing: Option<Timing>,
}

type Pipe = Box<dyn LateEngine>;

fn waiting(host: &'static Host, milliseconds: u64) -> impl FnMut() -> bool {
    let end = (host.ticks)().saturating_add(milliseconds * host.ticks_per_second / 1000);
    move || (host.ticks)() < end
}

fn pausing(host: &'static Host) -> impl FnMut(u32) {
    move |microseconds| {
        let mut keep_waiting = waiting(host, u64::from(microseconds.div_ceil(1000)));
        while keep_waiting() {
            core::hint::spin_loop();
        }
    }
}

fn output(context: usize) -> &'static mut Output {
    // SAFETY: `context` is what `register` leaked; the kernel's hot-plug thread alone calls with it.
    unsafe { &mut *(context as *mut Output) }
}

fn pipe(pipe: usize) -> &'static mut Pipe {
    // SAFETY: `pipe` is what `light` leaked, not released yet; the display's lock serializes calls.
    unsafe { &mut *(pipe as *mut Pipe) }
}

extern "C" fn sink_present(context: usize) -> bool {
    output(context).output.sink_present()
}

extern "C" fn preferred_size(context: usize, width: *mut u32, height: *mut u32) -> bool {
    let Output {
        host,
        output,
        timing,
    } = output(context);
    *timing = output.preferred_timing(&mut waiting(host, SINK_ANSWER_MS), &mut pausing(host));
    let Some(timing) = timing.filter(|_| !width.is_null() && !height.is_null()) else {
        return false;
    };
    // SAFETY: the kernel passes two writable `u32`s, checked not to be null.
    unsafe {
        width.write(timing.width);
        height.write(timing.height);
    }
    true
}

extern "C" fn frames(context: usize, bytes: u64, places: *mut [FramePlace; 2]) -> u32 {
    match output(context).output.frame_memory(bytes) {
        FrameMemory::Kernel => abi::FRAMES_KERNEL,
        FrameMemory::Own(own) if !places.is_null() => {
            let given = own.map(|frame| FramePlace {
                address: frame.address,
                window: frame.window,
            });
            // SAFETY: the kernel passes a writable pair, checked not to be null.
            unsafe { places.write(given) };
            abi::FRAMES_OWN
        }
        _ => abi::FRAMES_FULL,
    }
}

extern "C" fn light(context: usize, address: u64, stride: u32) -> usize {
    let Output {
        host,
        output,
        timing,
    } = output(context);
    let Some(timing) = timing else {
        return 0;
    };
    let limit = output.light_ms();
    let lit = output.light(
        timing,
        (address, stride),
        &mut waiting(host, limit),
        &mut pausing(host),
    );
    lit.map_or(0, |engine| Box::into_raw(Box::new(engine)) as usize)
}

extern "C" fn flip(at: usize, address: u64) {
    pipe(at).flip(address);
}

extern "C" fn flipped(at: usize) -> bool {
    pipe(at).flipped()
}

extern "C" fn release(at: usize) {
    // SAFETY: the kernel gives back, once, what `light` leaked, and flips it no more.
    drop(unsafe { Box::from_raw(at as *mut Pipe) });
}

extern "C" fn dark(context: usize) {
    let Output { host, output, .. } = output(context);
    output.darken(&mut pausing(host));
}

extern "C" fn keep_link(context: usize) -> bool {
    let Output { host, output, .. } = output(context);
    let limit = output.light_ms();
    output.keep_link(&mut waiting(host, limit), &mut pausing(host))
}

extern "C" fn prefer_smaller(context: usize) -> bool {
    output(context).output.prefer_smaller()
}

struct Link {
    host: &'static Host,
    link: Box<dyn LitLink>,
}

extern "C" fn keep(context: usize) -> bool {
    // SAFETY: `context` is what `look_after` leaked; the hot-plug thread alone calls with it.
    let Link { host, link } = unsafe { &mut *(context as *mut Link) };
    let limit = link.keep_ms();
    link.keep(&mut waiting(host, limit), &mut pausing(host))
}

/// Has the kernel look after `link`, of a screen the module lights itself; false once the
/// machine has booted.
pub fn look_after(host: &'static Host, calls: &ProbeCalls, link: Box<dyn LitLink>) -> bool {
    let context = Box::into_raw(Box::new(Link { host, link })) as usize;
    let registered = (calls.register_link)(calls.context, &LinkPort { context, keep });
    if !registered {
        // SAFETY: the kernel refused the port, so the link leaked above has no other user.
        drop(unsafe { Box::from_raw(context as *mut Link) });
    }
    registered
}

/// Registers `output` with the kernel, its screen called `name`; false once the machine has
/// booted.
pub fn register(
    host: &'static Host,
    calls: &ProbeCalls,
    (name, built_in): (&str, bool),
    output: Box<dyn LateOutput>,
) -> bool {
    let (below_4_gib, stride_alignment) = (output.below_4_gib(), output.stride_alignment());
    let leaked = Box::new(Output {
        host,
        output,
        timing: None,
    });
    let context = Box::into_raw(leaked) as usize;
    let port = ConnectorPort {
        context,
        name: abi::name(name),
        built_in,
        below_4_gib,
        stride_alignment,
        sink_present,
        preferred_size,
        frames,
        light,
        flip,
        flipped,
        release,
        dark,
        keep_link,
        prefer_smaller,
    };
    let registered = (calls.register_connector)(calls.context, &port);
    if !registered {
        // SAFETY: the kernel refused the port, so the output leaked above has no other user.
        drop(unsafe { Box::from_raw(context as *mut Output) });
    }
    registered
}
