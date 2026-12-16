//! Per-process GPU memory via Windows PDH performance counters.
//!
//! Uses the same data source as Task Manager's "Dedicated GPU memory" column:
//! the `\GPU Process Memory` PDH object, which exists on Windows 10 20H1+.
//! Works for every GPU vendor (NVIDIA, AMD, Intel) with no extra SDKs.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::time::{Duration, Instant};

type H = *mut c_void;

const PDH_FMT_LARGE: u32 = 0x0000_0400;
const PDH_MORE_DATA: i32 = 0x8000_07D2u32 as i32;

#[link(name = "pdh")]
unsafe extern "system" {
    fn PdhOpenQueryW(szDataSource: *const u16, dwUserData: usize, phQuery: *mut H) -> i32;
    fn PdhCloseQuery(hQuery: H) -> i32;
    fn PdhAddEnglishCounterW(hQuery: H, szFullCounterPath: *const u16, dwUserData: usize, phCounter: *mut H) -> i32;
    fn PdhRemoveCounter(hCounter: H) -> i32;
    fn PdhCollectQueryData(hQuery: H) -> i32;
    fn PdhGetFormattedCounterValue(hCounter: H, dwFlags: u32, pdwStatus: *mut u32, pValue: *mut FmtCounterValue) -> i32;
    fn PdhExpandWildCardPathW(szDataSource: *const u16, szWildCardPath: *const u16, mszExpandedPathList: *mut u16, pcchPathListLength: *mut u32, dwFlags: u32) -> i32;
}

#[repr(C)]
#[derive(Copy, Clone)]
union FmtValue {
    long_value: i32,
    dbl_value: f64,
    large_value: i64,
    ansi: *const i8,
    wide: *const u16,
}

#[repr(C)]
struct FmtCounterValue {
    cstatus: u32,
    value: FmtValue,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Expand a wildcard counter path like `\GPU Process Memory(*)\Dedicated Usage`
/// into every concrete counter path that currently exists.
fn expand(pattern: &str) -> Result<Vec<String>, i32> {
    let p = wide(pattern);
    let mut len: u32 = 0;
    let st = unsafe { PdhExpandWildCardPathW(std::ptr::null(), p.as_ptr(), std::ptr::null_mut(), &mut len, 0) };
    if st == PDH_MORE_DATA {
        let mut buf = vec![0u16; len as usize + 2];
        let mut blen = len;
        let st2 = unsafe { PdhExpandWildCardPathW(std::ptr::null(), p.as_ptr(), buf.as_mut_ptr(), &mut blen, 0) };
        if st2 != 0 {
            return Err(st2);
        }
        // multi-sz buffer: null-terminated strings, terminated by an extra null
        let mut out = Vec::new();
        let mut cur: Vec<u16> = Vec::new();
        for &u in buf.iter().take(blen as usize) {
            if u == 0 {
                if !cur.is_empty() {
                    out.push(String::from_utf16_lossy(&cur));
                    cur.clear();
                }
            } else {
                cur.push(u);
            }
        }
        Ok(out)
    } else if st != 0 {
        Err(st)
    } else {
        Ok(Vec::new())
    }
}

fn read_counter(h: H) -> Option<u64> {
    let mut val = FmtCounterValue { cstatus: 0xFFFF_FFFF, value: FmtValue { large_value: 0 } };
    let mut status: u32 = 0;
    let st = unsafe { PdhGetFormattedCounterValue(h, PDH_FMT_LARGE, &mut status, &mut val) };
    if st == 0 {
        let v = unsafe { val.value.large_value };
        if v >= 0 {
            return Some(v as u64);
        }
    }
    None
}

/// Parse a PDH instance name. The GPU Process Memory object names instances
/// per process; we best-effort extract a PID and a readable label.
fn parse_instance(inst: &str) -> (Option<u32>, String) {
    // Common shapes seen in the wild: "pid_1234_process_name", "pid_1234_name",
    // or just the process name. Anything unexpected falls back to the raw name.
    if let Some(rest) = inst.strip_prefix("pid_") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(pid) = digits.parse::<u32>() {
            let mut label = rest[digits.len()..].trim_start_matches('_').to_string();
            if let Some(stripped) = label.strip_prefix("process_") {
                label = stripped.to_string();
            }
            return (Some(pid), label);
        }
    }
    (None, inst.to_string())
}

fn instance_of(path: &str) -> &str {
    // path shape: \GPU Process Memory(<instance>)\<counter>
    // Borrowed slice: zero allocation per path (was 1 String per instance per sync).
    match path.find('(') {
        Some(a) => match path[a..].find(')') {
            Some(b) => &path[a + 1..a + b],
            None => "",
        },
        None => "",
    }
}

struct Entry {
    ded: H,
    sha: H,
    pid: Option<u32>,
    label: String,
    ded_val: u64,
    sha_val: u64,
    last_ok: Instant,
    fails: u32,
}

pub struct Row {
    pub pid: Option<u32>,
    pub label: String,
    pub dedicated: u64,
    pub shared: u64,
}

pub struct Collector {
    query: H,
    entries: HashMap<String, Entry>,
    last_sync: Instant,
    err: Option<String>,
}

impl Collector {
    pub fn new() -> Self {
        let mut q: H = std::ptr::null_mut();
        let mut c = Collector {
            query: std::ptr::null_mut(),
            entries: HashMap::new(),
            last_sync: Instant::now() - Duration::from_secs(10),
            err: None,
        };
        let st = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut q) };
        if st != 0 {
            c.err = Some(format!("PdhOpenQueryW failed: 0x{:08X}", st as u32));
            return c;
        }
        c.query = q;
        c.sync();
        c
    }

    pub fn error(&self) -> Option<&str> {
        self.err.as_deref()
    }

    /// Processes whose details could not be read (always 0 on Windows).
    pub fn hidden(&self) -> usize {
        0
    }

    /// No-op on Windows; the Linux collector pauses `nvidia-smi pmon` when
    /// `nvsmi` already reports nvidia-smi missing.
    pub fn set_nvidia_missing(&self, _missing: bool) {}

    /// Discover new process instances, drop stale ones. Runs periodically.
    fn sync(&mut self) {
        self.last_sync = Instant::now();
        if self.query.is_null() {
            return;
        }
        let mut found: Vec<(String, H, H)> = Vec::new(); // (instance, ded handle, sha handle)
        for (pattern, is_ded) in [
            ("\\GPU Process Memory(*)\\Dedicated Usage", true),
            ("\\GPU Process Memory(*)\\Shared Usage", false),
        ] {
            match expand(pattern) {
                Ok(paths) => {
                    for p in paths {
                        let inst = instance_of(&p);
                        // Skip tracked instances BEFORE the FFI layer: the old code
                        // registered a counter handle here only to remove it again
                        // in the post-pass - 2 wide() Vecs + 2 FFI calls per
                        // instance per sync, for zero behavioral change.
                        if inst.is_empty() || self.entries.contains_key(inst) {
                            continue;
                        }
                        let mut h: H = std::ptr::null_mut();
                        let w = wide(&p);
                        let st = unsafe { PdhAddEnglishCounterW(self.query, w.as_ptr(), 0, &mut h) };
                        if st != 0 {
                            continue; // instance may have vanished already
                        }
                        // Dedicated and Shared expand to the same instance names:
                        // merge both handles into one entry instead of pushing a
                        // second tuple that the post-pass would discard as a duplicate.
                        if let Some((_, ded, sha)) = found.iter_mut().find(|(k, _, _)| k == inst) {
                            if is_ded { *ded = h; } else { *sha = h; }
                        } else {
                            found.push((inst.to_string(), if is_ded { h } else { std::ptr::null_mut() }, if is_ded { std::ptr::null_mut() } else { h }));
                        }
                    }
                }
                Err(e) => {
                    self.err = Some(format!("cannot expand `{pattern}`: 0x{:08X}", e as u32));
                    return;
                }
            }
        }
        for (inst, ded, sha) in found {
            if self.entries.contains_key(&inst) {
                // already tracked; the handles we just added are unused duplicates -
                // remove them to avoid leaking (we keep the first registration).
                unsafe {
                    if !ded.is_null() { PdhRemoveCounter(ded); }
                    if !sha.is_null() { PdhRemoveCounter(sha); }
                }
                continue;
            }
            let (pid, label) = parse_instance(&inst);
            self.entries.insert(inst, Entry {
                ded,
                sha,
                label,
                pid,
                ded_val: 0,
                sha_val: 0,
                last_ok: Instant::now(),
                fails: 0,
            });
        }
    }

    /// One collection tick: refresh all counter values.
    pub fn collect(&mut self) {
        if self.query.is_null() {
            return;
        }
        let st = unsafe { PdhCollectQueryData(self.query) };
        if st != 0 {
            self.err = Some(format!("PdhCollectQueryData failed: 0x{:08X}", st as u32));
            return;
        }
        self.err = None;
        if self.last_sync.elapsed() >= Duration::from_secs(3) {
            self.sync();
        }
        let mut stale: Vec<String> = Vec::new();
        for (k, e) in self.entries.iter_mut() {
            let mut ok = false;
            if !e.ded.is_null() {
                if let Some(v) = read_counter(e.ded) {
                    e.ded_val = v;
                    ok = true;
                }
            }
            if !e.sha.is_null() {
                if let Some(v) = read_counter(e.sha) {
                    e.sha_val = v;
                    ok = true;
                }
            }
            if ok {
                e.last_ok = Instant::now();
                e.fails = 0;
            } else {
                e.fails += 1;
                if e.fails > 10 {
                    stale.push(k.clone());
                }
            }
        }
        for k in stale {
            if let Some(e) = self.entries.remove(&k) {
                unsafe {
                    if !e.ded.is_null() { PdhRemoveCounter(e.ded); }
                    if !e.sha.is_null() { PdhRemoveCounter(e.sha); }
                }
            }
        }
    }

    /// PDH exposes one instance per process per adapter; aggregate instances
    /// sharing a PID so each process appears once (like Task Manager).
    fn fill_rows(&self, out: &mut Vec<Row>) {
        let mut by_pid: HashMap<u32, usize> = HashMap::with_capacity(self.entries.len());
        let mut n = 0usize;
        for e in self.entries.values() {
            if let Some(pid) = e.pid {
                if let Some(&i) = by_pid.get(&pid) {
                    out[i].dedicated += e.ded_val;
                    out[i].shared += e.sha_val;
                    continue;
                }
                by_pid.insert(pid, n);
            }
            if n < out.len() {
                let dst = &mut out[n];
                dst.pid = e.pid;
                dst.label.clear();
                dst.label.push_str(&e.label);
                dst.dedicated = e.ded_val;
                dst.shared = e.sha_val;
            } else {
                out.push(Row {
                    pid: e.pid,
                    label: e.label.clone(),
                    dedicated: e.ded_val,
                    shared: e.sha_val,
                });
            }
            n += 1;
        }
        out.truncate(n);
    }

    pub fn rows(&self) -> Vec<Row> {
        let mut out = Vec::new();
        self.fill_rows(&mut out);
        out
    }

    /// Fill a caller-owned buffer; capacity is retained across ticks.
    pub fn rows_into(&self, out: &mut Vec<Row>) {
        self.fill_rows(out);
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe { PdhCloseQuery(self.query); }
        }
    }
}

// ---------------------------------------------------------------------------
// Process snapshot (pid -> image name) via Toolhelp32, for cross-referencing.
// ---------------------------------------------------------------------------

#[repr(C)]
struct ProcessEntry32 {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

/// Snapshot running processes as (pid, exe name) pairs, reusing the Vec slots
/// and their String buffers across ticks (no per-process allocation once warm).
pub fn process_snapshot_into(out: &mut Vec<(u32, String)>) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> H;
        fn Process32FirstW(h: H, entry: *mut ProcessEntry32) -> i32;
        fn Process32NextW(h: H, entry: *mut ProcessEntry32) -> i32;
        fn CloseHandle(h: H) -> i32;
    }
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    let mut n = 0usize;
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || (snap as isize) == -1 {
            out.clear();
            return;
        }
        let mut e = ProcessEntry32 {
            dw_size: size_of::<ProcessEntry32>() as u32,
            ..std::mem::zeroed()
        };
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                if e.th32_process_id != 0 {
                    let len = e.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(e.sz_exe_file.len());
                    let name = &e.sz_exe_file[..len];
                    if n < out.len() {
                        let slot = &mut out[n];
                        slot.0 = e.th32_process_id;
                        slot.1.clear();
                        slot.1.extend(char::decode_utf16(name.iter().copied()).map(|r| r.unwrap_or('\u{FFFD}')));
                    } else {
                        out.push((e.th32_process_id, String::from_utf16_lossy(name)));
                    }
                    n += 1;
                }
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out.truncate(n);
}
