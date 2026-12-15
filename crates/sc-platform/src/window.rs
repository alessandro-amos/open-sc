//! Window configuration, state, events and a headless backend.

use crate::display::points_to_pixels;
use crate::{Error, Result};
use std::collections::VecDeque;

/// Window presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Regular window.
    Windowed,
    /// Borderless desktop-sized window.
    BorderlessFullscreen,
    /// Exclusive fullscreen with mode switch.
    ExclusiveFullscreen,
}

/// Window creation parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowConfig {
    /// Title.
    pub title: String,
    /// Width in points.
    pub width: u32,
    /// Height in points.
    pub height: u32,
    /// Presentation mode.
    pub mode: WindowMode,
    /// High-DPI backing enabled.
    pub high_dpi: bool,
    /// Vertical sync.
    pub vsync: bool,
    /// User-resizable.
    pub resizable: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "open-sc".into(),
            width: 1280,
            height: 720,
            mode: WindowMode::Windowed,
            high_dpi: true,
            vsync: true,
            resizable: true,
        }
    }
}

impl WindowConfig {
    /// Validates the configuration.
    pub fn validate(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            return Err(Error::InvalidConfig("zero-sized window".into()));
        }
        Ok(())
    }
}

/// Events emitted by a window.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowEvent {
    /// Size in points changed.
    Resized {
        /// New width.
        width: u32,
        /// New height.
        height: u32,
    },
    /// Focus gained.
    FocusGained,
    /// Focus lost.
    FocusLost,
    /// Window minimized.
    Minimized,
    /// Window restored.
    Restored,
    /// Close requested.
    CloseRequested,
    /// Scale factor changed.
    ScaleFactorChanged(f32),
}

/// Mutable window state.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowState {
    /// Presentation mode.
    pub mode: WindowMode,
    /// High-DPI toggle.
    pub high_dpi: bool,
    /// Vsync toggle.
    pub vsync: bool,
    /// Cursor visibility.
    pub cursor_visible: bool,
    /// Cursor grabbed to window.
    pub cursor_grabbed: bool,
    /// Has focus.
    pub focused: bool,
    /// Is minimized.
    pub minimized: bool,
    /// Width in points.
    pub width: u32,
    /// Height in points.
    pub height: u32,
    /// Display scale factor.
    pub scale_factor: f32,
    /// A close was requested.
    pub close_requested: bool,
}

impl WindowState {
    /// Initial state from a configuration.
    pub fn from_config(c: &WindowConfig) -> Self {
        Self {
            mode: c.mode,
            high_dpi: c.high_dpi,
            vsync: c.vsync,
            cursor_visible: true,
            cursor_grabbed: false,
            focused: true,
            minimized: false,
            width: c.width,
            height: c.height,
            scale_factor: 1.0,
            close_requested: false,
        }
    }

    /// Applies an event to the state.
    pub fn apply_event(&mut self, ev: &WindowEvent) {
        match ev {
            WindowEvent::Resized { width, height } => {
                self.width = *width;
                self.height = *height;
            }
            WindowEvent::FocusGained => self.focused = true,
            WindowEvent::FocusLost => self.focused = false,
            WindowEvent::Minimized => {
                self.minimized = true;
                self.focused = false;
            }
            WindowEvent::Restored => self.minimized = false,
            WindowEvent::CloseRequested => self.close_requested = true,
            WindowEvent::ScaleFactorChanged(s) => {
                if s.is_finite() && *s > 0.0 {
                    self.scale_factor = *s;
                }
            }
        }
    }

    /// Framebuffer size in pixels.
    pub fn framebuffer_size(&self) -> (u32, u32) {
        (
            points_to_pixels(self.width, self.scale_factor, self.high_dpi),
            points_to_pixels(self.height, self.scale_factor, self.high_dpi),
        )
    }
}

/// Window backend abstraction.
pub trait WindowBackend {
    /// Current state.
    fn state(&self) -> &WindowState;
    /// Sets the presentation mode.
    fn set_mode(&mut self, mode: WindowMode) -> Result<()>;
    /// Toggles high-DPI.
    fn set_high_dpi(&mut self, enabled: bool);
    /// Toggles vsync.
    fn set_vsync(&mut self, enabled: bool);
    /// Shows/hides the cursor.
    fn set_cursor_visible(&mut self, visible: bool);
    /// Grabs/releases the cursor.
    fn set_cursor_grabbed(&mut self, grabbed: bool);
    /// Sets the title.
    fn set_title(&mut self, title: &str);
    /// Resizes the window in points.
    fn resize(&mut self, width: u32, height: u32) -> Result<()>;
    /// Pops the next pending event.
    fn poll_event(&mut self) -> Option<WindowEvent>;
    /// Presents the back buffer.
    fn swap_buffers(&mut self);
    /// Framebuffer size in pixels.
    fn framebuffer_size(&self) -> (u32, u32) {
        self.state().framebuffer_size()
    }
}

/// Headless window with an injectable event queue.
#[derive(Debug, Clone)]
pub struct HeadlessWindow {
    title: String,
    state: WindowState,
    events: VecDeque<WindowEvent>,
    swaps: u64,
}

impl HeadlessWindow {
    /// Creates a headless window after validating the config.
    pub fn new(config: &WindowConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            title: config.title.clone(),
            state: WindowState::from_config(config),
            events: VecDeque::new(),
            swaps: 0,
        })
    }

    /// Sets the initial scale factor (ignored when invalid).
    pub fn with_scale_factor(mut self, scale: f32) -> Self {
        self.state.apply_event(&WindowEvent::ScaleFactorChanged(scale));
        self
    }

    /// Injects an event: it updates state and is queued for polling.
    pub fn inject_event(&mut self, ev: WindowEvent) {
        self.state.apply_event(&ev);
        self.events.push_back(ev);
    }

    /// Current title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Number of swaps performed.
    pub fn swap_count(&self) -> u64 {
        self.swaps
    }
}

impl WindowBackend for HeadlessWindow {
    fn state(&self) -> &WindowState {
        &self.state
    }

    fn set_mode(&mut self, mode: WindowMode) -> Result<()> {
        self.state.mode = mode;
        Ok(())
    }

    fn set_high_dpi(&mut self, enabled: bool) {
        self.state.high_dpi = enabled;
    }

    fn set_vsync(&mut self, enabled: bool) {
        self.state.vsync = enabled;
    }

    fn set_cursor_visible(&mut self, visible: bool) {
        self.state.cursor_visible = visible;
    }

    fn set_cursor_grabbed(&mut self, grabbed: bool) {
        self.state.cursor_grabbed = grabbed;
    }

    fn set_title(&mut self, title: &str) {
        self.title = title.to_string();
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(Error::InvalidConfig("zero-sized window".into()));
        }
        self.inject_event(WindowEvent::Resized { width, height });
        Ok(())
    }

    fn poll_event(&mut self) -> Option<WindowEvent> {
        self.events.pop_front()
    }

    fn swap_buffers(&mut self) {
        self.swaps += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win() -> HeadlessWindow {
        HeadlessWindow::new(&WindowConfig::default()).unwrap()
    }

    #[test]
    fn default_config_valid() {
        assert!(WindowConfig::default().validate().is_ok());
    }

    #[test]
    fn invalid_config_rejected() {
        let c = WindowConfig {
            width: 0,
            ..WindowConfig::default()
        };
        assert!(HeadlessWindow::new(&c).is_err());
        let c = WindowConfig {
            height: 0,
            ..WindowConfig::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn initial_state() {
        let w = win();
        let s = w.state();
        assert!(s.focused && !s.minimized && s.cursor_visible && !s.cursor_grabbed);
        assert_eq!((s.width, s.height), (1280, 720));
        assert_eq!(w.title(), "open-sc");
    }

    #[test]
    fn set_mode_changes() {
        let mut w = win();
        w.set_mode(WindowMode::ExclusiveFullscreen).unwrap();
        assert_eq!(w.state().mode, WindowMode::ExclusiveFullscreen);
        w.set_mode(WindowMode::BorderlessFullscreen).unwrap();
        assert_eq!(w.state().mode, WindowMode::BorderlessFullscreen);
    }

    #[test]
    fn toggles() {
        let mut w = win();
        w.set_vsync(false);
        w.set_cursor_visible(false);
        w.set_cursor_grabbed(true);
        w.set_high_dpi(false);
        let s = w.state();
        assert!(!s.vsync && !s.cursor_visible && s.cursor_grabbed && !s.high_dpi);
    }

    #[test]
    fn title_set() {
        let mut w = win();
        w.set_title("SimCity");
        assert_eq!(w.title(), "SimCity");
    }

    #[test]
    fn resize_emits_event() {
        let mut w = win();
        w.resize(640, 480).unwrap();
        assert_eq!(
            w.poll_event(),
            Some(WindowEvent::Resized {
                width: 640,
                height: 480
            })
        );
        assert_eq!(w.poll_event(), None);
        assert_eq!(w.state().width, 640);
    }

    #[test]
    fn resize_zero_fails() {
        let mut w = win();
        assert!(w.resize(0, 10).is_err());
        assert!(w.resize(10, 0).is_err());
        assert_eq!(w.poll_event(), None);
    }

    #[test]
    fn focus_and_minimize() {
        let mut w = win();
        w.inject_event(WindowEvent::Minimized);
        assert!(w.state().minimized && !w.state().focused);
        w.inject_event(WindowEvent::Restored);
        w.inject_event(WindowEvent::FocusGained);
        assert!(!w.state().minimized && w.state().focused);
        w.inject_event(WindowEvent::FocusLost);
        assert!(!w.state().focused);
    }

    #[test]
    fn close_requested() {
        let mut w = win();
        w.inject_event(WindowEvent::CloseRequested);
        assert!(w.state().close_requested);
    }

    #[test]
    fn events_fifo() {
        let mut w = win();
        w.inject_event(WindowEvent::FocusLost);
        w.inject_event(WindowEvent::FocusGained);
        assert_eq!(w.poll_event(), Some(WindowEvent::FocusLost));
        assert_eq!(w.poll_event(), Some(WindowEvent::FocusGained));
    }

    #[test]
    fn framebuffer_scaling() {
        let mut w = win().with_scale_factor(2.0);
        assert_eq!(w.framebuffer_size(), (2560, 1440));
        w.set_high_dpi(false);
        assert_eq!(w.framebuffer_size(), (1280, 720));
    }

    #[test]
    fn invalid_scale_ignored() {
        let w = win().with_scale_factor(f32::NAN);
        assert!((w.state().scale_factor - 1.0).abs() < 1e-6);
        let w = win().with_scale_factor(-2.0);
        assert!((w.state().scale_factor - 1.0).abs() < 1e-6);
    }

    #[test]
    fn swap_counts() {
        let mut w = win();
        w.swap_buffers();
        w.swap_buffers();
        assert_eq!(w.swap_count(), 2);
    }

    #[test]
    fn backend_object_safe() {
        let mut w = win();
        let b: &mut dyn WindowBackend = &mut w;
        b.swap_buffers();
        assert!(b.poll_event().is_none());
    }
}
