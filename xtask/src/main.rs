//! Developer commands for EggOS, run with `cargo xtask <command>`.
//!
//! Written in Rust (no shell scripts) so the same commands work on macOS, Windows and Linux,
//! locally and in CI. What each command does and the flags our Linux programs are built with:
//! docs/build.md, "Developer commands".

mod android;
mod android_dynamic;
mod android_runtime;
mod autohotkey;
mod bench;
mod ci_artifact;
mod cocoa_app;
mod components;
mod driver_modules;
mod dynamic_linking;
mod elf;
mod ext4;
mod gitiles;
mod gl_libraries;
mod gtk_app;
mod hello_crate;
mod image;
mod initramfs;
mod lint;
mod macos;
mod qemu;
mod qmp;
mod qt_app;
mod release;
mod release_tag;
mod rustc_version;
mod sdl_app;
mod sha256;
mod static_glibc;
mod swift_app;
mod test_layout;
mod udcalc_app;
mod usb_image;
mod win32_app;
mod windows;
mod work_disk;
mod workspace_build;
mod zip;

use std::process::{Command, ExitCode};

const USAGE: &str = "\
usage: cargo xtask <command> [options]

commands:
  ci                     every check CI runs, cheapest first: fmt, lint, clippy (host and
                         kernel targets), docs, host tests, QEMU boot tests and benchmarks
                         on every architecture
  lint [--shrink]        fail on comments the repository rules disallow in tracked .rs, .toml
                         and .yml files, beyond the counts listed in
                         xtask/lint-legacy-files.txt, and on a package whose integration
                         tests are not in its single tests/all program; with --shrink, only
                         lower that list to match the files' current counts
  clippy-targets         clippy -D warnings on the user crates for their Linux targets
                         and the kernel crates for every kernel target, with the user
                         programs built for the test kernels
  docs                   build the workspace's API docs with rustdoc, warnings as errors
  build --arch <arch>    build the kernel image for <arch>
  qemu  --arch <arch>    boot the kernel in QEMU headless and check its self-test verdict,
                         then boot it again to check that writing read-only data faults
                         and the fatal exception is reported
                         (<arch> may be `all`)
  release-tag <sha> [--push]
                         read the merge commit's Release: trailer and print tag=vX.Y.Z when
                         CI should tag and publish it (with --push, create and push the
                         annotated tag); fail when a version bump has no trailer (D242)
  usb-image --arch <arch>
                         build a disk image to write to a USB stick that a PC or an AArch64
                         UEFI machine boots EggOS from (EggOS's UEFI loader and the release
                         kernel on an EFI system partition), and write it to
                         target/image/eggos-<version>-<arch>-usb.img (D241)
  image --arch <arch> [--add <file> [--as <path>]]...
                         build the release image with each file added to its initramfs at
                         /bin/<file's name> or <path>, executable, and write it to
                         target/image/eggos-<arch>.elf (<arch> may be `all`)
  run   --arch <arch> [--nographic] [--apps <folder>] [--disk <image> | --no-disk]
        [--format-disk] [--no-network] [--no-components] [--work <folder>
        [--work-out <folder>] [--room <size>]] [--memory <size>]
        [--add <file> [--as <path>]]...
                         boot the kernel in QEMU interactively, its display in a window
                         with a keyboard and a pointer, and its console on this terminal
                         (quit: Ctrl-A then X); with --nographic, no window; with --apps,
                         the host's folder read-only at /media/host; the disk image
                         target/image/eggos-<arch>-disk.img (or --disk's), made empty and
                         1 GiB sparse if missing, holds /home, /Applications and /var across
                         boots (--no-disk: none, /home in memory); --format-disk empties
                         it first, erasing everything on it; EggOS is on the host's network
                         through QEMU's user networking (--no-network: no network adapter);
                         the component store target/components/eggos-<version>-<arch>-
                         components.img is attached read-only, for component install
                         (--no-components: none); with --work, the folder (without its top-level .git and target) on
                         a work disk at /work, writable, unpacked after QEMU ends into
                         --work-out's new folder (default: <folder>.out beside it), with
                         --room to spare on it (default 1G); --memory gives the machine
                         that much memory (such as 4G; default 128M); with --add, the
                         release image with those files, as `image` builds it
  work pack [--room <size>] <folder> <image>
                         write the folder (without its top-level .git and target) into a
                         new work disk image that EggOS mounts writable at /work, for the run
                         scripts' --work, with --room to spare (default 1G)
  work unpack <image> <folder>
                         write what /work holds on a work disk image into a new folder
  bench --arch <arch> [--update-baseline | --report-only]
                         boot the benchmark kernel in QEMU (deterministic instruction counts)
                         and fail on a regression against benchmarks/baseline.txt; with
                         --update-baseline, record the results there instead; with
                         --report-only (CI's mode for pull requests), report every change
                         and fail only a result more than 2x slower; either way the report
                         is written to target/bench/report.md and report.json
  release                build and boot the release image of every architecture, then write
                         eggos-<version>-<arch>.elf, SHA256SUMS, run-eggos.sh, run-eggos.ps1
                         and RELEASE-NOTES.md to target/release-dist/
  screenshot --arch <arch>
                         boot the release image headless and save its desktop to
                         docs/images/desktop.png
  sample-apps --arch <arch>
                         build our own apps to try installing in EggOS into
                         target/sample-apps/<arch> and print that folder, for the run
                         scripts' --apps: win-paint.exe and win-controls.exe (x86_64 and
                         aarch64), linux-paint, and mac-paint.zip (aarch64 and x86_64,
                         built on a macOS host) (<arch> may be `all`)
  dynamic-linking --arch <arch>
                         build our dynamically linked hello against glibc and musl, add it
                         with their dynamic loaders and C libraries (test data: glibc from
                         this Linux host's cross compilers' packages, musl downloaded from
                         Alpine into target/dynamic-linking) to the release image, boot it
                         and check both run (<arch> may be `all`)
  static-glibc --arch <arch>
                         build our Linux console program statically against glibc (test
                         data: this Linux host's cross compilers' static C library), as a
                         static executable and as a static PIE, add both to the release
                         image, boot it and check both run (<arch> may be `all`)
  android-dynamic --arch <arch>
                         link our Android console program dynamically with the Android NDK,
                         add it with Android's linker64 and the runtime module's libraries
                         (test data: AOSP's prebuilt com.android.runtime APEX, downloaded
                         into target/android-runtime) to the release image, boot it and
                         check it runs (aarch64 and x86_64; <arch> may be `all`)
  rustc-version --arch <arch>
                         download the official Rust toolchain's rustc (test data, into
                         target/rustc-version, checked against its pinned SHA-256), hand
                         it to EggOS on a work disk with the C libraries it needs from this
                         Linux host and check `rustc --version` runs (x86_64 and aarch64)
  hello-crate --arch <arch>
                         download the official toolchain's rustc, cargo and the musl
                         target's standard library (test data, pinned SHA-256s), build and
                         run tests/hello-crate with them here on Linux, then inside EggOS
                         from a work disk, and check both print the same (x86_64 and
                         aarch64)
  workspace-build --arch <arch>
                         build tests/multi-crate with the same toolchain and a job per CPU
                         inside EggOS and inside Linux booted in the same QEMU machine (its
                         kernel from Alpine: test data, pinned SHA-256), check both build
                         and print the same, and report each phase's time against Linux's
                         (and the job summary in CI; x86_64 and aarch64; Linux hosts)
  sdl3 --arch <arch>     build SDL's pinned commit (test data, checked against its pinned
                         SHA-256) as libSDL3.so.0 for Alpine's musl, with its Wayland video
                         driver and no GPU, in an alpine:3.24 Docker container, into
                         target/sdl-app/sdl3-<arch> (x86_64 and aarch64; needs Docker)
  sdl-app --arch <arch>  download Brogue CE and its libraries from Alpine (test data,
                         pinned SHA-256s), pack them with libSDL3.so.0 into brogue.zip, and
                         boot the release image: install it, open it, play and save, and
                         check it closed and saved (x86_64 and aarch64)
  win32-app --arch <arch>
                         download Simon Tatham's Puzzles' Pegs, a classic Win32 app (test
                         data, pinned SHA-256), and boot the release image: install it,
                         open it, play, undo and redo a move, change the board from its
                         menu, open its About box, quit, and compare the frames (x86_64:
                         the app ships no ARM64 build)
  autohotkey --arch <arch>
                         download AutoHotkey v2's release archive (test data, pinned
                         SHA-256) and boot the release image: install it, open our script's
                         window of common controls, GDI+ and COM, drive its list, toolbar,
                         tabs and tree, read its element tree, close it, and compare the
                         frames (x86_64: the app ships no ARM64 build)
  cocoa-app --arch <arch>
                         download CocoaGame, a real Objective-C Mac app (test data, pinned
                         SHA-256), and boot the release image: install it from its .zip,
                         open it, move its player and eat the food, read its element tree,
                         open its About panel, quit with Cmd+Q, and compare the frames
  udcalc-app --arch <arch>
                         download UDCalc 0.2.0, a Mac calculator carrying its Sparkle
                         framework (test data, pinned SHA-256), and boot the release image:
                         install it, open it, type 12+30=, find 42 in its element tree, open
                         its About panel and quit with Cmd+Q
  swift-app --arch <arch>
                         download Minesweeper, a real Swift Mac app (test data, pinned
                         SHA-256), and boot the release image: install it from its .zip,
                         open it, open a cell, start a new game and quit with Cmd+Q
                         (aarch64 and x86_64)
  gtk-app --arch <arch>  download Mousepad, a real GTK 3 app, and its libraries and fonts
                         from Alpine (test data, pinned SHA-256s), pack them into
                         mousepad.zip, and boot the release image: install it with its
                         environment, compile its schemas, open it, type, copy and paste,
                         save and quit, and check the note it saved (x86_64 and aarch64)
  qt-app --arch <arch>   download CorePad, a real Qt 6 app, and its libraries, plugins and
                         fonts from Alpine (test data, pinned SHA-256s), pack them with
                         EggOS's own EGL and GL libraries into corepad.zip, and boot the
                         release image: install it with its environment, open it, type, copy
                         and paste, save as through its file dialog and quit, and check the
                         file it saved (x86_64 and aarch64)
  fuzz mcp [--seconds <n>]
                         hand the MCP server's message handling hostile lines for <n>
                         seconds (default 60) and fail on a panic or a wrong answer
  fuzz wayland [--seconds <n>]
                         hand the Wayland server hostile sessions for <n> seconds (default
                         60) and fail on a panic or anything left open
  macos-programs         build the macOS programs boot test's Mach-O programs with Apple's
                         linker (macOS hosts only) into target/macos-console/programs and
                         print that folder, which EGGOS_MACOS_PROGRAMS can name elsewhere
  windows-programs       build the Windows C runtime boot test's programs with MSVC (Windows
                         hosts with Visual Studio's C++ tools only) into
                         target/windows-crt/programs and print that folder, which
                         EGGOS_WINDOWS_PROGRAMS can name elsewhere
  windows-crt --arch <arch>
                         run only the Windows C runtime boot test (eggpad.exe, built by MSVC
                         here or taken from EGGOS_WINDOWS_PROGRAMS), as `qemu` runs it
                         (<arch> may be `all`)
  run-scripts --arch <arch>
                         build the release image and boot it through the run script the
                         release ships for this host (run-eggos.ps1 on Windows, run-eggos.sh
                         elsewhere): a serial session with a host folder, then an MCP
                         session over the script's piped standard input and output, as
                         `qemu` runs it (<arch> may be `all`)

architectures: aarch64, riscv64, x86_64, loongarch64, ppc64le; mips64el, s390x, sparc64,\nriscv32 and armv7 only by name (D297, D324, D327, D494)";

/// A kernel architecture: its Rust target and how to boot it in QEMU.
#[derive(Debug)]
pub struct Arch {
    pub name: &'static str,
    pub target: &'static str,
    /// Rust's Linux target for the architecture, which our own Linux programs are built for.
    pub user_target: &'static str,
    pub qemu: &'static str,
    pub machine_args: &'static [&'static str],
    /// The display device every boot but the no-display ones adds: a virtio GPU asking for
    /// 1280x800 (D112).
    pub display_args: &'static [&'static str],
    /// The input devices every boot with a display adds: a virtio keyboard, tablet and mouse
    /// (D113).
    pub input_args: &'static [&'static str],
    /// What an offscreen boot (`run-eggos.sh --mcp --no-window`, D144) adds instead of the
    /// display and input devices, so QEMU adds no display device of its own.
    pub offscreen_args: &'static [&'static str],
    /// The virtio block device a host folder is attached as (D130).
    pub disk_device: &'static str,
    /// The virtio console device the agent channel's port sits on (D136).
    pub agent_bus_device: &'static str,
    /// The virtio network device the run scripts and the network boot test attach to QEMU's
    /// user networking (D157).
    pub network_device: &'static str,
}

/// Every architecture brought up so far, cheapest to test first.
pub const ARCHES: &[Arch] = &[
    Arch {
        name: "aarch64",
        target: "aarch64-unknown-none-softfloat",
        user_target: "aarch64-unknown-linux-musl",
        qemu: "qemu-system-aarch64",
        machine_args: &[
            "-machine",
            "virt,gic-version=2",
            "-cpu",
            "cortex-a72",
            "-global",
            "virtio-mmio.force-legacy=false",
            "-device",
            "virtio-rng-device",
        ],
        display_args: &["-device", "virtio-gpu-device,xres=1280,yres=800"],
        input_args: MMIO_INPUT_ARGS,
        offscreen_args: &[],
        disk_device: MMIO_DISK_DEVICE,
        agent_bus_device: "virtio-serial-device",
        network_device: "virtio-net-device",
    },
    Arch {
        name: "riscv64",
        target: "riscv64imac-unknown-none-elf",
        user_target: "riscv64gc-unknown-linux-musl",
        qemu: "qemu-system-riscv64",
        machine_args: &[
            "-machine",
            "virt",
            "-bios",
            "default",
            "-global",
            "virtio-mmio.force-legacy=false",
            "-device",
            "virtio-rng-device",
        ],
        display_args: &["-device", "virtio-gpu-device,xres=1280,yres=800"],
        input_args: MMIO_INPUT_ARGS,
        offscreen_args: &[],
        disk_device: MMIO_DISK_DEVICE,
        agent_bus_device: "virtio-serial-device",
        network_device: "virtio-net-device",
    },
    Arch {
        name: "x86_64",
        target: "x86_64-unknown-none",
        user_target: "x86_64-unknown-linux-musl",
        qemu: "qemu-system-x86_64",
        machine_args: &[
            "-machine",
            "q35",
            "-cpu",
            "qemu64,+rdrand,+rdseed,+ssse3,+sse4.1,+sse4.2,+popcnt",
            "-device",
            "virtio-rng-pci,disable-legacy=on",
        ],
        display_args: &[
            "-vga",
            "none",
            "-device",
            "virtio-gpu-pci,disable-legacy=on,xres=1280,yres=800",
        ],
        input_args: &[
            "-device",
            "virtio-keyboard-pci,disable-legacy=on",
            "-device",
            "virtio-tablet-pci,disable-legacy=on",
            "-device",
            "virtio-mouse-pci,disable-legacy=on",
        ],
        offscreen_args: &["-vga", "none"],
        disk_device: "virtio-blk-pci,disable-legacy=on",
        agent_bus_device: "virtio-serial-pci,disable-legacy=on",
        network_device: "virtio-net-pci,disable-legacy=on",
    },
    Arch {
        name: "loongarch64",
        target: "loongarch64-unknown-none-softfloat",
        user_target: "loongarch64-unknown-linux-musl",
        qemu: "qemu-system-loongarch64",
        machine_args: &[
            "-machine",
            "virt",
            "-cpu",
            "la464",
            "-device",
            "virtio-rng-pci,disable-legacy=on",
        ],
        display_args: &[
            "-device",
            "virtio-gpu-pci,disable-legacy=on,xres=1280,yres=800",
        ],
        input_args: &[
            "-device",
            "virtio-keyboard-pci,disable-legacy=on",
            "-device",
            "virtio-tablet-pci,disable-legacy=on",
            "-device",
            "virtio-mouse-pci,disable-legacy=on",
        ],
        offscreen_args: &[],
        disk_device: "virtio-blk-pci,disable-legacy=on",
        agent_bus_device: "virtio-serial-pci,disable-legacy=on",
        network_device: "virtio-net-pci,disable-legacy=on",
    },
    Arch {
        name: "ppc64le",
        target: "powerpc64le-unknown-linux-gnu",
        user_target: "powerpc64le-unknown-linux-musl",
        qemu: "qemu-system-ppc64",
        machine_args: &[
            "-machine",
            "powernv9",
            "-device",
            "virtio-rng-pci,disable-legacy=on",
        ],
        display_args: &[
            "-device",
            "virtio-gpu-pci,disable-legacy=on,xres=1280,yres=800",
        ],
        input_args: &[
            "-device",
            "virtio-keyboard-pci,disable-legacy=on",
            "-device",
            "virtio-tablet-pci,disable-legacy=on",
            "-device",
            "virtio-mouse-pci,disable-legacy=on",
        ],
        offscreen_args: &[],
        disk_device: "virtio-blk-pci,disable-legacy=on",
        agent_bus_device: "virtio-serial-pci,disable-legacy=on",
        network_device: "virtio-net-pci,disable-legacy=on",
    },
];

/// Architectures built only when `--arch` names them: `all`, CI and the release matrix leave
/// them out until the owner's call at test time (D297). MIPS64's targets and s390x's and RV32's
/// user targets ship no prebuilt `core` and build with a nightly toolchain's `build-std`
/// ([`TIER_3_TARGETS`], D324, D494); SPARC64's are tier 2 (D327), and so are RV32's kernel
/// target and 32-bit Arm's two (D494).
pub const NAMED_ONLY_ARCHES: &[Arch] = &[
    Arch {
        name: "mips64el",
        target: "mips64el-unknown-linux-gnuabi64",
        user_target: "mips64el-unknown-linux-muslabi64",
        qemu: "qemu-system-mips64el",
        machine_args: &[
            "-machine",
            "loongson3-virt",
            "-cpu",
            "Loongson-3A4000",
            "-device",
            "virtio-rng-pci,disable-legacy=on",
        ],
        display_args: &[
            "-device",
            "virtio-gpu-pci,disable-legacy=on,xres=1280,yres=800",
        ],
        input_args: &[
            "-device",
            "virtio-keyboard-pci,disable-legacy=on",
            "-device",
            "virtio-tablet-pci,disable-legacy=on",
            "-device",
            "virtio-mouse-pci,disable-legacy=on",
        ],
        offscreen_args: &[],
        disk_device: "virtio-blk-pci,disable-legacy=on",
        agent_bus_device: "virtio-serial-pci,disable-legacy=on",
        network_device: "virtio-net-pci,disable-legacy=on",
    },
    Arch {
        name: "s390x",
        target: "s390x-unknown-linux-gnu",
        user_target: "s390x-unknown-linux-musl",
        qemu: "qemu-system-s390x",
        machine_args: &[
            "-machine",
            "s390-ccw-virtio",
            "-cpu",
            "max",
            "-device",
            "virtio-rng-ccw",
        ],
        display_args: &["-device", "virtio-gpu-ccw,xres=1280,yres=800"],
        input_args: &[
            "-device",
            "virtio-keyboard-ccw",
            "-device",
            "virtio-tablet-ccw",
            "-device",
            "virtio-mouse-ccw",
        ],
        offscreen_args: &[],
        disk_device: "virtio-blk-ccw",
        agent_bus_device: "virtio-serial-ccw",
        network_device: "virtio-net-ccw",
    },
    Arch {
        name: "sparc64",
        target: "sparcv9-sun-solaris",
        user_target: "sparc64-unknown-linux-gnu",
        qemu: "qemu-system-sparc64",
        machine_args: &["-machine", "sun4u"],
        display_args: &[],
        input_args: &[],
        offscreen_args: &[],
        disk_device: "virtio-blk-pci,disable-legacy=on",
        agent_bus_device: "virtio-serial-pci,disable-legacy=on",
        network_device: "virtio-net-pci,disable-legacy=on",
    },
    Arch {
        name: "riscv32",
        target: "riscv32imac-unknown-none-elf",
        user_target: "riscv32gc-unknown-linux-musl",
        qemu: "qemu-system-riscv32",
        machine_args: &[
            "-machine",
            "virt",
            "-bios",
            "default",
            "-global",
            "virtio-mmio.force-legacy=false",
            "-device",
            "virtio-rng-device",
        ],
        display_args: &["-device", "virtio-gpu-device,xres=1280,yres=800"],
        input_args: MMIO_INPUT_ARGS,
        offscreen_args: &[],
        disk_device: MMIO_DISK_DEVICE,
        agent_bus_device: "virtio-serial-device",
        network_device: "virtio-net-device",
    },
    Arch {
        name: "armv7",
        target: "armv7a-none-eabi",
        user_target: "armv7-unknown-linux-musleabihf",
        qemu: "qemu-system-arm",
        machine_args: &[
            "-machine",
            "virt,highmem=off,gic-version=2",
            "-cpu",
            "cortex-a15",
            "-global",
            "virtio-mmio.force-legacy=false",
            "-device",
            "virtio-rng-device",
        ],
        display_args: &["-device", "virtio-gpu-device,xres=1280,yres=800"],
        input_args: MMIO_INPUT_ARGS,
        offscreen_args: &[],
        disk_device: MMIO_DISK_DEVICE,
        agent_bus_device: "virtio-serial-device",
        network_device: "virtio-net-device",
    },
];

const TIER_3_TARGETS: &[&str] = &[
    "mips64el-unknown-linux-gnuabi64",
    "mips64el-unknown-linux-muslabi64",
    "s390x-unknown-linux-musl",
    "riscv32gc-unknown-linux-musl",
];

fn nightly_build_std(args: &[&str]) -> Option<([&'static str; 2], (&'static str, &'static str))> {
    let nightly = TIER_3_TARGETS.iter().any(|target| args.contains(target));
    nightly.then_some((
        [
            "-Zbuild-std=core,alloc,compiler_builtins",
            "-Zbuild-std-features=compiler-builtins-mem",
        ],
        ("RUSTUP_TOOLCHAIN", "nightly"),
    ))
}

const MMIO_DISK_DEVICE: &str = "virtio-blk-device";

const MMIO_INPUT_ARGS: &[&str] = &[
    "-device",
    "virtio-keyboard-device",
    "-device",
    "virtio-tablet-device",
    "-device",
    "virtio-mouse-device",
];

const KERNEL_CRATES: &[&str] = &[
    "eggos-kernel",
    "eggos-hal",
    "eggos-drivers",
    "eggos-font",
    "eggos-terminal",
    "eggos-calendar",
    "eggos-net",
    "eggos-settings-file",
    "eggos-app-manifest",
    "eggos-wayland",
];

const USER_CRATES: &[&str] = &[
    "eggos-runtime",
    "eggos-net",
    "eggos-crypto",
    "eggos-tls",
    "eggos-png",
    "eggos-translate",
    "eggos-translation-loader",
    "eggos-c-format",
    "eggos-init",
    "eggos-eggsh",
    "eggos-commands",
    "eggos-device-list",
    "eggos-element-tree",
    "eggos-palette",
    "eggos-hello-window",
    "eggos-toolkit",
    "eggos-settings",
    "eggos-builtin-apps",
    "eggos-app",
    "eggos-mcp",
    "eggos-eggway",
    "eggos-soundd",
    "eggos-dbus",
    "eggos-wayland",
    "eggos-files",
    "eggos-terminal",
    "eggos-terminal-window",
    "eggos-selftest",
    "eggos-std-selftest",
    "eggos-linux-static",
    "eggos-linux-sockets",
    "eggos-linux-memory",
    "eggos-linux-mappings",
    "eggos-linux-events",
    "eggos-linux-dynamic",
    "eggos-linux-udp",
    "eggos-linux-tcp",
    "eggos-linux-gui-tests",
    "eggos-build-timer",
    "eggos-windows",
    "eggos-windows-gui",
    "eggos-macos",
    "eggos-android",
];

const USER_CRATES_WITHOUT_ALLOCATOR: &[&str] = &["eggos-coreutils"];

struct UserProgram {
    package: &'static str,
    variable: &'static str,
    rustflags: &'static [&'static str],
}

const USER_PROGRAMS: [UserProgram; 2] = [
    UserProgram {
        package: "eggos-selftest",
        variable: "EGGOS_USERLAND_SELFTEST",
        rustflags: RUNTIME_PROGRAM_RUSTFLAGS,
    },
    UserProgram {
        package: "eggos-std-selftest",
        variable: "EGGOS_USERLAND_STD_SELFTEST",
        rustflags: STD_PROGRAM_RUSTFLAGS,
    },
];

const RUNTIME_PROGRAM_RUSTFLAGS: &[&str] = &[
    "-C",
    "link-self-contained=no",
    "-C",
    "relocation-model=pie",
    "--cfg",
    USER_CFG,
];

/// The `--cfg` every EggOS user build carries (D218): it replaces `.cargo/config.toml`'s target
/// `rustflags`, which `CARGO_ENCODED_RUSTFLAGS` overrides.
pub const USER_CFG: &str = "eggos_user";

const INIT_RUSTFLAGS: &[&str] = &[
    "-C",
    "link-self-contained=no",
    "-C",
    "relocation-model=pie",
    "-C",
    "debuginfo=0",
    "-C",
    "strip=symbols",
    "--cfg",
    USER_CFG,
];

const INIT_PATH: &str = "init";

const SHELL_PATH: &str = "bin/eggsh";

const COREUTILS_PATH: &str = "bin/coreutils";

const DATE_PATH: &str = "bin/date";

const SETTINGS_PATH: &str = "bin/settings";

const APP_PATH: &str = "bin/app";

const COMPONENT_PATH: &str = "bin/component";

const APP_WINDOW_PATH: &str = "usr/libexec/app-window";

const MCP_SERVER_PATH: &str = "usr/libexec/eggmcpd";

const WAYLAND_SERVER_PATH: &str = "usr/libexec/eggway";

const SESSION_BUS_PATH: &str = "usr/libexec/session-bus";

const SOUND_SERVER_PATH: &str = "usr/libexec/soundd";

const SOUND_PATH: &str = "bin/sound";

const VAR_PATH: &str = "var";

const FILES_PATH: &str = "bin/files";

const PICK_PATH: &str = "bin/pick";

const TEXT_EDITOR_PATH: &str = "bin/text-editor";

const TASK_MANAGER_PATH: &str = "bin/task-manager";

const DOWNLOADS_PATH: &str = "bin/downloads";

const EDIT_PATH: &str = "bin/edit";

const DISK_PATH: &str = "bin/disk";

const TERMINAL_PATH: &str = "bin/terminal";

const PROC_PATH: &str = "proc";

const DEV_PATH: &str = "dev";

const SYS_PATH: &str = "sys";

const HELLO_WINDOW_PATH: &str = "usr/libexec/hello-window";

const TMP_PATH: &str = "tmp";

const RUN_PATH: &str = "run";

const HOST_FOLDER_PATH: &str = "media/host";

const HOME_PATH: &str = "home";

const APPLICATIONS_PATH: &str = "Applications";

const WORK_PATH: &str = "work";

const COREUTILS: [&str; 52] = [
    "agent",
    "agentlog",
    "cat",
    "chmod",
    "clip",
    "cp",
    "date",
    "device",
    "df",
    "download",
    "echo",
    "false",
    "fetch",
    "free",
    "getprop",
    "grep",
    "halt",
    "head",
    "help",
    "hwclock",
    "ip",
    "kill",
    "ln",
    "logcat",
    "ls",
    "mkdir",
    "mv",
    "nslookup",
    "ping",
    "power",
    "poweroff",
    "ps",
    "readlink",
    "reboot",
    "rm",
    "screen-reader",
    "screenshot",
    "setprop",
    "sleep",
    "stty",
    "sync",
    "tail",
    "taskset",
    "tee",
    "touch",
    "trash",
    "true",
    "uname",
    "uptime",
    "wc",
    "wifi",
    "wm",
];

const SHELL_TEST_CONFIG: &str = "login-exit=poweroff\n";

const SHELL_TEST_SCRIPT_PATH: &str = "usr/share/eggsh/test-script";

const SHELL_TEST_SCRIPT: &str = "# the shell boot test's script (D107)\n\
    echo EGGSH-TEST script $0 $1 $#\n\
    . /usr/share/eggsh/sourced\n\
    echo EGGSH-TEST sourced $SOURCED\n\
    exit 5\n";

const SHELL_TEST_LANGUAGE_PATH: &str = "usr/share/eggsh/language-test";

const SHELL_TEST_LANGUAGE: &str = "# the shell boot test's language script (D182)\n\
    greet() {\n\
    \tlocal who=\"$1\"\n\
    \techo EGGSH-TEST function \"$who\" $#\n\
    \treturn 3\n\
    }\n\
    greet world two\n\
    echo EGGSH-TEST return $? who=${who:-unset}\n\
    for file in /usr/share/eggsh/*; do\n\
    \tcase ${file##*/} in\n\
    \t\tsourced) echo EGGSH-TEST glob ${file%/*} ;;\n\
    \t\ttest-* | language-*) ;;\n\
    \t\t*) echo EGGSH-TEST glob unexpected $file ;;\n\
    \tesac\n\
    done\n\
    words=$(echo substituted `echo output`)\n\
    echo \"EGGSH-TEST substitution [$words]\"\n\
    set -- a b c\n\
    while [ $# -gt 1 ]; do\n\
    \tshift\n\
    done\n\
    echo EGGSH-TEST while \"$@\"\n\
    if [ -d /usr/share/eggsh ] && ! [ -f /missing ]; then\n\
    \techo EGGSH-TEST if yes\n\
    else\n\
    \techo EGGSH-TEST if no\n\
    fi\n\
    ( cd /usr && echo EGGSH-TEST subshell $PWD )\n\
    [ \"$PWD\" != /usr ] && echo EGGSH-TEST after subshell\n\
    read first rest <<END\n\
    one two three\n\
    END\n\
    echo EGGSH-TEST here-document \"$first\" \"$rest\"\n\
    echo EGGSH-TEST piped | while read line; do echo \"$line loop\"; done\n\
    until true; do :; done\n\
    echo EGGSH-TEST done ${undefined-default}\n";

const SHELL_TEST_SOURCED_PATH: &str = "usr/share/eggsh/sourced";

const SHELL_TEST_SOURCED: &str = "SOURCED=yes\n";

const INIT_TEST_LOGIN_PATH: &str = "usr/libexec/eggos-std-selftest";

const INIT_TEST_LOGIN: &str = "login=/usr/libexec/eggos-std-selftest init-login\n";

const STD_PROGRAM_RUSTFLAGS: &[&str] = &[
    "-C",
    "link-self-contained=yes",
    "-C",
    "target-feature=+crt-static",
    "-C",
    "relocation-model=pie",
    "-C",
    "debuginfo=0",
    "-C",
    "strip=symbols",
    "--cfg",
    USER_CFG,
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("xtask: {message}");
            if message.starts_with("usage") {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let command = args.first().map(String::as_str);
    let arch = || arch_option(&args[1..]);
    match command {
        Some("ci") => ci(),
        Some("clippy-targets") => clippy_targets(),
        Some("docs") => docs(),
        Some("lint") => match &args[1..] {
            [] => lint::run(false),
            [flag] if flag == "--shrink" => lint::run(true),
            _ => Err(USAGE.into()),
        },
        Some("build") => {
            for arch in arch()? {
                build_kernel(arch, None)?;
            }
            Ok(())
        }
        Some("qemu") => {
            for arch in arch()? {
                boot_tests(arch)?;
            }
            Ok(())
        }
        Some("bench") => {
            let (options, update) = without_flag(&args[1..], "--update-baseline");
            let (options, report_only) = without_flag(&options, "--report-only");
            let mode = match (update, report_only) {
                (true, true) => return Err(USAGE.into()),
                (true, false) => bench::Mode::UpdateBaseline,
                (false, true) => bench::Mode::ReportOnly,
                (false, false) => bench::Mode::Gate,
            };
            bench::run(&arch_option(&options)?, mode)
        }
        Some("macos-programs") if args.len() == 1 => {
            let programs = macos::find_or_build_programs(&target_directory())?.ok_or(
                "Apple's linker builds the Mach-O test programs: run this on a macOS host",
            )?;
            println!("{}", programs.directory.display());
            Ok(())
        }
        Some("windows-programs") if args.len() == 1 => {
            let programs = windows::find_or_build_programs(&target_directory())?.ok_or(
                "MSVC builds the Windows C runtime test programs: run this on a Windows host",
            )?;
            println!("{}", programs.directory.display());
            Ok(())
        }
        Some("windows-crt") => {
            for arch in arch()? {
                windows_crt_boot_test(arch)?;
            }
            Ok(())
        }
        Some("run-scripts") => {
            for arch in arch()? {
                let kernel = build_kernel(arch, None)?;
                qemu::run_scripts::check(arch, &kernel)?;
            }
            Ok(())
        }
        Some("release") if args.len() == 1 => release::run(),
        Some("release-tag") => match &args[1..] {
            [sha] => release_tag::run(sha, false),
            [sha, flag] if flag == "--push" => release_tag::run(sha, true),
            _ => Err(USAGE.into()),
        },
        Some("sample-apps") => {
            for arch in arch()? {
                println!("{}", build_sample_apps(arch)?.display());
            }
            Ok(())
        }
        Some("dynamic-linking") => {
            for arch in arch()? {
                dynamic_linking::check(arch)?;
            }
            Ok(())
        }
        Some("static-glibc") => {
            for arch in arch()? {
                static_glibc::check(arch)?;
            }
            Ok(())
        }
        Some("android-dynamic") => {
            for arch in arch()? {
                android_dynamic::check(arch)?;
            }
            Ok(())
        }
        Some("rustc-version") => {
            for arch in arch()? {
                rustc_version::check(arch)?;
            }
            Ok(())
        }
        Some("hello-crate") => {
            for arch in arch()? {
                hello_crate::check(arch)?;
            }
            Ok(())
        }
        Some("workspace-build") => {
            for arch in arch()? {
                workspace_build::check(arch)?;
            }
            Ok(())
        }
        Some("sdl3") => {
            for arch in arch()? {
                println!("{}", sdl_app::build_sdl3(arch)?.display());
            }
            Ok(())
        }
        Some("sdl-app") => {
            for arch in arch()? {
                sdl_app::check(arch)?;
            }
            Ok(())
        }
        Some("win32-app") => {
            for arch in arch()? {
                win32_app::check(arch)?;
            }
            Ok(())
        }
        Some("autohotkey") => {
            for arch in arch()? {
                autohotkey::check(arch)?;
            }
            Ok(())
        }
        Some("cocoa-app") => {
            for arch in arch()? {
                cocoa_app::check(arch)?;
            }
            Ok(())
        }
        Some("swift-app") => {
            for arch in arch()? {
                swift_app::check(arch)?;
            }
            Ok(())
        }
        Some("udcalc-app") => {
            for arch in arch()? {
                udcalc_app::check(arch)?;
            }
            Ok(())
        }
        Some("gtk-app") => {
            for arch in arch()? {
                gtk_app::check(arch)?;
            }
            Ok(())
        }
        Some("qt-app") => {
            for arch in arch()? {
                qt_app::check(arch)?;
            }
            Ok(())
        }
        Some("fuzz") => match &args[1..] {
            [target] if target == "mcp" => fuzz_mcp(60),
            [target, flag, seconds] if target == "mcp" && flag == "--seconds" => {
                fuzz_mcp(seconds.parse().map_err(|_| USAGE.to_owned())?)
            }
            [target] if target == "wayland" => fuzz_wayland(60),
            [target, flag, seconds] if target == "wayland" && flag == "--seconds" => {
                fuzz_wayland(seconds.parse().map_err(|_| USAGE.to_owned())?)
            }
            _ => Err(USAGE.into()),
        },
        Some("screenshot") => {
            let arches = arch_option(&args[1..])?;
            let [arch] = arches.as_slice() else {
                return Err("`screenshot` boots one architecture; pass a single --arch".into());
            };
            release::screenshot(arch)
        }
        Some("usb-image") => {
            for arch in arch_option(&args[1..])? {
                println!("{}", usb_image::build(arch)?.display());
            }
            Ok(())
        }
        Some("image") => {
            let (options, added) = image::added_files(&args[1..])?;
            for arch in arch_option(&options)? {
                let image = image::build(arch, &added)?;
                println!("{}", image.display());
            }
            Ok(())
        }
        Some("run") => {
            let (options, added) = image::added_files(&args[1..])?;
            let (options, nographic) = without_flag(&options, "--nographic");
            let (options, folder) = with_value(&options, "--apps")?;
            let (options, no_disk) = without_flag(&options, "--no-disk");
            let (options, format_disk) = without_flag(&options, "--format-disk");
            let (options, disk) = with_value(&options, "--disk")?;
            let (options, no_network) = without_flag(&options, "--no-network");
            let (options, no_components) = without_flag(&options, "--no-components");
            let (options, work) = with_value(&options, "--work")?;
            let (options, work_out) = with_value(&options, "--work-out")?;
            let (options, room) = with_value(&options, "--room")?;
            let (options, memory) = with_value(&options, "--memory")?;
            let arches = arch_option(&options)?;
            let [arch] = arches.as_slice() else {
                return Err("`run` boots one architecture; pass a single --arch".into());
            };
            let room = room.as_deref().map(room_bytes).transpose()?;
            let work = match (work, work_out, room) {
                (None, Some(_), _) => return Err("`--work-out` needs `--work <folder>`".into()),
                (None, None, Some(_)) => return Err("`--room` needs `--work <folder>`".into()),
                (None, None, None) => None,
                (Some(folder), out, room) => Some(WorkRun::prepare(arch, &folder, out, room)?),
            };
            let mut extra_args = match folder {
                Some(folder) => qemu::host_folder_args(arch, &host_folder(&folder)?),
                None => Vec::new(),
            };
            extra_args.extend(match no_network {
                true => qemu::no_network_args(),
                false => qemu::network_args(arch),
            });
            let kernel = build_release_image(arch, &added)?;
            let disk = match (no_disk, disk, format_disk) {
                (true, Some(_), _) => {
                    return Err("`--disk` and `--no-disk` exclude each other".into());
                }
                (true, None, true) => return Err("`--format-disk` needs a disk".into()),
                (true, None, false) => None,
                (false, disk, _) => Some(disk.map(std::path::PathBuf::from).unwrap_or_else(|| {
                    kernel.with_file_name(format!("eggos-{}-disk.img", arch.name))
                })),
            };
            if let Some(disk) = disk {
                extra_args.extend(prepare_disk_image(arch, &disk, format_disk)?);
            }
            if let Some(work) = &work {
                extra_args.extend(work.pack(arch)?);
            }
            if !no_components {
                let store = components::build_store(arch)?;
                let store =
                    std::path::absolute(&store).map_err(|e| format!("{}: {e}", store.display()))?;
                extra_args.extend(qemu::store_disk_args(arch, &store.to_string_lossy()));
                eprintln!(
                    "xtask: {} is attached read-only: component install installs from it",
                    store.display()
                );
            }
            if let Some(memory) = memory {
                extra_args.extend(qemu::memory_args(&memory)?);
            }
            let ran = qemu::run_interactive(arch, &kernel, !nographic, &extra_args);
            match work {
                Some(work) => {
                    let unpacked = work.unpack();
                    ran.and(unpacked)
                }
                None => ran,
            }
        }
        Some("work") => match &args[1..] {
            [verb, rest @ ..] if verb == "pack" && matches!(rest.len(), 2 | 4) => {
                let (rest, room) = with_value(rest, "--room")?;
                let [folder, image] = rest.as_slice() else {
                    return Err(USAGE.into());
                };
                let room = room
                    .as_deref()
                    .map(room_bytes)
                    .transpose()?
                    .unwrap_or(work_disk::HEADROOM_BYTES);
                let packed = work_disk::pack_with_room(
                    std::path::Path::new(folder),
                    std::path::Path::new(image),
                    room,
                )?;
                eprintln!(
                    "xtask: packed {} files ({} bytes) and {} folders into {} ({} MiB, sparse); \
                     {} left out",
                    packed.files,
                    packed.bytes,
                    packed.folders,
                    image,
                    packed.image_bytes >> 20,
                    packed.skipped
                );
                Ok(())
            }
            [verb, image, folder] if verb == "unpack" => {
                let unpacked =
                    work_disk::unpack(std::path::Path::new(image), std::path::Path::new(folder))?;
                eprintln!(
                    "xtask: unpacked {} files ({} bytes) and {} folders into {folder}",
                    unpacked.files, unpacked.bytes, unpacked.folders
                );
                Ok(())
            }
            _ => Err(USAGE.into()),
        },
        _ => Err(USAGE.into()),
    }
}

/// A size given as a whole number of mebibytes or gibibytes (`512M`, `4G`), in mebibytes:
/// `--memory` and `--room` (D171). `None` for anything else, or 0.
pub fn size_in_mebibytes(size: &str) -> Option<u64> {
    let (digits, factor) = match size.as_bytes().last()? {
        b'M' => (&size[..size.len() - 1], 1),
        b'G' => (&size[..size.len() - 1], 1024),
        _ => return None,
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mebibytes = digits.parse::<u64>().ok()?.checked_mul(factor)?;
    (mebibytes > 0).then_some(mebibytes)
}

fn room_bytes(size: &str) -> Result<u64, String> {
    size_in_mebibytes(size)
        .and_then(|mebibytes| mebibytes.checked_mul(1 << 20))
        .ok_or_else(|| format!("`--room {size}`: give a size such as 512M or 8G"))
}

#[derive(Debug)]
struct WorkRun {
    folder: std::path::PathBuf,
    image: std::path::PathBuf,
    out: std::path::PathBuf,
    room: u64,
}

impl WorkRun {
    fn prepare(
        arch: &Arch,
        folder: &str,
        out: Option<String>,
        room: Option<u64>,
    ) -> Result<Self, String> {
        let folder = std::path::PathBuf::from(host_folder(folder)?);
        let out = match out {
            Some(out) => std::path::PathBuf::from(out),
            None => work_disk::default_output(&folder)?,
        };
        let unusable = out.exists()
            && std::fs::read_dir(&out)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(true);
        if unusable {
            return Err(format!(
                "`{}` is not an empty folder: remove it, or name a new one with --work-out",
                out.display()
            ));
        }
        let image = target_directory()
            .join("image")
            .join(format!("eggos-{}-work.img", arch.name));
        Ok(Self {
            folder,
            image,
            out,
            room: room.unwrap_or(work_disk::HEADROOM_BYTES),
        })
    }

    fn pack(&self, arch: &Arch) -> Result<Vec<String>, String> {
        let packed = work_disk::pack_with_room(&self.folder, &self.image, self.room)?;
        eprintln!(
            "xtask: {} is at /work in EggOS, writable ({} files, {} MiB disk); what EggOS \
             writes there is unpacked into {} when QEMU ends",
            self.folder.display(),
            packed.files,
            packed.image_bytes >> 20,
            self.out.display()
        );
        let image = std::path::absolute(&self.image)
            .map_err(|e| format!("{}: {e}", self.image.display()))?
            .into_os_string()
            .into_string()
            .map_err(|_| format!("`{}` is not valid Unicode", self.image.display()))?;
        Ok(qemu::work_disk_args(arch, &image))
    }

    fn unpack(&self) -> Result<(), String> {
        let unpacked = work_disk::unpack(&self.image, &self.out)?;
        eprintln!(
            "xtask: unpacked /work ({} files, {} bytes) into {}",
            unpacked.files,
            unpacked.bytes,
            self.out.display()
        );
        Ok(())
    }
}

fn without_flag(args: &[String], flag: &str) -> (Vec<String>, bool) {
    let rest: Vec<String> = args.iter().filter(|arg| *arg != flag).cloned().collect();
    let found = rest.len() != args.len();
    (rest, found)
}

fn with_value(args: &[String], option: &str) -> Result<(Vec<String>, Option<String>), String> {
    let mut rest = Vec::new();
    let mut value = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == option {
            let given = args
                .next()
                .ok_or_else(|| format!("`{option}` needs a value"))?;
            value = Some(given.clone());
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((rest, value))
}

fn prepare_disk_image(
    arch: &Arch,
    disk: &std::path::Path,
    format: bool,
) -> Result<Vec<String>, String> {
    if format {
        qemu::reset_disk_image(disk, qemu::DISK_IMAGE_BYTES)?;
        eprintln!(
            "xtask: emptied {}: EggOS formats it at boot",
            disk.display()
        );
    } else if qemu::create_disk_image(disk, qemu::DISK_IMAGE_BYTES)? {
        eprintln!("xtask: created {} (1 GiB, sparse)", disk.display());
    }
    let absolute = std::path::absolute(disk).map_err(|e| format!("{}: {e}", disk.display()))?;
    let absolute = absolute
        .into_os_string()
        .into_string()
        .map_err(|_| format!("`{}` is not valid Unicode", disk.display()))?;
    eprintln!("xtask: {absolute} holds /home, /Applications and /var in EggOS");
    Ok(qemu::disk_args(arch, &absolute))
}

fn host_folder(folder: &str) -> Result<String, String> {
    let path = std::path::Path::new(folder);
    if !path.is_dir() {
        return Err(format!("`{folder}` is not a folder"));
    }
    let absolute = std::path::absolute(path).map_err(|e| format!("{folder}: {e}"))?;
    absolute
        .into_os_string()
        .into_string()
        .map_err(|_| format!("`{folder}` is not valid Unicode"))
}

fn arch_option(args: &[String]) -> Result<Vec<&'static Arch>, String> {
    let [flag, name] = args else {
        return Err(USAGE.into());
    };
    if flag != "--arch" {
        return Err(USAGE.into());
    }
    if name == "all" {
        return Ok(ARCHES.iter().collect());
    }
    ARCHES
        .iter()
        .chain(NAMED_ONLY_ARCHES)
        .find(|a| a.name == name)
        .map(|a| vec![a])
        .ok_or_else(|| format!("unknown architecture `{name}`\n\n{USAGE}"))
}

fn ci() -> Result<(), String> {
    cargo(&["fmt", "--all", "--check"])?;
    lint::run(false)?;
    cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ])?;
    clippy_targets()?;
    docs()?;
    cargo(&["test", "--workspace"])?;
    for arch in ARCHES {
        boot_tests(arch)?;
    }
    bench::run(&ARCHES.iter().collect::<Vec<_>>(), bench::Mode::Gate)
}

fn boot_tests(arch: &Arch) -> Result<(), String> {
    for (feature, expect) in [
        ("qemu-test", qemu::Expect::Pass),
        ("qemu-test-fatal-exception", qemu::Expect::FatalException),
    ] {
        let kernel = build_kernel(arch, Some(feature))?;
        let poison = qemu::bss_poison_args(&kernel)?;
        let poison: Vec<&str> = poison.iter().map(String::as_str).collect();
        qemu::boot_test(
            arch,
            &kernel,
            expect,
            qemu::TEST_CPUS,
            qemu::Display::Attached,
            &poison,
        )?;
    }
    for (login_exit, expect, args) in [
        ("poweroff", qemu::Expect::Init, &[][..]),
        ("restart", qemu::Expect::InitRestart, &["-no-reboot"][..]),
    ] {
        let kernel = build_init_test_kernel(arch, login_exit)?;
        qemu::boot_test(
            arch,
            &kernel,
            expect,
            qemu::TEST_CPUS,
            qemu::Display::Absent,
            args,
        )?;
    }
    let kernel = build_shell_test_kernel(arch)?;
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::Shell,
        qemu::TEST_CPUS,
        qemu::Display::Attached,
        &[],
    )?;
    let kernel = build_linux_programs_test_kernel(arch)?;
    let mut offscreen: Vec<String> = arch
        .offscreen_args
        .iter()
        .map(|arg| arg.to_string())
        .collect();
    offscreen.extend(qemu::command_line_args(qemu::OFFSCREEN_WORD));
    let offscreen: Vec<&str> = offscreen.iter().map(String::as_str).collect();
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::LinuxPrograms,
        qemu::TEST_CPUS,
        qemu::Display::Absent,
        &offscreen,
    )?;
    let (kernel, folder) = build_host_folder_test(arch)?;
    let folder_args = qemu::host_folder_args(arch, &folder);
    let folder_args: Vec<&str> = folder_args.iter().map(String::as_str).collect();
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::HostFolder,
        qemu::TEST_CPUS,
        qemu::Display::Absent,
        &folder_args,
    )?;
    let kernel = build_program_windows_test_kernel(arch)?;
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::ProgramWindows,
        qemu::TEST_CPUS,
        qemu::Display::Attached,
        &[],
    )?;
    let kernel = build_windows_programs_test_kernel(arch)?;
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::WindowsPrograms,
        qemu::TEST_CPUS,
        qemu::Display::Absent,
        &[],
    )?;
    let kernel = build_windows_gui_test_kernel(arch)?;
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::WindowsGui,
        qemu::TEST_CPUS,
        qemu::Display::Attached,
        &[],
    )?;
    windows_crt_boot_test(arch)?;
    let kernel = build_linux_gui_test_kernel(arch)?;
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::LinuxGui,
        qemu::TEST_CPUS,
        qemu::Display::Attached,
        &[],
    )?;
    if let Some(kernel) = build_android_programs_test_kernel(arch)? {
        qemu::boot_test(
            arch,
            &kernel,
            qemu::Expect::AndroidPrograms,
            qemu::TEST_CPUS,
            qemu::Display::Absent,
            &[],
        )?;
    }
    if let Some(kernel) = build_macos_programs_test_kernel(arch)? {
        qemu::boot_test(
            arch,
            &kernel,
            qemu::Expect::MacosPrograms,
            qemu::TEST_CPUS,
            qemu::Display::Absent,
            macos::qemu_cpu_args(arch.name),
        )?;
    }
    let kernel = build_kernel(arch, None)?;
    qemu::persistent::check(arch, &kernel)?;
    qemu::work_disk::check(arch, &kernel)?;
    qemu::disks::check(arch, &kernel)?;
    qemu::settings::check(arch, &kernel)?;
    qemu::shell::check(arch, &kernel)?;
    qemu::real_time::check(arch, &kernel)?;
    qemu::text_editor::check(arch, &kernel)?;
    qemu::terminals::check(arch, &kernel)?;
    qemu::reboot::check(arch, &kernel)?;
    qemu::driver_modules::check(arch, &build_kernel_with_layers(arch)?)?;
    qemu::network::check(arch, &build_network_test_kernel(arch)?)?;
    qemu::agent_network::check(arch, &kernel)?;
    qemu::https::check(arch, &kernel)?;
    qemu::run_scripts::check(arch, &kernel)?;
    let layered = build_kernel_with_layers(arch)?;
    if let Some(folder) = build_macos_gui_folder(arch)? {
        qemu::macos_gui::check(arch, &layered, &folder)?;
    }
    let install_folder = build_install_folder(arch)?;
    qemu::install::check(arch, &kernel, &install_folder)?;
    qemu::components::check(arch, &kernel, &install_folder)?;
    qemu::files::check(arch, &layered, &install_folder)?;
    let linux_gui_program = build_linux_test_program(arch, LINUX_GUI_PACKAGE, "static")?;
    let (program, _) = WIN_CONTROLS;
    let controls_program = build_windows_gui_program(program, windows_target(arch.name))?;
    qemu::mcp::check(
        arch,
        &layered,
        &install_folder,
        std::path::Path::new(&linux_gui_program),
        std::path::Path::new(&controls_program),
    )?;
    let offscreen_asked = qemu::command_line_args(qemu::OFFSCREEN_WORD);
    let offscreen_asked: Vec<&str> = offscreen_asked.iter().map(String::as_str).collect();
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::BootToPrompt,
        qemu::TEST_CPUS,
        qemu::Display::Attached,
        &offscreen_asked,
    )?;
    Ok(())
}

fn clippy_targets() -> Result<(), String> {
    for target in WINDOWS_TARGETS {
        cargo(&[
            "clippy",
            "--target",
            target,
            "-p",
            WINDOWS_CONSOLE_PACKAGE,
            "-p",
            WINDOWS_GUI_PACKAGE,
            "--",
            "-D",
            "warnings",
        ])?;
    }
    for target in ARCHES.iter().filter_map(|arch| android::target(arch.name)) {
        cargo(&[
            "clippy",
            "--target",
            target,
            "-p",
            ANDROID_CONSOLE_PACKAGE,
            "--",
            "-D",
            "warnings",
        ])?;
    }
    for (_, target) in ARCHES.iter().filter_map(|arch| macos::target(arch.name)) {
        cargo(&[
            "clippy",
            "--target",
            target,
            "-p",
            macos::CONSOLE_PACKAGE,
            "--",
            "-D",
            "warnings",
        ])?;
    }
    for arch in ARCHES {
        let mut args = vec!["clippy", "--target", arch.user_target];
        for krate in USER_CRATES {
            args.extend(["-p", krate]);
        }
        args.extend(["--", "-D", "warnings"]);
        cargo(&args)?;
        for krate in USER_CRATES_WITHOUT_ALLOCATOR {
            cargo(&[
                "clippy",
                "--target",
                arch.user_target,
                "-p",
                krate,
                "--",
                "-D",
                "warnings",
            ])?;
        }
        let mut programs = build_user_programs(arch)?;
        programs.push(initramfs_variable(arch, &programs)?);
        let env = program_variables(&programs);
        for features in [
            release_kernel_features(arch),
            &["--features", "eggos-kernel/qemu-test"],
            &["--features", "eggos-kernel/qemu-test-fatal-exception"],
            &["--features", "eggos-kernel/qemu-bench"],
            &["--features", "eggos-kernel/qemu-boot-clock"],
        ] {
            let mut args = vec!["clippy", "--target", arch.target];
            for krate in KERNEL_CRATES {
                args.extend(["-p", krate]);
            }
            args.extend(features);
            args.extend(["--", "-D", "warnings"]);
            cargo_with_env(&args, &env)?;
        }
    }
    Ok(())
}

/// Builds the kernel image for `arch` (release profile) with the kernel feature `feature`, if
/// any, and returns its path. The image embeds the initramfs ([`initramfs::build`]): without a
/// feature, the release kernel's, with init, the shell, the core utilities and, where the
/// Windows and macOS layers run, a symbolic link at each layer's path into the component that
/// installs it (D235); every kernel feature is a test kernel's, which runs the programs [`build_user_programs`] builds first.
pub fn build_kernel(arch: &Arch, feature: Option<&str>) -> Result<std::path::PathBuf, String> {
    let Some(feature) = feature else {
        let initramfs = build_release_initramfs(arch)?;
        return build_release_kernel(arch, &initramfs);
    };
    let args = [
        "build",
        "-p",
        "eggos-kernel",
        "--target",
        arch.target,
        "--features",
        feature,
    ];
    let mut programs = build_user_programs(arch)?;
    programs.push(initramfs_variable(arch, &programs)?);
    let env = program_variables(&programs);
    let built = build_executable(
        &args,
        &env,
        &format!("kernel executable for {}", arch.target),
    )?;
    copy_beside_as_variant(&built, feature)
}

fn build_release_initramfs(arch: &Arch) -> Result<std::path::PathBuf, String> {
    base_initramfs(arch, &[], &format!("initramfs-{}.cpio", arch.user_target))
}

/// Builds the release kernel for `arch` with the Windows and macOS layers in its initramfs where
/// they run, as test kernels have them, for the checks of apps that need a layer but not the
/// component manager (D235).
pub fn build_kernel_with_layers(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let initramfs = release_initramfs(
        arch,
        &[],
        &format!("initramfs-layers-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

/// Builds the release kernel for `arch` with `added` in its initramfs and returns its path.
pub fn build_release_image(
    arch: &Arch,
    added: &[image::AddedFile],
) -> Result<std::path::PathBuf, String> {
    if added.is_empty() {
        return build_kernel(arch, None);
    }
    if let Some(missing) = added
        .iter()
        .find(|file| !std::path::Path::new(&file.host).is_file())
    {
        return Err(format!("`{}` is not a file to add", missing.host));
    }
    let dynamic_runtime = match added
        .iter()
        .any(|file| android::is_dynamic_program(&file.host))
    {
        true => Some(android_runtime::Runtime::fetch(arch.name)?),
        false => None,
    };
    let mut members = image::members(added);
    if added.iter().any(|file| android::is_program(&file.host)) {
        members.extend(
            android::system_members(SHELL_PATH, arch.name)
                .into_iter()
                .filter(|(path, _)| !added.iter().any(|file| file.path == *path)),
        );
    }
    if let Some(runtime) = &dynamic_runtime {
        members.extend(
            runtime
                .members()
                .into_iter()
                .filter(|(path, _)| !added.iter().any(|file| file.path == *path)),
        );
    }
    let initramfs = base_initramfs(
        arch,
        &members,
        &format!("initramfs-image-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

const WINDOWS_LAYER_PACKAGE: &str = "eggos-windows";

const WINDOWS_LAYER_PATH: &str = "usr/lib/eggos/windows";

/// Where the built-in apps' program lives (D396), the `builtin-apps` component's one file.
pub const BUILTIN_APPS_PATH: &str = "usr/libexec/builtin-apps";

/// The package the built-in apps' program is built from.
pub const BUILTIN_APPS_PACKAGE: &str = "eggos-builtin-apps";

const BUILTIN_APPS_LINK: &str = "/usr/libexec/builtin-apps";

const WINDOWS_COMMAND_PATH: &str = "bin/windows";

const WINDOWS_LAYER_ARCHES: [&str; 2] = ["x86_64", "aarch64"];

/// Where the Android layer lives (D470), the `android-apps` component's one file.
pub const ANDROID_LAYER_PATH: &str = "usr/lib/eggos/android";

/// The package the Android layer is built from (D472).
pub const ANDROID_LAYER_PACKAGE: &str = "eggos-android";

/// The architectures the Android layer compiles apps for so far (D472).
pub const ANDROID_LAYER_ARCHES: [&str; 1] = ["x86_64"];

const WINDOWS_X64_TARGET: &str = "x86_64-pc-windows-msvc";

const WINDOWS_ARM64_TARGET: &str = "aarch64-pc-windows-msvc";

const WINDOWS_TARGETS: [&str; 2] = [WINDOWS_X64_TARGET, WINDOWS_ARM64_TARGET];

fn windows_target(arch: &str) -> &'static str {
    match arch {
        "aarch64" => WINDOWS_ARM64_TARGET,
        _ => WINDOWS_X64_TARGET,
    }
}

fn other_cpu_windows_target(arch: &str) -> &'static str {
    match arch {
        "x86_64" => WINDOWS_ARM64_TARGET,
        _ => WINDOWS_X64_TARGET,
    }
}

const WINDOWS_CONSOLE_PACKAGE: &str = "eggos-windows-console";

const WINDOWS_CONSOLE_PROGRAMS: [(&str, &str); 3] = [
    ("windows-console", "bin/windows-console.exe"),
    ("windows-unsupported", "bin/windows-unsupported.exe"),
    ("windows-tools", "bin/windows-tools.exe"),
];

const WINDOWS_OTHER_CPU_PROGRAM: (&str, &str) = ("windows-console", "bin/other-cpu.exe");

const WINDOWS_TOOLS_TEXT_PATH: &str = "usr/share/windows-tools/über.txt";

const WINDOWS_TOOLS_TEXT: &str = "grüße aus EggOS 🥚\nzweite Zeile\n";

fn build_windows_programs_test_kernel(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let mut added = Vec::new();
    for (program, path) in WINDOWS_CONSOLE_PROGRAMS {
        added.push(image::AddedFile {
            host: build_windows_program(program, windows_target(arch.name))?,
            path: path.to_owned(),
        });
    }
    let (program, path) = WINDOWS_OTHER_CPU_PROGRAM;
    added.push(image::AddedFile {
        host: build_windows_program(program, other_cpu_windows_target(arch.name))?,
        path: path.to_owned(),
    });
    let mut extra = vec![
        (
            "etc/eggos/init.conf",
            initramfs::Content::Text(SHELL_TEST_CONFIG),
        ),
        (
            WINDOWS_TOOLS_TEXT_PATH,
            initramfs::Content::Text(WINDOWS_TOOLS_TEXT),
        ),
    ];
    extra.extend(image::members(&added));
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-windows-programs-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

const WINDOWS_PROGRAM_RUSTFLAGS: &[&str] = &[
    "-C",
    "linker=rust-lld",
    "-C",
    "link-arg=/NODEFAULTLIB",
    "-C",
    "link-arg=/SUBSYSTEM:CONSOLE",
    "-C",
    "link-arg=/ENTRY:mainCRTStartup",
];

const WINDOWS_GUI_PROGRAM_RUSTFLAGS: &[&str] = &[
    "-C",
    "linker=rust-lld",
    "-C",
    "link-arg=/NODEFAULTLIB",
    "-C",
    "link-arg=/SUBSYSTEM:WINDOWS",
    "-C",
    "link-arg=/ENTRY:WinMainCRTStartup",
];

const WINDOWS_GUI_PACKAGE: &str = "eggos-windows-gui-tests";

const WIN_PAINT: (&str, &str) = ("win-paint", "bin/win-paint.exe");

const WIN_CONTROLS: (&str, &str) = ("win-controls", "bin/win-controls.exe");
const WIN_CONTROLS2: (&str, &str) = ("win-controls2", "bin/win-controls2.exe");

struct WindowsProgram<'a> {
    package: &'a str,
    program: &'a str,
    rustflags: &'a [&'a str],
    target_directory: &'a str,
}

fn build_windows_executable(build: WindowsProgram<'_>, target: &str) -> Result<String, String> {
    let rustflags = build.rustflags.join("\x1f");
    let target_dir = target_directory().join(build.target_directory);
    let target_dir = target_dir.to_string_lossy();
    let path = build_executable(
        &[
            "build",
            "-p",
            build.package,
            "--bin",
            build.program,
            "--target",
            target,
        ],
        &[
            ("CARGO_ENCODED_RUSTFLAGS", rustflags.as_str()),
            ("CARGO_TARGET_DIR", &target_dir),
        ],
        &format!("{} executable for {target}", build.program),
    )?;
    Ok(path.to_string_lossy().into_owned())
}

fn build_windows_program(program: &str, target: &str) -> Result<String, String> {
    build_windows_executable(
        WindowsProgram {
            package: WINDOWS_CONSOLE_PACKAGE,
            program,
            rustflags: WINDOWS_PROGRAM_RUSTFLAGS,
            target_directory: "windows-console",
        },
        target,
    )
}

fn build_windows_gui_program(program: &str, target: &str) -> Result<String, String> {
    build_windows_executable(
        WindowsProgram {
            package: WINDOWS_GUI_PACKAGE,
            program,
            rustflags: WINDOWS_GUI_PROGRAM_RUSTFLAGS,
            target_directory: "windows-gui",
        },
        target,
    )
}

fn build_windows_gui_test_kernel(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let mut added = Vec::new();
    for (program, path) in [WIN_PAINT, WIN_CONTROLS, WIN_CONTROLS2] {
        added.push(image::AddedFile {
            host: build_windows_gui_program(program, windows_target(arch.name))?,
            path: path.to_owned(),
        });
    }
    let mut extra = vec![(
        "etc/eggos/init.conf",
        initramfs::Content::Text(SHELL_TEST_CONFIG),
    )];
    extra.extend(image::members(&added));
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-windows-gui-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

const WINDOWS_CRT_PROGRAMS: [(&str, &str); 10] = [
    ("eggpad", "bin/eggpad.exe"),
    ("eggcpp", "bin/eggcpp.exe"),
    ("eggcpp-fh3", "bin/eggcpp-fh3.exe"),
    ("eggcpp2", "bin/eggcpp2.exe"),
    ("eggspawn", "bin/eggspawn.exe"),
    ("eggsync", "bin/eggsync.exe"),
    ("eggnamed", "bin/eggnamed.exe"),
    ("eggcrt2", "bin/eggcrt2.exe"),
    ("eggrust", "bin/eggrust.exe"),
    ("eggmingw", "bin/eggmingw.exe"),
];

fn windows_crt_boot_test(arch: &Arch) -> Result<(), String> {
    let Some(kernel) = build_windows_crt_test_kernel(arch)? else {
        return Ok(());
    };
    qemu::boot_test(
        arch,
        &kernel,
        qemu::Expect::WindowsCrt,
        qemu::TEST_CPUS,
        qemu::Display::Attached,
        &[],
    )
    .map(drop)
}

fn build_windows_crt_test_kernel(arch: &Arch) -> Result<Option<std::path::PathBuf>, String> {
    let Some(target) = windows::msvc_target(arch.name) else {
        return Ok(None);
    };
    if windows::not_built_for_this_run(std::env::var_os(windows::PROGRAMS_VARIABLE).as_deref()) {
        eprintln!(
            "xtask: {}: Windows C runtime boot test skipped: {} is empty, so this CI run built \
             no MSVC programs (pull requests that change code build them)",
            arch.name,
            windows::PROGRAMS_VARIABLE
        );
        return Ok(None);
    }
    let Some(programs) = windows::find_or_build_programs(&target_directory())? else {
        if std::env::var_os("CI").is_some() {
            return Err(format!(
                "{}: the Windows C runtime boot test needs the MSVC test programs in CI: set {}",
                arch.name,
                windows::PROGRAMS_VARIABLE
            ));
        }
        eprintln!(
            "xtask: {}: Windows C runtime boot test skipped: MSVC builds its programs, so it \
             runs on a Windows host or with {} naming a folder of them; CI runs it",
            arch.name,
            windows::PROGRAMS_VARIABLE
        );
        return Ok(None);
    };
    let added: Vec<image::AddedFile> = WINDOWS_CRT_PROGRAMS
        .iter()
        .map(|(program, path)| image::AddedFile {
            host: programs
                .path(program, target)
                .to_string_lossy()
                .into_owned(),
            path: (*path).to_owned(),
        })
        .collect();
    let mut extra = vec![(
        "etc/eggos/init.conf",
        initramfs::Content::Text(SHELL_TEST_CONFIG),
    )];
    extra.extend(image::members(&added));
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-windows-crt-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layers {
    LinkedToComponents,
    Embedded,
}

fn release_initramfs(
    arch: &Arch,
    extra: &[(&str, initramfs::Content)],
    file_name: &str,
) -> Result<std::path::PathBuf, String> {
    initramfs_with(arch, Layers::Embedded, extra, file_name)
}

fn base_initramfs(
    arch: &Arch,
    extra: &[(&str, initramfs::Content)],
    file_name: &str,
) -> Result<std::path::PathBuf, String> {
    initramfs_with(arch, Layers::LinkedToComponents, extra, file_name)
}

fn initramfs_with(
    arch: &Arch,
    layers: Layers,
    extra: &[(&str, initramfs::Content)],
    file_name: &str,
) -> Result<std::path::PathBuf, String> {
    let init = build_init(arch)?;
    let shell = build_shell(arch)?;
    let coreutils = build_runtime_program(arch, "eggos-coreutils")?;
    let settings = build_runtime_program(arch, "eggos-settings")?;
    let mcp_server = build_runtime_program(arch, "eggos-mcp")?;
    let wayland_server = build_runtime_program(arch, "eggos-eggway")?;
    let session_bus = build_runtime_program(arch, "eggos-dbus")?;
    let sound_server = build_runtime_program(arch, "eggos-soundd")?;
    let module_files: Vec<(String, String)> = match layers {
        Layers::Embedded => driver_modules::build(arch)?
            .objects
            .iter()
            .map(|(path, host)| (path.clone(), host.to_string_lossy().to_string()))
            .collect(),
        Layers::LinkedToComponents => Vec::new(),
    };
    let mut embedded = Vec::new();
    if layers == Layers::Embedded {
        embedded.push((
            BUILTIN_APPS_PATH,
            build_runtime_program(arch, BUILTIN_APPS_PACKAGE)?,
        ));
        for (path, package) in foreign_layers(arch.name) {
            embedded.push((path, build_runtime_program(arch, package)?));
        }
    }
    let component_links = match layers {
        Layers::LinkedToComponents => components::base_links(arch.name),
        Layers::Embedded => Vec::new(),
    };
    let links: Vec<String> = COREUTILS.iter().map(|name| format!("bin/{name}")).collect();
    let mut members = vec![
        (INIT_PATH, initramfs::Content::Program(&init)),
        (SHELL_PATH, initramfs::Content::Program(&shell)),
        (COREUTILS_PATH, initramfs::Content::Program(&coreutils)),
        (SETTINGS_PATH, initramfs::Content::Program(&settings)),
        (APP_WINDOW_PATH, initramfs::Content::HardLink(SETTINGS_PATH)),
        (
            FILES_PATH,
            initramfs::Content::SymbolicLink(BUILTIN_APPS_LINK),
        ),
        (PICK_PATH, initramfs::Content::HardLink(SETTINGS_PATH)),
        (
            TEXT_EDITOR_PATH,
            initramfs::Content::SymbolicLink(BUILTIN_APPS_LINK),
        ),
        (
            EDIT_PATH,
            initramfs::Content::SymbolicLink(BUILTIN_APPS_LINK),
        ),
        (DISK_PATH, initramfs::Content::HardLink(SETTINGS_PATH)),
        (TERMINAL_PATH, initramfs::Content::HardLink(SETTINGS_PATH)),
        (
            TASK_MANAGER_PATH,
            initramfs::Content::HardLink(SETTINGS_PATH),
        ),
        (
            DOWNLOADS_PATH,
            initramfs::Content::SymbolicLink(BUILTIN_APPS_LINK),
        ),
        (APP_PATH, initramfs::Content::HardLink(SETTINGS_PATH)),
        (COMPONENT_PATH, initramfs::Content::HardLink(SETTINGS_PATH)),
        (MCP_SERVER_PATH, initramfs::Content::Program(&mcp_server)),
        (
            WAYLAND_SERVER_PATH,
            initramfs::Content::Program(&wayland_server),
        ),
        (SESSION_BUS_PATH, initramfs::Content::Program(&session_bus)),
        (
            SOUND_SERVER_PATH,
            initramfs::Content::Program(&sound_server),
        ),
        (SOUND_PATH, initramfs::Content::HardLink(SOUND_SERVER_PATH)),
        (DEV_PATH, initramfs::Content::Directory),
        (PROC_PATH, initramfs::Content::Directory),
        (SYS_PATH, initramfs::Content::Directory),
        (TMP_PATH, initramfs::Content::Directory),
        (HOME_PATH, initramfs::Content::Directory),
        (APPLICATIONS_PATH, initramfs::Content::Directory),
        (HOST_FOLDER_PATH, initramfs::Content::Directory),
        (WORK_PATH, initramfs::Content::Directory),
        (VAR_PATH, initramfs::Content::Directory),
        (RUN_PATH, initramfs::Content::Directory),
    ];
    members.extend(
        links
            .iter()
            .map(|link| (link.as_str(), initramfs::Content::HardLink(COREUTILS_PATH))),
    );
    members.extend(
        embedded
            .iter()
            .map(|(path, host)| (*path, initramfs::Content::Program(host.as_str()))),
    );
    members.extend(component_links.iter().map(|(path, target)| {
        (
            path.as_str(),
            initramfs::Content::SymbolicLink(target.as_str()),
        )
    }));
    if let Some(command) = windows_command(&embedded, &component_links) {
        members.push((WINDOWS_COMMAND_PATH, command));
    }
    members.push((IWX_NOTICE_PATH, initramfs::Content::Text(IWX_NOTICE)));
    members.extend(
        module_files
            .iter()
            .map(|(path, host)| (path.as_str(), initramfs::Content::Program(host.as_str()))),
    );
    members.extend_from_slice(extra);
    initramfs::build(&members, file_name)
}

const IWX_NOTICE_PATH: &str = "usr/share/licenses/eggos/iwx-NOTICE.md";
const IWX_NOTICE: &str = include_str!("../../drivers/src/wifi/iwx/NOTICE.md");

fn windows_command<'a>(
    embedded: &[(&str, String)],
    component_links: &'a [(String, String)],
) -> Option<initramfs::Content<'a>> {
    if embedded.iter().any(|(path, _)| *path == WINDOWS_LAYER_PATH) {
        return Some(initramfs::Content::HardLink(WINDOWS_LAYER_PATH));
    }
    component_links
        .iter()
        .find(|(path, _)| *path == WINDOWS_LAYER_PATH)
        .map(|(_, target)| initramfs::Content::SymbolicLink(target.as_str()))
}

fn foreign_layers(arch: &str) -> Vec<(&'static str, &'static str)> {
    let windows = WINDOWS_LAYER_ARCHES
        .contains(&arch)
        .then_some((WINDOWS_LAYER_PATH, WINDOWS_LAYER_PACKAGE));
    let macos = macos::layer_runs_on(arch).then_some((macos::LAYER_PATH, macos::LAYER_PACKAGE));
    windows.into_iter().chain(macos).collect()
}

fn fuzz_mcp(seconds: u64) -> Result<(), String> {
    use eggos_mcp::fuzz::{Generator, StandIn, Workspace, run};
    use eggos_mcp::server::Server;
    static WORKSPACE: std::sync::Mutex<Workspace> = std::sync::Mutex::new(Workspace::new());
    let mut workspace = WORKSPACE
        .lock()
        .map_err(|_| "the fuzz workspace is poisoned".to_owned())?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let mut system = StandIn::default();
    let mut lines = 0u64;
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |time| time.as_nanos() as u64);
    while std::time::Instant::now() < deadline {
        let mut generator = Generator::new(seed);
        let mut server = match seed % 2 {
            0 => Server::restarted(),
            _ => Server::new(),
        };
        if !seed.is_multiple_of(3) {
            server.set_grants(eggos_mcp::grants::Grants::ALL, Default::default());
        }
        run(
            &mut server,
            &mut system,
            &mut generator,
            &mut workspace,
            10_000,
        )
        .map_err(|(fault, index)| format!("fuzz mcp: seed {seed}, line {index}: {fault:?}"))?;
        lines += 10_000;
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    }
    println!("fuzz mcp: {lines} hostile lines in {seconds} s, every answer valid");
    Ok(())
}

fn fuzz_wayland(seconds: u64) -> Result<(), String> {
    const SESSIONS: usize = 500;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |time| time.as_nanos() as u64);
    let (mut sessions, mut windows) = (0u64, 0usize);
    while std::time::Instant::now() < deadline {
        windows += eggos_eggway::fuzz::run(seed, SESSIONS).map_err(|(fault, index)| {
            format!("fuzz wayland: seed {seed}, session {index}: {fault:?}")
        })?;
        sessions += SESSIONS as u64;
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    }
    println!(
        "fuzz wayland: {sessions} hostile sessions ({windows} windows) in {seconds} s, nothing left open"
    );
    Ok(())
}

fn release_kernel_features(arch: &Arch) -> &'static [&'static str] {
    match arch.name {
        "aarch64" => &["--features", "eggos-kernel/qualcomm-usb"],
        _ => &[],
    }
}

fn build_release_kernel(
    arch: &Arch,
    initramfs: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let variable = initramfs.to_string_lossy();
    let index = driver_modules::build(arch)?
        .index
        .to_string_lossy()
        .to_string();
    let mut args = vec!["build", "-p", "eggos-kernel", "--target", arch.target];
    args.extend(release_kernel_features(arch));
    let built = build_executable(
        &args,
        &[
            ("EGGOS_INITRAMFS", &variable),
            ("EGGOS_MODULE_INDEX", &index),
        ],
        &format!("kernel executable for {}", arch.target),
    )?;
    let initramfs_name = initramfs.file_stem().ok_or_else(|| {
        format!(
            "{}: an initramfs path with no file name",
            initramfs.display()
        )
    })?;
    copy_beside_as_variant(&built, &initramfs_name.to_string_lossy())
}

fn copy_beside_as_variant(
    built: &std::path::Path,
    variant: &str,
) -> Result<std::path::PathBuf, String> {
    let kept = built.with_file_name(kept_kernel_name(variant));
    std::fs::copy(built, &kept).map_err(|e| format!("{}: {e}", kept.display()))?;
    Ok(kept)
}

fn kept_kernel_name(variant: &str) -> String {
    format!("eggos-kernel-{variant}")
}

/// Builds the release kernel for `arch` with the `qemu-boot-clock` feature, which writes the
/// `boot_to_prompt` benchmark line at the shell's first prompt (D116).
pub fn build_boot_clock_kernel(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let initramfs = build_release_initramfs(arch)?;
    let initramfs = initramfs.to_string_lossy();
    build_executable(
        &[
            "build",
            "-p",
            "eggos-kernel",
            "--target",
            arch.target,
            "--features",
            "qemu-boot-clock",
        ],
        &[("EGGOS_INITRAMFS", &initramfs)],
        &format!("boot-clock kernel executable for {}", arch.target),
    )
}

fn build_init_test_kernel(arch: &Arch, login_exit: &str) -> Result<std::path::PathBuf, String> {
    let init = build_init(arch)?;
    let programs = build_user_programs(arch)?;
    let login = programs
        .iter()
        .find(|(variable, _)| *variable == "EGGOS_USERLAND_STD_SELFTEST")
        .map(|(_, path)| path.as_str())
        .ok_or("the std program was not built")?;
    let config = format!("{INIT_TEST_LOGIN}login-exit={login_exit}\n");
    let initramfs = initramfs::build(
        &[
            (INIT_PATH, initramfs::Content::Program(&init)),
            ("etc/eggos/init.conf", initramfs::Content::Text(&config)),
            (INIT_TEST_LOGIN_PATH, initramfs::Content::Program(login)),
        ],
        &format!("initramfs-init-{login_exit}-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

fn build_shell_test_kernel(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let init = build_init(arch)?;
    let shell = build_shell(arch)?;
    let coreutils = build_runtime_program(arch, "eggos-coreutils")?;
    let programs = build_user_programs(arch)?;
    let commands = programs
        .iter()
        .find(|(variable, _)| *variable == "EGGOS_USERLAND_STD_SELFTEST")
        .map(|(_, path)| path.as_str())
        .ok_or("the std program was not built")?;
    let initramfs = initramfs::build(
        &[
            (INIT_PATH, initramfs::Content::Program(&init)),
            (
                "etc/eggos/init.conf",
                initramfs::Content::Text(SHELL_TEST_CONFIG),
            ),
            (SHELL_PATH, initramfs::Content::Program(&shell)),
            (COREUTILS_PATH, initramfs::Content::Program(&coreutils)),
            (DATE_PATH, initramfs::Content::HardLink(COREUTILS_PATH)),
            (INIT_TEST_LOGIN_PATH, initramfs::Content::Program(commands)),
            (
                SHELL_TEST_SCRIPT_PATH,
                initramfs::Content::Text(SHELL_TEST_SCRIPT),
            ),
            (
                SHELL_TEST_SOURCED_PATH,
                initramfs::Content::Text(SHELL_TEST_SOURCED),
            ),
            (
                SHELL_TEST_LANGUAGE_PATH,
                initramfs::Content::Text(SHELL_TEST_LANGUAGE),
            ),
            (TMP_PATH, initramfs::Content::Directory),
            (HOME_PATH, initramfs::Content::Directory),
        ],
        &format!("initramfs-shell-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

const LINUX_STATIC_PACKAGE: &str = "eggos-linux-static";

const LINUX_SOCKETS_PACKAGE: &str = "eggos-linux-sockets";

const LINUX_SOCKETS_PATH: &str = "bin/linux-sockets";

const LINUX_MEMORY_PACKAGE: &str = "eggos-linux-memory";

const LINUX_MEMORY_PATH: &str = "bin/linux-memory";

const LINUX_MAPPINGS_PACKAGE: &str = "eggos-linux-mappings";

const LINUX_MAPPINGS_PATH: &str = "bin/linux-mappings";

const LINUX_EVENTS_PACKAGE: &str = "eggos-linux-events";

const LINUX_EVENTS_PATH: &str = "bin/linux-events";

const LINUX_UDP_PACKAGE: &str = "eggos-linux-udp";

const LINUX_TCP_PACKAGE: &str = "eggos-linux-tcp";

fn build_network_test_kernel(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let added = [
        image::AddedFile {
            host: build_linux_test_program(arch, LINUX_UDP_PACKAGE, "static")?,
            path: qemu::network::PROGRAM_PATH.to_owned(),
        },
        image::AddedFile {
            host: build_linux_test_program(arch, LINUX_TCP_PACKAGE, "static")?,
            path: qemu::network::TCP_PROGRAM_PATH.to_owned(),
        },
    ];
    let mut extra = vec![(
        "etc/eggos/init.conf",
        initramfs::Content::Text(SHELL_TEST_CONFIG),
    )];
    extra.extend(image::members(&added));
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-network-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

const LINUX_GUI_PACKAGE: &str = "eggos-linux-gui-tests";

const LINUX_PAINT_PATH: &str = "bin/linux-paint";

fn build_linux_gui_test_kernel(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let added = [image::AddedFile {
        host: build_linux_test_program(arch, LINUX_GUI_PACKAGE, "static")?,
        path: LINUX_PAINT_PATH.to_owned(),
    }];
    let mut extra = vec![(
        "etc/eggos/init.conf",
        initramfs::Content::Text(SHELL_TEST_CONFIG),
    )];
    extra.extend(image::members(&added));
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-linux-gui-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

const LINUX_STATIC_BUILDS: [(&str, &str); 2] = [
    ("static", "bin/linux-static"),
    ("pie", "bin/linux-static-pie"),
];

fn build_linux_programs_test_kernel(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let mut added = Vec::new();
    for (relocation_model, path) in LINUX_STATIC_BUILDS {
        added.push(image::AddedFile {
            host: build_linux_static(arch, relocation_model)?,
            path: path.to_owned(),
        });
    }
    added.push(image::AddedFile {
        host: build_linux_test_program(arch, LINUX_SOCKETS_PACKAGE, "static")?,
        path: LINUX_SOCKETS_PATH.to_owned(),
    });
    added.push(image::AddedFile {
        host: build_linux_test_program(arch, LINUX_MEMORY_PACKAGE, "static")?,
        path: LINUX_MEMORY_PATH.to_owned(),
    });
    added.push(image::AddedFile {
        host: build_linux_test_program(arch, LINUX_MAPPINGS_PACKAGE, "static")?,
        path: LINUX_MAPPINGS_PATH.to_owned(),
    });
    added.push(image::AddedFile {
        host: build_linux_test_program(arch, LINUX_EVENTS_PACKAGE, "static")?,
        path: LINUX_EVENTS_PATH.to_owned(),
    });
    let mut extra = vec![(
        "etc/eggos/init.conf",
        initramfs::Content::Text(SHELL_TEST_CONFIG),
    )];
    extra.extend(image::members(&added));
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-linux-programs-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

const HOST_FOLDER_TEXT: (&str, &str) = ("readme.txt", "EGGOS-HOST-FOLDER hello from the host\n");

const HOST_FOLDER_PROGRAM: &str = "Programs and Tools/linux-static";

fn build_host_folder_test(arch: &Arch) -> Result<(std::path::PathBuf, String), String> {
    let program = build_linux_static(arch, "static")?;
    let folder = target_directory().join(format!("host-folder-{}", arch.name));
    let write = |relative: &str, bytes: &[u8]| -> Result<(), String> {
        let path = folder.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
    };
    let (name, text) = HOST_FOLDER_TEXT;
    write(name, text.as_bytes())?;
    let program = std::fs::read(&program).map_err(|e| format!("{program}: {e}"))?;
    write(HOST_FOLDER_PROGRAM, &program)?;
    let extra = [(
        "etc/eggos/init.conf",
        initramfs::Content::Text(SHELL_TEST_CONFIG),
    )];
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-host-folder-{}.cpio", arch.user_target),
    )?;
    let kernel = build_release_kernel(arch, &initramfs)?;
    Ok((kernel, host_folder(&folder.to_string_lossy())?))
}

fn build_install_folder(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let folder = target_directory().join(format!("install-folder-{}", arch.name));
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let (program, _) = WIN_PAINT;
    let paint = build_windows_gui_program(program, windows_target(arch.name))?;
    let linux = build_linux_static(arch, "static")?;
    for (host, name) in [
        (&paint, qemu::install::WINDOWS_PROGRAM),
        (&linux, qemu::install::LINUX_PROGRAM),
    ] {
        copy_file(host, &folder.join(name))?;
    }
    let (name, text) = qemu::files::HOST_TEXT_FILE;
    let to = folder.join(name);
    std::fs::write(&to, text).map_err(|e| format!("{}: {e}", to.display()))?;
    Ok(std::path::PathBuf::from(host_folder(
        &folder.to_string_lossy(),
    )?))
}

fn copy_file(host: &str, to: &std::path::Path) -> Result<(), String> {
    std::fs::copy(host, to)
        .map(drop)
        .map_err(|e| format!("{host} to {}: {e}", to.display()))
}

const SAMPLE_APPS_DIRECTORY: &str = "sample-apps";

const SAMPLE_LINUX_APP: &str = "linux-paint";

fn build_sample_apps(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let folder = target_directory()
        .join(SAMPLE_APPS_DIRECTORY)
        .join(arch.name);
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    if WINDOWS_LAYER_ARCHES.contains(&arch.name) {
        for (program, _) in [WIN_PAINT, WIN_CONTROLS] {
            let host = build_windows_gui_program(program, windows_target(arch.name))?;
            copy_file(&host, &folder.join(format!("{program}.exe")))?;
        }
    }
    let linux = build_linux_test_program(arch, LINUX_GUI_PACKAGE, "static")?;
    copy_file(&linux, &folder.join(SAMPLE_LINUX_APP))?;
    if let Some((cpu, _)) = macos::target(arch.name) {
        match macos::find_or_build_programs(&target_directory())? {
            Some(programs) => write_mac_paint(&programs, cpu, &folder)?,
            None => eprintln!(
                "xtask: {}: no {}.zip: Apple's linker builds it, so build the sample apps on a \
                 macOS host, or name a folder of the Mach-O programs with {}",
                arch.name,
                macos::GUI_APP,
                macos::PROGRAMS_VARIABLE
            ),
        }
    }
    Ok(folder)
}

fn write_mac_paint(
    programs: &macos::Programs,
    cpu: &str,
    folder: &std::path::Path,
) -> Result<(), String> {
    let app = macos::objc_program(macos::GUI_APP)
        .ok_or_else(|| format!("{} is not an Objective-C test program", macos::GUI_APP))?;
    let program = programs.path(macos::GUI_APP, cpu);
    let bundle = macos::assemble_app(
        folder,
        macos::GUI_APP,
        &macos::source_folder(&app).join(macos::INFO_PLIST),
        &program,
    )?;
    macos::add_test_icon(&bundle)?;
    macos::archive_app(&bundle)?;
    Ok(())
}

fn write_mac_nib(
    programs: &macos::Programs,
    cpu: &str,
    folder: &std::path::Path,
) -> Result<(), String> {
    let app = macos::objc_program(macos::NIB_APP)
        .ok_or_else(|| format!("{} is not an Objective-C test program", macos::NIB_APP))?;
    let bundle = macos::assemble_app(
        folder,
        macos::NIB_APP,
        &macos::source_folder(&app).join(macos::INFO_PLIST),
        &programs.path(macos::NIB_APP, cpu),
    )?;
    macos::add_test_icon(&bundle)?;
    macos::add_resource(&bundle, macos::MAIN_NIB, &programs.nib(macos::NIB_APP))?;
    macos::archive_app(&bundle)?;
    Ok(())
}

fn write_mac_views(
    programs: &macos::Programs,
    cpu: &str,
    folder: &std::path::Path,
) -> Result<(), String> {
    let app = macos::objc_program(macos::VIEWS_APP)
        .ok_or_else(|| format!("{} is not an Objective-C test program", macos::VIEWS_APP))?;
    let bundle = macos::assemble_app(
        folder,
        macos::VIEWS_APP,
        &macos::source_folder(&app).join(macos::INFO_PLIST),
        &programs.path(macos::VIEWS_APP, cpu),
    )?;
    macos::add_test_icon(&bundle)?;
    macos::add_egg_image(&bundle)?;
    macos::archive_app(&bundle)?;
    Ok(())
}

fn build_program_windows_test_kernel(arch: &Arch) -> Result<std::path::PathBuf, String> {
    let hello_window = build_runtime_program(arch, "eggos-hello-window")?;
    let extra = [
        (
            "etc/eggos/init.conf",
            initramfs::Content::Text(SHELL_TEST_CONFIG),
        ),
        (
            HELLO_WINDOW_PATH,
            initramfs::Content::Program(&hello_window),
        ),
    ];
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-program-windows-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs)
}

fn build_linux_static(arch: &Arch, relocation_model: &str) -> Result<String, String> {
    build_linux_test_program(arch, LINUX_STATIC_PACKAGE, relocation_model)
}

fn build_linux_test_program(
    arch: &Arch,
    package: &str,
    relocation_model: &str,
) -> Result<String, String> {
    let relocation_model = format!("relocation-model={relocation_model}");
    let rustflags = [
        "-C",
        "link-self-contained=yes",
        "-C",
        "target-feature=+crt-static",
        "-C",
        &relocation_model,
        "-C",
        "debuginfo=0",
        "-C",
        "strip=symbols",
        "--cfg",
        USER_CFG,
    ]
    .join("\x1f");
    let target_dir = target_directory().join(format!(
        "linux-static-{}",
        relocation_model.replace('=', "-")
    ));
    let target_dir = target_dir.to_string_lossy();
    let path = build_executable(
        &["build", "-p", package, "--target", arch.user_target],
        &[
            ("CARGO_ENCODED_RUSTFLAGS", rustflags.as_str()),
            ("CARGO_TARGET_DIR", &target_dir),
        ],
        &format!(
            "{package} executable ({relocation_model}) for {}",
            arch.user_target
        ),
    )?;
    Ok(path.to_string_lossy().into_owned())
}

const MACOS_FAT_PROGRAM: &str = "macos-fat";

fn macos_test_programs(arch: &Arch, test: &str) -> Result<Option<macos::Programs>, String> {
    if macos::not_built_for_this_run(std::env::var_os(macos::PROGRAMS_VARIABLE).as_deref()) {
        eprintln!(
            "xtask: {}: {test} skipped: {} is empty, so this CI run built no Mach-O programs \
             (pull requests that change code build them)",
            arch.name,
            macos::PROGRAMS_VARIABLE
        );
        return Ok(None);
    }
    let Some(programs) = macos::find_or_build_programs(&target_directory())? else {
        if std::env::var_os("CI").is_some() {
            return Err(format!(
                "{}: the {test} needs the Mach-O test programs in CI: set {}",
                arch.name,
                macos::PROGRAMS_VARIABLE
            ));
        }
        eprintln!(
            "xtask: {}: {test} skipped: Apple's linker builds its programs, so it runs on a \
             macOS host or with {} naming a folder of them; CI runs it",
            arch.name,
            macos::PROGRAMS_VARIABLE
        );
        return Ok(None);
    };
    Ok(Some(programs))
}

fn build_macos_gui_folder(arch: &Arch) -> Result<Option<std::path::PathBuf>, String> {
    let Some((cpu, _)) = macos::target(arch.name) else {
        return Ok(None);
    };
    let Some(programs) = macos_test_programs(arch, "macOS GUI boot test")? else {
        return Ok(None);
    };
    let folder = target_directory().join(format!("macos-gui-folder-{}", arch.name));
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    write_mac_paint(&programs, cpu, &folder)?;
    write_mac_nib(&programs, cpu, &folder)?;
    write_mac_views(&programs, cpu, &folder)?;
    Ok(Some(std::path::PathBuf::from(host_folder(
        &folder.to_string_lossy(),
    )?)))
}

fn build_macos_programs_test_kernel(arch: &Arch) -> Result<Option<std::path::PathBuf>, String> {
    let Some(programs) = macos_test_programs(arch, "macOS programs boot test")? else {
        return Ok(None);
    };
    let (own, other) = match arch.name {
        "x86_64" => ("x86_64", "arm64"),
        _ => ("arm64", "x86_64"),
    };
    let read = |program: &str, cpu: &str| {
        let path = programs.path(program, cpu);
        std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let fat = macos::fat(&[
        &read("macos-console", "x86_64")?,
        &read("macos-console", "arm64")?,
    ])?;
    let fat_path = programs.directory.join(MACOS_FAT_PROGRAM);
    std::fs::write(&fat_path, fat).map_err(|e| format!("{}: {e}", fat_path.display()))?;
    let host =
        |program: &str, cpu: &str| programs.path(program, cpu).to_string_lossy().into_owned();
    let added = [
        image::AddedFile {
            host: host("macos-console", own),
            path: "bin/macos-console".to_owned(),
        },
        image::AddedFile {
            host: host("macos-unsupported", own),
            path: "bin/macos-unsupported".to_owned(),
        },
        image::AddedFile {
            host: host("macos-console", other),
            path: "bin/macos-other".to_owned(),
        },
        image::AddedFile {
            host: fat_path.to_string_lossy().into_owned(),
            path: format!("bin/{MACOS_FAT_PROGRAM}"),
        },
        image::AddedFile {
            host: host("macos-tools", own),
            path: "bin/macos-tools".to_owned(),
        },
        image::AddedFile {
            host: host("macos-std", own),
            path: "bin/macos-std".to_owned(),
        },
        image::AddedFile {
            host: host("macos-objc", own),
            path: "bin/macos-objc".to_owned(),
        },
        image::AddedFile {
            host: host("macos-swift", own),
            path: "bin/macos-swift".to_owned(),
        },
        image::AddedFile {
            host: host("macos-process", own),
            path: "bin/macos-process".to_owned(),
        },
        image::AddedFile {
            host: host("macos-text", own),
            path: "bin/macos-text".to_owned(),
        },
        image::AddedFile {
            host: host("macos-legacy", own),
            path: "bin/macos-legacy".to_owned(),
        },
        image::AddedFile {
            host: host("macos-cxx", own),
            path: "bin/macos-cxx".to_owned(),
        },
    ];
    let mut extra = vec![(
        "etc/eggos/init.conf",
        initramfs::Content::Text(SHELL_TEST_CONFIG),
    )];
    extra.extend(image::members(&added));
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-macos-programs-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs).map(Some)
}

const ANDROID_CONSOLE_PACKAGE: &str = "eggos-android-console";

const ANDROID_CONSOLE_PATH: &str = "bin/android-console";

fn build_android_programs_test_kernel(arch: &Arch) -> Result<Option<std::path::PathBuf>, String> {
    let Some(target) = android::target(arch.name) else {
        eprintln!(
            "xtask: {}: no Android programs boot test: Rust has no prebuilt Android target \
             for it",
            arch.name
        );
        return Ok(None);
    };
    let Some(ndk) = android::find_ndk() else {
        if std::env::var_os("CI").is_some() {
            return Err(format!(
                "{}: the Android programs boot test needs the Android NDK in CI: set \
                 ANDROID_NDK_HOME or ANDROID_HOME",
                arch.name
            ));
        }
        eprintln!(
            "xtask: {}: Android programs boot test skipped: no Android NDK found (set \
             ANDROID_NDK_HOME, or ANDROID_HOME to an SDK with one in ndk/); CI runs it",
            arch.name
        );
        return Ok(None);
    };
    let program = build_android_console(&ndk, target, android::Linkage::Static)?;
    let added = [image::AddedFile {
        host: program.to_string_lossy().into_owned(),
        path: ANDROID_CONSOLE_PATH.to_owned(),
    }];
    if !android::is_program(&added[0].host) {
        return Err(format!(
            "{}: the NDK linked no `.note.android.ident` note into it",
            added[0].host
        ));
    }
    let mut extra = vec![(
        "etc/eggos/init.conf",
        initramfs::Content::Text(SHELL_TEST_CONFIG),
    )];
    extra.extend(image::members(&added));
    extra.extend(android::system_members(SHELL_PATH, arch.name));
    let initramfs = release_initramfs(
        arch,
        &extra,
        &format!("initramfs-android-programs-{}.cpio", arch.user_target),
    )?;
    build_release_kernel(arch, &initramfs).map(Some)
}

fn build_android_console(
    ndk: &android::Ndk,
    target: &str,
    linkage: android::Linkage,
) -> Result<std::path::PathBuf, String> {
    let target_dir = target_directory().join("android-console");
    let target_dir_text = target_dir.to_string_lossy();
    cargo_with_env(
        &[
            "build",
            "-p",
            ANDROID_CONSOLE_PACKAGE,
            "--target",
            target,
            "--release",
        ],
        &[
            ("CARGO_ENCODED_RUSTFLAGS", ""),
            ("CARGO_TARGET_DIR", &target_dir_text),
        ],
    )?;
    let release = target_dir.join(target).join("release");
    let program = release.join(match linkage {
        android::Linkage::Static => "android-console",
        android::Linkage::Dynamic => "android-console-dynamic",
    });
    android::link(
        ndk,
        target,
        linkage,
        &release.join("libandroid_console.a"),
        &program,
    )?;
    Ok(program)
}

fn build_init(arch: &Arch) -> Result<String, String> {
    build_runtime_program(arch, "eggos-init")
}

fn build_shell(arch: &Arch) -> Result<String, String> {
    build_runtime_program(arch, "eggos-eggsh")
}

fn build_runtime_program(arch: &Arch, package: &str) -> Result<String, String> {
    let rustflags = INIT_RUSTFLAGS.join("\x1f");
    let path = build_executable(
        &["build", "-p", package, "--target", arch.user_target],
        &[("CARGO_ENCODED_RUSTFLAGS", rustflags.as_str())],
        &format!("{package} executable for {}", arch.user_target),
    )?;
    Ok(path.to_string_lossy().into_owned())
}

/// Builds [`USER_PROGRAMS`] for `arch`'s Linux target (release profile) and returns each
/// one's variable and path.
pub fn build_user_programs(arch: &Arch) -> Result<Vec<(&'static str, String)>, String> {
    USER_PROGRAMS
        .iter()
        .map(|program| {
            let rustflags = program.rustflags.join("\x1f");
            let path = build_executable(
                &["build", "-p", program.package, "--target", arch.user_target],
                &[("CARGO_ENCODED_RUSTFLAGS", rustflags.as_str())],
                &format!("{} executable for {}", program.package, arch.user_target),
            )?;
            Ok((program.variable, path.to_string_lossy().into_owned()))
        })
        .collect()
}

const INITRAMFS_PROGRAMS: [(&str, &str); 2] = [
    ("EGGOS_USERLAND_SELFTEST", "eggos-selftest"),
    ("EGGOS_USERLAND_STD_SELFTEST", "eggos-std-selftest"),
];

fn initramfs_variable(
    arch: &Arch,
    programs: &[(&'static str, String)],
) -> Result<(&'static str, String), String> {
    let paths: Vec<(String, &str)> = programs
        .iter()
        .filter_map(|(variable, path)| {
            INITRAMFS_PROGRAMS
                .iter()
                .find(|(program, _)| program == variable)
                .map(|(_, name)| (format!("usr/libexec/{name}"), path.as_str()))
        })
        .collect();
    let members: Vec<(&str, initramfs::Content)> = paths
        .iter()
        .map(|(name, path)| (name.as_str(), initramfs::Content::Program(path)))
        .collect();
    let path = initramfs::build(
        &members,
        &format!("initramfs-test-{}.cpio", arch.user_target),
    )?;
    Ok(("EGGOS_INITRAMFS", path.to_string_lossy().into_owned()))
}

fn program_variables<'a>(programs: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    programs
        .iter()
        .map(|(variable, path)| (*variable, path.as_str()))
        .collect()
}

fn build_executable(
    args: &[&str],
    env: &[(&str, &str)],
    what: &str,
) -> Result<std::path::PathBuf, String> {
    let mut args = args.to_vec();
    let vdso = kernel_vdso(&args)?;
    let mut env = env.to_vec();
    if let Some(vdso) = &vdso {
        env.push(("EGGOS_VDSO", vdso));
    }
    args.extend(["--release", "--message-format=json-render-diagnostics"]);
    let cargo_bin = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let nightly = nightly_build_std(&args);
    eprintln!("xtask: cargo {}", args.join(" "));
    let output = Command::new(&cargo_bin)
        .args(&args)
        .args(nightly.iter().flat_map(|(flags, _)| flags.iter()))
        .envs(env.iter().copied())
        .envs(nightly.iter().map(|(_, toolchain)| *toolchain))
        .current_dir(workspace_root())
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("could not run {cargo_bin}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo {}` failed ({})",
            args.join(" "),
            output.status
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| {
            l.contains(r#""reason":"compiler-artifact""#) && l.contains(r#""kind":["bin"]"#)
        })
        .filter_map(|l| json_string_field(l, "executable"))
        .next_back()
        .map(std::path::PathBuf::from)
        .ok_or_else(|| format!("cargo reported no {what}"))
}

/// The vDSO for a kernel build `args` asks for (D561): built from `userland/vdso` for the
/// architecture's user target as a position-independent shared object, stripped to its loadable
/// part by the linker script, and named to the kernel build by `EGGOS_VDSO`; `None` for other
/// builds and for architectures without one (x86_64, aarch64 and riscv64 have one).
fn kernel_vdso(args: &[&str]) -> Result<Option<String>, String> {
    if !args.windows(2).any(|pair| pair == ["-p", "eggos-kernel"]) {
        return Ok(None);
    }
    let Some(target) = args
        .windows(2)
        .find(|pair| pair[0] == "--target")
        .map(|pair| pair[1])
    else {
        return Ok(None);
    };
    let Some(arch) = ARCHES
        .iter()
        .chain(NAMED_ONLY_ARCHES.iter())
        .find(|arch| arch.target == target)
    else {
        return Ok(None);
    };
    if !matches!(arch.name, "x86_64" | "aarch64" | "riscv64") {
        return Ok(None);
    }
    let script = workspace_root().join("userland/vdso/vdso.ld");
    let output_dir = workspace_root().join("target/vdso").join(arch.name);
    std::fs::create_dir_all(&output_dir).map_err(|e| format!("{}: {e}", output_dir.display()))?;
    let output = output_dir.join("vdso.so");
    let cargo_bin = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let link_script = format!("-Clink-arg=-T{}", script.display());
    let link_output = format!("-Clink-arg=-o{}", output.display());
    let status = Command::new(&cargo_bin)
        .args([
            "rustc",
            "-p",
            "eggos-vdso",
            "--release",
            "--target",
            arch.user_target,
            "--crate-type",
            "cdylib",
            "--",
            "-Cpanic=abort",
            "-Crelocation-model=pic",
            "-Clink-arg=-nostdlib",
            "-Clink-arg=-shared",
            "-Clink-arg=--hash-style=both",
            "-Clink-arg=-znoexecstack",
            &link_script,
            &link_output,
        ])
        .env("RUSTFLAGS", "--cfg eggos_user")
        .current_dir(workspace_root())
        .status()
        .map_err(|e| format!("could not run {cargo_bin}: {e}"))?;
    if !status.success() {
        return Err(format!(
            "building the vDSO for {} failed ({status})",
            arch.name
        ));
    }
    Ok(Some(output.to_string_lossy().into_owned()))
}

fn json_string_field(line: &str, field: &str) -> Option<String> {
    let start = line.find(&format!("\"{field}\":\""))? + field.len() + 4;
    let mut value = String::new();
    let mut chars = line[start..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(value),
            '\\' => match chars.next()? {
                'n' => value.push('\n'),
                't' => value.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    value.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => value.push(other),
            },
            c => value.push(c),
        }
    }
    None
}

/// Cargo's target directory: `CARGO_TARGET_DIR`, or `target/` in the workspace.
pub fn target_directory() -> std::path::PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target"))
}

pub fn workspace_root() -> std::path::PathBuf {
    let xtask_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .parent()
        .expect("xtask lives inside the workspace")
        .to_path_buf()
}

fn docs() -> Result<(), String> {
    cargo_with_env(
        &["doc", "--workspace", "--no-deps"],
        &[("CARGO_ENCODED_RUSTDOCFLAGS", "-D\u{1f}warnings")],
    )
}

fn cargo(args: &[&str]) -> Result<(), String> {
    cargo_with_env(args, &[])
}

pub fn cargo_with_env(args: &[&str], env: &[(&str, &str)]) -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let nightly = nightly_build_std(args);
    eprintln!("xtask: cargo {}", args.join(" "));
    let status = Command::new(&cargo)
        .args(args)
        .args(nightly.iter().flat_map(|(flags, _)| flags.iter()))
        .envs(env.iter().copied())
        .envs(nightly.iter().map(|(_, toolchain)| *toolchain))
        .current_dir(workspace_root())
        .status()
        .map_err(|e| format!("could not run {cargo}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`cargo {}` failed ({status})", args.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        APP_PATH, COMPONENT_PATH, COREUTILS, DISK_PATH, EDIT_PATH, SETTINGS_PATH,
        WINDOWS_COMMAND_PATH, WINDOWS_LAYER_PATH, arch_option, foreign_layers, host_folder,
        initramfs, json_string_field, room_bytes, size_in_mebibytes, windows_command, with_value,
        without_flag,
    };

    #[test]
    fn sizes_are_whole_mebibytes_or_gibibytes() {
        assert_eq!(size_in_mebibytes("512M"), Some(512));
        assert_eq!(size_in_mebibytes("4G"), Some(4096));
        let refused = ["", "M", "4", "4g", "4 G", "-4G", "0M", "4.5G", "G4"];
        for refused in refused.into_iter().chain(["99999999999999999G"]) {
            assert_eq!(size_in_mebibytes(refused), None, "{refused}");
        }
        assert_eq!(room_bytes("8G"), Ok(8 << 30));
        assert!(room_bytes("8").is_err());
    }

    #[test]
    fn test_kernels_carry_each_foreign_layer_where_it_runs() {
        for arch in ["x86_64", "aarch64"] {
            assert_eq!(
                foreign_layers(arch),
                [
                    ("usr/lib/eggos/windows", "eggos-windows"),
                    ("usr/lib/eggos/macos", "eggos-macos"),
                ]
            );
        }
        assert!(foreign_layers("riscv64").is_empty());
    }

    #[test]
    fn the_windows_command_follows_the_layer_into_its_component_or_beside_it() {
        let links = crate::components::base_links("x86_64");
        let Some(initramfs::Content::SymbolicLink(target)) = windows_command(&[], &links) else {
            panic!("the base's /bin/windows is not a symbolic link");
        };
        assert_eq!(
            target,
            "/var/lib/eggos/components/windows-apps/root/usr/lib/eggos/windows"
        );
        let embedded = [(WINDOWS_LAYER_PATH, String::from("/target/eggos-windows"))];
        assert!(matches!(
            windows_command(&embedded, &[]),
            Some(initramfs::Content::HardLink(WINDOWS_LAYER_PATH))
        ));
        let riscv = crate::components::base_links("riscv64");
        assert!(windows_command(&[], &riscv).is_none());
    }

    #[test]
    fn every_mcp_tool_has_a_cli_twin_in_the_release_image() {
        let programs: Vec<String> = COREUTILS
            .iter()
            .map(|name| format!("/bin/{name}"))
            .chain([
                format!("/{APP_PATH}"),
                format!("/{COMPONENT_PATH}"),
                format!("/{EDIT_PATH}"),
                format!("/{DISK_PATH}"),
                format!("/{SETTINGS_PATH}"),
            ])
            .collect();
        for tool in &eggos_mcp::tools::TOOLS {
            if let Some(file) = tool.needs {
                assert_eq!(file, format!("/{WINDOWS_LAYER_PATH}"), "{}", tool.name);
                assert!(
                    matches!(
                        tool.twin.program,
                        eggos_mcp::tools::Program::Fixed(twin)
                            if twin == format!("/{WINDOWS_COMMAND_PATH}")
                    ),
                    "{}'s twin is the Windows layer's command, there exactly where the layer is",
                    tool.name,
                );
                continue;
            }
            match tool.twin.program {
                eggos_mcp::tools::Program::Fixed(twin) => assert!(
                    programs.iter().any(|program| program == twin),
                    "{}'s twin {twin} is not in the release image",
                    tool.name,
                ),
                eggos_mcp::tools::Program::FromArguments => {
                    assert_eq!(
                        tool.name, "run",
                        "only run takes its program from its arguments"
                    )
                }
            }
        }
    }

    #[test]
    fn a_flag_is_taken_out_wherever_it_is() {
        let args = |list: &[&str]| -> Vec<String> { list.iter().map(|a| a.to_string()).collect() };
        for given in [
            &["--nographic", "--arch", "riscv64"][..],
            &["--arch", "--nographic", "riscv64"],
            &["--arch", "riscv64", "--nographic"],
        ] {
            let (rest, found) = without_flag(&args(given), "--nographic");
            assert!(found);
            assert_eq!(rest, args(&["--arch", "riscv64"]));
            assert_eq!(arch_option(&rest).unwrap()[0].name, "riscv64");
        }
        let (rest, found) = without_flag(&args(&["--arch", "x86_64"]), "--nographic");
        assert!(!found);
        assert_eq!(rest.len(), 2);
    }

    #[test]
    fn an_option_s_value_is_taken_out_with_it() {
        let args = |list: &[&str]| -> Vec<String> { list.iter().map(|a| a.to_string()).collect() };
        let (rest, folder) =
            with_value(&args(&["--arch", "x86_64", "--apps", "my apps"]), "--apps").unwrap();
        assert_eq!(rest, args(&["--arch", "x86_64"]));
        assert_eq!(folder.as_deref(), Some("my apps"));
        let (rest, folder) = with_value(&args(&["--arch", "x86_64"]), "--apps").unwrap();
        assert_eq!((rest.len(), folder), (2, None));
        assert!(with_value(&args(&["--arch", "x86_64", "--apps"]), "--apps").is_err());
        assert!(host_folder("Cargo.toml").is_err());
        assert!(std::path::Path::new(&host_folder("src").unwrap()).is_absolute());
    }

    #[test]
    fn reads_executable_path_from_cargo_json() {
        let unix = r#"{"reason":"compiler-artifact","executable":"/w/target/x/release/eggos-kernel","fresh":true}"#;
        assert_eq!(
            json_string_field(unix, "executable").as_deref(),
            Some("/w/target/x/release/eggos-kernel")
        );
        let windows = r#"{"executable":"C:\\w\\target\\eggos-kernel"}"#;
        assert_eq!(
            json_string_field(windows, "executable").as_deref(),
            Some(r"C:\w\target\eggos-kernel")
        );
        assert_eq!(
            json_string_field(r#"{"executable":null}"#, "executable"),
            None
        );
    }
}
