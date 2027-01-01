#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Aether v6.0 — Skydive Real-Time Live Video + Voice Computer-Use Engine for Windows 11.
//!
//! Single standalone native Rust binary (`Aether.exe`) supporting:
//! - Default (no args / double-click / `--daemon`): Single-instance Liquid Glass right-side capsule +
//!   Main Menu (Start Live Stream, Connect Antigravity, More, Skydive Live, Quit) +
//!   continuous live desktop video feed + live 16 kHz voice stream (Gemini Live 1 Free Tier / OpenAI Realtime) +
//!   physical mouse priority yield + sensitive-action review gate + `<1ms` `Esc × 2` kill hook +
//!   loopback HTTP/1.1 IPC & Streamable HTTP MCP server (`http://127.0.0.1:47821`).
//! - `--live`: Launch the GUI daemon and immediately start the continuous Skydive Live Stream.
//! - `--mcp`: Spec-compliant Stdio JSON-RPC 2.0 MCP server fallback for Antigravity IDE.
//! - `--connect-antigravity` (alias `--install-skill`): 1-click Antigravity `mcp_config.json`
//!   registration + embedded `aether-desktop/SKILL.md` installation.
//! - `--version`: Prints `Aether 6.0.0`.

pub mod config;
pub mod installer;
pub mod instant;
pub mod ipc;
pub mod live;
pub mod mcp;
pub mod memory;
pub mod physics;
pub mod platform;
pub mod protocol;
pub mod safety;
pub mod voice;

// Compatibility module aliases matching architecture docs
pub use platform as win_glass;
pub use platform as win_input;

use std::collections::VecDeque;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

use crate::config::ConfigStore;
use crate::ipc::AppState;
use crate::live::LiveStreamEngine;
use crate::memory::SessionMemory;
use crate::physics::PhysicsEngine;
use crate::platform::{
    DesktopObserver, GlassEngineHandle, KillSwitch, PhysicalInputArbiter, UiCommand,
};
use crate::protocol::{IpcCommand, LiveProvider, PromptSubmitRequest, AETHER_VERSION};
use crate::voice::VoiceEngine;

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
        "Aether {AETHER_VERSION} — Skydive Real-Time Live Video + Voice Engine for Windows 11\n\
         \n\
         USAGE:\n\
         \x20 Aether.exe                         Launch Liquid Glass Dock & Live Daemon (single-instance)\n\
         \x20 Aether.exe --live                  Launch Daemon and immediately start Skydive Live Stream\n\
         \x20 Aether.exe --mcp                   Run Stdio JSON-RPC 2.0 MCP Server fallback for Antigravity\n\
         \x20 Aether.exe --connect-antigravity   Register Aether MCP + SKILL.md in Antigravity\n\
         \x20 Aether.exe --version               Print version string\n"
    );
}

#[cfg(windows)]
struct SingleInstanceMutex {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstanceMutex {
    fn acquire(name: &str) -> Result<Option<Self>, String> {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;

        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(wide.as_ptr()))
                .map_err(|e| format!("CreateMutexW failed: {e}"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
                return Ok(None);
            }
            Ok(Some(Self { handle }))
        }
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceMutex {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_invalid() {
                let _ = windows::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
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
        Some("--mcp") => run_mcp_mode(),
        Some("--live") => run_gui_daemon_mode(true),
        None | Some("--daemon") => run_gui_daemon_mode(false),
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

fn run_gui_daemon_mode(auto_start_live: bool) -> ExitCode {
    // Enable Per-Monitor-V2 DPI awareness before querying monitor metrics or creating Win32 HWNDs.
    PhysicalInputArbiter::init_dpi_awareness();

    #[cfg(windows)]
    let _instance_guard = match SingleInstanceMutex::acquire("Local\\AetherDesktopGuiMutex_v6") {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            if let Ok(rt) = build_tokio_runtime() {
                let _ = rt.block_on(ipc::ipc_client_toggle_popover());
            }
            tracing::info!("Aether already running; toggled Main Menu and exiting.");
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            tracing::warn!("Single-instance mutex check skipped: {err}");
            return ExitCode::FAILURE;
        }
    };

    // Ensure Aether never auto-starts on Windows boot and heal moved exe paths if already connected.
    let _ = installer::ensure_no_windows_autostart();
    let _ = installer::auto_heal_antigravity_if_registered();

    let rt = match build_tokio_runtime() {
        Ok(rt) => rt,
        Err(err) => {
            tracing::error!("{err}");
            return ExitCode::FAILURE;
        }
    };

    // Secondary loopback IPC single-instance check (cross-platform + handles legacy instance).
    let already_running = rt.block_on(async {
        if ipc::ipc_client_health().await.is_ok() {
            let _ = ipc::ipc_client_toggle_popover().await;
            true
        } else {
            false
        }
    });
    if already_running {
        tracing::info!("Aether daemon already running; toggled Main Menu and exiting.");
        return ExitCode::SUCCESS;
    }

    let config = ConfigStore::load_or_default();
    let kill_switch = KillSwitch::new();
    let arbiter = PhysicalInputArbiter::new(Arc::clone(&kill_switch));
    let observer = DesktopObserver::new();
    let memory = SessionMemory::new();

    let (screen_w, screen_h, _dpi) = arbiter.screen_metrics();
    let physics = PhysicsEngine::shared_with_mode(screen_w, screen_h, config.mode());
    {
        let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
        eng.set_pace(config.pace());
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Spawn the native Win32 Liquid Glass Dock + Main Menu + More Drawer + Voice Pill + Overlay + Tray.
    let quit_tx = shutdown_tx.clone();
    let on_quit: Arc<dyn Fn() + Send + Sync + 'static> = Arc::new(move || {
        let _ = quit_tx.send(true);
    });
    let glass = GlassEngineHandle::spawn(Arc::clone(&physics), Arc::clone(&kill_switch), on_quit);
    glass.attach_config(config.clone());
    glass.set_mode_visual(config.mode());
    glass.set_pace_visual(config.pace());

    // Open Main Menu on launch when neither Gemini/OpenAI Live key nor Antigravity is configured yet.
    let init_connected = installer::is_antigravity_connected();
    glass.set_antigravity_connected(init_connected);
    if !init_connected
        && config.resolved_gemini_api_key().is_none()
        && config.resolved_openai_api_key().is_none()
    {
        glass.show_popover_initial();
    }

    // Late-bound Arc<AppState> slot so VoiceEngine & UI callbacks dispatch straight into `ipc::dispatch_ipc_command`.
    let state_slot: Arc<Mutex<Option<Arc<AppState>>>> = Arc::new(Mutex::new(None));

    let voice_rt = rt.handle().clone();
    let voice_state_slot = Arc::clone(&state_slot);
    let voice_glass = glass.clone();
    let on_voice_transcript: Arc<dyn Fn(PromptSubmitRequest) + Send + Sync + 'static> =
        Arc::new(move |req| {
            let st_opt = voice_state_slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(st) = st_opt {
                voice_glass.set_voice_state(st.voice.state());
                voice_rt.spawn(async move {
                    let _ = ipc::dispatch_ipc_command(&st, IpcCommand::SubmitPrompt(req)).await;
                });
            }
        });
    let voice = VoiceEngine::new(config.clone(), Arc::clone(&physics), on_voice_transcript);
    {
        let cb_glass = glass.clone();
        voice.set_state_callback(Arc::new(move |st| {
            cb_glass.set_voice_state(st);
            cb_glass.wake();
        }));
    }

    // Instantiate the v6.0 Continuous Skydive Live Stream Engine (Gemini Live 1 Free Tier / OpenAI Realtime).
    let live = LiveStreamEngine::new(
        config.clone(),
        Arc::clone(&physics),
        arbiter.clone(),
        observer.clone(),
        memory.clone(),
        Arc::clone(&kill_switch),
        glass.clone(),
    );

    let state = Arc::new(AppState {
        started_at: Instant::now(),
        ipc_addr: ipc::ipc_addr(),
        config: config.clone(),
        voice: voice.clone(),
        live: live.clone(),
        pending_prompts: Arc::new(Mutex::new(VecDeque::new())),
        cached_uia: Arc::new(Mutex::new(Vec::new())),
        cached_uia_meta: Arc::new(Mutex::new(None)),
        shimmer_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        physics: Arc::clone(&physics),
        memory,
        kill_switch: Arc::clone(&kill_switch),
        arbiter: arbiter.clone(),
        observer,
        glass: glass.clone(),
        shutdown_tx: shutdown_tx.clone(),
    });
    {
        let mut slot = state_slot.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(Arc::clone(&state));
    }

    // Wire all UI commands asynchronously so the Win32 UI thread NEVER blocks on disk/network I/O.
    {
        let ui_rt = rt.handle().clone();
        let ui_state = Arc::clone(&state);
        glass.register_on_ui_command(Arc::new(move |cmd: UiCommand| {
            let st = Arc::clone(&ui_state);
            match cmd {
                UiCommand::SetMode(mode) => {
                    ui_rt.spawn(async move {
                        let _ = ipc::dispatch_ipc_command(&st, IpcCommand::SetMode { mode }).await;
                    });
                }
                UiCommand::SetPace(pace) => {
                    ui_rt.spawn(async move {
                        let _ = ipc::dispatch_ipc_command(&st, IpcCommand::SetPace { pace }).await;
                    });
                }
                UiCommand::SubmitPrompt(req) => {
                    ui_rt.spawn(async move {
                        let _ =
                            ipc::dispatch_ipc_command(&st, IpcCommand::SubmitPrompt(req)).await;
                    });
                }
                UiCommand::ToggleVoiceCall => {
                    ui_rt.spawn(async move {
                        let _ = ipc::dispatch_ipc_command(&st, IpcCommand::ToggleVoiceCall).await;
                    });
                }
                UiCommand::SetVoiceCall(active) => {
                    ui_rt.spawn(async move {
                        let _ =
                            ipc::dispatch_ipc_command(&st, IpcCommand::SetVoiceCall { active })
                                .await;
                    });
                }
                UiCommand::ToggleVoiceMute => {
                    ui_rt.spawn(async move {
                        let _ = ipc::dispatch_ipc_command(&st, IpcCommand::ToggleVoiceMute).await;
                    });
                }
                UiCommand::ToggleDrawer => {
                    ui_rt.spawn(async move {
                        let _ = ipc::dispatch_ipc_command(&st, IpcCommand::ToggleDrawer).await;
                    });
                }
                UiCommand::AddCustomTask(task) => {
                    ui_rt.spawn(async move {
                        let _ =
                            ipc::dispatch_ipc_command(&st, IpcCommand::AddCustomTask(task)).await;
                    });
                }
                UiCommand::RemoveCustomTask { id } => {
                    ui_rt.spawn(async move {
                        let _ =
                            ipc::dispatch_ipc_command(&st, IpcCommand::RemoveCustomTask { id })
                                .await;
                    });
                }
                UiCommand::SetVoicePillPos(x, y) => {
                    let cfg = st.config.clone();
                    ui_rt.spawn_blocking(move || {
                        if let Err(err) = cfg.set_voice_pill_pos(Some((x, y))) {
                            tracing::warn!("Failed persisting voice pill position: {err}");
                        }
                    });
                }
                UiCommand::ToggleVoice => {
                    ui_rt.spawn(async move {
                        let _ = ipc::dispatch_ipc_command(&st, IpcCommand::ToggleVoice).await;
                    });
                }
                UiCommand::EmergencyStop => {
                    st.emergency_stop("ui_stop");
                }
                UiCommand::ConnectAntigravity => {
                    let g = st.glass.clone();
                    ui_rt.spawn_blocking(move || match installer::connect_antigravity(None) {
                        Ok(_) => {
                            g.set_antigravity_connected(true);
                            g.set_status_toast("Antigravity Ready", 3000);
                        }
                        Err(err) => {
                            tracing::warn!("Connect Antigravity failed: {err}");
                            g.set_status_toast("Connect Failed", 3000);
                        }
                    });
                }
                UiCommand::CycleLiveProvider => {
                    let cfg = st.config.clone();
                    let g = st.glass.clone();
                    ui_rt.spawn_blocking(move || {
                        let next = match cfg.live_provider() {
                            LiveProvider::GeminiLive => LiveProvider::OpenAiRealtime,
                            LiveProvider::OpenAiRealtime => LiveProvider::AntigravityMcp,
                            LiveProvider::AntigravityMcp => LiveProvider::GeminiLive,
                        };
                        match cfg.set_live_provider(next) {
                            Ok(_) => g.set_status_toast(next.display_name(), 3000),
                            Err(err) => {
                                tracing::warn!("Failed switching live provider: {err}");
                                g.set_status_toast("Switch Failed", 2500);
                            }
                        }
                    });
                }
                UiCommand::CreateDesktopShortcut => {
                    let g = st.glass.clone();
                    ui_rt.spawn_blocking(move || match installer::create_desktop_shortcut() {
                        Ok(_) => g.set_status_toast("Shortcut Created", 3000),
                        Err(err) => {
                            tracing::warn!("Create desktop shortcut failed: {err}");
                            g.set_status_toast("Shortcut Failed", 3000);
                        }
                    });
                }
                UiCommand::Quit => {
                    st.request_shutdown();
                }
            }
        }));
    }

    // Wire Push-to-Talk hotkey (default `Ctrl+Space`) to VoiceEngine + Voice Pill visual state.
    kill_switch.set_ptt_hotkey(&config.ptt_hotkey());
    {
        let press_voice = voice.clone();
        let press_glass = glass.clone();
        let release_voice = voice.clone();
        let release_glass = glass.clone();
        kill_switch.register_on_ptt(
            Box::new(move || {
                press_voice.begin_ptt();
                press_glass.set_voice_state(press_voice.state());
                press_glass.wake();
            }),
            Box::new(move || {
                release_voice.end_ptt();
                release_glass.set_voice_state(release_voice.state());
                release_glass.wake();
            }),
        );
    }

    // Wire physical mouse takeover (`>24px` movement while acting): immediately pause live stream & yield!
    {
        let yield_live = live.clone();
        kill_switch.register_on_yield(Box::new(move || {
            yield_live.notify_user_yield();
        }));
    }

    // Register <1ms Esc × 2 kill callback: stop live stream, release modifiers, dock cursors, hide overlay.
    {
        let ks_physics = Arc::clone(&physics);
        let ks_arbiter = arbiter.clone();
        let ks_glass = glass.clone();
        let ks_live = live.clone();
        kill_switch.register_on_trip(Box::new(move || {
            ks_live.stop();
            ks_arbiter.release_all_modifiers_sync();
            {
                let mut eng = ks_physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.set_listening_rms(0.0);
                eng.set_thinking_shimmer(false);
                eng.recall_all_to_dock();
            }
            ks_glass.hide_overlay_now();
            ks_glass.wake();
        }));
    }
    kill_switch.start_global_hook();

    if auto_start_live {
        let start_live = live.clone();
        let start_glass = glass.clone();
        rt.spawn(async move {
            if let Err(err) = start_live.start(None, None, None) {
                tracing::warn!("--live auto-start failed: {err}");
                start_glass.set_status_toast("Set GEMINI_API_KEY", 4500);
            }
        });
    }

    // Listen for Ctrl+C / SIGINT for clean CLI/dev shutdown alongside tray/menu `Quit`.
    let sig_tx = shutdown_tx.clone();
    rt.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = sig_tx.send(true);
        }
    });

    let server_res = rt.block_on(ipc::run_http_server(Arc::clone(&state), shutdown_rx));

    // Detached 600ms failsafe watchdog ensures exiting from Task Manager / Tray / Menu NEVER hangs.
    let _ = std::thread::Builder::new()
        .name("aether-exit-watchdog".to_string())
        .spawn(|| {
            std::thread::sleep(Duration::from_millis(600));
            std::process::exit(0);
        });

    // Deterministic teardown: stop live stream & speaker, stop voice & mic, unhook LL hooks, destroy HWNDs.
    live.shutdown();
    voice.shutdown();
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
