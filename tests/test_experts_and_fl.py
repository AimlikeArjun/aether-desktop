"""Automated tests for aether.experts and the FL Studio Beatmaking Bridge."""

from __future__ import annotations

import asyncio
import importlib.machinery
import importlib.util
import json
import math
import sys
import types
from pathlib import Path

import numpy as np

from aether.experts.fl_studio.audio_auditor import FLAudioAuditor
from aether.experts.fl_studio.beat_engine import (
    generate_808_bass_midi,
    generate_chord_progression_midi,
    generate_drum_pattern_midi,
    generate_full_beat_bundle,
    generate_melody_midi,
    normalize_root,
    normalize_scale,
    scale_pitch_classes,
)
from aether.experts.fl_studio.midi_bridge import FLStudioMidiBridge
from aether.experts.loader import ExpertRegistry, install_fl_studio_scripts


def _load_module_from_path(name: str, path: Path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(name, loader)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def test_expert_registry_discovery_matching_tools_and_custom_pack(tmp_path: Path) -> None:
    custom_dir = tmp_path / "custom_experts"
    reg = ExpertRegistry(custom_dir=custom_dir)
    packs = reg.load_all()
    pack_ids = {p.id for p in packs}
    assert {"general_windows", "fl_studio"}.issubset(pack_ids)

    # Soft contextual matching ranks fl_studio first when FL Studio prompt/process is present
    fl_matches = reg.match_experts(
        prompt="Make a 140 BPM dark F-minor trap beat with 808 glides",
        process_name="FL64.exe",
        window_title="FL Studio 24",
    )
    assert fl_matches[0].id == "fl_studio"
    assert any(p.id == "general_windows" for p in fl_matches)

    # Generic desktop prompt still matches general_windows baseline
    win_matches = reg.match_experts(prompt="Organize my Downloads folder")
    assert win_matches[0].id == "general_windows"

    # Tool catalog & safe 0-token execution
    all_tools = reg.get_all_tools()
    assert "list_directory" in all_tools
    assert "generate_full_beat_bundle" in all_tools
    assert "fl_set_tempo" in all_tools

    test_file = tmp_path / "hello.txt"
    write_res = asyncio.run(reg.execute_tool("write_text_file", {"path": str(test_file), "content": "aether"}))
    assert write_res["ok"] is True
    read_res = asyncio.run(reg.execute_tool("read_text_file", {"path": str(test_file)}))
    assert read_res["ok"] is True and read_res["content"] == "aether"

    # Create custom expert pack (both kwargs & SettingsDialog dict payload)
    created = reg.create_custom_expert(
        {
            "id": "blender_3d",
            "name": "Blender 3D",
            "description": "3D modeling & geometry nodes expert",
            "process_matchers": ["blender.exe"],
            "prompt_keywords": ["blender", "mesh", "render"],
            "knowledge_md": "# Blender\nUse Tab for Edit Mode.",
            "shortcuts": {"edit_mode": "tab"},
            "auditor_rubric": "Verify viewport renders cleanly.",
        }
    )
    assert created.id == "blender_3d"
    assert (custom_dir / "blender_3d" / "expert.yaml").is_file()

    matched_blender = reg.match_experts(prompt="Render this mesh in Blender", process_name="blender.exe")
    assert matched_blender[0].id == "blender_3d"


def test_beat_engine_genres_scales_midi_and_aether_apply_roundtrip(tmp_path: Path, monkeypatch) -> None:
    # 1. Verify full beat bundle across all 6 genres & scale-locking
    for genre in ("trap", "drill", "boombap", "lofi", "house", "synthwave"):
        out_dir = tmp_path / genre
        bundle = generate_full_beat_bundle(
            genre=genre,
            root="F",
            scale="minor",
            bpm=140.0 if genre in ("trap", "drill") else None,
            bars=4,
            output_dir=out_dir,
            seed=7,
        )
        assert bundle["ok"] is True
        assert Path(bundle["combined_midi_path"]).read_bytes().startswith(b"MThd")
        assert len(bundle["stems"]) == 4

        # Verify melodic/chord/808 notes are strictly scale-locked to F minor
        _, root_pc = normalize_root("F")
        _, intervals = normalize_scale("minor")
        allowed_pcs = scale_pitch_classes(root_pc, intervals)

        for stem_name in ("chords", "melody", "bass_808"):
            score_json = json.loads(Path(bundle["stems"][stem_name]["pianoroll_json_path"]).read_text(encoding="utf-8"))
            assert len(score_json["notes"]) > 0
            for note in score_json["notes"]:
                assert (note["number"] % 12) in allowed_pcs

        # Drill 808s must contain at least one FL Studio slide note
        if genre == "drill":
            bass_json = json.loads(Path(bundle["stems"]["bass_808"]["pianoroll_json_path"]).read_text(encoding="utf-8"))
            assert any(n.get("slide") is True for n in bass_json["notes"])

    # Individual generators also work standalone
    drums = generate_drum_pattern_midi(genre="trap", bpm=140, bars=2, output_dir=tmp_path / "solo")
    chords = generate_chord_progression_midi(root="C", scale="harmonic_minor", output_dir=tmp_path / "solo")
    melody = generate_melody_midi(root="D", scale="dorian", output_dir=tmp_path / "solo")
    bass = generate_808_bass_midi(root="E", scale="phrygian", genre="drill", output_dir=tmp_path / "solo")
    assert all(r["ok"] for r in (drums, chords, melody, bass))

    # 2. Execute FL Studio's aether_apply.pyscript against a mock `flpianoroll` module
    score_path = Path(bass["pianoroll_json_path"])
    monkeypatch.setenv("AETHER_PIANOROLL_PAYLOAD", str(score_path))

    class _FakeNote:
        def __init__(self) -> None:
            self.number = 60
            self.time = 0
            self.length = 96
            self.velocity = 0.8
            self.pan = 0.5
            self.color = 0
            self.slide = False
            self.porta = False

    class _FakeScore:
        PPQ = 192  # Test 2x PPQ rescaling from 96 -> 192

        def __init__(self) -> None:
            self.notes: list[_FakeNote] = []
            self.markers: list[object] = []
            self.cleared = False

        def clearNotes(self) -> None:
            self.cleared = True
            self.notes.clear()

        def addNote(self, note: _FakeNote) -> None:
            self.notes.append(note)

        def addMarker(self, marker: object) -> None:
            self.markers.append(marker)

    class _FakeMarker:
        def __init__(self) -> None:
            self.name = ""
            self.time = 0

    class _FakeDialog:
        def __init__(self, title: str, desc: str) -> None:
            self.title = title
            self.desc = desc
            self.values: dict[str, object] = {}

        def AddInputCheckbox(self, name: str, val: bool) -> None:
            self.values[name] = val

        def AddInputKnobInt(self, name: str, val: int, lo: int, hi: int) -> None:
            self.values[name] = val

        def GetInputValue(self, name: str) -> object:
            return self.values[name]

    fake_flp = types.ModuleType("flpianoroll")
    fake_flp.Note = _FakeNote
    fake_flp.Marker = _FakeMarker
    fake_flp.ScriptDialog = _FakeDialog
    fake_flp.score = _FakeScore()
    fake_flp.Utils = types.SimpleNamespace(ShowMessage=lambda msg: None)
    monkeypatch.setitem(sys.modules, "flpianoroll", fake_flp)

    script_path = Path(__file__).resolve().parent.parent / "aether" / "experts" / "fl_studio" / "fl_scripts" / "aether_apply.pyscript"
    pr_mod = _load_module_from_path("test_aether_apply_script", script_path)

    form = pr_mod.createDialog()
    assert "bass_808" in form.desc
    pr_mod.apply(form)

    expected_notes = json.loads(score_path.read_text(encoding="utf-8"))["notes"]
    assert fake_flp.score.cleared is True
    assert len(fake_flp.score.notes) == len(expected_notes)
    # Verify 2x PPQ scaling applied to note length
    assert fake_flp.score.notes[0].length == expected_notes[0]["length"] * 2
    assert any(n.slide for n in fake_flp.score.notes)


def test_midi_bridge_and_device_aether_bridge_rpc_roundtrip(tmp_path: Path, monkeypatch) -> None:
    monkeypatch.setenv("AETHER_FL_RPC_DIR", str(tmp_path))

    # Load device_AetherBridge.py with lightweight mock FL Studio runtime objects
    dev_path = Path(__file__).resolve().parent.parent / "aether" / "experts" / "fl_studio" / "fl_scripts" / "device_AetherBridge.py"
    dev_mod = _load_module_from_path("test_device_aether_bridge", dev_path)

    state = {"bpm": 130.0, "playing": False, "pattern": 1, "vol": {1: 0.8}, "muted": {}}
    dev_mod._IN_FL_STUDIO = True
    dev_mod.transport = types.SimpleNamespace(
        isPlaying=lambda: state["playing"],
        start=lambda: state.__setitem__("playing", True),
        stop=lambda: state.__setitem__("playing", False),
    )
    dev_mod.mixer = types.SimpleNamespace(
        getCurrentTempo=lambda asInt=0: int(state["bpm"] * 1000) if asInt == 0 else state["bpm"],
        setTrackVolume=lambda idx, vol: state["vol"].__setitem__(idx, vol),
        getTrackVolume=lambda idx: state["vol"].get(idx, 0.8),
        muteTrack=lambda idx, val=None: state["muted"].__setitem__(idx, bool(val)),
        isTrackMuted=lambda idx: state["muted"].get(idx, False),
    )
    dev_mod.patterns = types.SimpleNamespace(
        patternNumber=lambda: state["pattern"],
        jumpToPattern=lambda p: state.__setitem__("pattern", p),
    )
    dev_mod.general = types.SimpleNamespace(
        processRECEvent=lambda *args, **kwargs: state.__setitem__("bpm", 142.0),
    )
    dev_mod.midi = types.SimpleNamespace(
        REC_Tempo=1,
        REC_UpdateValue=1,
        REC_UpdateControl=2,
        widMixer=0,
        widChannelRack=1,
        widPlaylist=2,
        widPianoRoll=3,
        widBrowser=4,
    )
    dev_mod.ui = types.SimpleNamespace(showWindow=lambda wid: None, setFocused=lambda wid: None)

    bridge = FLStudioMidiBridge(rpc_dir=tmp_path, auto_connect=False, rpc_timeout_s=0.2)
    try:
        # Stage an async RPC request (without waiting), trigger device OnIdle, then verify response
        req_res = bridge.send_rpc("play", {}, wait_response=False)
        assert req_res["ok"] is True
        dev_mod._LAST_POLL_TS = 0.0
        dev_mod.OnIdle()

        assert state["playing"] is True
        resp_file = tmp_path / "aether_fl_rpc_resp.json"
        assert resp_file.is_file()
        resp = json.loads(resp_file.read_text(encoding="utf-8"))
        assert resp["ok"] is True and resp["command"] == "play"

        # Stage a Piano Roll score payload cleanly via bridge
        staged = bridge.stage_pianoroll_score(payload={"track_name": "test", "notes": [{"number": 60, "time": 0, "length": 96}]})
        assert staged["ok"] is True
        assert Path(staged["staged_path"]).is_file()
    finally:
        bridge.close()


def test_fl_audio_auditor_dsp_verdicts() -> None:
    auditor = FLAudioAuditor()
    sr = 44100
    t = np.linspace(0.0, 1.0, sr, endpoint=False)

    # 1. Pure silence -> fail
    silent = np.zeros((sr, 2), dtype=np.float32)
    v_silent = auditor.audit_buffer(silent, sample_rate=sr, genre="trap")
    assert v_silent.passed is False
    assert v_silent.audio_metrics["is_silent"] is True

    # 2. Hard clipping -> fail
    clipped = np.clip(3.0 * np.sin(2.0 * math.pi * 220.0 * t), -1.0, 1.0).astype(np.float32)
    v_clip = auditor.audit_buffer(np.stack([clipped, clipped], axis=1), sample_rate=sr, genre="trap")
    assert v_clip.passed is False
    assert v_clip.audio_metrics["clipped_samples"] > 0

    # 3. Clean balanced multi-band mix -> pass
    sub = 0.22 * np.sin(2.0 * math.pi * 55.0 * t)
    mid = 0.14 * np.sin(2.0 * math.pi * 880.0 * t)
    high = 0.09 * np.sin(2.0 * math.pi * 6000.0 * t)
    mix_l = (sub + mid + high).astype(np.float32)
    mix_r = (sub + mid * 0.95 + high * 1.05).astype(np.float32)
    v_clean = auditor.audit_buffer(np.stack([mix_l, mix_r], axis=1), sample_rate=sr, genre="trap")
    assert v_clean.passed is True
    assert v_clean.severity in ("ok", "warn")

    # 4. Low-mid mud (dominant 250 Hz boom with weak presence/air) -> mud flagged
    mud = (0.35 * np.sin(2.0 * math.pi * 250.0 * t) + 0.20 * np.sin(2.0 * math.pi * 320.0 * t)).astype(np.float32)
    v_mud = auditor.audit_buffer(np.stack([mud, mud], axis=1), sample_rate=sr, genre="trap")
    mud_info = v_mud.audio_metrics["low_end_mud_check"]
    assert isinstance(mud_info, dict)
    assert "mud" in v_mud.feedback.lower() or v_mud.severity in ("warn", "fail")


def test_install_fl_studio_scripts_into_tmp_path(tmp_path: Path) -> None:
    res = install_fl_studio_scripts(fl_user_data_dir=tmp_path)
    assert res["ok"] is True
    midi_dst = Path(res["midi_script_path"])
    pr_dst = Path(res["pianoroll_script_path"])
    assert midi_dst.is_file() and midi_dst.name == "device_AetherBridge.py"
    assert pr_dst.is_file() and pr_dst.name == "aether_apply.pyscript"
    assert "Settings/Hardware/AetherBridge" in midi_dst.as_posix()
    assert "Settings/Piano roll scripts/Aether" in pr_dst.as_posix()


def test_expert_loader_resolves_pyinstaller_meipass_cleanly(tmp_path: Path, monkeypatch) -> None:
    """Verify ExpertRegistry and install_fl_studio_scripts resolve bundled experts under PyInstaller _MEIPASS."""
    meipass_root = tmp_path / "_meipass_frozen"
    bundled_experts = meipass_root / "aether" / "experts"

    # Create a bundled custom pack + bundled FL scripts inside simulated _MEIPASS
    pack_dir = bundled_experts / "frozen_demo_app"
    pack_dir.mkdir(parents=True)
    (pack_dir / "expert.yaml").write_text(
        "id: frozen_demo_app\n"
        "name: Frozen App\n"
        "description: Loaded from PyInstaller _MEIPASS\n"
        "prompt_keywords:\n"
        "  - frozenapp\n",
        encoding="utf-8",
    )

    fl_scripts = bundled_experts / "fl_studio" / "fl_scripts"
    fl_scripts.mkdir(parents=True)
    (fl_scripts / "device_AetherBridge.py").write_text("# frozen midi bridge\n", encoding="utf-8")
    (fl_scripts / "aether_apply.pyscript").write_text("# frozen pianoroll script\n", encoding="utf-8")

    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "_MEIPASS", str(meipass_root), raising=False)

    reg = ExpertRegistry(custom_dir=tmp_path / "empty_custom")
    packs = reg.load_all()
    assert any(p.id == "frozen_demo_app" for p in packs)

    fl_out = tmp_path / "FLUserFrozen"
    res = install_fl_studio_scripts(fl_user_data_dir=fl_out)
    assert res["ok"] is True
    assert Path(res["midi_script_path"]).read_text(encoding="utf-8") == "# frozen midi bridge\n"
    assert Path(res["pianoroll_script_path"]).read_text(encoding="utf-8") == "# frozen pianoroll script\n"
