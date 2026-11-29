use crate::layout::Rect;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Easing {
    Linear,
    EaseInOutCubic,
    EaseOutCubic,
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
    };

    Rect {
        x: lerp(from.x, to.x, progress),
        y: lerp(from.y, to.y, progress),
        width: lerp(from.width, to.width, progress),
        height: lerp(from.height, to.height, progress),
    }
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
}
