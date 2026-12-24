use serde::{Deserialize, Serialize};

use crate::geom::Rect;

/// Settle tolerance for pixel-space springs (0.05 logical px).
pub const EPSILON_PIXELS: f64 = 0.05;
/// Settle tolerance for normalized scalar springs such as scale and opacity (0.05%).
pub const EPSILON_NORMALIZED: f64 = 0.0005;
/// Settle tolerance for angular springs in radians (~0.03 degrees).
pub const EPSILON_ANGLE: f64 = 0.0005;

/// Physical unit of a spring channel, selecting an appropriate settle epsilon so normalized
/// scale/opacity/angle springs never snap prematurely at `0.05` while pixel springs settle cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SpringUnit {
    Pixels,
    Normalized,
    Angle,
}

impl SpringUnit {
    #[must_use]
    pub const fn default_epsilon(self) -> f64 {
        match self {
            Self::Pixels => EPSILON_PIXELS,
            Self::Normalized => EPSILON_NORMALIZED,
            Self::Angle => EPSILON_ANGLE,
        }
    }
}

/// Configuration for a closed-form analytical damped harmonic spring (`f64` math).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpringConfig {
    pub stiffness: f64,
    pub damping: f64,
    pub epsilon: f64,
}

impl SpringConfig {
    /// Construct a spring with explicit stiffness $k$, damping $c$, and settle threshold.
    #[must_use]
    pub fn new(stiffness: f64, damping: f64, epsilon: f64) -> Self {
        Self {
            stiffness: stiffness.max(1e-3),
            damping: damping.max(0.0),
            epsilon: epsilon.max(1e-9),
        }
    }

    /// Construct a spring from stiffness $k$, dimensionless damping ratio $\zeta$, and unit preset:
    /// - $\zeta < 1$: underdamped (oscillatory settle with gentle bounce)
    /// - $\zeta = 1$: critically damped (fastest non-overshooting settle)
    /// - $\zeta > 1$: overdamped (smooth exponential approach without overshoot)
    #[must_use]
    pub fn with_damping_ratio(stiffness: f64, damping_ratio: f64, unit: SpringUnit) -> Self {
        let stiffness = stiffness.max(1.0);
        let zeta = damping_ratio.max(0.0);
        Self {
            stiffness,
            damping: 2.0 * zeta * stiffness.sqrt(),
            epsilon: unit.default_epsilon(),
        }
    }

    /// Critically damped pixel-space spring ($\zeta = 1$, fastest convergence without overshoot).
    #[must_use]
    pub fn critically_damped(stiffness: f64) -> Self {
        Self::critically_damped_for(stiffness, SpringUnit::Pixels)
    }

    /// Critically damped spring ($\zeta = 1$) with unit-aware settle epsilon.
    #[must_use]
    pub fn critically_damped_for(stiffness: f64, unit: SpringUnit) -> Self {
        Self::with_damping_ratio(stiffness, 1.0, unit)
    }

    /// Underdamped spring ($\zeta \in (0, 1)$) with unit-aware settle epsilon.
    #[must_use]
    pub fn underdamped(stiffness: f64, damping_ratio: f64, unit: SpringUnit) -> Self {
        Self::with_damping_ratio(stiffness, damping_ratio.clamp(0.05, 0.999), unit)
    }

    /// Overdamped spring ($\zeta > 1$) with unit-aware settle epsilon.
    #[must_use]
    pub fn overdamped(stiffness: f64, damping_ratio: f64, unit: SpringUnit) -> Self {
        Self::with_damping_ratio(stiffness, damping_ratio.max(1.001), unit)
    }

    /// Return a copy of this configuration with a unit-appropriate settle epsilon.
    #[must_use]
    pub const fn with_unit(mut self, unit: SpringUnit) -> Self {
        self.epsilon = unit.default_epsilon();
        self
    }

    /// Dimensionless damping ratio $\zeta = c / (2 \sqrt{k})$.
    #[must_use]
    pub fn damping_ratio(self) -> f64 {
        let k = self.stiffness.max(1e-9);
        self.damping / (2.0 * k.sqrt())
    }

    #[must_use]
    pub fn snappy() -> Self {
        Self::critically_damped(420.0)
    }

    #[must_use]
    pub fn gentle() -> Self {
        Self::critically_damped(220.0)
    }

    #[must_use]
    pub fn snappy_normalized() -> Self {
        Self::critically_damped_for(420.0, SpringUnit::Normalized)
    }

    #[must_use]
    pub fn gentle_normalized() -> Self {
        Self::critically_damped_for(220.0, SpringUnit::Normalized)
    }

    #[must_use]
    pub fn snappy_angle() -> Self {
        Self::critically_damped_for(420.0, SpringUnit::Angle)
    }
}

impl Default for SpringConfig {
    fn default() -> Self {
        Self::snappy()
    }
}

/// 1D closed-form analytical damped harmonic spring (`f64`) that preserves velocity across rapid
/// target interruptions and produces identical results regardless of frame timestep `dt`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Spring {
    pub value: f64,
    pub target: f64,
    pub velocity: f64,
    pub config: SpringConfig,
}

impl Spring {
    #[must_use]
    pub const fn new(initial: f64, config: SpringConfig) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            config,
        }
    }

    /// Update the spring target while preserving current position and velocity.
    pub fn set_target(&mut self, target: f64) {
        self.target = target;
    }

    /// Immediately jump to `value` with zero velocity.
    pub fn snap_to(&mut self, value: f64) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    #[must_use]
    pub const fn value_f32(&self) -> f32 {
        self.value as f32
    }

    #[must_use]
    pub const fn target_f32(&self) -> f32 {
        self.target as f32
    }

    /// Mechanical energy $E = \frac{1}{2} k (x - x_{\text{target}})^2 + \frac{1}{2} v^2$.
    /// Strictly non-increasing for any damped spring ($c > 0, k > 0$).
    #[must_use]
    pub fn energy(&self) -> f64 {
        let dx = self.value - self.target;
        0.5 * self.config.stiffness.max(0.0) * dx * dx + 0.5 * self.velocity * self.velocity
    }

    #[must_use]
    pub fn is_settled(&self) -> bool {
        let eps = self.config.epsilon.max(1e-9);
        (self.value - self.target).abs() <= eps && self.velocity.abs() <= eps * 2.0
    }

    /// Analytically evaluate `(value, velocity)` after `dt_secs` without mutating or snapping.
    ///
    /// Solves $x'' + c x' + k x = 0$ exactly in `f64` across all three damping regimes:
    /// - Underdamped ($\zeta < 1$)
    /// - Critically damped ($\zeta = 1$)
    /// - Overdamped ($\zeta > 1$)
    #[must_use]
    pub fn evaluate(&self, dt_secs: f64) -> (f64, f64) {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return (self.value, self.velocity);
        }

        let k = self.config.stiffness.max(1e-9);
        let c = self.config.damping.max(0.0);
        let omega0 = k.sqrt();
        let zeta = c / (2.0 * omega0);
        let x0 = self.value - self.target;
        let v0 = self.velocity;
        let t = dt_secs;

        const CRIT_EPS: f64 = 1e-7;
        let (x, v) = if (zeta - 1.0).abs() <= CRIT_EPS {
            // Critically damped (zeta == 1):
            // x(t) = e^(-w0*t) * (x0 + (v0 + w0*x0)*t)
            // v(t) = e^(-w0*t) * (v0 - w0*(v0 + w0*x0)*t)
            let decay = (-omega0 * t).exp();
            let b = v0 + omega0 * x0;
            let x = decay * (x0 + b * t);
            let v = decay * (v0 - omega0 * b * t);
            (x, v)
        } else if zeta < 1.0 {
            // Underdamped (0 <= zeta < 1):
            // gamma = zeta * w0, wd = w0 * sqrt(1 - zeta^2)
            let gamma = zeta * omega0;
            let wd = omega0 * (1.0 - zeta * zeta).sqrt();
            let decay = (-gamma * t).exp();
            let (sin_wt, cos_wt) = (wd * t).sin_cos();
            let a = x0;
            let b = (v0 + gamma * x0) / wd;
            let x = decay * (a * cos_wt + b * sin_wt);
            let v = decay * (v0 * cos_wt - ((k * x0 + gamma * v0) / wd) * sin_wt);
            (x, v)
        } else {
            // Overdamped (zeta > 1):
            // Roots r1 = -gamma + alpha = -k / (gamma + alpha) < 0, r2 = -gamma - alpha < 0.
            // Using -k / (gamma + alpha) avoids catastrophic cancellation for large zeta.
            let gamma = zeta * omega0;
            let alpha = omega0 * (zeta * zeta - 1.0).sqrt();
            let r2 = -(gamma + alpha);
            let r1 = -k / (gamma + alpha);
            let inv_2alpha = 0.5 / alpha;
            let c1 = (v0 - r2 * x0) * inv_2alpha;
            let c2 = x0 - c1;
            let e1 = (r1 * t).exp();
            let e2 = (r2 * t).exp();
            let x = c1 * e1 + c2 * e2;
            let v = c1 * r1 * e1 + c2 * r2 * e2;
            (x, v)
        };

        if x.is_finite() && v.is_finite() {
            (self.target + x, v)
        } else {
            (self.target, 0.0)
        }
    }

    /// Advance the spring analytically by `dt_secs`.
    /// Returns `true` if still animating after this step.
    pub fn step(&mut self, dt_secs: f64) -> bool {
        // Most springs have arrived long ago.
        if self.value == self.target && self.velocity == 0.0 {
            return false;
        }
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return !self.is_settled();
        }
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        let (next_val, next_vel) = self.evaluate(dt_secs);
        self.value = next_val;
        self.velocity = next_vel;

        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

/// 4-channel analytical `f64` spring animating a `Rect`'s origin and size smoothly.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpringRect {
    pub x: Spring,
    pub y: Spring,
    pub w: Spring,
    pub h: Spring,
}

impl SpringRect {
    #[must_use]
    pub const fn new(initial: Rect, config: SpringConfig) -> Self {
        Self {
            x: Spring::new(initial.x as f64, config),
            y: Spring::new(initial.y as f64, config),
            w: Spring::new(initial.w as f64, config),
            h: Spring::new(initial.h as f64, config),
        }
    }

    #[must_use]
    pub const fn current(&self) -> Rect {
        Rect::new(
            self.x.value as f32,
            self.y.value as f32,
            self.w.value as f32,
            self.h.value as f32,
        )
    }

    #[must_use]
    pub const fn target(&self) -> Rect {
        Rect::new(
            self.x.target as f32,
            self.y.target as f32,
            self.w.target as f32,
            self.h.target as f32,
        )
    }

    pub fn set_config(&mut self, config: SpringConfig) {
        self.x.config = config;
        self.y.config = config;
        self.w.config = config;
        self.h.config = config;
    }

    pub fn set_target(&mut self, target: Rect) {
        self.x.set_target(f64::from(target.x));
        self.y.set_target(f64::from(target.y));
        self.w.set_target(f64::from(target.w));
        self.h.set_target(f64::from(target.h));
    }

    pub fn snap_to(&mut self, rect: Rect) {
        self.x.snap_to(f64::from(rect.x));
        self.y.snap_to(f64::from(rect.y));
        self.w.snap_to(f64::from(rect.w));
        self.h.snap_to(f64::from(rect.h));
    }

    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.x.is_settled() && self.y.is_settled() && self.w.is_settled() && self.h.is_settled()
    }

    pub fn step(&mut self, dt_secs: f64) -> bool {
        let ax = self.x.step(dt_secs);
        let ay = self.y.step(dt_secs);
        let aw = self.w.step(dt_secs);
        let ah = self.h.step(dt_secs);
        ax || ay || aw || ah
    }

    /// [`Self::step`], then come to rest at the target once every edge is within `distance` of it
    /// and slower than `speed` per second: what is left of the motion would not be seen. Both are
    /// logical units; callers pass a share of a physical pixel. A spring that passes its target
    /// fast (a new target mid-flight) is not stopped there, since it is not slow.
    pub fn step_to_rest(&mut self, dt_secs: f64, distance: f64, speed: f64) -> bool {
        let still = self.step(dt_secs);
        let near = |s: &Spring| (s.value - s.target).abs() <= distance && s.velocity.abs() <= speed;
        if still && near(&self.x) && near(&self.y) && near(&self.w) && near(&self.h) {
            self.snap_to(self.target());
            return false;
        }
        still
    }
}

/// Default rubber-band overscroll resistance factor (matches standard fluid UI scroll physics).
pub const DEFAULT_RUBBER_BAND_RESISTANCE: f64 = 0.55;

/// Asymptotic rubber-band displacement for an overscroll `offset` relative to a viewport
/// `dimension`:
/// $$f(x) = \operatorname{sign}(x) \frac{|x| \cdot d \cdot c}{d + |x| \cdot c}$$
/// Strictly monotonic, bounded within $(-d, d)$, with slope $c$ at $x = 0$.
#[must_use]
pub fn rubber_band(offset: f64, dimension: f64, resistance: f64) -> f64 {
    if !offset.is_finite() || offset == 0.0 {
        return 0.0;
    }
    let d = dimension.abs();
    let c = resistance.max(0.0);
    if d <= 1e-9 || c <= 0.0 {
        return 0.0;
    }
    let abs_x = offset.abs();
    offset.signum() * (abs_x * d * c) / (d + abs_x * c)
}

/// Apply rubber-band resistance whenever `pos` lies outside `[min, max]`, leaving interior
/// coordinates untouched.
#[must_use]
pub fn rubber_band_clamp(pos: f64, min: f64, max: f64, dimension: f64, resistance: f64) -> f64 {
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    if pos < lo {
        lo + rubber_band(pos - lo, dimension, resistance)
    } else if pos > hi {
        hi + rubber_band(pos - hi, dimension, resistance)
    } else {
        pos
    }
}

/// Smooth 1D kinetic scroll inertia with exponential friction decay inside `[min_bound, max_bound]`
/// and automatic analytical spring rubber-band bounce when overscrolling past either boundary.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScrollInertia {
    pub position: f64,
    pub velocity: f64,
    pub min_bound: f64,
    pub max_bound: f64,
    /// Exponential velocity decay rate $\lambda$ in $\text{s}^{-1}$ ($v(t) = v_0 e^{-\lambda t}$).
    pub deceleration_rate: f64,
    /// Settle threshold in pixels for rest detection.
    pub epsilon: f64,
    /// Analytical spring used to pull overscrolled positions smoothly back to the nearest bound.
    pub bounce_spring: SpringConfig,
}

impl ScrollInertia {
    #[must_use]
    pub fn new(position: f64, min_bound: f64, max_bound: f64) -> Self {
        let (lo, hi) = if min_bound <= max_bound {
            (min_bound, max_bound)
        } else {
            (max_bound, min_bound)
        };
        Self {
            position,
            velocity: 0.0,
            min_bound: lo,
            max_bound: hi,
            deceleration_rate: 5.5,
            epsilon: EPSILON_PIXELS,
            bounce_spring: SpringConfig::critically_damped_for(320.0, SpringUnit::Pixels),
        }
    }

    #[must_use]
    pub fn with_deceleration_rate(mut self, rate: f64) -> Self {
        self.deceleration_rate = rate.max(0.1);
        self
    }

    #[must_use]
    pub const fn with_bounce_spring(mut self, config: SpringConfig) -> Self {
        self.bounce_spring = config;
        self
    }

    pub fn set_bounds(&mut self, min_bound: f64, max_bound: f64) {
        if min_bound <= max_bound {
            self.min_bound = min_bound;
            self.max_bound = max_bound;
        } else {
            self.min_bound = max_bound;
            self.max_bound = min_bound;
        }
    }

    /// Add velocity impulse (e.g. from touchpad fling or wheel scroll).
    pub fn impulse(&mut self, velocity_delta: f64) {
        if velocity_delta.is_finite() {
            self.velocity += velocity_delta;
        }
    }

    /// Apply a direct pointer/touch drag delta with rubber-band resistance outside bounds.
    pub fn drag_by(&mut self, delta: f64, viewport_dimension: f64) {
        if !delta.is_finite() {
            return;
        }
        let next = self.position + delta;
        self.position = rubber_band_clamp(
            next,
            self.min_bound,
            self.max_bound,
            viewport_dimension,
            DEFAULT_RUBBER_BAND_RESISTANCE,
        );
        self.velocity = 0.0;
    }

    /// Closed-form rest position if scrolling decelerates purely under friction (unclamped).
    #[must_use]
    pub fn projected_rest_position(&self) -> f64 {
        let lambda = self.deceleration_rate.max(1e-6);
        self.position + self.velocity / lambda
    }

    #[must_use]
    pub fn is_overscrolled(&self) -> bool {
        self.position < self.min_bound - self.epsilon
            || self.position > self.max_bound + self.epsilon
    }

    #[must_use]
    pub fn is_settled(&self) -> bool {
        !self.is_overscrolled() && self.velocity.abs() <= self.epsilon * 2.0
    }

    /// Advance scroll inertia by `dt_secs` analytically.
    /// Returns `true` if still animating after this step.
    pub fn step(&mut self, dt_secs: f64) -> bool {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return !self.is_settled();
        }
        if self.is_settled() {
            self.position = self.position.clamp(self.min_bound, self.max_bound);
            self.velocity = 0.0;
            return false;
        }

        if self.position < self.min_bound || self.position > self.max_bound {
            let bound = self.position.clamp(self.min_bound, self.max_bound);
            let mut spring = Spring {
                value: self.position,
                target: bound,
                velocity: self.velocity,
                config: self.bounce_spring,
            };
            let active = spring.step(dt_secs);
            self.position = spring.value;
            self.velocity = spring.velocity;
            return active;
        }

        // Exact exponential friction decay: v(t) = v0 * e^(-lambda * t).
        let lambda = self.deceleration_rate.max(1e-6);
        let decay = (-lambda * dt_secs).exp();
        let next_pos = self.position + self.velocity * (1.0 - decay) / lambda;
        let next_vel = self.velocity * decay;

        if next_pos < self.min_bound || next_pos > self.max_bound {
            // Find exact crossing time t_hit inside [0, dt_secs] and hand remaining time to bounce
            // spring so momentum transfers seamlessly into rubber-band overscroll!
            let bound = if next_pos < self.min_bound {
                self.min_bound
            } else {
                self.max_bound
            };
            let dist = bound - self.position;
            let ratio = if self.velocity.abs() > 1e-9 {
                (1.0 - (dist * lambda) / self.velocity).clamp(1e-12, 1.0)
            } else {
                1.0
            };
            let t_hit = (-ratio.ln() / lambda).clamp(0.0, dt_secs);
            let v_hit = self.velocity * (-lambda * t_hit).exp();
            let rem_dt = (dt_secs - t_hit).max(0.0);

            let mut spring = Spring {
                value: bound,
                target: bound,
                velocity: v_hit,
                config: self.bounce_spring,
            };
            let active = spring.step(rem_dt);
            self.position = spring.value;
            self.velocity = spring.velocity;
            active
        } else {
            self.position = next_pos;
            self.velocity = next_vel;
            if self.is_settled() {
                self.velocity = 0.0;
                false
            } else {
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn frames_to_rest(rest: Option<(f64, f64)>, from: Rect, to: Rect) -> usize {
        let mut s = SpringRect::new(from, SpringConfig::snappy());
        s.set_target(to);
        let dt = 1.0 / 60.0;
        let mut frames = 0;
        loop {
            frames += 1;
            let still = match rest {
                Some((d, v)) => s.step_to_rest(dt, d, v),
                None => s.step(dt),
            };
            if !still {
                assert_eq!(s.current(), to, "rests exactly at the target");
                return frames;
            }
            assert!(frames < 600, "never rests");
        }
    }

    /// A tile that grows to fullscreen (1500 px) stops drawing once it is within a quarter pixel
    /// and slow, about a third of its frames sooner, as the stiffness gives it.
    #[test]
    fn a_long_move_rests_within_a_quarter_pixel_sooner() {
        let from = Rect::new(14.0, 14.0, 380.0, 500.0);
        let to = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let full = frames_to_rest(None, from, to);
        let quarter = frames_to_rest(Some((0.25, 6.0)), from, to);
        assert!((43..=47).contains(&full), "{full}");
        assert!((29..=34).contains(&quarter), "{quarter}");
    }

    /// A spring that passes its target fast, as one given a new target mid-flight does, is near
    /// it but not slow, and goes on.
    #[test]
    fn a_spring_passing_its_target_fast_does_not_rest() {
        let mut s = SpringRect::new(Rect::new(0.0, 0.0, 100.0, 100.0), SpringConfig::snappy());
        s.x.value = 0.1;
        s.x.velocity = 800.0;
        assert!(s.step_to_rest(1.0 / 600.0, 0.25, 6.0));
        assert!(
            s.x.value > 0.25,
            "it went on past its target: {}",
            s.x.value
        );
    }

    /// Near the target and slow on three edges, but the fourth still far: no rest.
    #[test]
    fn every_edge_must_be_near_and_slow() {
        let mut s = SpringRect::new(Rect::new(0.0, 0.0, 100.0, 100.0), SpringConfig::snappy());
        s.set_target(Rect::new(0.1, 0.1, 100.1, 140.0));
        assert!(s.step_to_rest(1.0 / 60.0, 0.25, 6.0));
        assert_ne!(s.current(), s.target());
    }

    #[test]
    fn critically_damped_spring_converges_without_overshoot() {
        let mut s = Spring::new(0.0, SpringConfig::critically_damped(300.0));
        s.set_target(100.0);
        let mut prev = 0.0;
        for _ in 0..180 {
            s.step(1.0 / 60.0);
            assert!(s.value >= prev - 1e-9, "must increase monotonically");
            assert!(s.value <= 100.0 + 1e-9, "must not overshoot");
            prev = s.value;
        }
        assert!(s.is_settled());
        assert_eq!(s.value, 100.0);
    }

    #[test]
    fn spring_preserves_velocity_across_interruption() {
        let mut s = Spring::new(0.0, SpringConfig::snappy());
        s.set_target(200.0);
        s.step(0.05);
        let vel_before = s.velocity;
        assert!(vel_before > 100.0);
        s.set_target(50.0);
        assert_eq!(s.velocity, vel_before);
        for _ in 0..240 {
            s.step(1.0 / 60.0);
        }
        assert!(s.is_settled());
        assert_eq!(s.value, 50.0);
    }

    #[test]
    fn normalized_spring_does_not_snap_prematurely_at_pixel_epsilon() {
        let mut s = Spring::new(0.0, SpringConfig::snappy_normalized());
        s.set_target(0.04);
        assert!(
            !s.is_settled(),
            "0.04 opacity/scale delta must animate, not snap at 0.05 pixel epsilon"
        );
        assert!(s.step(1.0 / 120.0));
        assert!(s.value > 0.0 && s.value < 0.04);
    }

    #[test]
    fn underdamped_overshoots_and_overdamped_approaches_monotonically() {
        let mut under = Spring::new(
            0.0,
            SpringConfig::underdamped(250.0, 0.35, SpringUnit::Pixels),
        );
        under.set_target(100.0);
        let mut max_val = 0.0_f64;
        for _ in 0..300 {
            under.step(1.0 / 60.0);
            max_val = max_val.max(under.value);
        }
        assert!(
            max_val > 110.0,
            "underdamped spring should overshoot: {max_val}"
        );
        assert!(under.is_settled());
        assert_eq!(under.value, 100.0);

        let mut over = Spring::new(
            0.0,
            SpringConfig::overdamped(250.0, 2.5, SpringUnit::Pixels),
        );
        over.set_target(100.0);
        let mut prev = 0.0;
        for _ in 0..600 {
            over.step(1.0 / 60.0);
            assert!(over.value >= prev - 1e-9);
            assert!(over.value <= 100.0 + 1e-9);
            prev = over.value;
        }
        assert!(over.is_settled());
        assert_eq!(over.value, 100.0);
    }

    #[test]
    fn scroll_inertia_decays_and_rubber_bands_back_into_bounds() {
        let mut scroll = ScrollInertia::new(50.0, 0.0, 200.0);
        scroll.impulse(300.0);
        let rest = scroll.projected_rest_position();
        assert!(rest > 50.0);
        for _ in 0..240 {
            scroll.step(1.0 / 60.0);
        }
        assert!(scroll.is_settled());
        assert!((scroll.position - rest).abs() < 0.5);

        // Overscroll past max_bound should bounce smoothly back to 200.0.
        let mut bounce = ScrollInertia::new(190.0, 0.0, 200.0);
        bounce.impulse(1200.0);
        let mut peaked_over = false;
        for _ in 0..300 {
            bounce.step(1.0 / 60.0);
            if bounce.position > 200.5 {
                peaked_over = true;
            }
        }
        assert!(
            peaked_over,
            "strong fling near edge should overscroll smoothly"
        );
        assert!(bounce.is_settled());
        assert!((bounce.position - 200.0).abs() <= bounce.epsilon);
    }

    #[test]
    fn rubber_band_is_bounded_and_odd_symmetric() {
        let dim = 500.0;
        for x in [1.0, 25.0, 250.0, 5000.0, 1e6] {
            let pos = rubber_band(x, dim, DEFAULT_RUBBER_BAND_RESISTANCE);
            let neg = rubber_band(-x, dim, DEFAULT_RUBBER_BAND_RESISTANCE);
            assert!((pos + neg).abs() < 1e-12);
            assert!(pos > 0.0 && pos < dim);
        }
    }

    proptest! {
        #[test]
        fn analytical_spring_is_dt_invariant_across_all_damping_regimes(
            stiffness in 20.0_f64..1200.0,
            zeta in 0.1_f64..4.0,
            initial in -1000.0_f64..1000.0,
            target in -1000.0_f64..1000.0,
            velocity in -2000.0_f64..2000.0,
            dt1 in 0.001_f64..0.25,
            dt2 in 0.001_f64..0.25,
        ) {
            let cfg = SpringConfig::with_damping_ratio(stiffness, zeta, SpringUnit::Pixels);
            let s = Spring { value: initial, target, velocity, config: cfg };

            let (v_one, vel_one) = s.evaluate(dt1 + dt2);
            let (v_mid, vel_mid) = s.evaluate(dt1);
            let mid = Spring { value: v_mid, target, velocity: vel_mid, config: cfg };
            let (v_two, vel_two) = mid.evaluate(dt2);

            prop_assert!((v_one - v_two).abs() < 1e-7, "pos mismatch: {v_one} vs {v_two}");
            prop_assert!((vel_one - vel_two).abs() < 1e-5, "vel mismatch: {vel_one} vs {vel_two}");
        }

        #[test]
        fn damped_spring_energy_is_monotonically_non_increasing(
            stiffness in 20.0_f64..1000.0,
            zeta in 0.15_f64..3.5,
            initial in -500.0_f64..500.0,
            target in -500.0_f64..500.0,
            velocity in -1500.0_f64..1500.0,
            dt in 0.002_f64..0.2,
        ) {
            let cfg = SpringConfig::with_damping_ratio(stiffness, zeta, SpringUnit::Normalized);
            let s0 = Spring { value: initial, target, velocity, config: cfg };
            let e0 = s0.energy();
            let (v1, vel1) = s0.evaluate(dt);
            let s1 = Spring { value: v1, target, velocity: vel1, config: cfg };
            let e1 = s1.energy();
            prop_assert!(e1 <= e0 + 1e-6 * e0.max(1.0), "energy increased: {e0} -> {e1}");
        }

        #[test]
        fn analytical_spring_converges_to_target(
            stiffness in 40.0_f64..800.0,
            zeta in 0.25_f64..2.5,
            initial in -500.0_f64..500.0,
            target in -500.0_f64..500.0,
            velocity in -800.0_f64..800.0,
        ) {
            let cfg = SpringConfig::with_damping_ratio(stiffness, zeta, SpringUnit::Normalized);
            let mut s = Spring { value: initial, target, velocity, config: cfg };
            let active = s.step(15.0);
            prop_assert!(!active, "spring should converge within 15s: val={}, vel={}", s.value, s.velocity);
            prop_assert_eq!(s.value, target);
            prop_assert_eq!(s.velocity, 0.0);
        }
    }
}
