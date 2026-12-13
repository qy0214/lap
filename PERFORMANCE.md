# Performance Fork Notes

This fork of [julyx10/lap](https://github.com/julyx10/lap) carries performance
work for large libraries. Everything is **hardware-agnostic**: no parameter is
tuned for a specific machine, all concurrency and device choices are made at
runtime, and machines that cannot benefit from a change automatically keep the
original behavior.

The design document (Chinese) is in [PERF_IMPROVEMENT_PLAN.md](PERF_IMPROVEMENT_PLAN.md).
Its status, item by item, is in the plan's section 6.

## Versioning and upstream sync

- **Platform scope**: this branch ships **Windows x64 only**, in two shapes —
  an MSI installer and a portable (no-install) zip
  (`scripts/make_portable_windows.ps1`). macOS/Linux packaging is not built
  here; use upstream for those.
- **Name / version**: `LAP Performance Experiment`, version `0.0.x`. The first
  experiment build is `0.0.1`; iterate `0.0.2`, `0.0.3`, ... for each shipped
  experiment. The MSI carries the name and version
  (`LAP Performance Experiment_0.0.1_x64_en-US.msi`); the executable keeps the
  upstream name `Lap.exe` (`mainBinaryName`) so existing docs and scripts stay
  valid.
- **Upstream is read-only**: the local `upstream` remote (julyx10/lap) has push
  disabled; this fork never pushes to it and never opens PRs against it.
- **Two update channels** (Settings → About → Update channel):
  - `Performance experiment` (default): compares the newest release tag of this
    fork on GitHub with the running version and, when newer, opens that
    release's page for a manual download (MSI or portable zip). This fork's
    builds are not signed with the configured updater key, so in-place install
    is not offered.
  - `Upstream official release`: the original julyx10/lap signed feed, which can
    download and install the official build in place.
  Keeping only the upstream feed would make every check report "new version
  available" (upstream releases are ahead of `0.0.x`) and let upstream's package
  replace this experiment build, which is why the experiment channel is the
  default. `bundle.createUpdaterArtifacts` stays off (no fork signing key).
- **How upstream changes are taken**: `git fetch upstream` then
  `git rebase upstream/main`, i.e. this fork's commits are replayed on top of the
  current upstream tip. As of `0.0.1` the branch contains upstream
  `main@7e658409` in full plus 17 local commits (0 commits behind).
- Machine-specific settings (portable cmake/nasm/ninja, benchmark batches) live
  in `.tools/`, which is git-ignored; packaging output goes to `dist/`
  (also ignored).

## What changed

| Area | Change | Effect |
|---|---|---|
| Thumbnails (M1) | Backend permits and frontend scheduler concurrency scale with CPU cores: `clamp(cores - 2, 2, 16)`, further capped by free memory (`free_gb / 2`) | Faster first-pass thumbnail building on multi-core machines; identical behavior on small ones |
| Face indexing (M2) | The single locked face engine (strictly serial) is replaced by an adaptive worker pool: `0.8 x cores` workers (2..16), each with its own ONNX sessions and `cores / workers` intra-op threads (1 in practice) | Face indexing parallelizes across cores; measured **up to 3.86x** on 300 real samples, with **identical detection results** (bbox IoU and embedding cosine both 1.0) |
| Face indexing (M2 hardening) | The producer queue is **bounded** (64 in-flight thumbnails) and the pool halves itself when free memory drops below 1 GB | Memory stays flat on 100k-photo libraries instead of buffering every thumbnail |
| Face indexing (M3) | Optional DirectML (GPU) execution on Windows, activated only after an empirical probe wins; a DirectML failure at inference time disables the EP for the rest of the session | GPU-class machines get automatic GPU execution; everyone else is untouched, and a broken driver cannot fail an entire run |
| Settings, People search | New "Acceleration" option: Auto / CPU only / GPU (if available), plus the effective path and worker count of the last run, and a photos-per-second line in the indexing overlay | Users can force CPU on shared or battery-powered machines and can see what actually ran |
| Benchmark | `lap bench` CLI producing a JSON report (timings, throughput, peak memory, EP, model input shapes, equivalence metrics) | Any machine can produce reproducible numbers; the equivalence gates are checked automatically |
| Build robustness | Two upstream Windows build fixes | See "Build fixes" below |

## How face indexing is scheduled

```text
producer (1 thread)          bounded queue (64)          workers (N, own ONNX sessions)
thumbnail bytes from DB  ->  backpressure when full  ->  decode + detect + embed
                                                             |
                                        results -> consumer: batch DB write (32 images/txn)
```

- `N = 0.8 x cores` (2..16), capped by free memory (one worker per 256 MB of
  free RAM, halved below 1 GB); each worker gets `cores / N` intra-op threads,
  which is 1 thread on any machine with 3+ cores.
- The queue bound is what keeps memory flat on the input side: a 100k-photo
  library enqueues at most 64 thumbnails at a time instead of the whole library.
- The producer runs on its **own thread** so the consumer writes results while
  production continues. Before that, results of already-processed photos piled
  up in the result channel until the last file was enqueued — bounded input, but
  unbounded output, which is exactly the growth the queue was meant to prevent
  (found in the 0.0.2 audit).
- A worker that panics is reported and the file stays unprocessed for the next
  run; the pool keeps working.
- Cancellation is checked before every inference, so an interrupted run stops
  within about one image per worker and flushes what it has already computed.
- Progress events are throttled to every 50 images or 500 ms (whichever comes
  first) and carry `processed_per_sec`, which the People panel shows as a
  throughput line.

## How GPU activation works (M3)

1. The DXGI adapters are enumerated first (`list_dxgi_adapters`), so DirectML
   device ids can be mapped to real cards. DirectML ids follow DXGI order, which
   on hybrid laptops means **id 0 is the integrated GPU** — picking "the fastest
   id" without names is how "GPU acceleration" ends up on the iGPU while the
   discrete card stays idle.
2. Probing order: discrete adapters first (largest dedicated VRAM first), then
   integrated ones. Software adapters (WARP / Basic Render Driver) and ids with
   no matching adapter are never probed: ORT happily accepts an out-of-range
   DirectML device id and silently runs it on the default adapter, which looks
   like GPU mode but is not. `LAP_FACE_GPU_DEVICE=<id>` pins a device.
3. Each candidate times the exact `1x3x640x640` input the pipeline uses (best of
   3 runs) against a CPU session. In **Auto** mode GPU wins only when it beats
   the CPU baseline by 2x; forced GPU mode accepts any device that is not
   slower.
4. In GPU mode, indexing runs a small pool of concurrent DML sessions (default
   2). If a session fails at inference time the worker reloads on CPU and the EP
   stays disabled for the rest of the process.

Measured on this fork's development laptop (Intel Iris Xe + RTX 3060 Laptop,
same 640x640 input, best of 3):

| Adapter | DML time | CPU baseline | Verdict |
|---|---|---|---|
| RTX 3060 Laptop (5994 MB) | 41.5 ms | 41.4 ms | no gain |
| Iris Xe (128 MB) | 32.9 ms | 41.4 ms | 1.26x, below the 2x bar |
| Microsoft Basic Render Driver | — | — | software adapter, skipped |

So the guardrail keeps this machine on the CPU pool, correctly. The reason is
model shape, not a broken GPU path: a 2.4 MB detector at batch 1 spends its time
in dispatch and transfer, so a 3060 cannot show its advantage. Batching would be
the lever, and the bundled detection model is fixed at batch 1 (see P2-2).

### Environment variables (all optional)

| Variable | Default | Meaning |
|---|---|---|
| `LAP_FACE_GPU` | unset (enabled on Windows) | Set to `0` / `false` to disable the GPU path entirely |
| `LAP_FACE_GPU_WORKERS` | `2` | Concurrent DirectML sessions in GPU mode (clamped to 1..=8) |
| `LAP_BENCH_MODELS` | unset | Model directory for `lap bench` when `--models` is not given |

The settings option is the normal way to choose; the environment variables
remain as an override for troubleshooting.

On the development machine used to validate this fork (a hybrid iGPU+dGPU
laptop), **no DirectML device beat the 2x CPU threshold, so indexing correctly
stayed in CPU mode** — the guardrail does not mis-tune GPU-less or GPU-slow
machines. Machines where DirectML genuinely wins activate GPU mode
automatically, with a one-line log message (`[face-index] DirectML EP active on
device N ...`).

## Built-in benchmark (`lap bench`)

The benchmark runs headless, before any window or database is opened, so it can
be scripted on a build machine:

```bash
# Windows (PowerShell) — models come from resources/models automatically.
# The release build is GUI-subsystem, so wait for it and/or write a file:
$p = Start-Process .\Lap.exe -ArgumentList 'bench','--dir','D:\photos','--n','300','--out','report.json' -NoNewWindow -Wait -PassThru
$p.ExitCode

# from a source checkout
cd src-tauri
cargo run -- bench --dir D:/photos --n 300 --accel auto --out report.json
```

| Flag | Meaning |
|---|---|
| `--dir, -d` | Directory scanned for samples (jpg/jpeg/png), required |
| `--n, --limit` | Sample cap, default 300 |
| `--accel` | `auto` (default), `cpu`, or `gpu` |
| `--workers, -w` | Worker-count override; sweeps the adaptive rule on this machine |
| `--models` | Model directory override |
| `--out, -o` | Write the JSON report to this file (stdout always gets it) |

Each sample is decoded once and re-encoded at ~512px, i.e. the thumbnail bytes
the real pipeline feeds to workers, so both phases measure detection +
embedding rather than disk IO.

Report shape (abridged, this machine, 300 samples):

```json
{
  "samples": 300,
  "hardware": { "logical_cores": 20, "available_memory_mb": 20970, "peak_rss_mb": 944 },
  "models": {
    "input_shapes": { "detection": [1, 3, -1, -1], "embedding": [-1, 3, 112, 112] },
    "detection_batch_dynamic": false,
    "batch_inference_available": false
  },
  "serial": { "seconds": 5.31, "ms_per_image": 17.7, "faces": 194, "processed": 300,
              "stage": { "per_image_ms": { "decode": 0.42, "detect": 11.9, "embed": 5.4 },
                         "share_percent": { "decode": 2.4, "detect": 67.0, "embed": 30.6 } } },
  "pool":   { "seconds": 1.38, "ms_per_image": 4.6, "faces": 194, "processed": 300,
              "workers": 16, "intra_threads": 1,
              "stage": { "per_image_ms": { "decode": 1.48, "detect": 41.95, "embed": 19.17 },
                         "share_percent": { "decode": 2.4, "detect": 67.0, "embed": 30.6 } } },
  "gpu": null,
  "acceleration": { "requested": "auto", "effective": "cpu",
                    "cpu_ms": 32.54, "gpu_ms": 19.5, "device": null },
  "speedup": { "pool_vs_serial": 3.86, "gpu_vs_serial": null },
  "equivalence": {
    "pool_vs_serial": {
      "face_count_baseline": 194, "face_count_candidate": 194,
      "matched_faces": 194, "unmatched_faces": 0,
      "bbox_iou": { "mean": 1.0, "min": 1.0 },
      "embedding_cosine": { "mean": 1.0, "min": 1.0 },
      "passes": true
    }
  }
}
```

How to read it:

- `speedup.pool_vs_serial` is the headline number; it varies with core count.
- `equivalence.*.passes` is the hard gate from the plan: same face count, every
  face matched (IoU >= 0.98), embeddings aligned (cosine >= 0.99). Clustering is
  deterministic given identical embeddings and an unchanged threshold, so an
  identical input set yields an identical person count.
- `gpu` is `null` when the probe rejected every DirectML device — that is an
  honest skip, not a failure; `acceleration.cpu_ms` / `gpu_ms` show the probe
  measurement behind the decision.
- `models.batch_inference_available` reports whether the detection graph accepts
  a dynamic batch dimension. This fork's `det_500m.onnx` is fixed at batch 1, so
  the plan's P2-2 (batch inference) is not applicable without a new model export.

The same measurement is available as an ignored test:

```bash
FACE_BENCH_DIR=/path/to/photos FACE_BENCH_N=300 \
  cargo test bench_serial_vs_pool -- --ignored --nocapture
```

## Measured on this fork

| Metric | Value |
|---|---|
| Samples | 300 real photos (thumbnail-sized JPEG bytes) |
| Machine | Windows, 20 logical cores, ~20 GB free RAM, hybrid iGPU + dGPU |
| Serial baseline | 17.7 ms/img debug, 14.9 ms/img release (one engine, 4 intra-op threads) |
| Worker pool (16 workers, 1 thread each) | 4.6 ms/img debug, 4.3 ms/img release |
| Speedup | **3.86x** (debug) / **3.50x** (release build) |
| Peak RSS | 942-944 MB (ONNX runtime included) |
| Equivalence | 194/194 faces, all matched, IoU 1.0, cosine 1.0, `passes: true` |
| Stage split | decode 2-10%, detect 57-67%, embed 30-34% of processing CPU time |
| DirectML probe | CPU 32.5 ms vs best DML device 19.5 ms → below the 2x bar → CPU mode |

On Windows the release build is a GUI-subsystem binary, so it does not hold the
console it was started from: `lap bench` attaches to the parent terminal and
also writes `CONOUT$`, but for scripting prefer `--out report.json`, or wait for
the process (`Start-Process -Wait` / `cmd /c start /wait`).

### Why 16 workers with one thread each

`lap bench --workers N` on 150 samples (same machine, `--accel cpu`) sweeps the
concurrency split, which is where the earlier 2x came from and where the extra
headroom was hiding:

| Workers | Intra-op threads | Pool | Speedup |
|---|---|---|---|
| 2 | 10 | 29.8 ms/img | 0.59x |
| 4 | 5 | 13.6 ms/img | 1.28x |
| 6 | 3 | 8.9 ms/img | 1.93x |
| 8 | 2 | 6.4 ms/img | 2.70x |
| 10 | 2 | 7.1 ms/img | 2.49x |
| 12 | 1 | 5.4 ms/img | 3.28x |
| 16 | 1 | 5.1 ms/img | 3.42x |
| 20 | 1 | 5.5 ms/img | 3.19x |
| 24 | 1 | 5.9 ms/img | 2.95x |
| 32 | 1 | 6.2 ms/img | 2.83x |

Two takeaways shaped the shipped rule: **more workers with one thread each beats
fewer workers with many threads** (ONNX CPU inference on a 640x640 input does not
scale inside a session), and the pool regresses past ~0.8 x cores, which is why
the rule targets `0.8 x cores` capped at 16 and by free RAM.

### What the stage split says about batching and a decode stage

- Decode is 2.4% of processing time (thumbnails are already 512px JPEG), so a
  separate decode stage would buy noise, not speed: the producer/worker split
  with a bounded queue is enough.
- Detection dominates at 67%, but `det_500m.onnx` has a **fixed batch dimension
  of 1** (`[1, 3, -1, -1]`), so it cannot be batched without a new model export.
- Embedding is 30% and its model *is* batch-capable (`[-1, 3, 112, 112]`), but
  it runs at 112x112: batching it inside a worker would at best shave a few
  percent of total time on CPU, while GPU is where batching pays off (and GPU
  does not activate on this machine).

Numbers come from a debug build on a machine that was also running other work;
release builds are faster on both sides and the ratio is what matters.

## Status against the plan

| Plan item | Status |
|---|---|
| P0-1 adaptive thumbnail permits | Done (cores rule + memory cap) |
| P0-2 adaptive frontend scheduler + device profile | Done (`get_device_profile` reports cores, memory, thumbnail budget, face pool, effective EP) |
| P0-3 scaled JPEG decode for the face fallback path | Done |
| P0-4 batched face DB writes | Done (one transaction per 32 images) |
| P1-1 worker pool instead of one locked engine | Done (`0.8 x cores`, 2..16, one intra-op thread each) |
| P1-2 staged pipeline | **Not needed, measured**: decode is 2.4% of processing time, so a third stage would not pay for its complexity; producer/worker split with a bounded queue already overlaps IO and compute |
| P1-3 memory guardrail | Done (below 1 GB free the pool halves; worker count also capped by free RAM and reported in the device profile) |
| P1-4 cancel / resume / progress semantics | Done (cancel checked per image, resume queries unchanged, progress throttled to 50 images or 500 ms with throughput) |
| P2-1 EP loading strategy | Done for DirectML via `ort` providers (no `load-dynamic` split); CUDA/CoreML remain out of scope |
| P2-2 batched inference | **Not applicable for detection**: the bundled detection model has a fixed batch dimension of 1 (`models.batch_inference_available` in the report). Embedding is batch-capable but only 30% of the time at 112x112, so batching it on CPU buys little; the payoff would be on GPU |
| P2-3 VRAM guardrail | **Partially**: no VRAM query; the probe's real-inference timing plus runtime fallback to CPU covers the failure modes we can detect |
| P2-4 settings + visibility | Done (acceleration selector, effective path, throughput line) |
| P3-1 built-in benchmark | Done (`lap bench`, JSON report) |
| P3-2 equivalence gates | Done for embedding/bbox/face count; person-count equivalence follows from identical embeddings and unchanged thresholds |
| P3-3 platform smoke | **Windows only** so far; macOS/Linux need a run of `lap bench` on those platforms (CI builds them but does not benchmark) |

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
   - benchmark: `cargo run -- bench --dir <photos> --n 300 --out report.json`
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

- **Detection equivalence**: on 300 real samples the pool returns the same 194
  faces as the serial baseline, every pair matched with bbox IoU 1.0 and
  embedding cosine 1.0. Clustering consumes the same data with unchanged
  thresholds.
- **Resume safety (M2)**: cancellation stops the producer, workers skip
  remaining tasks, and results already computed are flushed — an interrupted
  indexing run never repeats or loses work.
- **Worker isolation (M2)**: a worker panic is caught and reported; the file
  stays unprocessed for the next run instead of poisoning the pool.
- **Bounded memory (M2 hardening)**: the queue holds at most 64 thumbnails; a
  300-sample run peaked at 944 MB RSS including the ONNX runtime.
- **Full test suite**: `cargo test -- --test-threads=1` yields 442 passed, 1
  failed, 9 ignored. The single failure is a pre-existing Windows
  filesystem-semantics test (`t_storage::migration_tests::copy_failure_...`)
  unrelated to these changes. Running the suite in parallel produces extra
  failures caused by tests that mutate process-global database state; that is an
  upstream test-isolation issue, not a regression.
- **Queue semantics are unit-tested** (`t_face::queue_tests`): a producer blocked
  on a full queue gives up when the last worker exits, and closing the queue
  wakes the producer and ends the workers.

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
