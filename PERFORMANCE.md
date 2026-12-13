# Performance Fork Notes

This fork of [julyx10/lap](https://github.com/julyx10/lap) carries three performance
changes for large libraries. Everything is **hardware-agnostic**: no parameter is
tuned for a specific machine, all concurrency and device choices are made at
runtime, and machines that cannot benefit from a change automatically keep the
original behavior.

The design document (Chinese) is in [PERF_IMPROVEMENT_PLAN.md](PERF_IMPROVEMENT_PLAN.md).

## What changed

| Area | Change | Effect |
|---|---|---|
| Thumbnail generation (M1) | Backend permits and frontend scheduler concurrency scale with CPU cores: `clamp(cores - 2, 2, 16)` | Faster first-pass thumbnail building on multi-core machines; identical behavior on small ones |
| Face indexing (M2) | The single locked face engine (strictly serial) is replaced by an adaptive worker pool: `clamp(cores / 2, 2, 12)` workers, each with its own ONNX sessions; per-worker intra-op threads keep `workers x threads <= cores` | Face indexing parallelizes across cores; measured **2.44x–2.65x** on 300 real samples, with **identical detection results** |
| Face indexing (M3) | Optional DirectML (GPU) execution on Windows, activated only after an empirical probe wins | GPU-class machines get automatic GPU execution; everyone else is untouched |
| Build robustness | Two upstream Windows build fixes | See "Build fixes" below |

## How GPU activation works (M3)

There is no GPU toggle in the UI and none is needed:

1. When face indexing starts, a probe times dummy detections (the exact
   `1x3x640x640` input the real pipeline uses, best of 3 runs) on a CPU session
   and on DirectML device ids `0..5`. Hybrid-GPU laptops often expose the iGPU
   as device 0, so every id is measured and the fastest one wins.
2. GPU mode is enabled **only if some device beats the CPU baseline by 2x**.
   Session-creation success alone proves nothing: ORT silently falls back to
   CPU on machines without a usable DX12 device, and an iGPU can be no faster
   than the CPU. The empirical probe rejects both cases.
3. In GPU mode, indexing runs a small pool of concurrent DML sessions (default
   2) instead of CPU workers. The winning device id is reused by every worker.

### Environment variables (all optional)

| Variable | Default | Meaning |
|---|---|---|
| `LAP_FACE_GPU` | unset (enabled on Windows) | Set to `0` / `false` to disable the GPU path entirely |
| `LAP_FACE_GPU_WORKERS` | `2` | Concurrent DirectML sessions in GPU mode (clamped to 1..=8) |

On the development machine used to validate this fork (a hybrid iGPU+dGPU
laptop), **no DirectML device beat the 2x CPU threshold, so indexing correctly
stayed in CPU mode** — the guardrail does not mis-tune GPU-less or GPU-slow
machines. Machines where DirectML genuinely wins activate GPU mode
automatically, with a one-line log message (`[face-index] DirectML EP active on
device N ...`).

## Reproducing the benchmark

The benchmark ships as an `#[ignore]` test so a plain `cargo test` stays fast.
It measures the serial baseline (equivalent to the original implementation)
against the M2 worker pool and the M3 GPU pool, using thumbnail-sized JPEG
bytes — the same input the real indexing pipeline consumes.

```bash
cd src-tauri
# Models are expected in src-tauri/resources/models (scripts/download_models.ps1)
FACE_BENCH_DIR=/path/to/your/photos FACE_BENCH_N=300 \
  cargo test bench_serial_vs_pool -- --ignored --nocapture
```

Output shape:

```text
samples: 300 (from /path/to/your/photos)
cores: Some(20), pool workers: 10, intra/worker: 2
serial :      5.54s  faces=232  (18.5 ms/img)
pool   :      2.09s  faces=232  (7.0 ms/img)  processed=300
speedup: 2.65x
gpu    : skipped (DirectML not effective on this machine)
```

- `faces=` must match between serial and pool paths; a mismatch prints a
  warning (results equivalence is part of the acceptance criteria).
- The GPU line runs automatically only when the probe qualifies a device;
  otherwise the skip line is printed honestly.

## Building from source

Everything needed to rebuild this branch ships with the repository; nothing
below is machine-specific beyond a standard toolchain.

1. **Prerequisites**: Node.js 20+ with pnpm 9, Rust stable (`stable-msvc` on
   Windows), CMake and NASM on `PATH` (used by `build.rs` to compile the
   bundled C++ libraries), and a C++ compiler toolchain (MSVC Build Tools,
   gcc, or clang).
2. **Submodules**: clone with `--recursive`, or run `git submodule update
   --init --recursive` on an existing clone (LibRaw, libjpeg-turbo, libheif,
   libde265).
3. **AI models** (required by `build.rs` — the build fails without them):
   - macOS / Linux: `./scripts/download_models.sh`
   - Windows: `powershell -File scripts/download_models.ps1`
   The bash script pins model revisions and verifies SHA-256 checksums.
4. **FFmpeg sidecars** (required by `build.rs`):
   - macOS / Linux: `./scripts/download_ffmpeg_sidecar.sh <platform> <arch>`
     (e.g. `linux x86_64`, `linux aarch64`, `macos aarch64`)
   - Windows: `powershell -File scripts/download_ffmpeg_sidecar.ps1` (auto
     -detects x64/arm64, or pass `-Arch x64`)
5. **Frontend**: `pnpm install && pnpm build` in `src-vite/` (or let
   `cargo tauri build` / `pnpm tauri dev` drive it).
6. **Build / verify**:
   - `cargo check` and `cargo test` in `src-tauri/`
   - benchmark: the command in the previous section
   - full app: `cargo tauri build` (or `pnpm tauri build`)

### Windows quirks worth knowing

The build-rs Ninja fallback added in this fork covers machines where Visual
Studio instances are not registered (empty `vswhere` output): CMake switches
to the Ninja generator automatically for the bundled C++ libraries. Two
Git-Bash-specific pitfalls remain:

- Git Bash ships its own GNU `link.exe`, which shadows the MSVC linker when
  `cargo` is invoked from a plain Git Bash shell. Put the MSVC
  `VC\Tools\MSVC\<ver>\bin\Hostx64\x64` directory first in `PATH`, or build
  from a Visual Studio developer prompt / PowerShell.
- If `rustc` reports `LNK1181: kernel32.lib not found`, the MSVC `INCLUDE`/
  `LIB` and Windows SDK paths are missing from the environment — build from
  a Visual Studio developer prompt, or export the same `INCLUDE`/`LIB`/`PATH`
  values it sets.

These quirks do not affect CI or developers building from PowerShell/cmd with
a normal Visual Studio installation.

## Guarantees verified on this fork

- **Detection equivalence**: face counts and embeddings inputs are identical to
  the original implementation; clustering consumes the same data.
- **Resume safety (M2)**: cancellation stops the producer, workers skip
  remaining tasks, and results already computed are flushed — an interrupted
  indexing run never repeats or loses work.
- **Worker isolation (M2)**: a worker panic is caught and reported; the file
  stays unprocessed for the next run instead of poisoning the pool.
- **Full test suite**: 424 passed / 10 failed / 9 ignored — the 10 failures are
  pre-existing Windows filesystem-semantics tests that upstream CI (packaging
  only, no tests) has never exercised; they are unrelated to these changes.

## Build fixes included

- **libde265 CRT mismatch**: NMake (single-config) builds honored no
  `CMAKE_BUILD_TYPE`, so the static lib referenced the Debug CRT and linking
  the Release-CRT Rust binary failed with `LNK2019 __imp__CrtDbgReport`.
  Windows default-generator builds now pass `-DCMAKE_BUILD_TYPE=Release`.
  `cargo check` masked this because it never links.
- **CMake generator fallback**: on machines where Visual Studio instances are
  not registered (vswhere returns nothing), the C++ builds fall back to the
  Ninja generator automatically, and NMake-style single-config output paths
  were added to the library search candidates.
