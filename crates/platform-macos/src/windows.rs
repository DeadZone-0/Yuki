use std::time::Duration;

use yuki_platform::{MonitorId, MonitorInfo, Rect, WindowInfo};

const MIN_ALPHA: f64 = 0.01;
const MIN_WINDOW_EXTENT: f64 = 24.0;
const FULLSCREEN_TOLERANCE: f64 = 1.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayGeometry {
    pub info: MonitorInfo,
    pub ground_inset: f64,
    pub refresh_interval: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawCgWindow {
    pub id: u64,
    pub owner_pid: i64,
    pub layer: i64,
    pub alpha: f64,
    pub bounds: Rect,
    pub owner: String,
    pub title: Option<String>,
    pub onscreen: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub windows: Vec<WindowInfo>,
    pub all_other_titles_empty: bool,
}

// AppKit origin is bottom-left on main display; CG origin is top-left. Self-inverse on Y.
pub fn flip_display_y(main_screen_height: f64, y: f64, height: f64) -> f64 {
    main_screen_height - (y + height)
}

pub fn appkit_rect_to_cg(main_screen_height: f64, x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect {
        x,
        y: flip_display_y(main_screen_height, y, height),
        width,
        height,
    }
}

pub fn ground_inset_from_appkit(frame_y: f64, frame_height: f64, visible_y: f64) -> f64 {
    if !frame_height.is_finite() || frame_height <= 0.0 {
        return 0.0;
    }
    (visible_y - frame_y).clamp(0.0, frame_height)
}

fn finite_rect(rect: Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

fn overlap_area(a: Rect, b: Rect) -> f64 {
    let width = ((a.x + a.width).min(b.x + b.width) - a.x.max(b.x)).max(0.0);
    let height = ((a.y + a.height).min(b.y + b.height) - a.y.max(b.y)).max(0.0);
    width * height
}

fn is_system_chrome(owner: &str) -> bool {
    matches!(
        owner.trim(),
        "Dock"
            | "Window Server"
            | "WindowManager"
            | "SystemUIServer"
            | "ControlCenter"
            | "NotificationCenter"
    )
}

pub fn covers_display(window: Rect, display: Rect) -> bool {
    finite_rect(window)
        && finite_rect(display)
        && display.width > 0.0
        && display.height > 0.0
        && window.x <= display.x + FULLSCREEN_TOLERANCE
        && window.y <= display.y + FULLSCREEN_TOLERANCE
        && window.x + window.width >= display.x + display.width - FULLSCREEN_TOLERANCE
        && window.y + window.height >= display.y + display.height - FULLSCREEN_TOLERANCE
}

pub fn snapshot_from_raw(
    raw: &[RawCgWindow],
    displays: &[DisplayGeometry],
    own_pid: i64,
) -> Snapshot {
    if displays.is_empty() {
        return Snapshot::default();
    }

    let mut kept = Vec::with_capacity(raw.len());
    let mut all_titles_empty = true;

    for entry in raw {
        if entry.layer != 0
            || !entry.onscreen
            || entry.owner_pid == own_pid
            || is_system_chrome(&entry.owner)
            || !entry.alpha.is_finite()
            || entry.alpha <= MIN_ALPHA
            || !finite_rect(entry.bounds)
            || entry.bounds.width < MIN_WINDOW_EXTENT
            || entry.bounds.height < MIN_WINDOW_EXTENT
        {
            continue;
        }

        let Some(display) = displays
            .iter()
            .filter_map(|d| {
                let area = overlap_area(entry.bounds, d.info.rect);
                (area > 0.0).then_some((area, d.info))
            })
            .max_by(|(a, _), (b, _)| a.total_cmp(b))
            .map(|(_, info)| info)
        else {
            continue;
        };

        all_titles_empty &= entry
            .title
            .as_deref()
            .is_none_or(|title| title.trim().is_empty());
        kept.push((entry, display));
    }

    let count = kept.len();
    let windows = kept
        .into_iter()
        .enumerate()
        .map(|(front_idx, (entry, display))| WindowInfo {
            id: entry.id,
            rect: entry.bounds,
            z_index: i32::try_from(count - 1 - front_idx).unwrap_or(0),
            monitor: display.id,
            floating: false,
            fullscreen: covers_display(entry.bounds, display.rect),
            visible: true,
            workspace: String::new(),
            class: entry.owner.clone(),
        })
        .collect();

    Snapshot {
        windows,
        all_other_titles_empty: count > 0 && all_titles_empty,
    }
}

pub fn fullscreen_on_display(windows: &[WindowInfo], monitor: MonitorId) -> bool {
    windows
        .iter()
        .any(|window| window.monitor == monitor && window.visible && window.fullscreen)
}

#[cfg(target_os = "macos")]
mod cg {
    use std::{ffi::c_void, time::Duration};

    use objc2_app_kit::NSScreen;
    use objc2_core_foundation::{
        CFBoolean, CFDictionary, CFIndex, CFNumber, CFString, CFType, CGRect, ConcreteType,
    };
    use objc2_core_graphics::{
        CGDirectDisplayID, CGDisplayBounds, CGMainDisplayID, CGPreflightScreenCaptureAccess,
        CGRectMakeWithDictionaryRepresentation, CGSessionCopyCurrentDictionary,
        CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowAlpha,
        kCGWindowBounds, kCGWindowIsOnscreen, kCGWindowLayer, kCGWindowName, kCGWindowNumber,
        kCGWindowOwnerName, kCGWindowOwnerPID,
    };
    use objc2_foundation::{MainThreadMarker, NSNumber, NSString};
    use yuki_platform::{Rect, WindowInfo};

    use super::{
        DisplayGeometry, RawCgWindow, Snapshot, appkit_rect_to_cg, ground_inset_from_appkit,
        snapshot_from_raw,
    };

    #[derive(Debug, thiserror::Error)]
    pub enum WindowError {
        #[error("CGWindowListCopyWindowInfo returned null")]
        WindowList,
    }

    unsafe fn cf_downcast<'a, T: ConcreteType>(ptr: *const c_void) -> Option<&'a T> {
        (!ptr.is_null())
            .then(|| unsafe { &*ptr.cast::<CFType>() }.downcast_ref::<T>())
            .flatten()
    }

    fn dict_get<'a, T: ConcreteType>(dict: &'a CFDictionary, key: &CFString) -> Option<&'a T> {
        let key_ptr: *const CFString = key;
        unsafe { cf_downcast(dict.as_opaque().value(key_ptr.cast())) }
    }

    fn screen_display_id(screen: &NSScreen) -> Option<CGDirectDisplayID> {
        let obj = screen
            .deviceDescription()
            .objectForKey(&NSString::from_str("NSScreenNumber"))?;
        Some(obj.downcast::<NSNumber>().ok()?.unsignedIntValue())
    }

    pub fn query_displays(
        mtm: MainThreadMarker,
        refresh_interval: impl Fn(CGDirectDisplayID) -> Duration,
    ) -> Option<(f64, Vec<DisplayGeometry>)> {
        let screens = NSScreen::screens(mtm);
        let main_id = CGMainDisplayID();
        let mut main_height = None;
        let mut first_height = None;
        let mut parsed = Vec::with_capacity(screens.count());

        for idx in 0..screens.count() {
            let screen = screens.objectAtIndex(idx);
            let Some(display_id) = screen_display_id(&screen).filter(|&id| id != 0) else {
                continue;
            };
            let frame = screen.frame();
            if !frame.size.width.is_finite()
                || !frame.size.height.is_finite()
                || frame.size.width <= 0.0
                || frame.size.height <= 0.0
            {
                continue;
            }
            first_height.get_or_insert(frame.size.height);
            if display_id == main_id {
                main_height = Some(frame.size.height);
            }
            parsed.push((
                display_id,
                frame,
                screen.visibleFrame(),
                screen.backingScaleFactor().max(1.0),
            ));
        }

        let main_screen_height = main_height.or(first_height).or_else(|| {
            let h = CGDisplayBounds(main_id).size.height;
            (h.is_finite() && h > 0.0).then_some(h)
        })?;

        let displays = parsed
            .into_iter()
            .map(|(display_id, frame, visible, scale)| DisplayGeometry {
                info: yuki_platform::MonitorInfo {
                    id: u64::from(display_id),
                    rect: appkit_rect_to_cg(
                        main_screen_height,
                        frame.origin.x,
                        frame.origin.y,
                        frame.size.width,
                        frame.size.height,
                    ),
                    scale,
                },
                ground_inset: ground_inset_from_appkit(
                    frame.origin.y,
                    frame.size.height,
                    visible.origin.y,
                ),
                refresh_interval: refresh_interval(display_id),
            })
            .collect();

        Some((main_screen_height, displays))
    }

    fn read_cg_window(dict: &CFDictionary) -> Option<RawCgWindow> {
        let (id, layer, owner_pid, alpha, bounds_dict, onscreen, owner, title) = unsafe {
            (
                dict_get::<CFNumber>(dict, kCGWindowNumber)?.as_i64()?,
                dict_get::<CFNumber>(dict, kCGWindowLayer)?.as_i64()?,
                dict_get::<CFNumber>(dict, kCGWindowOwnerPID).and_then(CFNumber::as_i64),
                dict_get::<CFNumber>(dict, kCGWindowAlpha).and_then(CFNumber::as_f64),
                dict_get::<CFDictionary>(dict, kCGWindowBounds)?,
                dict_get::<CFBoolean>(dict, kCGWindowIsOnscreen).is_none_or(CFBoolean::as_bool),
                dict_get::<CFString>(dict, kCGWindowOwnerName)
                    .map(CFString::to_string)
                    .unwrap_or_default(),
                dict_get::<CFString>(dict, kCGWindowName).map(CFString::to_string),
            )
        };
        let mut rect = CGRect::default();
        if !unsafe { CGRectMakeWithDictionaryRepresentation(Some(bounds_dict), &mut rect) } {
            return None;
        }
        Some(RawCgWindow {
            id: u64::try_from(id).ok()?,
            owner_pid: owner_pid.unwrap_or(-1),
            layer,
            alpha: alpha.unwrap_or(1.0),
            bounds: Rect {
                x: rect.origin.x,
                y: rect.origin.y,
                width: rect.size.width,
                height: rect.size.height,
            },
            owner,
            title,
            onscreen,
        })
    }

    pub fn is_screen_locked() -> bool {
        let Some(session) = CGSessionCopyCurrentDictionary() else {
            return false;
        };
        let key = CFString::from_static_str("CGSSessionScreenIsLocked");
        dict_get::<CFBoolean>(&session, &key).is_some_and(CFBoolean::as_bool)
    }

    pub struct MacosWindows {
        pub(crate) main_screen_height: f64,
        displays: Vec<DisplayGeometry>,
        pub(crate) windows: Vec<WindowInfo>,
        own_pid: i64,
        noted_missing_titles: bool,
        pub(crate) revision: u64,
    }

    impl MacosWindows {
        pub fn new() -> Self {
            Self {
                main_screen_height: 0.0,
                displays: Vec::new(),
                windows: Vec::new(),
                own_pid: i64::from(std::process::id()),
                noted_missing_titles: false,
                revision: 0,
            }
        }

        pub fn set_displays(
            &mut self,
            main_screen_height: f64,
            displays: Vec<DisplayGeometry>,
        ) -> bool {
            let changed = (self.main_screen_height - main_screen_height).abs() > f64::EPSILON
                || self.displays != displays;
            if !changed {
                return false;
            }
            self.main_screen_height = main_screen_height;
            self.displays = displays;
            self.revision += 1;
            true
        }

        fn poll_snapshot(&self) -> Result<Snapshot, WindowError> {
            let options =
                CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
            let array = CGWindowListCopyWindowInfo(options, kCGNullWindowID)
                .ok_or(WindowError::WindowList)?;
            let mut raw = Vec::with_capacity(array.len());
            for idx in 0..array.len() {
                let dict = unsafe {
                    cf_downcast::<CFDictionary>(array.as_opaque().value_at_index(idx as CFIndex))
                };
                if let Some(entry) = dict.and_then(read_cg_window) {
                    raw.push(entry);
                }
            }
            Ok(snapshot_from_raw(&raw, &self.displays, self.own_pid))
        }

        pub fn refresh(&mut self) -> Result<bool, WindowError> {
            let snapshot = self.poll_snapshot()?;
            if snapshot.all_other_titles_empty && !self.noted_missing_titles {
                self.noted_missing_titles = true;
                tracing::info!(
                    screen_recording_granted = CGPreflightScreenCaptureAccess(),
                    "kCGWindowName came back empty; Screen Recording permission is not needed for window bounds or owner names"
                );
            }
            if snapshot.windows == self.windows {
                return Ok(false);
            }
            self.windows = snapshot.windows;
            self.revision += 1;
            Ok(true)
        }
    }
}

#[cfg(target_os = "macos")]
pub use cg::{MacosWindows, WindowError, is_screen_locked, query_displays};

#[cfg(test)]
mod tests {
    use super::*;

    fn display(
        id: MonitorId,
        main_height: f64,
        appkit_frame: (f64, f64, f64, f64),
        scale: f64,
        visible_y: f64,
    ) -> DisplayGeometry {
        let (x, y, width, height) = appkit_frame;
        DisplayGeometry {
            info: MonitorInfo {
                id,
                rect: appkit_rect_to_cg(main_height, x, y, width, height),
                scale,
            },
            ground_inset: ground_inset_from_appkit(y, height, visible_y),
            refresh_interval: Duration::from_secs_f64(1.0 / 60.0),
        }
    }

    fn cg_window(id: u64, owner: &str, bounds: Rect) -> RawCgWindow {
        RawCgWindow {
            id,
            owner_pid: 100 + id as i64,
            layer: 0,
            alpha: 1.0,
            bounds,
            owner: owner.into(),
            title: Some(format!("Window {id}")),
            onscreen: true,
        }
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn converts_multi_display_appkit_frames_and_retina_scales_to_cg() {
        let main = display(1, 982.0, (0.0, 0.0, 1512.0, 982.0), 2.0, 68.0);
        let right = display(2, 982.0, (1512.0, 0.0, 1920.0, 1080.0), 1.0, 0.0);
        let below = display(3, 982.0, (0.0, -1080.0, 1920.0, 1080.0), 2.0, -1010.0);

        assert_eq!(main.info.rect, rect(0.0, 0.0, 1512.0, 982.0));
        assert_eq!(main.ground_inset, 68.0);
        assert_eq!(main.info.scale, 2.0);

        assert_eq!(right.info.rect, rect(1512.0, -98.0, 1920.0, 1080.0));
        assert_eq!(right.ground_inset, 0.0);
        assert_eq!(right.info.scale, 1.0);

        assert_eq!(below.info.rect, rect(0.0, 982.0, 1920.0, 1080.0));
        assert_eq!(below.ground_inset, 70.0);
    }

    #[test]
    fn filters_layers_system_chrome_own_pid_tiny_and_transparent_windows() {
        let displays = [display(1, 900.0, (0.0, 0.0, 1440.0, 900.0), 2.0, 60.0)];
        let own_pid = 9999;

        let mut menubar = cg_window(1, "Window Server", rect(0.0, 0.0, 1440.0, 24.0));
        menubar.layer = 24;
        let dock = cg_window(2, "Dock", rect(0.0, 840.0, 1440.0, 60.0));
        let mut own_overlay = cg_window(3, "yuki", rect(0.0, 0.0, 1440.0, 900.0));
        own_overlay.owner_pid = own_pid;
        let tiny = cg_window(4, "Helper", rect(20.0, 20.0, 12.0, 12.0));
        let mut transparent = cg_window(5, "Ghost", rect(100.0, 100.0, 300.0, 200.0));
        transparent.alpha = 0.0;
        let offscreen = cg_window(6, "Hidden", rect(5000.0, 100.0, 300.0, 200.0));
        let front = cg_window(7, "Terminal", rect(200.0, 120.0, 700.0, 500.0));
        let back = cg_window(8, "Finder", rect(100.0, 100.0, 600.0, 400.0));

        let snapshot = snapshot_from_raw(
            &[
                menubar,
                dock,
                own_overlay,
                tiny,
                transparent,
                offscreen,
                front,
                back,
            ],
            &displays,
            own_pid,
        );

        assert_eq!(snapshot.windows.len(), 2);
        assert_eq!(snapshot.windows[0].id, 7);
        assert_eq!(snapshot.windows[0].z_index, 1);
        assert_eq!(snapshot.windows[0].class, "Terminal");
        assert_eq!(snapshot.windows[1].id, 8);
        assert_eq!(snapshot.windows[1].z_index, 0);
        assert!(!snapshot.all_other_titles_empty);
    }

    #[test]
    fn assigns_windows_by_max_overlap_and_detects_per_display_fullscreen() {
        let displays = [
            display(1, 900.0, (0.0, 0.0, 1440.0, 900.0), 2.0, 60.0),
            display(2, 900.0, (1440.0, 0.0, 1920.0, 1080.0), 1.0, 0.0),
        ];

        let straddling = cg_window(10, "Safari", rect(1340.0, 80.0, 800.0, 600.0));
        let zoomed = cg_window(11, "Code", rect(0.0, 25.0, 1440.0, 815.0));
        let fullscreen = cg_window(12, "VLC", rect(1440.0, -180.0, 1920.0, 1080.0));

        let snapshot = snapshot_from_raw(&[straddling, zoomed, fullscreen], &displays, 1);
        assert_eq!(snapshot.windows[0].monitor, 2);
        assert!(!snapshot.windows[0].fullscreen);
        assert_eq!(snapshot.windows[1].monitor, 1);
        assert!(!snapshot.windows[1].fullscreen);
        assert_eq!(snapshot.windows[2].monitor, 2);
        assert!(snapshot.windows[2].fullscreen);

        assert!(!fullscreen_on_display(&snapshot.windows, 1));
        assert!(fullscreen_on_display(&snapshot.windows, 2));
    }

    #[test]
    fn flags_when_all_other_window_names_come_back_empty() {
        let displays = [display(1, 900.0, (0.0, 0.0, 1440.0, 900.0), 2.0, 60.0)];

        let mut w1 = cg_window(1, "Terminal", rect(50.0, 50.0, 600.0, 400.0));
        w1.title = None;
        let mut w2 = cg_window(2, "Safari", rect(150.0, 80.0, 700.0, 500.0));
        w2.title = Some(String::new());

        let snapshot = snapshot_from_raw(&[w1, w2], &displays, 1);
        assert!(snapshot.all_other_titles_empty);
    }
}
