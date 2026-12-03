//! Shared interfaces for discovering windows and creating monitor overlays.

use std::sync::Arc;

use yuki_render::Frame;

pub type WindowId = u64;
pub type MonitorId = u64;
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy)]
pub enum SnowPointer {
    Press,
    Move,
    Release,
    Cancel,
}

pub trait FrameSource {
    fn set_windows(
        &mut self,
        windows: &[WindowInfo],
        monitor: Option<MonitorInfo>,
        ground_inset: f32,
    );
    fn active(&self, fullscreen: bool, locked: bool, idle_inhibited: bool) -> bool {
        !fullscreen && !locked && !idle_inhibited
    }
    fn paused(&mut self);
    fn pointer(&mut self, event: SnowPointer, pos: [f32; 2], time: u32);
    fn snow_input(&self, rectangles: &mut Vec<[i32; 4]>);
    fn frame(&mut self, size: (u32, u32)) -> Frame<'_>;
}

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

pub fn window_changes<'a>(
    old: &'a [WindowInfo],
    new: &'a [WindowInfo],
) -> impl Iterator<Item = WindowEvent> + 'a {
    let updated =
        new.iter().filter_map(
            move |window| match old.iter().find(|old| old.id == window.id) {
                None => Some(WindowEvent::Added(window.clone())),
                Some(old) if old != window => Some(WindowEvent::Changed(window.clone())),
                _ => None,
            },
        );
    let removed = old.iter().filter_map(move |window| {
        (!new.iter().any(|new| new.id == window.id)).then_some(WindowEvent::Removed(window.id))
    });
    updated.chain(removed)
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

    /// Creates a transparent, always-on-top overlay for a monitor.
    fn create_overlay(&mut self, monitor: &MonitorInfo) -> Result<Self::Overlay, Self::Error>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_window_snapshots_in_event_order() {
        let window = |id, z_index| WindowInfo {
            id,
            z_index,
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            },
            monitor: 1,
            floating: false,
            fullscreen: false,
            visible: true,
            workspace: "1".into(),
            class: "terminal".into(),
        };
        let old = [window(1, 0), window(2, 1), window(3, 2)];
        let new = [window(4, 0), window(2, 2), window(3, 2)];
        assert_eq!(
            window_changes(&old, &new).collect::<Vec<_>>(),
            [
                WindowEvent::Added(new[0].clone()),
                WindowEvent::Changed(new[1].clone()),
                WindowEvent::Removed(1)
            ],
        );
    }
}
