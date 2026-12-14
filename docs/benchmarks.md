# NGTM — Benchmarks & Targets

## Automated baseline vs Windows 11 Task Manager (2026-12-13, pre-optimization)

Harness: `scripts/bench_vs_tm.ps1` · raw data: `benchmarks/20261213_230159_baseline_8ff10ce.json`

### Environment

| | |
|---|---|
| Commit | `8ff10ce` (round 49) |
| ngtm.exe | 15.08 MiB (release, x64) |
| OS | Windows 11 build 26100 |
| CPU | AMD Ryzen 7 7800X3D (8C/16T) |
| RAM | 31.6 GB |
| GPU | NVIDIA GeForce RTX 5080 |
| Live processes at test | 201 |
| Elevation | script NOT elevated; both apps standard-user (NGTM launched via WMI, standard token) |
| Soak | 60 s per scenario, 1 Hz sampling, 5 s settle |

### Side-by-side (Processes tab idle soak, p50 / max)

| Metric | NGTM | Win11 TM | Delta (TM−NGTM) | Budget status |
|---|---|---|---|---|
| Working set (p50) | **73.54 MiB** | 163.31 MiB | −89.77 MiB (−55%) | ✅ ≤ 80 MB (max 75.72 ✅) |
| Working set (max) | 75.72 MiB | 173.50 MiB | — | ✅ |
| Private WS (p50) | 24.34 MiB | 71.32 MiB | −46.98 MiB | ✅ |
| Private commit (p50) | 141.09 MiB | 122.16 MiB | **+18.93 MiB** | ⚠️ NGTM higher — see notes |
| Idle CPU % (whole-machine normalized) | 0 | 0 | 0 | ✅ ~0% idle |
| Handles (p50/max) | 795 / 800 | 1122 / 1128 | −327 | ✅ |
| Threads (p50) | 72 | 49 | **+23** | ⚠️ worker threads — see notes |
| GPU mem dedicated+shared | 45.09 MiB | 18.87 MiB | **+26.2 MiB** | ⚠️ GPUI surfaces — see notes |
| Context switches/s | n/a | n/a | — | PDH Thread set corrupt on host (notes) |
| IO bytes/s | ~0 | ~0 | — | idle |

### Cold launch (5 trials, process-create → visible window)

`437, 409, 408, 421, 409 ms` — **median 409 ms**. ⚠️ over the < 300 ms target (pre-optimization baseline; this is the number to beat).

### Tray/minimized idle soak (60 s)

| Metric | NGTM | Win11 TM |
|---|---|---|
| WS p50/max | 74.84 / 75.37 MiB | 163.85 / 163.89 MiB |
| Private WS p50 | 25.61 MiB | 72.07 MiB |
| CPU % | 0 | 0 |
| Handles p50 | 788 | 1117 |
| Threads p50 | 71 | 49 |
| Child spawns observed | 0 | 0 |

No CPU or memory drift while hidden — the idle path is genuinely quiet.

### NGTM post-prewarm snapshot (t = 70 s)

WS 73.89 MiB vs 73.54 MiB at t = 60 s → **+0.35 MiB** after the ~60 s disk-statics WMI
prewarm completes. No post-prewarm leak plateau.

### Search & scroll stress (15 s, NGTM only — TM has no search UI)

Private bytes 149.84 → 140.66 MiB (**−9.18 MiB** after `svchost` → clear → `chrome` +
20 wheel notches; filter churn released caches, no growth). Avg CPU 0%; per-second peak
not captured (null — counter read failed mid-loop, R6).

### Internal micro-bench (`--bench 100`, 202 procs)

**p50 = 1.00 ms, p99 = 1.23 ms** vs ≤ 3 ms target. ✅ 3× headroom.

### Notes / flagged items

1. **Cold start 409 ms > 300 ms target** — measured from process creation; optimization
   target for a future round (this baseline exists to be beaten).
2. **NGTM private commit (141 MiB) > TM (122 MiB)** while working set is half — reserved
   but untouched heap pages. Candidate: audit allocator arenas/reservations.
3. **NGTM threads 72 vs TM 49** — worker pool (ETW children, icon/disk/net workers,
   governor). Flagged, not yet a budget breach.
4. **NGTM GPU 45 MiB vs TM 18.9 MiB** — GPUI render surfaces + icon bitmaps on GPU.
5. **Context switches unreadable**: the PDH `\Thread(*)` counter set returns invalid-data
   errors on this host (corrupt counter set). Recorded null per R6 — do not synthesize.
6. **CPU% is whole-machine normalized** (16 logical CPUs): both apps round to 0 at idle;
   single-core figures would be ~0.1–0.3%.
7. **Performance-tab scenario skipped** in this run (`-SkipInteractive`). Run without the
   flag for the interactive soak + hover pass.
8. TM working-set max (173.5 MiB) is an early transient; p50 is the stable figure.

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
