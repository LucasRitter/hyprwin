use crate::layout::Rect;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Easing {
    Linear,
    EaseInOutCubic,
    EaseOutCubic,
    CubicBezier { x1: f64, y1: f64, x2: f64, y2: f64 },
}

pub fn interpolate(from: Rect, to: Rect, progress: f64, easing: Easing) -> Rect {
    let progress = if progress.is_finite() {
        progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let progress = match easing {
        Easing::Linear => progress,
        Easing::EaseInOutCubic if progress < 0.5 => 4.0 * progress.powi(3),
        Easing::EaseInOutCubic => 1.0 - (-2.0 * progress + 2.0).powi(3) / 2.0,
        Easing::EaseOutCubic => 1.0 - (1.0 - progress).powi(3),
        Easing::CubicBezier { x1, y1, x2, y2 } => cubic_bezier(progress, x1, y1, x2, y2),
    };

    Rect {
        x: lerp(from.x, to.x, progress),
        y: lerp(from.y, to.y, progress),
        width: lerp(from.width, to.width, progress),
        height: lerp(from.height, to.height, progress),
    }
}

fn cubic_bezier(x: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    if x <= 0.0 || x >= 1.0 {
        return x.clamp(0.0, 1.0);
    }

    // x controls are in [0, 1], so x(t) is monotone and bisection remains stable
    // even when the curve has a flat tangent at either endpoint.
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..64 {
        let t = (low + high) * 0.5;
        if cubic_coordinate(t, x1, x2) < x {
            low = t;
        } else {
            high = t;
        }
    }
    cubic_coordinate((low + high) * 0.5, y1, y2).clamp(0.0, 1.0)
}

fn cubic_coordinate(t: f64, first: f64, second: f64) -> f64 {
    let inverse = 1.0 - t;
    3.0 * inverse * inverse * t * first + 3.0 * inverse * t * t * second + t * t * t
}

fn lerp(from: i32, to: i32, progress: f64) -> i32 {
    let value = f64::from(from) + (f64::from(to) - f64::from(from)) * progress;
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn interpolation_clamps_progress_and_preserves_endpoints() {
        let from = rect(-10, 20, 300, 200);
        let to = rect(90, 120, 500, 400);

        assert_eq!(interpolate(from, to, -1.0, Easing::Linear), from);
        assert_eq!(interpolate(from, to, 0.0, Easing::Linear), from);
        assert_eq!(interpolate(from, to, 1.0, Easing::Linear), to);
        assert_eq!(interpolate(from, to, 2.0, Easing::Linear), to);
    }

    #[test]
    fn easing_changes_midpoint_and_nan_starts_at_origin() {
        let from = rect(0, 0, 100, 100);
        let to = rect(100, 100, 200, 200);

        assert_eq!(interpolate(from, to, 0.5, Easing::Linear).x, 50);
        assert_eq!(interpolate(from, to, 0.5, Easing::EaseOutCubic).x, 88);
        assert_eq!(interpolate(from, to, f64::NAN, Easing::EaseOutCubic), from);
    }

    #[test]
    fn cubic_bezier_is_linear_for_diagonal_controls_and_preserves_endpoints() {
        let easing = Easing::CubicBezier {
            x1: 0.0,
            y1: 0.0,
            x2: 1.0,
            y2: 1.0,
        };
        assert_eq!(cubic_bezier(0.0, 0.0, 0.0, 1.0, 1.0), 0.0);
        assert_eq!(cubic_bezier(1.0, 0.0, 0.0, 1.0, 1.0), 1.0);
        assert!((cubic_bezier(0.25, 0.0, 0.0, 1.0, 1.0) - 0.25).abs() < 1e-12);
        assert_eq!(
            interpolate(rect(0, 0, 1, 1), rect(100, 100, 1, 1), 0.5, easing).x,
            50
        );
    }

    #[test]
    fn cubic_bezier_handles_degenerate_control_points_without_overshoot() {
        assert_eq!(cubic_bezier(0.0, 0.0, 1.0, 0.0, 1.0), 0.0);
        assert_eq!(cubic_bezier(1.0, 0.0, 1.0, 0.0, 1.0), 1.0);
        for step in 0..=100 {
            let value = cubic_bezier(step as f64 / 100.0, 0.0, 1.0, 0.0, 1.0);
            assert!((0.0..=1.0).contains(&value));
        }
    }
}
