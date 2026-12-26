#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Aether v3.0 — Antigravity-Powered 120fps Liquid Glass Multi-Cursor Engine for Windows 11.
//!
//! Single standalone native Rust binary (`Aether.exe`) supporting:
//! - Default (no args / double-click / `--daemon`): Single-instance 120fps Obsidian Liquid Glass
//!   right-side cursor dock + click-through multi-cursor overlay + `<1ms` `Esc × 2` kill hook +
//!   loopback HTTP/1.1 IPC & Streamable HTTP MCP server (`http://127.0.0.1:47821`).
//! - `--mcp`: 100% spec-compliant Stdio JSON-RPC 2.0 MCP server for Antigravity IDE (auto-wakes
//!   the GUI daemon silently if not already running).
//! - `--connect-antigravity` (alias `--install-skill`): 1-click Antigravity `mcp_config.json`
//!   registration + embedded `aether-desktop/SKILL.md` installation.
//! - `--install-fl-bridge`: 1-click embedded FL Studio MIDI bridge + Piano Roll script installer.
//! - `--version`: Prints `Aether 3.0.0`.

pub mod fl_studio;
pub mod installer;
pub mod ipc;
pub mod mcp;
pub mod memory;
pub mod physics;
pub mod platform;
pub mod protocol;

// Compatibility module aliases matching `docs/V3_RUST_ARCHITECTURE.md`
pub use platform as win_glass;
pub use platform as win_input;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

use crate::fl_studio::FlStudioEngine;
use crate::ipc::AppState;
use crate::memory::SessionMemory;
use crate::physics::PhysicsEngine;
use crate::platform::{DesktopObserver, GlassEngineHandle, KillSwitch, PhysicalInputArbiter};
use crate::protocol::{PaceMode, AETHER_VERSION};

fn init_tracing() {
    // CRITICAL: Always write logs strictly to stderr so `--mcp` stdout JSON-RPC stays 100% pure.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .compact()
        .try_init();
}

fn print_usage() {
    println!(
        "Aether {AETHER_VERSION} — 120fps Liquid Glass Multi-Cursor Engine for Windows 11\n\
         \n\
         USAGE:\n\
         \x20 Aether.exe                         Launch native Liquid Glass Dock & Daemon (single-instance)\n\
         \x20 Aether.exe --mcp                   Run Stdio JSON-RPC 2.0 MCP Server for Antigravity\n\
         \x20 Aether.exe --connect-antigravity   Register Aether MCP + SKILL.md in Antigravity\n\
         \x20 Aether.exe --install-fl-bridge     Install embedded FL Studio Bridge & Piano Roll scripts\n\
         \x20 Aether.exe --version               Print version string\n"
    );
}

fn main() -> ExitCode {
    init_tracing();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(String::as_str);

    match first {
        Some("--version") | Some("-V") => {
            println!("Aether {AETHER_VERSION}");
            ExitCode::SUCCESS
        }
        Some("--help") | Some("-h") => {
            print_usage();
            ExitCode::SUCCESS
        }
        Some("--connect-antigravity") | Some("--install-skill") => {
            match installer::connect_antigravity(None) {
                Ok(report) => {
                    println!("{report}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("Failed to connect Antigravity: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("--install-fl-bridge") => match fl_studio::install_fl_scripts(None) {
            Ok(report) => {
                println!("Installed FL Studio Aether Bridge scripts: {report:?}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("Failed to install FL Studio Bridge scripts: {err}");
                ExitCode::FAILURE
            }
        },
        Some("--mcp") => run_mcp_mode(),
        None | Some("--daemon") => run_gui_daemon_mode(),
        Some(other) => {
            eprintln!("Unknown argument: {other}");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

fn build_tokio_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("aether-rt")
        .build()
        .map_err(|e| format!("Failed creating Tokio runtime: {e}"))
}

fn run_mcp_mode() -> ExitCode {
    let rt = match build_tokio_runtime() {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(mcp::run_stdio_server()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("MCP stdio server exited with error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_gui_daemon_mode() -> ExitCode {
    // Enable Per-Monitor-V2 DPI awareness before querying monitor metrics or creating Win32 HWNDs.
    PhysicalInputArbiter::init_dpi_awareness();

    let rt = match build_tokio_runtime() {
        Ok(rt) => rt,
        Err(err) => {
            tracing::error!("{err}");
            return ExitCode::FAILURE;
        }
    };

    // Single-instance check: if an Aether daemon is already listening on 127.0.0.1:47821,
    // toggle its right-side Liquid Glass status popover and exit cleanly!
    let already_running = rt.block_on(async {
        if ipc::ipc_client_health().await.is_ok() {
            let _ = ipc::ipc_client_toggle_popover().await;
            true
        } else {
            false
        }
    });
    if already_running {
        tracing::info!("Aether daemon already running; toggled status popover and exiting.");
        return ExitCode::SUCCESS;
    }

    let kill_switch = KillSwitch::new();
    let arbiter = PhysicalInputArbiter::new(Arc::clone(&kill_switch));
    let observer = DesktopObserver::new();
    let memory = SessionMemory::new();
    let fl = FlStudioEngine::new();

    // Best-effort silent installation of embedded FL Studio scripts if FL Studio exists on disk.
    let _ = fl.ensure_scripts_installed();

    let (screen_w, screen_h, _dpi) = arbiter.screen_metrics();
    let physics = PhysicsEngine::shared(screen_w, screen_h, PaceMode::Fast);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Spawn the native Win32 120fps Liquid Glass Right-Side Cursor Dock + Click-Through Overlay + System Tray.
    let quit_tx = shutdown_tx.clone();
    let on_quit: Arc<dyn Fn() + Send + Sync + 'static> = Arc::new(move || {
        let _ = quit_tx.send(true);
    });
    let glass = GlassEngineHandle::spawn(Arc::clone(&physics), Arc::clone(&kill_switch), on_quit);

    // Register <1ms Esc × 2 kill callback: release physical modifiers, snap cursors back to dock, hide overlay.
    {
        let ks_physics = Arc::clone(&physics);
        let ks_arbiter = arbiter.clone();
        let ks_glass = glass.clone();
        kill_switch.register_on_trip(Box::new(move || {
            ks_arbiter.release_all_modifiers_sync();
            {
                let mut eng = ks_physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.recall_all_to_dock();
            }
            ks_glass.hide_overlay_now();
            ks_glass.wake();
        }));
    }
    kill_switch.start_global_hook();

    let state = Arc::new(AppState {
        started_at: Instant::now(),
        ipc_addr: ipc::ipc_addr(),
        physics,
        memory,
        kill_switch: Arc::clone(&kill_switch),
        arbiter,
        observer,
        glass: glass.clone(),
        fl,
        shutdown_tx: shutdown_tx.clone(),
    });

    // Listen for Ctrl+C / SIGINT for clean CLI/dev shutdown alongside tray/popover `Quit Aether`.
    let sig_tx = shutdown_tx.clone();
    rt.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = sig_tx.send(true);
        }
    });

    let server_res = rt.block_on(ipc::run_http_server(Arc::clone(&state), shutdown_rx));

    // Clean teardown: unhook WH_KEYBOARD_LL / WH_MOUSE_LL and destroy overlay/dock/tray HWNDs.
    kill_switch.shutdown();
    glass.shutdown();

    match server_res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("Aether daemon exited with error: {err}");
            ExitCode::FAILURE
        }
    }
}
