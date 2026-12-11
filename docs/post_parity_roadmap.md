# NGTM — Post-Parity Roadmap & Agent Specification (Phases 5–8)

Legend: `⬜ todo` · `🟡 in progress` · `✅ done` · `⛔ blocked`.
Owner = `lead` (main agent) or `worker` (single spawned subagent, never commits).

## 1. Activation Gate & Scope

This document extends `PLAN.md` once **Phase 4** Task Manager parity items are complete and signed off by the owner. Do **not** begin Phase 5 chunks while active Phase 4 parity work or owner-requested fixes remain open unless explicitly instructed.

**Target Audience:** Power users, developers, and PC enthusiasts replacing Task Manager plus everyday slices of Resource Monitor, Process Explorer, TCPView, Process Lasso, HWiNFO, and Autoruns—without surrendering NGTM's speed or footprint advantage.

**Must stay aligned with `VISION.md`:**
- Clean-room MIT code only; Arke-style token-driven UX (`tokens.rs`), zero hardcoded UI literals.
- No Ring 0 / kernel drivers. User-mode Win32/NT/DXGI/ETW and optional user-mode shared-memory bridges only.
- No database engines or unbounded history logs—strictly bounded in-memory ring buffers.
- Standard user by default; on-demand UAC via the existing headless elevated-child pattern (`ShellExecuteW` `runas` + CLI subcommand + exit-code channel, established in `2.c4`).

---

## 2. Architecture & Performance Guardrails

Every Phase 5–8 chunk must preserve the invariants proven in Phases 1–3b:

1. **Crate Layering (Dependencies Point Down Only):**
   - `ngtm-core`: **Zero external crate dependencies.** Pure models, delta math, rule matching, filter parsing, bounded ring buffers, and unit tests. No OS or GPUI imports.
   - `ngtm-platform`: All OS calls via `windows-sys` (`0.61` workspace table—add only minimal required Win32 feature flags). Wrap handles in RAII drop guards; every `unsafe` block requires a `// SAFETY:` comment.
   - `ngtm-ui`: `gpui` (`0.3.0`), `tokens.rs`, shared `cols.rs`, and headless `TestAppContext` render/interaction tests. Never block the UI thread on Win32/NT/ETW/disk/network calls.
   - `ngtm-app`: Binary entry point, CLI subcommands, settings wiring, tray/shell thread glue.
2. **Protect the Hot-Path Tick Budget (Non-Negotiable):**
   - Baseline from Phase 3b: `--bench 200` **p50 ~1.19 ms**, live sampler tick **~1.60 ms**, idle footprint **~23.0 MB**, idle CPU **~0.09%**.
   - **Rule:** Never add per-process syscalls to the 1 Hz sampler tick. Heavy inspection (handles, modules, env vars, threads, stacks, Authenticode signatures, Wait Chains) must run **on-demand** (when a drawer/modal/tab is open) or on throttled, cached background workers keyed by `(pid, create_time)`.
   - Re-run `cargo run --release -- --bench 200` on any chunk that touches `ngtm-core` or `ngtm-platform` sampling paths and record the delta.
3. **Zero Bloat & Config Consistency:**
   - Do not add `serde`, `toml`, `tokio`, or heavy async runtimes unless explicitly approved by the owner. Follow the existing lenient `key=value` persistence style under `%APPDATA%\NGTM\` (e.g., `settings.ini`, `rules.ini`).
   - Keep new workers isolated with `catch_unwind` per `docs/crash-isolation.md`.
4. **Test Hygiene & Build Loop:**
   - Dev loop: `cargo build --profile release-fast` and `cargo test`.
   - Benchmarks/packaging: `cargo build --release` and `cargo run --release -- --bench 200`.
   - Tests must remain strictly **hermetic**—never read or mutate the real `%APPDATA%\NGTM\settings.ini` or live user rules (always inject scratch paths in `open_view` / unit tests).
   - Respect known `gpui 0.3` quirks documented in `HANDOFF.md` (custom slim scrollbars + `flex_1 + min_h(0)` constraint chain, fluent by-value `on_mouse_move`, hidden `ngtm-shell` thread for Win32 tray/hotkey/foreground-lock operations, `HasWindowHandle` for HWND).

---

## 3. OpenClaw Execution Protocol

Follow the exact `PLAN.md` chunk discipline:
1. Pick the next `⬜ todo` chunk whose dependencies are met (or the owner's prioritized chunk).
2. Write a brief design note (crate touchpoints, `windows-sys` features needed, privilege tier, hot-path impact) before editing code.
3. Implement cleanly across `ngtm-core` -> `ngtm-platform` -> `ngtm-ui` -> `ngtm-app`.
4. Delegate self-contained platform/core sub-tasks to at most **one** worker subagent with explicit write scope and verification command; `lead` reviews `git diff`, runs the full test suite, and commits.
5. Every chunk ends with: `cargo test` green (including new unit + `TestAppContext` tests), `cargo clippy --all-targets` clean, measured `--bench 200` numbers (if hot path touched), status updated to `✅ done` with commit hash, and findings logged in `HANDOFF.md`.

---

## 4. Phase 5 — Power-User UX & Table Ergonomics

*Focus: Eliminate the remaining interaction friction on the main Processes view and ship reversible system replacement.*

- ⬜ **5.1 Visible "Freeze List" Toggle & Anti-Jump Sorting**
  - **Scope:** Prevent accidental clicks/kills when high-churn rows reorder under the cursor.
  - **Core/UI (`ngtm-core`, `ngtm-ui`):**
    - Add a toolbar Freeze toggle + remappable `Action::FreezeList` shortcut (default `Space` when search is unfocused, or `F5`).
    - When frozen, lock row order/PIDs in place (optionally updating numbers in place or freezing frames completely—persist preference in `settings.ini`). Show an unmistakable badge/tint in the status bar/toolbar.
    - Auto-freeze row ordering while any right-click context menu is open or while holding `Ctrl`.
  - **Verify:** `TestAppContext` test verifying that opening a context menu or toggling Freeze holds row order across incoming frames with changed CPU values.

- ⬜ **5.2 Unified Process View Modes (Grouped / Flat / Process Tree)**
  - **Scope:** Let power users switch between TM-style App Groups, a flat Details-style PID list, and a true parent-child Process Tree inside the main Processes page without losing columns or actions.
  - **Core/UI (`ngtm-core`, `ngtm-ui`):**
    - Reuse existing `process_tree` / `group_processes` in `ngtm-core`; harden tree linking by validating parent `create_time <= child create_time` (already collected in `ProcCounters` from `P1`) to prevent false parents on recycled PIDs.
    - Add a compact 3-segment view switcher in the Processes toolbar (`Grouped | Flat | Tree`, persisted in `settings.ini`).
    - Add toggleable power-user columns (PID, Priority, Handles, Threads, Command Line) via header right-click menu using `cols.rs`.
  - **Verify:** Unit tests for recycled-PID tree safety + `TestAppContext` test confirming selection and active filter persist across mode switches.

- ⬜ **5.3 Multi-Select & Batch Process Operations**
  - **Scope:** Act on multiple processes at once (`Ctrl+Click`, `Shift+Click`, `Ctrl+A` scoped to filtered rows).
  - **Core/UI (`ngtm-core`, `ngtm-ui`):**
    - Extend selection state from `Option<u32>` to a primary focus PID + `HashSet<u32>` selected set.
    - Support batch End Task, End Process Tree, Suspend/Resume (after 7.1), Priority, and Efficiency Mode via context menu and keyboard shortcuts.
    - Guard destructive batch actions (>1 process or critical system PIDs) with a clean confirmation modal; surface partial failures (e.g., 1 `ACCESS_DENIED` out of 5) in the status bar without aborting the rest.
  - **Verify:** Unit tests for range selection over virtualized/filtered lists + partial-failure summary behavior.

- ⬜ **5.4 Structured Omnibox Filter Tokens**
  - **Scope:** Upgrade existing search-as-you-type into a fast structured filter without breaking plain substring search.
  - **Core/UI (`ngtm-core`, `ngtm-ui`):**
    - Add a zero-dep tokenizer in `ngtm-core` supporting plain text plus tokens: `pid:1234`, `cpu:>10`, `mem:>500m`, `disk:>5`, `svc:spooler`, `cmd:node`, `state:suspended`, and negation (`-svchost`).
    - Match against display name, image name, `svchost` service label, PID, and (when cached/loaded) command line or bound port.
  - **Verify:** Pure unit tests for parser edge cases + benchmark confirming filtering 500 synthetic rows stays well under 1 ms.

- ⬜ **5.5 Window-Picker Crosshair**
  - **Scope:** Drag a crosshair from the toolbar onto any visible or hung desktop window to jump straight to its owning process.
  - **Platform/UI (`ngtm-platform`, `ngtm-ui`):**
    - Use `WindowFromPoint` + `GetWindowThreadProcessId` on `ngtm-shell` / platform helper; unwrap `ApplicationFrameHost.exe` UWP child windows (`EnumChildWindows` looking for a distinct child PID) so modern apps resolve to the real process.
    - Render a lightweight Win32 highlight border around the hovered target window; `Esc` cancels cleanly; mouse-up focuses NGTM, clears conflicting filter if needed, scrolls to, and selects the PID.
  - **Verify:** Works across multi-monitor DPI-scaled setups; unit tests for UWP child-PID unwrap logic.

- ⬜ **5.6 Reversible `taskmgr.exe` Takeover (IFEO) with `Shift` Escape Hatch**
  - **Scope:** Fulfill `VISION.md` Decision #7 ("takeover-style integration") safely without modifying system files.
  - **Platform/App/UI (`ngtm-platform`, `ngtm-app`, `ngtm-ui`):**
    - Add an on-demand UAC CLI mode (`--set-default-tm <enable|disable>`) writing/removing `Debugger` under `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe`.
    - At early `ngtm-app` startup (before GPUI init), if invoked as `taskmgr.exe` debugger and `GetAsyncKeyState(VK_SHIFT)` is held, pass through directly to `C:\Windows\System32\taskmgr.exe` (via `CreateProcessW` with `DEBUG_PROCESS` bypass or clean launch note—verify IFEO re-entrancy carefully!).
    - Expose status + toggle button in Settings dialog.
  - **Verify:** Enabling, launching via `Ctrl+Shift+Esc`, holding `Shift` to escape to stock Task Manager, and cleanly disabling/removing the registry key.

---

## 5. Phase 6 — Developer & Deep Inspection Tooling

*Focus: Absorb the daily developer workflows of Process Explorer, TCPView, and `netstat` while keeping zero cost on the 1 Hz tick path.*

- ⬜ **6.1 Live Ports & Socket Inspector ("Ports" Tab)**
  - **Scope:** Replace `netstat -ano` and TCPView for local dev (`EADDRINUSE` zombie servers) and network inspection.
  - **Platform/Core/UI (`ngtm-platform`, `ngtm-core`, `ngtm-ui`):**
    - Poll IPv4/IPv6 TCP + UDP tables via `GetExtendedTcpTable` (`TCP_TABLE_OWNER_PID_ALL`) and `GetExtendedUdpTable` (`UDP_TABLE_OWNER_PID`) **only when the Ports tab is active** (or invoked via CLI).
    - Display Local Address, Local Port, Remote Address, Remote Port, Protocol, State (`LISTEN`, `ESTABLISHED`, etc.), Process Name, and PID using shared `cols.rs`.
    - Add a one-click `Listening Only` filter pill, search-as-you-type (e.g., `3000` or `8080`), "Kill Owning Process", "Jump to Process", and optional cached async Reverse DNS toggle.
  - **Verify:** Opens cleanly on standard user; finds a test `TcpListener` bound to an ephemeral localhost port and resolves its exact PID.

- ⬜ **6.2 File & Folder Lock Finder (Handle Inspector)**
  - **Scope:** Answer "what process is locking this file or folder?" and optionally release it.
  - **Platform/UI (`ngtm-platform`, `ngtm-ui`):**
    - Modal/dialog (`Action::FindLock`, e.g., `Ctrl+Shift+F`) accepting pasted path, browse picker, or drag-and-drop.
    - **Fast path (standard user):** Restart Manager (`RmStartSession`, `RmRegisterResources`, `RmGetList`) for standard file locks.
    - **Deep path (worker thread, admin recommended for system processes):** Loaded modules (`CreateToolhelp32Snapshot` `TH32CS_SNAPMODULE`) + `NtQuerySystemInformation(SystemExtendedHandleInformation)` filtering file handles. **Critical safety:** Guard `NtQueryObject` / `GetFinalPathNameByHandleW` against synchronous named-pipe hangs by filtering out blocking pipe types or running queries with a bounded watchdog timeout.
    - Actions: Jump to Process, Terminate Process, and explicitly warned "Force Close Handle" (elevated child helper using `DuplicateHandle` + `DUPLICATE_CLOSE_SOURCE`).
  - **Verify:** Automated integration test creates a temp file held open by a child process, confirms Lock Finder identifies the child PID, and verifies zero deadlock on an active named pipe.

- ⬜ **6.3 Expanded Details Inspector (CWD, Env Vars + `PATH` Parser, Loaded Modules)**
  - **Scope:** Turn the existing Details page (`2.6c`/`2.c1`) into a full Process Explorer-grade inspector with selectable/copyable text.
  - **Platform/Core/UI (`ngtm-platform`, `ngtm-core`, `ngtm-ui`):**
    - Sub-tabs inside Details: `Overview` (existing live metrics + tokenized command line + CWD + Image Path), `Environment`, and `Modules (DLLs)`.
    - Read PEB environment block + CWD on demand (only for the selected PID, refreshed on selection change, not every tick). Auto-split `PATH` (and `;`-delimited vars) into a readable multi-line view flagging non-existent directories.
    - Loaded modules via `CreateToolhelp32Snapshot` / `EnumProcessModulesEx` showing Base Address, Size, Version, and Path (sortable via `cols.rs`).
    - Graceful degradation ("Requires Elevation" / "Protected Process") on `SYSTEM`/PPL targets.
  - **Verify:** Unit tests for `PATH` parsing + live test inspecting self-PID environment and modules.

- ⬜ **6.4 Threads, Wait Chain Deadlock Analysis & Opt-In Stack Traces**
  - **Scope:** Diagnose hung UIs, runaway threads, and deadlocks without attaching a debugger.
  - **Platform/UI (`ngtm-platform`, `ngtm-ui`):**
    - Add a `Threads` sub-tab in Details using per-thread data already present in the NT system process snapshot (TID, start address, priority, state/wait reason, thread CPU delta while Details is open).
    - **Wait Chain Traversal:** On-demand "Analyze Wait Chain" button calling `OpenThreadWaitChainSession` / `GetThreadWaitChain` (`advapi32`) to highlight deadlocked threads/mutexes/owning PIDs.
    - **On-Demand Stack Snapshot:** Dynamic load of `dbghelp.dll` (`StackWalk64`, `SymFromAddr`) for a selected thread; remote Microsoft symbol server download must be **off by default** and opt-in in Settings with a configurable local cache dir.
  - **Verify:** Synthetic two-thread deadlock test harness detected accurately by Wait Chain analyzer.

- ⬜ **6.5 Runtime & Subprocess Attribution (Chromium/Electron + Optional WSL2)**
  - **Scope:** Extend `2.c3`'s `svchost` clarity to modern dev workloads.
  - **Core/Platform (`ngtm-core`, `ngtm-platform`):**
    - Parse command-line flags for Chromium/Electron/WebView2 children (`--type=renderer`, `--type=gpu-process`, `--type=utility`, `--extension-process`) into concise subtitle tags in the Details/Tree views without adding per-tick command-line reads (fetch lazily when a group is expanded or cached by `(pid, create_time)`).
    - When `vmmemWSL` is present and expanded/inspected, optionally query running WSL2 distros asynchronously (zero overhead when WSL is absent).
  - **Verify:** Pure unit tests for command-line role classification; `--bench 200` confirms zero tick regression.

- ⬜ **6.6 Companion CLI (`--json`) & External Debugging Hooks**
  - **Scope:** Make NGTM scriptable and interoperable with Sysinternals/terminal workflows.
  - **App/UI (`ngtm-app`, `ngtm-ui`):**
    - Add `--json` flag to existing headless CLI modes (`--list`, `--tree`, `--ports`, `--locks <path>`, `--inspect <pid>`) using a small hand-written JSON serializer in `ngtm-core` (keeping `ngtm-core` zero-dep) so CLI runs exit fast with zero GPUI initialization.
    - Process context menu hooks: `Open File Location`, `Open Folder in Terminal`, `Copy Path / Command Line / PID`, `Create Dump File` (MiniDump / FullDump via dynamic `dbghelp.dll` `MiniDumpWriteDump`), and optional `Open in Process Monitor` if `procmon64.exe` is detected/configured.
  - **Verify:** CLI `--list --json` and `--ports --json` emit valid RFC 8259 JSON (verified by test parser) and run headless without opening a window.

---

## 6. Phase 7 — Process Control & Resident Rules Engine

*Focus: Deliver Process Lasso-style control using NGTM's already-resident tray process, with modern Windows 11 hybrid CPU and EcoQoS awareness.*

- ⬜ **7.1 First-Class Suspend & Resume**
  - **Scope:** Pause/unpause runaway compilers, debuggers, or games directly from the process list.
  - **Platform/Core/UI (`ngtm-platform`, `ngtm-core`, `ngtm-ui`):**
    - Dynamic `NtSuspendProcess` / `NtResumeProcess` from `ntdll.dll`; detect suspended state from NT thread wait-reason (`Suspended`) already available in the NT snapshot (zero extra syscalls!).
    - Visual indicator (muted row tint + `Suspended` badge/tag) and critical-process safety blocklist (`csrss.exe`, `wininit.exe`, `lsass.exe`, `smss.exe`, `dwm.exe`, self-PID).
    - Context menu + remappable shortcut + batch support.
  - **Verify:** Integration test spawns a busy-loop child, suspends it (confirms ~0% CPU + suspended badge), resumes it, and kills it cleanly.

- ⬜ **7.2 Topology-Aware Core Picker & Persistent Rules Engine (`rules.ini`)**
  - **Scope:** Persist CPU Priority, I/O Priority, Soft CPU Sets, and Hard Affinity across restarts—especially valuable on hybrid P/E-core and multi-CCD Ryzen X3D CPUs.
  - **Platform/Core/UI (`ngtm-platform`, `ngtm-core`, `ngtm-ui`):**
    - Query CPU topology once at startup via `GetSystemCpuSetInformation` / `GetLogicalProcessorInformationEx` to label Logical Cores, Physical Cores (SMT siblings), Efficiency Class (P-core vs. E-core), and L3 Cache Group (CCD0/CCD1).
    - Implement a declarative rules model in `ngtm-core` persisted to `%APPDATA%\NGTM\rules.ini`, matching by executable name, path suffix/glob, or command-line substring.
    - Supported rule actions:
      - CPU Priority Class (`SetPriorityClass`)
      - I/O Priority (`NtSetInformationProcess` `ProcessIoPriority`)
      - **Soft CPU Sets** (`SetProcessDefaultCpuSets` — default/recommended in UI as scheduler- and anti-cheat-friendly)
      - Hard Affinity (`SetProcessAffinityMask`) + one-click "Physical Cores Only (No SMT)" preset
    - Enforce rules automatically inside the **already-resident NGTM tray process** when new PIDs appear in the sampler diff (optional elevated helper or future opt-in service only if a rule targets an elevated process).
  - **Verify:** Unit tests for topology grouping and rule matching; live test launching `notepad.exe` / test child confirms saved Priority + CPU Set apply automatically within one tick.

- ⬜ **7.3 Persistent Efficiency Mode (EcoQoS) Override (Build-26100 Aware)**
  - **Scope:** Permanently block or enforce Windows 11 Efficiency Mode per executable (or process tree) to stop background browser/Discord throttling stutter.
  - **Platform/Core/UI (`ngtm-platform`, `ngtm-core`, `ngtm-ui`):**
    - **Known quirk from `PLAN.md` 2.4:** `GetProcessInformation(ProcessPowerThrottling)` readback was observed unreliable on Windows 11 build 26100. Verify readback carefully (check `PROCESS_POWER_THROTTLING_STATE` `Version` + `ControlMask`/`StateMask` AND cross-check `IDLE_PRIORITY_CLASS` + `SystemProcessInformation` / EcoQoS behavior); never display a misleading badge if readback is indeterminate—distinguish "Enforced by NGTM rule" from "OS-reported".
    - Support per-rule EcoQoS modes: `System Default`, `Force Enable`, and `Force Disable (Block EcoQoS)` (explicitly setting `ControlMask = EXECUTION_SPEED`, `StateMask = 0`, and restoring Normal priority if dropped to Idle).
    - Support periodic re-assertion for Chromium-family apps that re-apply EcoQoS when windows minimize, plus a one-click "Apply to Process Tree" action.
  - **Verify:** Live test against a background process that self-enables EcoQoS confirms NGTM clears throttling and holds priority class steady.

- ⬜ **7.4 App-Triggered Power Plans & Keep-Awake**
  - **Scope:** Automatically switch Windows power scheme and inhibit sleep while heavy workloads (builds, renders, games) are running, then revert cleanly on exit.
  - **Platform/Core (`ngtm-platform`, `ngtm-core`):**
    - Extend `rules.ini` with optional `power_plan=<guid>` (`PowerGetActiveScheme` / `PowerSetActiveScheme` via `powrprof.dll`) and `keep_awake=true` (`SetThreadExecutionState`).
    - Reference-count active triggers so overlapping watched apps restore the original power scheme only after the last watched PID exits (and restore on NGTM graceful exit).
  - **Verify:** Pure unit tests for ref-counted activation/revert transitions + crash/exit recovery.

- ⬜ **7.5 Opt-In Smart Restraint Governor & Working-Set Trim (Dry-Run First)**
  - **Scope:** Prevent background CPU hogs from starving the foreground window without blind automation.
  - **Core/Platform/UI (`ngtm-core`, `ngtm-platform`, `ngtm-ui`):**
    - **Disabled by default.** Configurable trigger (e.g., non-foreground PID exceeds X% CPU for Y consecutive seconds -> temporarily drop priority one step, never below Below Normal; immediately restore when CPU drops or window gains focus via `GetForegroundWindow`).
    - **Dry-Run Mode + Bounded Event Log:** Let users observe what the governor *would* restrain in a ring-buffered audit log before enabling enforcement.
    - **On-Demand Working-Set Trim:** Context menu action calling `EmptyWorkingSet` / `SetProcessWorkingSetSizeEx` (with tooltip noting pages move to standby/pagefile).
  - **Verify:** Pure `ngtm-core` state-machine tests proving foreground PIDs and whitelisted apps are never demoted, and Dry-Run issues zero platform mutations.

---

## 7. Phase 8 — Bounded Flight Recorder, Pluggable Sensors & Security

*Focus: High-value observability and startup control while staying strictly inside `VISION.md`'s user-mode, bounded-memory footprint.*

- ⬜ **8.1 Spike-Attributing Bounded Flight Recorder**
  - **Scope:** Upgrade `HistoryBuffer` (currently cap 120) so hovering over any past spike on Performance graphs identifies *what* caused it—even if the process already exited.
  - **Core/UI (`ngtm-core`, `ngtm-ui`):**
    - Configurable bounded ring-buffer retention (`2 min` / `15 min` / `60 min` at 1 Hz; fixed memory ceiling—no disk DB).
    - Store top-3 contributing `(Arc<str> / interned name, pid, value)` snapshots per bucket for CPU, Disk, and (post-Phase 4) Net/GPU. Use a small string interner in `ngtm-core` so 3,600 buckets stay under ~2–3 MB total RAM.
    - Add interactive hover-scrubbing crosshair + tooltip on Performance cards showing timestamp, exact metric value, and top offending processes at that second.
  - **Verify:** Unit test measuring exact heap ceiling for 3,600 buckets + `TestAppContext` hover test confirming tooltip shows an exited process's name at an earlier spike index.

- ⬜ **8.2 Live Per-File Disk Paths & Split Upload/Download Tooltips**
  - **Scope:** Surface Resource Monitor's live file-activity insight on demand (building on Phase 4's ETW foundation).
  - **Platform/UI (`ngtm-platform`, `ngtm-ui`):**
    - Add an on-demand "Disk Activity" / "File I/O" view (elevated ETW `EVENT_TRACE_FLAG_DISK_IO` / `FILE_IO`, started **only** while that panel is open and torn down on close so idle overhead stays 0%).
    - Show split Send / Receive rates simultaneously in Performance network tooltips and per-adapter cards.
    - Unelevated fallback: clean inline prompt offering one-click elevation rather than empty/broken tables.
  - **Verify:** ETW session starts on tab open and cleanly closes (`ControlTraceW` stop) on tab leave with zero leaked sessions.

- ⬜ **8.3 Pluggable User-Mode Hardware Sensor Bridge (CPU/GPU Temps, Power, Fans)**
  - **Scope:** Deliver enthusiast thermals (CPU package temp, wattage, fan RPM, GPU core/hotspot/VRAM temp) with **zero Ring 0 drivers**.
  - **Platform/Core/UI (`ngtm-platform`, `ngtm-core`, `ngtm-ui`):**
    - Define a clean `SensorSnapshot` model in `ngtm-core` and a pluggable user-mode provider list in `ngtm-platform`:
      1. **GPU Vendor Dynamic Bridges:** Dynamically `LoadLibraryW` `nvml.dll` (NVIDIA) and AMD ADLX if present on the machine—zero hard dependency, clean fallback on Intel/VM machines.
      2. **HWiNFO Shared Memory Reader (Auto-Detect / Opt-In):** Read-only `OpenFileMappingW` against `Global\HWiNFO_SENS_SM2` when HWiNFO is already running to surface CPU package temp, package power (W), effective clocks, and fan RPMs.
    - Poll sensors at a low cadence (every 2nd tick, matching `P5`) and omit unavailable fields cleanly (never display fake `0°C` readings).
  - **Verify:** Graceful no-op on systems without NVML/ADLX/HWiNFO; unit tests for shared-memory header/struct bounds validation.

- ⬜ **8.4 Customizable Multi-Tray Metrics & Detached Click-Through Mini-Graphs**
  - **Scope:** Persistent at-a-glance monitoring on single or multi-monitor desktops.
  - **Platform/UI (`ngtm-platform`, `ngtm-ui`):**
    - Extend `ngtm-shell` tray support to spawn optional secondary live metric tray icons (CPU %, RAM %, GPU Temp, CPU Temp, Net) rendered via existing code-drawn GDI bitmaps—handling `TaskbarCreated` so icons survive `explorer.exe` restarts.
    - Allow popping out a Performance card into a compact, borderless, always-on-top mini-window with configurable opacity and a **Click-Through** toggle (`WS_EX_LAYERED | WS_EX_TRANSPARENT` via HWND) controlled by hotkey/tray menu.
  - **Verify:** Tray icons re-register cleanly after simulated `TaskbarCreated` message; detached window position and opacity persist in `settings.ini`.

- ⬜ **8.5 Trust Verification, Privacy Indicators & "Autoruns-Lite" Startup Expansion**
  - **Scope:** Expand Startup and security visibility without bloating the hot path.
  - **Platform/Core/UI (`ngtm-platform`, `ngtm-core`, `ngtm-ui`):**
    - **Cached Authenticode Verification:** Low-priority background worker verifying digital signatures (`WinVerifyTrust`), cached by `(path, mtime, file_size)`—triggered lazily for visible rows or Details inspection; clearly flags unsigned binaries.
    - **Security Token & Exploit Mitigations (Details tab):** Integrity Level, Elevation status, User/SID, and `GetProcessMitigationPolicy` (ASLR, DEP, CFG).
    - **Camera & Microphone Privacy Indicator:** Lightweight read of Windows Capability Access Manager registry (`ConsentStore\webcam` & `ConsentStore\microphone` where `LastUsedTimeStop == 0`) to badge processes actively using mic/cam.
    - **Startup Manager Expansion:** Extend `1.5b` Startup page with Scheduled Tasks (logon/boot triggers via Task Scheduler COM / native query), non-Microsoft Services filter, "Jump to Registry/Folder", and reversible enable/disable (elevated helper when editing HKLM/tasks).
  - **Verify:** Signature cache prevents repeat disk reads; turning on a mic/webcam lights up the active-device indicator on the owning process.

---

## 8. Implementation Notes & Agent Scratchpad
*(Lead agent: record Windows 11 API findings, `windows-sys` feature additions, and `--bench 200` deltas here as Phase 5–8 chunks land.)*

- _Awaiting Phase 4 completion._