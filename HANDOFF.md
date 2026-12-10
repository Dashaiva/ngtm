# NGTM — Handoff

## Current state (2026-12-10)

- **Phase:** 1 — Sampling engine. Chunks **0.2, 1.1, 1.2 done and committed.**
- **Commits:** `1aeb7ad` (docs) · `faf8596` (scaffold + 1.1 spike) · `078659e` (docs) ·
  `e34b173` (1.2 memory column) · `b72d0ae` (1.5a services, worker) · `f86f7f5` (docs) ·
  `272356a` (1.1b NT spike, gated off) · `3fa5129` (docs) · `1ddf8b1` (1.3 system counters) ·
  `48e43ee` (1.4a tree + grouping) · `2ef9f22` (docs) · `8dd20fc` (1.5b startup apps, worker) ·
  `25975f1` (1.4b sampler) · `a8ff6b4` (docs) · `13dd68a` (1.5c sessions, worker).
- **Builds/tests:** `cargo test` → **33 passed, 2 ignored** (15 core, 17 platform, 1 ui). Release bench
  (220–225 procs, Toolhelp + EnumWindows): **tick p50 ~3.5–3.8 ms / p99 ~3.9–4.2 ms**. Session
  lookups are on-demand (per-tick ProcessIdToSessionId cost ~0.5 ms — rejected in 1.5c review).
  The NT bulk path (1.1b) that would cut this is **blocked** on a build-26100-verified struct
  (R3); Toolhelp is primary.
- **What exists:** workspace (`ngtm-core/platform/ui/app`); `snapshot_processes()` (Toolhelp32 +
  per-process CPU/IO/memory counters + EnumWindows visibility); `sample_system()` (CPU/mem/network);
  `list_services()`/start/stop; `list_startup_apps()`; `list_sessions()` + `session_of_pid()`;
  `Sampler` (adaptive tick + ring-buffer history); `ngtm-core` delta math + process tree/grouping;
  `ngtm.exe` CLI (`--list`, `--watch`, `--bench`, `--sys`, `--tree`, `--hist`).
- **Phase 2 prep:** GPUI spike done (scratch/gpui-spike): `gpui` 0.3.0 + `gpui_platform` 0.3.0 build
  clean on Win11 x64; D3D11 renderer; release exe 11.8 MB before app code. Bootstrap pattern:
  `gpui_platform::application().run(|cx| { cx.open_window(WindowOptions{..}, init); cx.activate(true); })`.
- **Worker:** chunk **1.5a (services)** reviewed + committed (`b72d0ae`). Session `f88dde48` is
  reusable for the next chunk (**1.5b startup apps**) via `sessions_send`.

## Next task (exact, in order)

1. **Phase 2 UI — 2.1 GPUI window bootstrap + footprint gate** (lead, now): add `gpui` 0.3.0 +
   `gpui_platform` 0.3.0 to ngtm-ui/ngtm-app, open a window, wire the Sampler into it, record idle
   RAM/CPU + exe size. Then 2.2 tokens/widgets, 2.3 Processes page.
2. **1.1b — NT bulk enumeration: BLOCKED.** The canonical struct does not verify on build 26100
   (chain-walk strides implausible; commit `272356a`, tests `#[ignore]`d). Revisit only with a
   build-26100-verified struct definition. Do NOT hand-lay-out blind (R3).
3. All Phase 1 data chunks (1.1–1.5c) are merged; no worker chunks are queued.

## Gotchas (learned this session)

- **windows-sys has no 0.62.** Pinned **0.61**. Module map (verified by grepping the registry src):
  - Toolhelp32 → `Win32::System::Diagnostics::ToolHelp` (feature `Win32_System_Diagnostics_ToolHelp`)
  - `GetProcessTimes`/`GetProcessIoCounters`/`OpenProcess`/`IO_COUNTERS` → `Win32::System::Threading`
  - `GetProcessMemoryInfo`/`PROCESS_MEMORY_COUNTERS{,_EX}` → `Win32::System::ProcessStatus` (psapi)
  - `HANDLE`/`FILETIME`/`CloseHandle`/`INVALID_HANDLE_VALUE` → `Win32::Foundation`
  - To find any symbol: grep `~\.cargo\registry\src\index.crates.io-*\windows-sys-0.61.2\src\Windows`.
- **`PROCESS_MEMORY_COUNTERS` has no `PrivateUsage`** — it's on `PROCESS_MEMORY_COUNTERS_EX`.
  `GetProcessMemoryInfo` is typed to the base struct; pass an `_EX` buffer (cb = EX size) cast to
  `*mut PROCESS_MEMORY_COUNTERS` (prefix-compatible layouts) to also get `PrivateUsage`.
- **`GetProcessMemoryInfo` works with a `PROCESS_QUERY_LIMITED_INFORMATION` handle** (test proves it).
- **SCM paging termination (worker's hard-won lesson):** after a *successful*
  `EnumServicesStatusExW`, a **zero resume handle means "that was the last page"** — passing 0 back
  restarts enumeration from the beginning (infinite loop, observed empirically). On a failed
  MORE_DATA call, reset the resume handle to 0 and grow the buffer. Read `GetLastError` immediately
  after the call — any intervening Win32 call (even an `eprintln!`) clobbers it. Running kernel
  drivers legitimately report `dwProcessId == 0`.
- **NT `SYSTEM_PROCESS_INFORMATION` layout is INVALID on build 26100** (Win11 24H2): the canonical
  offsets do not produce a sane record chain (implausible `NextEntryOffset` strides, e.g. 0x1170 then
  0x7a80). The NT bulk path is gated off (`272356a`); Toolhelp is primary. Do NOT re-enable NT
  without a build-26100-verified struct layout.
- **PowerShell reports a bogus exit-1 on cargo stderr** — judge by output text, not `$LASTEXITCODE`.
- **Clean-room is a hard rule.** Never paste Arke source. Tokens re-derived from observation.
- **GPUI version churn** (Phase 2): `gpui` 0.3.0 just landed; Arke pins a weekly Zed snapshot
  (`gpui-pre` 0.3.14) + patched Windows crates. Pin exact; vendor patches only if a Windows gap forces.
- Keep this file, VISION.md, PLAN.md, docs/ current at the end of every task. Commit before reporting.
