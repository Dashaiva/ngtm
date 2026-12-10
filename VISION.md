# NGTM — Next Gen Task Manager

> A Windows Task Manager replacement that is smaller, faster, and more responsive than the
> built-in one — full Task Manager functionality plus Arke-style quality of life.

## Why

Windows Task Manager is heavy and sluggish (WMI/PDH-backed, repaints aggressively). The owner
wants the same job done **closer to bare metal**: minimal memory footprint, minimal CPU, instant
interaction, wrapped in the visual language Arke proved works on Windows (Rust + GPUI, GPU-rendered,
token-themed, Mica/Acrylic).

## Hard goals (measurable — see docs/benchmarks.md)

- **Smaller & faster than Windows 11 Task Manager.** Baseline from owner's own screenshot:
  TM sitting at **94.8 MB / 0.3% CPU** on the Processes tab alone.
- **Lean, no ceiling but no fat:** small exe, low idle RAM, ~0% idle CPU, sub-5ms sampling tick.
- **Responsive:** search-as-you-type, instant tree expand/collapse, no dropped input.
- **Correct:** every Task Manager feature, plus the QoL that makes Arke feel premium.

## Product decisions (owner-confirmed, 2026-12-10)

| # | Question | Decision |
|---|----------|----------|
| 1 | License posture | **Clean-room.** Mimic Arke's design/tokens only — do NOT copy Arke source. Our code: **MIT** (working assumption; confirm). |
| 2 | Footprint budget | **As lean as possible, close to bare metal.** No hard ceiling; optimize size/efficiency/responsiveness. |
| 3 | Design fidelity | **Arke style** (token theme, sidebar, pill search, custom context menus, Mica/Acrylic, accents). |
| 4 | Windows target | **Win10 21H2+ / Win11** (Arke's range). Mica on Win11, solid fallback on Win10. |
| 5 | Privileges | **Standard user by default; on-demand UAC** only for admin-only actions. |
| 6 | Distribution | **Mirror Arke's release model** (portable exe + installer + Scoop bucket, signed updates). **Name = Next Gen Task Manager (NGTM).** |
| 7 | Integration | **Yes** — global hotkey, tray icon, takeover-style integration. |
| 8 | MVP ordering | Approved as the starting point (see PLAN.md Phase 1). |

## Design language (clean-room Arke-style — see docs/design-tokens.md)

Dark-first token theme; charcoal sidebar + centered pill search; warm accent selection; custom
rounded context menus with shortcut hints; status bar; light/dark/system themes + accent colors;
Mica/Acrylic window backdrop on Win11. Tokens re-derived from observation — **no Arke code copied.**

## Non-goals

- No telemetry, accounts, or ads.
- No copying of Arke source (clean-room only; keep a third-party license notice).
- Not a full historical system monitor — bounded ring-buffer history, not a database.
- No kernel drivers / ring-0. User-mode native APIs only.

## Reference points

- Windows 11 Task Manager: ~95–300 MB RAM, WMI/PDH-backed, repaint-heavy.
- Arke (Rust + GPUI, AGPL-3.0): 50.8 MB x64 exe (asset-heavy); ~4.9 MB working set in owner's TM
  screenshot; weekly releases; Win10|11; portable + installer + Scoop; never asks admin on launch.
- GPUI: Zed's GPU UI framework, **Apache-2.0**; `gpui` 0.3.0 on crates.io (2026-12-09); Arke pins a
  weekly Zed snapshot (`gpui-pre` 0.3.14) with patched Windows crates under `third_party/`.
