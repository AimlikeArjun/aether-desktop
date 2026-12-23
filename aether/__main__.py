"""Entrypoint for Aether (`Aether.exe` and `python -m aether`).

Supports:
- Default GUI launch: boots straight into the floating Liquid Chatbox and
  right-side Cursor Dock with zero terminal/CLI clutter.
- `--prompt "..."`: Start executing a desktop goal immediately on launch.
- `--headless --prompt "..."`: Run `SwarmOrchestrator` without the Qt6 GUI.
- `--install-fl-bridge`: Run the 1-click FL Studio MIDI & Piano Roll bridge
  script installer and exit.
- `--version`: Print version and exit.
"""

from __future__ import annotations

import argparse
import asyncio
import io
import logging
import multiprocessing
import os
import sys
from logging.handlers import RotatingFileHandler
from typing import Any

from aether import __app_name__, __version__
from aether.config import get_config_dir, load_config
from aether.models import SwarmEvent


def _ensure_stdio_streams() -> None:
    """Guard against `sys.stdout`/`sys.stderr` being None in windowed Windows `.exe` builds."""
    if sys.stdout is None:
        sys.stdout = open(os.devnull, "w", encoding="utf-8")  # noqa: SIM115
    if sys.stderr is None:
        sys.stderr = open(os.devnull, "w", encoding="utf-8")  # noqa: SIM115


def _configure_logging(debug: bool = False, *, console: bool = False) -> None:
    """Configure clean logging — file-backed in GUI/frozen mode, minimal in CLI mode."""
    level = logging.DEBUG if debug else logging.INFO
    handlers: list[logging.Handler] = []

    if console or debug:
        stream = sys.stderr if isinstance(sys.stderr, io.IOBase) else None
        if stream is not None:
            handlers.append(logging.StreamHandler(stream))

    try:
        log_dir = get_config_dir()
        log_dir.mkdir(parents=True, exist_ok=True)
        file_handler = RotatingFileHandler(
            log_dir / "aether.log",
            maxBytes=2 * 1024 * 1024,
            backupCount=2,
            encoding="utf-8",
        )
        handlers.append(file_handler)
    except OSError:
        if not handlers:
            handlers.append(logging.NullHandler())

    logging.basicConfig(
        level=level,
        format="%(asctime)s [%(levelname)s] %(name)s: %(message)s",
        datefmt="%H:%M:%S",
        handlers=handlers,
        force=True,
    )
    # Silence noisy HTTP/SDK loggers so credentials/headers never leak
    for noisy in ("httpx", "httpcore", "urllib3", "google.genai", "aiohttp"):
        logging.getLogger(noisy).setLevel(logging.WARNING)


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="aether",
        description=(
            "Aether — Liquid-translucent Windows 11 multi-cursor autonomous desktop AI."
        ),
    )
    parser.add_argument(
        "--prompt",
        type=str,
        default=None,
        metavar="GOAL",
        help="Immediately start executing a desktop goal after launch.",
    )
    parser.add_argument(
        "--headless",
        action="store_true",
        help="Run SwarmOrchestrator without the Qt6 GUI (requires --prompt).",
    )
    parser.add_argument(
        "--install-fl-bridge",
        action="store_true",
        help="Install Aether's FL Studio MIDI Controller & Piano Roll bridge scripts and exit.",
    )
    parser.add_argument(
        "--fl-dir",
        type=str,
        default=None,
        metavar="PATH",
        help="Optional custom Image-Line FL Studio user data directory for --install-fl-bridge.",
    )
    parser.add_argument(
        "--version",
        action="store_true",
        help="Print Aether version and exit.",
    )
    parser.add_argument(
        "--debug",
        action="store_true",
        help="Enable verbose debug logging.",
    )
    return parser


def _run_install_fl_bridge(fl_dir: str | None) -> int:
    """Install FL Studio bridge scripts cleanly without importing Qt."""
    result: dict[str, Any]
    try:
        from aether.experts.loader import ExpertRegistry  # type: ignore

        registry = ExpertRegistry()
        res = registry.install_fl_studio_scripts(fl_user_data_dir=fl_dir)
        result = res if isinstance(res, dict) else {"ok": True, "message": str(res)}
    except Exception as exc:
        result = {"ok": False, "message": f"FL Studio bridge installer unavailable: {exc}"}

    ok = bool(result.get("ok", True))
    print(f"[{__app_name__}] FL Studio Bridge Installer")
    status_msg = result.get("message") or result.get("error")
    if status_msg:
        print(f"  Status: {status_msg}")
    for key in (
        "fl_user_data_dir",
        "midi_script_path",
        "pianoroll_script_path",
        "midi_script",
        "piano_roll_script",
        "hardware_dir",
        "pianoroll_dir",
    ):
        val = result.get(key)
        if val:
            print(f"  {key}: {val}")
    installed = result.get("installed_files") or result.get("installed") or result.get("files")
    if isinstance(installed, list):
        for item in installed:
            print(f"  Installed: {item}")

    if ok:
        print(
            "\nNext steps in FL Studio:\n"
            "  1. Start loopMIDI and create a virtual port named 'AetherBridge'.\n"
            "  2. Open FL Studio -> Options -> MIDI Settings.\n"
            "  3. Select 'AetherBridge' input, enable it, and choose Controller type: 'AetherBridge'.\n"
        )
        return 0
    return 1


async def _run_headless_async(prompt: str) -> int:
    """Run `SwarmOrchestrator` directly in asyncio with concise terminal output."""
    from aether.core.orchestrator import SwarmOrchestrator

    cfg = load_config()
    final_ok = True
    tearing_down = False

    def _enum_str(val: Any) -> str:
        return str(val.value) if hasattr(val, "value") else str(val or "")

    def _on_event(event: SwarmEvent) -> None:
        nonlocal final_ok
        if tearing_down:
            return
        kind = event.kind
        p = event.payload or {}
        if kind == "status_change":
            print(f"[STATUS] {p.get('state', '')}: {p.get('detail', '')}", flush=True)
        elif kind == "log":
            lvl = str(p.get("level", "info")).upper()
            print(f"[{lvl}] [{p.get('source', 'Aether')}] {p.get('message', '')}", flush=True)
        elif kind == "plan_update":
            plan = p.get("plan") or {}
            tasks = plan.get("tasks") or []
            done = sum(1 for t in tasks if _enum_str(t.get("status")) == "done")
            running = [
                t.get("title", "")
                for t in tasks
                if _enum_str(t.get("status")) == "running"
            ]
            suffix = f" | running: {', '.join(running)}" if running else ""
            print(f"[PLAN rev={p.get('board_rev', 0)}] {done}/{len(tasks)} done{suffix}", flush=True)
        elif kind == "error":
            print(f"[ERROR] {p.get('message', '')}", file=sys.stderr, flush=True)
        elif kind == "finished":
            final_ok = bool(p.get("success", False))
            print(
                f"[FINISHED] success={final_ok} · {p.get('summary', '')}",
                flush=True,
            )

    orchestrator = SwarmOrchestrator(config=cfg, event_callback=_on_event)
    try:
        await orchestrator.start_goal(prompt)
    except KeyboardInterrupt:
        print("\n[Aether] Interrupted — triggering emergency stop.", flush=True)
        orchestrator.emergency_stop()
        return 130
    finally:
        tearing_down = True
        await orchestrator.shutdown()

    return 0 if final_ok else 1


def main(argv: list[str] | None = None) -> int:
    multiprocessing.freeze_support()
    _ensure_stdio_streams()

    parser = _build_parser()
    args = parser.parse_args(argv)

    if args.version:
        print(f"{__app_name__} {__version__}")
        return 0

    is_console_mode = bool(args.headless or args.install_fl_bridge or args.debug)
    _configure_logging(debug=args.debug, console=is_console_mode)

    if args.install_fl_bridge:
        return _run_install_fl_bridge(args.fl_dir)

    if args.headless:
        prompt = (args.prompt or "").strip()
        if not prompt:
            print(
                "Error: --headless requires --prompt \"<goal>\".",
                file=sys.stderr,
            )
            return 2
        try:
            return asyncio.run(_run_headless_async(prompt=prompt))
        except KeyboardInterrupt:
            return 130

    # GUI mode: Enable Per-Monitor DPI v2 BEFORE importing/creating QApplication
    from aether.platform.dpi import enable_per_monitor_dpi_v2

    enable_per_monitor_dpi_v2()

    from aether.app import run_gui

    return run_gui(initial_prompt=args.prompt)


if __name__ == "__main__":
    raise SystemExit(main())
