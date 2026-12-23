# UI / UX Design System — Google Antigravity-Inspired Obsidian Dark

## 1. Core Design Philosophy: Calm, Sleek, Zero Overcrowding

On Windows, WAOM grew into 19 flat sidebar entries, dense multi-row toolbars, and a permanently open bottom terminal drawer (`MainWindow.xaml` > 2,480 lines).

**LU (`lu-ui`)** takes direct visual and structural inspiration from **Google Antigravity**:
- **Obsidian Carbon Neutrality:** Deep matte carbon surfaces layered by subtle luminance shifts and `1px` translucent hairlines—never heavy bevels, noisy gradients, or bright borders shouting for attention.
- **Strict Visual Hierarchy:** Only **one primary focal canvas** per screen. Everything else is organized cleanly behind **header dropdown switchers**, **split-button menus**, a **contextual right-hand Inspector drawer**, and an instant **`Ctrl+K` Command Palette**.
- **Butter-Smooth & Featherweight:** Retained-mode GTK4 CSS transitions (`140ms` emphasized decelerate easing) with **`0.0%` CPU** when idle.

---

## 2. Application Shell & Spatial Layout

```text
┌──────────────────────────────────────────────────────────────────────────────────────────┐
│ [≡] LU   Hardware Studio ▾  /  AIO LCD Canvas ▾    [ ⌘K Search tools, devices… ]  ● lud ▾ │ ← 44px Unified Top Bar
├────────┬─────────────────────────────────────────────────────────┬───────────────────────┤
│        │  AIO Watercooler LCD               [Preset: Cyber ▾][⋯] │  WIDGET INSPECTOR [×] │
│  [💡]  │  ┌───────────────────────────────────────────────────┐  │  ───────────────────  │
│  Hard- │  │                                                   │  │  Sensor Source        │
│  ware  │  │               ┌───────────────────┐               │  │  [ CPU Package °C  ▾] │
│        │  │               │    320 × 320      │               │  │                       │
│  [🎚️]  │  │               │   LIVE WYSIWYG    │               │  │  Typography & Style   │
│  Audio │  │               │   AIO LCD STAGE   │               │  │  (•) Bare Outlined    │
│        │  │               │   ( CPU  54°C )   │               │  │  ( ) Glass Pill Card  │
│  [📷]  │  │               └───────────────────┘               │  │                       │
│  Cam   │  │                                                   │  │  Color & Glow         │
│        │  │   [ ⏵ Push Live ]   [ Change GIF / Media ▾ ]      │  │  [ ■ #ECEFF4       ▾] │
│  [🗂️]  │  └───────────────────────────────────────────────────┘  │                       │
│  Files │                                                         │  ▸ Advanced Wire Opts │ ← Collapsed Accordion
│        │                                                         │    (RGB565 / Dither)  │
│  [⚡]  │                                                         │                       │
│  Sys   │                                                         │                       │
│        │                                                         │                       │
│  ────  │                                                         │                       │
│  [⚙️]  │                                                         │                       │
├────────┴─────────────────────────────────────────────────────────┴───────────────────────┤
│ ● Ready — Thermalright 320×320 @ 20 FPS  •  LU Virtual Mic Active           [Terminal ▲] │ ← 28px Status Strip
└──────────────────────────────────────────────────────────────────────────────────────────┘
  52px /                                                                        300px
  212px Rail               Fluid Primary Stage (Min 640px)             Collapsible Inspector
```

### The 4 Anti-Overcrowding Structural Rules

1. **5-Item Left Activity Rail (`Ctrl+B` collapses `212px` ↔ `52px` icon-only rail):**
   - Never exceed **5 primary workspaces** + bottom-pinned `Settings` (`Ctrl+,`):
     1. **Hardware Studio** *(Sub-views via Dropdown: `RGB Lighting`, `AIO LCD Canvas`, `Cooling & Sensors`)*
     2. **Audio & Voice** *(Sub-views via Dropdown: `Speaker 10-Band EQ`, `Virtual Mic & AI Voice`)*
     3. **Camera Studio** *(Sub-views via Dropdown: `UVC & Focus Guardian`, `Virtual Cam & AI Background`)*
     4. **Files & State** *(Sub-views via Dropdown: `File & Archive Explorer`, `Game Saves & State Migrator`, `Multi-Drive Search`)*
     5. **System & Display** *(Sub-views via Dropdown: `Display Topologies`, `Linux & Gaming Tweaks`, `Startup & Firmware`)*
2. **Dropdown-Driven Sub-Navigation & Profile Management (`44px` Top Header):**
   - **Breadcrumb Dropdown Switchers:** Clicking `Hardware Studio ▾` or `AIO LCD Canvas ▾` opens a sleek popover menu with icons, live active status dots (`●`), and keyboard shortcuts (`Alt+1`..`Alt+3`)—eliminating secondary rows of cluttered tab bars.
   - **Unified Profile Pill Dropdown:** Every workspace uses the exact same top-right `[Preset: <Name> ▾]` dropdown pattern containing: preset list with search filter, `Save`, `Save As…`, `Import (.lucfg / .waomcfg)…`, `Export…`, and `Reset to Default`.
   - **Daemon Health & Quick-Toggle Dropdown (`● lud 7.1 MB ▾`):** Clicking the live telemetry pill opens a clean quick-control menu showing exact `lud` RAM/CPU, individual keep-alive switches (*RGB*, *AIO LCD*, *Virtual Mic*, *Virtual Cam*, *Display Auto-Switch*), and a 1-click **`🌙 Lights Out Now`** action.
3. **Contextual Right Inspector Drawer (`300px`, `Ctrl+I`):**
   - Clicking an RGB zone, an LCD telemetry widget, an EQ filter node, a camera device, or a file opens its properties in the clean right-hand Inspector.
   - **Progressive Disclosure Rule:** Low-level protocol overrides (e.g., `RGB565` vs `BGR565` endianness, Bayer 4×4 dither strength, RVC SOLA chunk ms, UVC hex extension registers) **must** live inside a collapsed `▸ Advanced` disclosure row inside the Inspector—never exposed on the main stage by default.
4. **28px Minimal Bottom Status Bar (`Ctrl+\`` expands Live Terminal Drawer):**
   - Starts **collapsed** to a single sleek `28px` status strip showing current operation state, throughput, and subtle status pills. Pressing ``Ctrl+` `` or clicking `[Terminal ▲]` smoothly slides open the `180px` filterable Live Activity / Diagnostic Console (`All`, `Hardware`, `Audio`, `Camera`, `Files`, `Warnings`).

---

## 3. Obsidian Dark Color Tokens (GTK4 CSS Variables)

All styles live in modular stylesheets under `crates/lu-ui/styles/` (`tokens.css`, `shell.css`, `dropdowns.css`, `inspector.css`, `canvases.css`) with **zero inline hardcoded hex strings in Rust view code**.

```css
:root {
  /* Surface Hierarchy (Google Antigravity Obsidian Carbon) */
  --bg-canvas:          #0D0F12; /* Deepest app workspace background */
  --bg-rail:            #101318; /* Left activity rail & bottom status strip */
  --bg-surface:         #151921; /* Cards, primary panels, virtualized tables */
  --bg-surface-hover:   #1B202B; /* Row & card hover state */
  --bg-elevated:        #1E2430; /* Popovers, dropdown menus, command palette, modals */
  --bg-input:           #11141B; /* Inputs, dropdown triggers, search pills */

  /* Hairline Borders (1px solid — subtle luminance separation) */
  --border-hairline:    rgba(255, 255, 255, 0.06);
  --border-default:     rgba(255, 255, 255, 0.10);
  --border-strong:      rgba(255, 255, 255, 0.16);
  --border-focus:       #8AB4F8;

  /* Typography */
  --text-primary:       #ECEFF4; /* High legibility without harsh #FFFFFF glare */
  --text-secondary:     #9AA2B1; /* Labels, descriptions, inactive nav items */
  --text-muted:         #646D7D; /* Section headers, shortcut hints, placeholders */

  /* Restrained Google Cool Blue Accent */
  --accent-fg:          #8AB4F8;
  --accent-solid:       #3B82F6;
  --accent-solid-hover: #60A5FA;
  --accent-subtle-bg:   rgba(138, 180, 248, 0.13);
  --accent-subtle-brd:  rgba(138, 180, 248, 0.28);

  /* Semantic Telemetry & Action States */
  --status-ok:          #34D399; /* Active stream / healthy udev / verified hash */
  --status-warn:        #FBBF24; /* Locked file / Polkit needed / high latency */
  --status-danger:      #F87171; /* Destructive action / device error */
}
```

---

## 4. Typography, Spacing & Component Density

- **Fonts:**
  - **UI Sans:** `Inter`, falling back cleanly to `Cantarell`, `Noto Sans`, `system-ui`.
  - **Monospace (Telemetry, Paths, Hex, Logs):** `JetBrains Mono`, falling back to `Source Code Pro`, `monospace` with `font-variant-numeric: tabular-nums` so live temperatures, MB/s counters, and audio dB meters **never jitter horizontally** when digits change!
- **Type Scale:**
  - Workspace Title: `16px` (`600` SemiBold, `-0.01em` letter-spacing) — compact, no giant `28px` wasted banners.
  - Card / Panel Title: `13.5px` (`600` SemiBold).
  - Body / Controls / Dropdown Items: `13px` (`400`/`500`).
  - Micro Labels / Keyboard Hints / Badges: `11px` (`500`, `--text-muted`).
- **4px Spatial Grid & Geometry:**
  - Outer workspace padding: `16px 20px`.
  - Card gap: `12px`; internal card padding: `14px 16px`.
  - Radii: Buttons/Inputs/Dropdown pills `6px`; Popovers/Menus `8px`; Cards/Modals `10px`.
  - Row heights: Explorer & Startup virtualized table rows fixed at `32px` (compact mode `28px`) for crisp virtualization math and zero multi-row click misfires.

---

## 5. Signature Interactive Components

### A. Sleek Popover Dropdowns & Context Menus (`LuDropdown`, `GtkPopoverMenu`)
- Every dropdown trigger shows `[ Icon  Label   ▾ ]` with `28px`–`32px` height, `--bg-input` fill, `1px` `--border-default`, and smooth chevron rotation on open.
- Popover surfaces use `--bg-elevated`, `1px` `--border-strong`, soft `0 10px 28px rgba(0,0,0,0.55)` shadow, `4px` inner padding, `6px` item hover radius, right-aligned muted shortcut hints (`Ctrl+S`), and active checkmark/dot indicators.
- Toolbar action density cap: **Never place more than 3 buttons side-by-side.** Group related actions into a **Split Button** (`[ ⏵ Apply Profile | ▾ ]`) or a clean **`[ ⋯ ]` Overflow Menu**.

### B. Global Command Palette (`Ctrl+K`)
- Centered floating `560px` modal overlay modeled after Antigravity's command palette.
- Fuzzy-searches across **all 5 workspaces**, connected hardware devices, saved RGB/LCD/EQ/Camera profiles, quick toggles (*"Toggle Virtual Mic"*, *"Lights Out"*, *"Lock Anker Focus"*), and recent File Explorer bookmarks in `< 2 ms`.

### C. Custom GPU/Cairo Studio Widgets
1. **Glide-Over HSV Color Wheel + Intensity Popover:** Shared across RGB Lighting and AIO LCD Studio; live-throttled to `30 Hz` IPC updates while dragging, committing atomically on mouse release.
2. **Interactive 10-Band Parametric EQ Spline Canvas:** Smooth frequency-response curve (`20 Hz`–`20 kHz`) with draggable band nodes, mouse-wheel Q/bandwidth adjustment, optional subtle `30 Hz` `memfd` real-time spectrum underlay, and a 1-dropdown target device selector.
3. **`320×320` / Circular / Square AIO LCD WYSIWYG Stage:** 1:1 pixel-accurate preview with magnetic center/edge snap hairlines, aspect-ratio mask toggle (Square vs. Circular bezel preview), and click-to-inspect widget layering.

---

## 6. Motion, Responsiveness & Wayland/X11 Hygiene

- **Transitions:** `140ms cubic-bezier(0.2, 0.0, 0.0, 1.0)` for drawer slides, popover fades, and hover states. Respect `gtk-enable-animations` / reduced-motion desktop settings automatically.
- **Zero Off-Screen Redraws:** Custom `GtkDrawingArea` / `Widget::snapshot` canvases (EQ curve, LCD preview, Camera preview) **must detach their frame-clock tick callback** whenever their workspace is hidden, the window is minimized/unmapped, or playback is paused.
- **Minimum Window Size:** `980 × 640` (gracefully auto-collapses the left rail to `52px` icons below `1120px` width and overlays the Right Inspector instead of squeezing the central stage).
- **Keyboard Parity:** Every WAOM shortcut (`F2` rename, `Ctrl+H` dotfiles, `Ctrl+Shift+N` new folder, `Ctrl+T`/`Ctrl+W` explorer tabs, `Ctrl+X/C/V/D`, `Alt+Enter` properties, `Shift+Delete`, `Ctrl+K` palette, `Ctrl+B` rail, `Ctrl+I` inspector, ``Ctrl+` `` terminal) works consistently on both Wayland and X11.
