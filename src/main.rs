//! VRAM Usage Visualizer - lightweight real-time per-process VRAM viewer.
//!
//! Data sources:
//!   * Windows: PDH counters `\GPU Process Memory(*)\...` - per-process
//!     dedicated/shared GPU memory for every adapter (NVIDIA, AMD, Intel).
//!   * Linux: nvidia-smi pmon (NVIDIA, falling back to --query-compute-apps)
//!     + DRM fdinfo in /proc (amdgpu/i915/xe/NVIDIA resident memory), merged
//!     per PID. RAM from /proc on Linux.
//!   * nvidia-smi - NVIDIA-specific extras (utilization, temperature).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// `pdh`/`ram` are the GPU/RAM collector modules; off Windows the Linux
// implementations in linux_gpu.rs/linux_ram.rs provide the same interface.
#[cfg(windows)]
mod pdh;
#[cfg(not(windows))]
#[path = "linux_gpu.rs"]
mod pdh;
mod nvsmi;
#[cfg(windows)]
mod ram;
#[cfg(not(windows))]
#[path = "linux_ram.rs"]
mod ram;
mod memutil;

#[cfg(windows)]
const GPU_SRC: &str = "Windows PDH GPU Process Memory";
#[cfg(not(windows))]
const GPU_SRC: &str = "nvidia-smi + DRM fdinfo (/proc/*/fdinfo)";
#[cfg(windows)]
const RAM_SRC: &str = "Toolhelp32 + psapi";
#[cfg(not(windows))]
const RAM_SRC: &str = "/proc smaps_rollup + meminfo";

use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_millis(1000);
const UNFOCUSED_REFRESH: Duration = Duration::from_millis(4000);
const NV_OK_PERIOD: Duration = Duration::from_secs(2);
const NV_FAIL_BACKOFF: Duration = Duration::from_secs(30);
const ROW_H: f32 = 22.0;
const NAME_W: f32 = 300.0;
const PID_W: f32 = 70.0;
const MEM_W: f32 = 100.0;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--once") {
        return console_snapshot();
    }
    // Hide the console window in GUI mode (debug builds would show one).
    #[cfg(windows)]
    unsafe {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetConsoleWindow() -> *mut std::ffi::c_void;
            fn ShowWindow(hwnd: *mut std::ffi::c_void, cmd: i32) -> i32;
        }
        let hwnd = GetConsoleWindow();
        if !hwnd.is_null() {
            ShowWindow(hwnd, 0); // SW_HIDE
        }
    }

    let nv = std::sync::Arc::new(std::sync::Mutex::new(nvsmi::NvState::default()));
    let nv_paused = std::sync::Arc::new(AtomicBool::new(false));
    {
        let nv2 = nv.clone();
        let paused = nv_paused.clone();
        std::thread::spawn(move || loop {
            // Don't spawn nvidia-smi while the view is paused; cached state stays on screen.
            if paused.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            let s = nvsmi::query();
            let failed = s.err.is_some() || s.gpus.is_empty();
            if let Ok(mut g) = nv2.lock() {
                *g = s;
            }
            // Back off when nvidia-smi is missing/failing: graceful degradation
            // must not mean spawning a doomed process every 2 s forever.
            std::thread::sleep(if failed { NV_FAIL_BACKOFF } else { NV_OK_PERIOD });
        });
    }

    let app = App::new(nv, nv_paused);
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 640.0])
            .with_min_inner_size([620.0, 360.0])
            .with_title("VRAM Usage Visualizer")
            // Wayland matches the window to its .desktop entry and icon by app_id.
            .with_app_id("vram-usage-visualizer")
            // eframe otherwise installs its own default window icon, ignoring the
            // exe's embedded resource. 64x64 straight-alpha RGBA from app_preview.png.
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon_64.rgba").to_vec(),
                width: 64,
                height: 64,
            }),
        ..Default::default()
    };
    eframe::run_native("vram-usage-visualizer", opts, Box::new(|_| Ok(Box::new(app))))
}

/// `--once`: print a single sorted snapshot to stdout and exit. Useful for
/// verifying the counters without opening a window.
fn console_snapshot() -> eframe::Result<()> {
    let mut c = pdh::Collector::new();
    for _ in 0..3 {
        c.collect();
        std::thread::sleep(Duration::from_millis(800));
    }
    if let Some(e) = c.error() {
        eprintln!("GPU collector error: {e}");
    }
    let mut names = Vec::with_capacity(512);
    pdh::process_snapshot_into(&mut names);
    let mut rows = c.rows();
    for r in rows.iter_mut() {
        if let Some(pid) = r.pid {
            if let Some((_, n)) = names.iter().find(|(p, _)| *p == pid) {
                r.label = n.clone();
            }
        }
    }
    rows.sort_by(|a, b| b.dedicated.cmp(&a.dedicated));
    println!("{:<42} {:>8} {:>12} {:>12}", "process", "pid", "dedicated", "shared");
    let mut total = 0u64;
    for r in rows.iter().take(60) {
        total += r.dedicated;
        println!(
            "{:<42} {:>8} {:>12} {:>12}",
            r.label,
            r.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
            fmt_bytes(r.dedicated),
            fmt_bytes(r.shared)
        );
    }
    println!("-- total dedicated across {} tracked processes: {}", rows.len(), fmt_bytes(total));
    let nv = nvsmi::query();
    if let Some(e) = &nv.err {
        println!("nvidia-smi: {e}");
    }
    for (i, g) in nv.gpus.iter().enumerate() {
        println!("GPU {}: {} - {}/{} MiB, util {}%, {} C", i, g.name, g.used_mib, g.total_mib, g.util_pct, g.temp_c);
    }
    Ok(())
}

fn fmt_bytes(n: u64) -> String {
    const K: f64 = 1024.0;
    let x = n as f64;
    if x < K {
        format!("{n} B")
    } else if x < K * K {
        format!("{:.0} KB", x / K)
    } else if x < K * K * K {
        format!("{:.0} MB", x / (K * K))
    } else {
        format!("{:.2} GB", x / (K * K * K))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey { Name, Pid, Dedicated, Shared }

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab { Gpu, Ram }

#[derive(Clone, Copy, PartialEq, Eq)]
enum RamSortKey { Name, Count, Private, Working }

/// One row of the RAM tab: all processes sharing the same exe name, aggregated.
struct RamRow {
    name: String,
    count: usize,
    private: u64,
    working_set: u64,
    pids: Vec<u32>,
}

struct ViewRow {
    pid: Option<u32>,
    name: String,
    ded: u64,
    sha: u64,
    alive: bool,
}

struct App {
    collector: pdh::Collector,
    names: Vec<(u32, String)>,
    nv: std::sync::Arc<std::sync::Mutex<nvsmi::NvState>>,
    nv_paused: std::sync::Arc<AtomicBool>,
    nv_cached: nvsmi::NvState,
    nv_checked: Instant,
    gpu_buf: Vec<pdh::Row>,
    ram_buf: Vec<ram::ProcRam>,
    name_idx: std::collections::HashMap<u32, usize>,
    rows: Vec<ViewRow>,
    total: u64,
    filter: String,
    sort_key: SortKey,
    desc: bool,
    paused: bool,
    next: Instant,
    tab: Tab,
    ram_rows: Vec<RamRow>,
    ram_total: u64,
    sysmem: Option<ram::SystemMemory>,
    ram_sort: RamSortKey,
    ram_desc: bool,
}

impl App {
    fn new(nv: std::sync::Arc<std::sync::Mutex<nvsmi::NvState>>, nv_paused: std::sync::Arc<AtomicBool>) -> Self {
        Self {
            collector: pdh::Collector::new(),
            names: Vec::with_capacity(512),
            nv,
            nv_paused,
            nv_cached: nvsmi::NvState::default(),
            nv_checked: Instant::now(),
            gpu_buf: Vec::with_capacity(512),
            ram_buf: Vec::with_capacity(512),
            name_idx: std::collections::HashMap::with_capacity(512),
            rows: Vec::with_capacity(512),
            total: 0,
            filter: String::new(),
            sort_key: SortKey::Dedicated,
            desc: true,
            paused: false,
            next: Instant::now(),
            tab: Tab::Gpu,
            ram_rows: Vec::with_capacity(256),
            ram_total: 0,
            sysmem: None,
            ram_sort: RamSortKey::Private,
            ram_desc: true,
        }
    }

    fn refresh(&mut self) {
        // Both summary bars are always visible, so refresh system RAM on
        // every tick regardless of the active tab.
        self.sysmem = ram::system_memory();
        // Only enumerate the visible tab; a tab switch forces an immediate
        // refresh (see ui()), so the hidden tab costs nothing per tick.
        match self.tab {
            Tab::Gpu => self.refresh_gpu(),
            Tab::Ram => self.refresh_ram(),
        }
    }

    fn refresh_gpu(&mut self) {
        // Skip pmon spawning when nvsmi already reports nvidia-smi missing.
        let nv_missing = self.nv_cached.err.is_some() && self.nv_cached.gpus.is_empty();
        self.collector.set_nvidia_missing(nv_missing);
        self.collector.collect();
        // Slot-reusing process snapshot; no per-tick String churn once warm.
        pdh::process_snapshot_into(&mut self.names);
        // PID -> names index lookup map, reused across ticks (was O(n²)).
        self.name_idx.clear();
        for (i, (pid, _)) in self.names.iter().enumerate() {
            self.name_idx.insert(*pid, i);
        }
        // Filter is folded case-insensitively during comparison (memutil);
        // no per-tick lowercased copy is allocated.
        let filter = self.filter.as_str();
        self.collector.rows_into(&mut self.gpu_buf);
        let names = &self.names;
        let name_idx = &self.name_idx;
        self.rows.clear();
        self.rows.extend(self.gpu_buf.iter().filter(|r| {
            filter.is_empty()
                || memutil::contains_ci(&r.label, filter)
                || memutil::pid_contains(r.pid, filter)
        }).map(|r| {
            let proc_name = r.pid.and_then(|p| {
                name_idx.get(&p).map(|&i| names[i].1.as_str())
            });
            ViewRow {
                pid: r.pid,
                name: proc_name.map(|n| n.to_string()).unwrap_or_else(|| r.label.clone()),
                ded: r.dedicated,
                sha: r.shared,
                alive: proc_name.is_some(),
            }
        }));
        let desc = self.desc;
        let key = self.sort_key;
        self.rows.sort_by(|a, b| {
            let o = match key {
                SortKey::Name => memutil::ci_cmp(&a.name, &b.name),
                SortKey::Pid => a.pid.cmp(&b.pid),
                SortKey::Dedicated => a.ded.cmp(&b.ded),
                SortKey::Shared => a.sha.cmp(&b.sha),
            };
            if desc { o.reverse() } else { o }
        });
        self.total = self.rows.iter().map(|r| r.ded).sum();
    }

    fn refresh_ram(&mut self) {
        let filter = self.filter.as_str();
        ram::process_ram_into(&mut self.ram_buf);
        // Sort the reused buffer by name (case-insensitive) and group equal
        // names in one pass; row slots, name Strings and pid Vecs are reused.
        self.ram_buf
            .sort_unstable_by(|a, b| memutil::ci_cmp(&a.name, &b.name));
        let mut groups = 0usize;
        for pr in self.ram_buf.iter() {
            if !filter.is_empty()
                && !memutil::contains_ci(&pr.name, filter)
                && !memutil::pid_contains(Some(pr.pid), filter)
            {
                continue;
            }
            let same_group = groups > 0
                && memutil::ci_cmp(&self.ram_rows[groups - 1].name, &pr.name)
                    == std::cmp::Ordering::Equal;
            if same_group {
                let g = &mut self.ram_rows[groups - 1];
                g.count += 1;
                g.private += pr.private;
                g.working_set += pr.working_set;
                g.pids.push(pr.pid);
            } else {
                if groups < self.ram_rows.len() {
                    let slot = &mut self.ram_rows[groups];
                    slot.name.clear();
                    slot.name.push_str(&pr.name);
                    slot.count = 1;
                    slot.private = pr.private;
                    slot.working_set = pr.working_set;
                    slot.pids.clear();
                    slot.pids.push(pr.pid);
                } else {
                    self.ram_rows.push(RamRow {
                        name: pr.name.clone(),
                        count: 1,
                        private: pr.private,
                        working_set: pr.working_set,
                        pids: vec![pr.pid],
                    });
                }
                groups += 1;
            }
        }
        self.ram_rows.truncate(groups);
        let rdesc = self.ram_desc;
        let rkey = self.ram_sort;
        self.ram_rows.sort_by(|a, b| {
            let o = match rkey {
                RamSortKey::Name => memutil::ci_cmp(&a.name, &b.name),
                RamSortKey::Count => a.count.cmp(&b.count),
                RamSortKey::Private => a.private.cmp(&b.private),
                RamSortKey::Working => a.working_set.cmp(&b.working_set),
            };
            if rdesc { o.reverse() } else { o }
        });
        self.ram_total = self.ram_rows.iter().map(|r| r.private).sum();
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let focused = ui.ctx().input(|i| i.viewport().focused.unwrap_or(false));
        self.nv_paused.store(self.paused, Ordering::Relaxed);
        // Back off the tick when the window is unfocused: a mirror nobody is
        // watching should not page-fault N strings a second. The status bar
        // reports the effective interval, so honesty is preserved.
        let interval = if focused { REFRESH } else { UNFOCUSED_REFRESH };
        if !self.paused && Instant::now() >= self.next {
            self.refresh();
            self.next = Instant::now() + interval;
        }
        if !self.paused {
            let wait = self.next.saturating_duration_since(Instant::now());
            ui.ctx().request_repaint_after(wait);
        }
        // NVIDIA line cached at the table cadence; previously this took a
        // Mutex lock and cloned the whole NvState on every repaint frame.
        if !self.paused && self.nv_checked.elapsed() >= interval {
            self.nv_checked = Instant::now();
            if let Ok(g) = self.nv.lock() {
                self.nv_cached = g.clone();
            }
        }

        // ---- top bar ----
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("VRAM Usage Visualizer");
                ui.separator();
                for (t, label) in [(Tab::Gpu, "VRAM"), (Tab::Ram, "RAM")] {
                    if ui.selectable_label(self.tab == t, label).clicked() {
                        self.tab = t;
                        // Only the visible tab is refreshed; populate it now. A
                        // paused app still fills the newly shown tab once, then
                        // stays frozen.
                        if self.paused {
                            self.refresh();
                        } else {
                            self.next = Instant::now();
                        }
                    }
                }
                ui.separator();
                let pause_txt = if self.paused { "Resume" } else { "Pause" };
                if ui.button(pause_txt).clicked() {
                    self.paused = !self.paused;
                }
                ui.add_sized(
                    [220.0, ROW_H],
                    egui::TextEdit::singleline(&mut self.filter).hint_text("filter by name or pid…"),
                );
                ui.separator();
                let (sum_label, sum_val, n_proc) = match self.tab {
                    Tab::Gpu => ("Σ dedicated", self.total, self.rows.len()),
                    Tab::Ram => ("Σ private", self.ram_total, self.ram_rows.len()),
                };
                ui.strong(format!("{sum_label}: {}", fmt_bytes(sum_val)));
                ui.label(format!("· {} processes", n_proc));
                if self.paused {
                    ui.colored_label(egui::Color32::YELLOW, "paused");
                }
                if let Some(e) = self.collector.error() {
                    ui.colored_label(egui::Color32::from_rgb(230, 120, 80), format!("! {e}"));
                }
            });
            // NVIDIA summary line (if available)
            let nv = &self.nv_cached;
            if !nv.gpus.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for g in &nv.gpus {
                        let frac = if g.total_mib > 0 { g.used_mib as f32 / g.total_mib as f32 } else { 0.0 };
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(format!("{}: {} / {} MB · util {}% · {}°C", g.name, g.used_mib, g.total_mib, g.util_pct, g.temp_c)),
                        );
                    }
                });
            }
            // Physical RAM summary bar, shown on both tabs.
            if let Some(sm) = self.sysmem {
                let used = sm.total.saturating_sub(sm.avail);
                let frac = if sm.total > 0 { used as f32 / sm.total as f32 } else { 0.0 };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("Physical RAM: {} / {} in use ({}%)", fmt_bytes(used), fmt_bytes(sm.total), sm.load_pct)),
                );
            }
        });

        // ---- bottom status ----
        let hidden = match self.tab {
            Tab::Gpu => self.collector.hidden(),
            Tab::Ram => ram::hidden_processes(),
        };
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(e) = &self.nv_cached.err {
                    ui.colored_label(egui::Color32::GRAY, format!("nvidia-smi: {e}"));
                }
                if hidden > 0 {
                    ui.colored_label(
                        egui::Color32::GRAY,
                        format!("{hidden} process(es) not readable (other users)"),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let src = match self.tab {
                        Tab::Gpu => GPU_SRC,
                        Tab::Ram => RAM_SRC,
                    };
                    let unfoc = if focused { "" } else { " · unfocused" };
                    ui.label(format!("refresh: {} ms{unfoc} · source: {src}", interval.as_millis()));
                });
            });
        });

        // ---- table ----
        egui::CentralPanel::default().show(ui, |ui| {
            match self.tab {
                Tab::Gpu => self.gpu_table(ui),
                Tab::Ram => self.ram_table(ui),
            }
        });
    }
}

impl App {
    fn header(&mut self, ui: &mut egui::Ui, text: &str, key: SortKey, width: f32) {
        let arrow = if self.sort_key == key {
            if self.desc { " v" } else { " ^" }
        } else {
            ""
        };
        if ui
            .add_sized([width, ROW_H], egui::Button::new(egui::RichText::new(format!("{text}{arrow}")).strong()))
            .clicked()
        {
            if self.sort_key == key {
                self.desc = !self.desc;
            } else {
                self.sort_key = key;
                self.desc = true;
            }
        }
    }
}

impl App {
    fn gpu_table(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            self.header(ui, "Process", SortKey::Name, NAME_W);
            self.header(ui, "PID", SortKey::Pid, PID_W);
            self.header(ui, "Dedicated", SortKey::Dedicated, MEM_W);
            self.header(ui, "Shared", SortKey::Shared, MEM_W);
            ui.label(egui::RichText::new("relative usage").weak());
        });
        ui.separator();
        let max = self.rows.iter().map(|x| x.ded).max().unwrap_or(0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            for r in &self.rows {
                ui.horizontal(|ui| {
                    let text_color = if r.alive {
                        egui::Color32::from_gray(225)
                    } else {
                        egui::Color32::from_gray(110)
                    };
                    let resp = ui.add_sized(
                        [NAME_W, ROW_H],
                        egui::Label::new(egui::RichText::new(&r.name).color(text_color)),
                    );
                    resp.on_hover_ui(|ui| {
                        let pid = r.pid.map(|p| p.to_string()).unwrap_or_else(|| "?".into());
                        ui.label(format!("{}  (pid {pid})", r.name));
                    });
                    ui.add_sized(
                        [PID_W, ROW_H],
                        egui::Label::new(
                            egui::RichText::new(r.pid.map(|p| p.to_string()).unwrap_or_else(|| "—".into()))
                                .color(text_color),
                        ),
                    );
                    ui.add_sized([MEM_W, ROW_H], egui::Label::new(fmt_bytes(r.ded)));
                    ui.add_sized([MEM_W, ROW_H], egui::Label::new(fmt_bytes(r.sha)));
                    let w = ui.available_width().max(0.0);
                    let bar_frac = if max > 0 { r.ded as f32 / max as f32 } else { 0.0 };
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, ROW_H), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 3.0, egui::Color32::from_gray(38));
                    if bar_frac > 0.0 {
                        let fill = egui::Rect::from_min_size(
                            rect.min,
                            egui::vec2(rect.width() * bar_frac, rect.height()),
                        );
                        let col = if r.ded >= 1024 * 1024 * 1024 {
                            egui::Color32::from_rgb(226, 92, 78)
                        } else if r.ded >= 256 * 1024 * 1024 {
                            egui::Color32::from_rgb(226, 160, 64)
                        } else {
                            egui::Color32::from_rgb(88, 148, 226)
                        };
                        ui.painter().rect_filled(fill, 3.0, col);
                    }
                });
            }
        });
    }

    fn ram_table(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            self.ram_header(ui, "Process (grouped)", RamSortKey::Name, NAME_W);
            self.ram_header(ui, "#", RamSortKey::Count, PID_W);
            self.ram_header(ui, "Private", RamSortKey::Private, MEM_W);
            self.ram_header(ui, "Working set", RamSortKey::Working, MEM_W);
            ui.label(egui::RichText::new("relative usage").weak());
        });
        ui.separator();
        let max = self.ram_rows.iter().map(|x| x.private).max().unwrap_or(0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            for r in &self.ram_rows {
                ui.horizontal(|ui| {
                    let resp = ui.add_sized(
                        [NAME_W, ROW_H],
                        egui::Label::new(egui::RichText::new(&r.name).color(egui::Color32::from_gray(225))),
                    );
                    resp.on_hover_ui(|ui| {
                        let pids: Vec<String> = r.pids.iter().take(12).map(|x| x.to_string()).collect();
                        ui.label(format!("{} instance(s) · pids: {}", r.count, pids.join(", ")));
                    });
                    ui.add_sized([PID_W, ROW_H], egui::Label::new(r.count.to_string()));
                    ui.add_sized([MEM_W, ROW_H], egui::Label::new(fmt_bytes(r.private)));
                    ui.add_sized([MEM_W, ROW_H], egui::Label::new(fmt_bytes(r.working_set)));
                    let w = ui.available_width().max(0.0);
                    let bar_frac = if max > 0 { r.private as f32 / max as f32 } else { 0.0 };
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, ROW_H), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 3.0, egui::Color32::from_gray(38));
                    if bar_frac > 0.0 {
                        let fill = egui::Rect::from_min_size(
                            rect.min,
                            egui::vec2(rect.width() * bar_frac, rect.height()),
                        );
                        let col = if r.private >= 1024 * 1024 * 1024 {
                            egui::Color32::from_rgb(226, 92, 78)
                        } else if r.private >= 256 * 1024 * 1024 {
                            egui::Color32::from_rgb(226, 160, 64)
                        } else {
                            egui::Color32::from_rgb(88, 148, 226)
                        };
                        ui.painter().rect_filled(fill, 3.0, col);
                    }
                });
            }
        });
    }

    fn ram_header(&mut self, ui: &mut egui::Ui, text: &str, key: RamSortKey, width: f32) {
        let arrow = if self.ram_sort == key {
            if self.ram_desc { " v" } else { " ^" }
        } else {
            ""
        };
        if ui
            .add_sized([width, ROW_H], egui::Button::new(egui::RichText::new(format!("{text}{arrow}")).strong()))
            .clicked()
        {
            if self.ram_sort == key {
                self.ram_desc = !self.ram_desc;
            } else {
                self.ram_sort = key;
                self.ram_desc = true;
            }
        }
    }
}
