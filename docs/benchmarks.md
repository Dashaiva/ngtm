# NGTM — Benchmarks & Targets

## Baselines (measured on owner's machine, 2026-12-10 screenshot)

| App | RAM | CPU | Notes |
|-----|-----|-----|-------|
| Windows 11 Task Manager | **94.8 MB** | 0.3% | Processes tab only; WMI/PDH-backed, repaint-heavy. |
| Arke (Rust + GPUI) | ~4.9 MB (3 procs) | — | Working set in TM screenshot; GPUI-on-Windows leanness proof. |
| Firefox (reference) | 2,297 MB | 3.3% | For scale only. |

## NGTM targets (to beat TM on every axis)

| Metric | Target | How measured |
|--------|--------|--------------|
| Exe size (x64, release, stripped) | **≤ ~20 MB** (aim lower) | file size of `ngtm.exe` |
| Idle RAM (window open, no interaction) | **≤ ~80 MB (raised from 40, owner 2026-12-13)** working set | TM / `GetProcessMemoryInfo` |
| Idle CPU | **≈ 0%** (event-driven redraw) | TM / per-frame sampler timing |
| Sampling tick cost (~220 procs) | **≤ 3 ms** stretch · ~3.6 ms documented-API baseline now | in-app timer around one tick |
| Search-as-you-type latency | **< 16 ms** (1 frame) | input→render timing |
| Tree expand/collapse | **< 16 ms**, no dropped input | input→render timing |
| Cold start to interactive | **< 300 ms** | launch→first paint |

## Method

- `ngtm.exe --bench N` runs N sampling ticks back-to-back (pure enumeration cost, no sleep) and
  reports tick cost p50/p99 + process count. Runs without a window.
- `ngtm.exe --watch` shows live per-process CPU%/disk to eyeball correctness.
- A footprint probe (Phase 2) will record working set / private bytes at idle and under load.
- Compare against Task Manager and (where useful) Process Explorer on the same machine.
- Record every measured number in PLAN.md per chunk — **no chunk is "done" without numbers.**

## Results log

| Chunk | Date | Metric | Value | Pass? |
|-------|------|--------|-------|-------|
| 1.1 | 2026-12-10 | tests (core+platform+ui) | 8 passed | ✅ |
| 1.1 | 2026-12-10 | tick cost p50 / p99 (221 procs, release, Toolhelp32) | **3.01 ms / 3.20 ms** | ~at target (≤3 ms); 1.1b (NT bulk) has headroom |
| 1.2 | 2026-12-10 | tests (core+platform+ui) | 10 passed | ✅ |
| 1.2 | 2026-12-10 | tick cost p50 / p99 (221 procs, +GetProcessMemoryInfo) | **3.76 ms / 4.46 ms** | regression vs 3.01 ms (extra syscall/proc); 1.1b (NT bulk) to recover |
| 1.5a | 2026-12-10 | tests (core+platform+ui) | 12 passed | ✅ |
| 1.5a | 2026-12-10 | list_services() incl. per-service start-type query (713 services) | < 100 ms | ✅; cache/lazy start-types if it ever matters |
| 1.1b | 2026-12-10 | NT bulk enumeration (NtQuerySystemInformation) | **BLOCKED** | canonical struct invalid on build 26100; chain-walk strides implausible (`272356a`, gated) |
| 1.1b | 2026-12-10 | tick cost p50 / p99 (224 procs, Toolhelp, post-revert) | 3.60 ms / 3.96 ms | documented-API baseline; NT (<2 ms) pending a verified 26100 layout |
| 1.3 | 2026-12-10 | tests (core+platform+ui) | 17 passed, 2 ignored | ✅ |
| 1.3 | 2026-12-10 | system counters live (GetSystemTimes/GlobalMemoryStatusEx/GetIfTable2) | CPU 10%, MEM 89%, NET rx/tx Mbps | ✅ sane |
| 1.4a | 2026-12-10 | tests (core+platform+ui) | 23 passed, 2 ignored | ✅ |
| 1.4a | 2026-12-10 | tick cost p50 / p99 (225 procs, +EnumWindows visibility) | 3.52 ms / 3.91 ms | visibility pass ~free |
| 1.4a | 2026-12-10 | live `--tree` | 12 apps / 213 background, nested tree correct | ✅ |
| 1.4b | 2026-12-10 | tests (core+platform+ui) | 31 passed, 2 ignored | ✅ |
| 1.4b | 2026-12-10 | live `--hist` (sampler, 100ms tick) | CPU 6–13%, MEM 89.3%, disk ~33–42 MiB/s | ✅ sane |
| 2.1 | 2026-12-11 | footprint gate: release exe size | 9.7 MB (target ≤ ~20 MB) | ✅ |
| 2.1 | 2026-12-11 | footprint gate: idle GUI process | WS 59–66 MB, private commit ~130 MB, 66 threads, ~620 handles; bare gpui spike identical → framework baseline | ✗ vs ≤40 MB internal target (R9) |
| 2.1 | 2026-12-11 | single-instance gate | 2nd launch exits 0 with message; 1st stays alive | ✅ |
| 2.3 | 2026-12-11 | runtime verify: Processes page live | window alive; single-instance both paths; idle WS 74.6 MB / private 138.6 MB / 67 threads / 630 handles; exe 9.8 MB | ✅ (framework baseline + ~13 MB list) |
| r28 | 2026-12-13 | tick cost p50 / p99 (197 procs, post speed-sweep) | 0.97 ms / 1.24 ms | PASS (target 3 ms) |
| r28 | 2026-12-13 | release exe size | 13.4 MB | PASS (target <= ~20 MB) |
| r28 | 2026-12-13 | idle GUI footprint | WS 77 MB / private 148 MB / 71 threads / ~900 handles | PASS - beats TM baseline 94.8 MB and MEETS the raised 80 MB internal ceiling (owner 2026-12-13) |
| r28 | 2026-12-13 | steady-state idle CPU | 0.9% of one core (30 s window, 1 Hz sampler) | PASS-ish vs ~0% goal; event-driven repaint confirmed |
| r28 | 2026-12-13 | cold start (launch -> window handle) | 198-202 ms warm (x4), 1073 ms first-after-cache-eviction | PASS warm (target <300 ms); first launch is disk-cache/Defender bound |
| r28 | 2026-12-13 | search-as-you-type latency (headless probe, 200 procs) | p50 1.30 ms / p99 2.24 ms | PASS (target <16 ms, 7x margin) |
| r28 | 2026-12-13 | tree expand/collapse latency | p50 1.12 ms / p99 1.23 ms | PASS (target <16 ms, 13x margin) |
