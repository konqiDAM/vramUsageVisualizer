# VRAM Usage Visualizer

A lightweight, real-time viewer for **per-process GPU memory usage** on Windows
and Linux. Built with Rust + [egui](https://github.com/emilk/egui) — a single
small native window, no web stack, no telemetry.

It answers one question instantly: *"How much VRAM is in use right now, and by
what?"* — so you know what to close before loading a big model.

## Features

- Live per-process **Dedicated** and **Shared** GPU memory, sorted largest-first
- Windows: uses the same source as Task Manager (`\GPU Process Memory` PDH
  counters), so it works for **every GPU vendor** (NVIDIA, AMD, Intel) with no
  extra SDKs
- Linux: NVIDIA via `nvidia-smi pmon` (falls back to `--query-compute-apps`);
  AMD/Intel via per-process DRM fdinfo (`/proc/<pid>/fdinfo`, amdgpu/i915/xe)
  — best-effort, only NVIDIA has been verified on real hardware so far
- RAM tab: private and working-set memory per process name (rows with the same
  exe name are grouped, with an instance count; Windows: psapi; Linux:
  `/proc/<pid>/smaps_rollup` with `status` fallback) plus system RAM totals
- Process names resolved via PIDs; exited processes fade out
- Filter box (name or PID), sortable columns, pause button
- VRAM and physical RAM summary bars stay visible on both tabs
- NVIDIA extras when `nvidia-smi` is present: memory used/total, utilization,
  temperature
- 1-second refresh when focused (4 seconds when unfocused), tiny footprint

<table>
  <tr>
    <td><img src="assets/screenshot-gpu.png" alt="VRAM tab" width="420"></td>
    <td><img src="assets/screenshot-ram.png" alt="RAM tab" width="420"></td>
  </tr>
</table>

## Install

Download the release for your OS from the
[latest release](https://github.com/konqiDAM/vramUsageVisualizer/releases/latest):
`vram-usage-visualizer.exe` for Windows, `vram-usage-visualizer-linux-x64` for
Linux. No installer, no dependencies.

On Linux, run `./install-linux.sh path/to/vram-usage-visualizer-linux-x64` to
install the binary, the app icon, and a menu entry for the current user. This
is needed for the app icon to show on Wayland (KDE, GNOME).

## Build & run

Windows requires the Rust toolchain and the MSVC linker (Visual Studio 2022 Build
Tools with "Desktop development with C++"):

```bat
build.bat            :: locates VS automatically, then cargo build --release
```

or, from a "Developer Command Prompt for VS 2022":

```powershell
cargo run --release
```

The binary lands in `target/release/vram-usage-visualizer.exe`.

Linux requires the Rust toolchain, a C compiler, `pkg-config`, and the Wayland /
X11 / xkbcommon / OpenGL dev packages (Debian/Ubuntu):

```sh
sudo apt install build-essential pkg-config libwayland-dev libxkbcommon-dev \
  libx11-dev libxcursor-dev libxi-dev libxrandr-dev libgl1-mesa-dev libegl1-mesa-dev
cargo build --release
./target/release/vram-usage-visualizer
```

### Console mode

```sh
./target/release/vram-usage-visualizer --once        # Linux
```

```powershell
vram-usage-visualizer.exe --once                     # Windows
```

Prints a single sorted snapshot to stdout (useful for scripts / quick checks).

## Notes

- No admin rights required.
- Windows requires Windows 10 20H1 or later (the `\GPU Process Memory` PDH
  counters do not exist on older versions).
- PDH counters are per-adapter but Windows does not tag which GPU a process
  used; the NVIDIA progress bar shows per-NVIDIA-card totals from nvidia-smi.
- On Linux, reading other users' `/proc/<pid>/fdinfo` and `/proc/<pid>/smaps_rollup`
  requires privileges, so rows for other users' processes are partial or absent.
  The status bar shows how many processes could not be read.
- On Linux kernels without `drm-client-id` in DRM fdinfo (older than 6.9),
  dup'd file descriptors of one process can be counted more than once.
- NVIDIA and DRM fdinfo data are merged per PID, so hybrid-GPU processes show
  both NVIDIA VRAM and Intel/AMD memory; NVIDIA system memory is added from
  fdinfo without double-counting VRAM already reported by `nvidia-smi pmon`.
