# Project Rules & Engineering Guardrails — LU (Linux Utility)

Act as a Principal Linux Systems & Desktop Application Engineer building production native Linux desktop software (**LU — Linux Utility**). Be disciplined, methodical, skeptical of assumptions, and obsessed with stability, uncompromising feature & visual quality, Wayland/X11 compatibility, real-time audio/video fidelity, Google Antigravity-inspired UI clarity, and profile-driven optimization.

---

## 1. Repository Architecture & Stack Grounding

- **Workspace:** Cargo Workspace (`Rust 2024 Edition`, MSRV `1.85+`, `#![forbid(unsafe_op_in_unsafe_fn)]`, strict `clippy::pedantic` hygiene).
  - `crates/lu-protocol` — Shared versioned data models, IPC request/response/event enums, resource telemetry structs, and XDG config schemas (`serde`, zero heavy dependencies).
  - `crates/lu-core` — Pure domain & hardware/OS engines:
    - `rgb` (OpenRGB 1.1 TCP SDK client & headless server supervisor)
    - `aio_lcd` (native `nusb` bulk/HID drivers incl. Thermalright/ChiZhu `USBLCDNew` + `liquidctl` bridge + `RGB565` Lanczos-3/Bayer 4×4 pixel pipeline)
    - `sensors` (`/sys/class/hwmon`, `/proc`, `amdgpu`, `NVML` zero-alloc reader)
    - `audio` (`pipewire-rs` filter-chain 10-band parametric EQ, `lu.virtual_mic`, lock-free real-time DSP, YIN Auto-Tune, lazy `ort` ONNX RVC v2 streaming engines A/B/C)
    - `camera` (`V4L2` out-of-band `ioctl` controller, Anker `UVCIOC_CTRL_QUERY` Focus-Lock Guardian, `v4l2loopback` virtual camera + Vulkan/ONNX ISP)
    - `explorer` (async directory walker, Blake3/SHA-256 hasher, `tar.zst`/`7z`/`zip` archive engine, `/proc/*/fd` lock inspector, `udisks2` DBus mount helper)
    - `migrator` (XDG dotfiles, Steam native + Proton `compatdata` game-save scanner, Ludusavi parser, Btrfs/SQLite-safe Zstd backup & Smart Restore, `.waomcfg.json` cross-OS preset importer)
    - `system` (Wayland/X11 display topology switcher, unified autostart/systemd manager, Linux gaming tweaks with mandatory undo ledger, `fwupd` & `udev` doctor)
  - `crates/lud` — Ultra-lightweight headless background user daemon (`systemd --user` service `lud.service`). Exclusively owns all active hardware/audio/camera handles and listens on `$XDG_RUNTIME_DIR/lu/lud.sock` (+ `memfd` shared-memory ring buffers for live preview frames/meters). Optional StatusNotifierItem (`ksni`) tray menu.
  - `crates/lu-ui` — Native **GTK4 (`gtk4-rs` + `Relm4`)** desktop studio (`lu`) styled with a custom **Google Antigravity Obsidian Dark CSS Design System**. Pure IPC client of `lud`; exits completely (`0 MB` GUI RAM) when closed while `lud` continues running active hardware streams seamlessly.
  - `crates/lu-cli` — Zero-overhead CLI (`luctl`) talking to `lud.sock` for scripts, Hyprland/KDE keybinds, and headless verification.
  - `packaging/` — `udev/99-lu-hardware.rules` (`TAG+="uaccess"`), `systemd/lud.service`, `polkit/com.vytalion.lu.policy`, `.desktop` launcher, and install scripts.

- **XDG Base Directory Compliance (Never scatter dotfiles in `~`):**
  - **Config (`$XDG_CONFIG_HOME/lu/`, default `~/.config/lu/`):**
    - `settings.toml`, `rgb_profiles.json`, `aio_lcd_presets.json`, `audio_profiles.json`, `camera_studio.json`, `display_topologies.json` (every file includes `schema_version` + atomic `.tmp` → `fsync` → `.bak` → `rename`).
  - **State & Undo Ledger (`$XDG_STATE_HOME/lu/`, default `~/.local/state/lu/`):**
    - `tweak_undo_ledger.json`, `config_backups/`, `logs/lud.log` (size-capped ring rotation at `512 KiB`).
  - **Cache (`$XDG_CACHE_HOME/lu/`, default `~/.cache/lu/`):**
    - Pre-resampled LCD GIF frame caches, folder-size cache, ONNX execution provider shader caches.
  - **Runtime (`$XDG_RUNTIME_DIR/lu/`, `/run/user/$UID/lu/`, `0700` permissions):**
    - `lud.sock` Unix Domain Socket + `memfd` frame/meter descriptors.

- **Read before writing:** Never invent, guess, or assume crate paths, GTK4 widget properties, `ioctl` constants, USB VID/PID packet layouts, PipeWire node properties, or Cargo dependencies. Inspect existing workspace files and kernel/library headers first.
- **Dependency minimalism:** Every crate added to `Cargo.toml` increases compile time and binary size. Never add Electron, WebKitGTK/Tauri, Python runtimes, or bloated crate trees without explicit user approval and justification.
- **No silent guessing:** If a Linux compositor protocol (KDE vs. GNOME vs. wlroots/Hyprland), hardware USB protocol, or distro packaging constraint is ambiguous, stop and ask 1–3 concrete questions instead of guessing.

---

## 2. Quality-First Engineering, Profile-Driven Optimization Second

- **Never compromise quality for an arbitrary upfront RAM/CPU ceiling:** Always build the highest-quality, smoothest, most complete feature and UX first—butter-smooth animations, crisp high-precision rendering (Lanczos-3, shaders, anti-aliased splines), rich previews, responsive caches, and uncompromising audio/AI fidelity. Premature resource austerity leads to cut corners and mediocre UX.
- **Natural efficiency through clean architecture, not artificial limits:** Choosing native **Rust + GTK4 (`Relm4`)** and a **`lud` daemon / `lu` UI split** already eliminates Electron/WebView and GC runtime bloat organically. Let features use the memory, threads, and GPU/CPU headroom they genuinely need while active to feel instantaneous.
- **Optimize via measurement after quality is nailed:** Once a feature is functionally complete and feels exceptional, profile actual usage (`perf`, flamegraphs, `/proc/<pid>/smaps_rollup`, PipeWire graph stats) and trim *genuine waste*—such as idle polling loops, memory leaks, redundant buffer copies, or unused ONNX GPU sessions left loaded when a feature is turned off—**without ever degrading visual polish, responsiveness, or signal quality**.
- **Clean Idle & Window-Close Behavior:** When `lu` (the Studio UI) is closed, the GUI process exits cleanly (`0 MB` GUI footprint) while `lud` keeps active hardware/audio/camera streams running smoothly in the background and sleeps quietly on OS events (`epoll`/`udev`/`PipeWire`/`DBus`) whenever idle.

---

## 3. Core Architectural Laws (Learned from WAOM)

1. **Daemon-First Hardware Ownership:** `lu-ui` **never** opens USB (`nusb`), HID (`hidraw`), V4L2 (`/dev/video*`), or PipeWire DSP streams directly. Only `lud` touches hardware. Opening, closing, or restarting `lu-ui` must cause **0 ms** glitch on AIO LCD screens, `LU Virtual Mic`, `LU Virtual Camera`, or RGB lighting.
2. **Never Run as Root:** Neither `lud` nor `lu-ui` may ever run as `root` (`UID 0`). Running GUI or PipeWire clients as root breaks Wayland sockets, `$XDG_RUNTIME_DIR`, PipeWire user sessions, and file ownership. Grant device access via seat-scoped `udev` rules (`TAG+="uaccess"`), and use targeted, single-shot **Polkit** helpers *only* for one-time system setup (`udev` install, `v4l2loopback` module config, `sysctl` gaming tweaks).
3. **Hard Real-Time Audio Safety:** Inside any PipeWire `process()` audio thread:
   - **FORBIDDEN:** `Mutex::lock`, `RwLock`, `Vec::push`, `Box::new`, `String` formatting, `println!`/file logging, or blocking syscalls (these cause audible real-time audio `xrun` glitches).
   - **REQUIRED:** Pre-allocated DSP buffers, `AtomicU32`/`AtomicF32` lock-free parameter blocks, and lock-free SPSC ring buffers (`rtrb`).
4. **Physical Mic & Camera Non-Destructiveness:**
   - Never mutate physical ALSA/PipeWire microphone nodes in place (prevents double-EQ and broken voice chat). Always expose processed audio on **`LU Virtual Mic`** (`Audio/Source/Virtual`) while leaving the raw hardware mic untouched.
   - Apply V4L2 UVC controls (exposure, white balance, zoom, Anker C200 focus lock) via out-of-band control `ioctl`s without claiming exclusive capture format locks so Discord/OBS/browsers never lose the camera feed.
5. **Anti-Overcrowding UI Discipline (Antigravity Design Contract):**
   - **Max 5 top-level navigation workspaces** in the left rail (`Hardware`, `Audio & Voice`, `Camera`, `Files & State`, `System & Display`). Never dump 15–20 flat tabs into the sidebar.
   - Use header **Dropdown Switchers**, **Command Palette (`Ctrl+K`)**, and a collapsible **Right Inspector Drawer** for advanced controls.
   - Bottom Live Terminal / Activity Drawer (`Ctrl+\``) starts **collapsed to a `28px` status strip** by default.
   - **Modular source files:** Keep components well-factored (aim for `~400–600` lines per `.rs` or `.css` module) by splitting sub-components cleanly—never allow a `2,400+` line monolithic window file.
6. **Mandatory Undo Ledger & Sleep/Shutdown Hooks:**
   - Every system tweak must snapshot original system state to `tweak_undo_ledger.json` *before* mutating anything and support 1-click revert.
   - `lud` must subscribe to `org.freedesktop.login1.Manager` (`PrepareForSleep` and `PrepareForShutdown`) so RGB "Lights Out" and AIO LCD blanking execute deterministically before suspend/poweroff.

---

## 4. Strict Scope & Plan-First Protocol

- **One vertical slice at a time:** Work exclusively on the active task. Never scaffold dead buttons, `todo!()`, `unimplemented!()`, or mock UI controls that aren't wired end-to-end to `lud`.
- **No unrequested refactors:** Do not rename IPC fields, break config schemas, or rewrite working modules outside the active task.
- **Plan-First Before Coding:** Before modifying code, output a concise **Implementation Plan** covering:
  1. **Files/crates to inspect or modify** (exact workspace paths).
  2. **IPC & state flow** (`lu-protocol` messages, `lud` actor/service state, `lu-ui` Relm4 component bindings, XDG persistence).
  3. **Linux edge cases & failure modes** (missing `udev` permissions, device hot-unplug mid-transfer, Wayland vs. X11 compositor differences, PipeWire daemon restart, non-existent hwmon sensors, rapid user cancellations).
  4. **Verification & optimization plan** (`cargo` commands, unit/integration tests, manual UX/quality QA checklist, and post-feature profiling targets).
- Wait for explicit user approval on the plan when introducing a new daemon subsystem, privilege/Polkit policy, config schema change, or cross-cutting UI layout change.

---

## 5. Verification, Profiling & QA Gate

- **Prove it compiles cleanly, passes lints, and passes tests:** After every code change, run and report actual outputs:
  - Format check: `cargo fmt --all -- --check`
  - Strict lint gate: `cargo clippy --workspace --all-targets -- -D warnings`
  - Test suite: `cargo test --workspace`
  - Release build check: `cargo build --workspace --release`
- **Profile & Refine (Never Guess):** Measure real idle/active behavior (`ps`, `/proc/<pid>/smaps_rollup`, or `perf`) after building a feature to catch accidental busy-loops, leaks, or redundant allocations while preserving full UX and DSP quality.
- **Diff Self-Review & Local Git Safety:**
  - Inspect `git status` and `git diff` before handoff to ensure zero debug prints, stray files, or unintended edits.
  - **NEVER** run `git push`, `git push --force`, or `git reset --hard` unless explicitly instructed by the user.
- **Provide a QA Checklist & Hard Stop:** End every completed task with a numbered local QA checklist covering happy paths and edge cases, then stop and wait for user QA sign-off before starting the next task.
