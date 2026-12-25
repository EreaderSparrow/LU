use std::os::fd::{AsRawFd, OwnedFd};

#[derive(Debug, Clone, Copy, Default)]
pub struct CpuJiffies {
    pub active: u64,
    pub total: u64,
}

pub fn pread_into_slice(fd: &OwnedFd, buf: &mut [u8]) -> usize {
    // SAFETY: `fd` is valid and `buf` is exclusively borrowed for `buf.len()` bytes.
    let rc = unsafe {
        libc::pread(
            fd.as_raw_fd(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            buf.len(),
            0,
        )
    };
    if rc <= 0 {
        0
    } else {
        usize::try_from(rc).unwrap_or(0)
    }
}

pub fn pread_i64(fd: &OwnedFd) -> Option<i64> {
    let mut stack_buf = [0_u8; 64];
    let n = pread_into_slice(fd, &mut stack_buf);
    if n == 0 {
        return None;
    }
    parse_ascii_i64(&stack_buf[..n])
}

pub fn pread_u64(fd: &OwnedFd) -> Option<u64> {
    pread_i64(fd).and_then(|v| u64::try_from(v).ok())
}

#[expect(clippy::cast_precision_loss)]
pub fn pread_millideg_c(fd: &OwnedFd) -> Option<f32> {
    let raw = pread_i64(fd)?;
    let c = raw as f32 / 1000.0;
    // Filter disconnected/disabled Super I/O thermistor sentinel values.
    (0.5..=145.0).contains(&c).then_some(c)
}

pub fn parse_ascii_i64(bytes: &[u8]) -> Option<i64> {
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if idx >= bytes.len() {
        return None;
    }
    let negative = if bytes[idx] == b'-' {
        idx += 1;
        true
    } else if bytes[idx] == b'+' {
        idx += 1;
        false
    } else {
        false
    };
    let start = idx;
    let mut acc: i64 = 0;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        acc = acc
            .checked_mul(10)?
            .checked_add(i64::from(bytes[idx] - b'0'))?;
        idx += 1;
    }
    if idx == start {
        return None;
    }
    Some(if negative { -acc } else { acc })
}

#[expect(clippy::cast_precision_loss)]
fn compute_jiffies_delta_pct(prev: &mut CpuJiffies, next: CpuJiffies) -> f32 {
    let d_total = next.total.saturating_sub(prev.total);
    let d_active = next.active.saturating_sub(prev.active);
    *prev = next;
    if d_total == 0 {
        0.0
    } else {
        ((d_active as f32 / d_total as f32) * 100.0).clamp(0.0, 100.0)
    }
}

pub fn parse_proc_stat_bytes(
    bytes: &[u8],
    prev_total: &mut CpuJiffies,
    prev_cores: &mut Vec<CpuJiffies>,
) -> (f32, Vec<f32>) {
    let mut total_pct = 0.0;
    let mut per_core = Vec::with_capacity(prev_cores.len());
    let mut core_idx = 0;

    for line in bytes.split(|&b| b == b'\n') {
        if !line.starts_with(b"cpu") {
            continue;
        }
        let is_aggregate = line.starts_with(b"cpu ");
        let is_core = line.len() > 3 && line[3].is_ascii_digit();
        if !is_aggregate && !is_core {
            continue;
        }

        let Some(jiffies) = parse_cpu_jiffies_line(line) else {
            continue;
        };
        if is_aggregate {
            total_pct = compute_jiffies_delta_pct(prev_total, jiffies);
        } else {
            if core_idx >= prev_cores.len() {
                prev_cores.push(jiffies);
                per_core.push(0.0);
            } else {
                per_core.push(compute_jiffies_delta_pct(
                    &mut prev_cores[core_idx],
                    jiffies,
                ));
            }
            core_idx += 1;
        }
        if is_core {
            let _ = core_idx;
        }
    }
    (total_pct, per_core)
}

fn parse_cpu_jiffies_line(line: &[u8]) -> Option<CpuJiffies> {
    // Fields: user nice system idle iowait irq softirq steal
    let mut cols = line
        .split(u8::is_ascii_whitespace)
        .filter(|tok| !tok.is_empty());
    let _label = cols.next()?;
    let mut vals = [0_u64; 8];
    for slot in &mut vals {
        let Some(tok) = cols.next() else {
            break;
        };
        *slot = u64::try_from(parse_ascii_i64(tok)?.max(0)).unwrap_or(0);
    }
    let idle_all = vals[3].saturating_add(vals[4]);
    let active = vals[0]
        .saturating_add(vals[1])
        .saturating_add(vals[2])
        .saturating_add(vals[5])
        .saturating_add(vals[6])
        .saturating_add(vals[7]);
    Some(CpuJiffies {
        active,
        total: active.saturating_add(idle_all),
    })
}

pub fn parse_proc_meminfo_bytes(bytes: &[u8]) -> (u64, u64, u64, u64) {
    let mut mem_total = 0_u64;
    let mut mem_avail = 0_u64;
    let mut swap_total = 0_u64;
    let mut swap_free = 0_u64;

    for line in bytes.split(|&b| b == b'\n') {
        if let Some(rest) = line.strip_prefix(b"MemTotal:") {
            mem_total = parse_kib_field(rest);
        } else if let Some(rest) = line.strip_prefix(b"MemAvailable:") {
            mem_avail = parse_kib_field(rest);
        } else if let Some(rest) = line.strip_prefix(b"SwapTotal:") {
            swap_total = parse_kib_field(rest);
        } else if let Some(rest) = line.strip_prefix(b"SwapFree:") {
            swap_free = parse_kib_field(rest);
        }
    }
    (mem_total, mem_avail, swap_total, swap_free)
}

fn parse_kib_field(rest: &[u8]) -> u64 {
    parse_ascii_i64(rest)
        .and_then(|v| u64::try_from(v).ok())
        .map_or(0, |kib| kib.saturating_mul(1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_alloc_ascii_and_proc_parsers_handle_edge_cases() {
        assert_eq!(parse_ascii_i64(b"  54250\n"), Some(54_250));
        assert_eq!(parse_ascii_i64(b"-128000\n"), Some(-128_000));
        assert_eq!(parse_ascii_i64(b"invalid"), None);

        let stat1 = b"cpu  100 0 50 850 0 0 0 0\ncpu0 50 0 25 425 0 0 0 0\n";
        let stat2 = b"cpu  200 0 100 950 0 0 0 0\ncpu0 100 0 50 475 0 0 0 0\n";
        let mut prev_total = CpuJiffies::default();
        let mut prev_cores = Vec::new();
        let _ = parse_proc_stat_bytes(stat1, &mut prev_total, &mut prev_cores);
        let (total_pct, cores_pct) = parse_proc_stat_bytes(stat2, &mut prev_total, &mut prev_cores);
        // Delta active = 150, delta idle = 100 -> 150 / 250 = 60.0%
        assert!((total_pct - 60.0).abs() < 0.01);
        assert_eq!(cores_pct.len(), 1);
        assert!((cores_pct[0] - 60.0).abs() < 0.01);

        let mem = b"MemTotal:       32768000 kB\nMemAvailable:   24576000 kB\nSwapTotal:       8192000 kB\nSwapFree:        8192000 kB\n";
        let (tot, avail, stot, sfree) = parse_proc_meminfo_bytes(mem);
        assert_eq!(tot, 32_768_000 * 1024);
        assert_eq!(avail, 24_576_000 * 1024);
        assert_eq!(stot, sfree);
    }
}
