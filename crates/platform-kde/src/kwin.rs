use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use serde::Deserialize;
use yuki_platform::{
    MonitorId, MonitorInfo, Rect, WakeFn, WindowEvent, WindowInfo, WindowProvider, window_changes,
};
use yuki_platform_hyprland::{Error as WaylandError, FrameSource, OutputStatus, WaylandWindows};
use zbus::blocking::{Connection, Proxy, fdo::DBusProxy};

const SERVICE: &str = "org.kde.KWin";
const PATH: &str = "/org/yuki/Windows";

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("KWin D-Bus request failed")]
    Dbus(#[from] zbus::Error),
    #[error("could not write the bundled KWin script")]
    File(#[from] std::io::Error),
    #[error("KWin rejected the bundled window tracking script")]
    Load,
    #[error("the KWin script did not send its initial window snapshot")]
    Snapshot,
}

pub fn run(
    flake_count: u32,
    animate: bool,
    mouse_snowballs: bool,
    on_wake: impl FnOnce(WakeFn),
    new_snow: impl Fn(MonitorId) -> Box<dyn FrameSource> + 'static,
) -> Result<(), WaylandError> {
    yuki_platform_hyprland::run_wayland(
        flake_count,
        animate,
        false,
        mouse_snowballs,
        on_wake,
        |wake| {
            KWinWindows::connect(wake)
                .map(|windows| Box::new(windows) as Box<dyn WaylandWindows>)
                .map_err(|error| WaylandError::Provider(Box::new(error)))
        },
        new_snow,
    )
}

#[derive(Deserialize, PartialEq)]
struct Geometry {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl From<Geometry> for Rect {
    fn from(rect: Geometry) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }
    }
}

#[derive(Deserialize, PartialEq)]
struct Output {
    name: String,
    rect: Geometry,
    area: Geometry,
    scale: f64,
    fullscreen: bool,
}

#[derive(Deserialize)]
struct Client {
    id: String,
    rect: Geometry,
    output: String,
    z: i32,
    fullscreen: bool,
    visible: bool,
    workspace: String,
    class: String,
}

#[derive(Deserialize)]
struct Snapshot {
    outputs: Vec<Output>,
    windows: Vec<Client>,
}

struct Receiver {
    pending: Arc<Mutex<Option<Snapshot>>>,
    owner: zbus::names::OwnedUniqueName,
    wake: Box<dyn Fn() + Send + Sync>,
    ready: Option<mpsc::SyncSender<()>>,
}

#[zbus::interface(name = "org.yuki.Windows", spawn = false)]
impl Receiver {
    fn update(
        &mut self,
        json: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        if header.sender() != Some(&self.owner) {
            return Err(zbus::fdo::Error::AccessDenied("Expected KWin".into()));
        }
        let snapshot = serde_json::from_str(json)
            .map_err(|error| zbus::fdo::Error::InvalidArgs(error.to_string()))?;
        *self.pending.lock().unwrap() = Some(snapshot);
        if let Some(ready) = self.ready.take() {
            let _ = ready.try_send(());
        }
        (self.wake)();
        Ok(())
    }
}

struct KWinWindows {
    connection: Connection,
    plugin: String,
    _script: tempfile::TempDir,
    pending: Arc<Mutex<Option<Snapshot>>>,
    windows: Vec<WindowInfo>,
    outputs: Vec<Output>,
    revision: u64,
}

impl KWinWindows {
    fn connect(wake: Box<dyn Fn() + Send + Sync>) -> Result<Self, Error> {
        let connection = Connection::session()?;
        let owner = DBusProxy::new(&connection)?
            .get_name_owner(SERVICE.try_into().expect("valid KWin service name"))
            .map_err(zbus::Error::from)?;
        let pending = Arc::new(Mutex::new(None));
        let (ready, initial) = mpsc::sync_channel(1);
        connection.object_server().at(
            PATH,
            Receiver {
                pending: pending.clone(),
                owner,
                wake,
                ready: Some(ready),
            },
        )?;
        let bus = connection
            .unique_name()
            .expect("session bus has a unique name");
        let plugin = format!("yuki-{}", bus.as_str().trim_start_matches(':'));
        let script = tempfile::tempdir()?;
        let path = script.path().join("yuki.js");
        std::fs::write(
            &path,
            format!("const YUKI_BUS = \"{bus}\";\n{}", include_str!("kwin.js")),
        )?;
        let id: i32 =
            scripting(&connection)?.call("loadScript", &(path.to_string_lossy(), &plugin))?;
        if id < 0 {
            return Err(Error::Load);
        }
        let windows = Self {
            connection,
            plugin,
            _script: script,
            pending,
            windows: Vec::new(),
            outputs: Vec::new(),
            revision: 0,
        };
        Proxy::new(
            &windows.connection,
            SERVICE,
            format!("/Scripting/Script{id}"),
            "org.kde.kwin.Script",
        )?
        .call::<_, _, ()>("run", &())?;
        initial
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| Error::Snapshot)?;
        Ok(windows)
    }
}

impl Drop for KWinWindows {
    fn drop(&mut self) {
        if let Err(error) = scripting(&self.connection)
            .and_then(|proxy| proxy.call::<_, _, bool>("unloadScript", &(&self.plugin,)))
        {
            tracing::warn!(%error, "could not unload the KWin script");
        }
    }
}

fn scripting(connection: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(connection, SERVICE, "/Scripting", "org.kde.kwin.Scripting")
}

fn stable_id(name: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    name.hash(&mut hash);
    hash.finish()
}

impl WindowProvider for KWinWindows {
    type Error = Error;

    fn windows(&self) -> Result<Vec<WindowInfo>, Error> {
        Ok(self.windows.clone())
    }

    fn changes(&mut self) -> impl Iterator<Item = Result<WindowEvent, Error>> + '_ {
        let Some(snapshot) = self.pending.lock().unwrap().take() else {
            return Vec::new().into_iter().map(Ok);
        };
        let windows = snapshot
            .windows
            .into_iter()
            .map(|window| WindowInfo {
                id: stable_id(&window.id),
                rect: window.rect.into(),
                z_index: window.z,
                monitor: stable_id(&window.output),
                floating: true,
                fullscreen: window.fullscreen,
                visible: window.visible,
                workspace: window.workspace,
                class: window.class,
            })
            .collect::<Vec<_>>();
        if self.windows == windows && self.outputs == snapshot.outputs {
            return Vec::new().into_iter().map(Ok);
        }
        let events: Vec<_> = window_changes(&self.windows, &windows).collect();
        self.windows = windows;
        self.outputs = snapshot.outputs;
        self.revision += 1;
        events.into_iter().map(Ok)
    }
}

impl WaylandWindows for KWinWindows {
    fn refresh(&mut self) {
        self.changes().for_each(drop);
    }

    fn revision(&self) -> u64 {
        self.revision
    }

    fn known_windows(&self) -> &[WindowInfo] {
        &self.windows
    }

    fn output(&self, name: &str) -> Option<OutputStatus> {
        let output = self.outputs.iter().find(|output| output.name == name)?;
        let rect = &output.rect;
        let area = &output.area;
        Some(OutputStatus {
            monitor: MonitorInfo {
                id: stable_id(name),
                rect: Rect {
                    x: area.x,
                    y: area.y,
                    width: area.width,
                    height: area.height,
                },
                scale: output.scale,
            },
            bottom_reserved: 0.0,
            fullscreen_focused: output.fullscreen,
            margins: [
                (area.y - rect.y).round().max(0.0) as i32,
                (rect.x + rect.width - area.x - area.width).round().max(0.0) as i32,
                (rect.y + rect.height - area.y - area.height)
                    .round()
                    .max(0.0) as i32,
                (area.x - rect.x).round().max(0.0) as i32,
            ],
        })
    }
}
