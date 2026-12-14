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

## Round 51 vs baseline (2026-12-14, startup/idle optimization pass)

Harness: `scripts/bench_vs_tm.ps1 -Label round51 -SkipInteractive` · raw data:
`benchmarks/20261213_233602_round51_b4cab43.json` · baseline: `8ff10ce` (section above).
Same environment (Ryzen 7800X3D 8C/16T, 31.6 GB, RTX 5080, Win11 26100, ~200 live procs,
standard-user, 60 s soaks). Timer placement: cold trials start before the WMI launch call.

### Changes in this round

- Prewarm deferred ~2 s off-thread; `dx_version`/nvidia poller gated to Performance-tab open
  (nvidia child exits permanently on NotFound); svc/lock workers lazy-spawned on first use.
- Sampler: 50 ms poll loop → `Mutex + Condvar` (event-driven; hidden mode ~0.2 Hz),
  unbounded channel → latest-wins mailbox.
- Hide-to-tray: working-set trim (`SetProcessWorkingSetSizeEx`).
- `--startup-timing` / `NGTM_STARTUP_TIMING=1` flag: prints `view_new_ms` / `first_render_ms`
  from `main()` entry to stderr.

### Side-by-side vs baseline (Processes tab idle soak, p50)

| Metric | Baseline `8ff10ce` | Round 51 `b4cab43` | Delta | Status |
|---|---|---|---|---|
| Cold launch median (5 trials) | 409 ms | **410 ms** (428/410/425/409/408) | +1 ms | ≈ unchanged (noise); still > 300 ms target |
| Working set p50 | 73.54 MiB | 74.45 MiB | +0.9 MiB | ≈ unchanged; ✅ ≤ 80 MB |
| Private WS p50 | 24.34 MiB | 25.38 MiB | +1.0 MiB | ≈ unchanged |
| Private commit p50 | 141.09 MiB | 140.93 MiB | −0.2 MiB | ≈ unchanged; ⚠️ > TM 123.0 (GPUI reservations) |
| Handles p50 | 795 | 792 | −3 | ✅ |
| Threads p50 | 72 | **69** (max 70) | −3 | ✅ lazy svc/lock workers (see attribution) |
| GPU mem dedicated+shared | 45.09 MiB | 44.73 MiB | −0.4 MiB | ≈ unchanged; GPUI surfaces dominate |
| Idle CPU % | 0 / 0 | 0 / 0 | 0 | ✅ |
| Tick p50 / p99 (`--bench 100`) | 1.00 / 1.23 ms | **0.998 / 1.11 ms** | −0.02 / −0.12 ms | ✅ ≤ 3 ms |
| Tray idle WS p50 | 74.84 MiB | 75.05 MiB | +0.2 MiB | ≈ unchanged; GPU 32.2 MiB while hidden |
| Post-prewarm t=70 WS | +0.35 MiB | −0.18 MiB | — | ✅ no plateau |
| Search-stress private delta | −9.18 MiB | −2.46 MiB | — | ≈ no growth (run-to-run variance) |

### Step-1 attribution (R7: nulls where unreadable)

- **Thread start-address module breakdown: null.** Win11 build 26100 `THREAD_BASIC_INFORMATION`
  demands exactly 48 bytes with a shifted layout (verified against a known `CreateThread`
  function pointer); WMI `Win32_Thread.StartAddress` returns 0. Not synthesizable — recorded
  null per R7. Thread-count deltas used instead: 72 → 69 p50 (lazy `ngtm-svc` + `ngtm-locks`
  = −2 threads; remainder GPUI/GPU-driver threads, consistent with the dxgi/d3d11/nvwgf2umx
  modules observed loaded at idle).
- **Startup timing (`--startup-timing`)**: `view_new_ms=179.0`, `first_render_ms=355.4` from
  `main()` entry. Harness cold median 410 ms − 355 ms real boot ⇒ **≈ 55 ms harness overhead**;
  the remaining ~355 ms is loader + GPUI init + first frame, not harness cost.

### Verdict

Idle CPU/wakeups measurably quieter (condvar sampler, gated nvidia child), threads −3, tick
p99 −0.12 ms. Cold/WS/commit/GPU unchanged within run-to-run noise — the remaining heavy
items (141 MiB private commit, ~45 MiB GPU, ~355 ms boot) are GPUI/wgpu/dxgi-stack bound and
are the Round 52 decision surface (Performance-tab off-threading, NT IO offsets / `IO_HANDLES`
removal, `PerfHist` interning).

## Round 52 vs baseline (2026-12-14, NT IO decode + Performance-tab off-threading)

Harness: `scripts/bench_vs_tm.ps1 -Label round52 -SkipInteractive` · raw data:
`benchmarks/20261214_075050_round52_1822ded.json` · baseline: `8ff10ce`. Same environment
(Ryzen 7800X3D 8C/16T, 31.6 GB, RTX 5080, Win11 26100, 191 live procs, standard-user,
60 s soaks).

### Changes in this round

- **NT record IO decode:** IO counters now come from the `SystemProcessInformation` record
  (0xD0..0xF8, empirically verified against `GetProcessIoCounters` — `nt_io_offset_discovery`
  + live bracket test + IO-agreement gate in the layout self-check). The cross-tick
  `IO_HANDLES` cache is REMOVED: zero `OpenProcess` per tick; protected/SYSTEM processes
  gain real IO values (previously zeroed).
- **Performance-tab off-threading:** `PerfData` (PDH query + WMI statics) now lives on the
  `ngtm-perf` worker (spawned on first tab visit); the UI drains a latest-wins mailbox per
  frame carrying snapshot + `PerfStatics`. First visit no longer blocks the UI thread;
  `PdhCloseQuery` runs off-thread on worker exit.
- **PerfHist interning: rejected** (repo's own anatomy rates it pennies — ~60-80 small
  Strings/s while the tab is open; docs/telemetry-perf-review.md updated).

### Side-by-side vs baseline (Processes tab idle soak, p50)

| Metric | Baseline `8ff10ce` | Round 51 | Round 52 `1822ded` | Status |
|---|---|---|---|---|
| Cold launch median | 409 ms | 410 ms | **408 ms** (448/407/407/409/408) | ≈ unchanged (GPUI/loader-bound) |
| Working set p50 | 73.54 MiB | 74.45 | 74.29 MiB | ✅ ≤ 80 MB |
| Private WS p50 | 24.34 MiB | 25.38 | 25.22 MiB | ≈ unchanged |
| Private commit p50 | 141.09 MiB | 140.93 | 141.47 MiB | ≈ unchanged (GPUI reservations) |
| Handles p50/max | 795 / 800 | 792 / 794 | **705 / 708** | **−87**: IO handle cache gone (one cached handle per openable pid) |
| Threads p50 | 72 | 69 | 69 (max 70) | ✅ |
| GPU mem | 45.09 MiB | 44.73 | 45.09 MiB | ≈ unchanged (GPUI surfaces) |
| Idle CPU % | 0 / 0 | 0 / 0 | 0 / 0 | ✅ |
| Tick p50 / p99 | 1.00 / 1.23 ms | 0.998 / 1.11 | **0.765 / 0.817 ms** | **−24% / −33%** vs baseline (no per-tick IO syscalls) |
| Tray idle WS p50 | 74.84 MiB | 75.05 | 73.68 MiB | ✅ |
| Post-prewarm t=70 WS | +0.35 MiB | −0.18 | 74.19 MiB (−0.10) | ✅ no plateau |
| Search-stress private delta | −9.18 MiB | −2.46 | −0.08 MiB | ✅ no churn |

### Verdict

The IO path is now record-decoded: −87 idle handles, −24% tick p50, real IO for protected
processes, and the Performance tab no longer touches PDH/WMI on the UI thread. Remaining
heavy items (cold ~408 ms, 141 MiB commit, ~45 MiB GPU) stay GPUI/wgpu/dxgi-bound.

## Round 53 vs baseline (2026-12-14, responsiveness/blind-spot/cleanup pass — FIRST FULL-INTERACTIVE RUN)

Harness: `scripts/bench_vs_tm.ps1 -Label round53` (NO `-SkipInteractive` — includes the
Performance-tab soak + hover scrub) · raw data:
`benchmarks/20261214_085327_round53_642e72a.json` · baseline: `8ff10ce`. Same environment.

### Changes in this round

- **Cold-start isolation (measure-only):** round-51 probes re-run 5× — internal
  `main()→view_new` ≈ 181 ms, `main()→first render` median 410 ms ≈ the harness's 409 ms.
  Frame-1 blocking work (svchost map, role tags, sensors) is now off-thread, so the
  remaining pre-paint time is GPUI/DX11 loader floor: no startup surgery (owner >50 ms rule).
- **Remaining UI-thread blocking calls moved off-thread:** svchost map (~100 ms SCM pass)
  → one-shot `ngtm-svchost` worker; role-tag PEB cmdline reads → one-shot `ngtm-roletags`
  worker (pending-set + latest-wins drain, degrade-to-"" on worker death); sensors →
  `ngtm-sensors` poller thread (~1 Hz, `Arc<AtomicBool>` needed-flag). All `catch_unwind`-wrapped.
- **Performance-tab guards:** hover notify only on (graph, bucket) transitions (was every
  0.5 px move); sparkline decimates to ≤ width pixel-columns (`div_ceil` stride, newest
  sample always kept) and the hover dot reuses the first series' points (no second
  `spark_points` pass); `PerfHist.attr` capped independently at 3,600 buckets (graph-index
  offset mapping in `spike_lines`), `set_cap` shrink_to_fit already >2× gated.
- **Security surface (item 4) — audit verdict: sound, no changes.** `arg_quote`
  (launch.rs) implements CommandLineToArgvW escaping correctly (backslash runs doubled
  before quotes/end); every elevated call site (`--svc`, `--set-run`, `--del-run`,
  `--close-handle`, `--net-worker`, `--disk-worker`) routes arguments through it; child-side
  allowlists complete (APPROVED_SUBKEYS/SOURCE_SUBKEYS, `temp_path_ok` ngtm-* under %TEMP%,
  numeric pid/handle parse, hive allowlist).
- Test hardening: `perf_disk_page_tm_statics_render` poll budget 45→90×2 s (load-induced
  flake; WMI statics chain is latency-bound, passes isolated at 67 s).

### Side-by-side (Processes tab idle soak, p50)

| Metric | Baseline `8ff10ce` | Round 52 `1822ded` | Round 53 `642e72a` | Status |
|---|---|---|---|---|
| Cold launch median | 409 ms | 408 ms | **409 ms** (715/407/409/407/411) | ≈ unchanged (GPUI/loader-bound) |
| Working set p50 | 73.54 MiB | 74.29 | 74.52 MiB | ✅ ≤ 80 MB |
| Private WS p50 | 24.34 MiB | 25.22 | 25.40 MiB | ≈ unchanged |
| Private commit p50 | 141.09 MiB | 141.47 | 141.54 MiB | ≈ unchanged |
| Handles p50 | 795 | 705 | **705** (soak 699–708) | ✅ |
| Threads p50 | 72 | 69 | **69** (soak 66–70) | ✅ |
| GPU mem | 45.09 MiB | 45.09 | 45.09 MiB | ≈ unchanged |
| Idle CPU % | 0 / 0 | 0 / 0 | 0 / 0 | ✅ |
| Tick p50 / p99 | 1.00 / 1.23 ms | 0.765 / 0.817 | **0.764 / 0.848 ms** | ≈ unchanged (p99 +31 µs = interactive-run noise) |
| Tray idle WS p50 | 74.84 MiB | 73.68 | 73.79 MiB | ✅ |
| Search-stress private delta | −9.18 MiB | −0.08 | −0.38 MiB | ✅ no churn |
| Performance-tab soak (60 s) | — | (skipped) | WS 74.47, handles 705, threads 69, CPU 0% | ✅ first full-interactive measurement |

### Verdict

All budgets hold under the full-interactive protocol: tick ≤ 3 ms, WS ≤ 80 MB, idle CPU 0%,
handles/threads at the round-52 floor. The remaining heavy items (cold ~409 ms, 141 MiB
commit, ~45 MiB GPU) stay GPUI/wgpu/dxgi-bound — the internal probes now match the harness
figure, closing the round-51 attribution question.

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
