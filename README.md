# LU — Linux Utility

**The ultra-lightweight, 100% offline-first Linux hardware studio, PipeWire EQ & local AI voice engine, V4L2 camera studio, high-speed file/archive explorer, cross-boot state migrator, and gaming optimizer — built in native Rust.**

Zero Electron/WebView bloat. Zero cloud accounts. Zero root daemons. Engineered around an **Antigravity-inspired sleek obsidian dark UI (`lu`)** paired with a **lean native background daemon (`lud`)**.

---

## Why LU Exists

On Linux, getting full parity with a custom enthusiast setup normally means juggling half a dozen disconnected tools at once—`OpenRGB`, `CoolerControl`/`liquidctl` scripts, `EasyEffects`, `Cameractrls`, `OBS` virtual camera setups, archive managers, and scattered shell scripts for Proton game saves, display layouts, and gaming sysctls.

Coming from **WAOM (Windows All-In-One Maintenance)** on Windows, **LU (Linux Utility)** unifies all of those workflows into **one calm, hyper-organized, dark-mode studio**—while embracing Linux-native kernel & userspace primitives (`PipeWire`, `V4L2`, `nusb`, `hwmon`, `udev`, `udisks2`, Wayland/X11) so it feels faster, sleeker, and naturally lighter than anything on Windows.

---

## Design & Engineering Philosophy

1. **Uncompromising Quality First, Profile-Driven Optimization Second:**
   - We build for **maximum UX polish, visual smoothness, and audio/video fidelity first**—never cutting corners on animations, rendering quality, responsive caches, or DSP precision to chase arbitrary upfront RAM/CPU caps.
   - Because LU is built on **native Rust + GTK4 (`Relm4`)** with a **`lud` daemon + `lu` UI split**, it is naturally lean out of the box—and once each module shines, we profile and optimize hot paths, release unused GPU/AI buffers on toggle-off, and let `lu` exit cleanly (`0 MB` GUI footprint when closed) with **0 ms interruption** to your AIO screen, microphone, or camera.
2. **Google Antigravity-Inspired Sleek Dark Interface:**
   - **No overcrowding:** Strictly organized into **5 clean top-level workspaces** with header dropdown switchers, contextual right-hand inspector drawers, a global **`Ctrl+K` Command Palette**, and a single-line status bar that expands into a Live Activity/Terminal drawer (`Ctrl+\``) only when you want it.
3. **100% Unprivileged by Default (`TAG+="uaccess"`):**
   - Never runs a GUI or audio daemon as `root`. Hardware permissions are granted cleanly to the active desktop seat via declarative `udev` rules, with one-shot Polkit prompts reserved strictly for explicit system configuration changes.

---

## The 5 Unified Workspaces

### 1. Hardware Studio *(RGB • AIO LCD Canvas • Cooling & Sensors)*
- **Universal RGB Engine:** OpenRGB 1.1 SDK orchestration across motherboards, GPUs, RAM, ARGB hubs, mice, and keyboards—with per-header ARGB LED resizing (`D_LED1`/`D_LED2`), master brightness, effect speed, and automatic `logind` **Shutdown / Suspend Lights-Out**.
- **Interactive `320×320` AIO Watercooler LCD Studio:** Native zero-driver-swap `nusb` USB bulk/HID engine (first-class Thermalright / ChiZhu `0x87AD:0x70DB` & `0x87CD:0x70DB` `USBLCDNew` 16 KiB ZLP framing + `liquidctl` bridge for NZXT, Corsair, Lian Li):
  - Drag-and-drop telemetry widgets (`CPU/GPU Temp, Load & Watts`, `Liquid Temp`, `Pump/Fan RPM`, `RAM`, `Clock`, `Custom Text`) with snap-to-center guides, bare outlined numbers or glass cards, and an HSV Color Wheel popover.
  - Full-canvas GIF89a disposal compositing, 2-pass Lanczos-3 resampling, Bayer 4×4 dithering, and `RGB565`/`BGR565` endianness calibration.
- **Cooling & Live Telemetry:** Zero-alloc `/sys/class/hwmon`, `amdgpu`, and `NVML` sensor graphs + quiet/balanced/custom PWM fan & pump curves.

### 2. Audio & Voice Studio *(Speaker 10-Band EQ • Virtual Mic & Local AI Voice)*
- **Zero-Hack PipeWire 10-Band Parametric Speaker EQ:** Per-device biquad EQ profiles attached seamlessly to Speakers & Headphones via native PipeWire filter-chains—auto-switching on headset hotplug.
- **Clean Physical Mic + `LU Virtual Mic`:** Your raw hardware microphone stays **100% untouched** in ALSA/PipeWire. Processed audio appears on **`LU Virtual Mic`** with per-source Studio Mic DSP (gate, RNNoise/DeepFilterNet denoiser, compressor, 10-band EQ), YIN Auto-Tune, formant-sculpted voices, and **100% local ONNX Runtime (`ort` — ROCm / CUDA / Vulkan / CPU) RVC v2 Neural Voice Conversion** featuring streaming engines **A (`~115 ms` Causal SOLA)**, **B (`~210 ms` Lookahead HD)**, and **C (`~150 ms` Consonant-Preserving + Soft-Expander)**.

### 3. Camera Studio *(UVC & Focus Guardian • Virtual Cam & AI Background)*
- **Out-of-Band V4L2 Hardware Tweaker & Focus-Lock Guardian:** Adjust exposure, gain, white balance, zoom, pan/tilt, and **Anker PowerConf C200/C300 (`A3369`) UVC Extension Unit permanent anti-hunt focus lock** live *without* interrupting active Discord, browser, or OBS video calls.
- **`LU Virtual Camera` (`v4l2loopback`):** 1-click virtual camera streaming GPU-accelerated Studio Color Grading, Chroma Green Screen, local ONNX AI background blur/replacement, privacy facecam masks, and a clean standby slate.

### 4. Files & State *(Virtualized Explorer & Archives • Game Saves & Dotfiles Migrator)*
- **Multi-Tab Virtualized File Explorer:** GTK4 `ColumnView` handling 100k+ entries effortlessly with background recursive folder sizes (`Size (Absolute)` sorting), `Ctrl+H` dotfiles toggle, Freedesktop Trash + `Shift+Delete`, `/proc/*/fd` locking-process inspector, 1-click ISO/disk mount (`udisks2`), inline UTF-8 + `xxd` hex preview, native `.tar.zst`/`.7z`/`.zip`/`.rar` archive engine, and multi-drive regex search.
- **Linux & Cross-Boot Game Save / State Migrator:** Tokenized discovery & Zstd + Blake3/SHA-256 verified backups for XDG dotfiles (`~/.config`, `~/.local/share`, `~/.ssh`), native Linux Steam saves, **Proton `compatdata/<appid>/pfx/` prefixes**, Heroic/Lutris/Bottles, 13+ console emulators, Flatpak app data, distro package lists (`pacman`/`apt`/`dnf`/`flatpak`), plus **direct import compatibility for Windows WAOM backups & `.waomcfg.json` hardware presets**.

### 5. System & Display *(Display Topologies • Linux & Gaming Tweaks • Startup & Firmware)*
- **Multi-Monitor Display Topology Auto-Switcher:** Saves and auto-applies resolution, high refresh rate, VRR/Adaptive Sync, HDR, fractional scale, and monitor arrangement across 1, 2, or 3+ screen setups on Wayland (KDE KScreen, GNOME Mutter, `wlr-output-management`, Hyprland) and X11 (`RandR`).
- **Linux Gaming & Latency Hub (with 1-Click Undo Ledger):** CPU governor (`performance`/`schedutil`), Energy Performance Preference, split-lock mitigation toggle, `vm.max_map_count`, PipeWire quantum/sample-rate latency switcher, and safe shader/Mesa/Proton/package/journal cache cleaner.
- **Unified Startup & Firmware Hub:** Manage `systemd --user` services/timers and XDG `~/.config/autostart` entries in one table, check `fwupd` LVFS firmware updates, and run the 1-click **`udev` Permission Doctor**.

---

## Documentation Index

| Document | Purpose |
| :--- | :--- |
| [`GEMINI.md`](GEMINI.md) | Mandatory AI & engineering guardrails, quality-first optimization philosophy, real-time audio laws, and QA gates. |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | Deep dive into the Rust Cargo workspace, `lud` + `lu` IPC (`lud.sock` + `memfd`), security model, and XDG storage. |
| [`docs/UI_DESIGN_SYSTEM.md`](docs/UI_DESIGN_SYSTEM.md) | Google Antigravity-inspired obsidian dark design tokens, anti-overcrowding hierarchy, dropdowns, and layouts. |
| [`docs/MODULES_AND_PROTOCOLS.md`](docs/MODULES_AND_PROTOCOLS.md) | Exact Linux kernel/userspace APIs & wire protocols for RGB, ChiZhu/Thermalright AIO LCD, PipeWire, V4L2, and Migrator. |
| [`docs/LESSONS_FROM_WAOM.md`](docs/LESSONS_FROM_WAOM.md) | Post-mortem of every architectural mistake and bug solved in WAOM (`v1.0`–`v2.7.1`) and how LU prevents them from Day 1. |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | Ordered vertical-slice implementation phases with quality, UX, and optimization milestones. |

---

## Planned Repository Layout

```text
Linux Utility/
├── Cargo.toml                     # Workspace root & shared dependency versions
├── GEMINI.md                      # Engineering rules & AI agent guardrails
├── README.md                      # Project overview & quick start
├── docs/
│   ├── ARCHITECTURE.md            # Daemon-first Rust architecture & IPC spec
│   ├── UI_DESIGN_SYSTEM.md        # Antigravity-inspired sleek dark UI spec
│   ├── MODULES_AND_PROTOCOLS.md   # Hardware, PipeWire, V4L2 & Migrator specs
│   ├── LESSONS_FROM_WAOM.md       # WAOM post-mortem & anti-regression playbook
│   └── ROADMAP.md                 # Phased build & verification roadmap
├── crates/
│   ├── lu-protocol/               # Shared IPC messages, schemas & telemetry types
│   ├── lu-core/                   # Hardware, DSP, V4L2, Explorer & Migrator engines
│   ├── lud/                       # Headless native Rust systemd --user daemon
│   ├── lu-ui/                     # GTK4 + Relm4 Antigravity-styled dark studio
│   └── lu-cli/                    # Fast CLI client (luctl) for keybinds & scripts
└── packaging/
    ├── udev/99-lu-hardware.rules  # Seat-scoped uaccess rules (zero root daemon)
    ├── systemd/lud.service        # User daemon service unit
    ├── polkit/                    # Scoped Polkit policy for explicit system tweaks
    └── desktop/lu.desktop         # Freedesktop launcher & icon assets
```
