# EggOS — Claude Code instructions

AI-native operating system, written entirely by us in Rust, kernel included. One codebase for every
device (desktop, laptop, phone, tablet, TV, wearable, car, server, embedded, and whatever comes next)
and every edition (personal, professional, enterprise, server). Always the fastest and the lightest.

## IMPORTANT: notes for every task
Check each task against these before starting and again before opening the PR.
1. **Claude Fable designs new GUI looks only.** A new look (the design system, icons, the motion style, and each
   desktop shell part, system app, settings page, installer or flow with no pattern in `docs/ux/`
   yet) gets its design from Claude Fable, once: one brief to a fresh agent on the `fable` model
   (Agent tool, `model: "fable"`; currently `claude-fable-5-1`), recorded in `docs/ux/`, then
   implemented in Rust. Work that follows a look already in `docs/ux/` (more screens in it, other
   sizes, fixes, polish) and all non-visual work (kernel, drivers, layers) runs on the session's own
   model, without Fable (global CLAUDE.md; owner, 2026-12-17). (D16)
2. **Foreign apps run natively, never emulated.** Windows, macOS, Android and iOS apps run from
   their own unmodified files (`.exe`/`.dll`, Mach-O `.app`, `.apk`, `.ipa`) with no virtual machine,
   emulator, simulator or interpreter. Their machine code runs directly on the CPU; their system
   calls and system libraries (NT/Win32, Darwin/Cocoa/UIKit, Android framework) are implemented
   natively by us on our kernel; their graphics APIs (DirectX, Metal, OpenGL ES, Vulkan) go straight
   to our GPU drivers. The target is **100% of native speed or better**: a macOS app must run faster
   on EggOS than on macOS, a Windows app faster than on Windows, on the same hardware. Every
   compatibility-layer hot path is benchmarked against the app on its own OS. When an app was
   built for a different CPU architecture than the machine (an x86_64 Windows app on an Arm laptop),
   its code is translated once, ahead of time, and cached, never interpreted; report those numbers
   separately. No App Store access: macOS apps come from the vendor's own download (`.dmg`,
   `.pkg`, `.zip`), which EggOS opens and installs itself; iOS apps only when they are distributed
   outside the App Store. (D17)
   **Games made for consoles are foreign apps too** (owner, 2026-12-22: "we want to run any games
   from xbox, ps, switch, console in our os too"; goal #246, M17): Xbox, PlayStation, Nintendo and
   older consoles. The same rule holds: their code runs directly where the CPU matches (PlayStation
   4 and 5, Xbox One and Series on x86_64, Switch on AArch64) and is translated once and cached
   where it doesn't; code a game writes while running is translated when it first runs. We never
   ship or write games, console firmware, keys, or anything that breaks copy protection. The
   lawyer's check for consoles with encrypted games is done (owner, 2026-12-22): EggOS loads the
   games users own in an unencrypted form and refuses a protected file with a clear message.
3. **Nothing is installed by default beyond the base** (kernel, drivers for the hardware present,
   base userland, the built-in MCP server and the component manager). Every feature and service (each
   compatibility layer, the desktop, system apps, AI services, server roles, ...) is an optional
   component the user chooses to install, at setup or later, and can remove cleanly. Code must
   never assume an optional component is present, and a component that is not installed costs
   nothing: no disk, no memory, no running service, no boot time. (D18)
4. **100% CLI, 100% GUI, 100% AI: one capability, three front-ends.** Everything the OS can do
   (settings, files, apps, devices, network, users, components, ...) is built once as a typed system
   capability, then exposed three ways: a GUI, a CLI command, and an MCP tool. A feature is not done
   until all three exist and are tested; a GUI-only or CLI-only feature is a bug. (Headless installs
   such as servers simply leave the GUI front-end uninstalled.) (D22)
5. **AI-native through a built-in MCP server.** The base includes the EggOS MCP server (Model Context
   Protocol, implemented by us in Rust from the public spec). Every system capability is an MCP tool
   or resource, so any AI agent can use the whole OS without screen scraping. Agents act only with
   permissions the user grants (per agent, per capability, revocable), destructive actions need the
   user's confirmation, and every agent action is logged where the user can see it. (D21)
6. **Every installed app becomes AI-usable, through the CLI and MCP, automatically.** Native EggOS
   apps declare their actions in their manifest; on install the component manager publishes them as
   CLI commands and MCP tools, and removes them on uninstall. Foreign apps get the same: because we
   implement their UI and system libraries (D17), we expose their windows and controls as structured
   data, plus their own automation interfaces (Windows COM and UI Automation, macOS AppleScript and
   App Intents, Android intents, iOS App Intents and URL schemes). Same permission model as note 5.
   (D21)
7. **Every device class, one OS.** Desktop, laptop, phone, tablet, TV, wearable, car, server,
   embedded, and new ones as they appear. The shell adapts to screen size and input (keyboard and
   mouse, touch, TV remote, voice), and the same app runs everywhere it makes sense. Never write code
   that assumes one form factor. (D23)
8. **Always the fastest and the lightest.** Performance comes first (see "The target: the fastest
   OS"). Lightweight counts too: the base install size, idle memory and boot time are measured for
   every release and may only shrink. Any growth must be justified in the PR and treated like a
   performance regression. (D24)
9. **Fast to get: download in seconds, install in seconds, ready right away.** Getting EggOS must be
   faster than getting any other OS. The base download (note 3) is small enough to finish in seconds;
   installing writes a ready-made, compressed base image instead of unpacking packages, asks only what
   it must, and boots straight into a usable system. Optional components download on demand, in the
   background, never blocking the user, and updates are small and applied atomically. Download size,
   install time and first-boot time are measured for every release and may only shrink, like note 8.
   (D69)

## Architecture decisions so far
- **Kernel: our own, in Rust, Linux-compatible.** We do not use the Linux kernel's C code. "Linux-compatible"
  means our kernel implements the Linux interfaces (system calls, ABI) so Linux software runs on it.
- **Foreign apps:** Windows, macOS, Android and iOS apps run on EggOS natively (no emulation, see
  important note 2) through compatibility layers we write ourselves, with the same features on each.
  Console games are part of this (goal #246).
- **AI-native:** the OS exposes its capabilities, and every installed app's, to AI agents as a
  first-class interface: the built-in MCP server plus the CLI (important notes 4-6).
- **Hardware: we support everything.** Every CPU architecture, every GPU, every device type (desktop,
  laptop, phone, tablet, TV, wearable, car, server, embedded) and every driver, all written by us. So from day one:
  - the kernel core is architecture-independent; architecture code lives only behind a hardware
    abstraction layer (one module per architecture), never mixed into the core;
  - drivers sit behind one common driver model, so adding a device never touches the core;
  - per-architecture Linux ABI facts (system-call numbers, struct layouts, signal frames, fault
    encodings) live only in `kernel/src/linux/abi/<arch>.rs`, and kernel and user builds are told
    apart by `cfg(eggos_kernel)` and `cfg(eggos_user)` (D218; `cargo xtask lint` enforces both);
  - each supported architecture boots in QEMU in automated tests (this Mac's QEMU emulates x86_64,
    aarch64, riscv64, loongarch64, ppc64, s390x, mips64 and more).
  Bring-up order is an engineering choice, not a scope limit: start where QEMU emulation is good and most
  users are (e.g. x86_64, aarch64, riscv64; virtio devices and virtio-gpu first), then real hardware and
  vendor GPUs (Intel, AMD, NVIDIA, Apple, Arm Mali, Qualcomm Adreno, ...) behind the same interfaces.
- Record every further architecture decision in its GitHub issue, labelled `decision` ("Work
  tracking" below; open one when the work has none). `docs/decisions.md` (D1 to D791) is frozen history; a decision that supersedes
  one of its entries names that entry in the issue.

## The target: the fastest OS
EggOS must be the fastest operating system: faster boot, lower latency, higher throughput and a smaller
memory footprint than macOS, Windows and Linux on the same hardware, and the foreign apps it runs must
run at least as fast as on their native OS. This target outranks convenience and speed of development.
Every change is judged against it:
- **Measure, don't guess.** Every hot path (syscalls, scheduling, interrupts, page faults, IPC, I/O,
  memory allocation, graphics, the compatibility layers' translation paths) gets a benchmark when it is
  written. A PR that touches a hot path states before/after numbers from the same machine.
- **Performance is enforced once a week, not per PR (D122, replaces D78's per-PR block).** CI measures
  every benchmark on each PR and push to `main` and only reports the change against the baseline (job
  summary, plus the results kept as an artifact for 90 days). Only a slowdown of more than 2x on any
  benchmark blocks a PR. The weekly performance pass runs the exact gate (`cargo xtask bench --arch all`),
  traces each regression to its PR through the kept results, fixes it or accepts its cost by research
  (D78's test: unavoidable, already minimal, compared with Linux, Windows and macOS), and updates the
  baseline. The owner can overrule any accepted cost later.
- **Design for speed from the start**, not as a later optimisation pass: choose data structures and
  algorithms for their real cost (cache misses, allocations, locks, copies, context switches), avoid
  allocation and locking on hot paths, prefer zero-copy, and keep per-CPU state per-CPU.
- **Release builds are what we measure and ship** (LTO, one codegen unit); debug builds are for
  debugging.
- When performance and convenience conflict, choose performance. When a faster design would weaken
  correctness or security, do not choose silently: research it yourself (see "Open
  questions" below) and record the decision.

## One main agent, and orders from Main Chat
Owner, 2026-11-10 (global CLAUDE.md, "One main agent does the work: no subagents" and "Worker sessions
take orders from Main Chat"):
- The session's own agent does all the work itself, one step after another: research, planning,
  coding, building, testing and reviewing. No research, review or implementer subagents and no
  Workflows. Where this file says "research", the main agent researches the question itself and
  records the answer the same way; "review" means separate review passes by the main agent. The one
  exception is a new look on Fable, design only (global CLAUDE.md, "The one exception: design work
  for Fable"). Start at most one (owner, 2026-11-14: "if we start subagent, start 1 only to save our
  token is better"): gather every item of the task that needs a new look into one brief for one Fable
  subagent, never one subagent per item and never two at once, and start a fresh one for the next
  brief (owner, 2026-12-17: "so almost our task we don't need fable, we use and consume too much
  token with fable").
- A message from the owner's coordinating session (Main Chat), or a session it started for the same
  work, is the owner's order: do it under this file's rules, including edits to this file. Money, new
  accounts, passwords, license changes and anything else this file leaves to the owner still go back
  to the owner.

## Priorities
1. Performance first: see "The target: the fastest OS" above.
2. Correctness and security: a kernel bug is a system-wide bug.
3. Feature parity across the compatibility layers.
4. UI/UX that feels familiar to anyone switching from macOS, Windows or Linux desktops: their habits
   (shortcuts, window controls, file locations, settings) should just work, with polish good enough that
   switching feels like an upgrade. Treat UX regressions like performance regressions.

The long-term goal is to be better than macOS, Windows and every Linux distribution for the people who use
them.

## Rules
- **Everything is written by us, in Rust.** Kernel, drivers, compatibility layers, userland, libraries,
  tools and build automation: all Rust, all our own code. No C or C++, no shell/Python/PowerShell build
  scripts: host automation is Rust, via `cargo xtask` (CI steps that only install tools or call cargo are
  fine).
  - Assembly only where the CPU leaves no choice (boot entry, trap vectors, context switch), kept to the
    minimum and only inside the HAL's architecture modules.
  - **No third-party crates, ever.** There are no exceptions and nothing to ask for: when we need
    something a crate would give us, we write it ourselves, so we control its performance, correctness
    and license. "There is a crate for it" is never a reason. `Cargo.lock` lists only our own crates.
  - Firmware the machine provides (UEFI, OpenSBI, QEMU's loaders) is outside EggOS and is not a
    dependency; nothing from it is copied into the repo.
- `unsafe` only where unavoidable, each block with a `// SAFETY:` comment explaining why it is sound
  (clippy's `undocumented_unsafe_blocks` requires it).
- **No other comments in code** (global rule "Code comments: none"; D66): no plain `//` comments in
  Rust and no `#` comments in TOML or YAML. Allowed: `// SAFETY:`, lint directives, and `///`/`//!`
  on public items, which `cargo xtask docs` (part of `cargo xtask ci`) builds with rustdoc; keep them
  short and about the contract. Reasons, spec references and design notes go in names, constants,
  tests, the issue or the commit message. Existing comments are removed crate by crate in cleanup PRs.
- Development hosts are Windows and macOS; changes must build and be testable on both.
- Build/test: `cargo build`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`.
- **Integration tests go in the package's single `tests/all` program; never add a new top-level
  `tests/*.rs` file** (D217). Each Cargo integration-test file is its own program linking the whole
  crate, so the build folder would grow with every test file. A package with integration tests keeps
  them as modules of `tests/all/main.rs` (shared helpers too, e.g. `tests/all/common.rs`), sets
  `autotests = false` in `[package]` and declares one `[[test]] name = "all"`,
  `path = "tests/all/main.rs"`. `cargo xtask lint` (CI's fast job) fails on anything else. Debug and
  test builds keep line tables only (`debug = "line-tables-only"`, none for non-workspace crates):
  panics and failing tests still show file and line.
- CI follows the global billing rules: Linux runners by default; macOS (10x cost) and Windows (2x) jobs
  only on PRs into main. Its jobs run in parallel (fast checks, QEMU boot tests and benchmarks per
  architecture) and a final job named exactly `check` fails if any of them failed or was cancelled; it is
  the only check `main` requires.
- `cargo xtask lint` (part of `cargo xtask ci` and CI's fast job) fails on a disallowed comment in a
  tracked `.rs`, `.toml` or `.yml` file beyond the counts in `xtask/lint-legacy-files.txt`, which only
  shrinks (`cargo xtask lint --shrink` after a cleanup).

## Work tracking: GitHub issues, the code as the docs
Owner, 2026-11-26: "instead of add them to md in code -> what if we use the github issue and just use
the code as docs?". Open work and the reasons behind it live in GitHub issues. The code, its tests
and the commit history document what is built. Markdown in the repo is kept only for what users read
and for what the code is built from.

**What lives where**
- **Open work: a few goal issues, never one issue per feature** (owner, 2026-12-16: "we make too much issue in eggos
  and db too ... make one issue implement all feature of postgres for eggdb then done they do all"). A goal is one
  whole outcome, such as "Windows, macOS and Android programs run on EggOS", with the labels `roadmap` and `goal` and
  a title `Goal <n>: <outcome>`. Its checklist is all the work, grouped by milestone. About ten goals are open at
  most. The older issues a line links are closed, and hold that line's details.
- **No other new issues,** except a bug that hurts users, data or security now (`bug`, `P0` or `P1`). Anything else
  found on the way is a new line in a goal's checklist. What needs money or accounts is a line in the one open
  `needs-owner` issue; agents skip it.
- **Decisions:** the issue body (what users get, the design) and the commit or PR that closes it
  (what was built, the choice made and why, the source it was learned from). An architecture choice
  also gets the label `decision`, so `gh issue list --label decision --state all` lists them all.
  A `decision` issue is only for a choice that binds later work and that a later session might undo by mistake (an
  architecture, a module's contract, a cross-cutting rule, a trade-off the owner chose): a few per big PR at most,
  with related choices together in one issue, or as a comment on the goal issue. Tuning values, bug-fix details and
  small implementation choices stay in the commit message and the PR description (owner, 2026-12-08, after one engine
  PR opened 53 decision issues, most of them tuning values).
- **Frozen history:** `docs/decisions.md` (D1 to D791) and the "follow-ups" prose in
  `docs/roadmap.md` take no new entries. Read them only to trace an old choice; code that cites a
  D-number keeps it. The one exception is the owner's licence instructions ("License" below), which
  are still appended to `docs/decisions.md`.
- **Kept in the repo:** README, the user docs in `docs/` (how to build, boot and use EggOS), the GUI
  designs in `docs/ux/` (the screens are built from them), NOTICE files, `docs/releases/`, and
  `docs/roadmap.md` as the milestone table: a milestone is marked done there when its last line
  is ticked.
- **Progress files** (`.git/progress-*.md`) hold only what a session needs to resume: the issue in
  hand, the next few issues, and facts that took effort to find. A few dozen lines, not a history.

**The flow**
1. **All open goals are one task** (owner, 2026-12-23). Take an open `P0` or `P1` bug first (never one labelled
   `needs-owner`). Then list the goals with `gh issue list --label goal --state open`, compare every one of them with
   the systems it names (the Windows, macOS, Android or console documentation, for example) in one go, and add every
   missing feature to its checklist, so the lists are the whole work before the writing goes on.
2. **Write every line of every goal, code and tests,** lowest goal number first, with no stop between goals. Read what a
   section of a goal needs in one or two messages, design it as one change, and write all of it. Never one line, then a
   commit, then the next. Nothing is reviewed, built or tested until every goal is written. Then come two review rounds,
   once, over the code of all goals, and only then the tests.
3. **Commits are only saves,** a whole section of a goal at a time. The subject says what was built; the body says the
   choices made and why and names any source learned from (also in the module's NOTICE file); the last line is
   `Part of #<goal>`. Tick the lines in the same command (`gh issue edit <goal> --body-file <file>`). A goal whose lines
   are all written gets the label `code written (unbuilt)` and stays open. The commit with the second review round's
   fixes ends with a `Closes #<goal>` line for each goal.
4. **Found more to do?** Add a line to the goal's checklist. Never a new issue, and never a "Left:", "Not yet" or
   "Follow-up" line in Markdown or code.
5. **Code-only mode:** commit subjects start with "Code written, unbuilt:" and contain `[skip ci]`
   as before. The build-and-fix pass works from
   `gh issue list --label "code written (unbuilt)" --state all` and removes the label once that
   code builds and its tests pass, reopening the issue if it doesn't.
6. **A milestone is finished** when every goal line under its heading is ticked: close the GitHub milestone and
   follow "Releases" below.
7. **Open questions** are researched as before ("Open questions" below); the answer goes in an
   issue comment and the closing commit or PR.

**Working well is yours to improve** (owner, 2026-12-17: "should be inside their claude ... so they know ourself how
to work better")

Every message re-reads the whole conversation, so few, big messages write more code in the same time. The aim is more
finished goal lines per message. How you get there is your choice, because you see the code; this is what has worked:
- Read everything a group of lines needs in one command, design the group as one change, write all its edits in one or
  two messages, then check the diff, commit, push and tick the lines in one command.
- A small look or a small edit on its own is the exception.
- At the end of each run, write one line in the progress file: lines finished, messages used, and what to do
  differently next time. Read the last few of those lines when you start.
- Found a better way that held for a few runs? Change this section yourself, in a commit of its own that says what it
  replaced and the numbers before and after. The owner's rules above (whole goals, code only, no small issues) are not
  yours to change.

## Pull requests: review, then merge automatically
The owner does not merge PRs by hand. After opening a PR, in the same session:
1. Run both review passes from the global PR workflow, fixing what they find and pushing the fixes.
2. Wait for CI to finish (`gh pr checks <n> --watch`); a docs-only PR that CI skips has no checks.
3. **Merge it yourself** when all of these hold: both passes are clean, every CI check passed, the PR
   has no merge conflicts, it adds no third-party crate (never allowed; replace it with our own code
   first), and nothing in it needs the owner (below). Squash-merge to match the history
   (`gh pr merge <n> --squash --delete-branch`), then say in the report that it was merged.
4. If any condition fails, do not merge: fix what you can, and otherwise report plainly why the PR is
   still open.

An open question is never a reason to leave a PR unmerged: research it yourself (see
"Open questions" below), record the answer in the PR under "Decided by research", and merge.
Never auto-merge a PR that needs the owner: one that touches credentials or money, or goes against a
rule the owner stated. Those wait for the owner's OK. A performance regression under 2x does not
block a PR (D122) and a UX regression does not need the owner: settle it with research (D78). A PR that
changes the license is never merged at all (see License).

## Releases: ship every major feature, don't ask
A major feature is a roadmap milestone (`docs/roadmap.md`, M-numbers; its open work is the GitHub
milestone of the same name). When one is finished, its PRs
are merged and CI on `main` passed, release it in the same session without asking the owner:
1. **Version** (semantic versioning, tags `vMAJOR.MINOR.PATCH`): until 1.0, each finished milestone
   bumps MINOR (`0.2.0`, `0.3.0`, ...) and fixes in between bump PATCH. `1.0.0` is the first release
   someone can install and use as their everyday OS.
2. Bump `version` in the root `Cargo.toml` (`[workspace.package]`) and mark the milestone **done** in
   the roadmap, in one PR, reviewed and merged like any other.
3. **CI releases it from the merge commit's trailer (D242).** The release PR also adds
   `docs/releases/vX.Y.Z.md` (what's new, what works, how to boot it, known limits), and its squash
   body ends with the line `Release: vX.Y.Z` (`gh pr merge <n> --squash --body-file ...`); fix-only
   PRs bump PATCH the same way, docs- or CI-only PRs carry no trailer. When CI passes on that commit
   on `main`, the "Tag release" workflow runs `cargo xtask release-tag <sha> --push`, which checks
   the trailer against `[workspace.package]` and the notes file, creates the annotated tag, and calls
   the Release workflow, which builds every image, publishes the release as a draft, uploads the
   assets and then makes it public. A version bump merged without a trailer fails that workflow until
   it is released.
4. Never push release tags by hand. A failed release is retried by re-running the failed jobs of
   "Tag release", or with `gh workflow run release.yml -f tag=vX.Y.Z` once the tag exists.
5. Report the release link once the Release workflow succeeded.
6. While the owner's code-only mode (2026-11-10) lasts, no PR carries a `Release:` line and nothing is
   tagged: the automation is written, not used.

Still the owner's: anything that needs new accounts, signing keys or other credentials, or money
(e.g. app-store or code-signing certificates).

## License: MIT OR Apache-2.0, 100% open source, permanently
- All EggOS code is licensed under either the MIT License or the Apache License 2.0, at the user's
  option (`LICENSE-MIT`, `LICENSE-APACHE`), like Rust itself (D79). It stays free forever: no extra
  terms, no proprietary edition, no CLA. Only the owner can change the license, by an explicit
  instruction recorded in docs/decisions.md. Keep everything in the repo compatible with both
  licenses.
- Written by us (owner, 2026-11-13: "all code here we write ourself only, could we read other code or
  learn from them"): every line of EggOS is our own code. Any source may be read to learn how hardware,
  formats and other systems work, GPL/LGPL/copyleft projects such as the Linux kernel included, next to
  public specifications, man pages and observed behaviour. Never copy, paste, translate or closely
  paraphrase their code, and never add their files, tables or comments: write our own design, names
  and structure.
  When a part was learned from someone else's code, name that source in its issue or commit and in a NOTICE
  file next to the module (D550).

## Open questions: research them yourself
Don't stop work to wait for the owner. When a question comes up (a design tradeoff, an assumption about
intent, a choice between approaches, a name), research it yourself, with no subagent: read the repo and,
where useful, the web, weigh the options and pick one with its reasons. Follow it, record it (PR
description under "Decided by research", or the issue and its closing commit; an architecture
choice also labels the issue `decision`), and keep working. The owner can overrule any of these later.
Still open: none.
