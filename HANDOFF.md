# NGTM — Handoff

## Current state (2026-12-10)

- **Phase:** 1 — Sampling engine. Chunks **0.2, 1.1, 1.2 done and committed.**
- **Commits:** `1aeb7ad` (docs) · `faf8596` (scaffold + 1.1 spike) · `078659e` (docs) ·
  `e34b173` (1.2 memory column) · `b72d0ae` (1.5a services, worker) · `f86f7f5` (docs) ·
  `272356a` (1.1b NT spike, gated off).
- **Builds/tests:** `cargo test` → **12 passed** (6 core delta-math, 5 platform [3 windows +
  2 services], 1 ui). Release bench (221 procs): **tick p50 3.76 ms / p99 4.46 ms** — the memory
  query pushed it over the ≤3 ms target; **1.1b** (single NT call) recovers it.
- **What exists:** workspace (`ngtm-core/platform/ui/app`); `snapshot_processes()` (Toolhelp32 +
  per-process CPU/IO/memory counters); `ngtm-core` delta math (`cpu_pct`, `disk_mbps`, `mem_mib`) +
  tests; `ngtm.exe` CLI (`--list`, `--watch`, `--bench`) with a Mem column.
- **Worker:** chunk **1.5a (services)** reviewed + committed (`b72d0ae`). Session `f88dde48` is
  reusable for the next chunk (**1.5b startup apps**) via `sessions_send`.

## Next task (exact, in order)

1. **1.3 — system-wide counters** (lead): total CPU (`GetSystemTimes`), memory
   (`GlobalMemoryStatusEx`), system disk + network (`GetIfTable2`/iphlpapi). Feeds the Performance tab.
2. **1.4 — sampler thread + process tree** (lead): adaptive tick, ring-buffer history, Apps-vs-
   Background grouping. Feeds the Processes/Performance tabs.
3. **Phase 2 UI** (lead): GPUI window + Arke-style tokens (2.1/2.2), then the pages.
4. **1.1b — NT bulk enumeration: BLOCKED.** The canonical struct does not verify on build 26100
   (chain-walk strides implausible; commit `272356a`, tests `#[ignore]`d). Revisit only with a
   build-26100-verified struct definition. Do NOT hand-lay-out blind (R3).
5. **1.5b/1.5c — startup apps / users** (worker, reuse `f88dde48`) at a clean separation point.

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
