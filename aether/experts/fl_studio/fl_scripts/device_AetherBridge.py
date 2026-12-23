# name=AetherBridge
# url=https://github.com/aether-desktop/aether
# supportedDevices=AetherBridge,loopMIDI Port,Aether MIDI
"""AetherBridge — FL Studio Python MIDI Controller Script.

Install path on Windows 11:
    %USERPROFILE%\\Documents\\Image-Line\\FL Studio\\Settings\\Hardware\\AetherBridge\\device_AetherBridge.py

Setup inside FL Studio:
    1. Options -> MIDI Settings (F10)
    2. Select your virtual MIDI input port (e.g. "AetherBridge" via loopMIDI)
    3. Set Controller type -> "AetherBridge (user)" and enable the port.

Provides two 0-token programmatic control channels:
    1. Atomic JSON Dropbox RPC (%TEMP%\\aether_fl_rpc.json -> aether_fl_rpc_resp.json)
       polled automatically in OnIdle() and triggered instantly by MIDI CC 119 = 127.
    2. Direct MIDI Control Change (CC) fast path for transport, pattern, tempo,
       window focus, and mixer track volume/mute.
"""

from __future__ import annotations

import json
import os
import time

# FL Studio built-in scripting modules (guarded for cross-platform syntax checks)
try:
    import channels  # type: ignore[import-not-found]
    import general  # type: ignore[import-not-found]
    import midi  # type: ignore[import-not-found]
    import mixer  # type: ignore[import-not-found]
    import patterns  # type: ignore[import-not-found]
    import playlist  # type: ignore[import-not-found]
    import transport  # type: ignore[import-not-found]
    import ui  # type: ignore[import-not-found]

    _IN_FL_STUDIO = True
except ImportError:
    channels = None
    general = None
    midi = None
    mixer = None
    patterns = None
    playlist = None
    transport = None
    ui = None
    _IN_FL_STUDIO = False


# ---------------------------------------------------------------------------
# Protocol Constants
# ---------------------------------------------------------------------------

CC_TRANSPORT = 110       # 0=stop, 1=play, 2=record, 3=toggle pattern/song
CC_SELECT_PATTERN = 111  # 1..127 pattern index
CC_TEMPO_COARSE = 112    # BPM = 60 + value (60..187 BPM)
CC_FOCUS_WINDOW = 113    # 0=mixer, 1=channels, 2=playlist, 3=pianoroll, 4=browser
CC_MASTER_VOLUME = 114   # 0..127 -> 0.0..1.0
CC_DOORBELL = 119        # value 127 -> immediately process RPC dropbox JSON

CC_MIXER_VOL_START = 20  # CC 20..35 -> Mixer tracks 1..16 volume
CC_MIXER_VOL_END = 35
CC_MIXER_MUTE_START = 40  # CC 40..55 -> Mixer tracks 1..16 mute
CC_MIXER_MUTE_END = 55

RPC_REQUEST_FILENAME = "aether_fl_rpc.json"
RPC_RESPONSE_FILENAME = "aether_fl_rpc_resp.json"
RPC_HEARTBEAT_FILENAME = "aether_fl_heartbeat.json"

_LAST_REQUEST_ID = ""
_LAST_REQUEST_MTIME = 0.0
_LAST_POLL_TS = 0.0
_LAST_HEARTBEAT_TS = 0.0
_POLL_INTERVAL_S = 0.04
_HEARTBEAT_INTERVAL_S = 2.0


# ---------------------------------------------------------------------------
# Dropbox Path & Atomic JSON Helpers
# ---------------------------------------------------------------------------


def _get_rpc_dir():
    for env_key in ("AETHER_FL_RPC_DIR", "TEMP", "TMP"):
        candidate = os.environ.get(env_key)
        if candidate and os.path.isdir(candidate):
            return candidate
    return os.path.expanduser("~")


def _rpc_request_path():
    return os.path.join(_get_rpc_dir(), RPC_REQUEST_FILENAME)


def _rpc_response_path():
    return os.path.join(_get_rpc_dir(), RPC_RESPONSE_FILENAME)


def _rpc_heartbeat_path():
    return os.path.join(_get_rpc_dir(), RPC_HEARTBEAT_FILENAME)


def _atomic_write_json(path, payload):
    tmp_path = path + ".tmp"
    text = json.dumps(payload, ensure_ascii=False)
    with open(tmp_path, "w", encoding="utf-8") as fh:
        fh.write(text)
    os.replace(tmp_path, path)


def _clamp(val, lo, hi):
    return max(lo, min(hi, val))


def _write_heartbeat():
    global _LAST_HEARTBEAT_TS
    now = time.time()
    _LAST_HEARTBEAT_TS = now
    try:
        _atomic_write_json(
            _rpc_heartbeat_path(),
            {
                "bridge": "AetherBridge",
                "in_fl_studio": _IN_FL_STUDIO,
                "timestamp": now,
                "status": _collect_status(),
            },
        )
    except Exception:
        pass


# ---------------------------------------------------------------------------
# FL Studio Action Dispatchers
# ---------------------------------------------------------------------------


def _window_id_from_name(name):
    key = str(name or "").strip().lower().replace(" ", "").replace("_", "")
    mapping = {
        "mixer": getattr(midi, "widMixer", 0) if midi else 0,
        "channels": getattr(midi, "widChannelRack", 1) if midi else 1,
        "channelrack": getattr(midi, "widChannelRack", 1) if midi else 1,
        "playlist": getattr(midi, "widPlaylist", 2) if midi else 2,
        "pianoroll": getattr(midi, "widPianoRoll", 3) if midi else 3,
        "browser": getattr(midi, "widBrowser", 4) if midi else 4,
    }
    return mapping.get(key)


def _collect_status():
    if not _IN_FL_STUDIO:
        return {"in_fl_studio": False}

    info = {"in_fl_studio": True}
    try:
        info["is_playing"] = bool(transport.isPlaying())
    except Exception:
        pass
    try:
        info["is_recording"] = bool(transport.isRecording())
    except Exception:
        pass
    try:
        # mixer.getCurrentTempo(0) returns BPM * 1000 in FL Studio
        raw_tempo = mixer.getCurrentTempo(0)
        info["bpm"] = round(float(raw_tempo) / 1000.0, 2) if raw_tempo > 1000 else float(raw_tempo)
    except Exception:
        pass
    try:
        info["loop_mode"] = "song" if transport.getLoopMode() == 1 else "pattern"
    except Exception:
        pass
    try:
        pat = int(patterns.patternNumber())
        info["pattern_number"] = pat
        info["pattern_name"] = str(patterns.getPatternName(pat))
    except Exception:
        pass
    try:
        info["channel_count"] = int(channels.channelCount())
        info["selected_channel"] = int(channels.selectedChannel())
    except Exception:
        pass
    try:
        info["mixer_track"] = int(mixer.trackNumber())
    except Exception:
        pass
    try:
        info["fl_version"] = str(ui.getVersion())
    except Exception:
        pass
    return info


def _cmd_set_tempo(params):
    bpm = _clamp(float(params.get("bpm", 140.0)), 10.0, 522.0)
    if _IN_FL_STUDIO and general is not None and midi is not None:
        rec_tempo = getattr(midi, "REC_Tempo", 0x40000001)
        flags = getattr(midi, "REC_UpdateValue", 2) | getattr(midi, "REC_UpdateControl", 16)
        general.processRECEvent(rec_tempo, int(round(bpm * 1000.0)), flags)
    return {"ok": True, "bpm": bpm}


def _cmd_play(params):
    if _IN_FL_STUDIO and transport is not None:
        if not transport.isPlaying():
            transport.start()
    return {"ok": True, "playing": True}


def _cmd_stop(params):
    if _IN_FL_STUDIO and transport is not None:
        transport.stop()
    return {"ok": True, "playing": False}


def _cmd_record(params):
    if _IN_FL_STUDIO and transport is not None:
        desired = params.get("enabled")
        if desired is None:
            transport.record()
        elif bool(desired) != bool(transport.isRecording()):
            transport.record()
    return {"ok": True, "recording": bool(transport.isRecording()) if _IN_FL_STUDIO else False}


def _cmd_set_loop_mode(params):
    mode = str(params.get("mode", "pattern")).strip().lower()
    want_song = 1 if mode == "song" else 0
    if _IN_FL_STUDIO and transport is not None:
        if transport.getLoopMode() != want_song:
            transport.setLoopMode()
    return {"ok": True, "loop_mode": "song" if want_song else "pattern"}


def _cmd_select_pattern(params):
    pattern = max(1, min(999, int(params.get("pattern", 1))))
    name = params.get("name")
    if _IN_FL_STUDIO and patterns is not None:
        patterns.jumpToPattern(pattern)
        if name:
            patterns.setPatternName(pattern, str(name))
    return {"ok": True, "pattern": pattern, "name": name}


def _cmd_set_mixer_volume(params):
    track = max(0, min(125, int(params.get("track", 0))))
    volume = _clamp(float(params.get("volume", 0.8)), 0.0, 1.0)
    if _IN_FL_STUDIO and mixer is not None:
        mixer.setTrackVolume(track, volume)
    return {"ok": True, "track": track, "volume": round(volume, 4)}


def _cmd_set_mixer_pan(params):
    track = max(0, min(125, int(params.get("track", 0))))
    pan = _clamp(float(params.get("pan", 0.0)), -1.0, 1.0)
    if _IN_FL_STUDIO and mixer is not None:
        mixer.setTrackPan(track, pan)
    return {"ok": True, "track": track, "pan": round(pan, 4)}


def _cmd_mute_track(params):
    track = max(0, min(125, int(params.get("track", 1))))
    muted = bool(params.get("muted", True))
    if _IN_FL_STUDIO and mixer is not None:
        try:
            mixer.muteTrack(track, 1 if muted else 0)
        except TypeError:
            if bool(mixer.isTrackMuted(track)) != muted:
                mixer.muteTrack(track)
    return {"ok": True, "track": track, "muted": muted}


def _cmd_solo_track(params):
    track = max(0, min(125, int(params.get("track", 1))))
    solo = bool(params.get("solo", True))
    if _IN_FL_STUDIO and mixer is not None:
        try:
            mixer.soloTrack(track, 1 if solo else 0)
        except TypeError:
            if bool(mixer.isTrackSolo(track)) != solo:
                mixer.soloTrack(track)
    return {"ok": True, "track": track, "solo": solo}


def _cmd_route_channel(params):
    channel = max(0, int(params.get("channel", 0)))
    mixer_track = max(0, min(125, int(params.get("mixer_track", 1))))
    if _IN_FL_STUDIO and channels is not None:
        if hasattr(channels, "setTargetFxTrack"):
            channels.setTargetFxTrack(channel, mixer_track)
        else:
            channels.selectOneChannel(channel)
            if mixer is not None and hasattr(mixer, "setTrackNumber"):
                mixer.setTrackNumber(mixer_track)
            if mixer is not None and hasattr(mixer, "linkTrackToChannel"):
                mixer.linkTrackToChannel(0)
    return {"ok": True, "channel": channel, "mixer_track": mixer_track}


def _cmd_select_channel(params):
    channel = max(0, int(params.get("channel", 0)))
    if _IN_FL_STUDIO and channels is not None:
        channels.selectOneChannel(channel)
    return {"ok": True, "channel": channel}


def _cmd_mute_channel(params):
    channel = max(0, int(params.get("channel", 0)))
    muted = bool(params.get("muted", True))
    if _IN_FL_STUDIO and channels is not None:
        try:
            channels.muteChannel(channel, 1 if muted else 0)
        except TypeError:
            if bool(channels.isChannelMuted(channel)) != muted:
                channels.muteChannel(channel)
    return {"ok": True, "channel": channel, "muted": muted}


def _cmd_focus_window(params):
    window = str(params.get("window", "pianoroll"))
    wid = _window_id_from_name(window)
    if wid is None:
        return {"ok": False, "error": "Unknown FL window: %s" % window}
    if _IN_FL_STUDIO and ui is not None:
        ui.showWindow(wid)
        ui.setFocused(wid)
    return {"ok": True, "window": window, "wid": wid}


def _cmd_get_status(params):
    status = _collect_status()
    status["ok"] = True
    return status


def _cmd_batch(params):
    commands = params.get("commands", [])
    results = []
    for entry in commands:
        if not isinstance(entry, dict):
            continue
        results.append(_dispatch_command(entry.get("command", ""), entry.get("params", {})))
    return {"ok": True, "results": results}


_COMMAND_TABLE = {
    "ping": _cmd_get_status,
    "get_status": _cmd_get_status,
    "set_tempo": _cmd_set_tempo,
    "play": _cmd_play,
    "stop": _cmd_stop,
    "record": _cmd_record,
    "set_loop_mode": _cmd_set_loop_mode,
    "select_pattern": _cmd_select_pattern,
    "set_mixer_volume": _cmd_set_mixer_volume,
    "set_mixer_pan": _cmd_set_mixer_pan,
    "mute_track": _cmd_mute_track,
    "solo_track": _cmd_solo_track,
    "route_channel": _cmd_route_channel,
    "select_channel": _cmd_select_channel,
    "mute_channel": _cmd_mute_channel,
    "focus_window": _cmd_focus_window,
    "batch": _cmd_batch,
}


def _dispatch_command(command, params):
    handler = _COMMAND_TABLE.get(str(command or "").strip().lower())
    if handler is None:
        return {"ok": False, "error": "Unknown AetherBridge RPC command: %s" % command}
    try:
        return handler(params if isinstance(params, dict) else {})
    except Exception as exc:
        return {"ok": False, "error": "%s: %s" % (type(exc).__name__, exc)}


def _process_dropbox_if_ready(force=False):
    global _LAST_REQUEST_ID, _LAST_REQUEST_MTIME
    req_path = _rpc_request_path()
    if not os.path.isfile(req_path):
        return False

    try:
        mtime = os.path.getmtime(req_path)
    except OSError:
        return False

    if not force and mtime == _LAST_REQUEST_MTIME:
        return False

    try:
        with open(req_path, "r", encoding="utf-8") as fh:
            payload = json.load(fh)
    except Exception:
        return False

    if not isinstance(payload, dict):
        return False

    req_id = str(payload.get("request_id", ""))
    if not force and req_id and req_id == _LAST_REQUEST_ID:
        _LAST_REQUEST_MTIME = mtime
        return False

    _LAST_REQUEST_ID = req_id
    _LAST_REQUEST_MTIME = mtime

    command = payload.get("command", "")
    params = payload.get("params", {})
    result = _dispatch_command(command, params)
    response = {
        "request_id": req_id,
        "command": command,
        "timestamp": time.time(),
        "ok": bool(result.get("ok", True)),
        "result": result,
    }
    try:
        _atomic_write_json(_rpc_response_path(), response)
    except Exception:
        pass
    return True


# ---------------------------------------------------------------------------
# FL Studio MIDI Script Lifecycle Callbacks
# ---------------------------------------------------------------------------


def OnInit():
    """Called by FL Studio when AetherBridge is initialized."""
    _write_heartbeat()
    if _IN_FL_STUDIO and ui is not None:
        try:
            ui.setHintMsg("AetherBridge active (MIDI + JSON RPC)")
        except Exception:
            pass


def OnDeInit():
    """Called by FL Studio when AetherBridge is unloaded."""
    pass


def OnIdle():
    """Polled frequently by FL Studio (~20-50 Hz); processes dropbox RPC."""
    global _LAST_POLL_TS
    now = time.time()
    if (now - _LAST_POLL_TS) >= _POLL_INTERVAL_S:
        _LAST_POLL_TS = now
        _process_dropbox_if_ready(force=False)
    if (now - _LAST_HEARTBEAT_TS) >= _HEARTBEAT_INTERVAL_S:
        _write_heartbeat()


def OnControlChange(event):
    """Handle direct MIDI CC commands and CC 119 RPC doorbell."""
    cc = int(getattr(event, "data1", -1))
    val = int(getattr(event, "data2", 0))

    if cc == CC_DOORBELL and val == 127:
        _process_dropbox_if_ready(force=True)
        event.handled = True
        return

    if cc == CC_TRANSPORT:
        if val == 0:
            _cmd_stop({})
        elif val == 1:
            _cmd_play({})
        elif val == 2:
            _cmd_record({})
        elif val == 3 and _IN_FL_STUDIO and transport is not None:
            transport.setLoopMode()
        event.handled = True
        return

    if cc == CC_SELECT_PATTERN and val >= 1:
        _cmd_select_pattern({"pattern": val})
        event.handled = True
        return

    if cc == CC_TEMPO_COARSE:
        _cmd_set_tempo({"bpm": 60.0 + float(val)})
        event.handled = True
        return

    if cc == CC_FOCUS_WINDOW:
        names = ["mixer", "channels", "playlist", "pianoroll", "browser"]
        if 0 <= val < len(names):
            _cmd_focus_window({"window": names[val]})
        event.handled = True
        return

    if cc == CC_MASTER_VOLUME:
        _cmd_set_mixer_volume({"track": 0, "volume": val / 127.0})
        event.handled = True
        return

    if CC_MIXER_VOL_START <= cc <= CC_MIXER_VOL_END:
        track = (cc - CC_MIXER_VOL_START) + 1
        _cmd_set_mixer_volume({"track": track, "volume": val / 127.0})
        event.handled = True
        return

    if CC_MIXER_MUTE_START <= cc <= CC_MIXER_MUTE_END:
        track = (cc - CC_MIXER_MUTE_START) + 1
        _cmd_mute_track({"track": track, "muted": val >= 64})
        event.handled = True
        return


def OnMidiIn(event):
    """Route incoming MIDI messages when FL Studio sends raw events."""
    status = int(getattr(event, "status", 0))
    if (status & 0xF0) == 0xB0:
        OnControlChange(event)
