use std::ffi::CString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

use crate::camera::v4l2_controls::enforce_manual_focus_lock_out_of_band;
use crate::now_unix_ms;

/// Zero-polling (`0.0%` idle CPU) Linux `inotify` (`IN_OPEN`) Focus-Lock Guardian.
///
/// Sleeps indefinitely in kernel `poll()` until an external application (Discord, Firefox,
/// Chromium, OBS, Zoom) opens the watched `/dev/video*` node, then re-applies
/// `V4L2_CID_FOCUS_AUTO = 0` + `V4L2_CID_FOCUS_ABSOLUTE` at `+200 ms`, `+650 ms`, and `+1250 ms`
/// to defeat Anker `PowerConf` C200 firmware stream-init autofocus resets.
pub struct FocusLockGuardian {
    enabled: Arc<AtomicBool>,
    manual_focus: Arc<AtomicI32>,
    suppress_until_ms: Arc<AtomicU64>,
    enforcements: Arc<AtomicU64>,
    wake_efd: i32,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FocusLockGuardian {
    pub fn start(
        dev_path: String,
        initial_enabled: bool,
        initial_focus: i32,
        enforcements: Arc<AtomicU64>,
        suppress_until_ms: Arc<AtomicU64>,
    ) -> Option<Self> {
        // SAFETY: `eventfd` with valid flags returns `-1` on error or a fresh fd.
        let wake_efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake_efd < 0 {
            return None;
        }

        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let manual_focus = Arc::new(AtomicI32::new(initial_focus));
        let stop = Arc::new(AtomicBool::new(false));

        let en_cl = Arc::clone(&enabled);
        let foc_cl = Arc::clone(&manual_focus);
        let sup_cl = Arc::clone(&suppress_until_ms);
        let cnt_cl = Arc::clone(&enforcements);
        let st_cl = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("lud-cam-guard".to_owned())
            .spawn(move || {
                run_guardian_loop(
                    &dev_path, wake_efd, &en_cl, &foc_cl, &sup_cl, &cnt_cl, &st_cl,
                );
            })
            .ok()?;

        Some(Self {
            enabled,
            manual_focus,
            suppress_until_ms,
            enforcements,
            wake_efd,
            stop,
            handle: Some(handle),
        })
    }

    pub fn update_target(&self, enabled: bool, manual_focus: i32) {
        self.enabled.store(enabled, Ordering::Release);
        self.manual_focus.store(manual_focus, Ordering::Release);
    }

    /// Suppresses `IN_OPEN` self-triggers for `window_ms` while `lud` opens `/dev/videoN` itself.
    pub fn mark_internal_open(&self, window_ms: u64) {
        self.suppress_until_ms
            .store(now_unix_ms().saturating_add(window_ms), Ordering::Release);
    }

    pub fn enforcements(&self) -> u64 {
        self.enforcements.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let one: u64 = 1;
        // SAFETY: Writing an 8-byte `u64` wakes `poll()` on `eventfd`.
        let _ = unsafe { libc::write(self.wake_efd, (&raw const one).cast(), 8) };
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if self.wake_efd >= 0 {
            // SAFETY: `wake_efd` is closed exactly once on shutdown.
            let _ = unsafe { libc::close(self.wake_efd) };
            self.wake_efd = -1;
        }
    }
}

impl Drop for FocusLockGuardian {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_guardian_loop(
    dev_path: &str,
    wake_efd: i32,
    enabled: &AtomicBool,
    manual_focus: &AtomicI32,
    suppress_until_ms: &AtomicU64,
    enforcements: &AtomicU64,
    stop: &AtomicBool,
) {
    let Ok(c_path) = CString::new(dev_path) else {
        return;
    };
    // SAFETY: `inotify_init1` with valid flags has no memory hazards.
    let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if inotify_fd < 0 {
        return;
    }
    // SAFETY: `c_path` is NUL-terminated.
    let wd = unsafe { libc::inotify_add_watch(inotify_fd, c_path.as_ptr(), libc::IN_OPEN) };
    if wd < 0 {
        // SAFETY: `inotify_fd` is valid and owned by this function.
        let _ = unsafe { libc::close(inotify_fd) };
        return;
    }

    let mut event_buf = [0_u8; 512];
    while !stop.load(Ordering::Acquire) {
        let mut pfds = [
            libc::pollfd {
                fd: wake_efd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: inotify_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` is a 2-element stack array; `-1` sleeps with 0% CPU until kernel wakeup.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 || stop.load(Ordering::Acquire) || (pfds[0].revents & libc::POLLIN) != 0 {
            break;
        }
        if (pfds[1].revents & libc::POLLIN) == 0 {
            continue;
        }

        // Drain all queued inotify events.
        let mut saw_open = false;
        loop {
            // SAFETY: `event_buf` is a 512-byte stack buffer.
            let n =
                unsafe { libc::read(inotify_fd, event_buf.as_mut_ptr().cast(), event_buf.len()) };
            if n <= 0 {
                break;
            }
            saw_open = true;
        }

        if !saw_open || !enabled.load(Ordering::Acquire) {
            continue;
        }
        if now_unix_ms() <= suppress_until_ms.load(Ordering::Acquire) {
            continue;
        }

        // External app opened the webcam! Defeat stream-init autofocus resets (+200ms, +650ms, +1250ms).
        for settle_ms in [200_i32, 450, 600] {
            if wait_wake_or_timeout(wake_efd, settle_ms) || stop.load(Ordering::Acquire) {
                break;
            }
            // Drain any secondary opens from the same app negotiating formats before our enforcement open.
            drain_inotify_nonblocking(inotify_fd, &mut event_buf);
            if !enabled.load(Ordering::Acquire) {
                break;
            }
            let target_focus = manual_focus.load(Ordering::Acquire);
            suppress_until_ms.store(now_unix_ms().saturating_add(160), Ordering::Release);
            if enforce_manual_focus_lock_out_of_band(dev_path, target_focus).is_ok() {
                enforcements.fetch_add(1, Ordering::Relaxed);
            }
            drain_inotify_nonblocking(inotify_fd, &mut event_buf);
        }
    }

    // SAFETY: `inotify_fd` is owned exclusively by this thread and closed once on exit.
    let _ = unsafe { libc::close(inotify_fd) };
}

fn drain_inotify_nonblocking(inotify_fd: i32, buf: &mut [u8]) {
    loop {
        // SAFETY: `buf` is a valid mutable slice.
        let n = unsafe { libc::read(inotify_fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

fn wait_wake_or_timeout(wake_efd: i32, timeout_ms: i32) -> bool {
    let mut pfd = libc::pollfd {
        fd: wake_efd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: Single `pollfd` on stack.
    let rc = unsafe { libc::poll(&raw mut pfd, 1, timeout_ms) };
    rc > 0 && (pfd.revents & libc::POLLIN) != 0
}
