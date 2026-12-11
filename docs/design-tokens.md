# NGTM — Design Tokens (clean-room Arke-style)

Re-derived from observation of Arke's public screenshots/docs. **No Arke source is copied** — these
are our own token values and component rules in the same spirit. Keep every literal color/size out
of app code; route through these tokens.

## Palette (dark-first; light + system follow)

- **Surfaces:** window frame (darkest charcoal), list "paper" sheet, card, focused-textbox surface,
  floating overlay, dialog veil, scrim behind popups.
- **Text roles:** body, secondary (muted), tertiary (subtle — captions/hints/column headers),
  disabled.
- **Lines:** hairline dividers/card edges at rest, strong lines for outlined controls.
- **Accent (signal):** selection, primary buttons, chosen-option check, links, progress. Default a
  warm orange; offer a small accent set (blue/violet/purple/pink/red/amber) like Arke.
- **Destructive:** danger red + danger surface behind warning boxes (always with an icon).
- **Interaction states:** wash (under pointer), wash-strong (pressed / arrow-key row / on-toggle),
  accent_hover (under-pointer fill for accent-surface controls — dark theme lightens, light theme
  deepens; added 2.4b for the primary Run button).
- **States are colors, never opacity** — under Mica/Acrylic a faded control lets the desktop show
  through. (Only exception: a settings section that applies only while another setting is on.)

## Size scale

- **Spacing:** multiples of 4 (s_2 … s_32).
- **Control heights:** 32 (dialog buttons, text boxes, top-bar icon buttons), 30 (menu/dropdown
  rows, segments), 26 (settings/bar buttons, toggles), 24 (subtle/icon buttons).
- **Row heights:** 32 base, plus compact/tight/comfortable density variants.
- **Radii:** 4 (controls ≤24 px), 8 (rows/menu rows/cards, 26–32 px controls), 12 (floating
  surfaces: menus, dropdowns, flyouts, dialogs, toasts), full (pills, progress bars). Inner corners
  follow outer (menu r_12 − inset ⇒ row r_8).
- **Icons:** 12 (sm), 16 (base), 20 (title), 32 (empty states), 96 (hero previews).

## Type roles

- Page title 24 semibold · window/hero title 20 semibold · body · secondary · caption.
- Text takes its **role**, not a raw size.

## Signature chrome (the Arke feel)

- Charcoal **sidebar** (nav sections + settings at bottom) + **centered pill search** in the top bar.
- File/process list with per-type colored icons, columns, warm **accent selection wash**.
- **Custom rounded context menu** (r_12, dark, icon+label rows, shortcut hints right-aligned,
  "More options" submenu) with the full Windows menu one click away.
- **Status bar** bottom-left ("N items · M selected · size").
- **Mica/Acrylic** window backdrop on Win11; solid on Win10.
- Themes: light / dark / system + accent colors; density variants.

## Rules

- Never a literal color/radius/font-size outside the token module.
- Every size goes through the interface scale; every color through the light+dark palettes.
- A source check (like Arke's) can enforce "no literal colors/sizes in app code" later.
