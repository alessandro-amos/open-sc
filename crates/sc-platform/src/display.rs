//! Display modes, monitors, mode matching and point/pixel conversion.

use crate::{Error, Result};

/// A display mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayMode {
    /// Width in points.
    pub width: u32,
    /// Height in points.
    pub height: u32,
    /// Refresh rate in Hz.
    pub refresh_hz: u32,
    /// Backing scale factor (e.g. 2.0 on retina).
    pub scale_factor: f32,
    /// Whether high-DPI backing is enabled.
    pub high_dpi: bool,
}

impl DisplayMode {
    /// Creates a non-high-DPI mode with scale 1.0.
    pub fn new(width: u32, height: u32, refresh_hz: u32) -> Self {
        Self {
            width,
            height,
            refresh_hz,
            scale_factor: 1.0,
            high_dpi: false,
        }
    }

    /// Returns a copy with the given scale factor and high-DPI flag.
    pub fn with_scale(mut self, scale_factor: f32, high_dpi: bool) -> Self {
        self.scale_factor = scale_factor;
        self.high_dpi = high_dpi;
        self
    }

    /// Validates dimensions and scale.
    pub fn validate(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            return Err(Error::InvalidConfig("zero-sized display mode".into()));
        }
        if !self.scale_factor.is_finite() || self.scale_factor <= 0.0 {
            return Err(Error::InvalidConfig("bad scale factor".into()));
        }
        Ok(())
    }

    /// Width in device pixels.
    pub fn pixel_width(&self) -> u32 {
        points_to_pixels(self.width, self.scale_factor, self.high_dpi)
    }

    /// Height in device pixels.
    pub fn pixel_height(&self) -> u32 {
        points_to_pixels(self.height, self.scale_factor, self.high_dpi)
    }
}

fn effective_scale(scale: f32, high_dpi: bool) -> f32 {
    if high_dpi && scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Converts points to pixels; scale only applies when `high_dpi` is set.
pub fn points_to_pixels(points: u32, scale: f32, high_dpi: bool) -> u32 {
    let s = effective_scale(scale, high_dpi);
    ((points as f32) * s).round() as u32
}

/// Converts pixels to points; scale only applies when `high_dpi` is set.
pub fn pixels_to_points(pixels: u32, scale: f32, high_dpi: bool) -> u32 {
    let s = effective_scale(scale, high_dpi);
    ((pixels as f32) / s).round() as u32
}

/// Information about a monitor.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    /// Monitor identifier.
    pub id: u32,
    /// Human-readable name.
    pub name: String,
    /// Whether this is the primary monitor.
    pub primary: bool,
    /// Position of the monitor in desktop space.
    pub position: (i32, i32),
    /// Current desktop mode.
    pub desktop_mode: DisplayMode,
    /// Supported modes.
    pub modes: Vec<DisplayMode>,
}

impl MonitorInfo {
    /// Modes usable on this monitor's desktop, sorted and deduplicated.
    pub fn usable_modes(&self) -> Vec<DisplayMode> {
        filter_modes_for_desktop(&self.modes, &self.desktop_mode)
    }

    /// Closest supported mode to `target`.
    pub fn closest_mode(&self, target: &DisplayMode) -> Result<&DisplayMode> {
        find_closest_mode(&self.modes, target).ok_or(Error::NoModes)
    }
}

/// Finds the mode closest to `target` (size first, then refresh). Ties pick
/// the earliest mode.
pub fn find_closest_mode<'a>(
    modes: &'a [DisplayMode],
    target: &DisplayMode,
) -> Option<&'a DisplayMode> {
    let cost = |m: &DisplayMode| -> i64 {
        let dw = m.width as i64 - target.width as i64;
        let dh = m.height as i64 - target.height as i64;
        let dr = (m.refresh_hz as i64 - target.refresh_hz as i64).abs();
        (dw * dw + dh * dh) * 1000 + dr
    };
    let mut best: Option<&DisplayMode> = None;
    for m in modes {
        match best {
            Some(b) if cost(b) <= cost(m) => {}
            _ => best = Some(m),
        }
    }
    best
}

/// Keeps modes that fit inside the desktop, sorted by (w, h, hz), deduplicated.
pub fn filter_modes_for_desktop(modes: &[DisplayMode], desktop: &DisplayMode) -> Vec<DisplayMode> {
    let mut out: Vec<DisplayMode> = modes
        .iter()
        .filter(|m| m.width <= desktop.width && m.height <= desktop.height)
        .copied()
        .collect();
    out.sort_by_key(|m| (m.width, m.height, m.refresh_hz));
    out.dedup_by_key(|m| (m.width, m.height, m.refresh_hz));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(w: u32, h: u32, hz: u32) -> DisplayMode {
        DisplayMode::new(w, h, hz)
    }

    #[test]
    fn pixel_size_non_dpi() {
        let d = m(800, 600, 60).with_scale(2.0, false);
        assert_eq!(d.pixel_width(), 800);
        assert_eq!(d.pixel_height(), 600);
    }

    #[test]
    fn pixel_size_dpi() {
        let d = m(800, 600, 60).with_scale(2.0, true);
        assert_eq!(d.pixel_width(), 1600);
        assert_eq!(d.pixel_height(), 1200);
    }

    #[test]
    fn conversions_round_trip() {
        let px = points_to_pixels(721, 2.0, true);
        assert_eq!(pixels_to_points(px, 2.0, true), 721);
    }

    #[test]
    fn conversions_fractional() {
        assert_eq!(points_to_pixels(100, 1.5, true), 150);
        assert_eq!(pixels_to_points(150, 1.5, true), 100);
    }

    #[test]
    fn conversions_bad_scale_fallback() {
        assert_eq!(points_to_pixels(10, f32::NAN, true), 10);
        assert_eq!(points_to_pixels(10, -1.0, true), 10);
        assert_eq!(pixels_to_points(10, 0.0, true), 10);
        assert_eq!(points_to_pixels(10, f32::INFINITY, true), 10);
    }

    #[test]
    fn conversions_zero() {
        assert_eq!(points_to_pixels(0, 2.0, true), 0);
        assert_eq!(pixels_to_points(0, 2.0, true), 0);
    }

    #[test]
    fn validate_ok_and_errors() {
        assert!(m(1, 1, 0).validate().is_ok());
        assert!(m(0, 1, 60).validate().is_err());
        assert!(m(1, 0, 60).validate().is_err());
        assert!(m(1, 1, 60).with_scale(f32::NAN, true).validate().is_err());
        assert!(m(1, 1, 60).with_scale(0.0, true).validate().is_err());
    }

    #[test]
    fn closest_exact() {
        let modes = [m(800, 600, 60), m(1024, 768, 60), m(1920, 1080, 60)];
        let c = find_closest_mode(&modes, &m(1024, 768, 60)).unwrap();
        assert_eq!(c.width, 1024);
    }

    #[test]
    fn closest_nearest_size() {
        let modes = [m(800, 600, 60), m(1920, 1080, 60)];
        let c = find_closest_mode(&modes, &m(1280, 720, 60)).unwrap();
        assert_eq!(c.width, 800);
        let c = find_closest_mode(&modes, &m(1700, 1000, 60)).unwrap();
        assert_eq!(c.width, 1920);
    }

    #[test]
    fn closest_refresh_tiebreak() {
        let modes = [m(1024, 768, 60), m(1024, 768, 75)];
        let c = find_closest_mode(&modes, &m(1024, 768, 72)).unwrap();
        assert_eq!(c.refresh_hz, 75);
    }

    #[test]
    fn closest_tie_first_wins() {
        let modes = [m(100, 100, 60), m(100, 100, 60).with_scale(2.0, true)];
        let c = find_closest_mode(&modes, &m(100, 100, 60)).unwrap();
        assert!(!c.high_dpi);
    }

    #[test]
    fn closest_empty() {
        assert!(find_closest_mode(&[], &m(1, 1, 1)).is_none());
    }

    #[test]
    fn filter_sorts_dedups_and_limits() {
        let modes = [
            m(1920, 1080, 60),
            m(800, 600, 60),
            m(800, 600, 60),
            m(3840, 2160, 60),
            m(1024, 768, 75),
        ];
        let f = filter_modes_for_desktop(&modes, &m(1920, 1080, 60));
        let sizes: Vec<_> = f.iter().map(|x| (x.width, x.height)).collect();
        assert_eq!(sizes, vec![(800, 600), (1024, 768), (1920, 1080)]);
    }

    #[test]
    fn filter_empty() {
        assert!(filter_modes_for_desktop(&[], &m(1, 1, 1)).is_empty());
    }

    #[test]
    fn monitor_helpers() {
        let mon = MonitorInfo {
            id: 1,
            name: "Test".into(),
            primary: true,
            position: (0, 0),
            desktop_mode: m(1280, 720, 60),
            modes: vec![m(1920, 1080, 60), m(640, 480, 60), m(1280, 720, 60)],
        };
        assert_eq!(mon.usable_modes().len(), 2);
        assert_eq!(mon.closest_mode(&m(1300, 700, 60)).unwrap().width, 1280);
    }

    #[test]
    fn monitor_no_modes() {
        let mon = MonitorInfo {
            id: 0,
            name: String::new(),
            primary: false,
            position: (-5, 5),
            desktop_mode: m(1, 1, 1),
            modes: vec![],
        };
        assert_eq!(mon.closest_mode(&m(1, 1, 1)), Err(Error::NoModes));
    }
}
