# Implementation Roadmap — LU (Linux Utility)

Development follows strict **Vertical-Slice Phases** guided by **Quality First, Optimize Second**: in every phase we build the richest, smoothest, most reliable implementation first (zero dead buttons or mock tabs, full end-to-end wiring through `lud.sock`), and then profile to trim genuine waste (idle wakeups, leaks, redundant copies) without compromising UX polish or DSP/rendering fidelity.

---

## Phase 0: Workspace Foundation, `lud` Skeleton & IPC (`lud` + `luctl`)
**Goal:** Establish the Cargo workspace, XDG atomic config engine, `lud.sock` MessagePack + `memfd` IPC, `hwmon` sensor reader, and `udev` Permission Doctor CLI check.
- **Deliverables:**
  - `Cargo.toml` workspace with `lu-protocol`, `lu-core`, `lud`, `lu-cli`, and `lu-ui` crates.
  - `lud` event-driven daemon verifying `SO_PEERCRED` on `$XDG_RUNTIME_DIR/lu/lud.sock` and handling `logind` `PrepareForSleep` / `PrepareForShutdown` signals.
  - Atomic XDG config persistence (`.tmp` → `fsync` → `.bak` → `rename`) + `.lucfg.zst` archive bundle & `.waomcfg.json` parser foundation.
  - `luctl status` and `luctl sensors` printing live CPU/GPU/RAM/fan telemetry and `lud` self-diagnostics.
- **Exit Gate:** `cargo clippy -- -D warnings`, `cargo test`, clean `epoll_wait` idle behavior with zero busy-polling loops.

---

## Phase 1: Google Antigravity Obsidian Dark UI Shell (`lu-ui`)
**Goal:** Build the sleek, clutter-free GTK4 (`Relm4`) shell, Obsidian Dark CSS design tokens, dropdown components, Command Palette (`Ctrl+K`), Right Inspector drawer, and `28px` expandable Live Terminal strip.
- **Deliverables:**
  - Modular CSS theme (`tokens.css`, `shell.css`, `dropdowns.css`, `inspector.css`) implementing the exact Antigravity surface hierarchy (`#0D0F12` → `#151921` → `#1E2430`), smooth `140ms` transitions, and `1px` hairlines.
  - Collapsible 5-workspace Left Activity Rail (`52px` ↔ `212px`, `Ctrl+B`), `44px` unified top header with Workspace/Sub-view Dropdown Switchers, Profile Dropdown Pill, and live `● lud` Quick-Control Dropdown.
  - Instant fuzzy Command Palette (`Ctrl+K`), slide-over Right Inspector (`Ctrl+I`), and `28px` bottom status strip expanding smoothly (`Ctrl+\``) into the 30 Hz coalesced Live Diagnostic Console.
  - `Settings` dialog + 1-click **`udev` Permission Doctor** with Polkit helper (`packaging/udev/99-lu-hardware.rules`).
- **Exit Gate:** Butter-smooth transitions and popover menus across Wayland & X11; closing `lu` exits the GUI cleanly while `lud` remains running undisturbed.

---

## Phase 2: Workspace 1 — Hardware Studio (`RGB` • `AIO LCD` • `Cooling`)
**Goal:** Full Linux parity with WAOM's OpenRGB lighting engine, Thermalright/ChiZhu `320×320` AIO Watercooler LCD Studio, and live sensor/fan control.
- **Deliverables:**
  - **RGB Lighting Sub-View:** OpenRGB 1.1 SDK client + headless `openrgb --server` supervisor, per-zone ARGB LED resizing (`D_LED1`/`D_LED2`), glide-over HSV Color Wheel popover, Master Brightness/Speed, per-device opt-out, and sleep/shutdown **Lights-Out**.
  - **AIO LCD Canvas Sub-View:** Native `nusb` `USBLCDNew` (`0x87AD:0x70DB` / `0x87CD:0x70DB`) `16 KiB` + ZLP bulk driver (+ pluggable `liquidctl` trait), interactive `320×320` drag-and-drop widget canvas, full Lanczos-3 + Bayer 4×4 `RGB565` pipeline, pre-baked GIF cache, and live `memfd` preview.
  - **Cooling & Sensors Sub-View:** Live `hwmon` / `amdgpu` / `NVML` telemetry cards and quiet/balanced/custom fan curve presets.
- **Exit Gate:** Crisp, tear-free animated GIF + live CPU/GPU overlays on AIO LCD; closing/reopening `lu-ui` mid-animation causes zero frame drop on the physical cooler screen, followed by hot-path profiling of the frame compositor.

---

## Phase 3: Workspace 2 — Audio & Voice Studio (`PipeWire EQ` • `LU Virtual Mic` • `RVC AI Voice`)
**Goal:** Zero-hack PipeWire 10-band Speaker EQ, untouched physical mic + `LU Virtual Mic` Studio DSP, and local GPU RVC v2 AI Voice Changer.
- **Deliverables:**
  - **Speaker 10-Band EQ Sub-View:** Interactive parametric spline EQ canvas wired to per-sink PipeWire RBJ biquad filter-chains with clickless 128-sample interpolation and automatic headset hotplug switching.
  - **Virtual Mic & AI Voice Sub-View:** Persistent `lu.virtual_mic` node, lock-free RT Studio Mic DSP (HPF, Gate, `nnnoiseless` RNNoise, 10-Band EQ, Compressor/Limiter), YIN Auto-Tune, formant DSP voices, and lazy `ort` ONNX RVC v2 streaming engines **A / B / C**.
- **Exit Gate:** Broadcast-clean audio with zero PipeWire `xrun`s under continuous slider sweeps; physical mic verified 100% unmodified; toggling AI Voice OFF cleanly releases ONNX GPU/CPU sessions.

---

## Phase 4: Workspace 3 — Camera Studio (`V4L2` • `Anker Guardian` • `Virtual Camera`)
**Goal:** Non-interrupting hardware UVC controls, Anker PowerConf C200/C300 permanent anti-hunt focus lock, and GPU-accelerated `LU Virtual Camera`.
- **Deliverables:**
  - **UVC & Focus Guardian Sub-View:** Out-of-band `V4L2` control-only `ioctl` sliders, `UVCIOC_CTRL_QUERY` Anker XU FOV/anti-flicker controls, and zero-polling `inotify` `IN_OPEN` Focus-Lock Guardian.
  - **Virtual Cam & AI Background Sub-View:** Polkit `v4l2loopback` (`exclusive_caps=1`) provisioner, zero-copy `memfd` `60 FPS` preview, Studio Color Grading, Chroma Key, lazy ONNX background blur/replacement, facecam masks, and privacy standby slate.
- **Exit Gate:** Adjusting hardware exposure/focus while webcam is open in Chromium/Discord causes zero stream reset; `LU Virtual Camera` streams smoothly in Discord and browsers on Wayland & X11.

---

## Phase 5: Workspace 4 — Files, Archives & Cross-Boot State Migrator
**Goal:** High-speed virtualized multi-tab Linux File Explorer, built-in archive studio, and Linux + Proton + WAOM game-save/dotfile migrator.
- **Deliverables:**
  - **File & Archive Explorer Sub-View:** `GtkColumnView` virtualized browser (100k+ files), cached `jwalk` recursive folder sizes, `Ctrl+H` dotfiles, Freedesktop Trash, `/proc/*/fd` lock inspector, `udisks2` 1-click `.iso`/drive mounter, UTF-8 + `xxd` preview, and `.tar.zst`/`.7z`/`.zip`/`.rar` archive manager.
  - **Multi-Drive Search Sub-View:** Fast parallel regex/extension/size/date search with verified cross-drive move/copy queue.
  - **Game Saves & State Migrator Sub-View:** XDG dotfile & Flatpak scanner, 20k+ Ludusavi native + Steam Proton `compatdata` / Heroic / Lutris + 13-emulator discovery, package inventory exporter, Btrfs/SQLite-safe Zstd backup, Dry-Run Smart Restore, and **Windows WAOM backup importer**.
- **Exit Gate:** Fluid 120+ Hz scrolling on massive directories; lossless round-trip backup/restore verification with Blake3/SHA-256 checksums.

---

## Phase 6: Workspace 5 — System, Display, Gaming Hub, Optimization Pass & Packaging
**Goal:** Multi-monitor Wayland/X11 topology auto-switcher, reversible Linux gaming tweaks, unified startup/firmware manager, whole-app profiling/optimization pass, and native Linux release packages.
- **Deliverables:**
  - **Display Topologies Sub-View:** EDID-fingerprinted 1/2/3+-monitor profiles with Wayland (KDE, GNOME, Hyprland/wlroots) & X11 (`XRandR`) auto-switching on DRM hotplug.
  - **Linux & Gaming Tweaks Sub-View:** CPU governor/EPP, `vm.max_map_count`, `split_lock_mitigate`, live PipeWire quantum switcher, and Dry-Run Safe Cache Cleaner—all backed by `tweak_undo_ledger.json` 1-click rollback.
  - **Startup & Firmware Sub-View:** Unified `systemd --user` + XDG `~/.config/autostart` manager and `fwupd` firmware update checker.
  - **Whole-Suite Profiling & Optimization Pass:** Profile CPU flamegraphs, memory allocations, IPC throughput, and startup latency across all 5 workspaces—tightening hot paths and memory footprint while keeping 100% of visual and functional quality intact.
  - **Release Packaging:** Native Arch `PKGBUILD`, Debian/Ubuntu `.deb`, Fedora `.rpm`, and portable `x86_64` tarball / AppImage (`lto = "thin"`, `strip = true`) + `ksni` optional tray polish.
- **Exit Gate:** Full end-to-end QA suite pass, zero `clippy` warnings, and verified lean release packages.
