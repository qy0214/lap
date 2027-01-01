//! Core library for the Lap desktop application.
//!
//! `src/main.rs` is a thin launcher; keeping the implementation in a library
//! target lets fuzz targets (and other harnesses) link against the same crate.

// Audit follow-up (M4): keep the clippy signal useful. These two lints fire on
// style choices this codebase makes deliberately -- collapsed `if let` chains and
// wide internal helper signatures -- and together they were 371 of the 647
// warnings, drowning the ones that indicate real problems. Everything else stays
// enabled.
#![allow(clippy::collapsible_if)]
#![allow(clippy::too_many_arguments)]

use tauri::Manager;
use tauri_plugin_aptabase::EventTracker;

mod metadata;
mod t_ai;
mod t_ai_batch;
mod t_embed_queue;
mod t_thumb_queue;
mod t_background_pacer;
mod t_progress_coalescer;
mod t_perf;
mod t_window_gate;
mod t_log;
mod t_scan_timing;
mod t_scan_resume;
mod t_xmp_queue;
mod t_ai_png;
mod t_batch_rename;
mod t_cluster;
mod t_cluster_bench;
mod t_cluster_sim;
mod t_cmds;
mod t_common;
mod t_config;
mod t_dedup;
mod t_drag;
mod t_embedded_jpeg;
mod t_ep;
mod t_gpu_pack;
mod t_model_pack;
mod t_thumb_store;
mod t_ort;
mod t_face;
mod t_heif;
mod t_http;
mod t_affinity;
mod t_image;
mod t_dng_preview;
mod t_af_area;
mod t_jpeg;
mod t_jxl;
mod t_lens;
mod t_libraw;
mod t_raw_display;
mod t_menu;
mod t_migration;
mod t_montage;
mod t_tags;
mod t_motion_photo;
mod t_pasteboard;
mod t_protocol;
mod t_query_timing;
mod t_scenario;
mod t_scene_pack;
mod t_similar;
mod t_sqlite;
mod t_sqlite_paging;
mod t_sqlite_query;
mod t_storage;
mod t_cache_storage;
mod t_startup;
mod t_utils;
mod t_video;

/// Attach to the launching terminal so `lap bench` output is visible even
/// though release builds use the Windows GUI subsystem.
#[cfg(windows)]
fn attach_bench_console() {
    unsafe extern "system" {
        fn AttachConsole(dwProcessId: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    // SAFETY: passing the documented pseudo-id, return value ignored.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
fn attach_bench_console() {}

/// Print a benchmark line to the terminal. On Windows the standard handles of a
/// GUI-subsystem process are not connected to the console, so the text is also
/// written to `CONOUT$` directly.
fn bench_println(text: &str) {
    println!("{text}");
    #[cfg(windows)]
    {
        use std::io::Write;
        if let Ok(mut console) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
            let _ = writeln!(console, "{text}");
        }
    }
}

fn bench_eprintln(text: &str) {
    eprintln!("{text}");
    #[cfg(windows)]
    {
        use std::io::Write;
        if let Ok(mut console) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
            let _ = writeln!(console, "{text}");
        }
    }
}

/// Hidden `ep-probe` sub-command: try one execution provider in a throwaway
/// process. Prints a JSON line and exits 0 only when a real inference ran.
fn run_ep_probe_if_requested() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(std::string::String::as_str) != Some("ep-probe") {
        return None;
    }
    let mut ep_name = "cpu".to_string();
    let mut device: i32 = 0;
    let mut index = 2;
    while index < args.len() {
        match args[index].as_str() {
            "--ep" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    ep_name = value.clone();
                }
            }
            "--device" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    device = value.parse().unwrap_or(0);
                }
            }
            _ => {}
        }
        index += 1;
    }
    let ep = t_ep::EpKind::parse(&ep_name).unwrap_or(t_ep::EpKind::Cpu);
    let model_dir = t_face::bench::resolve_model_dir(None);
    let result = match &model_dir {
        Ok(dir) => t_face::probe_provider(ep, device, dir),
        Err(error) => Err(error.clone()),
    };
    match result {
        Ok(latency_ms) => {
            println!(
                "{{\"ok\":true,\"ep\":\"{}\",\"device\":{},\"latency_ms\":{:.2}}}",
                ep.as_str(),
                device,
                latency_ms
            );
            Some(0)
        }
        Err(reason) => {
            println!(
                "{{\"ok\":false,\"ep\":\"{}\",\"device\":{},\"reason\":{}}}",
                ep.as_str(),
                device,
                serde_json::Value::String(reason)
            );
            Some(3)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MaintenanceLogLevel {
    Info,
    Warn,
}

type MaintenanceLogEntry = (MaintenanceLogLevel, String);

/// Runs the startup catalog maintenance sequence. Kept free of Tauri state so
/// the ordering rules (cache-root gate, migration failure early return) can be
/// unit tested. Catalog compaction (`VACUUM`) is deliberately NOT part of
/// startup: it rewrites the whole multi-GB file while holding the exclusive
/// library lock and froze the UI for the duration; it now lives behind the
/// manual "Optimize catalog" action in Settings.
fn run_catalog_maintenance<M, L>(
    cache_root: Result<(), String>,
    migrate_thumbs: M,
    migrate_legacy: L,
    log: &mut dyn FnMut(MaintenanceLogLevel, String),
) where
    M: FnOnce() -> Result<Vec<MaintenanceLogEntry>, String>,
    L: FnOnce() -> Result<Vec<MaintenanceLogEntry>, String>,
{
    match cache_root {
        Ok(()) => {
            match migrate_thumbs() {
                Ok(entries) => {
                    for (level, message) in entries {
                        log(level, message);
                    }
                }
                Err(error) => {
                    log(
                        MaintenanceLogLevel::Warn,
                        format!("Thumbnail store migration failed: {error}"),
                    );
                    return;
                }
            }
            match migrate_legacy() {
                Ok(entries) => {
                    for (level, message) in entries {
                        log(level, message);
                    }
                }
                Err(error) => {
                    log(
                        MaintenanceLogLevel::Warn,
                        format!("Legacy thumbnail migration skipped: {error}"),
                    );
                }
            }
        }
        Err(error) => {
            log(
                MaintenanceLogLevel::Warn,
                format!("Skipping thumbnail migration: {error}"),
            );
        }
    }
}

/// Starts the Tauri application.
#[tokio::main]
pub async fn run() {
    // If the optional CUDA accelerator pack is installed, make its DLLs
    // discoverable before any inference session exists (CUDA provider + cuDNN).
    t_gpu_pack::prepare_dll_search_path();

    // Provider probe child process (see t_ep::probe_in_child).
    if let Some(code) = run_ep_probe_if_requested() {
        std::process::exit(code);
    }

    // Compute backend status (preference, effective provider, probes):
    //   lap ep-status [--force]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(std::string::String::as_str) == Some("ep-status") {
            attach_bench_console();
            let mut force = false;
            let mut index = 2;
            while index < args.len() {
                match args[index].as_str() {
                    "--force" => force = true,
                    other => {
                        bench_eprintln(&format!(
                            "unknown argument {other}\nUsage: lap ep-status [--force]"
                        ));
                        std::process::exit(2);
                    }
                }
                index += 1;
            }
            let status = t_ep::status_json(force);
            bench_println(&serde_json::to_string_pretty(&status).unwrap_or_default());
            std::process::exit(0);
        }
    }

    // Migration upgrade verification on a COPY of a catalog (never the real one):
    //   lap migrate-check --db <copy.db>
    {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some("migrate-check") {
            attach_bench_console();
            let mut db: Option<std::path::PathBuf> = None;
            let mut index = 2;
            while index < args.len() {
                match args[index].as_str() {
                    "--db" => {
                        index += 1;
                        db = args.get(index).map(std::path::PathBuf::from);
                    }
                    other => {
                        bench_eprintln(&format!(
                            "unknown argument {other}\nUsage: lap migrate-check --db <copy.db>"
                        ));
                        std::process::exit(2);
                    }
                }
                index += 1;
            }
            let Some(db) = db else {
                bench_eprintln("Usage: lap migrate-check --db <copy.db>");
                std::process::exit(2);
            };
            // Safety: this command is meant to run on a COPY of a catalog.
            // Opening a missing path would silently create a fresh database.
            if !db.is_file() {
                bench_eprintln(&format!(
                    "migrate-check refuses to touch {}: not an existing file (make a copy first)",
                    db.display()
                ));
                std::process::exit(2);
            }
            let exit_code = match rusqlite::Connection::open(&db)
                .map_err(|e| format!("open {}: {e}", db.display()))
                .and_then(|conn| {
                    let before: i64 = conn
                        .query_row("PRAGMA user_version", [], |row| row.get(0))
                        .map_err(|e| e.to_string())?;
                    t_migration::check_and_migrate(&conn)?;
                    let after: i64 = conn
                        .query_row("PRAGMA user_version", [], |row| row.get(0))
                        .map_err(|e| e.to_string())?;
                    // Re-running must be a no-op (idempotent).
                    t_migration::check_and_migrate(&conn)?;
                    let persons: i64 = conn
                        .query_row("SELECT COUNT(*) FROM persons", [], |row| row.get(0))
                        .unwrap_or(0);
                    let snapshots: i64 = conn
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='cluster_snapshots')",
                            [],
                            |row| row.get(0),
                        )
                        .unwrap_or(0);
                    Ok(serde_json::json!({
                        "before_version": before,
                        "after_version": after,
                        "idempotent": true,
                        "persons_preserved": persons,
                        "cluster_snapshots_present": snapshots == 1,
                    }))
                }) {
                Ok(report) => {
                    bench_println(&serde_json::to_string_pretty(&report).unwrap_or_default());
                    0
                }
                Err(error) => {
                    bench_eprintln(&format!("migrate-check failed: {error}"));
                    1
                }
            };
            std::process::exit(exit_code);
        }
    }

    // Catalog maintenance: report or drop rows whose file is gone.
    //   lap prune-missing --album 1 [--apply]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(std::string::String::as_str) == Some("prune-missing") {
            attach_bench_console();
            let mut album_id: i64 = 1;
            let mut apply = false;
            let mut index = 2;
            while index < args.len() {
                match args[index].as_str() {
                    "--album" => {
                        index += 1;
                        album_id = args
                            .get(index)
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(1);
                    }
                    "--apply" => apply = true,
                    other => {
                        bench_eprintln(&format!(
                            "unknown argument {other}\nUsage: lap prune-missing --album <id> [--apply]"
                        ));
                        std::process::exit(2);
                    }
                }
                index += 1;
            }
            match t_sqlite::AFile::prune_missing_files(album_id, !apply) {
                Ok(report) => {
                    bench_println(&serde_json::to_string_pretty(&report).unwrap_or_default());
                    std::process::exit(0);
                }
                Err(error) => {
                    bench_eprintln(&format!("prune failed: {error}"));
                    std::process::exit(1);
                }
            }
        }
    }

    // Labelled face-embedding dataset builder (scale capable, no O(n^2) metrics):
    //   lap face-dump --dir <root> --out <dataset.bin> [--folders 200] [--per-folder 40]
    if let Some(parsed) = t_face::dump::parse_cli(&std::env::args().collect::<Vec<_>>()) {
        attach_bench_console();
        let exit_code = match parsed {
            Ok((options, meta_out)) => match t_face::dump::run(&options) {
                Ok(report) => {
                    let json = serde_json::to_string_pretty(&report).unwrap_or_default();
                    bench_println(&json);
                    if let Some(path) = meta_out {
                        if let Err(e) = std::fs::write(&path, format!("{json}\n")) {
                            bench_eprintln(&format!("Failed to write {}: {e}", path.display()));
                            std::process::exit(1);
                        }
                    }
                    0
                }
                Err(e) => {
                    bench_eprintln(&format!("Dataset build failed: {e}"));
                    1
                }
            },
            Err(e) => {
                bench_eprintln(&format!("Invalid arguments: {e}"));
                1
            }
        };
        std::process::exit(exit_code);
    }

    // GPU versus CPU similarity backend comparison on a real dataset:
    //   lap sim-bench --dataset <dataset.bin> [--ep auto|cuda|cpu] [--k 64]
    if let Some(parsed) = t_cluster_bench::parse_cli(&std::env::args().collect::<Vec<_>>()) {
        attach_bench_console();
        let exit_code = match parsed {
            Ok((options, meta_out)) => match t_cluster_bench::run(&options) {
                Ok(report) => {
                    let json = serde_json::to_string_pretty(&report).unwrap_or_default();
                    bench_println(&json);
                    if let Some(path) = meta_out {
                        if let Err(e) = std::fs::write(&path, format!("{json}\n")) {
                            bench_eprintln(&format!("Failed to write {}: {e}", path.display()));
                            std::process::exit(1);
                        }
                    }
                    0
                }
                Err(e) => {
                    bench_eprintln(&format!("Comparison failed: {e}"));
                    1
                }
            },
            Err(e) => {
                bench_eprintln(&format!("Invalid arguments: {e}"));
                2
            }
        };
        std::process::exit(exit_code);
    }

    // Identity-separability evaluation on a library whose folders are used as
    // proxy identities (relative comparison, not an accuracy measurement):
    //   lap face-eval --dir <root> [--folders 40] [--per-folder 5] [--out report.json]
    if let Some(parsed) = t_face::eval::parse_cli(&std::env::args().collect::<Vec<_>>()) {
        attach_bench_console();
        let exit_code = match parsed {
            Ok((options, out)) => match t_face::eval::run(&options) {
                Ok(report) => {
                    let json = serde_json::to_string_pretty(&report).unwrap_or_default();
                    bench_println(&json);
                    match out {
                        Some(path) => match std::fs::write(&path, format!("{json}\n")) {
                            Ok(()) => {
                                bench_eprintln(&format!("Report written to {}", path.display()));
                                0
                            }
                            Err(e) => {
                                bench_eprintln(&format!(
                                    "Failed to write {}: {}",
                                    path.display(),
                                    e
                                ));
                                1
                            }
                        },
                        None => 0,
                    }
                }
                Err(e) => {
                    bench_eprintln(&format!("Evaluation failed: {e}"));
                    1
                }
            },
            Err(message) => {
                bench_eprintln(&message);
                2
            }
        };
        std::process::exit(exit_code);
    }

    // P0-1 evaluation set tooling: lap eval-set export|score|agree ...
    if let Some(parsed) = t_face::eval_set::parse_cli(&std::env::args().collect::<Vec<_>>()) {
        attach_bench_console();
        let exit_code = match parsed {
            Ok(command) => match command.run() {
                Ok(report) => {
                    let json = serde_json::to_string_pretty(&report).unwrap_or_default();
                    bench_println(&json);
                    0
                }
                Err(e) => {
                    bench_eprintln(&format!("eval-set failed: {e}"));
                    1
                }
            },
            Err(message) => {
                bench_eprintln(&message);
                2
            }
        };
        std::process::exit(exit_code);
    }

    // Headless benchmark, before any window/database setup so it can be
    // scripted:  lap bench --dir <photos> [--n 300] [--accel auto|cpu|gpu] [--out report.json]
    if let Some(parsed) = t_face::bench::parse_cli(&std::env::args().collect::<Vec<_>>()) {
        // Release builds use the Windows GUI subsystem (no console), so the
        // report would silently vanish. Attach to the parent terminal and
        // print there as well.
        attach_bench_console();
        let exit_code = match parsed {
            Ok((options, out)) => match t_face::bench::run(&options) {
                Ok(report) => {
                    let json = t_face::bench::to_json(&report);
                    bench_println(&json);
                    match out {
                        Some(path) => match std::fs::write(&path, format!("{json}\n")) {
                            Ok(()) => {
                                bench_eprintln(&format!("Report written to {}", path.display()));
                                0
                            }
                            Err(e) => {
                                bench_eprintln(&format!(
                                    "Failed to write {}: {}",
                                    path.display(),
                                    e
                                ));
                                1
                            }
                        },
                        None => 0,
                    }
                }
                Err(e) => {
                    bench_eprintln(&format!("Benchmark failed: {e}"));
                    1
                }
            },
            Err(message) => {
                bench_eprintln(&message);
                2
            }
        };
        std::process::exit(exit_code);
    }

    let mut context = tauri::generate_context!();
    // Only when LAP_GUI_E2E is set: expose the WebView2 CDP port so the
    // automated desktop click-through can drive the real release binary.
    // Production launches never enable remote debugging.
    #[cfg(target_os = "windows")]
    if std::env::var_os("LAP_GUI_E2E").is_some() {
        if let Some(window) = context.config_mut().app.windows.first_mut() {
            window.additional_browser_args = Some(
                "--remote-debugging-port=9222 --remote-allow-origins=* --disable-gpu"
                    .to_string(),
            );
            // The production window starts hidden until the frontend paints
            // its theme; WebView2 does not spin up the renderer while hidden.
            window.visible = true;
        }
    }
    t_config::set_app_identifier(&context.config().identifier);
    t_log::init();

    let startup = t_startup::StartupState::default();
    let builder = tauri::Builder::default();
    let builder = t_protocol::register_protocols(builder);

    let aptabase_enabled = option_env!("APTABASE_KEY")
        .filter(|k| !k.is_empty())
        .is_some();

    let builder = match option_env!("APTABASE_KEY").filter(|k| !k.is_empty()) {
        Some(key) => builder.plugin(tauri_plugin_aptabase::Builder::new(key).build()),
        None => builder,
    };

    let window_state_flags = tauri_plugin_window_state::StateFlags::all()
        & !tauri_plugin_window_state::StateFlags::VISIBLE;
    // Windows preview fullscreen is temporary and is owned by the frontend.
    // Restoring it here can leave the window in fullscreen state at startup.
    #[cfg(target_os = "windows")]
    let window_state_flags =
        window_state_flags & !tauri_plugin_window_state::StateFlags::FULLSCREEN;

    #[cfg(target_os = "windows")]
    let builder = builder.plugin(
        tauri::plugin::Builder::<_, ()>::new("fullscreen-client-area")
            .on_window_ready(|window| {
                if matches!(window.label(), "main" | "imageviewer") {
                    if let Err(error) = window
                        .hwnd()
                        .map(|hwnd| windows::Win32::Foundation::HWND(hwnd.0))
                        .map_err(std::io::Error::other)
                        .and_then(windows_fullscreen::install)
                    {
                        crate::t_log::lap_warn!(
                            "Failed to install fullscreen client area handler: {error}"
                        );
                    }
                }
            })
            .build(),
    );

    let run_result = builder
        .plugin(
            tauri_plugin_window_state::Builder::default()
                // Let the frontend show the window after its first themed render.
                .with_state_flags(window_state_flags)
                .build(),
        )
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(startup)
        .manage(t_video::VideoManager::default())
        .manage(t_ai::AiState(std::sync::Mutex::new(t_ai::AiEngine::new())))
        .manage(t_face::FaceState(std::sync::Arc::new(
            std::sync::Mutex::new(t_face::FaceEngine::new()),
        )))
        .manage(t_cmds::IndexCancellation(std::sync::Arc::new(
            std::sync::Mutex::new(std::collections::HashMap::new()),
        )))
        .manage(t_cmds::ImportCancellation(std::sync::Arc::new(std::sync::Mutex::new(
            t_cmds::ImportState::default(),
        ))))
        .manage(t_face::FaceIndexCancellation(std::sync::Arc::new(
            std::sync::Mutex::new(false),
        )))
        .manage(t_face::FaceIndexingStatus(std::sync::Arc::new(
            std::sync::Mutex::new(false),
        )))
        .manage(t_face::FaceIndexProgressState(std::sync::Arc::new(
            std::sync::Mutex::new(t_face::FaceIndexProgress {
                current: 0,
                total: 0,
                faces_found: 0,
                phase: "indexing".to_string(),
            }),
        )))
        .manage(t_dedup::DedupState::default())
        .manage(t_similar::SimilarState::default())
        .setup(|_app| {
            t_window_gate::sync_from_app(_app.handle());
            t_startup::mark(_app.handle(), "setup-started");
            t_video::init_ffmpeg_path(_app.handle());
            t_menu::install_app_menu(_app.handle())?;

            #[cfg(not(target_os = "macos"))]
            if let Some(window) = _app.get_webview_window("main") {
                if let Err(e) = window.set_decorations(false) {
                    crate::t_log::lap_warn!("Failed to disable main window decorations: {e}");
                }
            }

            // tauri.windows.conf.json sets zoomHotkeysEnabled=true so wry sets
            // both IsZoomControlEnabled and IsPinchZoomEnabled to true at WebView
            // creation. That combination is what allows Chromium to synthesize
            // wheel+ctrlKey events for touchpad pinch. Touchscreen pinch is still
            // handled by our pointer-event logic (with `touch-action: none`).

            t_startup::mark(_app.handle(), "database-started");
            // Create the database on startup
            match t_sqlite::create_db() {
                Ok(()) => t_startup::mark(_app.handle(), "database-ready"),
                Err(error) => {
                    t_startup::mark(_app.handle(), "database-failed");
                    crate::t_log::lap_warn!("Failed to initialize database: {error}");
                }
            }

            t_utils::start_wal_maintenance(_app.handle().clone());
            metadata::xmp::writeback::start(_app.handle().clone());

            // Catalog slimming runs in the background so the window opens at once:
            // move any inline thumbnail bytes into the sharded store, then hand the
            // freed pages back to the filesystem. Without this the catalog keeps
            // carrying pixels that no longer belong there.
            std::thread::spawn(|| {
                // Take the exclusive library-writer lock first, so the migration
                // and the VACUUM cannot race with a foreground scan or edit. If
                // something is already writing, back off and try next start.
                let mut guard = None;
                for _ in 0..50 {
                    match t_cmds::FILE_REFRESH_LIBRARY_LOCK.try_write() {
                        Ok(locked) => {
                            guard = Some(locked);
                            break;
                        }
                        Err(std::sync::TryLockError::WouldBlock) => {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                        Err(std::sync::TryLockError::Poisoned(_)) => break,
                    }
                }
                let _exclusive = match guard {
                    Some(guard) => guard,
                    None => {
                        crate::t_log::lap_warn!("Skipping catalog maintenance: library is busy");
                        return;
                    }
                };
                let cache_root = crate::t_cache_storage::root().map(|_| ());
                run_catalog_maintenance(
                    cache_root,
                    || {
                        let report = t_sqlite::AFile::migrate_thumbs_to_store()?;
                        let mut entries = Vec::new();
                        if report.moved > 0 {
                            entries.push((
                                MaintenanceLogLevel::Info,
                                format!(
                                    "Moved {} thumbnails ({:.1} MB) out of the catalog",
                                    report.moved,
                                    report.bytes_moved as f64 / (1024.0 * 1024.0)
                                ),
                            ));
                        }
                        if report.failed > 0 {
                            entries.push((
                                MaintenanceLogLevel::Warn,
                                format!(
                                    "{} thumbnails could not be moved out of the catalog",
                                    report.failed
                                ),
                            ));
                        }
                        Ok(entries)
                    },
                    || {
                        let report = t_sqlite::AFile::migrate_legacy_thumbnail_fragments()?;
                        if report.files_migrated > 0 || report.failed > 0 {
                            Ok(vec![(
                                MaintenanceLogLevel::Info,
                                format!(
                                    "Migrated {} legacy thumbnail fragments ({:.1} MB) into sharded store; {} failed",
                                    report.files_migrated,
                                    report.bytes_migrated as f64 / (1024.0 * 1024.0),
                                    report.failed
                                ),
                            )])
                        } else {
                            Ok(Vec::new())
                        }
                    },
                    &mut |level, message| match level {
                        MaintenanceLogLevel::Info => crate::t_log::lap_info!("{}", message),
                        MaintenanceLogLevel::Warn => crate::t_log::lap_warn!("{}", message),
                    },
                );
            });

            // Cleanup video cache
            t_video::init_video_cache(_app.handle());

            if !t_sqlite::is_database_corrupted() {
                if let Err(e) = t_utils::restore_album_scopes(_app.handle()) {
                    crate::t_log::lap_warn!("Failed to restore asset scopes: {e}");
                }
            }
            if let Err(error) = t_http::init_original_media_server(_app.handle()) {
                crate::t_log::lap_warn!("Failed to initialize original media server: {error}");
            }

            t_startup::mark(_app.handle(), "setup-ready");

            // Open devtools in development mode
            // #[cfg(debug_assertions)] // only include this block in debug builds
            // {
            //     let window = app.get_webview_window("main").unwrap();
            //     window.open_devtools();
            // }

            Ok(())
        })
        .on_window_event(|window, event| {
            t_window_gate::handle_window_event(window, event);
            if window.label() != "main" {
                return;
            }

            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // Prevent the default close so we can decide what to do per platform.
                api.prevent_close();

                // macOS convention: closing the window hides it; the app stays
                // alive and can be reopened via the Dock icon (handled by
                // RunEvent::Reopen). Real quit keeps using the native Quit menu.
                #[cfg(target_os = "macos")]
                {
                    let _ = window.hide();
                }

                #[cfg(not(target_os = "macos"))]
                {
                    let app_handle = window.app_handle();

                    // Close every other window first (image viewer, settings, ...),
                    // then exit the process.
                    let windows = app_handle.webview_windows();
                    for (_, other_window) in windows {
                        if other_window.label() != "main" {
                            if let Err(err) = other_window.close() {
                                crate::t_log::lap_warn!("Failed to close window: {err}");
                            }
                        }
                    }

                    app_handle.exit(0);
                }
            }
        })
        .on_menu_event(|app, event| {
            t_menu::handle_menu_event(app, event);
        })
        .invoke_handler(t_log::trace_invokes(tauri::generate_handler![
            t_log::log_frontend_error,
            t_startup::record_startup_stage,
            t_startup::finish_startup,
            t_startup::get_ai_initialization_status,
            t_perf::get_perf_snapshot,
            t_drag::start_file_drag,
            t_drag::cancel_file_drag,
            // library
            t_cmds::get_app_config,
            t_cmds::get_system_region_locale,
            t_cmds::get_supported_format_extensions,
            t_cmds::get_ffmpeg_backed_image_extensions,
            t_cmds::check_gstreamer_available,
            t_cmds::set_last_selected_item_index,
            t_cmds::get_thumbnail_cache_location,
            t_cmds::get_thumbnail_cache_migration_count,
            t_cmds::change_thumbnail_cache_location,
            t_cmds::cancel_thumbnail_cache_migration,
            t_cmds::get_db_storage_dir,
            t_cmds::is_using_custom_db_storage,
            t_cmds::change_db_storage_dir,
            t_cmds::reset_db_storage_dir,
            t_cmds::add_library,
            t_cmds::edit_library,
            t_cmds::remove_library,
            t_cmds::hide_library,
            t_cmds::reorder_libraries,
            t_cmds::switch_library,
            t_cmds::is_database_corrupted,
            t_cmds::get_library_info,
            t_cmds::get_device_profile,
            t_cmds::get_face_accel_info,
            t_cmds::get_compute_backend_status,
            t_cmds::set_compute_backend,
            t_cmds::get_analytics_enabled,
            t_cmds::set_analytics_enabled,
            t_cmds::reprobe_compute_backend,
            t_cmds::get_face_cluster_threshold,
            t_cmds::gpu_pack_status,
            t_cmds::face_model_pack_status,
            t_cmds::face_model_pack_install,
            t_cmds::face_model_pack_remove,
    t_cmds::get_scene_model,
    t_cmds::set_scene_model,
    t_cmds::scene_pack_status,
    t_cmds::scene_pack_install,
    t_cmds::scene_pack_remove,
            t_cmds::optimize_catalog,
            t_cmds::gpu_pack_plan,
            t_cmds::gpu_pack_install,
            t_cmds::gpu_pack_remove,
            t_cmds::get_thumbnail_cache_size,
            t_cmds::save_library_state,
            t_cmds::get_library_state,
            t_cmds::get_current_library_state,
            // album
            t_cmds::get_all_albums,
            t_cmds::get_all_album_folders,
            t_cmds::generate_directory_thumbnails,
            t_cmds::get_album,
            t_cmds::preview_album_relink,
            t_cmds::cancel_album_relink,
            t_cmds::relink_album,
            t_cmds::check_album_accessibility,
            t_cmds::recount_album,
            t_cmds::get_album_visible_counts,
            t_cmds::get_album_scan_counts,
            t_cmds::add_album,
            t_cmds::edit_album,
            t_cmds::remove_album,
            t_cmds::reorder_albums,
            t_cmds::set_album_cover,
            t_cmds::index_album,
            t_cmds::cancel_indexing,
            t_cmds::get_index_recovery_info,
            t_cmds::get_scan_resume_state,
            // folder
            t_cmds::select_folder,
            t_cmds::fetch_folder,
            t_cmds::count_folder,
            t_cmds::list_album_subfolders,
            t_cmds::create_folder,
            t_cmds::rename_folder,
            t_cmds::move_folder,
            t_cmds::move_folder_outside_library,
            t_cmds::copy_folder,
            t_cmds::delete_folder,
            t_cmds::prepare_folder_delete,
            t_cmds::delete_folder_permanently,
            t_cmds::reveal_path,
            t_cmds::open_external_url,
            t_cmds::set_desktop_wallpaper,
            t_cmds::get_external_app_display_name,
            t_cmds::open_file_with_app,
            t_cmds::open_files_with_app,
            // file query
            t_cmds::get_query_count_and_sum,
            t_cmds::get_query_time_line,
            t_cmds::get_query_overview,
            t_cmds::get_smart_query_overview,
            t_cmds::get_files_size_sum,
            t_cmds::get_thumbnail_avg_colors,
            t_cmds::get_query_files,
            t_cmds::get_grouped_query_rows,
            t_cmds::cancel_query,
            t_cmds::get_group_file_ids,
            t_cmds::get_grouped_file_position,
            t_cmds::get_query_file_ids,
            t_cmds::get_library_visible_counts,
            t_cmds::get_query_file_position,
            // smart album
            t_cmds::get_smart_query_count_and_sum,
            t_cmds::get_smart_query_time_line,
            t_cmds::get_smart_query_files,
            t_cmds::get_smart_grouped_query_rows,
            t_cmds::get_smart_group_file_ids,
            t_cmds::get_smart_query_file_ids,
            t_cmds::get_smart_query_file_position,
            // collection
            t_cmds::list_collections,
            t_cmds::get_collection_counts,
            t_cmds::create_collection,
            t_cmds::rename_collection,
            t_cmds::delete_collection,
            t_cmds::reorder_collections,
            t_cmds::add_files_to_collection,
            t_cmds::remove_files_from_collection,
            t_cmds::get_collection_selection_counts,
            t_cmds::clear_collection,
            t_cmds::get_collection_file_ids,
            t_cmds::get_file_collections,
            t_cmds::get_collection_count_and_sum,
            t_cmds::get_collection_files,
            t_cmds::get_collection_grouped_query_rows,
            t_cmds::get_collection_group_file_ids,
            t_cmds::get_collection_query_file_ids,
            // folder file query
            t_cmds::get_files_by_ids,
            t_cmds::get_folder_files,
            t_cmds::sync_album_folder_mtimes,
            t_cmds::reconcile_raw_jpeg_pairs,
            t_cmds::refresh_album_folders,
            t_cmds::is_directory_accessible,
            t_cmds::get_folder_thumb_count,
            // file operations
            t_cmds::edit_image,
            t_cmds::render_montage,
            t_cmds::copy_edited_image,
            t_cmds::copy_images,
            t_cmds::copy_file_paths,
            t_cmds::rename_file,
            t_cmds::preview_batch_rename,
            t_cmds::batch_rename_files,
            t_cmds::move_file,
            t_cmds::move_file_outside_library,
            t_cmds::copy_file,
            t_cmds::import_file,
            t_cmds::import_files,
            t_cmds::import_and_organize,
            t_cmds::cancel_import_and_organize,
            t_cmds::import_url,
            t_cmds::import_from_drag,
            t_cmds::get_drag_payload,
            t_cmds::import_file_bytes,
            t_cmds::has_importable_clipboard,
            t_cmds::import_clipboard,
            t_cmds::delete_file,
            t_cmds::delete_file_permanently,
            t_cmds::delete_db_file,
            t_cmds::batch_delete_files,
            // file metadata
            t_cmds::preview_geo_location,
            t_cmds::search_geo_locations,
            t_cmds::preview_native_capture,
            t_cmds::edit_capture_metadata,
            t_cmds::edit_file_metadata,
            t_cmds::clean_unused_thumbnail_cache,
            t_cmds::get_file_thumb,
            t_cmds::get_file_thumb_by_id,
            t_cmds::get_file_thumbs,
            t_cmds::get_file_info,
            t_cmds::get_file_metadata_details,
            t_cmds::cancel_file_metadata_requests,
            t_cmds::update_file_info,
            t_cmds::begin_file_transfer_batch,
            t_cmds::end_file_transfer_batch,
            t_cmds::begin_file_refresh_batch,
            t_cmds::end_file_refresh_batch,
            t_cmds::refresh_selected_file_info,
            t_cmds::change_video_thumbnail,
            t_cmds::is_cloud_only_file,
            t_cmds::prepare_motion_photo_video,
            t_cmds::add_file_to_db,
            t_cmds::check_file_exists,
            t_cmds::check_file_accessibility,
            t_cmds::set_file_rotate,
            t_cmds::get_file_has_tags,
            // favorite
            t_cmds::get_favorite_folders,
            t_cmds::get_folder_favorite,
            t_cmds::set_folder_favorite,
            t_cmds::get_folder_search_excluded,
            t_cmds::set_folder_search_excluded,
            t_cmds::set_file_favorite,
            t_cmds::set_file_rating,
            t_cmds::set_file_culling_flag,
            t_cmds::batch_update_file_metadata,
            // xmp
            t_cmds::get_xmp_import_settings,
            t_cmds::set_xmp_import_settings,
            t_cmds::save_xmp_metadata,
            t_cmds::has_xmp_sidecar,
            t_cmds::read_xmp_metadata,
            t_cmds::get_xmp_writeback_status,
            t_cmds::set_xmp_auto_write,
            t_cmds::resolve_xmp_writeback,
            // tag
            t_cmds::get_all_tags,
            t_cmds::get_tag_counts,
            t_cmds::get_tag_name,
            t_cmds::create_tag,
            t_cmds::move_tag,
            t_cmds::get_tag_subtree_info,
            t_cmds::rename_tag,
            t_cmds::delete_tag,
            t_cmds::delete_tags,
            t_cmds::get_tags_for_file,
            t_cmds::add_tag_to_file,
            t_cmds::remove_tag_from_file,
            t_cmds::get_tag_selection_counts,
            t_cmds::apply_tags_to_files,
            // calendar
            t_cmds::get_taken_dates,
            // camera
            t_cmds::get_camera_info,
            t_cmds::get_lens_info,
            // location
            t_cmds::get_location_info,
            t_cmds::get_gps_map_points,
            // settings
            t_cmds::get_package_info,
            t_cmds::get_build_time,
            t_cmds::get_storage_file_info,
            // ai
            t_cmds::check_ai_status,
            t_cmds::get_image_search_model_status,
            t_cmds::set_image_search_model,
            t_cmds::download_multilingual_image_search_model,
            t_cmds::cancel_multilingual_image_search_model_download,
            t_cmds::generate_embedding,
            t_cmds::suggest_tags_for_file,
            t_cmds::prune_missing_files,
            t_cmds::purge_thumbnail_cache,
            t_cmds::search_similar_images,
            // person (face recognition)
            t_cmds::index_faces,
            t_cmds::cancel_face_index,
            t_cmds::reset_faces,
            t_cmds::is_face_indexing,
            t_cmds::get_face_stats,
            t_cmds::get_persons,
            t_cmds::get_persons_page,
            t_cmds::rename_person,
            t_cmds::confirm_person,
            t_cmds::get_scenario_clusters,
            t_cmds::recluster_scenes,
            t_cmds::cancel_scene_index,
            t_cmds::rename_scenario,
            t_cmds::confirm_scenario,
            t_cmds::delete_person,
            t_cmds::merge_persons,
            t_cmds::merge_persons_batch,
            t_cmds::evaluate_clustering_metrics,
            t_cmds::evaluate_face_dataset,
            t_cmds::get_unassigned_faces_page,
            t_cmds::get_unassigned_face_count,
            t_cmds::assign_faces_to_person,
            t_cmds::detach_faces_from_person,
            t_cmds::split_person,
            t_cmds::undo_last_person_merge,
            t_cmds::has_person_merge_undo,
            t_cmds::get_faces_for_file,
            t_af_area::get_af_areas,
            t_cmds::get_person_thumbnail,
            // dedup
            t_cmds::dedup_start_scan,
            t_cmds::dedup_get_scan_status,
            t_cmds::dedup_cancel_scan,
            t_cmds::dedup_list_groups,
            t_cmds::dedup_get_overview,
            t_cmds::dedup_set_keep,
            t_cmds::dedup_get_group_items,
            t_cmds::dedup_delete,
            t_cmds::similar_start_scan,
            t_cmds::similar_get_scan_status,
            t_cmds::similar_cancel_scan,
            t_cmds::similar_get_eligible_count,
            t_cmds::similar_list_groups,
            t_cmds::similar_get_overview,
            t_cmds::similar_get_group,
            t_cmds::similar_set_keep,
            t_cmds::similar_has_scan,
            // video
            t_video::prepare_video,
            t_http::original_media_base_url,
            t_video::cancel_video_prepare,
            t_video::clear_video_cache,
            // backup / restore
            t_cmds::get_db_storage_info,
            t_cmds::backup_databases,
            t_cmds::parse_backup_file,
            t_cmds::restore_databases,
        ]))
        .build(context);

    match run_result {
        Ok(app) => {
            app.run(move |app_handle, event| match event {
                tauri::RunEvent::Ready => {
                    t_log::info("app", "Application ready");
                    // Respect the user's opt-out: the compile-time key only
                    // gates whether the plugin is linked, the runtime setting
                    // gates whether the one anonymous event is sent.
                    if aptabase_enabled && t_config::get_analytics_enabled() {
                        let _ = app_handle.track_event("app_started", None);
                    }
                }
                tauri::RunEvent::Exit => {
                    t_log::info("app", "Application exiting");
                    metadata::xmp::writeback::shutdown();
                    t_utils::clear_active_index_markers_on_exit();
                    // Fold WAL files back into the catalog / thumbnail shards and
                    // clear the dirty-shutdown marker so the next start skips the
                    // full quick_check.
                    t_utils::stop_wal_maintenance();
                    t_sqlite::checkpoint_current_on_exit();
                    t_thumb_store::checkpoint_all_shards();
                    t_log::flush_pending();
                }

                // macOS: clicking the Dock icon of a running app reopens it.
                // When the main window is hidden (closed-to-hide), show it again.
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Reopen { .. } => {
                    if let Some(window) = app_handle.get_webview_window("main") {
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                }
                _ => {}
            });
        }
        Err(err) => {
            t_log::error("app", &format!("Error while running application: {err}"));
            t_log::flush_pending();
        }
    }
}

#[cfg(target_os = "windows")]
mod windows_fullscreen {
    use windows::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::{GetWindowLongW, GWL_STYLE, WM_NCCALCSIZE, WS_CAPTION},
        },
    };

    pub(super) fn install(hwnd: HWND) -> std::io::Result<()> {
        if unsafe { SetWindowSubclass(hwnd, Some(fullscreen_client_area), 1, 0) }.as_bool() {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    unsafe extern "system" fn fullscreen_client_area(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        if message == WM_NCCALCSIZE && wparam.0 != 0 {
            let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
            // Tao keeps WS_CAPTION for normal undecorated windows and removes it
            // for fullscreen. Skip Tao's maximized work-area clipping in that mode.
            if style & WS_CAPTION.0 == 0 {
                return LRESULT(0);
            }
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }
}

/// Entry points used by the cargo-fuzz targets in `fuzz/`.
///
/// The implementation modules stay private; these wrappers only exercise the
/// native decoders and never panic on malformed input.
pub mod fuzz {
    pub fn heif(path: &str) {
        let _ = crate::t_heif::get_heif_dimensions(path);
        let _ = crate::t_heif::get_heif_thumbnail(path, 1, 512);
    }

    pub fn libraw(path: &str) {
        let _ = crate::t_libraw::get_raw_dimensions(path);
        let _ = crate::t_libraw::get_raw_meta(path);
    }

    pub fn jpeg(path: &str) {
        let _ = crate::t_jpeg::decode_rgb8_scaled(path, 64, 64);
    }
}

#[cfg(test)]
mod maintenance_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn unavailable_cache_root_skips_both_migrations() {
        let thumbs_calls = Cell::new(0usize);
        let legacy_calls = Cell::new(0usize);
        let mut logs: Vec<MaintenanceLogEntry> = Vec::new();

        run_catalog_maintenance(
            Err("cache root unavailable".to_string()),
            || {
                thumbs_calls.set(thumbs_calls.get() + 1);
                Ok(Vec::new())
            },
            || {
                legacy_calls.set(legacy_calls.get() + 1);
                Ok(Vec::new())
            },
            &mut |level, message| logs.push((level, message)),
        );

        assert_eq!(thumbs_calls.get(), 0);
        assert_eq!(legacy_calls.get(), 0);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].0, MaintenanceLogLevel::Warn);
        assert!(logs[0].1.contains("Skipping thumbnail migration"));
    }

    #[test]
    fn startup_maintenance_never_runs_vacuum_and_stops_after_migration_failure() {
        let legacy_calls = Cell::new(0usize);
        let mut logs: Vec<MaintenanceLogEntry> = Vec::new();
        run_catalog_maintenance(
            Ok(()),
            || Ok(vec![(MaintenanceLogLevel::Info, "moved".to_string())]),
            || {
                legacy_calls.set(legacy_calls.get() + 1);
                Ok(Vec::new())
            },
            &mut |level, message| logs.push((level, message)),
        );
        assert_eq!(legacy_calls.get(), 1);
        assert_eq!(logs[0], (MaintenanceLogLevel::Info, "moved".to_string()));
        assert!(logs
            .iter()
            .all(|(_, message)| !message.contains("VACUUM") && !message.contains("free pages")));

        let legacy_calls = Cell::new(0usize);
        let mut error_logs: Vec<MaintenanceLogEntry> = Vec::new();
        run_catalog_maintenance(
            Ok(()),
            || Err("migration failed".to_string()),
            || {
                legacy_calls.set(legacy_calls.get() + 1);
                Ok(Vec::new())
            },
            &mut |level, message| error_logs.push((level, message)),
        );
        assert_eq!(legacy_calls.get(), 0);
        assert_eq!(error_logs.len(), 1);
        assert_eq!(error_logs[0].0, MaintenanceLogLevel::Warn);
        assert!(error_logs[0].1.contains("Thumbnail store migration failed"));
    }
}
