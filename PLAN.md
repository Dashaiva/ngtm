# NGTM — Build Plan & Status Board

Legend: `⬜ todo` · `🟡 in progress` · `✅ done` · `⛔ blocked`. Owner = `lead` (main agent) or
`worker` (single spawned subagent). Every chunk ends with **build + test + measured numbers**
recorded here before moving on.

## Phase 0 — Foundations

- ✅ **0.1** Project record structure (VISION/PLAN/HANDOFF/docs), git init (`1aeb7ad`). — lead
- ✅ **0.2** Cargo workspace scaffold (`ngtm-core/platform/ui/app`), MIT `LICENSE`, `README.md`,
  `release` + `release-fast` profiles. Builds clean. (`faf8596`) — lead
- ✅ **0.3** Toolchain verified: Rust MSVC (x86_64-pc-windows-msvc). — lead

## Phase 1 — Sampling engine (the heart: ngtm-core + ngtm-platform)

- ✅ **1.1** Process enumeration via documented **Toolhelp32** + per-process `GetProcessTimes`/
  `GetProcessIoCounters` → `ProcCounters`. Headless CLI (`--list/--watch/--bench`) + tests.
  Bench: 221 procs, tick p50 3.01 ms / p99 3.20 ms. (`faf8596`) — lead
- ✅ **1.2** Memory column: working set + private bytes via `GetProcessMemoryInfo`
  (`PROCESS_MEMORY_COUNTERS_EX`). **10 tests green.** Tick cost rose to **p50 3.76 ms / p99 4.46 ms**
  (one more syscall per process) — over the ≤3 ms target; **1.1b recovers it.** (`e34b173`) — lead
- ⛔ **1.1b** NT bulk enumeration (`NtQuerySystemInformation`) — **blocked/deferred**: the canonical
  `SYSTEM_PROCESS_INFORMATION` layout does not verify on Win11 24H2 (build 26100); the chain-walk
  probe shows implausible strides. Code kept in `windows.rs` (tests `#[ignore]`d, commit `272356a`)
  pending a verified 26100 layout. Toolhelp stays primary (~3.6 ms/tick). — lead
- ✅ **1.3** System-wide counters: total CPU (`GetSystemTimes`), memory (`GlobalMemoryStatusEx`),
  network (`GetIfTable2` octets). **17 tests green**; live: CPU 10%, MEM 89%, NET rx/tx working.
  System disk deferred to the sampler (sums per-process IO). (`1ddf8b1`) — lead
- ✅ **1.4a** Process tree + Apps-vs-Background grouping: `process_tree`/`group_processes` in core
  (cycle-safe DFS, name-sorted siblings), `visible_pids()` via EnumWindows, `--tree` CLI.
  **23 tests green**; live: 12 apps / 213 background, tick cost unchanged (EnumWindows ~free).
  (`48e43ee`) — lead
- ⬜ **1.4b** Sampler thread: adaptive tick (1 Hz visible / 5–10 s hidden), bounded ring-buffer
  history, system disk = sum of per-process IO. — lead
- ✅ **1.5a** **Services** enumerator + control (SCM): `list_services`/`start_service`/
  `stop_service` with state-poll outcomes. **713 services in <100 ms; 12 tests green.**
  (`b72d0ae`, worker `f88dde48`) — worker
- 🔄 **1.5b** **Startup apps** (Run keys + Startup folders + StartupApproved state; Task Scheduler
  deferred). — worker (reuse session, run `75c249da`)
- ⬜ **1.5c** **Users/sessions** (`WTSEnumerateSessionsEx`; needs per-process session id — likely via
  1.1b's NT struct). — worker (reuse session)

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
  (command line, CPU time, handles, threads). — lead (services data from 1.5a)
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

1.1–1.3 done + **1.4a** (tree + grouping, `48e43ee`). NT bulk 1.1b **blocked** (R3; Toolhelp primary).
In flight: **1.4b** sampler thread (lead, after 1.5b lands) and worker **1.5b** startup apps
(reuse `f88dde48`). Then the **Phase 2 UI** (GPUI window + Arke-style tokens).

## Worker log (running)

| Chunk | Session / run | Status | Commit |
|-------|---------------|--------|--------|
| 1.5a services | `f88dde48` | ✅ reviewed + committed | `b72d0ae` |
| 1.5b startup apps | `f88dde48` / run `75c249da` | 🔄 building | — |

## Worker policy

Up to **one** spawned subagent. Dependent/coupled work stays with `lead`. Each spawn: bounded
objective, explicit write scope, verification command, fixed report format. **Worker never commits**
(lead reviews `git diff` and commits — one verified change per commit). Reuse the same worker session
for follow-up chunks via `sessions_send`. Lead holds concurrent code edits while a worker runs to
avoid build pollution.
