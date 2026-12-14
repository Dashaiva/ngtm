# NGTM Code Review Brief

**For:** an external reviewer agent (human or AI) auditing this codebase for improvements and feedback.
**Repo:** `C:\Users\Joel\.openclaw\workspace\ngtm` — Rust workspace, 4 crates, ~40k lines.
**Date prepared:** 2026-02-14 (round 46).

---

## 1. What this is

NGTM is a Windows task-manager replacement: full Task Manager functionality (processes,
performance, startup, services, users, ports, details) plus extra tooling (lock finder,
window picker, smart restraint, tray metrics), built in Rust with a GPU-rendered UI (gpui 0.3)
that samples the system through native NT/Win32 APIs. Target: Windows 10 21H2+ / Windows 11,
x64 only. Current version 1.0.0 (tag `v1.0.0`).

## 2. How to build / test / run (verified commands)

```powershell
cargo build --release                 # exe at target\release\ngtm.exe (windows subsystem, no console)
cargo test -p ngtm-core --lib         # 61 tests, hermetic
cargo test -p ngtm-platform --lib     # ~146 tests + 18 ignored live-Win32 probes
cargo test -p ngtm-ui --lib           # ~256 tests (gpui headless input simulation harness)
cargo test -p ngtm-app                # 4 lib + 4 cli_json
cargo bench-ish: target\release\ngtm.exe --bench 50   # tick cost p50/p99 (target <= 3 ms)
```

Headless CLI modes for diagnostics: `--list`, `--tree`, `--ports`, `--locks <path>`,
`--inspect <pid>`, `--watch`, `--sys`, `--hist`, all with `--json` (RFC 8259).
UI tests drive real gpui input (`simulate_mouse_down`, `simulate_keystroke`) against a
900x600 test window — "it compiles" is never accepted as evidence here.

## 3. Architecture map

| Crate | Lines | Role |
|---|---|---|
| `ngtm-core` | ~2.7k | Zero-dependency pure logic: process grouping (apps/background/tree), CPU/mem/net/disk counter math, JSON string escaping, formatting. Fully unit-tested, no Win32. |
| `ngtm-platform` | ~15.3k | All OS interaction: process/thread sampling (NT native APIs where possible), services (SCM), startup entries (Run keys + StartupApproved), lock finder (RM + handle scan), ETW net/disk workers (on-demand UAC children), tray shell (hotkey Ctrl+Alt+T, tray icon, menu), window picker. |
| `ngtm-ui` | ~21.5k | gpui 0.3 app: `processes.rs` (~14k, the whole UI in one view struct + layered dialogs), `settings.rs` (INI persistence), `widgets.rs` (top bar, pills, icons), `startup.rs` (UI startup page). |
| `ngtm-app` | ~0.7k | Entry point: single-instance mutex, CLI mode dispatch, elevated-child modes (`--svc`, `--net-worker`, `--disk-worker`, `--set-run`, `--del-run`, `--close-handle`). |

Data flow: sampler thread (platform) -> ring-buffer frames -> UI tick (~1 Hz redraw, <= 3 ms
budget) -> gpui render. On-demand UAC children stream net/disk detail to files for the parent.

## 4. Hard invariants (review against these)

- **R6 graceful degradation everywhere:** every Win32/ETW/registry call has a fallback path;
  failures degrade the feature, never crash or block the UI. Check for unwraps/panics on
  fallible OS calls, and for error paths that silently pretend success.
- **R7 never fake values:** no synthesized metrics, no placeholder data presented as real.
  If a value can't be obtained, it must be absent, not invented.
- **Budgets:** RAM <= 80 MB working set; UI tick <= 3 ms; no blocking I/O on the UI thread
  (the ~60 s disk-statics WMI chain is pre-warmed off-thread at startup — see `ui()` in main.rs).
- **Hermetic tests:** UI/platform tests use temp dirs and test-only registry subkeys; live
  Win32 probes are `#[ignore]`d. Flag any test that touches the real system.
- **Clean-room rule:** no third-party app source (e.g. Arke) may appear in this repo; designs
  are re-derived from observation. `THIRD_PARTY_LICENSES.md` must stay accurate.
- **Security surface:** on-demand UAC elevation for service/net/disk/handle actions — review
  argument passing to elevated children (`--svc`, `--net-worker`, etc.) for injection and
  path-trust issues; registry writes (HKCU Run for autostart) for correctness.

## 5. Known quirks worth knowing (don't "fix" these as bugs)

- gpui 0.3 has no native click-to-focus; focus is modeled manually (`view_focused`,
  `pill_focused`). Mouse listeners bubble innermost-first; `cx.stop_propagation()` is used
  deliberately in the top bar. One click can hit a dismiss layer AND the element beneath.
- `on_hover` fires once per element per state change (div.rs); tooltips use a 400 ms dwell
  pump (`pump_tip`) because gpui has no built-in tooltip widget.
- The settings dialog body is a fixed-height scroll viewport so added rows never shift the
  frozen test coordinates; the dialog is 610 px tall in a 600 px test window (top-aligned).
- `perf_disk_page_tm_statics_render` is a slow live probe (~65 s), flaky under parallel load,
  passes in isolation — not a logic bug.
- Taskbar icon: the window carries no icon of its own; `shell::set_main_window_icon()` sends
  WM_SETICON from the exe resource (id 101) because the shell's exe-icon fallback + icon
  cache rendered it tiny. Tray icon (id 102 / code-drawn) is separate.

## 6. What to review (in priority order)

1. **Correctness of sampling math** (`ngtm-core` counter deltas, CPU% across core counts,
   net/disk rate windows) — off-by-one, division-by-zero, monotonic-clock wrap.
2. **Panic surface** in `ngtm-platform`/`ngtm-ui`: indexing, UTF-16 conversions, registry
   buffer sizing, ETW callback reentrancy, thread lifetime (detached workers vs shutdown).
3. **UI state machine** in `processes.rs`: dialog stacking (settings/run/confirm/menu layers),
   dismiss-layer geometry checks, scroll handles, caret/tooltip pumps — races between
   simulated and real input are a recurring source of bugs here.
4. **Performance:** tick path allocations, per-frame string formatting, scrollbar geometry
   recomputation; RAM footprint of history ring buffers.
5. **Elevation boundary:** every `--*` child mode — argument validation, exit-code contract,
   "never a window, never the mutex" invariant.
6. **Maintainability:** `processes.rs` is ~14k lines in one file — assess whether the
   layer/dialog sections should be split, and whether test coordinate constants (frozen by
   design) are drifting from the layout they measure.
7. **Settings persistence** (`settings.rs` INI): parse robustness, degrade-on-corruption.

## 7. Output format requested

A single markdown report: findings grouped by severity (Critical / Major / Minor / Nit),
each with `file:line`, what's wrong, why it matters against the invariants in section 4,
and a concrete suggested fix. End with a short "top 5 improvements" list. No style-only
rewrites; this codebase favors explicit Win32 over crates where the crate would add risk.