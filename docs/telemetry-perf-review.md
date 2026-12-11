# Telemetry pipeline — performance review (2026-12-11)

Owner ask (20:49 UTC): full review of the telemetry collection code for performance
improvements, with recommendations — not implementation yet.

## Method

Stage-level profiling of the live pipeline on this machine (210–211 processes, 16 cores,
release builds, 200 iterations per stage after warmup, p50/p99). Tooling: throwaway crate
`C:\Users\Joel\.openclaw\workspace\telprof` (path-deps on the repo crates; calls the public
platform entry points and replicates the per-process handle loop with parameterized
Win32 calls so candidate fixes can be A/B'd directly). Cross-checks against `--bench`
(measures `snapshot_processes()` back-to-back): 2.76–2.90 ms p50 — consistent.

## Measured breakdown (p50, ~210 procs)

Full sampler tick ≈ **3.4 ms** = enumeration (`snapshot_processes`) + system counters
(`sample_system`) + sampler-side clone/delta (~0.02 ms).

| Stage | p50 | Notes |
|---|---|---|
| `snapshot_processes` total | **2.80–2.90 ms** | == `--bench` tick cost |
| — per-proc handle extras (open + IO + priv + path) | **1.85–1.87 ms** | **65% of enumeration** |
| &nbsp;&nbsp;of which: `QueryFullProcessImageNameW` + friendly-name path | **~1.26 ms** | 43% of enumeration |
| &nbsp;&nbsp;of which: `GetProcessMemoryInfo` (private usage) | **~0.43–0.46 ms** | 15% |
| &nbsp;&nbsp;irreducible core: `OpenProcess` + `GetProcessIoCounters` + `CloseHandle` | 0.366 ms | Disk column needs it per tick |
| — NT bulk query + record walk + name allocs | ~0.93–1.0 ms | kernel copy floor + 210 name Strings |
| — `EnumWindows` visibility pass | 0.017 ms | negligible |
| `sample_system` | **0.54 ms** | |
| &nbsp;&nbsp;of which: `GetIfTable2` network table | **0.518 ms** | **96%** of system sampling |
| &nbsp;&nbsp;`GetSystemTimes` + `GlobalMemoryStatusEx` | 0.018 ms | negligible |
| `group_processes` (core, incl. name sorts) | 0.11–0.13 ms | |
| `Vec<ProcCounters>` deep clone (sampler `prev`) | 0.008 ms | negligible |

Non-additivity note: path + priv queries are super-additive (shared kernel-side memory/file
object work) — combined removal saves ~1.5 ms, slightly more than the marginals sum.

UI side (per `apply_frame`, 1 Hz): sort churn in `group_processes` comparators ~0.09 ms
(demo: lowercase-in-comparator 0.086 ms vs `sort_by_cached_key` 0.013 ms on 210 names — 7.6×);
`resort_rows` natural-clone + row String churn ~0.05–0.1 ms. Secondary, but listed.

## Findings & recommendations

### P1 — Friendly-name cache keyed by (pid, create_time). Saves ~1.26 ms/tick (37% of tick)

The NT record **already decodes `create_time` (offset 0x20) and throws it away**. Today every
tick, every process pays `OpenProcess` + `QueryFullProcessImageNameW` (2048-u16 buffer = 4 KB
alloc each) + path String + lowercased cache key + hash lookup + friendly clone — just to hit a
cache that is keyed by path and therefore unreachable without the path.

Fix: add `create_time: u64` to `ProcCounters` (NT path: from the record; Toolhelp path: from
the already-open handle's `GetProcessTimes` creation FILETIME). Platform cache
`HashMap<u32, (u64, Option<String>)>` (pid → create_time + friendly). Hit (same create_time)
→ reuse cached friendly, skip the path query entirely. Pid reuse is exact: create_time differs
→ miss → re-query. Prune against live pids each tick (bounded ~210 entries).

- Effort: small (platform-only + tests). Risk: low.
- First tick still pays full cost (cold cache) — steady state pays ~zero.
- Toolhelp fallback path: keep current behavior (rare, documented path).

### P2 — Move private-usage query to the Details page. Saves ~0.45 ms/tick (13%)

`GetProcessMemoryInfo` runs for **every** process every tick, but `private_bytes` is displayed
nowhere except the Details page — which already opens one handle per selected pid per tick for
command line + handle count (`process_details.rs`), refreshed on every sampler frame while open.

Fix: add `GetProcessMemoryInfo` to the existing Details handle path (zero extra opens, ~+0.05 ms
while the page is open, for one pid). `details.rs` reads private usage from on-demand extras
instead of the live table row. `ProcCounters.private_bytes` then stops being filled per tick on
the NT path (keep the field for the Toolhelp path or retire it during implementation).

- Effort: small (platform + details.rs + tests). Risk: low.

### P3 — Core sort churn: cached lowercase keys. Saves ~0.09 ms/tick (~3%)

`group_processes` and `tree_over_subset` sort by `display_name().to_lowercase()` **inside the
comparator** — ~2×n·log n String allocations per tick for the background block alone. Switch to
`sort_by_cached_key(|p| (p.display_name().to_lowercase(), p.pid))` (tuple key preserves the
pid tiebreak). Measured pattern: 0.086 → 0.013 ms on 210 names.

- `resort_rows_impl` is already fine (`row_key` caches the lowercase per row once).
- Effort: trivial (core + tests). Risk: trivial.

### P4 — NT buffer sizing from previous `ret_len`. Small, free.

`query_system_process_information` starts at 1 MiB zeroed every tick and discards `ret_len` on
success. Capture it; start the next buffer at the observed need (+ headroom). Removes the 1 MiB
zero-init and any doubling-probe latency. ~0.02–0.05 ms. Low priority.

### P5 — Network table (owner's call). 0.52 ms/tick (15% of tick)

`GetIfTable2` is 96% of system sampling (full MIB table alloc + walk over every interface,
including virtual adapters). The Performance page's Network card needs the data. Options:
(a) leave as is — 0.05% of one core at 1 Hz, honestly fine; (b) sample every 2nd tick and hold
(last value repeats; graph slightly steppy); (c) measure interface count and try per-interface
`GetIfEntry2`. Recommend (a) unless the tick budget ever matters again — cheapest visible
cost remaining after P1–P3.

## Measured — deliberately NOT doing (yet)

- **Sampler `prev` Vec clone → Arc sharing**: 0.008 ms. Complexity not warranted.
- **`resort_rows` natural-clone elimination**: ~0.01–0.02 ms at 1 Hz. Skip.
- **Cross-tick handle caching**: rejected — pid-reuse hazard + 210 held handles; the IO core
  is only 0.366 ms anyway.
- **ETW for per-process IO/CPU**: overkill at ~210 procs / 1 Hz; revisit only if process
  counts grow ~10× (Phase 4 territory).
- **`EnumWindows` caching/event-driven**: 0.017 ms. Skip.

## Projected after P1 + P2 + P3

Tick ≈ 3.4 → **~1.6 ms** (enumeration ~1.0–1.2 ms + system 0.54 ms + slack). Sampler-thread CPU
at 1 Hz: ~0.34% → ~0.16% of one core. Allocation churn per tick drops by ~430 Strings + ~840 KB
of path buffers. Headroom for the ≤3 ms internal target roughly doubles; idle-footprint story
improves on top of the already-passing benchmark.

## Suggested implementation order (owner: "can't do it all at once")

1. **P1** friendly-name pid+create_time cache — biggest win, platform-contained.
2. **P2** private usage on-demand — platform + Details page.
3. **P3** cached sort keys — trivial core change.
4. P4/P5 optional, after re-measuring.

Re-benchmark protocol after each chunk: `--bench 200` (tick p50/p99) + telprof stage numbers +
the 3.4 cold-start bench for the footprint/idle-CPU story. Keep `--bench` target ≤3 ms as the
guard; P1–P3 should land ~1.6 ms.
