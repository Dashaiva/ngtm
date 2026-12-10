# NGTM — Build Plan & Status Board

Legend: `⬜ todo` · `🟡 in progress` · `✅ done` · `⛔ blocked`. Owner = `lead` (main agent) or
`worker` (single spawned subagent). Every chunk ends with **build + test + measured numbers**
recorded here before moving on.

## Phase 0 — Foundations

- ✅ **0.1** Project record structure (VISION/PLAN/HANDOFF/docs), git init, first commit (`1aeb7ad`). — lead
- ✅ **0.2** Cargo workspace scaffold: `ngtm-core`, `ngtm-platform`, `ngtm-ui`, `ngtm-app`; MIT
  `LICENSE`; `README.md`; `release` + `release-fast` profiles. Builds clean; 8 tests green. (`faf8596`) — lead
- ✅ **0.3** Toolchain verified: Rust MSVC (x86_64-pc-windows-msvc) links + runs. — lead

## Phase 1 — Sampling engine (the heart: ngtm-core + ngtm-platform)

- ✅ **1.1** Process enumeration via documented **Toolhelp32** (`CreateToolhelp32Snapshot` +
  `Process32FirstW/NextW`) + per-process `GetProcessTimes`/`GetProcessIoCounters` → `ProcCounters`
  (pid, ppid, name, threads, CPU ticks, IO bytes). Headless CLI (`--list/--watch/--bench`) + 2
  enumeration tests. **Bench: 221 procs, tick p50 3.01 ms / p99 3.20 ms.** (`faf8596`) — lead
- ⬜ **1.1b** Optimization: single-call `NtQuerySystemInformation(SystemProcessInformation)` for the
  base fields (pid/ppid/name/handles/session/working-set) to cut the ~900 syscalls/tick. Verify the
  struct layout against a reference header first (risks R3); accept only on a measured tick-cost win. — lead
- ⬜ **1.2** Memory column: working set + private bytes per process (`GetProcessMemoryInfo`/PSAPI or
  the NT class). — lead
- ⬜ **1.3** System-wide counters: total CPU, memory (`GlobalMemoryStatusEx`), system disk, network
  (`GetIfTable2`/ifman). — lead
- ⬜ **1.4** Sampler thread: adaptive tick (1 Hz visible / 5–10 s hidden), bounded ring-buffer
  history, process-tree model + Apps-vs-Background grouping (visible-window association). — lead
- ⬜ **1.5** Enumerators behind platform functions: **services** (SCM), **startup apps** (Run keys +
  Startup folders + StartupApproved state + Task Scheduler), **users/sessions**
  (`WTSEnumerateSessionsEx`). — **worker** (first spawn; bounded to new files, file-scoped staging)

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
- ⬜ **2.7** Users page + tray icon + global hotkey (Ctrl+Alt+T) + takeover-style integration. — lead

## Phase 3 — Polish & release

- ⬜ **3.1** Themes: light/dark/system + accent colors; density variants. — lead
- ⬜ **3.2** Keyboard-first + remappable shortcuts; layout editor (hide toolbar buttons). — lead/worker
- ⬜ **3.3** Installer + Scoop bucket + portable exe + signed updates (mirror Arke model). — worker
- ⬜ **3.4** Benchmarks vs TM / Process Explorer; ARM64 build; crash-isolation review. — lead

## Phase 4 — Later (deferred)

- ⬜ Per-process network via ETW (Kernel-Network provider).
- ⬜ Per-process GPU counters. ⬜ App history. ⬜ Auto-update hardening.

## Current focus

**1.2** (memory column) and **1.1b** (NT bulk-enumeration optimization) — lead. **Spawn worker for
1.5** once this base is committed (file-scoped staging to avoid git races).

## Worker policy

Up to **one** spawned subagent (`worker`). Dependent/coupled work stays with `lead`. Each spawn
gets: bounded objective, explicit write scope (new files only), a file-scoped `git add` (never
`-A`, to avoid staging the lead's concurrent edits), a verification command, and a note to update
HANDOFF. First worker assignment: **chunk 1.5**; then **3.2/3.3**.
