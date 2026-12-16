# Linux improvements TODO

Findings from a review of the Linux port (`src/linux_gpu.rs`, `src/linux_ram.rs`,
`src/main.rs`). Measure before and after each item.

## Correctness and reporting

- [x] Merge NVIDIA and DRM data per GPU instead of skipping DRM rows for a PID
      that `nvidia-smi` already reported. Today a hybrid-GPU process loses the
      Intel/AMD memory, and NVIDIA shared/system memory is not added.
- [x] Show in the UI that processes of other users cannot be read
      (`/proc/<pid>/fd` and `smaps_rollup` are limited by permissions).
- [x] Fix the outdated doc comment in `main.rs`: it says "compute-apps", but the
      code now uses `pmon` first.
- [x] On old kernels without `drm-client-id`, dup'd fds can be counted twice.
      At least note this in the UI or docs.

## Resource use: `nvidia-smi`

- [x] Run `nvidia-smi pmon` in a background thread, not on the UI thread. It can
      block the UI for tens to hundreds of ms each refresh.
- [x] Add failure backoff to the collector, like the `nvsmi` background thread
      has. On systems without NVIDIA, `pmon` is tried every second.
- [x] Skip `nvidia-smi` when no NVIDIA GPU exists (check
      `/proc/driver/nvidia/version`) or when `nvsmi` already reports it missing.
- [x] Refresh `pmon` every 2 s, matching the `nvsmi` query, to halve the spawns.
      Each spawn is a short-lived process with tens of MB of memory.

## Resource use: DRM scan

- [x] Reuse path buffers in `drm_rows` instead of a `format!` per fd.
- [x] Cache the fds per PID that pointed at `/dev/dri/` last tick, so the scan
      does not `readlink` every fd of every process every second.
- [x] Reuse the `HashMap` and `HashSet` in `drm_rows` across ticks instead of
      allocating them each time.

## Resource use: RAM scan

- [x] Read `/proc/<pid>/status` first (cheap, world-readable), and read
      `smaps_rollup` only for rows that need it (for example, the top rows or
      filtered rows), or read it less often. (Reads `smaps_rollup` at most
      every 5 s per PID; `status` is read first as fallback and every tick for
      processes whose `smaps_rollup` is unreadable.)
- [x] Cache PID to name between ticks. Today `readlink /proc/<pid>/exe` runs for
      every process every tick, and twice on the GPU tab. (Shared cache with a
      5 s TTL so an `exec` with the same PID is still picked up.)
- [x] Skip kernel threads early (no `/proc/<pid>/exe`).

## Resource use: allocations in the app

- [x] Replace the per-tick `BTreeMap<String, RamRow>` in `refresh_ram` (with
      `to_lowercase()`, name clones, and a `Vec<u32>` per group). Sort the reused
      `ram_buf` by name and group in place.
- [x] Replace the O(n²) `names.iter().find` per row in `refresh_gpu` with a PID
      lookup map.
- [x] Reuse row slots in `Collector::rows_into` instead of cloning `Row` and its
      `String` each tick.
- [x] Reuse the `HashMap`s in `linux_gpu::collect_all` across ticks.

## Optional (measure first)

- [ ] Check if removing the `accesskit` feature saves memory on Linux.
      (Not measured: this environment has no display server to run the GUI.)
- [x] Keep the `glow` backend. Keep both `x11` and `wayland` for portability.
