---
version: alpha
name: OpenClaw-Desktop-Supervisor
description: >
  Raycast-inspired precision monochrome desktop supervisor design system for
  OpenClaw Desktop: deep obsidian (#0B0C0F), hairline slate (#14161B),
  1px structural borders, and a single restrained vermilion-orange status cue (#E54D2E).
---

# DESIGN.md — OpenClaw Desktop

## Overview

OpenClaw Desktop is a Tauri 2 + Rust + React native desktop supervisor for the
OpenClaw CLI, local gateway daemon (`127.0.0.1:18789`), diagnostics runner, and
real-time log ring. Its design system applies Raycast's monochrome desktop
utility discipline: a deep near-black canvas (`{colors.canvas}` `#0B0C0F`),
stepped hairline slate panels (`{colors.surface}` `#14161B`), `1px` crisp
structural borders (`{colors.hairline}` `#232732`), high-contrast white primary
actions where neutral, and a single restrained vermilion-orange signal
(`{colors.accent}` `#E54D2E`) reserved strictly for active actions, primary
setup triggers, and live supervisor cues.

All pulsing emoji loaders (`🦞`), gradient `bg-clip-text` headlines, `'Inter'`
font defaults, and generic warm-beige documentation templates (`#F6F4EE`) are
eliminated.

## Colors

- **Obsidian Ground** (`{colors.canvas}` — `#0B0C0F`): Window backdrop and
  landing page canvas.
- **Slate Surface** (`{colors.surface}` — `#14161B`): Top status bar, setup
  card, log drawer, and documentation surface cards.
- **Raised Control** (`{colors.surface-raised}` — `#1C1F27`): Tool buttons,
  recessed command wells, and hover rows.
- **Ink Primary** (`{colors.ink}` — `#F4F5F7`): Headlines, solid monochrome wordmarks,
  and primary action text.
- **Body Secondary** (`{colors.body}` — `#A1A6B3`): Supporting descriptions,
  diagnostics readouts, and log lines.
- **Muted Meta** (`{colors.muted}` — `#6E7485`): Version badges, captions, and
  keyboard hints.
- **Hairline** (`{colors.hairline}` — `#232732`) & **Hairline Strong**
  (`{colors.hairline-strong}` — `#333845`): `1px` structural borders dividing
  toolbar, log console, and cards.
- **Vermilion Cue** (`{colors.accent}` — `#E54D2E`) / **Hover**
  (`{colors.accent-hover}` — `#F05D3F`): Restrained single accent reserved
  strictly for active states, primary setup/launch triggers, and key supervisor
  indicators.
- **Semantic Status** (`{colors.success}` `#22C55E`, `{colors.warning}`
  `#EAB308`, `{colors.danger}` `#EF4444`): Gateway running/starting/stopped
  telemetry only.

```yaml
colors:
  primary: "#E54D2E"
  primary-hover: "#F05D3F"
  on-primary: "#FFFFFF"
  accent-soft: "rgba(229, 77, 46, 0.14)"
  canvas: "#0B0C0F"
  surface: "#14161B"
  surface-recessed: "#0F1116"
  surface-raised: "#1C1F27"
  ink: "#F4F5F7"
  body: "#A1A6B3"
  muted: "#6E7485"
  hairline: "#232732"
  hairline-strong: "#333845"
  success: "#22C55E"
  warning: "#EAB308"
  danger: "#EF4444"
```

## Typography

Zero `'Inter'`. Use `IBM Plex Sans` / `-apple-system, BlinkMacSystemFont,
"Segoe UI", sans-serif` for native desktop clarity and `JetBrains Mono` /
`ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace` for gateway
ports, PIDs, version badges, commands, and log output (`tabular-nums`).

```yaml
typography:
  display-xl:
    fontFamily: '"IBM Plex Sans", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
    fontSize: 40px
    fontWeight: 600
    lineHeight: 1.12
    letterSpacing: -0.025em
  display-lg:
    fontFamily: '"IBM Plex Sans", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
    fontSize: 24px
    fontWeight: 600
    lineHeight: 1.25
    letterSpacing: -0.015em
  heading-md:
    fontFamily: '"IBM Plex Sans", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
    fontSize: 16px
    fontWeight: 600
    lineHeight: 1.4
    letterSpacing: -0.01em
  body-md:
    fontFamily: '"IBM Plex Sans", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
    fontSize: 14px
    fontWeight: 400
    lineHeight: 1.55
    letterSpacing: 0px
  mono-sm:
    fontFamily: '"JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace'
    fontSize: 12.5px
    fontWeight: 400
    lineHeight: 1.55
    letterSpacing: 0px
```

## Layout

- **Desktop App Shell**: Full-viewport `100vh` flex container with a crisp `44px`
  top status bar (`#14161B`), centered offline/setup state card (`max-width:
  460px`), and docked `220px` bottom log drawer separated by `1px` hairlines.
- **Docs Landing Page (`docs/index.html`)**: `1080px` max-width dark monochrome
  supervisor page with asymmetric hero split (copy + actions left, live-styled
  desktop supervisor preview frame right), 3-column hardware/runtime telemetry
  strip, quickstart terminal block, capability grid, architecture poster, and
  quiet footer.

```yaml
spacing:
  xs: 4px
  sm: 8px
  md: 12px
  lg: 16px
  xl: 24px
  xxl: 32px
```

## Elevation & Depth

No blur glows or colored orange box-shadows. Depth is built strictly via the
monochrome dark surface ladder (`#0B0C0F` -> `#0F1116` -> `#14161B` -> `#1C1F27`)
and `1px` borders.

## Shapes

Tight desktop utility radii: `4px` on keycaps and version chips, `6px` on
buttons and inputs, `8px` on cards and log containers, `10px` on window frames.

```yaml
rounded:
  xs: 4px
  sm: 6px
  md: 8px
  lg: 10px
  full: 9999px
```

## Motion & Micro-interaction

Instant keyboard-tool feel (`120ms–160ms`, `cubic-bezier(0.23, 1, 0.32, 1)`).
Buttons give tactile `:active { transform: scale(0.97) }` feedback. Zero
infinite pulse animations on logos or text; progress states use a crisp
minimal spinner or static indicator with `prefers-reduced-motion` honored.

```yaml
motion:
  state-change:
    duration: 140ms
    delay: 0ms
    timingFunction: cubic-bezier(0.23, 1, 0.32, 1)
```

## Voice & Content Strategy

Concise operator phrasing matching desktop tooling (`Checking installation...`,
`Gateway is not running`, `Run Doctor`). Zero exclamation marks, zero
decorative emojis (`🦞`, `🚀`, `❤️`), and exact preservation of interactive
labels verified by unit tests.

## Components

- **Brand Vector Mark** (`brand-mark`): Monochrome geometric `40x40` / `20x20`
  SVG claw-terminal glyph in `#14161B` with `#E54D2E` slash-chevron accent —
  no emoji, no gradient container, no pulse animation.
- **Status Bar** (`status-bar`): `44px` sticky top bar (`#14161B`), `1px` bottom
  hairline, left brand + monospace version tag, center status indicator, right
  action controls.
- **Primary Button** (`button-primary`): Solid `{colors.primary}` (`#E54D2E`)
  fill with `{colors.on-primary}` (`#FFFFFF`) text, `6px` radius, zero glow.

```yaml
components:
  button-primary:
    backgroundColor: "{colors.primary}"
    textColor: "{colors.on-primary}"
    rounded: "{rounded.sm}"
    padding: "10px 18px"
  status-bar:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.ink}"
    height: 44px
```

## Do's and Don'ts

### Do
- Use `#0B0C0F` / `#14161B` monochrome surfaces and `1px` hairlines everywhere.
- Reserve `#E54D2E` strictly for active toggles, primary triggers, and the brand
  mark accent stroke.
- Keep `src/App.tsx` test labels (`"▶ Start"`, `"▶ Start Gateway"`, `"Run
  Doctor"`, `"Try again"`, `"Checking installation..."`, `"Welcome to OpenClaw
  Desktop"`, `"Loading Dashboard..."`, `"Starting Gateway..."`, `"Gateway is not
  running"`, `title="Show Logs"`) intact.

### Don't
- Don't use `'Inter'`, pulsing `.logo-emoji` splash screens, or `bg-clip-text`
  gradient headings.
- Don't leave `#F6F4EE` template styling or `shields.io` badge strips in
  `docs/index.html`.
- Don't add decorative drop-shadows or neon hover glows on buttons or cards.
