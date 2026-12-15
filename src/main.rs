//! VRAM Usage Visualizer - lightweight real-time per-process VRAM viewer.
//!
//! Data sources:
//!   * Windows PDH counters `\GPU Process Memory(*)\...` - per-process
//!     dedicated/shared GPU memory for every adapter (NVIDIA, AMD, Intel).
//!   * nvidia-smi - NVIDIA-specific extras (utilization, temperature).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod nvsmi;
mod pdh;

use eframe::egui;
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_millis(1000);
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
    {
        let nv2 = nv.clone();
        std::thread::spawn(move || loop {
            let s = nvsmi::query();
            if let Ok(mut g) = nv2.lock() {
                *g = s;
            }
            std::thread::sleep(Duration::from_secs(2));
        });
    }

    let app = App::new(nv);
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 640.0])
            .with_min_inner_size([620.0, 360.0])
            .with_title("VRAM Usage Visualizer"),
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
        eprintln!("PDH error: {e}");
    }
    let names = pdh::process_snapshot();
    let mut rows = c.rows();
    for r in rows.iter_mut() {
        if let Some(pid) = r.pid {
            if let Some(n) = names.get(&pid) {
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
    for g in &nv.gpus {
        println!("GPU {}: {} - {}/{} MiB, util {}%, {} C", g.name, g.name, g.used_mib, g.total_mib, g.util_pct, g.temp_c);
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

struct ViewRow {
    pid: Option<u32>,
    name: String,
    ded: u64,
    sha: u64,
    alive: bool,
}

struct App {
    collector: pdh::Collector,
    names: std::collections::HashMap<u32, String>,
    nv: std::sync::Arc<std::sync::Mutex<nvsmi::NvState>>,
    rows: Vec<ViewRow>,
    total: u64,
    filter: String,
    sort_key: SortKey,
    desc: bool,
    paused: bool,
    next: Instant,
}

impl App {
    fn new(nv: std::sync::Arc<std::sync::Mutex<nvsmi::NvState>>) -> Self {
        Self {
            collector: pdh::Collector::new(),
            names: std::collections::HashMap::new(),
            nv,
            rows: Vec::new(),
            total: 0,
            filter: String::new(),
            sort_key: SortKey::Dedicated,
            desc: true,
            paused: false,
            next: Instant::now(),
        }
    }

    fn refresh(&mut self) {
        self.collector.collect();
        self.names = pdh::process_snapshot();
        let filter = self.filter.to_lowercase();
        let mut rows: Vec<ViewRow> = self
            .collector
            .rows()
            .into_iter()
            .filter(|r| {
                filter.is_empty()
                    || r.label.to_lowercase().contains(&filter)
                    || r.pid.map(|p| p.to_string()).unwrap_or_default().contains(&filter)
            })
            .map(|r| {
                let alive = r.pid.map(|p| self.names.contains_key(&p)).unwrap_or(false);
                let name = r.pid
                    .and_then(|p| self.names.get(&p).cloned())
                    .unwrap_or_else(|| r.label.clone());
                ViewRow { pid: r.pid, name, ded: r.dedicated, sha: r.shared, alive }
            })
            .collect();
        let desc = self.desc;
        let key = self.sort_key;
        rows.sort_by(|a, b| {
            let o = match key {
                SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortKey::Pid => a.pid.cmp(&b.pid),
                SortKey::Dedicated => a.ded.cmp(&b.ded),
                SortKey::Shared => a.sha.cmp(&b.sha),
            };
            if desc { o.reverse() } else { o }
        });
        self.total = rows.iter().map(|r| r.ded).sum();
        self.rows = rows;
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !self.paused && Instant::now() >= self.next {
            self.refresh();
            self.next = Instant::now() + REFRESH;
        }
        if !self.paused {
            let wait = self.next.saturating_duration_since(Instant::now());
            ui.ctx().request_repaint_after(wait);
        }

        // ---- top bar ----
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("VRAM Usage Visualizer");
                ui.separator();
                let pause_txt = if self.paused { "▶ Resume" } else { "⏸ Pause" };
                if ui.button(pause_txt).clicked() {
                    self.paused = !self.paused;
                }
                ui.add_sized(
                    [220.0, ROW_H],
                    egui::TextEdit::singleline(&mut self.filter).hint_text("filter by name or pid…"),
                );
                ui.separator();
                ui.strong(format!("Σ dedicated: {}", fmt_bytes(self.total)));
                ui.label(format!("· {} processes", self.rows.len()));
                if self.paused {
                    ui.colored_label(egui::Color32::YELLOW, "paused");
                }
                if let Some(e) = self.collector.error() {
                    ui.colored_label(egui::Color32::from_rgb(230, 120, 80), format!("⚠ {e}"));
                }
            });
            // NVIDIA summary line (if available)
            let nv = self.nv.lock().unwrap().clone();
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
        });

        // ---- bottom status ----
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(e) = &self.nv.lock().unwrap().err {
                    ui.colored_label(egui::Color32::GRAY, format!("nvidia-smi: {e}"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(format!("refresh: {} ms · source: Windows PDH GPU Process Memory", REFRESH.as_millis()));
                });
            });
        });

        // ---- table ----
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                self.header(ui, "Process", SortKey::Name, NAME_W);
                self.header(ui, "PID", SortKey::Pid, PID_W);
                self.header(ui, "Dedicated", SortKey::Dedicated, MEM_W);
                self.header(ui, "Shared", SortKey::Shared, MEM_W);
                ui.label(egui::RichText::new("relative usage").weak());
            });
            ui.separator();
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
                        resp.on_hover_text(format!(
                            "{}  (pid {})",
                            r.name,
                            r.pid.map(|p| p.to_string()).unwrap_or_else(|| "?".into())
                        ));
                        ui.add_sized(
                            [PID_W, ROW_H],
                            egui::Label::new(
                                egui::RichText::new(r.pid.map(|p| p.to_string()).unwrap_or_else(|| "—".into()))
                                    .color(text_color),
                            ),
                        );
                        ui.add_sized([MEM_W, ROW_H], egui::Label::new(fmt_bytes(r.ded)));
                        ui.add_sized([MEM_W, ROW_H], egui::Label::new(fmt_bytes(r.sha)));
                        // bar, scaled to the largest value currently on screen
                        let max = self.rows.iter().map(|x| x.ded).max().unwrap_or(0);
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
        });
    }
}

impl App {
    fn header(&mut self, ui: &mut egui::Ui, text: &str, key: SortKey, width: f32) {
        let arrow = if self.sort_key == key {
            if self.desc { " ▼" } else { " ▲" }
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
