use serde::{Deserialize, Serialize};

use crate::geom::Rect;

/// Configuration for a damped harmonic spring.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpringConfig {
    pub stiffness: f32,
    pub damping: f32,
    pub epsilon: f32,
}

impl SpringConfig {
    /// Critically damped spring ($\zeta = 1$, fastest convergence without overshoot).
    #[must_use]
    pub fn critically_damped(stiffness: f32) -> Self {
        let stiffness = stiffness.max(1.0);
        Self {
            stiffness,
            damping: 2.0 * stiffness.sqrt(),
            epsilon: 0.05,
        }
    }

    #[must_use]
    pub fn snappy() -> Self {
        Self::critically_damped(420.0)
    }

    #[must_use]
    pub fn gentle() -> Self {
        Self::critically_damped(220.0)
    }
}

impl Default for SpringConfig {
    fn default() -> Self {
        Self::snappy()
    }
}

/// 1D spring that preserves velocity across rapid target interruptions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub config: SpringConfig,
}

impl Spring {
    #[must_use]
    pub const fn new(initial: f32, config: SpringConfig) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            config,
        }
    }

    /// Update the spring target while preserving current position and velocity.
    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    /// Immediately jump to `value` with zero velocity.
    pub fn snap_to(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    #[must_use]
    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() <= self.config.epsilon
            && self.velocity.abs() <= self.config.epsilon * 2.0
    }

    /// Advance the spring by `dt_secs` using sub-stepped semi-implicit Euler integration
    /// so large frame deltas remain unconditionally stable.
    /// Returns `true` if still animating after this step.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        if dt_secs <= 0.0 {
            return !self.is_settled();
        }
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        const MAX_SUBSTEP: f32 = 1.0 / 240.0;
        let mut remaining = dt_secs.min(0.25);
        while remaining > 0.0 {
            let dt = remaining.min(MAX_SUBSTEP);
            let displacement = self.value - self.target;
            let accel = -self.config.stiffness * displacement - self.config.damping * self.velocity;
            self.velocity += accel * dt;
            self.value += self.velocity * dt;
            remaining -= dt;
        }

        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

/// 4-channel spring animating a `Rect`'s origin and size smoothly.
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
            x: Spring::new(initial.x, config),
            y: Spring::new(initial.y, config),
            w: Spring::new(initial.w, config),
            h: Spring::new(initial.h, config),
        }
    }

    #[must_use]
    pub const fn current(&self) -> Rect {
        Rect::new(self.x.value, self.y.value, self.w.value, self.h.value)
    }

    #[must_use]
    pub const fn target(&self) -> Rect {
        Rect::new(self.x.target, self.y.target, self.w.target, self.h.target)
    }

    pub fn set_target(&mut self, target: Rect) {
        self.x.set_target(target.x);
        self.y.set_target(target.y);
        self.w.set_target(target.w);
        self.h.set_target(target.h);
    }

    pub fn snap_to(&mut self, rect: Rect) {
        self.x.snap_to(rect.x);
        self.y.snap_to(rect.y);
        self.w.snap_to(rect.w);
        self.h.snap_to(rect.h);
    }

    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.x.is_settled() && self.y.is_settled() && self.w.is_settled() && self.h.is_settled()
    }

    pub fn step(&mut self, dt_secs: f32) -> bool {
        let ax = self.x.step(dt_secs);
        let ay = self.y.step(dt_secs);
        let aw = self.w.step(dt_secs);
        let ah = self.h.step(dt_secs);
        ax || ay || aw || ah
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critically_damped_spring_converges_without_overshoot() {
        let mut s = Spring::new(0.0, SpringConfig::critically_damped(300.0));
        s.set_target(100.0);
        let mut prev = 0.0;
        for _ in 0..180 {
            s.step(1.0 / 60.0);
            assert!(s.value >= prev - 1e-4, "must increase monotonically");
            assert!(s.value <= 100.0 + 1e-3, "must not overshoot");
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
}
