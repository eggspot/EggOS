# Drivers and the driver model

How EggOS finds devices and binds drivers to them (M5, D110), how the virtio core works (M8,
D111), device interrupts (D184), the display (D112), input (D113), disks and the host folder
(D130), how users list devices (D184), and how to add a driver.

## The pieces

| Where | What |
|---|---|
| `drivers/` (`eggos-drivers`) | Register-level drivers, architecture-independent, host-tested against fakes: `io` (`RegisterIo`), `dma` (`DmaAddr`, `DmaMemory`), `pci` (configuration space, ECAM, MCFG, BARs, capabilities), `display` (`Mode`, `Rect`, `Damage`), `font` (Egg Mono 8x16, glyph ids, `draw_glyph`: the `eggos-font` crate in `font/`, re-exported, D129), `terminal` (the terminal emulator: cells, scrollback, the ANSI subset, rendering of damaged cells), `input` (the input event codes, `Capabilities`, the US keymap and key repeat, pointer scaling), `virtio` (transports, the split virtqueue, the entropy device, the 2D GPU, the input device, the block device) |
| `hal/src/fdt/nodes.rs` | `Fdt::nodes`: every device-tree node with what a bus needs, allocating nothing |
| `hal/src/lib.rs` | What the firmware gives: `Platform::device_tree`, `acpi_table`, `device_apertures`, the device-tree DMA default, and `make_kernel_mappings_visible` |
| `kernel/src/devices.rs` | The model: descriptors, matching, the device table, probe passes, the `devices` capability |
| `kernel/src/devices/fdt_bus.rs`, `pci_bus.rs` | Discovery: the device-tree platform bus, PCI Express through the MCFG |
| `acpi/` (`eggos-acpi`) | The ACPI Machine Language interpreter: the namespace, loading the DSDT and SSDTs, running methods, operation regions through a host (D537) |
| `kernel/src/devices/acpi_namespace.rs` | The namespace the kernel runs: tables loaded at boot, regions mapped, `_PIC`, `_STA`/`_INI`, absent devices, `_PTS` (D538); ACPI events and the embedded controller (D539) |
| `drivers/src/apple/`, `kernel/src/devices/apple_display.rs` | Apple silicon's coprocessors (mailbox, RTKit, DART, AFK/EPIC) and its display through the DCP (D543 to D547) |
| `drivers/src/embedded_controller.rs` | The ACPI embedded controller's read, write and query commands (D539) |
| `kernel/src/devices/window.rs` | Device windows: device registers mapped into the kernel |
| `kernel/src/devices/interrupts.rs` | Device interrupts: each device line's handler, and `DeviceEvents`, what a driver's thread waits on |
| `hal/src/interrupt.rs`, `hal/src/arch/*/` | `Interrupt::Device`, `DeviceLine`, and routing per architecture: GIC SPIs (aarch64), PLIC sources (riscv64), MSI-X vectors 0x33-0x52 (x86_64) |
| `kernel/src/devices/dma.rs` | DMA regions |
| `kernel/src/devices/virtio.rs` | virtio-mmio and virtio-pci as bus drivers, virtio-rng, virtio-gpu, virtio-input and virtio-blk on top |
| `kernel/src/block.rs` | Disks: the `BlockDevice` drivers install and file systems take |
| `kernel/src/vfs/fat.rs` | The read-only FAT file system the host folder is mounted with |
| `eggfs/` (`eggos-eggfs`), `kernel/src/vfs/eggfs.rs` | EggFS, the journaled file system of the persistent disk (D131, docs/eggfs.md), and its folders in the VFS |
| `kernel/src/display.rs` | The display: the framebuffer a display driver installs, damage, flushes, the first frame |
| `kernel/src/input.rs` | Input: the devices drivers install, polling, keys to the console's line discipline, the input event queue |
| `kernel/src/terminal.rs` | The graphical terminal: the console's session mirrored on the display, the drawing thread |

## Discovery

`devices::discover_and_probe` runs once at boot on the boot CPU, after paging and before any
other CPU starts.

- **aarch64, riscv64.** Every enabled device-tree node with a `compatible` (the root and the
  CPUs aside) becomes a device: its name and `compatible` strings, its `reg` decoded with the
  parent's cells (only where every ancestor's `ranges` is the identity), its first two
  interrupts decoded with their controller's `#interrupt-cells` (`interrupts` through the
  inherited `interrupt-parent`, or `interrupts-extended`), and its DMA coherence
  (`dma-coherent`, `dma-noncoherent`, else the architecture's default: coherent on RISC-V,
  not on Arm).
- **x86_64.** The ACPI `MCFG` gives PCI segment 0's ECAM window, which is mapped in a device
  window (and kept out of the direct map, `Platform::device_apertures`). Every function on the
  buses it covers becomes a device, bridges followed to their secondary buses, with its memory
  BARs sized (decoding off meanwhile) and recorded by BAR number. Firmware's BAR addresses are
  kept; nothing is reassigned.

The table (`DeviceTable`) is on the heap, as large as what was found, in discovery order,
children after their parents. `devices::for_each` is the `devices` capability; the boot log
prints the count and each device a bus found or a driver refused.

## Listing devices (D184)

`/proc/driver/devices` (`devices::devices_text`) has one line per device, its fields separated
by tabs: id, parent's id or `-`, bus (`devicetree`, `pci`, `virtio`), class (`display`,
`input`, `disk`, `network`, `console`, `entropy`, `clock`, `serial`, `interrupt-controller`,
`bus`, `other`), name, description, driver or `-`, state (`bound`, `unbound`, `refused`),
delivery (`interrupts`, `polled`, `-`) and the refusal's reason or `-`. Its front-ends (D22):

- CLI: `device list` (the devices a person recognises that are no other device's parent, and
  every refused one, sorted by kind, then id), `device list -a` (every device), `--json`
  (records with `null` for `-`); docs/coreutils.md.
- MCP: `device_list`, `device list --json` with `all` for `-a`; docs/mcp.md.
- GUI: Settings' About pane (`userland/settings/src/about_pane.rs`, D220,
  docs/ux/devices-v0.3.md): a `Devices` section under the facts, the toolkit's table with the
  columns `Kind`, `Device` and `Driver`, and `Show all <n> devices`; read each time the pane is
  shown. The filter, the order and the words are the shared crate `eggos-device-list`
  (`userland/device-list`), which `device list` uses too, so the two cannot drift.

## Drivers

A driver is a `DriverDescriptor`, a `static` with a name, a probe pass, a match table and a
probe function:

```rust
pub static RNG_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "virtio-rng",
    pass: ProbePass::Device,
    matches: &[Match::VirtioId(virtio::device_type::ENTROPY)],
    probe: probe_rng,
};
```

- **Passes.** Interrupt controllers, then buses, then devices. Each pass offers every unbound
  device, children added by earlier drivers included, to the driver of that pass whose match
  table ranks it best.
- **Ranks.** A `compatible` match ranks by the position of the string in the device's list (its
  most specific string first), so a board-specific driver beats a generic one whatever the
  order of `BUILTIN`. On PCI an exact id ranks 0, an id range 1, a class 2. Equal ranks go to
  the driver listed first.
- **Outcomes.** `Ok` binds the device. `Err(ProbeError::Absent)` says nothing is there (an
  empty virtio-mmio slot) and leaves it unbound, which is no failure.
  `Err(ProbeError::Refused(reason))` records the refusal, which the boot log shows.
- **Registration.** `devices::BUILTIN` lists the drivers the kernel's cargo features build in
  (`virtio`, `virtio-gpu`, `virtio-input`, `virtio-rng`, `virtio-blk`): a driver not enabled
  is not linked and costs nothing (D18). The release kernel enables `virtio-gpu` (D112),
  `virtio-input` (D113) and `virtio-blk` (D130) by default, which bring the virtio core;
  `--no-default-features` leaves every driver out. Test and benchmark kernels (`qemu-test`)
  enable them all.

## What a probe function gets

`Probe`, the context every probe function takes:

- `table()`: the device table, to read the device and add children (a transport adds the
  virtio device it finds, with the parent's DMA coherence and interrupts).
- `map_window(region)`: maps registers into the kernel's device window as device memory and
  returns the virtual address. Windows stay mapped; a region inside pages already mapped
  reuses their window.
- `pci_config()`: PCI configuration space, if discovery found one.
- `deadline(ms)`: a point on the platform clock to poll a device until.
- `route_interrupt(specifier)` and `message_interrupt()`: a device line for a device-tree
  interrupt or an MSI-X message (`Platform::route_device_interrupt`,
  `Platform::message_interrupt`); `devices::virtio::connect_interrupt` uses them for a virtio
  device on either transport.

For DMA, a driver takes a `DmaRegion` (`DmaRegion::allocate(bytes)`): zeroed, physically
contiguous whole frames, reached through the direct map, implementing `DmaMemory`. It goes back
with `free_after_reset`, which wants the `virtio::ResetDone` proof that the device's status read
back 0 after a reset; a region dropped without it is leaked, since the device may still write
it. Only devices with coherent DMA are driven: a probe refuses the others.

## virtio

- **Transports.** `Transport` is the one trait device drivers use. virtio-mmio version 2 (QEMU
  must be told `-global virtio-mmio.force-legacy=false`; a version 1 device is refused with a
  message that says so) and modern virtio-pci (capabilities 1 to 5 read from the capability
  list, the BARs they name mapped, memory decoding and bus mastering turned on; legacy and
  transitional device ids are not matched).
- **Initialization.** Reset (status 0, read back until 0), `ACKNOWLEDGE`, `DRIVER`, features
  (`VIRTIO_F_VERSION_1` required, `ACCESS_PLATFORM` accepted when offered), `FEATURES_OK` read
  back, queues, `DRIVER_OK`; `FAILED` on a refusal.
- **The split virtqueue.** Descriptors, the available ring and the used ring in one DMA region,
  reached only through raw volatile or atomic accesses. A release fence before the available
  index is published, a full fence before the used ring's notification flag is read, an
  acquire load of the used index. The free list costs nothing to build (a never-used counter
  plus freed descriptors). A driver that waits for interrupts asks for them
  (`SplitQueue::enable_used_notifications`) and looks at the used ring once after.
- **virtio-rng.** One request queue of 8 entries and a 1 KiB request buffer in one 4 KiB
  region; `devices::virtio::read_random` fills a buffer, sleeping until the device interrupts
  (D220) or polling, until a deadline. At boot, right after probing, `seed_random` hashes 32
  bytes from it into the kernel's generator, credited 8 bits a byte only for a whole read
  that is not all zeros (a short or all-zero read is hashed in uncredited), and
  reseeds it (`random::reseed_from_device`; the boot log says `random: reseeded from
  virtio-rng`).
- **Interrupting drivers** (D220): virtio-input, virtio-blk, the agent channel's console,
  virtio-net (receive queue only: sent frames are taken back at the next send) and virtio-rng
  connect their interrupt at probe and clear the flag below on their queues; one whose
  interrupt cannot be connected stays polled.
- **Polled queues.** Every polled driver sets the available ring's `VIRTQ_AVAIL_F_NO_INTERRUPT`
  (`SplitQueue::disable_used_notifications`, D113), so the device raises no interrupt nobody
  takes (on virtio-mmio its line would otherwise stay asserted until slice 3 enables it).
- **Doorbells.** The kernel's transports run `eggos_hal::memory::doorbell_barrier` before every
  notification (`dmb oshst` on AArch64, `fence w, o` on RISC-V, a compiler fence on x86), so a
  device sees the ring's writes before the doorbell (D112).
- **virtio-gpu** (D112). The control queue (up to 32 entries) and its requests and responses in
  one 4 KiB region, the framebuffer in another (4 MiB at 1280x800). At probe: the display's
  mode from `GET_DISPLAY_INFO` (1024x768 when the device reports none, or when the mode's
  buffer cannot be had), `RESOURCE_CREATE_2D` in `B8G8R8X8_UNORM`, `RESOURCE_ATTACH_BACKING`,
  `SET_SCANOUT`; then the driver is the kernel's display. Every command is fenced, and a flush
  sends each damaged rectangle's `TRANSFER_TO_HOST_2D`, waits for their answers, then sends
  their `RESOURCE_FLUSH`: the spec promises neither order nor completion of unfenced commands.
  The cursor queue (D186): queue 1, up to 4 entries, in the same 4 KiB region; at probe a
  64x64 `B8G8R8A8_UNORM` resource (id 2) whose backing is 16 KiB of its own, which draws the
  desktop's pointer. A new shape is written into it, transferred and shown by
  `UPDATE_CURSOR` with its hotspot; a move is one `MOVE_CURSOR`, and redraws nothing; hiding is
  an `UPDATE_CURSOR` with no resource. One cursor command is in flight at a time, one
  device-readable descriptor, and the driver waits for the device to give it back (QEMU writes
  no answer). A device without the queue, or without memory for the image, keeps the pointer
  drawn in software.

- **GPUs that work for programs** (#240). `/dev/gpu/<number>` is one device for each GPU, and
  `/dev/gpu/none` shares memory and timelines without one. The calls are the same for every GPU
  (the `eggos-gpu-abi` crate): memory, mappings at GPU addresses the program chooses, queues,
  timelines to wait for, and files to share them with other programs. Every opener has an address
  space of its own on the GPU. A submission waits in the kernel until its timelines are there, so
  the GPU never waits for a program; a queue whose work takes more than ten seconds is given up,
  the GPU is started again, and everybody else goes on. Each GPU's driver implements
  `RenderDriver` in `drivers/src/gpu/render/`.
- **AMD's GPUs** (#240), from Vega to RDNA 4, in `drivers/src/gpu/render/amd/` and
  `kernel/src/devices/amd_render.rs`. At probe the discovery table says which blocks the card has;
  48 MB of video memory after the screens' become the driver's. Once the files of the GPU's firmware
  are in `/usr/lib/firmware/amdgpu/`, a thread has the security processor load them, tells the power
  processor of the board, sets up the memory hubs and starts six rings: one for drawing, four for
  compute (one of them goes before the others) and one for the copy engine. Queues share the rings,
  and address spaces take turns at the 15 that the hubs know. A shader that doesn't end is stopped by
  itself; only when that fails the engine is reset. `/proc/driver/display` says how far a card came.
  The other half is in the programs, in `gpu/src/amd/`: it turns commands into packets, says how
  images lie in memory and writes descriptors. Tables, code and constants of a program lie in one
  range of 4 GB, so that a shader needs only half an address for each.
- **Intel's GPUs** (#240), from Skylake to Panther Lake and the Arc cards, in
  `drivers/src/gpu/render/intel/` and `kernel/src/devices/intel_render.rs`. They need no firmware
  file: the driver resets the GPU, sets what each chip needs set differently, and gives the engines
  for drawing, copies and, since Alchemist, compute shaders their lists of contexts itself. Every
  queue is a context with a ring of its own. An engine has two contexts at a time; more urgent work
  goes before what runs, and queues that are equally urgent take turns after 5 ms (within a
  submission since Tiger Lake, between submissions before). After a hang only the engine is reset,
  and what others had begun runs once more. The GPU sleeps whenever nothing is to be done. In
  processors the driver shares the registers, the interrupt and the engines' address table with the
  screens' driver, which leaves it 64 MB of addresses; on cards 96 MB of the GPU's own memory hold
  page tables and contexts. `/proc/driver/display` says whether a GPU works for programs.
  In the program, `gpu/src/intel/` turns commands into one batch for each list. A table holds a word
  for an image or a sampler: where its state is among those the driver keeps, once for each that
  differs, until the memory under it is freed. Colours, depths and stencils lie in the GPU's own
  tiles, not yet compressed. Compute shaders of ours copy and fill memory; the engine itself counts
  indirect draws and works out queries.
- **NVIDIA's GPUs** (#240), from Turing to Ada, in `drivers/src/gpu/render/nvidia/` and
  `kernel/src/devices/nvidia_render.rs`. The firmware that runs on the GPU, GSP-RM 535.113.01 of the
  `display-firmware` component, makes channels and shares the engines among them; the screens' driver
  starts it, and both ask it in turn. The driver keeps the page tables, in the machine's memory, and
  the lists of commands. Each address space is a client of GSP-RM's, and each queue a channel in it:
  one that draws and computes, or one that copies on an engine of its own. A submission writes its
  pieces into the channel's list and rings the channel's bell, without asking the firmware. When the
  firmware stops a channel, or a queue hangs, only that channel is made again. The driver keeps 4 MB
  of the GPU's memory after the screens' and up to a thirty-second of all of it for what is drawn.
  In the program, `gpu/src/nvidia/` turns commands into methods of the channel's engines. A table
  holds a word for an image or a sampler: the number of its header among those the driver keeps, once
  for each that differs, until the memory under it is freed. How the bytes of a tile lie is a matter
  of its pages' kind, so an image in tiles is seen through a second address of the same memory, made
  when it is first needed. Small programs in front of the engine that draws read from memory how many
  draws there are and take the counts of queries from each other; the copy engine moves memory.

- **virtio-input** (D113). One event queue of up to 64 entries and 64 event buffers of 8 bytes
  (type, code, value, little-endian) in one 4 KiB region, every buffer always posted: `poll`
  takes the events the device wrote, oldest first, up to a budget, posts their buffers again and
  notifies once. What the device reports comes from its configuration (`select` 0x11 with an
  event type for the codes it sends, 0x12 with an axis for its range): keyboard keys, buttons,
  relative X and Y, the wheel, absolute X and Y with their ranges. A device that is neither a
  keyboard nor a pointer is refused. The status queue (LEDs) is not set up.
- **virtio-blk** (D130, D220). One request queue of up to 64 entries and, in one 64 KiB region,
  15 request headers of 16 bytes, 15 status bytes and fifteen 4 KiB data slots; a request has
  a number (its header and status byte) and a run of data slots (`block::requests::
  RequestTable`), three descriptors (header, data, status), and up to 15 are in flight at
  once, completing in any order. A transfer over 60 KiB is split into several, and
  `read_many` (`BlockDevice::read_many`) posts several reads together (`block_read_4k_qd8`).
  Every call returns once all of its requests completed, and a flush is posted alone after
  every earlier request completed, with nothing posted until it completes: EggFS's journal
  barriers hold as with one request at a time. Where the device's interrupt is connected the
  caller sleeps until it (`devices::virtio::waiting_for`, `Deadline::sleep_until_raised`, a
  `DeviceEvents` per disk); otherwise it polls. The disk is
  addressed in 512-byte sectors whatever its block size; `VIRTIO_BLK_F_RO` is accepted and a
  read-only disk refuses writes before any request; the capacity comes from the
  configuration. `VIRTIO_BLK_F_FLUSH` is accepted when offered, and `flush` then sends a flush
  request (header and status only) so writes before it reach stable storage (D131); a device
  without it has no volatile cache. The data is copied between the caller and the region once the request is
  answered. A request not answered by its deadline stays posted and the next waits for it.
  The driver installs the disk with `block::install`.

## Device interrupts (D184)

Issue #97's slice 3. The HAL hands out 32 device lines (`DeviceLine`) per machine, each routed
to the boot CPU:

- **aarch64**: a device-tree specifier of the GIC binding (an SPI, its trigger from the flags)
  routed with priority 0xc0, below the timer, wake-ups and the console; the IRQ path sends every
  shared interrupt (id 32 and up) to one out-of-line function that hands UART0's to the console
  and a routed SPI to its line, then ends it.
- **riscv64**: a PLIC source (one cell) enabled with priority 1 in the boot hart's
  supervisor-mode context, which the device tree names; the claim handler hands it to its line
  and completes it after.
- **x86_64**: an MSI-X message: address `0xFEE00000 | boot APIC id << 12`, data the line's
  vector (0x33 to 0x52, fixed, edge), ended at the local APIC after.

The kernel keeps a handler per line (`devices::interrupts::connect`): it quiets the device
(`virtio::mmio::acknowledge_interrupt` reads and acknowledges the slot's interrupt status until
it reads 0, so an edge-triggered line falls before it can rise again; nothing for MSI-X) and
raises the device's `DeviceEvents`, which unparks the one thread waiting on them. Interrupts are
taken only at preemption points, in idle and in user mode (D37), so a handler never finds a lock
held on its own CPU. virtio-pci: MSI-X entry 0 of the function's table (mapped from its BAR,
`pci::msix`) for the configuration and every enabled queue (`PciTransport::route_interrupts_to`),
then MSI-X turned on. virtio-mmio: the slot's first device-tree interrupt.

## Input

`kernel/src/input.rs` (D113) is what keyboards and pointers feed:

- A driver implements `input::InputDevice` (its `Capabilities`, a `poll` with a budget) and
  calls `input::install` (at most `MAX_DEVICES`, 4).
- `input::poll::<P>()` takes every device's events in rounds of at most 16 events, so a round's
  key bytes (8 at most per key) fit 128 bytes, which go to the console's line discipline between
  rounds (`console::receive_from_keyboard`, the UART's path), at most 8 rounds
  (`MAX_POLL_ROUNDS`, so a device that never runs dry cannot keep the thread awake), and sends
  the held key's repeat when it is due. It returns when to poll next.
- The release kernel's input thread (`input::start`, started by init's boot only with an input
  device; the boot log says `input: on interrupts` or `input: polled`): when every device was
  installed with `install_interrupting` (its interrupt connected, D184), it sleeps on
  `input::DEVICE_EVENTS` until a device interrupts or the held key's next repeat is due, so an
  idle machine never wakes it. Otherwise it polls: 8 ms while a key or button is held or for
  1 s after the last event, 32 ms otherwise, never later than the next repeat, an idle device
  costing one load of its used ring's index. The desktop's clock then ticks from its own thread
  (`terminal::start_clock`), as without input.
- Keys: the US keymap (`eggos_drivers::input::keymap`, the terminal design's table): characters
  with Shift, Caps Lock (letters only), Ctrl (control characters) and Alt (an `ESC` before
  them), Enter, Backspace (`DEL`; Ctrl, `BS`), Tab and Shift+Tab, Esc, the cursor, editing and
  function keys in xterm's form with its modifier parameter. A press of a key already held (a
  host's autorepeat) and value 2 are ignored; the last key pressed that sends bytes repeats
  after 400 ms, then every 40 ms, until released or another key is pressed.
- Pointers: at the end of each report (`SYN_REPORT`), the motion (a tablet's position scaled
  to the display, rounded so QEMU's truncated scaling comes back to its pixel; a mouse's motion
  added and clamped to it), then the buttons (left, right, middle), then the wheel. Without a
  display there is no position, only buttons and the wheel.
- The input event queue (`input::next_event`, `dropped_events`): `Key` (code, pressed,
  modifiers), `PointerMove` (x, y), `Button`, `Wheel`, each packed into one word in a lock-free
  ring of 256, one producer (the poller) and any consumers; a full queue drops its oldest event
  and counts it. Events are kept only once a reader called `input::subscribe` (the desktop, item
  14; the input self-test), so no keystroke waits in memory for a reader that does not exist
  (D114). It is made with the first input device and costs nothing without one.
- The graphical terminal (D114): the arrow keys follow its application cursor mode (`CSI ? 1
  h`), Shift with Page Up, Page Down, Home and End and the wheel (3 lines a notch) move its
  scrollback view and send nothing, and any key that sends bytes brings the view back to the
  live screen. A key repeat waits for a poll whose buffer has room for its whole sequence.

## Disks and the host folder

`kernel/src/block.rs` (D130) is where disks go:

- A driver implements `block::BlockDevice` (`sectors`, `is_read_only`, `read`, `write` of
  whole 512-byte sectors and `flush`, polling until a `Deadline`) and calls `block::install`
  (at most `MAX_DISKS`, 4). At boot `block::take_all` hands every disk to the mounting code,
  and a file system owns the one it takes, so nothing else reaches the device; the others go
  back with `install`. With no disk nothing is allocated.
- At boot, before `/tmp` and `/home` get their memory file systems, the kernel reads what
  each disk holds, never relying on their order (D131): EggFS (or a blank writable disk, which
  it formats) is mounted at `/home` and `/Applications` (`vfs::eggfs`), printing `vfs: EggFS
  disk mounted at /home, /Applications and /var (...)`; a FAT volume on the whole disk or its first
  MBR partition read-only at `/media/host` (`vfs::fat::Fat::mount`), printing `vfs: FAT16
  disk "QEMU VVFAT" mounted read-only at /media/host`; anything else is left untouched and
  reported. Both file systems hold their disk under a `SleepLock`, so a thread waiting for a
  transfer sleeps.
- The persistent disk: `cargo xtask run` and the run scripts attach `eggos-<arch>-disk.img`
  (`qemu::disk_args`: `-blockdev driver=file,node-name=eggfs-file,filename=<image>
  -blockdev driver=raw,node-name=eggfs,file=eggfs-file -device <the virtio-blk device>,
  drive=eggfs`).
- The host folder: `cargo xtask run --apps <folder>` and the run scripts' `--apps` attach a
  host folder with QEMU's `vvfat` driver on the virtio block device (`-blockdev
  driver=vvfat,node-name=host,dir=<folder>,read-only=on -device virtio-blk-device,drive=host`
  on the `virt` machines, `virtio-blk-pci,disable-legacy=on` on q35; `qemu::host_folder_args`).
  `vvfat` presents a 504 MiB disk with an MBR and a FAT16 volume with long names; its limits
  are in docs/limitations.md.

## The agent channel

`eggos_drivers::virtio::console` (D136) drives a virtio console device with multiple ports
(virtio 1.2, 5.3, `VIRTIO_CONSOLE_F_MULTIPORT` required), on interrupts (D220): the control
queues (2 and 3) and port 1's receive and transmit queues (4 and 5), four 4 KiB receive
buffers and one 8 KiB transmit buffer in one 32 KiB DMA region allocated only when the device
exists. At probe the driver says it is ready, readies port 1 (refusing any other port the
device adds), waits for its name and opens it; the kernel's `CONSOLE_DRIVER` (feature
`virtio-console`, default) installs a port named `org.eggos.mcp` as the agent channel,
`kernel/src/agent_channel.rs`, which `/dev/agent` (240:1) hands to one privileged opener at a
time. Every queue asks for interrupts, and the device's interrupt raises
`agent_channel::DEVICE_EVENTS`, events that also wake the threads waiting for input
(`DeviceEvents::waking_input_waiters`, D220), so a read or a `poll` sleeps until the device
interrupts. Where its interrupt cannot be routed a wait polls the device (every 4 ms while bytes
moved within the last second, every 32 ms otherwise); `poll` reports `POLLIN` while bytes or
the host's end wait and `POLLOUT` always (D137); a write waits while QEMU holds the transmit buffer
because the host has not read it. QEMU's arguments are
`qemu::agent_channel_args`: `-device virtio-serial-device,id=agent` (`virtio-serial-pci,
disable-legacy=on` on q35) and `-device virtserialport,bus=agent.0,nr=1,chardev=<chardev>,
name=org.eggos.mcp`. On riscv64 `virt`, which has 8 virtio-mmio slots, a boot with the host
folder, the disk and the channel uses all 8.

## The display

`kernel/src/display.rs` (D112) is what the graphical terminal and the desktop draw through:

- `display::draw(|framebuffer| ...)` lends the `Framebuffer` under the display's lock: its
  `mode()`, its `pixels()` (row after row, `mode().width` per row, each `0x00RRGGBB`), `fill`,
  and `damage(rect)` to record what changed.
- `display::flush::<P>()` shows the damage (at most 8 rectangles, overlapping ones merged; a
  ninth merges where the union grows least) and nothing else; nothing reaches the device while
  nothing is damaged. A failed flush keeps the damage for the next.
- At boot the kernel draws the first frame, the boot screen (D186, docs/ux/desktop-v0.3.md
  section 1, docs/ux/desktop-polish-v0.3.md section 3: the egg, `EggOS`, the version and four
  progress segments on `#0E1726`, in three tiers by the display's size; a display below 32x8 is
  all `#0E1726`), and prints `boot: display 1280x800`, or `boot: no display` without one. The
  second segment lights once the input devices were looked for (`boot: input ...`), the third
  as init starts (`boot: init`); the desktop replaces the boot screen in one frame when the
  first program waits to read the console, or 1 s after init started.
  `display::boot_screen_hash()` hashes the boot screen a row at a time for the self-test.
- A display driver implements `display::Scanout` and calls `display::install`. A display that
  draws the pointer itself (the GPU's cursor) answers `draws_pointer`, lends its image
  (`pointer_image`) and shows, moves and hides it; `display::show_pointer` sends a new image
  only when the shape changed.

## The graphical terminal

`kernel/src/terminal.rs` (D114) shows the console's session on the display, with the engine of
`eggos_drivers::terminal` (the design: docs/ux/terminal-v0.3.md):

- `terminal::start::<P>()` makes a terminal over the whole display (an 8 px padding, the grid
  `(w - 16) / 8` by `(h - 16) / 16` cells: 158x49 at 1280x800, 126x47 at 1024x768) and fills
  the screen with `term.bg`, which the drawing thread shows; `TIOCGWINSZ` then reports the grid. The release kernel
  starts it in init's boot, before `/init`, and prints `boot: terminal 158x49`; from the next
  line on the serial console and the terminal receive the same bytes. Without a display
  nothing is made.
- `console::write::<P>(bytes)` is the session's output: what programs write and the input's
  echo. With the terminal shown it writes to the UART and feeds the terminal under the
  terminal's lock, so both see the same bytes in the same order, with the UART's `\n` to
  `\r\n` (the engine's `set_onlcr`); otherwise it is the UART's write after one load. The
  kernel's own messages (`PlatformConsole`, panics) stay on the serial console.
- Feeding only updates cells. The drawing thread (`terminal::start_drawing`) renders the cells
  that changed into the terminal's own buffer under the terminal's lock alone, then composes
  the desktop under the display's and the screen's locks and flushes, at most once every 16 ms
  and at once after an idle frame; a console write waits at most for the terminal's render,
  never for the desktop's repaint (D186). A scroll moves pixels and draws only the new line.
  Replies programs asked for (`CSI 6 n`, `CSI c`) go to the console's input from that thread.
- The cursor blinks 500 ms shown, 500 ms hidden, from the last byte in or out, while the
  terminal is focused and the program has not asked for a steady (`CSI ? 12 l`) or hidden
  (`CSI ? 25 l`) cursor; without focus it is a 1 px outline of its cell (D186). The thread
  that looks at the clock each second also wakes at the blink's next change.
- A display too small for the desktop (below about 658x458) gets the full-screen console
  (docs/ux/desktop-polish-v0.3.md section 2): the terminal on the whole display, its grid
  inside an 8 px padding from 320x240 up, on every pixel below; no bar, chrome, pointer or
  window server (`/dev/window` requests fail); the wheel scrolls the scrollback.

## Adding a driver

1. Write the register-level driver in `drivers/`, generic over `RegisterIo` (or `Transport`
   for a virtio device) and `DmaMemory`, with host tests against `io::fake::FakeRegs`,
   `pci::fake::FakeConfig` or a fake virtio device (`virtio::queue::DeviceSide`). It must not
   assume an architecture or a bus.
2. Add its `DriverDescriptor` and probe function in `kernel/src/devices/`, next to its bus:
   match as specifically as the hardware allows, map registers with `map_window`, refuse
   non-coherent DMA, give memory back only after a reset, and keep the bound driver's state
   behind a lock (boxed at probe time, so nothing of it sits in the kernel image).
3. Give it a cargo feature in `kernel/Cargo.toml` and list it in `devices::BUILTIN` under
   that feature.
4. Add a self-test that the device works on every architecture QEMU offers it on, and the
   QEMU arguments in `xtask` (`ARCHES`). A hot path gets a gated benchmark (D27).
5. Record the decision in the driver's GitHub issue and its closing commit, and the driver in the
   roadmap's support matrix.

## Keyboard layouts and Caps Lock's light (D185)

The input layer (`kernel/src/input.rs`) turns key presses into characters through the chosen
layout (`drivers/src/input/layout.rs`: 14 layouts, four levels per key of the main block: plain,
Shift, the third level and the third level with Shift), then into UTF-8 for the console and a
`character` in each `Key` event for the desktop. A dead key's accent waits for the next key:
it combines into a Latin-1 letter, or types alone after Space or itself, or before a key it
does not combine with (that accent then reaches windows as a `Key` record of code 0);
Backspace takes it back. Right Alt is AltGr (the `ALT_GRAPH` modifier, 32) on layouts with a
third level, and either Alt is Option in the macOS profile. Caps Lock capitalises letters
only, accented ones included. A virtio keyboard that reports `LED_CAPSL` in its `EV_LED` bits
gets its status queue (queue 1, 4 entries) set up, and the driver writes one `EV_LED` event
whenever Caps Lock changes.

## Not yet

The GPU's interrupts (its flush runs under the display's spinning lock, so it cannot sleep), the
I/O APIC for device lines, lines on other CPUs, a line per queue, lines given back when a driver
lets a device go or connecting fails, keyboard layouts beyond D185's 14 and the Num and Scroll
Lock lights, display events (a mode change when QEMU's window is resized, with a QMP check),
virtio-console input as a console, reseeding from virtio-rng after boot, hot-plug, modes whose
buffer is larger than one DMA
region (4 MiB), and a display lock that sleeps instead of spinning, DMA cache
maintenance for non-coherent devices, `ranges` translation in the device tree, PCI on Arm and
RISC-V (a BAR allocator), ACPI devices beyond the `MCFG` (AML, M13), unmapping windows and
unbinding drivers (with cross-CPU TLB shootdown for kernel mappings), and an IOMMU.
