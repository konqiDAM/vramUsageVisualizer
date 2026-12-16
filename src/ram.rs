//! Per-process system RAM via the Toolhelp32 process snapshot + psapi.
//!
//! * Private bytes  = PROCESS_MEMORY_COUNTERS.PrivateUsage  (Task Manager's
//!   "Active private working set" column — what actually costs you RAM).
//! * Working set    = PROCESS_MEMORY_COUNTERS.WorkingSetSize.
//! * System totals  = GlobalMemoryStatusEx.
//! No external crates — raw Win32 FFI like the rest of this app.

use std::mem::size_of;

type H = *mut std::ffi::c_void;

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(dwFlags: u32, th32ProcessID: u32) -> H;
    fn Process32FirstW(hSnapshot: H, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(hSnapshot: H, lppe: *mut ProcessEntry32W) -> i32;
    fn CloseHandle(hObject: H) -> i32;
    fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> H;
    fn GlobalMemoryStatusEx(lpBuffer: *mut MemoryStatusEx) -> i32;
}

#[link(name = "psapi")]
unsafe extern "system" {
    fn GetProcessMemoryInfo(Process: H, ppsmemCounters: *mut ProcessMemoryCounters, cb: u32) -> i32;
}

#[repr(C)]
#[allow(dead_code)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    process_id: u32,
    default_heap_id: usize,
    module_id: u32,
    threads: u32,
    parent_process_id: u32,
    pri_class_base: i32,
    flags: u32,
    sz_exe_file: [u16; 260],
}

#[repr(C)]
#[allow(dead_code)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged_pool: usize,
    quota_paged_pool: usize,
    quota_peak_nonpaged_pool: usize,
    quota_nonpaged_pool: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[repr(C)]
#[allow(dead_code)]
struct MemoryStatusEx {
    length: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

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

/// One entry per running process. Processes we can't open (e.g. some
/// protected system ones) contribute zeros rather than being skipped.
/// Slots and their name buffers are reused across ticks.
pub fn process_ram_into(out: &mut Vec<ProcRam>) {
    out.reserve(512);
    let mut n = 0usize;
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap as isize == -1 || snap.is_null() {
            out.clear();
            return;
        }
        let mut pe: ProcessEntry32W = std::mem::zeroed();
        pe.dw_size = size_of::<ProcessEntry32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut pe) != 0;
        while ok {
            let pid = pe.process_id;
            let mut private = 0u64;
            let mut ws = 0u64;
            if pid != 0 {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if !h.is_null() {
                    let mut c: ProcessMemoryCounters = std::mem::zeroed();
                    c.cb = size_of::<ProcessMemoryCounters>() as u32;
                    if GetProcessMemoryInfo(h, &mut c, size_of::<ProcessMemoryCounters>() as u32) != 0 {
                        private = c.private_usage as u64;
                        ws = c.working_set as u64;
                    }
                    CloseHandle(h);
                }
            }
            let len = pe.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(pe.sz_exe_file.len());
            if len > 0 {
                let name_w = &pe.sz_exe_file[..len];
                if n < out.len() {
                    let slot = &mut out[n];
                    slot.pid = pid;
                    slot.name.clear();
                    slot.name.extend(char::decode_utf16(name_w.iter().copied()).map(|r| r.unwrap_or('\u{FFFD}')));
                    slot.private = private;
                    slot.working_set = ws;
                } else {
                    out.push(ProcRam {
                        pid,
                        name: String::from_utf16_lossy(name_w),
                        private,
                        working_set: ws,
                    });
                }
                n += 1;
            }
            pe.dw_size = size_of::<ProcessEntry32W>() as u32;
            ok = Process32NextW(snap, &mut pe) != 0;
        }
        CloseHandle(snap);
    }
    out.truncate(n);
}

pub fn system_memory() -> Option<SystemMemory> {
    unsafe {
        let mut m: MemoryStatusEx = std::mem::zeroed();
        m.length = size_of::<MemoryStatusEx>() as u32;
        if GlobalMemoryStatusEx(&mut m) != 0 {
            Some(SystemMemory { load_pct: m.load, total: m.total_phys, avail: m.avail_phys })
        } else {
            None
        }
    }
}

/// Processes whose RAM details could not be read (always 0 on Windows).
pub fn hidden_processes() -> usize {
    0
}
