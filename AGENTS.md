# AGENTS.md

Guidance for AI coding agents working in this repository.

## What this is

**VRAM Usage Visualizer** — a lightweight, real-time, per-process GPU/RAM viewer
for Windows and Linux. Single-window desktop app, target binary size kept
small (~8 MB).

- Repo: https://github.com/konqiDAM/vramUsageVisualizer

## Build (Windows, MSVC)

```bat
build.bat            :: calls vcvars64 (VS 2022 BuildTools), then cargo build --release
```

- **Do not build from Git Bash directly** — Git's `/usr/bin/link.exe` (GNU coreutils)
  shadows the MSVC linker and every build script fails with "linker `link.exe` not
  found". Always go through `build.bat` (it locates VS via vswhere and works for any
  user/machine), or build from a "Developer Command Prompt for VS 2022".
- Output: `target/release/vram-usage-visualizer.exe`
- `--once` CLI flag prints a single sorted snapshot to stdout and exits (useful for
  headless verification without opening a window).

## Build (Linux)

```bash
cargo build --release
```

- Needs a Rust toolchain, `cc`, `pkg-config`, and Wayland/X11/OpenGL dev
  libraries (e.g. Debian/Ubuntu: `libwayland-dev libxkbcommon-dev libx11-dev
  libxcursor-dev libxi-dev libxrandr-dev libgl1-mesa-dev libegl1-mesa-dev`).
- Output: `target/release/vram-usage-visualizer`. `--once` works the same.

## Architecture

Tiny by design. Only runtime dependency: `eframe` (egui); `winres` is a
build-dependency used only to embed the Windows icon. **No other crates** — all
Windows APIs are called via raw FFI (`#[link]` + `extern "system"`). Keep it
that way.

| File | Role |
|---|---|
| `src/main.rs` | App state, tab switching (GPU / RAM), tables, sorting, refresh loop (~1 s) |
| `src/pdh.rs` | Per-process VRAM via PDH counters `\GPU Process Memory(*)\...` (works for all GPU vendors, Windows only) |
| `src/linux_gpu.rs` | Linux drop-in for `pdh` (same interface, selected via `#[path]` in `main.rs`): NVIDIA via `nvidia-smi pmon -s m` fb MB (covers graphics processes; `--query-compute-apps` fallback), plus best-effort DRM fdinfo `drm-resident-*` for amdgpu/i915/xe |
| `src/nvsmi.rs` | NVIDIA-only extras (util %, temp) by shelling out to `nvidia-smi` |
| `src/ram.rs` | System RAM per process via Toolhelp32 snapshot + psapi `GetProcessMemoryInfo`; totals via `GlobalMemoryStatusEx` (Windows only) |
| `src/linux_ram.rs` | Linux drop-in for `ram`: `/proc/<pid>/smaps_rollup` (Private_Clean+Dirty, Rss) with `RssAnon`/`VmRSS` status fallback; totals from `/proc/meminfo` |
| `src/memutil.rs` | Zero-allocation case-insensitive string compare / filter / PID helpers for the refresh hot path |
| `build.rs` | Embeds `assets/app.ico` into the exe via `winres` (Windows only) |
| `assets/make_icon.ps1` | Regenerates `app.ico` (16–256 px) + `icon_64.rgba` from `app_preview.png` (System.Drawing) |
| `assets/vram-usage-visualizer.desktop` | Linux desktop entry; its name and `StartupWMClass` must match the window `app_id` |
| `install-linux.sh` | Installs the binary, `app_preview.png` as a hicolor icon, and the desktop entry for the current user (needed for the Wayland icon) |

## Conventions

- Source files must be **UTF-8** (they contain Σ, —, emoji). If writing files from
  Python on Windows, pass `encoding="utf-8"` explicitly — Python's default cp1252
  on Windows corrupts them and rustc rejects them.
- **Keep eframe on the `glow` backend** (see Cargo.toml). The default `wgpu`/D3D12
  backend reserves ~2.5x more system RAM (~400 MB private vs ~150 MB for the same
  window, measured on an RTX 3090 + RX 5700 XT machine). Don't re-enable eframe's
  default features without re-measuring.
- Keep FFI structs `#[repr(C)]` with fields sized for x86_64 (`usize` for
  ULONG_PTR). Set the `cb`/`dw_size` size fields from `size_of` at runtime.
- UI rows use fixed widths (`NAME_W`, `PID_W`, `MEM_W`) and `ROW_H`; sort state is
  per-tab (`sort_key`/`desc` for GPU, `ram_sort`/`ram_desc` for RAM) — keep them
  independent when adding columns.
- Graceful degradation: missing nvidia-smi, a PDH error, or no Linux GPU source
  (no `nvidia-smi` and no DRM fdinfo stats) must never crash the app; show the
  error as a colored label instead.
- The window icon comes from `assets/icon_64.rgba` (64x64, straight-alpha RGBA
  converted from `assets/app_preview.png`) via `ViewportBuilder::with_icon`;
  eframe ignores the exe icon resource for the title bar. After changing
  `app_preview.png`, run `assets/make_icon.ps1` to refresh both files.
- On Linux Wayland the compositor ignores `with_icon` and looks up the icon by
  `app_id` (`vram-usage-visualizer`). Keep `ViewportBuilder::with_app_id`, the
  `.desktop` file name/`StartupWMClass`, and the installed hicolor icon name in
  sync; `install-linux.sh` installs them.

## Workflow

- Commit with clear messages.
- Unit tests exist (`#[cfg(test)]` in `src/linux_gpu.rs`, `src/linux_ram.rs`,
  `src/nvsmi.rs`); run `cargo test` on Linux. CI does not run them. Also verify
  with `vram-usage-visualizer --once` (`vram-usage-visualizer.exe --once` on
  Windows) and by launching the GUI and watching the refresh loop.
- **Every verified change ships**: once a code change builds and passes
  verification, bump `version` in `Cargo.toml` and stage the matching
  `Cargo.lock` root-version update in the same commit (CI builds with
  `--locked`; splitting them fails the build), commit, and push to `main` in the
  same session. Do not leave verified work uncommitted or unpushed.
- **Releasing**: CI cuts and pushes the `vX.Y.Z` tag on any `Cargo.toml` version
  change on `main`, builds on `windows-latest` and `ubuntu-latest`, and attaches
  `vram-usage-visualizer.exe` and `vram-usage-visualizer-linux-x64` to a GitHub
  Release (see `.github/workflows/build.yml`). Pushing the version bump is the
  tag+release step; if CI fails to tag, create `vX.Y.Z` and push it manually.
