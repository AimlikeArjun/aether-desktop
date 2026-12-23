"""60fps multi-cursor flight physics: cubic Bézier dock arcs & critically damped springs.

Implements Aether's signature two-phase liquid motion:
1. Dock Launch / Return: Curved cubic Bézier arcs swooping tangentially out of (or
   back into) the exact pixel slot of the right-side liquid glass dock, with distinct
   per-lane curvature signs so parallel cursors fan out cleanly without colliding.
2. In-flight Motion & Lock-On: Exact closed-form critically damped spring (`zeta = 1.0`,
   unconditionally stable for any frame delta `dt`) for silky continuous target updates.
3. Tactile Micro-Animations: Click scale pulse + expanding translucent ripple ring,
   velocity-coupled cursor tilt, faint curved motion trail, liquid dock-landing shimmer,
   and gentle sinusoidal breathing glow while resting in the dock.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field
from typing import Callable

from aether.models import CURSOR_PALETTE, CursorRole, CursorSnapshot, CursorState

# Alternating perpendicular curvature lanes so parallel cursors fan cleanly
_LANE_CURVATURES: tuple[float, ...] = (
    0.16,
    -0.16,
    0.22,
    -0.22,
    0.12,
    -0.12,
    0.26,
    -0.26,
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


def ease_out_quint(u: float) -> float:
    """Fast, silky launch deceleration: 1 - (1 - u)^5."""
    t = max(0.0, min(1.0, u))
    inv = 1.0 - t
    return 1.0 - inv * inv * inv * inv * inv


def smootherstep_quint(u: float) -> float:
    """C2-continuous quintic smootherstep: u^3 * (u * (6u - 15) + 10)."""
    t = max(0.0, min(1.0, u))
    return t * t * t * (t * (6.0 * t - 15.0) + 10.0)


@dataclass
class ClickRipple:
    """Expanding soft translucent ripple ring emitted at a click coordinate."""

    x: float
    y: float
    color_hex: str
    progress: float = 0.0  # 0.0 -> 1.0 over duration_s
    duration_s: float = 0.28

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
    lane_curvature: float = 0.16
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
    flight_dur: float = 0.36

    # Short fading motion trail: list of (x, y, age_s)
    trail: list[tuple[float, float, float]] = field(default_factory=list)
    _trail_accum_s: float = 0.0

    # Critically damped spring natural angular frequency (zeta = 1.0)
    spring_omega: float = 22.0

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
        """Gentle sinusoidal glow intensity in [0.68, 1.0] while docked."""
        return 0.84 + 0.16 * math.sin(self.breath_phase)

    def launch_from_dock(self, tx: float, ty: float) -> None:
        """Begin a curved cubic Bézier arc out of the right-side dock slot."""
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
        bow = self.lane_curvature * min(dist, 700.0)

        self.p0 = (start_x, start_y)
        # Sweep smoothly leftward out of the vertical right-edge dock capsule
        self.p1 = (
            start_x - min(dist * 0.30, 175.0),
            start_y + bow * 0.48,
        )
        self.p2 = (
            start_x + dx * 0.72 + nx * bow * 0.65,
            start_y + dy * 0.72 + ny * bow * 0.65,
        )
        self.p3 = (tx, ty)
        self.flight_t = 0.0
        self.flight_dur = max(0.24, min(0.54, 0.22 + 0.00018 * dist))
        self.flight_mode = "launch"

    def glide_to_dock(self) -> None:
        """Begin a smooth return arc gliding back into the exact dock slot."""
        tx, ty = self.dock_x, self.dock_y
        dx = tx - self.x
        dy = ty - self.y
        dist = math.hypot(dx, dy)
        if dist < 4.0:
            self.x, self.y = tx, ty
            self.vx = 0.0
            self.vy = 0.0
            self.flight_mode = "none"
            self.state = CursorState.DOCKED
            self.shimmer_t = 0.0
            self.trail.clear()
            return

        nx, ny = -dy / dist, dx / dist
        bow = -self.lane_curvature * min(dist, 640.0) * 0.75

        self.p0 = (self.x, self.y)
        self.p1 = (
            self.x + dx * 0.30 + nx * bow,
            self.y + dy * 0.30 + ny * bow,
        )
        # Approach the right-side dock smoothly from the left
        self.p2 = (
            tx - min(dist * 0.28, 150.0),
            ty + bow * 0.35,
        )
        self.p3 = (tx, ty)
        self.target_x = tx
        self.target_y = ty
        self.flight_t = 0.0
        self.flight_dur = max(0.24, min(0.50, 0.20 + 0.00017 * dist))
        self.flight_mode = "return"
        self.state = CursorState.RETURNING

    def set_spring_target(self, tx: float, ty: float) -> None:
        """Update in-flight target for critically damped spring tracking."""
        self.target_x = tx
        self.target_y = ty
        if self.flight_mode == "launch":
            # Redirect endpoint smoothly while preserving current Bezier arc
            self.p3 = (tx, ty)

    def trigger_click(self) -> ClickRipple:
        """Trigger tactile scale micro-pulse and spawn an expanding click ripple."""
        self.click_pulse_t = 0.0
        return ClickRipple(x=self.x, y=self.y, color_hex=self.color_hex)

    def step(self, dt: float, *, animate_breathing: bool = False) -> bool:
        """Advance kinematics by `dt` seconds. Returns True if still animating."""
        dt = max(1e-4, min(dt, 0.05))
        prev_x, prev_y = self.x, self.y
        animating = False

        if self.flight_mode in ("launch", "return"):
            animating = True
            self.flight_t += dt
            u = min(1.0, self.flight_t / max(self.flight_dur, 1e-3))
            s = ease_out_quint(u) if self.flight_mode == "launch" else smootherstep_quint(u)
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
                self.opacity = min(1.0, u / 0.16) if u < 0.16 else 1.0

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
            # Exact closed-form critically damped spring (zeta = 1.0)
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

            if math.hypot(self.x - self.target_x, self.y - self.target_y) > 0.35 or math.hypot(self.vx, self.vy) > 4.0:
                animating = True
            else:
                self.x, self.y = self.target_x, self.target_y
                self.vx, self.vy = 0.0, 0.0

        # Velocity-coupled subtle tilt
        target_tilt = max(-14.0, min(14.0, self.vx * 0.0075)) if self.is_visible_on_overlay else 0.0
        self.tilt_deg += (target_tilt - self.tilt_deg) * (1.0 - math.exp(-16.0 * dt))
        if abs(self.tilt_deg) > 0.15:
            animating = True

        # Click scale micro-pulse (1.0 -> 0.84 -> 1.05 -> 1.0 over 200ms)
        if self.click_pulse_t >= 0.0:
            self.click_pulse_t += dt / 0.20
            if self.click_pulse_t >= 1.0:
                self.click_pulse_t = -1.0
                self.scale = 1.0
            else:
                t = self.click_pulse_t
                if t < 0.35:
                    self.scale = 1.0 - 0.16 * math.sin((t / 0.35) * (math.pi * 0.5))
                else:
                    rem = (t - 0.35) / 0.65
                    self.scale = 0.84 + 0.16 * (1.0 - (1.0 - rem) ** 3) + 0.04 * math.sin(rem * math.pi)
                animating = True
        else:
            self.scale = 1.0

        # Dock landing liquid shimmer (450ms)
        if self.shimmer_t >= 0.0:
            self.shimmer_t += dt / 0.45
            if self.shimmer_t >= 1.0:
                self.shimmer_t = -1.0
            else:
                animating = True

        # Gentle sinusoidal breathing while docked
        if self.is_resting_in_dock and animate_breathing:
            self.breath_phase = (self.breath_phase + dt * (2.0 * math.pi / 2.6)) % (2.0 * math.pi)

        # Motion trail sampling & aging (short translucent whisper when moving fast)
        speed = math.hypot(self.vx, self.vy)
        if self.is_visible_on_overlay and speed > 90.0:
            self._trail_accum_s += dt
            if self._trail_accum_s >= 0.014:
                self._trail_accum_s = 0.0
                self.trail.append((self.x, self.y, 0.0))
                if len(self.trail) > 14:
                    self.trail = self.trail[-14:]

        if self.trail:
            aged: list[tuple[float, float, float]] = []
            for tx_pt, ty_pt, age in self.trail:
                new_age = age + dt
                if new_age < 0.22:
                    aged.append((tx_pt, ty_pt, new_age))
            self.trail = aged
            if self.trail:
                animating = True

        return animating


class CursorPhysicsEngine:
    """Coordinates 60fps physics, dock-slot arcs, ripples, and trails for all cursors."""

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

            # Always refresh metadata & exact dock slot coordinates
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

            # Handle state transitions with liquid Bézier launch & return arcs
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

            # Trigger click micro-pulse + ripple on new click edge or timestamp advance
            new_click = (snap.is_clicking and not vis.was_clicking) or (
                snap.ripple_ts > 0.0 and snap.ripple_ts > vis.last_ripple_ts
            )
            if new_click and vis.is_visible_on_overlay:
                vis.last_ripple_ts = max(vis.last_ripple_ts, snap.ripple_ts)
                ripple = vis.trigger_click()
                # Anchor ripple at snapshot click coordinate if provided
                if snap.x or snap.y:
                    ripple.x = float(snap.x)
                    ripple.y = float(snap.y)
                self._ripples.append(ripple)
            vis.was_clicking = snap.is_clicking

        # Gracefully return any removed active cursors back to their dock slot
        for cid, vis in list(self._cursors.items()):
            if cid not in seen_ids:
                if vis.is_resting_in_dock and vis.shimmer_t < 0.0:
                    del self._cursors[cid]
                elif vis.flight_mode != "return":
                    vis.glide_to_dock()

    def return_all_to_dock(self) -> None:
        """Immediately abort all flights and glide every active cursor back to its dock slot."""
        for vis in self._cursors.values():
            if not vis.is_resting_in_dock:
                vis.glide_to_dock()

    def trigger_kill_flash(self) -> None:
        """Trigger a crisp 220ms crimson emergency-stop visual pulse and dock recall."""
        self._kill_flash_t = 0.0
        self.return_all_to_dock()

    def step(self, dt: float, *, animate_breathing: bool = False) -> bool:
        """Advance all cursor physics, ripples, and flash by `dt` seconds.

        Returns True if another 60fps repaint frame is needed (False -> 0% idle CPU).
        """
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
            self._kill_flash_t += dt / 0.22
            if self._kill_flash_t >= 1.0:
                self._kill_flash_t = -1.0
            else:
                needs_frame = True

        return needs_frame


__all__ = [
    "ACTIVE_OVERLAY_STATES",
    "ClickRipple",
    "CursorPhysicsEngine",
    "CursorVisualState",
    "ease_out_quint",
    "smootherstep_quint",
]
