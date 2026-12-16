//! Per-process system RAM on Linux (the `ram` module off Windows).
//!
//! * Private bytes  = Private_Clean + Private_Dirty from
//!   `/proc/<pid>/smaps_rollup` (the Linux analogue of Task Manager's
//!   private working set). Falls back to RssAnon from `/proc/<pid>/status`
//!   (private anonymous RSS) when smaps_rollup is unreadable.
//! * Working set    = Rss from smaps_rollup; falls back to VmRSS from
//!   `/proc/<pid>/status` (world-readable) when smaps_rollup is not.
//! * System totals  = MemTotal/MemAvailable from `/proc/meminfo`.
//! Same public interface as ram.rs so main.rs needs no cfg branches.

#[derive(Clone)]
pub struct ProcRam {
    pub pid: u32,
    pub name: String,
    pub private: u64,
    pub working_set: u64,
}

#[derive(Clone, Copy)]
pub struct SystemMemory {
    pub load_pct: u32,
    pub total: u64,
    pub avail: u64,
}

fn proc_name(pid: u32, buf: &mut String) {
    buf.clear();
    if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        if let Some(name) = exe.file_name() {
            buf.push_str(&name.to_string_lossy());
            return;
        }
    }
    if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        buf.push_str(comm.trim());
    }
}

/// `<n> kB` from status/smaps lines -> bytes.
fn kb_value(line: &str) -> Option<u64> {
    line.split_whitespace().nth(1)?.parse::<u64>().ok().map(|v| v * 1024)
}

fn parse_smaps_rollup(text: &str) -> (u64, u64) {
    let (mut private, mut rss) = (0u64, 0u64);
    for line in text.lines() {
        if line.starts_with("Private_Clean:") || line.starts_with("Private_Dirty:") {
            private += kb_value(line).unwrap_or(0);
        } else if line.starts_with("Rss:") {
            rss = kb_value(line).unwrap_or(0);
        }
    }
    (private, rss)
}

fn parse_status_mem(text: &str) -> (u64, u64) {
    let (mut private, mut rss) = (0u64, 0u64);
    for line in text.lines() {
        if line.starts_with("RssAnon:") {
            private = kb_value(line).unwrap_or(0);
        } else if line.starts_with("VmRSS:") {
            rss = kb_value(line).unwrap_or(0);
        }
    }
    (private, rss)
}

fn process_mem(pid: u32) -> (u64, u64) {
    if let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")) {
        return parse_smaps_rollup(&text);
    }
    // Unreadable smaps (other users / non-dumpable processes): status is
    // world-readable; RssAnon approximates private resident bytes (omits
    // private file-backed pages), VmRSS is the working set.
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return (0, 0);
    };
    parse_status_mem(&text)
}

/// One entry per running process; slots and name buffers reused across ticks.
pub fn process_ram_into(out: &mut Vec<ProcRam>) {
    out.reserve(512);
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        out.clear();
        return;
    };
    let mut n = 0usize;
    for entry in proc_dir.flatten() {
        let Ok(pid) = entry.file_name().to_str().unwrap_or("").parse::<u32>() else { continue };
        let (private, working_set) = process_mem(pid);
        if n < out.len() {
            let slot = &mut out[n];
            slot.pid = pid;
            proc_name(pid, &mut slot.name);
            slot.private = private;
            slot.working_set = working_set;
            if slot.name.is_empty() {
                continue; // vanished mid-scan; do not emit a nameless row
            }
        } else {
            let mut name = String::new();
            proc_name(pid, &mut name);
            if name.is_empty() {
                continue;
            }
            out.push(ProcRam { pid, name, private, working_set });
        }
        n += 1;
    }
    out.truncate(n);
}

pub fn system_memory() -> Option<SystemMemory> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let (mut total, mut avail) = (0u64, 0u64);
    for line in text.lines() {
        if line.starts_with("MemTotal:") {
            total = kb_value(line).unwrap_or(0);
        } else if line.starts_with("MemAvailable:") {
            avail = kb_value(line).unwrap_or(0);
        }
    }
    if total == 0 {
        return None;
    }
    Some(SystemMemory {
        load_pct: ((total - avail.min(total)) * 100 / total) as u32,
        total,
        avail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kb_parsing() {
        assert_eq!(kb_value("Rss:                 1234 kB"), Some(1234 * 1024));
        assert_eq!(kb_value("VmRSS: 0 kB"), Some(0));
        assert_eq!(kb_value("garbage"), None);
    }

    #[test]
    fn meminfo_shape() {
        let sm = system_memory().expect("meminfo readable on Linux");
        assert!(sm.total > 0 && sm.avail <= sm.total && sm.load_pct <= 100);
    }

    #[test]
    fn smaps_rollup_private_sums_clean_and_dirty() {
        let text = "Rss: 2048 kB\nPss: 1500 kB\nPrivate_Clean: 512 kB\nPrivate_Dirty: 1024 kB\n";
        assert_eq!(parse_smaps_rollup(text), (1536 * 1024, 2048 * 1024));
    }

    #[test]
    fn status_fallback_uses_rss_anon_not_virtual_sizes() {
        let text = "Name:\tkwin_wayland\nVmSize: 9999999 kB\nVmRSS: 675080 kB\n\
                    RssAnon: 182796 kB\nRssFile: 296552 kB\nRssShmem: 195732 kB\n\
                    VmData: 1023960 kB\nVmStk: 132 kB\nVmExe: 84 kB\n";
        assert_eq!(parse_status_mem(text), (182796 * 1024, 675080 * 1024));
    }
}
