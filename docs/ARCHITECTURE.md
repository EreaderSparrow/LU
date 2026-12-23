# System Architecture — LU (Linux Utility)

## 1. Language & UI Toolkit Selection Rationale

A core goal for **LU** is **maximum UX quality, real-time DSP/video fidelity, and sleek visual responsiveness** built on a naturally lean Linux-native foundation—so we never pay for Electron/WebView or GC runtime overhead, and can optimize from a position of strength rather than cutting corners upfront.

### Why 100% Native Rust + GTK4 (`gtk4-rs` / `Relm4`)?

| Candidate Stack | Typical Baseline Footprint | RT Audio / USB Safety | Linux Desktop & Wayland Fit | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| **Rust + GTK4 (`Relm4`) + Custom CSS** | **Naturally lean (`lud` daemon + `lu` UI; `0 MB` UI when closed)** | **Zero GC pauses**, zero-cost C FFI to `libpipewire`, `v4l2`, `nusb` | Native Wayland & X11 fractional scaling, `GtkColumnView` 100k-row virtualization, native popovers & DnD, zero-copy `GdkDmabufTexture` | **SELECTED** |
| **Rust + Tauri (WebKitGTK)** | `~140–280 MB` (`WebKitWebProcess` + `WebKitNetworkProcess`) | Good backend, heavy IPC to JS | High VRAM/compositor overhead; frequent NVIDIA Wayland DMA-BUF quirks | Rejected (WebView overhead) |
| **C# / .NET 9 + Avalonia** | `~95–165 MB` (CLR + GC heap + Skia) | GC stop-the-world pauses risk PipeWire `<10 ms` `xrun` glitches; manual FFI for every Linux `ioctl` | Custom drawn (non-native popovers/menus on Wayland) | Rejected (RT audio GC pauses) |
| **Rust + `iced`** | `~55–90 MB` (permanent `wgpu` swapchain) | Excellent backend | Lacks out-of-the-box 100k-row virtualized multi-column explorer tables & Wayland popup menus escaping window bounds | Rejected (Explorer & menu UX gaps) |
| **C++20 + Qt6** | `~45–75 MB` | Fast, but manual memory/aliasing risks in concurrent USB/DSP pipelines | Strong on KDE, heavier runtime dependencies | Rejected (Rust memory & thread safety wins) |

> **Important Note on GTK4 Styling:** LU uses **pure `gtk4` (`gtk4-rs` + `Relm4`) with a custom Google Antigravity CSS Design System (`GtkCssProvider`)**, **not** stock GNOME `libadwaita` oversized headerbars. This gives LU a crisp, compact, IDE-grade dark aesthetic identical across KDE Plasma, GNOME, Hyprland, Sway, Cinnamon, and COSMIC while keeping GTK4's battle-tested accessibility, text shaping, Wayland popovers, and virtualized tables.

---

## 2. Two-Process Daemon-First Split (`lud` + `lu` + `luctl`)

In WAOM on Windows, hardware loops initially lived inside `WAOM.exe`, which later forced a complex `WAOM_IdleBackground.exe` process handoff whenever the user closed the window.

LU eliminates process handoffs completely through a **Daemon-First Architecture**:

```mermaid
flowchart LR
    subgraph Userspace["User Session (Unprivileged UID >= 1000)"]
        UI["lu (GTK4 + Relm4 Studio UI)\nRich GPU-Accelerated Dark UI | 0 MB when closed"]
        CLI["luctl (Fast CLI / Keybinds)"]
        Tray["StatusNotifierItem (ksni)\nOptional Minimal Tray Menu"]
        Daemon["lud (Headless Rust Daemon)\nEvent-Driven & Always-Ready"]
    end

    subgraph KernelAndServices["Linux Kernel & Session Buses"]
        PW["PipeWire Graph\n10-Band EQ & LU Virtual Mic"]
        USB["USB / HID (nusb + udev uaccess)\nThermalright / AIO LCD & OpenRGB"]
        V4L2["V4L2 + v4l2loopback\nAnker Guardian & LU Virtual Cam"]
        HWMON["/sys/class/hwmon + DRM\nLive Hardware Telemetry"]
        Polkit["Polkit One-Shot Helper\n(udev install / sysctl tweaks only)"]
    end

    UI <-->|"lud.sock (Control RPC)\n+ memfd (Zero-Copy Frames/Meters)"| Daemon
    CLI <-->|"lud.sock"| Daemon
    Daemon --- Tray
    Daemon <--> PW
    Daemon <--> USB
    Daemon <--> V4L2
    Daemon <-- HWMON
    UI -.->|"Explicit User Action Only"| Polkit
```

### Core Lifecycle Guarantees
1. **Zero-Glitch UI Open/Close:** `lud` starts via `systemd --user` (`lud.service`) on login and exclusively holds active USB LCD, OpenRGB, PipeWire, and V4L2 handles. Opening `lu`, closing `lu`, or even `kill -9` on `lu` causes **0 ms** interruption to hardware or voice chat.
2. **Event-Driven When Idle, Full Power When Active:** When no active job or animation is running and `lu` is closed, `lud` rests quietly in `epoll` waiting on `udev` hotplug events, PipeWire graph changes, `logind` sleep/shutdown signals, and `lud.sock` connections. When the user triggers heavy work (multi-drive regex search, Zstd backup, AI voice/camera inference), `lud` scales across available cores/GPU cleanly and releases working buffers back to the OS once finished.
3. **Observer-Gated UI Previews:** `lud` streams high-rate UI spectrum FFTs and Camera Studio preview frames while `lu` is open on that workspace, and stops generating UI-only preview frames automatically when the window closes.

---

## 3. Threading & Memory Discipline Inside `lud`

Rather than imposing artificial resource caps that starve heavy tasks or leaving 32 idle threads permanently spinning when nothing is happening, `lud` right-sizes each workload:

1. **Responsive Control Runtime + Elastic Heavy-Job Workers:**
   - Dedicated low-latency async runtime (`lud-ctrl`) handling `lud.sock` IPC, DBus (`logind`, `udisks2`, display portals), `udev` hotplug events, OpenRGB TCP socket, and atomic config saves—paired with elastic parallel workers (`rayon` / `spawn_blocking`) that spin up at full multi-core speed for directory sizing, Blake3/SHA-256 verification, and Zstd archive/backup jobs, then park/reclaim cleanly when done.
2. **Hard Real-Time Audio Thread (Managed by `libpipewire`):**
   - Runs at PipeWire's real-time `SCHED_FIFO` / RTKit priority.
   - **Zero allocations, zero mutexes, zero syscalls** (ensuring glitch-free audio quality under heavy system load). Reads DSP coefficients from a cache-line-aligned atomic parameter struct (`Arc<AudioParamBlock>`) and exchanges audio frames with the optional ONNX RVC worker via lock-free `rtrb` ring buffers.
3. **On-Demand Hardware & AI Stream Workers:**
   - `lud-lcd`: Paced frame-composer & `nusb` bulk transfer loop (runs at full GIF frame fidelity or `1 Hz` static-clock tick; parks cleanly if AIO LCD control is disabled).
   - `lud-vcam`: V4L2 capture → GPU/CPU ISP → `v4l2loopback` writer thread (active while `LU Virtual Camera` is toggled ON or Camera Studio preview is open).
   - `lud-rvc`: Dedicated inference thread loading `ort` (ONNX Runtime) sessions on demand when AI Neural Voice is enabled. Calling **Disable AI Voice** drops the `ort::Session` and calls `libc::malloc_trim(0)` so unused heap and VRAM return to the OS cleanly.

---

## 4. IPC Protocol: `lud.sock` + `memfd` Shared Memory

- **Socket Path:** `$XDG_RUNTIME_DIR/lu/lud.sock` (directory mode `0700`, socket mode `0600`).
- **Peer Verification:** `lud` inspects `SO_PEERCRED` on every accepted connection and rejects any UID not matching its own effective UID.
- **Control Framing (`lu-protocol`):**
  - `4-byte` little-endian payload length (`max 4 MiB`) + **MessagePack (`rmp-serde`)** envelope:
    - `ClientMessage::Request { id: u64, payload: RequestPayload }`
    - `ClientMessage::Subscribe { topics: BitFlags<TelemetryTopic> }`
    - `ClientMessage::CancelJob { job_id: u64 }`
    - `DaemonMessage::Response { id: u64, result: Result<ResponsePayload, LuError> }`
    - `DaemonMessage::Event { topic: TelemetryTopic, payload: EventPayload }` *(batched cleanly to match UI frame pacing without flooding the socket)*
- **Zero-Copy High-Bandwidth Ring (`memfd_create` + `SCM_RIGHTS`):**
  - Live Camera Studio frames (`1920×1080` / `1280×720` `RGBA8` or `NV12`), live `320×320` AIO LCD preview bitmaps, and real-time audio spectrum bars are **never** serialized over socket bytes.
  - Instead, `lud` creates a triple-buffered `memfd` sealed shared-memory region (`F_ADD_SEALS: F_SEAL_SHRINK | F_SEAL_GROW`) with an atomic write-index header and passes the read-only file descriptor once over `lud.sock` via `SCM_RIGHTS`. `lu-ui` wraps the `mmap` slice directly into a `gdk::MemoryTexture` (or `DmabufTexture`) for near-zero-CPU rendering.

---

## 5. Unprivileged Security Model (`udev` + Scoped Polkit)

Running desktop apps or PipeWire clients via `sudo` on Linux is an anti-pattern that breaks Wayland display sockets, user audio routing, and `~/.config` permissions.

### Tier 1: Zero-Prompt Seat-Scoped Hardware Access (`packaging/udev/99-lu-hardware.rules`)
Installed once via LU's built-in **1-Click Permission Doctor**, using systemd's `TAG+="uaccess"` ACL mechanism (which dynamically grants read/write ACLs *only* to the physically logged-in active seat user, superior to insecure `MODE="0666"`):

```udev
# Thermalright / ChiZhu USBDISPLAY AIO Watercooler LCDs
SUBSYSTEM=="usb", ATTR{idVendor}=="87ad", ATTR{idProduct}=="70db", TAG+="uaccess"
SUBSYSTEM=="usb", ATTR{idVendor}=="87cd", ATTR{idProduct}=="70db", TAG+="uaccess"

# Anker PowerConf C200 / C300 UVC & Recovery Devices (V4L2 uaccess is standard, hidraw if needed)
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="291a", TAG+="uaccess"
```
*(OpenRGB device rules use upstream `60-openrgb.rules` `uaccess` tags.)*

### Tier 2: One-Shot Audited Polkit Helper (`lu-privileged-helper`)
Invoked via Polkit (`com.vytalion.lu.policy`) **only** when the user clicks an explicit system-level action:
1. Installing/updating `/etc/udev/rules.d/99-lu-hardware.rules` + `udevadm control --reload-rules && udevadm trigger`.
2. Provisioning `/etc/modules-load.d/lu-v4l2loopback.conf` and `/etc/modprobe.d/lu-v4l2loopback.conf` (`exclusive_caps=1 card_label="LU Virtual Camera"`).
3. Applying reversible system-wide gaming sysctls (`/etc/sysctl.d/99-lu-gaming.conf`, CPU governor sysfs writes) after recording the original value in the Undo Ledger.

The helper validates strongly typed CLI subcommands (never arbitrary shell strings!), performs the single atomic operation, and exits immediately.

---

## 6. XDG Storage, Atomic Persistence & Portable Config Bundles

### Directory Layout
| Purpose | XDG Variable & Default Path | Contents |
| :--- | :--- | :--- |
| **Configuration** | `$XDG_CONFIG_HOME/lu/` (`~/.config/lu/`) | `settings.toml`, `rgb_profiles.json`, `aio_lcd_presets.json`, `audio_profiles.json`, `camera_studio.json`, `display_topologies.json` |
| **Persistent State** | `$XDG_STATE_HOME/lu/` (`~/.local/state/lu/`) | `tweak_undo_ledger.json`, `config_backups/`, `logs/lud.log` |
| **Ephemeral Cache** | `$XDG_CACHE_HOME/lu/` (`~/.cache/lu/`) | `lcd_frames/*.bin`, `folder_sizes.bin`, `onnx_cache/` |
| **Runtime IPC** | `$XDG_RUNTIME_DIR/lu/` (`/run/user/$UID/lu/`) | `lud.sock`, `lud.pid` |

### Crash-Proof Atomic File Write Contract
Every persisted config write in `lu-core` must pass through `atomic_write_config(path, bytes)`:
1. Serialize with explicit `schema_version: u32`.
2. Write to `<filename>.tmp.<pid>` in the same directory and call `File::sync_all()` (`fsync`).
3. If `<filename>` exists, copy/hardlink it to `<filename>.bak`.
4. Atomically replace via POSIX `std::fs::rename(<tmp>, <filename>)` and `sync_all()` on the parent directory.
5. On startup load, if primary deserialization fails, automatically fall back to `.bak` and emit a non-fatal warning toast rather than wiping user presets.

### Full Backup Bundle (`.lucfg.zst`) & Windows WAOM Import
- **Native Export/Restore:** Exports all `~/.config/lu/*` presets and custom AIO LCD GIF assets into a single Zstd-compressed, Blake3/SHA-256 checksummed `.lucfg.zst` archive (creating an automatic pre-restore snapshot in `~/.local/state/lu/config_backups/`).
- **Cross-OS WAOM Preset Importer:** Directly parses WAOM `.waomcfg.json` bundles from Windows to import compatible 10-Band EQ curves, `320×320` AIO LCD widget layouts, RGB color presets, and Camera Studio UVC values without re-creating them by hand.
