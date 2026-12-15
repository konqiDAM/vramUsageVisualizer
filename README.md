# VRAM Usage Visualizer

A lightweight, real-time viewer for **per-process GPU memory usage** on Windows.
Built with Rust + [egui](https://github.com/emilk/egui) — a single small native
window, no web stack, no telemetry.

It answers one question instantly: *"How much VRAM is in use right now, and by
what?"* — so you know what to close before loading a big model.

## Features

- Live per-process **Dedicated** and **Shared** GPU memory, sorted largest-first
- Uses the same source as Task Manager (`\GPU Process Memory` PDH counters),
  so it works for **every GPU vendor** (NVIDIA, AMD, Intel) with no extra SDKs
- Process names resolved via PIDs; exited processes fade out
- Filter box (name or PID), sortable columns, pause button
- NVIDIA extras when `nvidia-smi` is present: memory used/total, utilization,
  temperature
- 1-second refresh, tiny footprint

## Install

Download `vram-usage-visualizer.exe` from the
[latest release](https://github.com/konqiDAM/vramUsageVisualizer/releases/latest)
and run it. No installer, no dependencies.

## Build & run

Requires the Rust toolchain and the MSVC linker (Visual Studio 2022 Build
Tools with "Desktop development with C++").

```bat
build.bat            :: locates VS automatically, then cargo build --release
```

or, from a "Developer Command Prompt for VS 2022":

```powershell
cargo run --release
```

The binary lands in `target/release/vram-usage-visualizer.exe`.

### Console mode

```powershell
vram-usage-visualizer --once
```

Prints a single sorted snapshot to stdout (useful for scripts / quick checks).

## Notes

- No admin rights required.
- PDH counters are per-adapter but Windows does not tag which GPU a process
  used; the NVIDIA progress bar shows per-NVIDIA-card totals from nvidia-smi.
