//! Shared interfaces for discovering windows and creating monitor overlays.

pub type WindowId = u64;
pub type MonitorId = u64;

/// A rectangle in global desktop coordinates, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorInfo {
    pub id: MonitorId,
    pub rect: Rect,
    /// Physical pixels per logical pixel.
    pub scale: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub id: WindowId,
    pub rect: Rect,
    /// Higher values indicate windows closer to the front.
    pub z_index: i32,
    pub monitor: MonitorId,
    pub floating: bool,
    pub fullscreen: bool,
    pub visible: bool,
    pub workspace: String,
    pub class: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WindowEvent {
    Added(WindowInfo),
    Changed(WindowInfo),
    Removed(WindowId),
}

pub trait WindowProvider {
    type Error: std::error::Error;

    /// Returns a snapshot of the known windows.
    fn windows(&self) -> Result<Vec<WindowInfo>, Self::Error>;

    /// Yields pending changes without waiting for future events.
    fn changes(&mut self) -> impl Iterator<Item = Result<WindowEvent, Self::Error>> + '_;
}

pub trait OverlayHost {
    type Overlay;
    type Error: std::error::Error;

    /// Creates a transparent click throughalways on top overlay for a monitor.
    fn create_overlay(&mut self, monitor: &MonitorInfo) -> Result<Self::Overlay, Self::Error>;
}
