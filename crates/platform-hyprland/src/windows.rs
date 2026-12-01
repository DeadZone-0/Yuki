use std::{
    cmp::Reverse,
    env,
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, de::DeserializeOwned};
use yuki_platform::{MonitorInfo, Rect, WindowEvent, WindowInfo, WindowProvider};

use crate::SnowballAction;

const DEBOUNCE: Duration = Duration::from_millis(45);
const GEOMETRY_INTERVAL: Duration = Duration::from_millis(300);
const MOVING_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("Hyprland IPC requires {0}")]
    MissingEnv(&'static str),
    #[error("Hyprland event socket failed")]
    Socket(#[source] io::Error),
    #[error("Hyprland event socket closed")]
    Closed,
    #[error("could not start Hyprland window tracker")]
    Thread(#[source] io::Error),
    #[error("could not run hyprctl {0}")]
    Command(&'static str, #[source] io::Error),
    #[error("hyprctl {0} failed: {1}")]
    Status(&'static str, String),
    #[error("could not parse hyprctl {0} JSON")]
    Json(&'static str, #[source] serde_json::Error),
}

pub struct HyprlandWindows {
    socket: UnixStream,
    snapshot: Snapshot,
    updates: Receiver<Result<Update, IpcError>>,
    snowball_actions: Vec<(SnowballAction, [f64; 2])>,
    track_cursor: Arc<AtomicBool>,
    cursor: Option<[f64; 2]>,
    pub(crate) revision: u64,
}

impl HyprlandWindows {
    pub fn connect(wake: impl Fn() + Send + 'static) -> Result<Self, IpcError> {
        let env = |key| env::var_os(key).ok_or(IpcError::MissingEnv(key));
        let path = PathBuf::from(env("XDG_RUNTIME_DIR")?)
            .join("hypr")
            .join(env("HYPRLAND_INSTANCE_SIGNATURE")?)
            .join(".socket2.sock");
        // Subscribe first so events during the initial queries are still handled.
        let socket = UnixStream::connect(&path).map_err(IpcError::Socket)?;
        let stream = socket.try_clone().map_err(IpcError::Socket)?;
        let layout = Layout::query()?;
        let snapshot = layout.snapshot(query("clients")?);
        let initial = snapshot.clone();
        let (sender, updates) = mpsc::channel();
        let track_cursor = Arc::new(AtomicBool::new(false));
        let tracking = track_cursor.clone();
        thread::Builder::new()
            .name("yuki-hyprland-ipc".into())
            .spawn(move || {
                let publish = |update| {
                    if sender.send(update).is_ok() {
                        wake();
                        true
                    } else {
                        false
                    }
                };
                if let Err(error) = watch(
                    stream,
                    &path.with_file_name(".socket.sock"),
                    layout,
                    initial,
                    &tracking,
                    &publish,
                ) {
                    publish(Err(error));
                }
            })
            .map_err(IpcError::Thread)?;
        Ok(Self {
            socket,
            snapshot,
            updates,
            snowball_actions: Vec::new(),
            track_cursor,
            cursor: None,
            revision: 0,
        })
    }

    pub fn monitor(&self, name: &str) -> Option<MonitorInfo> {
        self.output(name).map(|output| output.monitor)
    }

    pub(crate) fn output(&self, name: &str) -> Option<OutputStatus> {
        self.snapshot
            .monitors
            .iter()
            .find_map(|(output, info)| (output == name).then_some(*info))
    }

    pub(crate) fn enabled(&self) -> bool {
        self.snapshot.enabled
    }

    pub(crate) fn idle_inhibited(&self) -> bool {
        self.snapshot.idle_inhibited
    }

    pub(crate) fn known_windows(&self) -> &[WindowInfo] {
        &self.snapshot.windows
    }

    pub(crate) fn take_snowball_actions(&mut self) -> Vec<(SnowballAction, [f64; 2])> {
        std::mem::take(&mut self.snowball_actions)
    }

    pub(crate) fn take_cursor(&mut self) -> Option<[f64; 2]> {
        self.cursor.take()
    }

    pub(crate) fn track_cursor(&self, held: bool) {
        self.track_cursor.store(held, Ordering::Relaxed);
    }
}

impl Drop for HyprlandWindows {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

impl WindowProvider for HyprlandWindows {
    type Error = IpcError;

    fn windows(&self) -> Result<Vec<WindowInfo>, IpcError> {
        Ok(self.snapshot.windows.clone())
    }

    fn changes(&mut self) -> impl Iterator<Item = Result<WindowEvent, IpcError>> + '_ {
        let mut events = Vec::new();
        for update in self.updates.try_iter() {
            match update {
                Ok(Update::Snowball(action, pos)) => self.snowball_actions.push((action, pos)),
                Ok(Update::Cursor(pos)) => self.cursor = Some(pos),
                Ok(Update::Windows(snapshot)) => {
                    let previous = std::mem::replace(&mut self.snapshot, snapshot);
                    self.revision += 1;
                    for window in &self.snapshot.windows {
                        match previous.windows.iter().find(|old| old.id == window.id) {
                            None => events.push(Ok(WindowEvent::Added(window.clone()))),
                            Some(old) if old != window => {
                                events.push(Ok(WindowEvent::Changed(window.clone())));
                            }
                            _ => {}
                        }
                    }
                    for window in previous.windows {
                        if !self.snapshot.windows.iter().any(|new| new.id == window.id) {
                            events.push(Ok(WindowEvent::Removed(window.id)));
                        }
                    }
                }
                Err(error) => events.push(Err(error)),
            }
        }
        events.into_iter()
    }
}

fn watch(
    stream: UnixStream,
    command_socket: &Path,
    mut layout: Layout,
    mut last: Snapshot,
    tracking: &AtomicBool,
    publish: &impl Fn(Result<Update, IpcError>) -> bool,
) -> Result<(), IpcError> {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let mut refresh = None;
    let mut moving_until = Instant::now();
    let mut geometry = geometry_deadline(&last, moving_until);
    let mut cursor_poll = None;
    let mut last_cursor = None;
    loop {
        let now = Instant::now();
        let refresh_layout = refresh.is_some_and(|due| now >= due);
        if refresh_layout || geometry.is_some_and(|due| now >= due) {
            let result = (|| {
                if refresh_layout {
                    layout = Layout::query()?;
                }
                let mut snapshot = layout.snapshot(query("clients")?);
                snapshot.enabled = last.enabled;
                Ok(snapshot)
            })();
            if refresh_layout {
                refresh = result
                    .is_err()
                    .then(|| Instant::now() + Duration::from_secs(1));
            }
            match result {
                Ok(next) if next != last => {
                    if next
                        .windows
                        .iter()
                        .filter(|window| window.visible)
                        .any(|window| {
                            last.windows.iter().any(|old| {
                                old.id == window.id
                                    && old.visible
                                    && old.monitor == window.monitor
                                    && old.rect != window.rect
                            })
                        })
                    {
                        moving_until = Instant::now() + GEOMETRY_INTERVAL;
                    }
                    last = next;
                    if !publish(Ok(Update::Windows(last.clone()))) {
                        return Ok(());
                    }
                }
                Err(error) => {
                    if !publish(Err(error)) {
                        return Ok(());
                    }
                }
                _ => {}
            }
            geometry = geometry_deadline(&last, moving_until);
        }

        if cursor_poll.is_some_and(|due| now >= due) {
            let interval = if last.enabled && tracking.load(Ordering::Relaxed) {
                if let Ok(pos) = cursor_position(command_socket)
                    && last_cursor.replace(pos) != Some(pos)
                    && !publish(Ok(Update::Cursor(pos)))
                {
                    return Ok(());
                }
                Duration::from_millis(16)
            } else {
                GEOMETRY_INTERVAL
            };
            cursor_poll = Some(Instant::now() + interval);
        }
        let deadline = refresh.into_iter().chain(geometry).chain(cursor_poll).min();
        let wait = deadline.map(|due| {
            due.saturating_duration_since(Instant::now())
                .max(Duration::from_micros(1))
        });
        reader
            .get_ref()
            .set_read_timeout(wait)
            .map_err(IpcError::Socket)?;
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return Err(IpcError::Closed),
            Ok(_) => {
                if line == b"custom>>yuki-toggle\n" {
                    last.enabled = !last.enabled;
                    if !publish(Ok(Update::Windows(last.clone()))) {
                        return Ok(());
                    }
                } else if last.enabled
                    && let Some(action) = snowball_action(&line)
                {
                    cursor_poll = Some(Instant::now() + Duration::from_millis(40));
                    last_cursor = None;
                    let update =
                        cursor_position(command_socket).map(|pos| Update::Snowball(action, pos));
                    if !publish(update) {
                        return Ok(());
                    }
                } else if affects_windows(&line) {
                    refresh.get_or_insert_with(|| Instant::now() + DEBOUNCE);
                }
                line.clear();
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(err) => return Err(IpcError::Socket(err)),
        }
    }
}

fn snowball_action(line: &[u8]) -> Option<SnowballAction> {
    match line {
        b"custom>>yuki-snowball\n" => Some(SnowballAction::Use),
        b"custom>>yuki-drop\n" => Some(SnowballAction::Drop),
        _ => None,
    }
}

enum Update {
    Windows(Snapshot),
    Snowball(SnowballAction, [f64; 2]),
    Cursor([f64; 2]),
}

#[derive(Deserialize)]
struct Cursor {
    x: f64,
    y: f64,
}

fn cursor_position(path: &Path) -> Result<[f64; 2], IpcError> {
    let mut socket = UnixStream::connect(path).map_err(IpcError::Socket)?;
    let timeout = Some(Duration::from_millis(100));
    socket.set_read_timeout(timeout).map_err(IpcError::Socket)?;
    socket
        .set_write_timeout(timeout)
        .map_err(IpcError::Socket)?;
    socket.write_all(b"j/cursorpos").map_err(IpcError::Socket)?;
    let mut data = Vec::new();
    socket.read_to_end(&mut data).map_err(IpcError::Socket)?;
    let Cursor { x, y } =
        serde_json::from_slice(&data).map_err(|err| IpcError::Json("cursorpos", err))?;
    Ok([x, y])
}

fn geometry_deadline(snapshot: &Snapshot, moving_until: Instant) -> Option<Instant> {
    // Socket events omit moves and resizes within a workspace.
    let now = Instant::now();
    let interval = if now < moving_until {
        MOVING_INTERVAL
    } else {
        GEOMETRY_INTERVAL
    };
    snapshot
        .windows
        .iter()
        .any(|window| window.visible)
        .then_some(now + interval)
}

fn affects_windows(line: &[u8]) -> bool {
    let Some(end) = line.windows(2).position(|pair| pair == b">>") else {
        return false;
    };
    matches!(
        &line[..end],
        b"openwindow"
            | b"closewindow"
            | b"movewindow"
            | b"movewindowv2"
            | b"windowtitle"
            | b"windowtitlev2"
            | b"activewindow"
            | b"activewindowv2"
            | b"fullscreen"
            | b"workspace"
            | b"workspacev2"
            | b"focusedmon"
            | b"focusedmonv2"
            | b"activespecial"
            | b"activespecialv2"
            | b"changefloatingmode"
            | b"monitoradded"
            | b"monitoraddedv2"
            | b"monitorremoved"
            | b"monitorremovedv2"
            | b"createworkspace"
            | b"createworkspacev2"
            | b"destroyworkspace"
            | b"destroyworkspacev2"
            | b"moveworkspace"
            | b"moveworkspacev2"
            | b"renameworkspace"
            | b"configreloaded"
            | b"openlayer"
            | b"closelayer"
            | b"togglegroup"
            | b"moveintogroup"
            | b"moveoutofgroup"
    )
}

pub(crate) fn query<T: DeserializeOwned>(name: &'static str) -> Result<T, IpcError> {
    let output = Command::new("hyprctl")
        .args([name, "-j"])
        .output()
        .map_err(|err| IpcError::Command(name, err))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(IpcError::Status(name, message.trim().into()));
    }
    serde_json::from_slice(&output.stdout).map_err(|err| IpcError::Json(name, err))
}

#[derive(Clone, PartialEq)]
struct Snapshot {
    monitors: Vec<(String, OutputStatus)>,
    windows: Vec<WindowInfo>,
    idle_inhibited: bool,
    enabled: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct OutputStatus {
    pub monitor: MonitorInfo,
    pub bottom_reserved: f32,
    pub fullscreen_focused: bool,
}

struct Layout {
    monitors: Vec<Monitor>,
    workspaces: Vec<Workspace>,
}

impl Layout {
    fn query() -> Result<Self, IpcError> {
        Ok(Self {
            monitors: query("monitors")?,
            workspaces: query("workspaces")?,
        })
    }

    fn snapshot(&self, clients: Vec<Client>) -> Snapshot {
        let mut windows = Vec::new();
        let mut idle_inhibited = false;
        for client in clients {
            let Ok(id) = u64::from_str_radix(client.address.trim_start_matches("0x"), 16) else {
                continue;
            };
            let workspace = self
                .workspaces
                .iter()
                .find(|ws| ws.id == client.workspace.id);
            let monitor_id = u64::try_from(client.monitor).ok();
            let monitor = self
                .monitors
                .iter()
                .find(|m| Some(m.id) == monitor_id)
                .or_else(|| {
                    workspace.and_then(|ws| self.monitors.iter().find(|m| m.name == ws.monitor))
                });
            let visible = client.mapped
                && !client.hidden
                && client.visible != Some(false)
                && monitor.is_some_and(|m| {
                    m.active_workspace.id == client.workspace.id
                        || (m.special_workspace.id != 0
                            && m.special_workspace.id == client.workspace.id)
                });
            let [x, y] = client.at;
            let [width, height] = client.size;
            let window = WindowInfo {
                id,
                rect: Rect {
                    x,
                    y,
                    width,
                    height,
                },
                z_index: 0,
                monitor: monitor.map_or(u64::MAX, |m| m.id),
                floating: client.floating,
                fullscreen: match client.fullscreen {
                    Fullscreen::Flag(value) => value,
                    Fullscreen::Mode(mode) => mode & 2 != 0,
                },
                visible,
                workspace: workspace.map_or(client.workspace.name, |ws| ws.name.clone()),
                class: client.class,
            };
            let focus = u32::try_from(client.focus_history_id).unwrap_or(u32::MAX);
            idle_inhibited |= visible && client.inhibiting_idle;
            windows.push((Reverse(focus), window));
        }
        let monitors = self
            .monitors
            .iter()
            .map(|monitor| {
                let fullscreen_focused = windows
                    .iter()
                    .filter(|(focus, window)| {
                        focus.0 != u32::MAX && window.visible && window.monitor == monitor.id
                    })
                    .min_by_key(|(focus, _)| focus.0)
                    .is_some_and(|(_, window)| window.fullscreen);
                (
                    monitor.name.clone(),
                    OutputStatus {
                        monitor: monitor.info(),
                        bottom_reserved: monitor.reserved[3].max(0.0),
                        fullscreen_focused,
                    },
                )
            })
            .collect();
        windows.sort_unstable_by_key(|(focus, window)| (window.floating, *focus, window.id));
        let windows = windows
            .into_iter()
            .enumerate()
            .map(|(z_index, (_, mut window))| {
                window.z_index = z_index as i32;
                window
            })
            .collect();
        Snapshot {
            monitors,
            windows,
            idle_inhibited,
            enabled: true,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Monitor {
    id: u64,
    name: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    scale: f64,
    transform: u8,
    active_workspace: WorkspaceRef,
    special_workspace: WorkspaceRef,
    #[serde(default)]
    reserved: [f32; 4],
}

impl Monitor {
    fn info(&self) -> MonitorInfo {
        let (width, height) = if self.transform.is_multiple_of(2) {
            (self.width, self.height)
        } else {
            (self.height, self.width)
        };
        MonitorInfo {
            id: self.id,
            rect: Rect {
                x: self.x,
                y: self.y,
                width: width / self.scale,
                height: height / self.scale,
            },
            scale: self.scale,
        }
    }
}

#[derive(Deserialize)]
struct Workspace {
    id: i64,
    name: String,
    monitor: String,
}

#[derive(Deserialize)]
struct WorkspaceRef {
    id: i64,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Client {
    address: String,
    at: [f64; 2],
    size: [f64; 2],
    workspace: WorkspaceRef,
    monitor: i128,
    floating: bool,
    fullscreen: Fullscreen,
    class: String,
    mapped: bool,
    hidden: bool,
    visible: Option<bool>,
    #[serde(default)]
    inhibiting_idle: bool,
    #[serde(rename = "focusHistoryID")]
    focus_history_id: i32,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Fullscreen {
    Flag(bool),
    Mode(u8),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn snapshot_uses_each_outputs_workspaces_and_focus_history() {
        let monitor = |id, name, x, scale, transform, active, special| {
            serde_json::from_value(json!({
                "id": id, "name": name, "x": x, "y": 0, "width": 1920, "height": 1080,
                "scale": scale, "transform": transform,
                "activeWorkspace": {"id": active, "name": ""},
                "specialWorkspace": {"id": special, "name": ""}
            }))
            .unwrap()
        };
        let mut layout = Layout {
            monitors: vec![
                monitor(0, "eDP-1", 0, 1.0, 0, 1, 0),
                monitor(2, "DP-1", -720, 1.5, 1, 2, -99),
            ],
            workspaces: serde_json::from_value(json!([
                {"id": 1, "name": "one", "monitor": "eDP-1"},
                {"id": 2, "name": "two", "monitor": "DP-1"},
                {"id": -99, "name": "special:notes", "monitor": "DP-1"}
            ]))
            .unwrap(),
        };
        let client = |id, monitor, workspace, floating, focus, hidden, mapped| {
            serde_json::from_value(json!({
                "address": format!("0x{id:x}"), "at": [-700, 30], "size": [500, 400],
                "workspace": {"id": workspace, "name": ""}, "monitor": monitor,
                "floating": floating, "fullscreen": 2, "class": "test",
                "mapped": mapped, "hidden": hidden, "focusHistoryID": focus
            }))
            .unwrap()
        };
        let scratchpad = || client(3, -1, -99, true, 7, false, true);
        let snapshot = layout.snapshot(vec![
            client(1, 0, 1, false, 0, false, true),
            client(2, 2, 2, true, 1, false, true),
            scratchpad(),
            client(4, 2, 2, true, 5, true, true),
            client(5, 2, 2, false, -1, false, false),
            client(6, 0, 9, false, 3, false, true),
        ]);
        let window = |id| {
            snapshot
                .windows
                .iter()
                .find(|window| window.id == id)
                .unwrap()
        };
        assert_eq!(snapshot.monitors[1].1.monitor.rect.width, 720.0);
        assert_eq!(snapshot.monitors[1].1.monitor.rect.height, 1280.0);
        assert_eq!(window(3).monitor, 2);
        assert_eq!(window(3).workspace, "special:notes");
        assert!(window(1).visible && window(2).visible && window(3).visible);
        assert!(window(2).fullscreen);
        assert!(!window(4).visible && !window(5).visible && !window(6).visible);
        assert_eq!(window(2).rect.x, -700.0);
        assert!(window(1).z_index < window(3).z_index);
        assert!(window(3).z_index < window(2).z_index);
        layout.monitors[1].special_workspace.id = 0;
        assert!(!layout.snapshot(vec![scratchpad()]).windows[0].visible);
    }

    #[test]
    fn filters_events_by_name_even_when_titles_contain_delimiters() {
        assert!(affects_windows(b"windowtitlev2>>abc,title>>with arrows\n"));
        assert!(affects_windows(b"activespecial>>\n"));
        assert!(!affects_windows(b"custom>>closewindow\n"));
        assert!(!affects_windows(b"windowtitlev2>\n"));
    }
}
