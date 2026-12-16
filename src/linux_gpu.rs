//! Per-process GPU memory on Linux (the `pdh` module off Windows).
//!
//! Sources, merged per PID:
//!   * `nvidia-smi pmon -c 1 -s m` - per-process framebuffer usage on
//!     NVIDIA, including graphics-only processes; falls back to
//!     `--query-compute-apps` when pmon has no usable rows.
//!   * DRM fdinfo (`/proc/<pid>/fdinfo/<fd>` for fds pointing at
//!     `/dev/dri/*`) - kernel-standard `drm-resident-<region>` stats
//!     (amdgpu `vram`/`gtt`, i915 `local0`/`system0`, xe `vram0`/`gtt0`).
//!     Best-effort: unreadable processes (other users, hidepid) are skipped.
//! Same public interface as pdh.rs so main.rs needs no cfg branches.

use std::collections::{HashMap, HashSet};
use std::process::Command;

#[derive(Clone)]
pub struct Row {
    pub pid: Option<u32>,
    pub label: String,
    pub dedicated: u64,
    pub shared: u64,
}

pub struct Collector {
    rows: Vec<Row>,
    err: Option<String>,
}

impl Collector {
    pub fn new() -> Self {
        Collector { rows: Vec::new(), err: None }
    }

    pub fn error(&self) -> Option<&str> {
        self.err.as_deref()
    }

    pub fn collect(&mut self) {
        let (rows, source_ok) = collect_all();
        self.rows = rows;
        self.err = if source_ok {
            None
        } else {
            Some("no GPU memory source (nvidia-smi unavailable, no DRM fdinfo stats)".into())
        };
    }

    pub fn rows(&self) -> Vec<Row> {
        self.rows.clone()
    }

    pub fn rows_into(&self, out: &mut Vec<Row>) {
        out.clear();
        out.extend(self.rows.iter().cloned());
    }
}

fn collect_all() -> (Vec<Row>, bool) {
    let mut by_pid: HashMap<u32, Row> = HashMap::new();
    let mut source_ok = false;

    if let Some(nv_rows) = nvidia_rows() {
        source_ok = true;
        for r in nv_rows {
            if let Some(pid) = r.pid {
                by_pid.insert(pid, r);
            }
        }
    }

    let (drm_rows, drm_ok) = drm_rows();
    source_ok |= drm_ok;
    for r in drm_rows {
        // Skip PIDs nvidia-smi already reported: never double-count a process.
        if let Some(pid) = r.pid {
            by_pid.entry(pid).or_insert(r);
        }
    }

    (by_pid.into_values().collect(), source_ok)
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
}

/// Parse one DRM fdinfo blob. `drm-resident-<region>` is preferred;
/// `drm-memory-<region>` (amdgpu legacy alias of resident) is only used
/// when no resident keys exist, so a client is never counted twice.
/// Device-local regions (`vram*`, `local*`, except `stolen-*`) are
/// dedicated; everything else (gtt/system/cpu) counts as shared.
fn parse_fdinfo(text: &str) -> Option<FdStat> {
    let (mut is_drm, mut pdev, mut client) = (false, String::new(), String::new());
    let mut resident: Vec<(String, u64)> = Vec::new();
    let mut legacy: Vec<(String, u64)> = Vec::new();
    for line in text.lines() {
        let Some((key, val)) = line.split_once(':') else { continue };
        let (key, val) = (key.trim(), val.trim());
        match key {
            "drm-driver" => is_drm = true,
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
    Some(FdStat { client_key, dedicated, shared })
}

/// AMD/Intel/etc. rows from /proc fdinfo; `bool` = at least one DRM client
/// with memory stats was seen (source usable even if currently all zero).
fn drm_rows() -> (Vec<Row>, bool) {
    let mut by_pid: HashMap<u32, Row> = HashMap::new();
    let mut seen_clients: HashSet<(u32, String)> = HashSet::new();
    let mut source_ok = false;
    let Ok(proc_dir) = std::fs::read_dir("/proc") else { return (vec![], false) };
    for entry in proc_dir.flatten() {
        let Ok(pid) = entry.file_name().to_str().unwrap_or("").parse::<u32>() else { continue };
        let fd_dir = format!("/proc/{pid}/fd");
        let Ok(fds) = std::fs::read_dir(&fd_dir) else { continue };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else { continue };
            if !target.to_string_lossy().starts_with("/dev/dri/") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{}", fd.file_name().to_str().unwrap_or(""))) else { continue };
            let Some(stat) = parse_fdinfo(&text) else { continue };
            source_ok = true;
            // dup()ed fds of one client report identical stats - count once.
            // Clients without an id are counted per fd (cannot tell dup from
            // separate opens; shortcut: may double-count dup'd legacy fds).
            if !stat.client_key.is_empty() && !seen_clients.insert((pid, stat.client_key)) {
                continue;
            }
            if stat.dedicated == 0 && stat.shared == 0 {
                continue;
            }
            let e = by_pid.entry(pid).or_insert_with(|| Row {
                pid: Some(pid),
                label: proc_name(pid),
                dedicated: 0,
                shared: 0,
            });
            e.dedicated += stat.dedicated;
            e.shared += stat.shared;
        }
    }
    (by_pid.into_values().collect(), source_ok)
}

/// Display name for a pid: exe basename, falling back to comm (15-char cap).
pub fn proc_name(pid: u32) -> String {
    if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        if let Some(name) = exe.file_name() {
            return name.to_string_lossy().into_owned();
        }
    }
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Snapshot running processes as (pid, name) pairs, reusing Vec slots.
pub fn process_snapshot_into(out: &mut Vec<(u32, String)>) {
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        out.clear();
        return;
    };
    let mut n = 0usize;
    for entry in proc_dir.flatten() {
        let Ok(pid) = entry.file_name().to_str().unwrap_or("").parse::<u32>() else { continue };
        let name = proc_name(pid);
        if name.is_empty() {
            continue; // vanished mid-scan; do not shadow the row's own label
        }
        if n < out.len() {
            let slot = &mut out[n];
            slot.0 = pid;
            slot.1.clear();
            slot.1.push_str(&name);
        } else {
            out.push((pid, name));
        }
        n += 1;
    }
    out.truncate(n);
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
}
