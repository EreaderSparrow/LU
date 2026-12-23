# Modules, Linux Kernel APIs & Hardware Protocols — LU

This document defines exact feature parity with **WAOM** on Windows—re-engineered cleanly onto native Linux kernel interfaces (`nusb`, `PipeWire`, `V4L2`, `hwmon`, `udev`, `udisks2`, Wayland/X11 DBus/protocols) with zero registry hacks or vendor bloat.

---

## Workspace 1: Hardware Studio (`RGB` • `AIO LCD` • `Cooling`)

### 1.1 Universal RGB Controller (`lu-core::rgb`)
- **Transport:** Native async Rust TCP client speaking **OpenRGB SDK Protocol v5 (OpenRGB 1.1+)** on `127.0.0.1:6742`.
- **Headless Server Supervision:** If port `6742` is not listening, `lud` automatically spawns `openrgb --server --server-host 127.0.0.1 --server-port 6742 --noautoconnect` as a managed child process (respecting upstream `60-openrgb.rules` `uaccess` permissions—never as root).
- **Capabilities:**
  - Per-zone ARGB 3-pin 5V header LED count configuration (`D_LED1`, `D_LED2`, `1–256` LEDs) with persistent zone-size restore on boot.
  - **Non-Destructive Master Brightness (`0–100%`) & Effect Speed:** Brightness scales outgoing RGB triplets without overwriting the user's saved base hex colors.
  - Per-device opt-out toggles so mice/keyboards with onboard profiles can be excluded cleanly.
  - **Deterministic Sleep & Shutdown Lights-Out:** `lud` acquires a `delay` sleep/shutdown lock from `org.freedesktop.login1.Manager` (`Inhibit("shutdown:sleep", ...)`). On `PrepareForSleep(true)` or `PrepareForShutdown(true)`, `lud` transmits `#000000` across active zones (if enabled in Settings), flushes the socket, and releases the inhibitor fd in `< 150 ms`.

### 1.2 Interactive AIO Watercooler LCD Studio (`lu-core::aio_lcd`)
- **Transport Architecture (`LcdTransport` Trait):**
  1. **Native `nusb` Direct Bulk/HID Driver (Zero `WinUSB` Swap Needed on Linux):**
     - Supports **Thermalright / ChiZhu USBDISPLAY (`VID 0x87AD:0x70DB` & `0x87CD:0x70DB`)** directly in userspace via `nusb` (`detach_kernel_driver` + `claim_interface`).
     - **Proven `USBLCDNew` Framing:** Contiguous `64-byte` protocol header (magic, panel mode `PM`, sub-mode `SUB`, width/height) + pixel payload sent in **`16 KiB` (`16,384`-byte)** bulk OUT chunks (`32 × 512-byte` USB 2.0 High-Speed MPS), followed by an explicit **Zero-Length Packet (ZLP)** whenever `(64 + payload_len) % 512 == 0` so the controller commits the frame immediately without tearing.
  2. **Multi-Brand Adapter (`liquidctl` / `coolercontrold` Bridge):**
     - Optional pluggable backend driving NZXT Kraken (`Z-series` / `2023` / `Elite`), Corsair Elite LCD, and Lian Li screens via `liquidctl` or `coolercontrold`'s local REST API when present.
- **Broadcast-Grade Pixel & Widget Pipeline:**
  - **Canvas:** Interactive `320×320` (and adaptive `240×240` / `480×480` / `640×640`) WYSIWYG stage with Square/Circle bezel preview, center-snap guides, Z-order layers, bare outlined typography or translucent glass cards.
  - **Resampling & Quantization:** Full GIF89a disposal compositing (`Keep` / `Background` / `RestorePrevious`) → 2-pass separable **Lanczos-3** scaling → Brightness/Contrast/Gamma/Saturation LUT → **Bayer 4×4 ordered dithering** → `RGB565` or `BGR565` (Big-Endian / Little-Endian selectable).
  - **Pre-Baked Binary Frame Cache:** Static background GIF frames are pre-resampled once into `$XDG_CACHE_HOME/lu/lcd_frames/<blake3>.bin`. During live playback, `lud` simply blits dirty `1 Hz` sensor text regions onto the cached `RGB565` buffer—keeping steady-state CPU under **`0.5–1.0%`**.

### 1.3 Zero-Allocation Linux Sensor & Cooling Engine (`lu-core::sensors`)
- **Telemetry Sources:**
  - `/sys/class/hwmon/hwmon*` (`k10temp` / `zenpower`, `coretemp`, motherboard Super I/O `nct6775`/`it87`, NVMe `drivetemp`, `amdgpu`).
  - `/proc/stat` (per-core & total CPU utilization deltas) and `/proc/meminfo`.
  - Dynamic runtime `dlopen("libnvidia-ml.so.1")` for NVIDIA GPU temp/load/power/VRAM (zero hard link dependency on AMD/Intel systems).
- **Zero-Alloc Hot Path:** File descriptors are kept open and read via `pread` into a 64-byte stack buffer parsed directly to `i64`—**zero heap allocations per tick**.

---

## Workspace 2: Audio & Voice Studio (`PipeWire` • `10-Band EQ` • `Local RVC AI Voice`)

### 2.1 Per-Device 10-Band Parametric Speaker EQ
- **No Driver/Registry Hacks:** Implemented natively via `pipewire-rs` (`libpipewire`).
- Attaches a lightweight stereo 64-bit internal coefficient (`f32` I/O) RBJ biquad filter-chain (`31 Hz`, `62 Hz`, `125 Hz`, `250 Hz`, `500 Hz`, `1 kHz`, `2 kHz`, `4 kHz`, `8 kHz`, `16 kHz` + Preamp + True-Peak Soft Limiter) per target PipeWire audio sink (`Audio/Sink`).
- Watches WirePlumber / PipeWire registry events to automatically apply the matching profile when switching between Speakers, USB DACs, HDMI/DP audio, and Bluetooth headsets.
- **Live Coefficient Smoothing:** Band gain drags interpolate coefficients across `128` samples so dragging sliders while music plays produces **zero clicks or zipper noise**.

### 2.2 Non-Destructive `LU Virtual Mic` & Studio Mic DSP
- **Strict Graph Isolation:** Physical microphones (`alsa_input.*`) are **never** modified in place. `lud` registers a persistent virtual source node:
  - Node Name: `lu.virtual_mic` | Description: `LU Virtual Mic` | `media.class = "Audio/Source/Virtual"`.
- Users can select their raw physical mic for clean calls or `LU Virtual Mic` in Discord, Steam, OBS, and browsers at any time—with per-input-source saved presets.
- **Lock-Free RT Studio Chain:**
  1. `80 Hz` 2nd-order Butterworth high-pass rumble cut
  2. Downward soft-knee Noise Gate / Expander
  3. Optional low-CPU neural denoiser (`nnnoiseless` pure-Rust RNNoise)
  4. 10-Band Parametric Studio Mic EQ + De-Esser
  5. Optical-style RMS Compressor + `-0.5 dBFS` Brickwall Limiter
  6. Optional **YIN Chromatic/Scale Auto-Tune** & Formant-Sculpted Instant DSP Voices

### 2.3 100% Local RVC v2 AI Neural Voice Changer (`ort` ONNX Runtime)
- **Lazy GPU Acceleration:** Loads ONNX models on demand via `ort` using the best available Linux execution provider:
  - **AMD Radeon:** `ROCm` / `MIGraphX` (or `WebGPU`/`Vulkan` fallback)
  - **NVIDIA GeForce:** `CUDA` / `TensorRT`
  - **Intel Arc / Universal:** `OpenVINO` / CPU `AVX2`/`AVX-512`
- **Proven 3-Mode Streaming DSP Engines (Ported from WAOM):**
  - **Method A — Fast Causal SOLA (`~115 ms`):** Lowest latency with pitch-period SOLA crossfade alignment, speech-gated fast AGC, and `300 ms` sentence-tail hangover.
  - **Method B — High-Context Lookahead HD (`~210 ms`):** `50 ms` ContentVec future lookahead + `960 ms` persistent feature context ring and continuity-locked F0 gap bridging.
  - **Method C — Hybrid Consonant-Preserving (`~150 ms`):** Time-aligned `>3.2 kHz` clean sibilant/fricative residual injection (`s/sh/f/t/k/p`) paired with a `3:1` soft-knee expander.
- **Clean VRAM & Heap Reclamation:** Toggling AI Voice **OFF** drops all `ort::Session` buffers and calls `libc::malloc_trim(0)` so unused model VRAM and heap return cleanly to the OS.

---

## Workspace 3: Camera Studio (`V4L2` • `Anker Guardian` • `Virtual Camera`)

### 3.1 Out-of-Band V4L2 Hardware Tweaker & Focus-Lock Guardian
- **Non-Interrupting Hardware Controls:** Opens `/dev/video*` with `O_RDWR | O_NONBLOCK` and issues `VIDIOC_QUERY_EXT_CTRL`, `VIDIOC_G_EXT_CTRLS`, and `VIDIOC_S_EXT_CTRLS` *without* calling `VIDIOC_REQBUFS` or `VIDIOC_STREAMON`. Hardware ISP settings (Exposure, Gain, White Balance Kelvin, Sharpness, Backlight Comp, Zoom/Pan/Tilt, Focus) apply live even while Discord, Firefox/Chromium, or OBS owns the video stream.
- **Anker PowerConf C200 / C300 (`VID 0x291A`) Extension Unit & Anti-Hunt Focus-Lock Guardian:**
  - Uses Linux UVC `UVCIOC_CTRL_QUERY` (`linux/uvcvideo.h`) for Anker XU FOV (`65°`/`78°`/`95°`) and anti-flicker registers.
  - **Event-Driven Guardian (`0.0%` idle CPU):** Watches `udev` USB bind events and `inotify` `IN_OPEN` on `/dev/video*`; when a video app opens the webcam and resets autofocus, `lud` re-applies `V4L2_CID_FOCUS_AUTO = 0` and exact `V4L2_CID_FOCUS_ABSOLUTE` within `150 ms`.

### 3.2 `LU Virtual Camera` (`v4l2loopback`)
- **Kernel Loopback Integration:** One-click Polkit setup configures `v4l2loopback` with `exclusive_caps=1 card_label="LU Virtual Camera"` (required so Chromium/Electron/Discord/Zoom enumerate it as a capture camera).
- **Software ISP & AI Effects:**
  - Hardware MJPEG/YUYV/NV12 decode → Studio Color Grading (Temperature, Tint, LUT contrast, Vignette) → Chroma Key Green Screen or lazy-loaded ONNX Portrait Segmentation (Background Blur / Custom Image) → Privacy/Facecam Crop Masks → `NV12`/`YUY2` output to `LU Virtual Camera`.
  - Streams a clean dark **"Camera Paused — LU Studio"** standby frame whenever privacy mute is toggled so connected calls never freeze or crash.

---

## Workspace 4: Files, Archives & Cross-Boot State Migrator

### 4.1 Multi-Tab Virtualized File & Archive Explorer (`lu-core::explorer`)
- **100k-Row Smooth Virtualization:** Built on `GtkColumnView` with fixed-height recycled row cells (zero multi-row drag/click bugs).
- **Linux Power Features:**
  - Background parallel recursive folder sizing (`jwalk`) with `Size (Absolute)` sorting and cached mtime invalidation.
  - Freedesktop Trash (`~/.local/share/Trash` / `.Trash-$UID`) soft delete + `Shift+Delete` permanent delete with destructive confirmation dialog.
  - **Locking Process Resolver:** Scans `/proc/*/fd` and `/proc/*/maps` on locked files or busy mounts to display the exact locking PID, binary name, and optional polite `SIGTERM` action.
  - **1-Click `.iso` & Disk Mounter:** Integrates with `org.freedesktop.UDisks2` over DBus (`Filesystem.Mount` / `LoopSetup` / `Unmount`) without root prompts.
  - **Built-In Archive Engine:** Streaming compress/extract/browse for `.tar.zst`, `.tar.gz`, `.tar.xz`, `.zip`, `.7z`, and `.rar` with optional `org.freedesktop.secrets` keyring password storage.
  - **Instant Inspector Preview:** Line-numbered UTF-8 syntax/text preview + automatic `xxd`-style 16-byte hex + ASCII dump for binary files, plus multi-drive regex/size/date search.

### 4.2 Linux & Windows-to-Linux State / Game-Save Migrator (`lu-core::migrator`)
- **Tokenized Cross-Install Discovery:**
  - **Linux Dotfiles & App State:** `~/.config`, `~/.local/share` (smart cache ignore-list stripping `Cache`, `GPUCache`, `Code Cache`, `mesa_shader_cache`, `Trash`), `~/.ssh`, `~/.gnupg`, `~/.gitconfig`, Flatpak `~/.var/app/<app-id>/config|data`.
  - **Native + Proton / Wine Game Saves (`20,000+` Ludusavi DB):** Scans native Linux saves, Steam `steamapps/compatdata/<appid>/pfx/drive_c/users/steamuser/`, Heroic, Lutris, Bottles, and 13+ console emulators (RPCS3, PCSX2, Dolphin, Ryujinx, Cemu, RetroArch, PPSSPP, Vita3K, shadPS4).
  - **Package Inventory Export:** Snapshots explicit user-installed packages across `pacman -Qqe` / AUR, `apt-mark showmanual`, `dnf repoquery --userinstalled`, `flatpak list --app`, and `cargo install --list` for 1-click fresh-distro bootstrap.
- **Snapshot Integrity & Cross-Boot WAOM Bridge:**
  - Uses instant read-only **Btrfs snapshots** where available (or SQLite-safe online backup fallback on `ext4`/`xfs`), multi-threaded **Zstd** compression, **Blake3 + SHA-256** manifests, and a mandatory **Dry-Run Diff Preview** before every restore.
  - **Windows WAOM Migration Bridge:** Can mount/read an existing **WAOM** backup archive or secondary NTFS Windows drive and automatically map `%APPDATA%` / `%LOCALAPPDATA%` / `Saved Games` saves directly into the matching Linux Steam Proton `compatdata/<appid>/pfx/` prefix!

---

## Workspace 5: System, Display & Gaming Hub (`lu-core::system`)

### 5.1 Multi-Monitor Display Topology Auto-Switcher
- **EDID-Anchored Fingerprinting:** Identifies monitors by SHA-256 of `(Manufacturer + Model + Serial)` from `/sys/class/drm/card*-*/edid` rather than unstable connector names (`DP-1` vs `DP-2`).
- **Compositor Backend Adapters:**
  - **KDE Plasma (Wayland/X11):** `kscreen-doctor` / KScreen DBus config API
  - **GNOME (Wayland/X11):** `org.gnome.Mutter.DisplayConfig` (`GetCurrentState` / `ApplyMonitorsConfig`)
  - **Hyprland / Sway / wlroots:** `hyprctl` UNIX socket / `wlr-output-management-unstable-v1`
  - **Generic X11:** `XRandR`
- Automatically applies the saved `1-screen`, `2-screen`, or `3+-screen` profile (resolution, max Hz, VRR/Adaptive Sync, HDR, scale, primary monitor, rotation) upon `udev` DRM hotplug events.

### 5.2 Linux Gaming, Latency & Safe Cleaner Hub (Mandatory Undo Ledger)
- **Every Tweak Writes an Undo Entry First (`~/.local/state/lu/tweak_undo_ledger.json`):**
  - CPU Governor (`performance` / `schedutil` / `powersave`) & AMD/Intel EPP (`energy_performance_preference`).
  - Kernel Gaming Tweaks: `vm.max_map_count = 2147483642` (fixes crashes in Star Citizen, Hogwarts Legacy, CS2/Deadlock under Proton), `kernel.split_lock_mitigate = 0` (prevents severe FPS drops in older DX11 games), and Feral `gamemoded` status verification.
  - **Live PipeWire Quantum Switcher:** Instant non-destructive `pw-metadata -n settings 0 clock.force-quantum` toggle (`128` ultra-low latency gaming ↔ `0` default dynamic power-saving).
  - **Safe Reclaim Cleaner (with Dry-Run Byte Preview):** Stale package manager caches, old systemd journals, crash dumps (`coredumpctl`), thumbnail caches, and optional Mesa/NVIDIA/Proton shader caches (*never* touches browser passwords, cookies, or active sessions).

### 5.3 Unified Startup, Firmware & Permission Doctor
- **Single-Table Linux Startup Manager:** Aggregates `systemd --user` services, `systemd --user` timers, `~/.config/autostart/*.desktop`, and `/etc/xdg/autostart/*.desktop` (toggling system entries cleanly via user-level `Hidden=true` overrides per the Freedesktop Autostart spec, never deleting `/etc` package files!).
- **Firmware & Driver Health:** Queries `org.freedesktop.fwupd` over DBus for motherboard/NVMe/peripheral LVFS firmware updates alongside Mesa, Vulkan ICD, NVIDIA/AMDGPU kernel module, and `dkms` health checks.
- **1-Click `udev` Permission Doctor:** Audits `/dev/bus/usb`, `hidraw`, `i2c-dev` (for OpenRGB RAM/motherboard SMBus), `v4l2loopback`, and user groups—offering a single Polkit-authenticated button to install `99-lu-hardware.rules` and verify rootless device access.
