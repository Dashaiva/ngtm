# Crash-isolation review (3.4, 2026-12-11)

Owner ask: finish 3.4 — benchmark round 1 already landed; this covers the ARM64 build
investigation and the crash-isolation review.

## Threat model

NGTM runs as a long-lived desktop monitor. The question is: when something goes wrong in
one part (a protected process refuses access, a corrupt exe, a panicking worker), does the
app die, or does it degrade and keep showing data? The governing rule is R6 (docs/risks.md):
**one bad pid/tick/field never fails the whole.**

## Posture (measured, not assumed)

- **Panic strategy: unwind (default).** No `panic` override in either release profile —
  correct for this design: `panic = "abort"` would turn any single worker panic into a
  whole-process abort. Kept as is; do not change.
- **Worker threads** (`thread::spawn` semantics): a panic in a worker kills that thread
  only — the process survives. But pre-hardening, a dead worker meant a silently dead
  service (no frames / no icons / no service actions). That gap is what this review closed.

## Containment matrix (post-hardening)

| Component | Failure | Containment |
|---|---|---|
| Sampler tick | panic in snapshot/delta/locks | **NEW:** per-tick `catch_unwind` → tick skipped; `prev` untouched so the delta baseline stays consistent; last good frame stays on screen |
| Snapshot internals | bad pid / protected process / corrupt NT record | pre-existing R6: zeroed counters, exe-name fallback, NT→Toolhelp fallback + startup layout gate (R3) |
| Icon worker | panic in GDI extraction | **NEW:** per-request `catch_unwind` → replies `None` for that key (requester never waits forever); row keeps its reserved empty slot |
| Service worker | panic in SCM call / UAC retry | **NEW:** per-action `catch_unwind` → replies `Direct(Err("service worker contained a panic (R6)"))`; worker never dies |
| UI thread (gpui callback) | panic inside a view callback / render | **RESIDUAL:** gpui 0.3 does not catch callback panics (verified in gpui-0.3.0 source: the only `catch_unwind` sites are test/diagnostic helpers) → the process exits. Mitigation is prevention: the audit below found **zero** unguarded `unwrap`/`expect` on live-data paths in UI code |
| Startup | thread spawn failure | `.expect` with clear message — deliberate: a monitor without its sampler/icons/svc workers is not a monitor. Resource-exhaustion-only path |

## Audit results (panic-prone patterns on live-data paths)

Sweep of all four crates for `.unwrap()` / `.expect(` outside `#[cfg(test)]`:

- **ngtm-ui:** exactly one hit — `performance.rs` sparkline `pts.last().unwrap()`, guarded
  by an `if pts.is_empty() { continue; }` directly above. Safe.
- **ngtm-core / ngtm-platform / ngtm-app:** exactly one hit — the sampler spawn `.expect`
  above. Everything else routes failures through `Result`/`Option` with graceful defaults
  (the R6 pattern used since chunk 1.1).

Live-data flows (snapshots, deltas, history, svchost map, details) are all
`Option`/`Result`-shaped; no indexing-without-bounds-check on live collections was found
in UI code.

## Residual risks (accepted, documented)

1. **UI-thread panic = process exit.** gpui offers no callback containment in 0.3. The
   audit above is the mitigation; future UI code must keep the zero-unguarded-unwrap
   invariant on live-data paths (re-run this sweep when adding features).
2. **Sampler death by non-panic means** (e.g., OS kills the thread) would stall frames —
   the UI would show stale data. Not observed; not worth a watchdog at 1 Hz until there's
   evidence.
3. **Contained panics are silent.** The R6 catches degrade gracefully but do not surface
   to the user (by design — an em-dash or a skipped tick beats a crash dialog). If a
   panic ever appears in the wild, the status line is the natural place to surface it
   (future work, not now).

## Verdict

The app degrades, never dies, for every single-component failure except a UI-thread bug —
and the UI-thread surface is audited clean and structurally R6-shaped. 3.4 crash-isolation:
**done**, with hardening landed in the same change (sampler tick / icon worker / svc
worker per-unit `catch_unwind`). Suite 226/0/7 throughout.
