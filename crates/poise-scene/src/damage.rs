use poise_math::Rect;

/// Per-output damage accumulator with blur-radius expansion.
#[derive(Debug, Default, Clone)]
pub struct DamageTracker {
    rects: Vec<Rect>,
    full_damage: bool,
}

impl DamageTracker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            rects: Vec::new(),
            full_damage: true,
        }
    }

    pub fn mark_full(&mut self) {
        self.full_damage = true;
        self.rects.clear();
    }

    pub fn add_rect(&mut self, rect: Rect) {
        if self.full_damage || rect.is_empty() {
            return;
        }
        self.rects.push(rect);
        if self.rects.len() > 64 {
            let merged = self.rects.drain(..).fold(Rect::ZERO, |acc, r| acc.union(r));
            self.rects.push(merged);
        }
    }

    /// Expand any damage rect intersecting a blurred region by `blur_radius`
    /// so Dual-Kawase blur halos never leave stale edges.
    pub fn expand_for_blur(&mut self, blur_region: Rect, blur_radius: f32) {
        if self.full_damage || blur_radius <= 0.0 || blur_region.is_empty() {
            return;
        }
        let mut expanded = Vec::new();
        for r in &self.rects {
            if let Some(hit) = r.intersection(blur_region) {
                expanded.push(hit.expand(blur_radius));
            }
        }
        self.rects.extend(expanded);
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.full_damage || !self.rects.is_empty()
    }

    /// Non-destructively resolve damage rects clipped to `output_bounds` (for multi-output frames).
    #[must_use]
    pub fn clipped(&self, output_bounds: Rect) -> Vec<Rect> {
        if self.full_damage {
            return if output_bounds.is_empty() {
                Vec::new()
            } else {
                vec![output_bounds]
            };
        }
        self.rects
            .iter()
            .filter_map(|r| r.intersection(output_bounds))
            .collect()
    }

    /// Clear all accumulated damage after every output has consumed it.
    pub fn clear(&mut self) {
        self.full_damage = false;
        self.rects.clear();
    }

    /// Resolve damage rects clipped to `output_bounds` and reset tracker for the next frame.
    pub fn take_clipped(&mut self, output_bounds: Rect) -> Vec<Rect> {
        let out = self.clipped(output_bounds);
        self.clear();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_damage_expands_intersecting_damage() {
        let mut tracker = DamageTracker::new();
        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let _ = tracker.take_clipped(output);

        tracker.add_rect(Rect::new(100.0, 100.0, 50.0, 50.0));
        tracker.expand_for_blur(Rect::new(80.0, 80.0, 200.0, 200.0), 16.0);
        let taken = tracker.take_clipped(output);
        assert!(
            taken
                .iter()
                .any(|r| r.approx_eq(Rect::new(84.0, 84.0, 82.0, 82.0), 0.1))
        );
    }
}
