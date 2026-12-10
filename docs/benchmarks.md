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
| Idle RAM (window open, no interaction) | **≤ ~40 MB** working set | TM / `GetProcessMemoryInfo` |
| Idle CPU | **≈ 0%** (event-driven redraw) | TM / per-frame sampler timing |
| Sampling tick cost (~400 procs) | **≤ 3 ms** | in-app timer around one tick |
| Search-as-you-type latency | **< 16 ms** (1 frame) | input→render timing |
| Tree expand/collapse | **< 16 ms**, no dropped input | input→render timing |
| Cold start to interactive | **< 300 ms** | launch→first paint |

## Method

- A `ngtm-bench` example/CLI runs N sampling ticks headless and reports tick cost distribution
  (p50/p99) + process count. Runs without a window.
- A footprint probe records working set / private bytes at idle and under load.
- Compare against Task Manager and (where useful) Process Explorer on the same machine.
- Record every measured number in PLAN.md per chunk — **no chunk is "done" without numbers.**

## Results log

_(fill in as chunks land)_

| Chunk | Date | Metric | Value | Pass? |
|-------|------|--------|-------|-------|
| — | — | — | — | — |
