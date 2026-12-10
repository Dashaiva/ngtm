# NGTM — Build Plan & Status Board

Legend: `⬜ todo` · `🟡 in progress` · `✅ done` · `⛔ blocked`. Owner = `lead` (main agent) or
`worker` (single spawned subagent). Every chunk ends with **build + test + measured numbers**
recorded here before moving on.

## Phase 0 — Foundations

- ✅ **0.1** Project record structure (VISION/PLAN/HANDOFF/docs), git init, first commit. — lead
- ⬜ **0.2** Cargo workspace scaffold: `ngtm-core`, `ngtm-platform`, `ngtm-ui`, `ngtm-app` stubs,
  `.gitignore`, MIT `LICENSE`, `README.md`, build/test scripts. Zero external deps first (fast,
  offline-safe build); GPUI deferred to Phase 2. — lead
- ✅ **0.3** Toolchain verified: Rust MSVC (x86_64-pc-windows-msvc) links + runs. — lead

## Phase 1 — Sampling engine (the heart: ngtm-core + ngtm-platform)

- ⬜ **1.1** Bulk process enumeration via `NtQuerySystemInformation(SystemProcessInformation)` →
  `Vec<ProcInfo>` (pid, ppid, name, handles, working set, session). Headless test + CLI dump. — lead
- ⬜ **1.2** Per-process CPU time + IO counters (`GetProcessTimes`, `GetProcessIoCounters`) → delta
  computation → CPU%, disk MB/s. Benchmark tick cost (~400 procs, target ≤3 ms). — lead
- ⬜ **1.3** System-wide counters: total CPU, memory (`GlobalMemoryStatusEx`), system disk, network
  (`GetIfTable2`/ifman). — lead
- ⬜ **1.4** Sampler thread: adaptive tick (1 Hz visible / 5–10 s hidden), bounded ring-buffer
  history, process-tree model + Apps-vs-Background grouping (visible-window association). — lead
- ⬜ **1.5** Enumerators behind platform traits: **services** (SCM), **startup apps** (Run keys +
  Startup folders + StartupApproved state + Task Scheduler), **users/sessions**
  (`WTSEnumerateSessionsEx`). — **worker** (trait-isolated, bounded write scope)

## Phase 2 — UI shell (ngtm-ui + ngtm-app, GPUI)

- ⬜ **2.1** GPUI window bootstrap: win32 window, dark theme, Mica/Acrylic (Win11) / solid (Win10),
  DPI, single-instance. **Footprint measurement gate** (idle RAM/CPU recorded). — lead
- ⬜ **2.2** Design tokens (clean-room Arke-style) + base widgets: sidebar, rows, buttons, context
  menu, dialog, status bar. — lead
- ⬜ **2.3** Processes page: virtualized tree list, columns (CPU/Mem/Disk/Net), search-as-you-type,
  Apps/Background grouping, expand/collapse, status bar. — lead
- ⬜ **2.4** Actions: End task (tree-aware), Efficiency mode (EcoQoS), Run new task
  (`CreateProcess` + optional UAC `runas`). — lead
- ⬜ **2.5** Performance page: sparkline graphs from ring buffers (CPU/mem/disk/net), totals. — lead
- ⬜ **2.6** Startup page + Services page (start/stop/restart, on-demand UAC) + Details page
  (command line, CPU time, handles, threads). — lead (services data from worker's 1.5)
- ⬜ **2.7** Users page + tray icon + global hotkey + takeover-style integration. — lead

## Phase 3 — Polish & release

- ⬜ **3.1** Themes: light/dark/system + accent colors; density variants. — lead
- ⬜ **3.2** Keyboard-first + remappable shortcuts; layout editor (hide toolbar buttons). — lead/worker
- ⬜ **3.3** Installer + Scoop bucket + portable exe + signed updates (mirror Arke model). — worker
- ⬜ **3.4** Benchmarks vs TM / Process Explorer; ARM64 build; crash-isolation review. — lead

## Phase 4 — Later (deferred)

- ⬜ Per-process network via ETW (Kernel-Network provider).
- ⬜ Per-process GPU counters. ⬜ App history. ⬜ Auto-update hardening.

## Current focus

**Phase 0.2** — cargo workspace scaffold. Then **1.1** (sampler spike) immediately after.

## Worker policy

Up to **one** spawned subagent (`worker`). Dependent/coupled work stays with `lead`. Each spawn
gets: bounded objective, explicit write scope, verification command, and a note to update HANDOFF.
First worker assignment: **chunk 1.5** (once `ngtm-platform` traits exist), then **3.2/3.3**.
