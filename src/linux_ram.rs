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

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// smaps_rollup is the expensive file (kernel walks all VMAs); refresh each
/// PID's copy at most this often between ticks. `/proc/<pid>/status` is read
/// on the in-between ticks only for processes whose smaps is unreadable.
const SMAPS_PERIOD: Duration = Duration::from_secs(5);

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

struct SmapsEntry {
    checked: Instant,
    private: u64,
    working_set: u64,
    /// smaps_rollup was not readable (other user / non-dumpable process).
    hidden: bool,
}

#[derive(Default)]
struct RamScanner {
    path: String,
    text: String,
    smaps: HashMap<u32, SmapsEntry>,
    seen: HashSet<u32>,
}

thread_local! {
    static SCANNER: RefCell<RamScanner> = RefCell::new(RamScanner::default());
}

/// Processes whose smaps_rollup could not be read (other users) on the last
/// scan. Updated by `process_ram_into`.
static HIDDEN: AtomicUsize = AtomicUsize::new(0);

pub fn hidden_processes() -> usize {
    HIDDEN.load(Ordering::Relaxed)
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

impl RamScanner {
    /// Read `/proc/<pid>/status` into `self.text` and parse its memory fields.
    fn read_status(&mut self, pid: u32) -> (u64, u64) {
        self.path.clear();
        let _ = write!(self.path, "/proc/{pid}/status");
        self.text.clear();
        if File::open(&self.path)
            .and_then(|mut f| f.read_to_string(&mut self.text))
            .is_ok()
        {
            parse_status_mem(&self.text)
        } else {
            (0, 0)
        }
    }

    /// Try `/proc/<pid>/smaps_rollup`; returns `Some((private, rss))` on success.
    fn read_smaps(&mut self, pid: u32) -> Result<(u64, u64), std::io::Error> {
        self.path.clear();
        let _ = write!(self.path, "/proc/{pid}/smaps_rollup");
        self.text.clear();
        File::open(&self.path)?.read_to_string(&mut self.text)?;
        Ok(parse_smaps_rollup(&self.text))
    }

    fn scan(&mut self, out: &mut Vec<ProcRam>) {
        crate::pdh::name_cache_tick_begin();
        self.seen.clear();
        let Ok(proc_dir) = std::fs::read_dir("/proc") else {
            out.clear();
            self.smaps.clear();
            HIDDEN.store(0, Ordering::Relaxed);
            crate::pdh::name_cache_prune();
            return;
        };
        out.reserve(512);
        let mut n = 0usize;
        for entry in proc_dir.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            crate::pdh::name_cache_mark_alive(pid);
            // Kernel threads have no exe link; cached_proc_name is None and
            // they are skipped before any per-process file is opened.
            let Some(name) = crate::pdh::cached_proc_name(pid) else { continue };
            self.seen.insert(pid);

            let cached = self.smaps.get(&pid).and_then(|e| {
                if e.checked.elapsed() < SMAPS_PERIOD {
                    Some((e.private, e.working_set, e.hidden))
                } else {
                    None
                }
            });
            let (private, working_set) = match cached {
                Some((p, r, false)) => (p, r),
                Some((_, _, true)) => {
                    // smaps unreadable: status is world-readable and cheap, so
                    // track its fallback values every tick.
                    let (p, r) = self.read_status(pid);
                    if let Some(e) = self.smaps.get_mut(&pid) {
                        e.private = p;
                        e.working_set = r;
                    }
                    (p, r)
                }
                None => {
                    // Read status first (cheap, world-readable); it provides
                    // the fallback if smaps_rollup is unreadable.
                    let (sp, sr) = self.read_status(pid);
                    match self.read_smaps(pid) {
                        Ok((p, r)) => {
                            self.smaps.insert(
                                pid,
                                SmapsEntry {
                                    checked: Instant::now(),
                                    private: p,
                                    working_set: r,
                                    hidden: false,
                                },
                            );
                            (p, r)
                        }
                        Err(e) => {
                            let hidden = e.kind() == std::io::ErrorKind::PermissionDenied;
                            // Vanished process: skip rather than keep a ghost row.
                            if e.kind() == std::io::ErrorKind::NotFound {
                                self.smaps.remove(&pid);
                                self.seen.remove(&pid);
                                continue;
                            }
                            self.smaps.insert(
                                pid,
                                SmapsEntry {
                                    checked: Instant::now(),
                                    private: sp,
                                    working_set: sr,
                                    hidden,
                                },
                            );
                            (sp, sr)
                        }
                    }
                }
            };

            if n < out.len() {
                let slot = &mut out[n];
                slot.pid = pid;
                slot.name.clear();
                slot.name.push_str(&name);
                slot.private = private;
                slot.working_set = working_set;
            } else {
                out.push(ProcRam {
                    pid,
                    name: name.to_string(),
                    private,
                    working_set,
                });
            }
            n += 1;
        }
        out.truncate(n);
        let seen = &self.seen;
        self.smaps.retain(|pid, _| seen.contains(pid));
        let hidden_count = self.smaps.values().filter(|e| e.hidden).count();
        HIDDEN.store(hidden_count, Ordering::Relaxed);
        crate::pdh::name_cache_prune();
    }
}

/// One entry per running process; slots, name buffers, path/text buffers and
/// the smaps cache are reused across ticks.
pub fn process_ram_into(out: &mut Vec<ProcRam>) {
    SCANNER.with(|s| s.borrow_mut().scan(out));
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

    #[test]
    fn process_ram_into_reports_self_and_reuses_buffer() {
        let mut rows = Vec::new();
        process_ram_into(&mut rows);
        let me = std::process::id();
        let p = rows.iter().find(|r| r.pid == me).expect("own process row");
        assert!(!p.name.is_empty());
        assert!(p.working_set > 0);
        // Second tick within SMAPS_PERIOD uses the cache and reuses slots.
        let cap = rows.capacity();
        process_ram_into(&mut rows);
        assert!(rows.iter().any(|r| r.pid == me));
        assert!(rows.capacity() >= cap);
        let _ = hidden_processes();
    }
}
