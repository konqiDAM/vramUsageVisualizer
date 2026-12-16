//! Per-process GPU memory on Linux (the `pdh` module off Windows).
//!
//! Sources, merged per PID:
//!   * `nvidia-smi pmon -c 1 -s m` - per-process framebuffer usage on
//!     NVIDIA, including graphics-only processes; falls back to
//!     `--query-compute-apps` when pmon has no usable rows. Runs in a
//!     background thread with failure backoff, and is refreshed every 2 s.
//!     Skipped when the NVIDIA kernel driver is absent or `nvsmi` already
//!     reports nvidia-smi missing.
//!   * DRM fdinfo (`/proc/<pid>/fdinfo/<fd>` for fds pointing at
//!     `/dev/dri/*`) - kernel-standard `drm-resident-<region>` stats
//!     (amdgpu `vram`/`gtt`, i915 `local0`/`system0`, xe `vram0`/`gtt0`,
//!     NVIDIA `system`). Best-effort: unreadable processes (other users,
//!     hidepid) are skipped and counted in `Collector::hidden`.
//! Same public interface as pdh.rs so main.rs needs no cfg branches.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NV_OK_PERIOD: Duration = Duration::from_secs(2);
const NV_FAIL_BACKOFF: Duration = Duration::from_secs(30);
const NAME_TTL: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Row {
    pub pid: Option<u32>,
    pub label: String,
    pub dedicated: u64,
    pub shared: u64,
}

#[derive(Default)]
struct NvShared {
    rows: Vec<Row>,
    /// True when the last nvidia_rows() run returned `Some` (source usable).
    ok: bool,
}

pub struct Collector {
    rows: Vec<Row>,
    err: Option<String>,
    hidden: usize,
    scan: DrmScan,
    nv: Arc<Mutex<NvShared>>,
    nv_missing: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl Collector {
    pub fn new() -> Self {
        let nv = Arc::new(Mutex::new(NvShared::default()));
        let nv_missing = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let nv = nv.clone();
            let nv_missing = nv_missing.clone();
            let stop = stop.clone();
            std::thread::spawn(move || loop {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                // Don't spawn nvidia-smi when the driver is absent or nvsmi
                // already reports it missing. File existence is one cheap
                // stat, not a process spawn.
                let nvidia_present = Path::new("/proc/driver/nvidia/version").exists();
                if nvidia_present && !nv_missing.load(Ordering::Relaxed) {
                    let res = nvidia_rows();
                    let failed = res.is_none();
                    {
                        let mut g = nv.lock().unwrap_or_else(|e| e.into_inner());
                        g.rows.clear();
                        match res {
                            Some(rows) => {
                                g.rows = rows;
                                g.ok = true;
                            }
                            None => g.ok = false,
                        }
                    }
                    sleep_stop(&stop, if failed { NV_FAIL_BACKOFF } else { NV_OK_PERIOD });
                } else {
                    {
                        let mut g = nv.lock().unwrap_or_else(|e| e.into_inner());
                        g.rows.clear();
                        g.ok = false;
                    }
                    sleep_stop(&stop, Duration::from_secs(1));
                }
            });
        }
        Collector {
            rows: Vec::with_capacity(64),
            err: None,
            hidden: 0,
            scan: DrmScan::new(),
            nv,
            nv_missing,
            stop,
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.err.as_deref()
    }

    /// Processes whose `/proc/<pid>/fd` could not be read (other users,
    /// hidepid) on the last tick.
    pub fn hidden(&self) -> usize {
        self.hidden
    }

    /// Tell the background NVIDIA collector that nvsmi already reports
    /// nvidia-smi as missing, so `pmon` is not spawned every 2 s for nothing.
    pub fn set_nvidia_missing(&self, missing: bool) {
        self.nv_missing.store(missing, Ordering::Relaxed);
    }

    pub fn collect(&mut self) {
        self.scan.begin_tick();
        let nv_ok = {
            let g = self.nv.lock().unwrap_or_else(|e| e.into_inner());
            for r in &g.rows {
                self.scan.add_nvidia(r);
            }
            g.ok
        };
        let drm_ok = self.scan.scan_drm();
        self.scan.finish_tick(&mut self.rows);
        self.hidden = self.scan.hidden;
        let source_ok = nv_ok || drm_ok;
        self.err = if source_ok {
            None
        } else {
            Some("no GPU memory source (nvidia-smi unavailable, no DRM fdinfo stats)".into())
        };
    }

    pub fn rows(&self) -> Vec<Row> {
        self.rows.clone()
    }

    /// Fill a caller-owned buffer, reusing each existing slot's String.
    pub fn rows_into(&self, out: &mut Vec<Row>) {
        let n = self.rows.len();
        for i in 0..n {
            let src = &self.rows[i];
            if i < out.len() {
                let dst = &mut out[i];
                dst.pid = src.pid;
                dst.label.clear();
                dst.label.push_str(&src.label);
                dst.dedicated = src.dedicated;
                dst.shared = src.shared;
            } else {
                out.push(src.clone());
            }
        }
        out.truncate(n);
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn sleep_stop(stop: &AtomicBool, total: Duration) {
    let deadline = Instant::now() + total;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(100)));
    }
}

/// NVIDIA rows via nvidia-smi. `None` = tool missing/failing (source unusable).
fn nvidia_rows() -> Option<Vec<Row>> {
    if let Some(rows) = pmon_rows() {
        if !rows.is_empty() {
            return Some(rows);
        }
        // pmon succeeded but had no usable fb rows (no apps, or all "-"):
        // fall back to compute-apps, keeping pmon success as source_ok.
        return Some(compute_app_rows().unwrap_or_default());
    }
    compute_app_rows()
}

fn pmon_rows() -> Option<Vec<Row>> {
    let out = Command::new("nvidia-smi")
        .args(["pmon", "-c", "1", "-s", "m"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(parse_pmon_output(&text))
}

fn compute_app_rows() -> Option<Vec<Row>> {
    let out = Command::new("nvidia-smi")
        .args([
            "--query-compute-apps=pid,process_name,used_memory",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut by_pid: HashMap<u32, Row> = HashMap::new();
    for line in text.lines() {
        if let Some((pid, label, mib)) = parse_nvidia_line(line) {
            let e = by_pid.entry(pid).or_insert(Row {
                pid: Some(pid),
                label,
                dedicated: 0,
                shared: 0,
            });
            e.dedicated += mib * 1024 * 1024;
        }
    }
    Some(by_pid.into_values().collect())
}

/// Split off the next whitespace-delimited token as `(token, remainder)`.
fn take_field(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], s[i..].trim_start()),
        None => (s, ""),
    }
}

/// Parse `nvidia-smi pmon -c 1 -s m` output into per-PID rows, summing fb
/// across GPUs. Header/blank lines and rows with non-numeric fb (`-`) are
/// skipped; the command column is the trimmed remainder of the line.
fn parse_pmon_output(text: &str) -> Vec<Row> {
    let mut by_pid: HashMap<u32, Row> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (gpu, rest) = take_field(line);
        let (pid_s, rest) = take_field(rest);
        let (_kind, rest) = take_field(rest);
        let (fb_s, rest) = take_field(rest);
        // ccpm: confidential-compute protected memory, not ordinary VRAM usage.
        let (_ccpm, rest) = take_field(rest);
        if gpu.parse::<u32>().is_err() {
            continue;
        }
        let Ok(pid) = pid_s.parse::<u32>() else { continue };
        let Ok(fb_mb) = fb_s.parse::<u64>() else { continue };
        let e = by_pid.entry(pid).or_insert_with(|| Row {
            pid: Some(pid),
            label: rest.trim().to_string(),
            dedicated: 0,
            shared: 0,
        });
        e.dedicated += fb_mb * 1024 * 1024;
    }
    by_pid.into_values().collect()
}

/// "1690, /usr/bin/kwin_wayland, 125" -> (pid, name, MiB). Name may contain
/// commas, so split on the first and last comma only.
fn parse_nvidia_line(line: &str) -> Option<(u32, String, u64)> {
    let (pid_s, rest) = line.split_once(',')?;
    let (name, mib_s) = rest.rsplit_once(',')?;
    Some((
        pid_s.trim().parse().ok()?,
        name.trim().to_string(),
        mib_s.trim().parse().ok()?,
    ))
}

/// `<n> [KiB|MiB|GiB|B]` or bare bytes (older kernels) -> bytes.
fn parse_bytes(s: &str) -> u64 {
    let mut it = s.split_whitespace();
    let n: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    match it.next().unwrap_or("") {
        "KiB" => n * 1024,
        "MiB" => n * 1024 * 1024,
        "GiB" => n * 1024 * 1024 * 1024,
        _ => n,
    }
}

struct FdStat {
    /// pdev + drm-client-id, for deduping dup'd fds of the same DRM client.
    /// Empty when drm-client-id is absent: pdev alone is not a client id.
    client_key: String,
    dedicated: u64,
    shared: u64,
    /// True for the NVIDIA DRM driver, whose VRAM is already reported by
    /// nvidia-smi pmon for that PID (only its system/shared memory is new).
    is_nvidia: bool,
}

/// Parse one DRM fdinfo blob. `drm-resident-<region>` is preferred;
/// `drm-memory-<region>` (amdgpu legacy alias of resident) is only used
/// when no resident keys exist, so a client is never counted twice.
/// Device-local regions (`vram*`, `local*`, except `stolen-*`) are
/// dedicated; everything else (gtt/system/cpu) counts as shared.
fn parse_fdinfo(text: &str) -> Option<FdStat> {
    let (mut is_drm, mut is_nvidia, mut pdev, mut client) = (false, false, String::new(), String::new());
    let mut resident: Vec<(String, u64)> = Vec::new();
    let mut legacy: Vec<(String, u64)> = Vec::new();
    for line in text.lines() {
        let Some((key, val)) = line.split_once(':') else { continue };
        let (key, val) = (key.trim(), val.trim());
        match key {
            "drm-driver" => {
                is_drm = true;
                is_nvidia = val == "nvidia";
            }
            "drm-pdev" => pdev = val.to_string(),
            "drm-client-id" => client = val.to_string(),
            _ => {
                if let Some(region) = key.strip_prefix("drm-resident-") {
                    resident.push((region.to_string(), parse_bytes(val)));
                } else if let Some(region) = key.strip_prefix("drm-memory-") {
                    legacy.push((region.to_string(), parse_bytes(val)));
                }
            }
        }
    }
    if !is_drm {
        return None;
    }
    let regions = if resident.is_empty() { legacy } else { resident };
    if regions.is_empty() {
        return None;
    }
    let (mut dedicated, mut shared) = (0u64, 0u64);
    for (region, bytes) in regions {
        if region.starts_with("stolen") {
            continue;
        }
        if region.starts_with("vram") || region.starts_with("local") {
            dedicated += bytes;
        } else {
            shared += bytes;
        }
    }
    // Only a real drm-client-id identifies one DRM client (dup'd fds share
    // it). Deduping on pdev alone would merge distinct clients on old kernels.
    let client_key = if client.is_empty() {
        String::new()
    } else {
        format!("{pdev}\0{client}")
    };
    Some(FdStat { client_key, dedicated, shared, is_nvidia })
}

/// Reusable state for the DRM `/proc` scan: maps, sets, path and fdinfo
/// buffers all survive across ticks.
struct DrmScan {
    by_pid: HashMap<u32, Row>,
    touched: HashSet<u32>,
    nv_pids: HashSet<u32>,
    seen_clients: HashSet<(u32, String)>,
    dri_fds: HashMap<u32, Vec<String>>,
    seen_pids: HashSet<u32>,
    hidden: usize,
    path: String,
    dir_path: String,
    fdinfo: String,
}

impl DrmScan {
    fn new() -> Self {
        DrmScan {
            by_pid: HashMap::with_capacity(64),
            touched: HashSet::with_capacity(64),
            nv_pids: HashSet::with_capacity(32),
            seen_clients: HashSet::with_capacity(64),
            dri_fds: HashMap::with_capacity(64),
            seen_pids: HashSet::with_capacity(256),
            hidden: 0,
            path: String::with_capacity(64),
            dir_path: String::with_capacity(48),
            fdinfo: String::with_capacity(512),
        }
    }

    fn begin_tick(&mut self) {
        for r in self.by_pid.values_mut() {
            r.dedicated = 0;
            r.shared = 0;
        }
        self.touched.clear();
        self.nv_pids.clear();
        self.seen_clients.clear();
        self.seen_pids.clear();
        self.hidden = 0;
    }

    fn add_nvidia(&mut self, r: &Row) {
        let Some(pid) = r.pid else { return };
        self.nv_pids.insert(pid);
        self.touched.insert(pid);
        if !self.by_pid.contains_key(&pid) {
            self.by_pid.insert(
                pid,
                Row { pid: Some(pid), label: String::new(), dedicated: 0, shared: 0 },
            );
        }
        let e = self.by_pid.get_mut(&pid).unwrap();
        if e.label.is_empty() {
            e.label.push_str(&r.label);
        }
        e.dedicated += r.dedicated;
        e.shared += r.shared;
    }

    /// Add one DRM client's memory to its PID's row, merging with any NVIDIA
    /// pmon row for that PID. NVIDIA VRAM is not added twice when pmon
    /// already reported the PID; NVIDIA system memory and other adapters
    /// (hybrid GPUs) are merged in.
    fn add_drm(&mut self, pid: u32, dedicated: u64, shared: u64, is_nvidia: bool) {
        let ded = if is_nvidia && self.nv_pids.contains(&pid) { 0 } else { dedicated };
        if ded == 0 && shared == 0 {
            return;
        }
        self.touched.insert(pid);
        if !self.by_pid.contains_key(&pid) {
            let label = cached_proc_name(pid).map(|s| s.to_string()).unwrap_or_default();
            self.by_pid.insert(
                pid,
                Row { pid: Some(pid), label, dedicated: 0, shared: 0 },
            );
        }
        let e = self.by_pid.get_mut(&pid).unwrap();
        e.dedicated += ded;
        e.shared += shared;
    }

    /// Scan `/proc/<pid>/fd*` for DRM clients. Returns true if at least one
    /// DRM client with memory stats was seen.
    fn scan_drm(&mut self) -> bool {
        let mut source_ok = false;
        let Ok(proc_dir) = std::fs::read_dir("/proc") else { return false };
        for entry in proc_dir.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            self.seen_pids.insert(pid);
            self.dir_path.clear();
            let _ = write!(self.dir_path, "/proc/{pid}/fd");
            let fds = match std::fs::read_dir(&self.dir_path) {
                Ok(d) => d,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        self.hidden += 1;
                    }
                    continue;
                }
            };
            let mut old_fds = self.dri_fds.remove(&pid).unwrap_or_default();
            let mut new_fds: Vec<String> = Vec::new();
            for fd in fds.flatten() {
                let fd_name_os = fd.file_name();
                let Some(fd_name) = fd_name_os.to_str() else { continue };
                let cached_pos = old_fds.iter().position(|s| s == fd_name);
                if cached_pos.is_none() {
                    // New fd since last tick: only now pay for readlink.
                    self.path.clear();
                    let _ = write!(self.path, "/proc/{pid}/fd/{fd_name}");
                    let Ok(target) = std::fs::read_link(&self.path) else { continue };
                    if !target.to_string_lossy().starts_with("/dev/dri/") {
                        continue;
                    }
                }
                self.path.clear();
                let _ = write!(self.path, "/proc/{pid}/fdinfo/{fd_name}");
                self.fdinfo.clear();
                let read_ok = std::fs::File::open(&self.path)
                    .and_then(|mut f| f.read_to_string(&mut self.fdinfo))
                    .is_ok();
                if !read_ok {
                    continue;
                }
                let stat = parse_fdinfo(&self.fdinfo);
                if stat.is_none() && cached_pos.is_some() {
                    // A cached fd number may have been closed and reused for a
                    // non-DRM file since last tick; revalidate its link before
                    // keeping it in the cache.
                    self.path.clear();
                    let _ = write!(self.path, "/proc/{pid}/fd/{fd_name}");
                    let still_dri = std::fs::read_link(&self.path)
                        .map(|t| t.to_string_lossy().starts_with("/dev/dri/"))
                        .unwrap_or(false);
                    if !still_dri {
                        continue;
                    }
                }
                if let Some(pos) = cached_pos {
                    new_fds.push(old_fds.swap_remove(pos));
                } else {
                    new_fds.push(fd_name.to_string());
                }
                let Some(stat) = stat else { continue };
                source_ok = true;
                // dup()ed fds of one client report identical stats - count once.
                // Clients without an id are counted per fd (cannot tell dup from
                // separate opens; shortcut: may double-count dup'd legacy fds).
                if !stat.client_key.is_empty()
                    && !self.seen_clients.insert((pid, stat.client_key))
                {
                    continue;
                }
                if stat.dedicated == 0 && stat.shared == 0 {
                    continue;
                }
                self.add_drm(pid, stat.dedicated, stat.shared, stat.is_nvidia);
            }
            if !new_fds.is_empty() {
                self.dri_fds.insert(pid, new_fds);
            }
        }
        source_ok
    }

    /// Drop vanished PIDs, prune caches, and copy live rows into `rows`
    /// reusing its slots and String buffers.
    fn finish_tick(&mut self, rows: &mut Vec<Row>) {
        let touched = &self.touched;
        self.by_pid.retain(|pid, _| touched.contains(pid));
        let seen = &self.seen_pids;
        self.dri_fds.retain(|pid, _| seen.contains(pid));
        let n = self.by_pid.len();
        let mut i = 0usize;
        for r in self.by_pid.values() {
            if i < rows.len() {
                let dst = &mut rows[i];
                dst.pid = r.pid;
                dst.label.clear();
                dst.label.push_str(&r.label);
                dst.dedicated = r.dedicated;
                dst.shared = r.shared;
            } else {
                rows.push(r.clone());
            }
            i += 1;
        }
        rows.truncate(n);
    }
}

// ---------------------------------------------------------------------------
// Cached process names (shared with linux_ram)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct NameCache {
    names: HashMap<u32, (Option<Rc<str>>, Instant)>,
    seen: HashSet<u32>,
}

thread_local! {
    static NAME_CACHE: RefCell<NameCache> = RefCell::new(NameCache::default());
}

/// Resolve exe basename (fallback: comm). `None` for kernel threads (no
/// `/proc/<pid>/exe`) and vanished/unreadable processes.
fn resolve_proc_name(pid: u32) -> Option<Rc<str>> {
    let mut path = String::with_capacity(24);
    let _ = write!(path, "/proc/{pid}/exe");
    match std::fs::read_link(&path) {
        Ok(exe) => {
            if let Some(name) = exe.file_name() {
                return Some(Rc::from(name.to_string_lossy().as_ref()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Kernel threads have no exe link; other-user processes give
            // PermissionDenied instead and fall back to comm below.
            return None;
        }
        Err(_) => {}
    }
    path.clear();
    let _ = write!(path, "/proc/{pid}/comm");
    if let Ok(comm) = std::fs::read_to_string(&path) {
        let comm = comm.trim();
        if !comm.is_empty() {
            return Some(Rc::from(comm));
        }
    }
    None
}

/// Cached display name for a pid. Refreshed at most every `NAME_TTL` so an
/// exec with the same PID is picked up, and stale PIDs are pruned by scans.
pub fn cached_proc_name(pid: u32) -> Option<Rc<str>> {
    NAME_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some((v, at)) = c.names.get(&pid) {
            if at.elapsed() < NAME_TTL {
                return v.clone();
            }
        }
        let v = resolve_proc_name(pid);
        c.names.insert(pid, (v.clone(), Instant::now()));
        v
    })
}

/// Start a new scan pass; call `name_cache_mark_alive` for each live PID,
/// then `name_cache_prune` at the end.
pub fn name_cache_tick_begin() {
    NAME_CACHE.with(|c| c.borrow_mut().seen.clear());
}

pub fn name_cache_mark_alive(pid: u32) {
    NAME_CACHE.with(|c| {
        c.borrow_mut().seen.insert(pid);
    });
}

pub fn name_cache_prune() {
    NAME_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let NameCache { names, seen } = &mut *c;
        names.retain(|pid, _| seen.contains(pid));
    });
}

/// Snapshot running processes as (pid, name) pairs, reusing Vec slots.
/// Kernel threads (no exe link) are skipped.
pub fn process_snapshot_into(out: &mut Vec<(u32, String)>) {
    name_cache_tick_begin();
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        out.clear();
        name_cache_prune();
        return;
    };
    let mut n = 0usize;
    for entry in proc_dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        name_cache_mark_alive(pid);
        let Some(name) = cached_proc_name(pid) else { continue };
        if n < out.len() {
            let slot = &mut out[n];
            slot.0 = pid;
            slot.1.clear();
            slot.1.push_str(&name);
        } else {
            out.push((pid, name.to_string()));
        }
        n += 1;
    }
    out.truncate(n);
    name_cache_prune();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amdgpu_resident_preferred_over_legacy_alias() {
        let s = parse_fdinfo(
            "drm-driver:\tamdgpu\ndrm-client-id:\t7\ndrm-pdev:\t0000:0a:00.0\n\
             drm-resident-vram:\t2048 KiB\ndrm-resident-gtt:\t1024 KiB\n\
             drm-memory-vram:\t2048 KiB\ndrm-memory-gtt:\t1024 KiB\n",
        )
        .unwrap();
        assert_eq!(s.dedicated, 2048 * 1024);
        assert_eq!(s.shared, 1024 * 1024);
        assert_eq!(s.client_key, "0000:0a:00.0\07");
        assert!(!s.is_nvidia);
    }

    #[test]
    fn i915_local_is_dedicated_system_is_shared() {
        let s = parse_fdinfo(
            "drm-driver:\ti915\ndrm-resident-local0:\t5396348 KiB\ndrm-resident-system0:\t312 KiB\n",
        )
        .unwrap();
        assert_eq!(s.dedicated, 5396348 * 1024);
        assert_eq!(s.shared, 312 * 1024);
    }

    #[test]
    fn nvidia_driver_flagged() {
        let s = parse_fdinfo(
            "drm-driver:\tnvidia\ndrm-client-id:\t3\ndrm-pdev:\t0000:01:00.0\n\
             drm-resident-vram:\t100 KiB\ndrm-resident-sysmem:\t20 KiB\n",
        )
        .unwrap();
        assert!(s.is_nvidia);
        assert_eq!(s.dedicated, 100 * 1024);
        assert_eq!(s.shared, 20 * 1024);
    }

    #[test]
    fn non_drm_and_statless_clients_rejected() {
        assert!(parse_fdinfo("pos:\t0\nflags:\t02100002\n").is_none());
        assert!(parse_fdinfo("drm-driver:\tnvidia\ndrm-client-id:\t1\n").is_none());
    }

    #[test]
    fn nvidia_line_parses() {
        assert_eq!(
            parse_nvidia_line("1690, /usr/bin/kwin_wayland, 125"),
            Some((1690, "/usr/bin/kwin_wayland".into(), 125))
        );
        assert_eq!(parse_nvidia_line("1690, [N/A], [N/A]"), None);
    }

    #[test]
    fn byte_units_parse() {
        assert_eq!(parse_bytes("125 KiB"), 125 * 1024);
        assert_eq!(parse_bytes("2 MiB"), 2 * 1024 * 1024);
        assert_eq!(parse_bytes("1 GiB"), 1024 * 1024 * 1024);
        assert_eq!(parse_bytes("4096"), 4096);
        assert_eq!(parse_bytes("garbage"), 0);
    }

    #[test]
    fn pmon_parses_cg_and_g_rows_and_skips_headers() {
        let text = "# gpu         pid   type     fb   ccpm    command \n\
                    # Idx           #    C/G     MB     MB    name \n\
                    \n\
                        0       1690   C+G    177      0    kwin_wayland   \n\
                        0       1850     G      6      0    Xwayland       \n\
                        0       6332     G    406      0    firefox        \n\
                        0      31046     G     62      0    ghostty        \n";
        let mut rows: Vec<_> = parse_pmon_output(text)
            .into_iter()
            .map(|r| (r.pid.unwrap(), r.label, r.dedicated / (1024 * 1024)))
            .collect();
        rows.sort();
        assert_eq!(
            rows,
            vec![
                (1690, "kwin_wayland".into(), 177),
                (1850, "Xwayland".into(), 6),
                (6332, "firefox".into(), 406),
                (31046, "ghostty".into(), 62),
            ]
        );
        assert!(parse_pmon_output("# header\n\n").is_empty());
    }

    #[test]
    fn pmon_aggregates_gpus_skips_bad_fb_and_trims_command() {
        let text = "0 100 G 10 0 foo\n\
                    1 100 G 5 0 foo\n\
                    0 200 G - 0 bar\n\
                    0 300 G n/a 0 baz\n\
                    0 400 G 7 0 some command   \n";
        let mut rows: Vec<_> = parse_pmon_output(text)
            .into_iter()
            .map(|r| (r.pid.unwrap(), r.label, r.dedicated / (1024 * 1024)))
            .collect();
        rows.sort();
        assert_eq!(
            rows,
            vec![(100, "foo".into(), 15), (400, "some command".into(), 7)]
        );
    }

    #[test]
    fn legacy_regions_used_only_without_resident_and_stolen_skipped() {
        let s = parse_fdinfo(
            "drm-driver:\tamdgpu\ndrm-pdev:\t0000:0a:00.0\n\
             drm-memory-vram:\t2048 KiB\ndrm-memory-gtt:\t1024 KiB\n\
             drm-memory-stolen:\t512 KiB\n",
        )
        .unwrap();
        assert_eq!(s.dedicated, 2048 * 1024);
        assert_eq!(s.shared, 1024 * 1024);
        assert!(s.client_key.is_empty());

        let s = parse_fdinfo(
            "drm-driver:\txe\ndrm-client-id:\t9\ndrm-pdev:\t0000:0a:00.0\n\
             drm-resident-vram0:\t7 KiB\ndrm-resident-system0:\t3 KiB\n",
        )
        .unwrap();
        assert_eq!(s.dedicated, 7 * 1024);
        assert_eq!(s.shared, 3 * 1024);
        assert_eq!(s.client_key, "0000:0a:00.0\09");
    }

    #[test]
    fn hybrid_pid_merges_nvidia_and_other_gpu_memory() {
        let mut scan = DrmScan::new();
        scan.begin_tick();
        scan.add_nvidia(&Row {
            pid: Some(10),
            label: "game".into(),
            dedicated: 100,
            shared: 0,
        });
        // AMD/Intel DRM memory for the same PID is added, not skipped.
        scan.add_drm(10, 200, 50, false);
        let r = &scan.by_pid[&10];
        assert_eq!(r.dedicated, 300);
        assert_eq!(r.shared, 50);
        assert_eq!(r.label, "game");
    }

    #[test]
    fn nvidia_drm_adds_shared_without_double_counting_vram() {
        let mut scan = DrmScan::new();
        scan.begin_tick();
        scan.add_nvidia(&Row {
            pid: Some(10),
            label: "game".into(),
            dedicated: 100,
            shared: 0,
        });
        scan.add_drm(10, 100, 30, true);
        let r = &scan.by_pid[&10];
        assert_eq!(r.dedicated, 100);
        assert_eq!(r.shared, 30);

        // Without a pmon row, NVIDIA DRM stats are kept in full.
        let mut scan = DrmScan::new();
        scan.begin_tick();
        scan.add_drm(20, 100, 30, true);
        let r = &scan.by_pid[&20];
        assert_eq!(r.dedicated, 100);
        assert_eq!(r.shared, 30);
    }
}
