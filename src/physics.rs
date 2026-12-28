//! 120fps Higgsfield & Skydive-grade multi-cursor choreography & Liquid Glass physics engine.
//!
//! Engineered for zero-allocation 120Hz frame stepping and instant idle sleep across v4.0's 3 modes:
//! - **`OperatingMode::Skydive` (Default — 1 Ultra-Fast Cursor)**: Crisp `0.075s` (`75ms`)
//!   Freefall-inspired upward-arc Bézier launch with overlapping actuation (`>= 58%` progress),
//!   `omega = 74.0` critically damped spring, and `0.095s` (`95ms`) dock return.
//! - **`OperatingMode::Burst` (`2..=8` Parallel Cursors)**: Ultra-rapid `0.065s` (`65ms`)
//!   staggered multi-cursor launches (`10ms` ripple per slot) with `omega = 72.0`.
//! - **`OperatingMode::Team` (`2..=6` Specialist Cursors)**: Clean `0.110s` (`110ms`)
//!   role-differentiated flight corridors (`Navigator`, `Specialist`, `Worker`, `Auditor`).
//! - **Live Voice & Thinking Cues**: `listening_rms` (`0.0..=1.0`) for concentric mic-level glass
//!   rings and `thinking_shimmer` (`1.10s` diagonal shimmer sweep) while planning.
//! - **Silky Tapered Motion Trail**: Fixed 14-point ring buffer with smooth alpha & width decay.
//! - **Dual-Ring Liquid Click Shockwave**: Crisp `180ms` dual-wave pulse + pointer micro-compress.
//! - **Instant Idle Sleep (`has_active_motion()`)**: Signals the Win32 fullscreen overlay to call
//!   `SW_HIDE` immediately when idle (`0%` CPU, `100%` native click/scroll pass-through).

use std::f32::consts::TAU;
use std::sync::{Arc, Mutex};

use crate::protocol::{
    parse_hex_rgba, slot_color_hex, AnnotationMark, CursorRole, CursorState, CursorVisual,
    OperatingMode, PaceMode, RippleVisual, TrailPoint, MAX_CURSORS,
};

/// Target overlay refresh rate on Windows 11 (`120 Hz`).
pub const TARGET_FPS: u32 = 120;

/// Nominal 120fps timestep (`~8.333 ms`).
pub const FRAME_DT_120HZ: f32 = 1.0 / 120.0;

/// Exact capacity of each cursor's zero-allocation motion trail ring buffer.
pub const TRAIL_CAPACITY: usize = 14;

/// Maximum lifetime (seconds) of a trail point before fading completely when stationary.
pub const TRAIL_MAX_AGE_S: f32 = 0.140;

/// Minimum Euclidean displacement (px) required to push a new sample into the trail ring.
pub const TRAIL_MIN_SAMPLE_DIST_PX: f32 = 1.75;

/// Head stroke width (px) at the cursor tip of the tapered glowing trail.
pub const TRAIL_HEAD_WIDTH_PX: f32 = 5.6;

/// Tail stroke width (px) at the oldest tip of the tapered glowing trail.
pub const TRAIL_TAIL_WIDTH_PX: f32 = 0.75;

/// Duration (`180ms`) of the dual-ring liquid click shockwave.
pub const CLICK_SHOCKWAVE_DURATION_S: f32 = 0.180;

/// Duration (`130ms`) of the tactile pointer click squish & rebound.
pub const CLICK_PULSE_DURATION_S: f32 = 0.130;

/// Default v3.0 duration (`0.12s`) of the rapid return-to-dock cubic Bézier arc.
pub const RETURN_ARC_DURATION_S: f32 = 0.120;

/// Duration (`240ms`) of the dock slot glass landing shimmer after a cursor docks.
pub const DOCK_SHIMMER_DURATION_S: f32 = 0.240;

/// Maximum subtle velocity-driven banking angle in degrees.
pub const MAX_VELOCITY_TILT_DEG: f32 = 14.5;

/// `Skydive` 1-cursor upward-arc Bézier launch duration (`75ms`).
pub const SKYDIVE_LAUNCH_DURATION_S: f32 = 0.075;

/// `Skydive` 1-cursor critically damped spring frequency (`74.0 rad/s`).
pub const SKYDIVE_SPRING_OMEGA: f32 = 74.0;

/// `Skydive` 1-cursor return-to-dock duration (`95ms`).
pub const SKYDIVE_RETURN_DURATION_S: f32 = 0.095;

/// Normalized launch fraction (`58%`) at which `Skydive`/`Burst` overlapping actuation fires.
pub const SKYDIVE_ACTUATION_OVERLAP_RATIO: f32 = 0.58;

/// `Burst` multi-cursor ultra-rapid launch duration (`65ms`).
pub const BURST_LAUNCH_DURATION_S: f32 = 0.065;

/// `Burst` per-slot launch ripple stagger (`10ms` per slot).
pub const BURST_SLOT_STAGGER_S: f32 = 0.010;

/// `Team` coordinated specialist launch duration (`110ms`).
pub const TEAM_LAUNCH_DURATION_S: f32 = 0.110;

/// Freefall-inspired `1.10s` cycle period for the diagonal glass thinking shimmer band.
pub const THINKING_SHIMMER_PERIOD_S: f32 = 1.100;

/// Alternating perpendicular curvature coefficients so 6 parallel cursors fan cleanly.
const LANE_CURVATURES: [f32; MAX_CURSORS] = [0.16, -0.16, 0.22, -0.22, 0.11, -0.11];

// ---------------------------------------------------------------------------
// Mathematical Curves & Closed-Form Spring Solver
// ---------------------------------------------------------------------------

/// Normalized exponential ease-out on `[0.0, 1.0]` (`f(0.0) == 0.0`, `f(1.0) == 1.0`).
#[inline]
pub fn ease_out_expo(u: f32) -> f32 {
    let t = u.clamp(0.0, 1.0);
    if t <= 0.0 {
        0.0
    } else if t >= 1.0 {
        1.0
    } else {
        let denom = 1.0 - 2.0_f32.powf(-10.0);
        (1.0 - 2.0_f32.powf(-10.0 * t)) / denom
    }
}

/// Time-derivative `ds/du` of `ease_out_expo(u)` for continuous Bézier velocity handoff.
#[inline]
fn ease_out_expo_deriv(u: f32) -> f32 {
    let t = u.clamp(0.0, 1.0);
    let denom = 1.0 - 2.0_f32.powf(-10.0);
    (10.0 * std::f32::consts::LN_2 * 2.0_f32.powf(-10.0 * t)) / denom
}

/// Fast quartic deceleration ease-out (`1 - (1 - u)^4`) used for crisp dock snap-in.
#[inline]
pub fn ease_out_quart(u: f32) -> f32 {
    let t = u.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv * inv
}

/// Evaluate a 2D cubic Bézier curve at parameter `s` in `[0.0, 1.0]`.
#[inline]
pub fn eval_cubic_bezier(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    s: f32,
) -> (f32, f32) {
    let u = 1.0 - s;
    let u2 = u * u;
    let s2 = s * s;
    let w0 = u2 * u;
    let w1 = 3.0 * u2 * s;
    let w2 = 3.0 * u * s2;
    let w3 = s2 * s;
    (
        w0 * p0.0 + w1 * p1.0 + w2 * p2.0 + w3 * p3.0,
        w0 * p0.1 + w1 * p1.1 + w2 * p2.1 + w3 * p3.1,
    )
}

/// Evaluate `dB(s)/ds` of a 2D cubic Bézier curve at parameter `s`.
#[inline]
fn eval_cubic_bezier_tangent(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    s: f32,
) -> (f32, f32) {
    let u = 1.0 - s;
    let a = 3.0 * u * u;
    let b = 6.0 * u * s;
    let c = 3.0 * s * s;
    (
        a * (p1.0 - p0.0) + b * (p2.0 - p1.0) + c * (p3.0 - p2.0),
        a * (p1.1 - p0.1) + b * (p2.1 - p1.1) + c * (p3.1 - p2.1),
    )
}

/// Exact analytical step of a 1D critically damped harmonic spring (`zeta = 1.0`).
///
/// Solves `x'' + 2*omega*x' + omega^2*(x - target) = 0` in closed form:
/// unconditionally stable for arbitrary `dt > 0` with zero overshoot.
#[inline]
pub fn step_critically_damped_1d(pos: f32, vel: f32, target: f32, omega: f32, dt: f32) -> (f32, f32) {
    if dt <= 0.0 {
        return (pos, vel);
    }
    let d0 = pos - target;
    let exp_term = (-omega * dt).exp();
    let c = vel + omega * d0;
    let d1 = (d0 + c * dt) * exp_term;
    let v1 = (vel - c * omega * dt) * exp_term;
    (target + d1, v1)
}

// ---------------------------------------------------------------------------
// Fixed 14-Point Zero-Allocation Motion Trail Ring Buffer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct RawTrailSample {
    x: f32,
    y: f32,
    age_s: f32,
}

/// Fixed-capacity (`14` sample) ring buffer storing recent cursor motion points.
#[derive(Debug, Clone)]
pub struct TrailRingBuffer {
    buf: [RawTrailSample; TRAIL_CAPACITY],
    /// Index of the oldest active element (`tail`).
    start: usize,
    /// Number of active samples (`0..=TRAIL_CAPACITY`).
    len: usize,
}

impl Default for TrailRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl TrailRingBuffer {
    pub const fn new() -> Self {
        Self {
            buf: [RawTrailSample {
                x: 0.0,
                y: 0.0,
                age_s: 0.0,
            }; TRAIL_CAPACITY],
            start: 0,
            len: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
    }

    /// Push a new sample at the head of the ring buffer if displaced by `>= min_dist_px`.
    pub fn push_if_moved(&mut self, x: f32, y: f32, min_dist_px: f32) {
        if self.len > 0 {
            let newest_idx = (self.start + self.len - 1) % TRAIL_CAPACITY;
            let prev = self.buf[newest_idx];
            let dist = (x - prev.x).hypot(y - prev.y);
            if dist < min_dist_px {
                return;
            }
        }
        self.push_raw(x, y);
    }

    /// Unconditionally push `(x, y)` with `age_s = 0.0`, overwriting oldest if full (`14`).
    pub fn push_raw(&mut self, x: f32, y: f32) {
        let sample = RawTrailSample { x, y, age_s: 0.0 };
        if self.len < TRAIL_CAPACITY {
            let idx = (self.start + self.len) % TRAIL_CAPACITY;
            self.buf[idx] = sample;
            self.len += 1;
        } else {
            self.buf[self.start] = sample;
            self.start = (self.start + 1) % TRAIL_CAPACITY;
        }
    }

    /// Advance ages by `dt` and evict expired tail samples older than `max_age_s`.
    pub fn age_and_prune(&mut self, dt: f32, max_age_s: f32) {
        for i in 0..self.len {
            let idx = (self.start + i) % TRAIL_CAPACITY;
            self.buf[idx].age_s += dt;
        }
        while self.len > 0 {
            let oldest = self.buf[self.start];
            if oldest.age_s >= max_age_s {
                self.start = (self.start + 1) % TRAIL_CAPACITY;
                self.len -= 1;
            } else {
                break;
            }
        }
    }

    /// Export active samples ordered from oldest tail (`0`) to newest head (`len - 1`)
    /// with smooth tapered `alpha` and `width` decay.
    pub fn export_points(&self) -> Vec<TrailPoint> {
        if self.len == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(self.len);
        let denom = self.len as f32;
        for i in 0..self.len {
            let idx = (self.start + i) % TRAIL_CAPACITY;
            let s = self.buf[idx];
            // Rank factor in (0, 1]: smallest at oldest tail (i=0), 1.0 at newest head (i=len-1).
            let rank = (i + 1) as f32 / denom;
            let life = (1.0 - (s.age_s / TRAIL_MAX_AGE_S)).clamp(0.0, 1.0);
            let alpha = (0.76 * rank.powf(1.65) * life).clamp(0.0, 1.0);
            let taper = (rank.powf(1.25) * life.sqrt()).clamp(0.0, 1.0);
            let width =
                TRAIL_TAIL_WIDTH_PX + (TRAIL_HEAD_WIDTH_PX - TRAIL_TAIL_WIDTH_PX) * taper;
            out.push(TrailPoint {
                x: s.x,
                y: s.y,
                age_s: s.age_s,
                alpha,
                width,
            });
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Internal Flight, Shockwave & Annotation State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum FlightArc {
    None,
    Launch {
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        p3: (f32, f32),
        elapsed_s: f32,
        stagger_delay_s: f32,
        duration_s: f32,
    },
    Return {
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        p3: (f32, f32),
        elapsed_s: f32,
        duration_s: f32,
    },
}

#[derive(Debug, Clone, Copy)]
struct LaunchProfile {
    mode: Option<OperatingMode>,
    duration_s: f32,
    stagger_delay_s: f32,
}

#[derive(Debug, Clone)]
struct CursorSlotPhysics {
    slot: usize,
    id: String,
    name: String,
    role: CursorRole,
    color_hex: String,
    rgba: [u8; 4],
    state: CursorState,
    label: String,

    dock_x: f32,
    dock_y: f32,

    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    target_x: f32,
    target_y: f32,

    lane_curvature: f32,
    opacity: f32,
    scale: f32,
    tilt_deg: f32,
    breath_phase: f32,

    flight: FlightArc,
    /// `Some(elapsed_s)` during `130ms` click micro-pulse.
    click_pulse_elapsed_s: Option<f32>,
    /// `Some(elapsed_s)` during `240ms` dock glass landing shimmer.
    shimmer_elapsed_s: Option<f32>,

    trail: TrailRingBuffer,
}

impl CursorSlotPhysics {
    fn new(slot: usize, dock_x: f32, dock_y: f32) -> Self {
        let role = if slot == 0 {
            CursorRole::Navigator
        } else {
            CursorRole::Worker
        };
        let color_hex = slot_color_hex(slot).to_string();
        let rgba = parse_hex_rgba(&color_hex, 255);
        Self {
            slot,
            id: format!("cursor-{slot}"),
            name: role.default_name(slot),
            role,
            color_hex,
            rgba,
            state: CursorState::Docked,
            label: String::new(),
            dock_x,
            dock_y,
            x: dock_x,
            y: dock_y,
            vx: 0.0,
            vy: 0.0,
            target_x: dock_x,
            target_y: dock_y,
            lane_curvature: LANE_CURVATURES[slot % LANE_CURVATURES.len()],
            opacity: 0.0,
            scale: 1.0,
            tilt_deg: 0.0,
            breath_phase: (slot as f32) * 0.85,
            flight: FlightArc::None,
            click_pulse_elapsed_s: None,
            shimmer_elapsed_s: None,
            trail: TrailRingBuffer::new(),
        }
    }

    #[inline]
    fn is_active_on_overlay(&self) -> bool {
        !matches!(self.flight, FlightArc::None) || self.state.is_on_overlay()
    }

    #[inline]
    fn is_actuation_ready(&self, mode_physics_active: bool, mode: OperatingMode) -> bool {
        if matches!(self.state, CursorState::Docked | CursorState::Returning) {
            return false;
        }
        match self.flight {
            FlightArc::Launch {
                elapsed_s,
                stagger_delay_s,
                duration_s,
                ..
            } => {
                if mode_physics_active && mode.overlaps_actuation() {
                    let active_elapsed = (elapsed_s - stagger_delay_s).max(0.0);
                    (active_elapsed / duration_s.max(1e-4)) >= SKYDIVE_ACTUATION_OVERLAP_RATIO
                } else {
                    false
                }
            }
            FlightArc::Return { .. } => false,
            FlightArc::None => true,
        }
    }

    fn begin_launch_with_profile(&mut self, tx: f32, ty: f32, profile: LaunchProfile) {
        let sx = self.dock_x;
        let sy = self.dock_y;
        self.x = sx;
        self.y = sy;
        self.vx = 0.0;
        self.vy = 0.0;
        self.target_x = tx;
        self.target_y = ty;
        self.opacity = 1.0;
        self.scale = 1.0;
        self.tilt_deg = 0.0;
        self.shimmer_elapsed_s = None;
        self.trail.clear();
        self.trail.push_raw(sx, sy);

        let dx = tx - sx;
        let dy = ty - sy;
        let dist = dx.hypot(dy);
        let duration_s = profile.duration_s;

        if dist < 2.0 {
            self.x = tx;
            self.y = ty;
            self.state = CursorState::Moving;
            self.flight = FlightArc::None;
            return;
        }

        let p0 = (sx, sy);
        let p3 = (tx, ty);
        let (p1, p2) = match profile.mode {
            Some(OperatingMode::Skydive) => {
                // Freefall-inspired upward-arcing Skydive swoop (screen -Y is upward lift!)
                let lift = (dist * 0.20).clamp(22.0, 92.0);
                let c1 = (sx + dx * 0.28, sy + dy * 0.28 - lift);
                let c2 = (sx + dx * 0.72, sy + dy * 0.72 - lift * 0.82);
                (c1, c2)
            }
            Some(OperatingMode::Burst) => {
                // Wide alternating multi-cursor burst wave fan-out
                let (nx, ny) = (-dy / dist, dx / dist);
                let bow = self.lane_curvature * 1.18 * dist.min(640.0);
                let c1 = (
                    sx - (dist * 0.26).clamp(22.0, 155.0) + nx * bow * 0.52,
                    sy + ny * bow * 0.62,
                );
                let c2 = (
                    sx + dx * 0.72 + nx * bow * 0.68,
                    sy + dy * 0.72 + ny * bow * 0.68,
                );
                (c1, c2)
            }
            Some(OperatingMode::Team) => {
                // Role-differentiated specialist flight corridors for 2+ independent cursors
                let (nx, ny) = (-dy / dist, dx / dist);
                let role_coeff = match self.role {
                    CursorRole::Navigator => 0.20,
                    CursorRole::Specialist => -0.24,
                    CursorRole::Worker => {
                        if self.slot % 2 == 0 {
                            0.17
                        } else {
                            -0.17
                        }
                    }
                    CursorRole::Auditor => -0.13,
                };
                let vertical_bias = match self.role {
                    CursorRole::Navigator => -34.0,
                    CursorRole::Specialist => 32.0,
                    CursorRole::Worker => 18.0,
                    CursorRole::Auditor => -22.0,
                };
                let bow = role_coeff * dist.min(620.0);
                let c1 = (
                    sx - (dist * 0.27).clamp(24.0, 160.0) + nx * bow * 0.48,
                    sy + ny * bow * 0.54 + vertical_bias,
                );
                let c2 = (
                    sx + dx * 0.73 + nx * bow * 0.64,
                    sy + dy * 0.73 + ny * bow * 0.64 + vertical_bias * 0.55,
                );
                (c1, c2)
            }
            None => {
                // Classic v3.0 Higgsfield westward perpendicular bow
                let (nx, ny) = (-dy / dist, dx / dist);
                let bow = self.lane_curvature * dist.min(620.0);
                let c1 = (
                    sx - (dist * 0.28).clamp(24.0, 165.0) + nx * bow * 0.46,
                    sy + ny * bow * 0.56,
                );
                let c2 = (
                    sx + dx * 0.74 + nx * bow * 0.62,
                    sy + dy * 0.74 + ny * bow * 0.62,
                );
                (c1, c2)
            }
        };

        self.state = CursorState::Launching;
        self.flight = FlightArc::Launch {
            p0,
            p1,
            p2,
            p3,
            elapsed_s: 0.0,
            stagger_delay_s: profile.stagger_delay_s.max(0.0),
            duration_s,
        };
    }

    fn begin_return_to_dock(&mut self, return_duration_s: f32) {
        if matches!(self.state, CursorState::Docked) && matches!(self.flight, FlightArc::None) {
            return;
        }
        let tx = self.dock_x;
        let ty = self.dock_y;
        self.target_x = tx;
        self.target_y = ty;
        self.label.clear();

        let dx = tx - self.x;
        let dy = ty - self.y;
        let dist = dx.hypot(dy);
        if dist < 3.0 {
            self.finish_docking(true);
            return;
        }

        let (nx, ny) = (-dy / dist, dx / dist);
        let bow = -self.lane_curvature * dist.min(540.0) * 0.62;
        let p0 = (self.x, self.y);
        let p1 = (
            self.x + dx * 0.32 + nx * bow,
            self.y + dy * 0.32 + ny * bow,
        );
        let p2 = (
            tx - (dist * 0.26).clamp(18.0, 140.0),
            ty + bow * 0.32,
        );
        let p3 = (tx, ty);

        self.state = CursorState::Returning;
        self.flight = FlightArc::Return {
            p0,
            p1,
            p2,
            p3,
            elapsed_s: 0.0,
            duration_s: return_duration_s.max(0.02),
        };
    }

    fn finish_docking(&mut self, with_shimmer: bool) {
        self.x = self.dock_x;
        self.y = self.dock_y;
        self.target_x = self.dock_x;
        self.target_y = self.dock_y;
        self.vx = 0.0;
        self.vy = 0.0;
        self.tilt_deg = 0.0;
        self.scale = 1.0;
        self.opacity = 0.0;
        self.label.clear();
        self.flight = FlightArc::None;
        self.click_pulse_elapsed_s = None;
        self.state = CursorState::Docked;
        self.trail.clear();
        self.shimmer_elapsed_s = if with_shimmer { Some(0.0) } else { None };
    }

    fn step(&mut self, dt: f32, omega: f32) {
        // Gentle dock idle breathing phase
        self.breath_phase = (self.breath_phase + dt * 2.1) % TAU;

        // Advance 240ms dock landing shimmer if active
        if let Some(elapsed) = self.shimmer_elapsed_s {
            let next = elapsed + dt;
            if next >= DOCK_SHIMMER_DURATION_S {
                self.shimmer_elapsed_s = None;
            } else {
                self.shimmer_elapsed_s = Some(next);
            }
        }

        // Advance 130ms click tactile compression/rebound
        if let Some(elapsed) = self.click_pulse_elapsed_s {
            let next = elapsed + dt;
            if next >= CLICK_PULSE_DURATION_S {
                self.click_pulse_elapsed_s = None;
                self.scale = 1.0;
            } else {
                self.click_pulse_elapsed_s = Some(next);
                let p = (next / CLICK_PULSE_DURATION_S).clamp(0.0, 1.0);
                // Crisp dip down to 0.86 at p=0.28, smooth rebound to 1.0
                let dip = (p * std::f32::consts::PI).sin();
                self.scale = 1.0 - 0.14 * dip;
            }
        } else {
            self.scale = 1.0;
        }

        if !self.is_active_on_overlay() {
            return;
        }

        // Age existing trail samples
        self.trail.age_and_prune(dt, TRAIL_MAX_AGE_S);

        match self.flight {
            FlightArc::Launch {
                p0,
                p1,
                p2,
                p3: _,
                elapsed_s,
                stagger_delay_s,
                duration_s,
            } => {
                // Keep launch endpoint locked to latest target if updated mid-flight
                let p3 = (self.target_x, self.target_y);
                let next_elapsed = elapsed_s + dt;

                if next_elapsed <= stagger_delay_s {
                    // Coiled at dock slot awaiting staggered Burst wave release
                    self.x = p0.0;
                    self.y = p0.1;
                    self.vx = 0.0;
                    self.vy = 0.0;
                    self.opacity = 1.0;
                    self.flight = FlightArc::Launch {
                        p0,
                        p1,
                        p2,
                        p3,
                        elapsed_s: next_elapsed,
                        stagger_delay_s,
                        duration_s,
                    };
                    return;
                }

                let active_elapsed = next_elapsed - stagger_delay_s;
                let u = (active_elapsed / duration_s.max(1e-4)).clamp(0.0, 1.0);
                let s = ease_out_expo(u);
                let (bx, by) = eval_cubic_bezier(p0, p1, p2, p3, s);
                let (tx_ds, ty_ds) = eval_cubic_bezier_tangent(p0, p1, p2, p3, s);
                let ds_dt = ease_out_expo_deriv(u) / duration_s.max(1e-4);

                self.x = bx;
                self.y = by;
                self.vx = tx_ds * ds_dt;
                self.vy = ty_ds * ds_dt;
                self.opacity = 1.0;
                self.trail.push_if_moved(self.x, self.y, TRAIL_MIN_SAMPLE_DIST_PX);

                if active_elapsed >= duration_s {
                    self.x = p3.0;
                    self.y = p3.1;
                    self.flight = FlightArc::None;
                    if matches!(self.state, CursorState::Launching) {
                        self.state = CursorState::Moving;
                    }
                } else {
                    self.flight = FlightArc::Launch {
                        p0,
                        p1,
                        p2,
                        p3,
                        elapsed_s: next_elapsed,
                        stagger_delay_s,
                        duration_s,
                    };
                }
            }
            FlightArc::Return {
                p0,
                p1,
                p2,
                p3,
                elapsed_s,
                duration_s,
            } => {
                let next_elapsed = elapsed_s + dt;
                if next_elapsed >= duration_s {
                    self.finish_docking(true);
                    return;
                }
                let u = (next_elapsed / duration_s.max(1e-4)).clamp(0.0, 1.0);
                let s = ease_out_quart(u);
                let (bx, by) = eval_cubic_bezier(p0, p1, p2, p3, s);
                let prev_x = self.x;
                let prev_y = self.y;
                self.x = bx;
                self.y = by;
                if dt > 1e-6 {
                    self.vx = (bx - prev_x) / dt;
                    self.vy = (by - prev_y) / dt;
                }
                // Fade smoothly over final 25% of dock entry
                self.opacity = if u > 0.75 {
                    ((1.0 - u) / 0.25).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                self.trail.push_if_moved(self.x, self.y, TRAIL_MIN_SAMPLE_DIST_PX);
                self.flight = FlightArc::Return {
                    p0,
                    p1,
                    p2,
                    p3,
                    elapsed_s: next_elapsed,
                    duration_s,
                };
            }
            FlightArc::None => {
                let (nx, nvx) =
                    step_critically_damped_1d(self.x, self.vx, self.target_x, omega, dt);
                let (ny, nvy) =
                    step_critically_damped_1d(self.y, self.vy, self.target_y, omega, dt);

                let rem_dist = (nx - self.target_x).hypot(ny - self.target_y);
                let speed = nvx.hypot(nvy);
                if rem_dist < 0.20 && speed < 1.5 {
                    self.x = self.target_x;
                    self.y = self.target_y;
                    self.vx = 0.0;
                    self.vy = 0.0;
                } else {
                    self.x = nx;
                    self.y = ny;
                    self.vx = nvx;
                    self.vy = nvy;
                    self.trail.push_if_moved(self.x, self.y, TRAIL_MIN_SAMPLE_DIST_PX);
                }
                self.opacity = 1.0;
            }
        }

        // Subtle velocity-driven tilt with smooth exponential damping
        let desired_tilt = (self.vx * 0.0082 + self.vy * 0.0022)
            .clamp(-MAX_VELOCITY_TILT_DEG, MAX_VELOCITY_TILT_DEG);
        let tilt_blend = 1.0 - (-30.0 * dt).exp();
        self.tilt_deg += (desired_tilt - self.tilt_deg) * tilt_blend;
        if self.tilt_deg.abs() < 0.03 && self.vx.hypot(self.vy) < 2.0 {
            self.tilt_deg = 0.0;
        }
    }

    fn to_visual(
        &self,
        mode_physics_active: bool,
        mode: OperatingMode,
        engine_listening_rms: f32,
        engine_thinking_shimmer: bool,
        engine_thinking_phase: f32,
    ) -> CursorVisual {
        let shimmer_progress = self
            .shimmer_elapsed_s
            .map(|e| (e / DOCK_SHIMMER_DURATION_S).clamp(0.0, 1.0));
        let click_pulse_progress = self
            .click_pulse_elapsed_s
            .map(|e| (e / CLICK_PULSE_DURATION_S).clamp(0.0, 1.0));
        let breath_intensity = 0.87 + 0.13 * self.breath_phase.sin();

        let is_primary_or_listening =
            self.slot == 0 || matches!(self.state, CursorState::Listening);
        let slot_listening_rms = if is_primary_or_listening {
            engine_listening_rms
        } else {
            0.0
        };

        let slot_thinking_shimmer = (self.slot == 0 && engine_thinking_shimmer)
            || matches!(self.state, CursorState::Thinking);
        let slot_thinking_phase = if slot_thinking_shimmer {
            engine_thinking_phase
        } else {
            0.0
        };

        CursorVisual {
            slot: self.slot,
            id: self.id.clone(),
            name: self.name.clone(),
            role: self.role,
            color_hex: self.color_hex.clone(),
            rgba: self.rgba,
            state: self.state,
            x: self.x,
            y: self.y,
            vx: self.vx,
            vy: self.vy,
            target_x: self.target_x,
            target_y: self.target_y,
            dock_x: self.dock_x,
            dock_y: self.dock_y,
            opacity: self.opacity,
            scale: self.scale,
            tilt_deg: self.tilt_deg,
            shimmer_progress,
            click_pulse_progress,
            breath_intensity,
            listening_rms: slot_listening_rms,
            thinking_shimmer: slot_thinking_shimmer,
            thinking_shimmer_phase: slot_thinking_phase,
            actuation_ready: self.is_actuation_ready(mode_physics_active, mode),
            label: self.label.clone(),
            is_clicking: self.click_pulse_elapsed_s.is_some(),
            visible_on_overlay: self.is_active_on_overlay(),
            trail: self.trail.export_points(),
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveShockwave {
    x: f32,
    y: f32,
    color_hex: String,
    rgba: [u8; 4],
    elapsed_s: f32,
}

impl ActiveShockwave {
    fn to_visual(&self) -> RippleVisual {
        let p = (self.elapsed_s / CLICK_SHOCKWAVE_DURATION_S).clamp(0.0, 1.0);
        // Primary outer expanding liquid shockwave ring (4.5px -> 29px)
        let outer_radius = 4.5 + 24.5 * ease_out_expo(p);
        let outer_alpha = ((1.0 - p).powf(1.35) * 0.88).clamp(0.0, 1.0);

        // Phase-shifted crisp secondary inner ring (starts at 14% progress, 2.5px -> 18.5px)
        let (inner_radius, inner_alpha) = if p < 0.14 {
            (2.5, 0.0)
        } else {
            let p2 = ((p - 0.14) / 0.86).clamp(0.0, 1.0);
            (
                2.5 + 16.0 * ease_out_quart(p2),
                ((1.0 - p2).powf(1.5) * 0.66).clamp(0.0, 1.0),
            )
        };

        let stroke_width = 2.1 * (1.0 - 0.55 * p);
        RippleVisual {
            x: self.x,
            y: self.y,
            color_hex: self.color_hex.clone(),
            rgba: self.rgba,
            progress: p,
            outer_radius,
            outer_alpha,
            inner_radius,
            inner_alpha,
            stroke_width,
        }
    }
}

#[derive(Debug, Clone)]
struct LiveAnnotation {
    mark: AnnotationMark,
    remaining_s: f32,
}

// ---------------------------------------------------------------------------
// Public 120fps Frame Snapshot & PhysicsEngine
// ---------------------------------------------------------------------------

/// Render-ready frame snapshot emitted by `PhysicsEngine::tick` at 120Hz.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayFrame {
    pub cursors: Vec<CursorVisual>,
    pub ripples: Vec<RippleVisual>,
    pub annotations: Vec<AnnotationMark>,
    /// Active v4.0 operating mode (`Skydive`, `Burst`, or `Team`).
    pub mode: OperatingMode,
    /// Normalized `0.0..=1.0` microphone RMS level for live voice listening rings.
    pub listening_rms: f32,
    /// True while Antigravity is planning (`1.1s` diagonal glass shimmer active).
    pub thinking_shimmer: bool,
    /// Normalized `0.0..=1.0` sweep phase of the `1.1s` diagonal thinking shimmer band.
    pub thinking_shimmer_phase: f32,
    /// When `false`, the Win32 fullscreen overlay calls `ShowWindow(hwnd, SW_HIDE)` immediately.
    pub has_active_motion: bool,
    /// When `true`, at least one docked slot is playing its `240ms` glass landing shimmer.
    pub has_dock_shimmer: bool,
}

/// Thread-safe handle to the shared 120fps `PhysicsEngine`.
pub type SharedPhysics = Arc<Mutex<PhysicsEngine>>;

/// 120fps Higgsfield & Skydive multi-cursor choreography engine.
#[derive(Debug, Clone)]
pub struct PhysicsEngine {
    screen_width: u32,
    screen_height: u32,
    mode: OperatingMode,
    /// True when `OperatingMode` physics (`Skydive` 75ms / `Burst` 65ms / `Team` 110ms) govern flights;
    /// false when explicit v3.0 `PaceMode` (`new` / `set_pace`) was selected.
    mode_physics_active: bool,
    pace: PaceMode,
    listening_rms: f32,
    thinking_shimmer: bool,
    thinking_shimmer_elapsed_s: f32,
    slots: Vec<CursorSlotPhysics>,
    ripples: Vec<ActiveShockwave>,
    annotations: Vec<LiveAnnotation>,
}

impl Default for PhysicsEngine {
    fn default() -> Self {
        Self::new(1920, 1080, PaceMode::Fast)
    }
}

impl PhysicsEngine {
    /// Construct a new `PhysicsEngine` initialized with `MAX_CURSORS` docked slots on the right edge.
    pub fn new(screen_width: u32, screen_height: u32, pace: PaceMode) -> Self {
        let w = screen_width.max(320);
        let h = screen_height.max(240);
        let dock_coords = Self::default_right_dock_slots(w, h);
        let slots = (0..MAX_CURSORS)
            .map(|slot| {
                let (dx, dy) = dock_coords[slot];
                CursorSlotPhysics::new(slot, dx, dy)
            })
            .collect();

        Self {
            screen_width: w,
            screen_height: h,
            mode: OperatingMode::Skydive,
            mode_physics_active: false,
            pace,
            listening_rms: 0.0,
            thinking_shimmer: false,
            thinking_shimmer_elapsed_s: 0.0,
            slots,
            ripples: Vec::with_capacity(16),
            annotations: Vec::new(),
        }
    }

    /// Construct a v4.0 `PhysicsEngine` driven directly by [`OperatingMode`]
    /// (`Skydive` `75ms` default, `Burst` `65ms` staggered, `Team` `110ms` role-differentiated).
    pub fn new_with_mode(screen_width: u32, screen_height: u32, mode: OperatingMode) -> Self {
        let mut eng = Self::new(screen_width, screen_height, PaceMode::Insane);
        eng.set_mode(mode);
        eng
    }

    /// Wrap a new `PhysicsEngine` inside `Arc<Mutex<...>>` for sharing across Tokio & Win32 threads.
    pub fn shared(screen_width: u32, screen_height: u32, pace: PaceMode) -> SharedPhysics {
        Arc::new(Mutex::new(Self::new(screen_width, screen_height, pace)))
    }

    /// Wrap a v4.0 mode-driven `PhysicsEngine` inside `Arc<Mutex<...>>`.
    pub fn shared_with_mode(
        screen_width: u32,
        screen_height: u32,
        mode: OperatingMode,
    ) -> SharedPhysics {
        Arc::new(Mutex::new(Self::new_with_mode(
            screen_width,
            screen_height,
            mode,
        )))
    }

    /// Compute default right-side vertical capsule slot screen centers `(dock_x, dock_y)`.
    pub fn default_right_dock_slots(screen_w: u32, screen_h: u32) -> [(f32, f32); MAX_CURSORS] {
        let dock_x = (screen_w as f32 - 30.0).max(16.0);
        let slot_spacing = 36.0_f32;
        let total_span = slot_spacing * ((MAX_CURSORS - 1) as f32);
        let start_y = (screen_h as f32 * 0.5) - (total_span * 0.5);
        let mut coords = [(0.0_f32, 0.0_f32); MAX_CURSORS];
        for (i, item) in coords.iter_mut().enumerate() {
            *item = (dock_x, (start_y + (i as f32) * slot_spacing).max(24.0));
        }
        coords
    }

    #[inline]
    pub fn mode(&self) -> OperatingMode {
        self.mode
    }

    /// Activate v4.0 [`OperatingMode`] flight physics (`Skydive` `75ms`, `Burst` `65ms` staggered,
    /// `Team` `110ms` role-differentiated). When switching into 1-cursor `Skydive` mode, any extra
    /// secondary cursors (`1..MAX_CURSORS`) smoothly return to the dock.
    pub fn set_mode(&mut self, mode: OperatingMode) {
        self.mode = mode;
        self.mode_physics_active = true;
        if mode == OperatingMode::Skydive {
            let ret_dur = mode.return_duration_s();
            for c in self.slots.iter_mut().skip(1) {
                c.begin_return_to_dock(ret_dur);
            }
        }
    }

    #[inline]
    pub fn pace(&self) -> PaceMode {
        self.pace
    }

    pub fn set_pace(&mut self, pace: PaceMode) {
        self.pace = pace;
        self.mode_physics_active = false;
    }

    /// Current live microphone RMS level in `0.0..=1.0` used to render concentric voice rings.
    #[inline]
    pub fn listening_rms(&self) -> f32 {
        self.listening_rms
    }

    /// Update live microphone RMS level (`0.0..=1.0`) for pulsing liquid-glass voice rings.
    pub fn set_listening_rms(&mut self, rms: f32) {
        let clamped = if rms.is_finite() {
            rms.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.listening_rms = clamped;
    }

    /// True when the Freefall-inspired `1.1s` diagonal glass thinking shimmer is active.
    #[inline]
    pub fn thinking_shimmer(&self) -> bool {
        self.thinking_shimmer
    }

    /// Enable or disable the `1.1s` diagonal glass thinking shimmer while Antigravity plans.
    pub fn set_thinking_shimmer(&mut self, active: bool) {
        if active && !self.thinking_shimmer {
            self.thinking_shimmer_elapsed_s = 0.0;
        }
        self.thinking_shimmer = active;
        if !active {
            self.thinking_shimmer_elapsed_s = 0.0;
        }
    }

    /// Current normalized `0.0..=1.0` sweep phase of the `1.1s` diagonal thinking shimmer.
    #[inline]
    pub fn thinking_shimmer_phase(&self) -> f32 {
        if self.thinking_shimmer {
            (self.thinking_shimmer_elapsed_s / THINKING_SHIMMER_PERIOD_S).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// True when live voice listening rings or thinking shimmer require UI repainting on the Dock/Prompt Bar.
    #[inline]
    pub fn has_voice_or_thinking_cue(&self) -> bool {
        self.thinking_shimmer || self.listening_rms > 0.005
    }

    #[inline]
    fn effective_spring_omega(&self) -> f32 {
        if self.mode_physics_active {
            self.mode.spring_omega()
        } else {
            self.pace.spring_omega()
        }
    }

    #[inline]
    fn effective_return_duration_s(&self) -> f32 {
        if self.mode_physics_active {
            self.mode.return_duration_s()
        } else {
            RETURN_ARC_DURATION_S
        }
    }

    #[inline]
    fn launch_profile_for_slot(&self, slot: usize) -> LaunchProfile {
        if self.mode_physics_active {
            LaunchProfile {
                mode: Some(self.mode),
                duration_s: self.mode.launch_duration_s(),
                stagger_delay_s: (slot as f32) * self.mode.slot_stagger_s(),
            }
        } else {
            LaunchProfile {
                mode: None,
                duration_s: self.pace.launch_duration_s(),
                stagger_delay_s: 0.0,
            }
        }
    }

    /// Recommended pre-actuation wait (ms) for `slot`'s launch flight, accounting for `Skydive`
    /// and `Burst` overlapping actuation (`~44ms` in `Skydive` vs full launch wait in legacy pace).
    pub fn recommended_launch_wait_ms(&self, slot: usize) -> u64 {
        let profile = self.launch_profile_for_slot(slot);
        let ratio = if self.mode_physics_active && self.mode.overlaps_actuation() {
            SKYDIVE_ACTUATION_OVERLAP_RATIO
        } else {
            1.0
        };
        ((profile.stagger_delay_s + profile.duration_s * ratio) * 1000.0).round() as u64
    }

    /// True once `slot` has reached its overlapping actuation window (or completed launch).
    pub fn is_slot_actuation_ready(&self, slot: usize) -> bool {
        self.slots
            .get(slot)
            .map(|c| c.is_actuation_ready(self.mode_physics_active, self.mode))
            .unwrap_or(false)
    }

    #[inline]
    pub fn screen_size(&self) -> (u32, u32) {
        (self.screen_width, self.screen_height)
    }

    /// Update screen resolution and recalculate default right-side dock slot anchors.
    pub fn set_screen_size(&mut self, width: u32, height: u32) {
        self.screen_width = width.max(320);
        self.screen_height = height.max(240);
        let coords = Self::default_right_dock_slots(self.screen_width, self.screen_height);
        for (slot, (dx, dy)) in self.slots.iter_mut().zip(coords.into_iter()) {
            slot.dock_x = dx;
            slot.dock_y = dy;
            if matches!(slot.state, CursorState::Docked) && matches!(slot.flight, FlightArc::None) {
                slot.x = dx;
                slot.y = dy;
                slot.target_x = dx;
                slot.target_y = dy;
            }
        }
    }

    /// Sync exact dock slot center coordinates reported by `v3-win-glass`'s right-side Acrylic dock HWND.
    pub fn set_dock_slot_position(&mut self, slot: usize, dock_x: f32, dock_y: f32) {
        if let Some(c) = self.slots.get_mut(slot) {
            c.dock_x = dock_x;
            c.dock_y = dock_y;
            if matches!(c.state, CursorState::Docked) && matches!(c.flight, FlightArc::None) {
                c.x = dock_x;
                c.y = dock_y;
                c.target_x = dock_x;
                c.target_y = dock_y;
            }
        }
    }

    /// True whenever ANY cursor, click shockwave, or visual annotation requires the fullscreen
    /// Win32 overlay to remain visible.
    ///
    /// As soon as `has_active_motion()` returns `false`, `win_glass` calls `ShowWindow(hwnd, SW_HIDE)`
    /// for guaranteed `0%` idle overlay CPU and `100%` native click/scroll pass-through.
    #[inline]
    pub fn has_active_motion(&self) -> bool {
        self.slots.iter().any(CursorSlotPhysics::is_active_on_overlay)
            || !self.ripples.is_empty()
            || !self.annotations.is_empty()
    }

    /// True while any docked slot is playing its `240ms` glass landing shimmer in the right-side dock.
    #[inline]
    pub fn has_dock_shimmer(&self) -> bool {
        self.slots.iter().any(|c| c.shimmer_elapsed_s.is_some())
    }

    /// True when neither the fullscreen overlay, dock landing shimmer, nor voice/thinking cues are animating.
    #[inline]
    pub fn is_completely_idle(&self) -> bool {
        !self.has_active_motion()
            && !self.has_dock_shimmer()
            && !self.has_voice_or_thinking_cue()
    }

    /// Count of cursors currently active outside the dock.
    pub fn active_cursor_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|c| c.is_active_on_overlay())
            .count()
    }

    /// Launch cursor `slot` out of the right-side dock along a curved Bézier arc toward `(target_x, target_y)`.
    ///
    /// In v4.0 `OperatingMode::Skydive`, requests for secondary slots are automatically routed to
    /// primary slot `0` so strictly 1 ultra-fast cursor appears on screen.
    pub fn launch_cursor(
        &mut self,
        slot: usize,
        target_x: f32,
        target_y: f32,
        role: CursorRole,
        name: Option<&str>,
        color_hex: Option<&str>,
        label: Option<&str>,
    ) {
        let effective_slot = if self.mode_physics_active && self.mode == OperatingMode::Skydive {
            0
        } else {
            slot
        };
        let profile = self.launch_profile_for_slot(effective_slot);
        if let Some(c) = self.slots.get_mut(effective_slot) {
            c.role = role;
            c.name = name
                .filter(|s| !s.trim().is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| role.default_name(effective_slot));
            if let Some(hex) = color_hex.filter(|s| !s.trim().is_empty()) {
                c.color_hex = hex.to_string();
                c.rgba = parse_hex_rgba(hex, 255);
            } else {
                c.color_hex = slot_color_hex(effective_slot).to_string();
                c.rgba = parse_hex_rgba(&c.color_hex, 255);
            }
            if let Some(lbl) = label {
                c.label = lbl.to_string();
            }
            c.begin_launch_with_profile(target_x, target_y, profile);
        }
    }

    /// Move cursor `slot` to `(target_x, target_y)`:
    /// - Automatically launches from the right-side dock if currently `Docked` or `Returning`.
    /// - Smoothly retargets the critically damped spring if already out on the desktop.
    pub fn move_cursor_to(
        &mut self,
        slot: usize,
        target_x: f32,
        target_y: f32,
        label: Option<&str>,
    ) {
        let effective_slot = if self.mode_physics_active && self.mode == OperatingMode::Skydive {
            0
        } else {
            slot
        };
        let profile = self.launch_profile_for_slot(effective_slot);
        if let Some(c) = self.slots.get_mut(effective_slot) {
            if let Some(lbl) = label {
                c.label = lbl.to_string();
            }
            if matches!(c.state, CursorState::Docked | CursorState::Returning) {
                c.begin_launch_with_profile(target_x, target_y, profile);
            } else {
                c.target_x = target_x;
                c.target_y = target_y;
                if matches!(c.flight, FlightArc::None) && !matches!(c.state, CursorState::Acting) {
                    c.state = CursorState::Moving;
                }
            }
        }
    }

    /// Update state & optional action badge label for `slot`.
    pub fn set_cursor_state(&mut self, slot: usize, state: CursorState, label: Option<&str>) {
        if let Some(c) = self.slots.get_mut(slot) {
            if matches!(state, CursorState::Docked) {
                c.finish_docking(false);
                return;
            }
            c.state = state;
            if let Some(lbl) = label {
                c.label = lbl.to_string();
            }
        }
    }

    /// Emit a `180ms` dual-ring liquid click shockwave and tactile pointer pulse at `at` (or current cursor pos).
    pub fn trigger_click(&mut self, slot: usize, at: Option<(f32, f32)>, label: Option<&str>) {
        let effective_slot = if self.mode_physics_active && self.mode == OperatingMode::Skydive {
            0
        } else {
            slot
        };
        if let Some(c) = self.slots.get_mut(effective_slot) {
            let (cx, cy) = at.unwrap_or((c.x, c.y));
            if let Some((ax, ay)) = at {
                if !matches!(c.state, CursorState::Docked) {
                    c.target_x = ax;
                    c.target_y = ay;
                }
            }
            if let Some(lbl) = label {
                c.label = lbl.to_string();
            }
            c.click_pulse_elapsed_s = Some(0.0);
            if !matches!(c.state, CursorState::Docked | CursorState::Returning) {
                c.state = CursorState::Acting;
            }
            self.ripples.push(ActiveShockwave {
                x: cx,
                y: cy,
                color_hex: c.color_hex.clone(),
                rgba: c.rgba,
                elapsed_s: 0.0,
            });
        }
    }

    /// Initiate the curved return-to-dock arc for `slot` (`95ms` in `Skydive`, `120ms` default, with `240ms` landing shimmer).
    pub fn return_cursor_to_dock(&mut self, slot: usize) {
        let ret_dur = self.effective_return_duration_s();
        if let Some(c) = self.slots.get_mut(slot) {
            c.begin_return_to_dock(ret_dur);
        }
    }

    /// Recall all active cursors back into their right-side dock slots.
    pub fn recall_all_to_dock(&mut self) {
        let ret_dur = self.effective_return_duration_s();
        self.annotations.clear();
        self.thinking_shimmer = false;
        self.thinking_shimmer_elapsed_s = 0.0;
        for c in &mut self.slots {
            c.begin_return_to_dock(ret_dur);
        }
    }

    /// Immediately dock all cursors and clear all ripples/annotations/cues (`0ms` emergency hide).
    pub fn emergency_hide_all(&mut self) {
        self.ripples.clear();
        self.annotations.clear();
        self.listening_rms = 0.0;
        self.thinking_shimmer = false;
        self.thinking_shimmer_elapsed_s = 0.0;
        for c in &mut self.slots {
            c.finish_docking(false);
        }
    }

    /// Stage a timed click-through visual annotation mark on the overlay.
    pub fn add_annotation(&mut self, mark: AnnotationMark) {
        let ttl_s = (mark.ttl_ms.clamp(100, 30_000) as f32) / 1000.0;
        self.annotations.push(LiveAnnotation {
            mark,
            remaining_s: ttl_s,
        });
    }

    /// Clear all visual annotations immediately.
    pub fn clear_annotations(&mut self) {
        self.annotations.clear();
    }

    /// Export current cursor visual states without advancing time.
    pub fn snapshot_cursors(&self) -> Vec<CursorVisual> {
        let phase = self.thinking_shimmer_phase();
        self.slots
            .iter()
            .map(|c| {
                c.to_visual(
                    self.mode_physics_active,
                    self.mode,
                    self.listening_rms,
                    self.thinking_shimmer,
                    phase,
                )
            })
            .collect()
    }

    /// Export full render-ready `OverlayFrame` without advancing time.
    pub fn snapshot_frame(&self) -> OverlayFrame {
        OverlayFrame {
            cursors: self.snapshot_cursors(),
            ripples: self.ripples.iter().map(ActiveShockwave::to_visual).collect(),
            annotations: self.annotations.iter().map(|a| a.mark.clone()).collect(),
            mode: self.mode,
            listening_rms: self.listening_rms,
            thinking_shimmer: self.thinking_shimmer,
            thinking_shimmer_phase: self.thinking_shimmer_phase(),
            has_active_motion: self.has_active_motion(),
            has_dock_shimmer: self.has_dock_shimmer(),
        }
    }

    /// Advance the 120fps physics engine by `dt_s` seconds and return the render-ready `OverlayFrame`.
    pub fn tick(&mut self, dt_s: f32) -> OverlayFrame {
        // Clamp large frame stalls (e.g. debugger pause) while remaining exact for any positive dt
        let dt = dt_s.clamp(0.0, 0.25);
        let omega = self.effective_spring_omega();

        if self.thinking_shimmer
            || self
                .slots
                .iter()
                .any(|c| matches!(c.state, CursorState::Thinking))
        {
            self.thinking_shimmer_elapsed_s =
                (self.thinking_shimmer_elapsed_s + dt) % THINKING_SHIMMER_PERIOD_S;
        }

        for slot in &mut self.slots {
            slot.step(dt, omega);
        }

        for ripple in &mut self.ripples {
            ripple.elapsed_s += dt;
        }
        self.ripples
            .retain(|r| r.elapsed_s < CLICK_SHOCKWAVE_DURATION_S);

        for ann in &mut self.annotations {
            ann.remaining_s -= dt;
        }
        self.annotations.retain(|a| a.remaining_s > 0.0);

        self.snapshot_frame()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initially_idle_and_all_cursors_docked() {
        let engine = PhysicsEngine::new(1920, 1080, PaceMode::Fast);
        assert!(!engine.has_active_motion());
        assert!(!engine.has_dock_shimmer());
        assert!(engine.is_completely_idle());
        assert_eq!(engine.active_cursor_count(), 0);

        let cursors = engine.snapshot_cursors();
        assert_eq!(cursors.len(), MAX_CURSORS);
        for c in cursors {
            assert_eq!(c.state, CursorState::Docked);
            assert!(!c.visible_on_overlay);
            assert_eq!(c.opacity, 0.0);
        }
    }

    #[test]
    fn curved_bezier_launch_respects_exact_pace_timings() {
        for (pace, expected_dur) in [
            (PaceMode::Insane, 0.11_f32),
            (PaceMode::Fast, 0.15_f32),
            (PaceMode::Smooth, 0.24_f32),
        ] {
            let mut engine = PhysicsEngine::new(1920, 1080, pace);
            let start_dock = (
                engine.snapshot_cursors()[0].dock_x,
                engine.snapshot_cursors()[0].dock_y,
            );
            let target = (640.0_f32, 420.0_f32);

            engine.launch_cursor(
                0,
                target.0,
                target.1,
                CursorRole::Navigator,
                Some("Navigator"),
                None,
                Some("Click"),
            );
            assert!(engine.has_active_motion());

            // At 20% duration (s = ease_out_expo(0.2) ≈ 0.75, mid-spatial arc):
            // cursor is actively Launching and visibly curved off the straight chord!
            let arc_frame = engine.tick(expected_dur * 0.20);
            let c_arc = &arc_frame.cursors[0];
            assert_eq!(c_arc.state, CursorState::Launching);
            assert!(c_arc.visible_on_overlay);

            let chord_dx = target.0 - start_dock.0;
            let chord_dy = target.1 - start_dock.1;
            let chord_len = chord_dx.hypot(chord_dy);
            let cross = ((c_arc.x - start_dock.0) * chord_dy
                - (c_arc.y - start_dock.1) * chord_dx)
                .abs()
                / chord_len;
            assert!(
                cross > 18.0,
                "Expected curved Bézier launch arc for {pace:?}, got cross_dist={cross}"
            );

            // At 80% duration: still Launching (has not finished prematurely!)
            let late_frame = engine.tick(expected_dur * 0.60);
            assert_eq!(late_frame.cursors[0].state, CursorState::Launching);

            // Finish final 20% (+ tiny epsilon): arrives cleanly at target & hands off to Moving
            let end_frame = engine.tick(expected_dur * 0.20 + 0.001);
            let c_end = &end_frame.cursors[0];
            assert_eq!(c_end.state, CursorState::Moving);
            assert!((c_end.x - target.0).abs() < 0.5);
            assert!((c_end.y - target.1).abs() < 0.5);
        }
    }

    #[test]
    fn critically_damped_spring_converges_without_overshoot_and_tilts_with_velocity() {
        fn measure_settle_frames(pace: PaceMode) -> (usize, f32, f32) {
            let mut engine = PhysicsEngine::new(1920, 1080, pace);
            // Launch to (900, 500) and complete launch
            engine.launch_cursor(0, 900.0, 500.0, CursorRole::Navigator, None, None, None);
            engine.tick(pace.launch_duration_s() + 0.01);

            // Now command a pure horizontal spring move from 900 -> 300 (leftward, dx = -600)
            engine.move_cursor_to(0, 300.0, 500.0, Some("Sweep"));
            let mut min_x = 900.0_f32;
            let mut peak_tilt = 0.0_f32;
            let mut settle_frame = 0_usize;

            for step in 1..=120 {
                let frame = engine.tick(FRAME_DT_120HZ);
                let c = &frame.cursors[0];
                min_x = min_x.min(c.x);
                peak_tilt = peak_tilt.max(c.tilt_deg.abs());
                if settle_frame == 0 && (c.x - 300.0).abs() < 1.0 && c.vx.abs() < 5.0 {
                    settle_frame = step;
                }
            }
            let final_c = &engine.snapshot_cursors()[0];
            assert!((final_c.x - 300.0).abs() < 0.01);
            assert_eq!(final_c.tilt_deg, 0.0);
            (settle_frame, min_x, peak_tilt)
        }

        let (frames_insane, min_insane, tilt_insane) = measure_settle_frames(PaceMode::Insane);
        let (frames_fast, min_fast, tilt_fast) = measure_settle_frames(PaceMode::Fast);
        let (frames_smooth, min_smooth, tilt_smooth) = measure_settle_frames(PaceMode::Smooth);

        // Critically damped => zero overshoot past x = 300.0
        assert!(min_insane >= 299.99, "Overshoot in Insane: {min_insane}");
        assert!(min_fast >= 299.99, "Overshoot in Fast: {min_fast}");
        assert!(min_smooth >= 299.99, "Overshoot in Smooth: {min_smooth}");

        // Higher omega settles strictly faster: Insane (68) < Fast (54) < Smooth (34)
        assert!(frames_insane > 0 && frames_insane < frames_fast);
        assert!(frames_fast < frames_smooth);

        // Velocity tilt engaged subtly during high-speed glide and stayed within bounds
        for tilt in [tilt_insane, tilt_fast, tilt_smooth] {
            assert!(tilt > 1.0 && tilt <= MAX_VELOCITY_TILT_DEG);
        }
    }

    #[test]
    fn trail_ring_buffer_caps_at_14_with_monotonic_alpha_and_width_decay() {
        let mut engine = PhysicsEngine::new(1920, 1080, PaceMode::Fast);
        engine.launch_cursor(0, 200.0, 200.0, CursorRole::Navigator, None, None, None);

        // Step 30 frames at 120Hz (~250ms total: launch + spring glide across screen)
        for i in 0..30 {
            if i == 18 {
                engine.move_cursor_to(0, 1200.0, 750.0, None);
            }
            engine.tick(FRAME_DT_120HZ);
        }

        let trail = &engine.snapshot_cursors()[0].trail;
        assert!(!trail.is_empty());
        assert!(
            trail.len() <= TRAIL_CAPACITY,
            "Trail exceeded 14-point ring buffer capacity: {}",
            trail.len()
        );
        assert_eq!(trail.len(), TRAIL_CAPACITY);

        // Verify strictly increasing alpha and width from oldest tail [0] to newest head [last]
        for pair in trail.windows(2) {
            let older = pair[0];
            let newer = pair[1];
            assert!(
                newer.alpha >= older.alpha,
                "Expected monotonic alpha decay: older={} newer={}",
                older.alpha,
                newer.alpha
            );
            assert!(
                newer.width >= older.width,
                "Expected monotonic width taper: older={} newer={}",
                older.width,
                newer.width
            );
        }

        // Let spring finish converging and hold stationary past TRAIL_MAX_AGE_S -> trail fades to empty
        for _ in 0..36 {
            engine.tick(FRAME_DT_120HZ);
        }
        assert!(engine.snapshot_cursors()[0].trail.is_empty());
    }

    #[test]
    fn dual_ring_click_shockwave_lasts_180ms() {
        let mut engine = PhysicsEngine::new(1920, 1080, PaceMode::Fast);
        engine.launch_cursor(0, 500.0, 500.0, CursorRole::Navigator, None, None, None);
        engine.tick(0.16);

        engine.trigger_click(0, Some((500.0, 500.0)), Some("Click Play"));
        let f1 = engine.tick(0.05); // 50ms into 180ms shockwave (~27.7% progress)
        assert_eq!(f1.ripples.len(), 1);
        let r = &f1.ripples[0];
        assert!(r.outer_radius > r.inner_radius);
        assert!(r.outer_alpha > 0.0);
        assert!(r.inner_alpha > 0.0); // > 14% progress, so second ring is active!
        assert!(f1.cursors[0].scale < 1.0); // tactile click compression active

        // Advance past 180ms total -> shockwave cleanly expires
        let f2 = engine.tick(0.14);
        assert!(f2.ripples.is_empty());
        assert_eq!(f2.cursors[0].scale, 1.0);
    }

    #[test]
    fn return_to_dock_takes_120ms_triggers_240ms_shimmer_and_drops_active_motion() {
        let mut engine = PhysicsEngine::new(1920, 1080, PaceMode::Fast);
        let (dock_x, dock_y) = (
            engine.snapshot_cursors()[1].dock_x,
            engine.snapshot_cursors()[1].dock_y,
        );

        engine.launch_cursor(1, 400.0, 600.0, CursorRole::Worker, None, None, None);
        engine.tick(0.16);
        assert!(engine.has_active_motion());

        // Start 0.12s return-to-dock arc
        engine.return_cursor_to_dock(1);
        let mid_ret = engine.tick(0.06);
        assert_eq!(mid_ret.cursors[1].state, CursorState::Returning);
        assert!(mid_ret.has_active_motion);

        // Complete remaining 0.06s (+1ms): cursor snaps into exact dock slot,
        // fullscreen overlay immediately drops has_active_motion() -> false (for SW_HIDE!),
        // and 240ms dock landing shimmer starts!
        let landed = engine.tick(0.061);
        let c1 = &landed.cursors[1];
        assert_eq!(c1.state, CursorState::Docked);
        assert!((c1.x - dock_x).abs() < 1e-3);
        assert!((c1.y - dock_y).abs() < 1e-3);
        assert!(!landed.has_active_motion);
        assert!(landed.has_dock_shimmer);
        assert!(c1.shimmer_progress.is_some());

        // Advance 120ms (halfway through 240ms shimmer): shimmer still active
        let mid_shimmer = engine.tick(0.12);
        assert!(!mid_shimmer.has_active_motion);
        assert!(mid_shimmer.has_dock_shimmer);

        // Advance remaining 125ms -> shimmer completes, engine is 100% idle
        let done_shimmer = engine.tick(0.125);
        assert!(!done_shimmer.has_dock_shimmer);
        assert!(engine.is_completely_idle());
    }

    #[test]
    fn multi_cursor_fan_out_and_emergency_hide_all() {
        let mut engine = PhysicsEngine::new(2560, 1440, PaceMode::Insane);
        for slot in 0..MAX_CURSORS {
            engine.launch_cursor(
                slot,
                300.0 + (slot as f32) * 220.0,
                250.0 + (slot as f32) * 120.0,
                CursorRole::Worker,
                None,
                None,
                None,
            );
        }
        engine.tick(0.04);
        assert_eq!(engine.active_cursor_count(), MAX_CURSORS);
        assert!(engine.has_active_motion());

        engine.emergency_hide_all();
        assert!(!engine.has_active_motion());
        assert!(engine.is_completely_idle());
        assert_eq!(engine.active_cursor_count(), 0);
    }

    #[test]
    fn annotation_ttl_keeps_overlay_active_and_auto_hides_on_expiry() {
        let mut engine = PhysicsEngine::new(1920, 1080, PaceMode::Fast);
        assert!(!engine.has_active_motion());

        engine.add_annotation(AnnotationMark {
            id: "ann-1".to_string(),
            kind: crate::protocol::AnnotationKind::Ring,
            x: 500.0,
            y: 500.0,
            w: 48.0,
            h: 48.0,
            text: "Target".to_string(),
            color_hex: "#38BDF8".to_string(),
            ttl_ms: 200,
            raw_px: false,
        });
        assert!(engine.has_active_motion());
        let f1 = engine.tick(0.10);
        assert!(f1.has_active_motion);
        assert_eq!(f1.annotations.len(), 1);

        let f2 = engine.tick(0.12);
        assert!(!f2.has_active_motion);
        assert!(f2.annotations.is_empty());
    }

    #[test]
    fn skydive_mode_runs_75ms_upward_arc_overlaps_actuation_and_returns_in_95ms() {
        let mut engine = PhysicsEngine::new_with_mode(1920, 1080, OperatingMode::Skydive);
        assert_eq!(engine.mode(), OperatingMode::Skydive);

        let dock_y = engine.snapshot_cursors()[0].dock_y;
        // Launch horizontally to same Y so any upward lift shows strictly smaller screen Y (y < dock_y)
        let target = (720.0_f32, dock_y);
        engine.launch_cursor(
            3, // non-zero slot must coalesce strictly onto slot 0 in Skydive mode!
            target.0,
            target.1,
            CursorRole::Navigator,
            Some("Skydive"),
            None,
            Some("Instant Click"),
        );
        assert_eq!(engine.active_cursor_count(), 1);
        assert_eq!(engine.recommended_launch_wait_ms(0), 44);

        // At 20ms (~26.7% of 75ms): mid upward arc (y < dock_y), actuation not yet ready (< 58%)
        let f_early = engine.tick(0.020);
        let c_early = &f_early.cursors[0];
        assert_eq!(c_early.state, CursorState::Launching);
        assert!(
            c_early.y < dock_y - 12.0,
            "Expected upward-arcing Skydive lift (y < {}), got y={}",
            dock_y - 12.0,
            c_early.y
        );
        assert!(!c_early.actuation_ready);

        // Advance +25ms -> 45ms total (60% of 75ms >= 58%): still Launching, overlapping actuation READY!
        let f_overlap = engine.tick(0.025);
        let c_overlap = &f_overlap.cursors[0];
        assert_eq!(c_overlap.state, CursorState::Launching);
        assert!(c_overlap.actuation_ready);
        assert!(engine.is_slot_actuation_ready(0));

        // Advance +31ms -> 76ms total (> 75ms): arrived cleanly at target!
        let f_arrived = engine.tick(0.031);
        let c_arrived = &f_arrived.cursors[0];
        assert_eq!(c_arrived.state, CursorState::Moving);
        assert!((c_arrived.x - target.0).abs() < 0.5);
        assert!((c_arrived.y - target.1).abs() < 0.5);

        // Return to dock takes crisp 95ms (0.095s)
        engine.return_cursor_to_dock(0);
        let f_ret_mid = engine.tick(0.060);
        assert_eq!(f_ret_mid.cursors[0].state, CursorState::Returning);
        let f_ret_done = engine.tick(0.036);
        assert_eq!(f_ret_done.cursors[0].state, CursorState::Docked);
        assert!(!f_ret_done.has_active_motion);
        assert!(f_ret_done.has_dock_shimmer);
    }

    #[test]
    fn burst_65ms_staggered_launches_and_team_110ms_role_differentiated_flights() {
        // 1. Burst mode: 0.065s flight per cursor with 10ms per-slot stagger
        let mut burst = PhysicsEngine::new_with_mode(1920, 1080, OperatingMode::Burst);
        for slot in 0..3 {
            burst.launch_cursor(
                slot,
                500.0,
                300.0 + (slot as f32) * 180.0,
                CursorRole::Worker,
                None,
                None,
                None,
            );
        }
        let dock_x2 = burst.snapshot_cursors()[2].dock_x;

        // After 15ms: slot 0 is well out of the dock, while slot 2 (stagger 20ms) is still coiled at dock_x!
        let f15 = burst.tick(0.015);
        assert!(f15.cursors[0].x < dock_x2 - 80.0);
        assert!((f15.cursors[2].x - dock_x2).abs() < 1e-3);

        // At 66ms total: slot 0 (0ms stagger + 65ms flight) has landed; slot 2 (20ms + 65ms = 85ms) is mid-flight!
        let f66 = burst.tick(0.051);
        assert_eq!(f66.cursors[0].state, CursorState::Moving);
        assert_eq!(f66.cursors[2].state, CursorState::Launching);

        // At 87ms total: slot 2 also completes its 65ms flight!
        let f87 = burst.tick(0.021);
        assert_eq!(f87.cursors[2].state, CursorState::Moving);

        // 2. Team mode: 0.110s role-differentiated flights for Navigator vs Specialist
        let mut team = PhysicsEngine::new_with_mode(1920, 1080, OperatingMode::Team);
        // Align both slots to identical start/end anchors to prove pure role-based corridor separation
        team.set_dock_slot_position(0, 1890.0, 540.0);
        team.set_dock_slot_position(1, 1890.0, 540.0);
        team.launch_cursor(0, 640.0, 540.0, CursorRole::Navigator, Some("Researcher"), None, None);
        team.launch_cursor(1, 640.0, 540.0, CursorRole::Specialist, Some("Builder"), None, None);

        let f_team_mid = team.tick(0.030);
        let nav = &f_team_mid.cursors[0];
        let spec = &f_team_mid.cursors[1];
        assert_eq!(nav.state, CursorState::Launching);
        assert_eq!(spec.state, CursorState::Launching);
        assert!(
            (nav.y - spec.y).abs() > 35.0,
            "Expected distinct Navigator vs Specialist Team flight corridors, got nav.y={} spec.y={}",
            nav.y,
            spec.y
        );

        let f_team_end = team.tick(0.082);
        assert_eq!(f_team_end.cursors[0].state, CursorState::Moving);
        assert_eq!(f_team_end.cursors[1].state, CursorState::Moving);
    }

    #[test]
    fn listening_rms_and_thinking_shimmer_states_propagate_to_frame_and_cursor() {
        let mut engine = PhysicsEngine::new_with_mode(1920, 1080, OperatingMode::Skydive);
        assert!(engine.is_completely_idle());

        engine.set_listening_rms(0.72);
        engine.set_thinking_shimmer(true);
        assert!(!engine.is_completely_idle());
        assert!(engine.has_voice_or_thinking_cue());

        for _ in 0..4 {
            engine.tick(0.11);
        }
        let f1 = engine.tick(0.11); // 5 * 0.11s = 0.55s = half of 1.10s shimmer cycle -> phase == 0.50
        assert!((f1.listening_rms - 0.72).abs() < 1e-4);
        assert!(f1.thinking_shimmer);
        assert!((f1.thinking_shimmer_phase - 0.50).abs() < 0.02);
        assert!((f1.cursors[0].listening_rms - 0.72).abs() < 1e-4);
        assert!(f1.cursors[0].thinking_shimmer);
        assert_eq!(f1.cursors[1].listening_rms, 0.0);

        engine.set_listening_rms(0.0);
        engine.set_thinking_shimmer(false);
        assert!(engine.is_completely_idle());
    }
}
