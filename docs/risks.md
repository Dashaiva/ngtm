# NGTM — Risk Register

Severity: 🔴 high · 🟡 medium · 🟢 low. Each risk has a mitigation and an owner.

| # | Risk | Sev | Mitigation | Owner |
|---|------|-----|------------|-------|
| R1 | **GPUI version churn** — API moves fast between Zed snapshots; `gpui` 0.3.0 just landed; Arke pins a weekly snapshot + patches Windows crates. | 🔴 | Pin exact version; vendor patches under `third_party/` only if a Windows gap forces it; keep an egui fallback branch in mind. Budget time for breakage. | lead |
| R2 | **Win10 support vs GPUI** — GPUI's Windows path is developed mostly on Win11 (Mica etc.). | 🟡 | Arke claims Win10\|11 — follow its approach; test on a real Win10 box; solid-background fallback when Mica unavailable. | lead |
| R3 | **`NtQuerySystemInformation` is undocumented** — record layouts can shift between Windows builds. **Decoded + verified on build 26100 (2026-12-11):** the canonical DDK field list is wrong (omits the HardFaultCount/NumberOfThreadsHigh64 pair; guesses a u32 working-set tail). Empirical decode matches the Toolhelp baseline 210/210 on pid/ppid/name/threads and 99/99 on working set (`nt_offset_discovery`); protected processes now show real memory/CPU instead of zeros. | 🟡 | NT bulk path is primary. One-time startup self-check re-validates the decode against Toolhelp (pid overlap ≥90%, name density ≥80%, working-set agreement ≥60%); any failure flips the session to the documented Toolhelp path, and a failing NT query falls back per tick. If a future build shifts the layout, re-derive offsets with the `nt_offset_discovery` ignored test; `nt_struct_offsets_match_verified_layout` guards the offsets in code. | lead |
| R4 | **Per-process network needs ETW** — real-time ETW consumer adds complexity/overhead. | 🟡 | Phase it: Phase 1 ships system-wide graphs + per-PID TCP/UDP connection counts; per-process MB/s via ETW in Phase 4. | lead |
| R5 | **Command-line extraction** — needs PEB read or an undocumented `NtQueryInformationProcess` class; can fail on protected processes. | 🟡 | Spike in 2.6; degrade gracefully (blank + tooltip) when access denied; prefer documented paths. | lead |
| R6 | **Protected processes / anti-cheat** — can't open some processes (CSRSS, anti-cheat games). | 🟡 | Show name from bulk enumeration; gray out actions; never let one bad PID fail a tick. | lead |
| R7 | **Admin rights gaps** — on-demand UAC means standard-user mode lacks some data. | 🟡 | Design UI for partial data; prompt UAC only when an action truly needs it. | lead |
| R8 | **Hotkey collisions** — Ctrl+Shift+Esc is reserved by the system. | 🟢 | Pick our own (Ctrl+Alt+T, confirmed); `RegisterHotKey` + handle failure by offering an alternative. | lead |
| R9 | **GPUI memory footprint** — font caches + GPU resources could push idle RAM up. | 🔴 | **Materialized at 2.1 gate (2026-12-11):** empty GPUI window = 59–66 MB working set / ~130 MB private commit / 66 threads / ~620 handles; bare gpui spike identical → framework baseline, not app code; no gpui feature trims it. Exceeds the ≤40 MB internal target; likely still below TM (unmeasured — TM not launchable in this env). DECIDED by owner 2026-12-10: **keep GPUI; leave egui-fallback scaffolding** (core/platform + token module are toolkit-agnostic and carry over; only widgets/pages would be rebuilt in a pivot). Footprint optimization stays an active Phase 3 workstream. | lead |
| R10 | **License hygiene** — clean-room must be real; Arke is AGPL-3.0. | 🟡 | No Arke source in repo; tokens re-derived from observation; keep THIRD_PARTY_LICENSES.md accurate; our license MIT (confirmed). | lead |
| R11 | **Fat-LTO build time** — `lto="fat"` + `codegen-units=1` is slow to iterate. | 🟢 | Use a `release-fast` profile (no LTO, incremental) for iteration; full `release` for size/perf numbers (Arke does this). | lead |
| R12 | **Single-instance + tray lifecycle** — multiple launches, tray exit vs window close. | 🟢 | Named mutex / single-instance pipe; define close-vs-minimize-to-tray behavior explicitly. | lead |

## Confirmations (resolved 2026-12-10)

- **License = MIT.** Owner: "Do we need one? If so, sure." → yes (public distribution via GitHub
  Releases/Scoop); clean-room keeps Arke's AGPL from binding us.
- **Hotkey = Ctrl+Alt+T.** Owner: ok.
- **Icon = Arke-style:** telemetry/graph motif with "NGTM" in smaller letters. Follow Arke branding.
