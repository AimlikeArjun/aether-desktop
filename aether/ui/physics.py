"""Skydive-snappy 60fps multi-cursor physics: expo-out dock arcs & critically damped springs.

Tuned for crisp, zero-lag responsiveness:
1. Dock Launch: `0.15s` expo-out curved cubic Bézier arc fanning cleanly out of the
   right-side capsule slot.
2. In-flight Tracking: Exact closed-form critically damped spring (`omega = 54.0`,
   `zeta = 1.0`, unconditionally stable for any `dt`) for instant lock-on with zero drag.
3. Dock Return: `0.16s` swift curved glide right back into the exact dock slot with a
   crisp `260ms` settle shimmer.
4. Click Ripple: Crisp `200ms` minimal ring + `140ms` tactile pointer micro-pulse.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field
from typing import Callable

from aether.models import CURSOR_PALETTE, CursorRole, CursorSnapshot, CursorState

# Alternating perpendicular curvature lanes so parallel cursors fan cleanly
_LANE_CURVATURES: tuple[float, ...] = (
    0.14,
    -0.14,
    0.19,
    -0.19,
    0.10,
    -0.10,
    0.22,
    -0.22,
)

# States where a cursor is considered out working on the desktop canvas
ACTIVE_OVERLAY_STATES: frozenset[CursorState] = frozenset(
    {
        CursorState.LAUNCHING,
        CursorState.MOVING,
        CursorState.ACTING,
        CursorState.WAITING,
        CursorState.AUDITING,
        CursorState.PAUSED,
        CursorState.ERROR,
    }
)

# Skydive-snappy default flight constants
LAUNCH_DURATION_S: float = 0.15
RETURN_DURATION_S: float = 0.16
SPRING_OMEGA: float = 54.0
CLICK_RIPPLE_DURATION_S: float = 0.20


def ease_out_expo(u: float) -> float:
    """Crisp Skydive exponential ease-out normalized smoothly on [0, 1]."""
    t = max(0.0, min(1.0, u))
    if t >= 1.0:
        return 1.0
    if t <= 0.0:
        return 0.0
    # Normalized so f(0)=0 and f(1)=1 exactly
    return (1.0 - math.pow(2.0, -10.0 * t)) / (1.0 - math.pow(2.0, -10.0))


def ease_out_quint(u: float) -> float:
    """Fast deceleration curve: 1 - (1 - u)^5."""
    t = max(0.0, min(1.0, u))
    inv = 1.0 - t
    return 1.0 - inv * inv * inv * inv * inv


def smootherstep_quint(u: float) -> float:
    """C2-continuous quintic smootherstep: u^3 * (u * (6u - 15) + 10)."""
    t = max(0.0, min(1.0, u))
    return t * t * t * (t * (6.0 * t - 15.0) + 10.0)


@dataclass
class ClickRipple:
    """Crisp 200ms minimal expanding ring emitted at a click coordinate."""

    x: float
    y: float
    color_hex: str
    progress: float = 0.0  # 0.0 -> 1.0 over duration_s
    duration_s: float = CLICK_RIPPLE_DURATION_S

    def step(self, dt: float) -> bool:
        self.progress += dt / max(self.duration_s, 1e-3)
        return self.progress < 1.0


@dataclass
class CursorVisualState:
    """Live 60fps kinematic & visual state for a single Aether cursor."""

    cursor_id: str
    name: str
    role: CursorRole = CursorRole.WORKER
    color_hex: str = CURSOR_PALETTE[0]
    dock_slot: int = 0
    status_text: str = ""
    state: CursorState = CursorState.DOCKED

    # Exact screen coordinates of resting slot in RightCursorDock
    dock_x: float = 0.0
    dock_y: float = 0.0

    # Live kinematic state (global screen coordinates)
    x: float = 0.0
    y: float = 0.0
    vx: float = 0.0
    vy: float = 0.0
    target_x: float = 0.0
    target_y: float = 0.0

    # Micro-animation parameters
    lane_curvature: float = 0.14
    scale: float = 1.0
    tilt_deg: float = 0.0
    opacity: float = 0.0
    breath_phase: float = 0.0
    click_pulse_t: float = -1.0  # -1 = inactive, 0..1 active
    shimmer_t: float = -1.0      # -1 = inactive, 0..1 dock landing shimmer
    last_ripple_ts: float = 0.0
    was_clicking: bool = False

    # Cubic Bézier arc state ("none" | "launch" | "return")
    flight_mode: str = "none"
    p0: tuple[float, float] = (0.0, 0.0)
    p1: tuple[float, float] = (0.0, 0.0)
    p2: tuple[float, float] = (0.0, 0.0)
    p3: tuple[float, float] = (0.0, 0.0)
    flight_t: float = 0.0
    flight_dur: float = LAUNCH_DURATION_S

    # Crisp short fading motion trail: list of (x, y, age_s)
    trail: list[tuple[float, float, float]] = field(default_factory=list)
    _trail_accum_s: float = 0.0

    # Critically damped spring natural angular frequency (zeta = 1.0)
    spring_omega: float = SPRING_OMEGA

    @property
    def is_visible_on_overlay(self) -> bool:
        """True while the cursor is flying, working, or returning to its dock slot."""
        if self.flight_mode in ("launch", "return"):
            return True
        return self.state in ACTIVE_OVERLAY_STATES or self.state == CursorState.RETURNING

    @property
    def is_resting_in_dock(self) -> bool:
        return self.state == CursorState.DOCKED and self.flight_mode == "none"

    @property
    def breathing_intensity(self) -> float:
        """Gentle sinusoidal glow intensity in [0.74, 1.0] while docked."""
        return 0.87 + 0.13 * math.sin(self.breath_phase)

    def launch_from_dock(self, tx: float, ty: float) -> None:
        """Begin a crisp 0.15s expo-out curved arc out of the right-side dock slot."""
        start_x = self.dock_x if self.dock_x or self.dock_y else self.x
        start_y = self.dock_y if self.dock_x or self.dock_y else self.y
        self.x = start_x
        self.y = start_y
        self.vx = 0.0
        self.vy = 0.0
        self.target_x = tx
        self.target_y = ty
        self.opacity = 1.0
        self.trail.clear()

        dx = tx - start_x
        dy = ty - start_y
        dist = math.hypot(dx, dy)
        if dist < 4.0:
            self.x, self.y = tx, ty
            self.flight_mode = "none"
            return

        nx, ny = -dy / dist, dx / dist
        bow = self.lane_curvature * min(dist, 560.0)

        self.p0 = (start_x, start_y)
        self.p1 = (
            start_x - min(dist * 0.28, 145.0),
            start_y + bow * 0.44,
        )
        self.p2 = (
            start_x + dx * 0.76 + nx * bow * 0.55,
            start_y + dy * 0.76 + ny * bow * 0.55,
        )
        self.p3 = (tx, ty)
        self.flight_t = 0.0
        self.flight_dur = LAUNCH_DURATION_S
        self.flight_mode = "launch"

    def glide_to_dock(self) -> None:
        """Begin a swift 0.16s curved return glide back into the exact dock slot."""
        tx, ty = self.dock_x, self.dock_y
        dx = tx - self.x
        dy = ty - self.y
        dist = math.hypot(dx, dy)
        if dist < 4.0:
            self.snap_to_dock(with_shimmer=True)
            return

        nx, ny = -dy / dist, dx / dist
        bow = -self.lane_curvature * min(dist, 520.0) * 0.65

        self.p0 = (self.x, self.y)
        self.p1 = (
            self.x + dx * 0.30 + nx * bow,
            self.y + dy * 0.30 + ny * bow,
        )
        self.p2 = (
            tx - min(dist * 0.26, 130.0),
            ty + bow * 0.30,
        )
        self.p3 = (tx, ty)
        self.target_x = tx
        self.target_y = ty
        self.flight_t = 0.0
        self.flight_dur = RETURN_DURATION_S
        self.flight_mode = "return"
        self.state = CursorState.RETURNING

    def snap_to_dock(self, *, with_shimmer: bool = False) -> None:
        """Immediately seat this cursor in its dock slot (0ms)."""
        self.x = self.dock_x
        self.y = self.dock_y
        self.target_x = self.dock_x
        self.target_y = self.dock_y
        self.vx = 0.0
        self.vy = 0.0
        self.flight_mode = "none"
        self.state = CursorState.DOCKED
        self.opacity = 0.0
        self.tilt_deg = 0.0
        self.scale = 1.0
        self.click_pulse_t = -1.0
        self.shimmer_t = 0.0 if with_shimmer else -1.0
        self.trail.clear()

    def set_spring_target(self, tx: float, ty: float) -> None:
        """Update in-flight target for critically damped spring tracking."""
        self.target_x = tx
        self.target_y = ty
        if self.flight_mode == "launch":
            self.p3 = (tx, ty)

    def trigger_click(self) -> ClickRipple:
        """Trigger tactile scale micro-pulse and spawn a crisp 200ms click ripple."""
        self.click_pulse_t = 0.0
        return ClickRipple(
            x=self.x,
            y=self.y,
            color_hex=self.color_hex,
            duration_s=CLICK_RIPPLE_DURATION_S,
        )

    def step(self, dt: float, *, animate_breathing: bool = False) -> bool:
        """Advance kinematics by `dt` seconds. Returns True if still animating."""
        dt = max(1e-4, min(dt, 0.05))
        prev_x, prev_y = self.x, self.y
        animating = False

        if self.flight_mode in ("launch", "return"):
            animating = True
            self.flight_t += dt
            u = min(1.0, self.flight_t / max(self.flight_dur, 1e-3))
            s = ease_out_expo(u) if self.flight_mode == "launch" else smootherstep_quint(u)
            omt = 1.0 - s

            x = (
                (omt ** 3) * self.p0[0]
                + 3.0 * (omt ** 2) * s * self.p1[0]
                + 3.0 * omt * (s ** 2) * self.p2[0]
                + (s ** 3) * self.p3[0]
            )
            y = (
                (omt ** 3) * self.p0[1]
                + 3.0 * (omt ** 2) * s * self.p1[1]
                + 3.0 * omt * (s ** 2) * self.p2[1]
                + (s ** 3) * self.p3[1]
            )
            self.vx = (x - prev_x) / dt
            self.vy = (y - prev_y) / dt
            self.x, self.y = x, y

            if self.flight_mode == "return":
                self.opacity = max(0.0, 1.0 - max(0.0, (u - 0.72) / 0.28))
            else:
                self.opacity = min(1.0, u / 0.14) if u < 0.14 else 1.0

            if u >= 1.0:
                finished_mode = self.flight_mode
                self.flight_mode = "none"
                self.x, self.y = self.p3
                if finished_mode == "return":
                    self.vx = 0.0
                    self.vy = 0.0
                    self.state = CursorState.DOCKED
                    self.opacity = 0.0
                    self.shimmer_t = 0.0
                    self.trail.clear()
                else:
                    self.opacity = 1.0
                    if self.state == CursorState.LAUNCHING:
                        self.state = CursorState.MOVING

        elif self.state in ACTIVE_OVERLAY_STATES:
            # Exact closed-form critically damped spring (omega = 54.0, zeta = 1.0)
            omega = self.spring_omega
            exp_term = math.exp(-omega * dt)

            dx = self.x - self.target_x
            dy = self.y - self.target_y
            new_x = self.target_x + exp_term * (dx * (1.0 + omega * dt) + self.vx * dt)
            new_vx = exp_term * (self.vx * (1.0 - omega * dt) - (omega * omega) * dx * dt)
            new_y = self.target_y + exp_term * (dy * (1.0 + omega * dt) + self.vy * dt)
            new_vy = exp_term * (self.vy * (1.0 - omega * dt) - (omega * omega) * dy * dt)

            self.x, self.vx = new_x, new_vx
            self.y, self.vy = new_y, new_vy
            self.opacity = 1.0

            if (
                math.hypot(self.x - self.target_x, self.y - self.target_y) > 0.35
                or math.hypot(self.vx, self.vy) > 6.0
            ):
                animating = True
            else:
                self.x, self.y = self.target_x, self.target_y
                self.vx, self.vy = 0.0, 0.0

        # Velocity-coupled crisp tilt
        target_tilt = (
            max(-12.0, min(12.0, self.vx * 0.0045)) if self.is_visible_on_overlay else 0.0
        )
        self.tilt_deg += (target_tilt - self.tilt_deg) * (1.0 - math.exp(-26.0 * dt))
        if abs(self.tilt_deg) > 0.15:
            animating = True
        else:
            self.tilt_deg = 0.0

        # Crisp 140ms click scale micro-pulse
        if self.click_pulse_t >= 0.0:
            self.click_pulse_t += dt / 0.14
            if self.click_pulse_t >= 1.0:
                self.click_pulse_t = -1.0
                self.scale = 1.0
            else:
                t = self.click_pulse_t
                if t < 0.35:
                    self.scale = 1.0 - 0.15 * math.sin((t / 0.35) * (math.pi * 0.5))
                else:
                    rem = (t - 0.35) / 0.65
                    self.scale = 0.85 + 0.15 * (1.0 - (1.0 - rem) ** 3)
                animating = True
        else:
            self.scale = 1.0

        # Subtle dock landing settle shimmer (260ms)
        if self.shimmer_t >= 0.0:
            self.shimmer_t += dt / 0.26
            if self.shimmer_t >= 1.0:
                self.shimmer_t = -1.0
            else:
                animating = True

        # Gentle sinusoidal breathing while docked
        if self.is_resting_in_dock and animate_breathing:
            self.breath_phase = (self.breath_phase + dt * (2.0 * math.pi / 2.6)) % (2.0 * math.pi)

        # Short crisp motion trail (0.11s lifetime)
        speed = math.hypot(self.vx, self.vy)
        if self.is_visible_on_overlay and speed > 140.0:
            self._trail_accum_s += dt
            if self._trail_accum_s >= 0.012:
                self._trail_accum_s = 0.0
                self.trail.append((self.x, self.y, 0.0))
                if len(self.trail) > 9:
                    self.trail = self.trail[-9:]

        if self.trail:
            aged: list[tuple[float, float, float]] = []
            for tx_pt, ty_pt, age in self.trail:
                new_age = age + dt
                if new_age < 0.11:
                    aged.append((tx_pt, ty_pt, new_age))
            self.trail = aged
            if self.trail:
                animating = True

        return animating


class CursorPhysicsEngine:
    """Coordinates 60fps Skydive physics, dock-slot arcs, ripples, and trails."""

    def __init__(self) -> None:
        self._cursors: dict[str, CursorVisualState] = {}
        self._ripples: list[ClickRipple] = []
        self._kill_flash_t: float = -1.0  # -1 inactive, 0..1 active

    @property
    def cursors(self) -> dict[str, CursorVisualState]:
        return self._cursors

    @property
    def ripples(self) -> list[ClickRipple]:
        return self._ripples

    @property
    def kill_flash_progress(self) -> float:
        return self._kill_flash_t

    def has_active_cursors(self) -> bool:
        return any(c.is_visible_on_overlay for c in self._cursors.values())

    def sync_snapshots(
        self,
        snapshots: list[CursorSnapshot],
        slot_pos_fn: Callable[[int], tuple[float, float]] | None = None,
    ) -> None:
        """Reconcile incoming CursorSnapshot list with live 60fps visual states."""
        seen_ids: set[str] = set()

        for idx, snap in enumerate(snapshots):
            seen_ids.add(snap.id)
            dock_slot = snap.dock_slot
            if slot_pos_fn is not None:
                dock_x, dock_y = slot_pos_fn(dock_slot)
            else:
                dock_x, dock_y = snap.x, snap.y

            vis = self._cursors.get(snap.id)
            if vis is None:
                curvature = _LANE_CURVATURES[dock_slot % len(_LANE_CURVATURES)]
                color = snap.color_hex or CURSOR_PALETTE[dock_slot % len(CURSOR_PALETTE)]
                vis = CursorVisualState(
                    cursor_id=snap.id,
                    name=snap.name,
                    role=snap.role,
                    color_hex=color,
                    dock_slot=dock_slot,
                    status_text=snap.status_text,
                    state=CursorState.DOCKED,
                    dock_x=float(dock_x),
                    dock_y=float(dock_y),
                    x=float(dock_x),
                    y=float(dock_y),
                    target_x=float(dock_x),
                    target_y=float(dock_y),
                    lane_curvature=curvature,
                    breath_phase=(idx * 0.85) % (2.0 * math.pi),
                )
                self._cursors[snap.id] = vis

            vis.name = snap.name
            vis.role = snap.role
            vis.color_hex = snap.color_hex or vis.color_hex
            vis.dock_slot = dock_slot
            vis.status_text = snap.status_text
            vis.dock_x = float(dock_x)
            vis.dock_y = float(dock_y)

            dest_x = float(snap.target_x if (snap.target_x or snap.target_y) else snap.x)
            dest_y = float(snap.target_y if (snap.target_x or snap.target_y) else snap.y)
            if dest_x == 0.0 and dest_y == 0.0 and (snap.x or snap.y):
                dest_x, dest_y = float(snap.x), float(snap.y)

            prev_state = vis.state
            new_state = snap.state

            if new_state in ACTIVE_OVERLAY_STATES:
                if vis.is_resting_in_dock or vis.flight_mode == "return":
                    vis.state = new_state
                    vis.launch_from_dock(dest_x, dest_y)
                else:
                    vis.state = new_state
                    vis.set_spring_target(dest_x, dest_y)
            elif new_state == CursorState.RETURNING:
                if vis.flight_mode != "return" and not vis.is_resting_in_dock:
                    vis.glide_to_dock()
            elif new_state == CursorState.DOCKED:
                if prev_state != CursorState.DOCKED and vis.flight_mode != "return":
                    vis.glide_to_dock()
                elif vis.is_resting_in_dock:
                    vis.x, vis.y = vis.dock_x, vis.dock_y
                    vis.target_x, vis.target_y = vis.dock_x, vis.dock_y

            new_click = (snap.is_clicking and not vis.was_clicking) or (
                snap.ripple_ts > 0.0 and snap.ripple_ts > vis.last_ripple_ts
            )
            if new_click and vis.is_visible_on_overlay:
                vis.last_ripple_ts = max(vis.last_ripple_ts, snap.ripple_ts)
                ripple = vis.trigger_click()
                if snap.x or snap.y:
                    ripple.x = float(snap.x)
                    ripple.y = float(snap.y)
                self._ripples.append(ripple)
            vis.was_clicking = snap.is_clicking

        for cid, vis in list(self._cursors.items()):
            if cid not in seen_ids:
                if vis.is_resting_in_dock and vis.shimmer_t < 0.0:
                    del self._cursors[cid]
                elif vis.flight_mode != "return":
                    vis.glide_to_dock()

    def return_all_to_dock(self) -> None:
        """Swiftly glide every active cursor back into its dock slot (0.16s)."""
        for vis in self._cursors.values():
            if not vis.is_resting_in_dock:
                vis.glide_to_dock()

    def snap_all_to_dock(self) -> None:
        """Immediately seat every cursor in its dock slot and clear transient effects."""
        for vis in self._cursors.values():
            vis.snap_to_dock(with_shimmer=False)
        self._ripples.clear()
        self._kill_flash_t = -1.0

    def trigger_kill_flash(self) -> None:
        """Trigger a crisp 180ms crimson emergency-stop pulse and swift dock recall."""
        self._kill_flash_t = 0.0
        self.return_all_to_dock()

    def step(self, dt: float, *, animate_breathing: bool = False) -> bool:
        """Advance all cursor physics, ripples, and flash by `dt` seconds."""
        dt = max(1e-4, min(dt, 0.05))
        needs_frame = False

        for vis in self._cursors.values():
            if vis.step(dt, animate_breathing=animate_breathing):
                needs_frame = True

        if self._ripples:
            self._ripples = [r for r in self._ripples if r.step(dt)]
            if self._ripples:
                needs_frame = True

        if self._kill_flash_t >= 0.0:
            self._kill_flash_t += dt / 0.18
            if self._kill_flash_t >= 1.0:
                self._kill_flash_t = -1.0
            else:
                needs_frame = True

        return needs_frame


__all__ = [
    "ACTIVE_OVERLAY_STATES",
    "CLICK_RIPPLE_DURATION_S",
    "LAUNCH_DURATION_S",
    "RETURN_DURATION_S",
    "SPRING_OMEGA",
    "ClickRipple",
    "CursorPhysicsEngine",
    "CursorVisualState",
    "ease_out_expo",
    "ease_out_quint",
    "smootherstep_quint",
]
