# NGTM — Handoff

## Current state (2026-12-10)

- **Phase:** 1 — Sampling engine. Chunks **0.2 + 1.1 done and committed** (`faf8596`).
- **Builds/tests:** `cargo build` clean; `cargo test` → **8 passed** (5 core delta-math, 2
  enumeration, 1 ui). Release bench: **221 procs, tick p50 3.01 ms / p99 3.20 ms**.
- **What exists:** workspace (`ngtm-core/platform/ui/app`); `ngtm-platform::snapshot_processes()`
  (Toolhelp32 + per-process CPU/IO counters); `ngtm-core` delta math (`cpu_pct`, `disk_mbps`) +
  tests; `ngtm.exe` CLI (`--list`, `--watch`, `--bench`).
- **Toolchain:** Rust MSVC (x86_64-pc-windows-msvc). cargo/rustc/git/cmake/node present; no .NET,
  no `cl` on PATH (rustc finds the MSVC linker itself).

## Next task (exact)

Two lead tracks, then a worker spawn:

1. **1.2 — memory column.** Add working set + private bytes per process. Try
   `GetProcessMemoryInfo` (PSAPI / `K32GetProcessMemoryInfo`) — confirm its windows-sys module +
   feature the same way 1.1 confirmed ToolHelp (grep the registry source); fall back to the NT class
   if PSAPI is awkward. Extend `ProcCounters` + the CLI columns; add a test.
2. **1.1b — NT bulk enumeration.** Replace the Toolhelp base with one
   `NtQuerySystemInformation(SystemProcessInformation)` call. **Verify the struct layout against a
   reference header first** (ReactOS `ntexapi.h`) — do not hand-lay-out blind (risks R3). Accept only
   on a measured tick-cost win over the 3.01 ms baseline.
3. **Spawn worker for 1.5** (services/startup/users) once the above is committed — new files only,
   file-scoped `git add`.

## Gotchas (learned this session)

- **windows-sys has no 0.62.** Pinned **0.61** (candidates were 0.101.0 / 0.61.x). Toolhelp32 lives
  in `Win32::System::Diagnostics::ToolHelp` (feature `Win32_System_Diagnostics_ToolHelp`), **not**
  `Win32::System::Threading`. `OpenProcess`/`GetProcessTimes`/`GetProcessIoCounters`/`IO_COUNTERS`/
  `PROCESS_QUERY_LIMITED_INFORMATION` are in `Win32::System::Threading`; `HANDLE`/`FILETIME`/
  `CloseHandle`/`INVALID_HANDLE_VALUE` in `Win32::Foundation`. To find a module/feature, grep the
  downloaded crate: `~\.cargo\registry\src\index.crates.io-*\windows-sys-0.61.2\src\Windows\...`.
- **PowerShell turns cargo stderr into NativeCommandError** → bogus `(exit code 1)` even on success.
  Judge by the output text ("Finished", "test result: ok", "error[E....]"), not `$LASTEXITCODE`.
- **The `edit` tool mis-matched on freshly-written files** (CRLF/odd diff); prefer full `write`
  rewrites for these docs, or verify exact text first.
- **Clean-room is a hard rule.** Never paste Arke source. Tokens re-derived from observation
  (docs/design-tokens.md). Keep THIRD_PARTY_LICENSES.md accurate.
- **GPUI version churn** (Phase 2): `gpui` 0.3.0 just landed; Arke pins a weekly Zed snapshot
  (`gpui-pre` 0.3.14) + patched Windows crates. Pin exact; vendor patches only if a Windows gap forces.
- **On-demand UAC** means standard-user mode may lack some data — degrade gracefully, don't error.
- Keep this file, VISION.md, PLAN.md, docs/ current at the end of every task. Commit before reporting.
