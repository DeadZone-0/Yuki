use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use winit::{
    application::ApplicationHandler,
    dpi::{PhysicalPosition, PhysicalSize},
    event::{ElementState, MouseButton, WindowEvent as WinitEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    platform::x11::{
        EventLoopBuilderExtX11, MonitorHandleExtX11, WindowAttributesExtX11, WindowType,
    },
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{CursorIcon, Window, WindowId, WindowLevel},
};
use x11rb::{
    connection::Connection,
    errors::{ConnectionError, ReplyError},
    protocol::{
        ErrorKind, Event,
        shape::{ConnectionExt as _, SK, SO},
        xproto::{
            self, Atom, AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ConnectionExt as _,
            EventMask, MapState, PropMode, Rectangle,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};
use yuki_platform::{
    MonitorId, MonitorInfo, Rect, WakeFn, WindowEvent, WindowInfo, WindowProvider, window_changes,
};
use yuki_platform_hyprland::{FrameSource, SnowPointer};
use yuki_render::{FlakeRenderer, Gpu};

const IDLE_POLL: Duration = Duration::from_millis(150);

x11rb::atom_manager! {
    pub Atoms:
    AtomsCookie {
        _NET_CLIENT_LIST_STACKING,
        _NET_CURRENT_DESKTOP,
        _NET_ACTIVE_WINDOW,
        _NET_WM_DESKTOP,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_FRAME_EXTENTS,
        _NET_WORKAREA,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not connect to X11")]
    Connect(#[from] x11rb::errors::ConnectError),
    #[error("X11 connection failed")]
    Connection(#[from] ConnectionError),
    #[error("X11 request failed")]
    Request(#[from] ReplyError),
    #[error("X11 event loop failed")]
    EventLoop(#[from] winit::error::EventLoopError),
    #[error("could not create the X11 overlay window")]
    Window(#[from] winit::error::OsError),
    #[error("could not get the X11 overlay window ID")]
    Handle(#[from] winit::raw_window_handle::HandleError),
    #[error("could not create an X11 GPU surface")]
    Surface(#[from] wgpu::CreateSurfaceError),
    #[error(transparent)]
    Render(#[from] yuki_render::Error),
    #[error("could not install Ctrl+C and SIGTERM handlers")]
    Signal(#[from] ctrlc::Error),
    #[error("the X server does not support XShape input regions")]
    Shape,
    #[error("the X server did not give the overlay a 32-bit visual")]
    NoAlpha,
}

struct X11Windows {
    conn: RustConnection,
    root: xproto::Window,
    compositor: Atom,
    atoms: Atoms,
    monitors: Vec<MonitorInfo>,
    windows: Vec<WindowInfo>,
    watched: HashSet<xproto::Window>,
    active: xproto::Window,
    work_bottom: Option<f64>,
    dirty: bool,
    revision: u64,
}

impl X11Windows {
    fn connect() -> Result<Self, Error> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let compositor = conn
            .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?
            .reply()?
            .atom;
        let shape = conn.shape_query_version()?.reply()?;
        if (shape.major_version, shape.minor_version) < (1, 1) {
            return Err(Error::Shape);
        }
        let atoms = Atoms::new(&conn)?.reply()?;
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(
                EventMask::PROPERTY_CHANGE
                    | EventMask::STRUCTURE_NOTIFY
                    | EventMask::SUBSTRUCTURE_NOTIFY,
            ),
        )?
        .check()?;
        Ok(Self {
            conn,
            root,
            compositor,
            atoms,
            monitors: Vec::new(),
            windows: Vec::new(),
            watched: HashSet::new(),
            active: 0,
            work_bottom: None,
            dirty: true,
            revision: 0,
        })
    }

    fn values(
        &self,
        window: xproto::Window,
        property: Atom,
        kind: AtomEnum,
        limit: u32,
    ) -> Result<Vec<u32>, ReplyError> {
        let reply = self
            .conn
            .get_property(false, window, property, kind, 0, limit)?
            .reply()?;
        Ok(reply.value32().into_iter().flatten().collect())
    }

    fn read_snapshot(&mut self) -> Result<Vec<WindowInfo>, Error> {
        let clients = self.values(
            self.root,
            self.atoms._NET_CLIENT_LIST_STACKING,
            AtomEnum::WINDOW,
            u32::MAX,
        )?;
        let desktop = self
            .values(
                self.root,
                self.atoms._NET_CURRENT_DESKTOP,
                AtomEnum::CARDINAL,
                1,
            )?
            .first()
            .copied()
            .unwrap_or(0);
        self.active = self
            .values(
                self.root,
                self.atoms._NET_ACTIVE_WINDOW,
                AtomEnum::WINDOW,
                1,
            )?
            .first()
            .copied()
            .unwrap_or(0);
        let work_area = self.values(
            self.root,
            self.atoms._NET_WORKAREA,
            AtomEnum::CARDINAL,
            u32::MAX,
        )?;
        self.work_bottom = work_area
            .as_chunks::<4>()
            .0
            .get(desktop as usize)
            .map(|area| f64::from(area[1] as i32) + f64::from(area[3]));

        self.watched.retain(|window| clients.contains(window));
        let mut windows = Vec::new();
        for (z, id) in clients.into_iter().enumerate() {
            if self.watched.insert(id) {
                let result = self
                    .conn
                    .change_window_attributes(
                        id,
                        &ChangeWindowAttributesAux::new()
                            .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
                    )?
                    .check();
                match result {
                    Err(error) if vanished(&error) => {
                        self.watched.remove(&id);
                        continue;
                    }
                    result => result?,
                }
            }
            match self.read_window(id, desktop, z as i32) {
                Ok(Some(window)) => windows.push(window),
                Ok(None) => {}
                Err(error) if vanished(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(windows)
    }

    fn read_window(
        &self,
        id: xproto::Window,
        desktop: u32,
        z_index: i32,
    ) -> Result<Option<WindowInfo>, ReplyError> {
        let types = self.values(id, self.atoms._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, 16)?;
        if !types.is_empty()
            && !types.iter().any(|kind| {
                [
                    self.atoms._NET_WM_WINDOW_TYPE_NORMAL,
                    self.atoms._NET_WM_WINDOW_TYPE_DIALOG,
                    self.atoms._NET_WM_WINDOW_TYPE_UTILITY,
                ]
                .contains(kind)
            })
        {
            return Ok(None);
        }
        let class = self
            .conn
            .get_property(false, id, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)?
            .reply()?;
        let class = class
            .value
            .split(|&byte| byte == 0)
            .nth(1)
            .unwrap_or_default();
        if class == b"yuki" {
            return Ok(None);
        }
        let class = String::from_utf8_lossy(class).into_owned();

        let geometry = self.conn.get_geometry(id)?;
        let position = self.conn.translate_coordinates(id, self.root, 0, 0)?;
        let attributes = self.conn.get_window_attributes(id)?;
        let extents = self.values(id, self.atoms._NET_FRAME_EXTENTS, AtomEnum::CARDINAL, 4)?;
        let geometry = geometry.reply()?;
        let position = position.reply()?;
        let attributes = attributes.reply()?;
        let [left, right, top, bottom] = extents
            .try_into()
            .unwrap_or([u32::from(geometry.border_width); 4]);
        let rect = Rect {
            x: f64::from(position.dst_x) - f64::from(left),
            y: f64::from(position.dst_y) - f64::from(top),
            width: f64::from(geometry.width) + f64::from(left) + f64::from(right),
            height: f64::from(geometry.height) + f64::from(top) + f64::from(bottom),
        };
        let Some(monitor) = self
            .monitors
            .iter()
            .map(|monitor| (monitor.id, overlap(rect, monitor.rect)))
            .filter(|&(_, area)| area > 0.0)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
        else {
            return Ok(None);
        };

        let workspace = self
            .values(id, self.atoms._NET_WM_DESKTOP, AtomEnum::CARDINAL, 1)?
            .first()
            .copied()
            .unwrap_or(desktop);
        let state = self.values(id, self.atoms._NET_WM_STATE, AtomEnum::ATOM, 64)?;
        Ok(Some(WindowInfo {
            id: u64::from(id),
            rect,
            z_index,
            monitor,
            floating: true,
            fullscreen: state.contains(&self.atoms._NET_WM_STATE_FULLSCREEN),
            visible: attributes.map_state == MapState::VIEWABLE
                && (workspace == desktop || workspace == u32::MAX)
                && !state.contains(&self.atoms._NET_WM_STATE_HIDDEN),
            workspace: workspace.to_string(),
            class,
        }))
    }

    fn update(&mut self) -> Result<Vec<WindowEvent>, Error> {
        while let Some(event) = self.conn.poll_for_event()? {
            self.dirty |= match event {
                Event::PropertyNotify(event) if event.window == self.root => [
                    self.atoms._NET_CLIENT_LIST_STACKING,
                    self.atoms._NET_CURRENT_DESKTOP,
                    self.atoms._NET_ACTIVE_WINDOW,
                    self.atoms._NET_WORKAREA,
                ]
                .contains(&event.atom),
                Event::PropertyNotify(event) => self.watched.contains(&event.window),
                Event::ConfigureNotify(event) => {
                    event.window == self.root || self.watched.contains(&event.window)
                }
                Event::DestroyNotify(event) => self.watched.remove(&event.window),
                Event::MapNotify(event) => self.watched.contains(&event.window),
                Event::UnmapNotify(event) => self.watched.contains(&event.window),
                Event::ReparentNotify(event) => self.watched.contains(&event.window),
                _ => false,
            };
        }
        if !self.dirty {
            return Ok(Vec::new());
        }
        let windows = self.read_snapshot()?;
        self.dirty = false;
        let events: Vec<_> = window_changes(&self.windows, &windows).collect();
        self.windows = windows;
        self.revision += 1;
        Ok(events)
    }

    fn update_input(
        &self,
        id: xproto::Window,
        rectangles: &[[i32; 4]],
        scale: f64,
    ) -> Result<(), Error> {
        let physical = |value: i32| (f64::from(value) * scale).round() as i32;
        let rectangles = rectangles
            .iter()
            .map(|&[x, y, width, height]| Rectangle {
                x: physical(x) as i16,
                y: physical(y) as i16,
                width: (physical(x + width) - physical(x)) as u16,
                height: (physical(y + height) - physical(y)) as u16,
            })
            .collect::<Vec<_>>();
        self.conn
            .shape_rectangles(
                SO::SET,
                SK::INPUT,
                ClipOrdering::UNSORTED,
                id,
                0,
                0,
                &rectangles,
            )?
            .check()?;
        Ok(())
    }

    fn prepare_overlay(&self, window: &Window) -> Result<(), Error> {
        let id = xid(window)?;
        if self.conn.get_geometry(id)?.reply()?.depth != 32 {
            return Err(Error::NoAlpha);
        }
        self.update_input(id, &[], 1.0)?;
        // Set InputHint before mapping so the window manager never focuses the overlay.
        self.conn
            .change_property32(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_HINTS,
                AtomEnum::WM_HINTS,
                &[1, 0, 0, 0, 0, 0, 0, 0, 0],
            )?
            .check()?;
        self.conn
            .change_property32(
                PropMode::REPLACE,
                id,
                self.atoms._NET_WM_STATE,
                AtomEnum::ATOM,
                &[
                    self.atoms._NET_WM_STATE_ABOVE,
                    self.atoms._NET_WM_STATE_SKIP_TASKBAR,
                    self.atoms._NET_WM_STATE_SKIP_PAGER,
                ],
            )?
            .check()?;
        Ok(())
    }
}

impl WindowProvider for X11Windows {
    type Error = Error;

    fn windows(&self) -> Result<Vec<WindowInfo>, Error> {
        Ok(self.windows.clone())
    }

    fn changes(&mut self) -> impl Iterator<Item = Result<WindowEvent, Error>> + '_ {
        let (events, error) = match self.update() {
            Ok(events) => (events, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        events.into_iter().map(Ok).chain(error.map(Err))
    }
}

fn vanished(error: &ReplyError) -> bool {
    matches!(error, ReplyError::X11Error(error) if matches!(error.error_kind, ErrorKind::Window | ErrorKind::Drawable))
}

fn xid(window: &Window) -> Result<xproto::Window, Error> {
    let RawWindowHandle::Xlib(handle) = window.window_handle()?.as_raw() else {
        unreachable!("the event loop was forced to use X11");
    };
    Ok(handle.window as xproto::Window)
}

fn overlap(a: Rect, b: Rect) -> f64 {
    let width = ((a.x + a.width).min(b.x + b.width) - a.x.max(b.x)).max(0.0);
    let height = ((a.y + a.height).min(b.y + b.height) - a.y.max(b.y)).max(0.0);
    width * height
}

struct Output {
    snow: Box<dyn FrameSource>,
    window: Option<Arc<Window>>,
    target: Option<FlakeRenderer>,
    monitor: MonitorInfo,
    next_frame: Instant,
    interval: Duration,
    window_revision: Option<u64>,
    pointer: Option<[f32; 2]>,
    input_rects: Vec<[i32; 4]>,
    next_input_rects: Vec<[i32; 4]>,
}

struct Host {
    windows: X11Windows,
    instance: wgpu::Instance,
    gpu: Option<Gpu>,
    outputs: Vec<Output>,
    new_snow: Box<dyn Fn(MonitorId) -> Box<dyn FrameSource>>,
    flake_count: u32,
    animate: bool,
    mouse_snowballs: bool,
    next_output_check: Instant,
    composited: bool,
    error: Option<Error>,
    started: Instant,
}

#[derive(Clone, Copy)]
enum UserEvent {
    Quit,
    Wake,
}

pub fn run(
    flake_count: u32,
    animate: bool,
    mouse_snowballs: bool,
    on_wake: impl FnOnce(WakeFn),
    new_snow: impl Fn(MonitorId) -> Box<dyn FrameSource> + 'static,
) -> Result<(), Error> {
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    let event_loop = builder.with_x11().build()?;
    let proxy = event_loop.create_proxy();
    let wake_proxy = proxy.clone();
    on_wake(Arc::new(move || {
        let _ = wake_proxy.send_event(UserEvent::Wake);
    }));
    ctrlc::set_handler(move || {
        let _ = proxy.send_event(UserEvent::Quit);
    })?;
    let mut host = Host {
        windows: X11Windows::connect()?,
        instance: wgpu::Instance::new(wgpu::InstanceDescriptor {
            // EGL uses the X11 window's alpha channel when presenting to the compositor.
            backends: wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
                event_loop.owned_display_handle(),
            ))
        }),
        gpu: None,
        outputs: Vec::new(),
        flake_count,
        animate,
        mouse_snowballs,
        started: Instant::now(),
        next_output_check: Instant::now(),
        composited: true,
        new_snow: Box::new(new_snow),
        error: None,
    };
    event_loop.run_app(&mut host)?;
    host.error.map_or(Ok(()), Err)
}

impl Host {
    fn fail(&mut self, event_loop: &ActiveEventLoop, error: Error) {
        self.error = Some(error);
        event_loop.exit();
    }

    fn refresh_outputs(&mut self, event_loop: &ActiveEventLoop, now: Instant) {
        let monitors = event_loop
            .available_monitors()
            .map(|handle| {
                let pos = handle.position();
                let size = handle.size();
                let monitor = MonitorInfo {
                    id: u64::from(handle.native_id()),
                    rect: Rect {
                        x: f64::from(pos.x),
                        y: f64::from(pos.y),
                        width: f64::from(size.width),
                        height: f64::from(size.height),
                    },
                    scale: handle.scale_factor(),
                };
                let rate = handle
                    .refresh_rate_millihertz()
                    .filter(|&rate| rate > 0)
                    .unwrap_or(60_000);
                (monitor, Duration::from_secs_f64(1000.0 / f64::from(rate)))
            })
            .collect::<Vec<_>>();

        self.outputs.retain(|output| {
            monitors
                .iter()
                .any(|(monitor, _)| monitor.id == output.monitor.id)
        });
        for &(monitor, interval) in &monitors {
            if let Some(output) = self
                .outputs
                .iter_mut()
                .find(|output| output.monitor.id == monitor.id)
            {
                if output.monitor.rect != monitor.rect {
                    output.target = None;
                    output.window = None;
                    output.snow.paused();
                }
                output.monitor = monitor;
                output.interval = interval;
            } else {
                self.outputs.push(Output {
                    monitor,
                    interval,
                    snow: (self.new_snow)(monitor.id),
                    window: None,
                    target: None,
                    next_frame: now,
                    window_revision: None,
                    pointer: None,
                    input_rects: Vec::new(),
                    next_input_rects: Vec::new(),
                });
            }
        }

        let monitors: Vec<_> = monitors.into_iter().map(|(monitor, _)| monitor).collect();
        if monitors != self.windows.monitors {
            self.windows.monitors = monitors;
            self.windows.dirty = true;
        }
    }

    fn tick(&mut self, event_loop: &ActiveEventLoop) -> Result<(), Error> {
        let now = Instant::now();
        if now >= self.next_output_check {
            self.refresh_outputs(event_loop, now);
            let composited = self
                .windows
                .conn
                .get_selection_owner(self.windows.compositor)?
                .reply()?
                .owner
                != x11rb::NONE;
            if self.composited && !composited {
                tracing::warn!("X11 needs a running compositor for a transparent overlay");
            }
            self.composited = composited;
            self.next_output_check = now + Duration::from_secs(1);
        }
        for change in self.windows.changes() {
            change?;
        }
        for output in &mut self.outputs {
            if output.window_revision == Some(self.windows.revision) {
                continue;
            }
            let scale = output.monitor.scale;
            // X11 supplies root coordinates in physical pixels. Convert both the
            // window geometry and the output origin to logical pixels.
            let logical = |rect: Rect| Rect {
                x: rect.x / scale,
                y: rect.y / scale,
                width: rect.width / scale,
                height: rect.height / scale,
            };
            let monitor = MonitorInfo {
                rect: logical(output.monitor.rect),
                ..output.monitor
            };
            let windows = self
                .windows
                .windows
                .iter()
                .cloned()
                .map(|mut window| {
                    window.rect = logical(window.rect);
                    window
                })
                .collect::<Vec<_>>();
            let rect = output.monitor.rect;
            let ground = self.windows.work_bottom.map_or(0.0, |bottom| {
                (rect.y + rect.height - bottom).clamp(0.0, rect.height) / scale
            });
            output
                .snow
                .set_windows(&windows, Some(monitor), ground as f32);

            output.window_revision = Some(self.windows.revision);
        }
        let mut wake = self.next_output_check.min(now + IDLE_POLL);
        let focused = self
            .windows
            .windows
            .iter()
            .find(|window| {
                window.id == u64::from(self.windows.active) && window.visible && window.fullscreen
            })
            .map(|window| window.monitor);
        for output in &mut self.outputs {
            if !self.animate
                || !self.composited
                || !output
                    .snow
                    .active(focused == Some(output.monitor.id), false, false)
            {
                if output.target.take().is_some() {
                    output.window = None;
                    output.snow.paused();
                }
                continue;
            }
            if output.window.is_none() {
                let rect = output.monitor.rect;
                let window = Arc::new(
                    event_loop.create_window(
                        Window::default_attributes()
                            .with_title("yuki")
                            .with_name("yuki", "yuki")
                            .with_x11_window_type(vec![WindowType::Dock])
                            .with_window_level(WindowLevel::AlwaysOnTop)
                            .with_visible(false)
                            .with_decorations(false)
                            .with_resizable(false)
                            .with_transparent(true)
                            .with_position(PhysicalPosition::new(rect.x as i32, rect.y as i32))
                            .with_inner_size(PhysicalSize::new(
                                rect.width as u32,
                                rect.height as u32,
                            )),
                    )?,
                );
                self.windows.prepare_overlay(&window)?;
                window.set_cursor(CursorIcon::Grab);
                let surface = self.instance.create_surface(window.clone())?;
                if self.gpu.is_none() {
                    self.gpu = Some(pollster::block_on(Gpu::new(&self.instance, &surface))?);
                }
                output.target = Some(
                    self.gpu
                        .as_ref()
                        .unwrap()
                        .attach_x11(surface, self.flake_count)?,
                );
                window.set_visible(true);
                output.window = Some(window);
                output.input_rects.clear();
                output.pointer = None;
                output.next_frame = now;
            }
            if now >= output.next_frame {
                output.window.as_ref().unwrap().request_redraw();
                output.next_frame = now + output.interval;
            }
            wake = wake.min(output.next_frame);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
        Ok(())
    }

    fn draw(&mut self, id: WindowId) -> Result<(), Error> {
        let Some(output) = self.outputs.iter_mut().find(|output| {
            output
                .window
                .as_ref()
                .is_some_and(|window| window.id() == id)
        }) else {
            return Ok(());
        };
        let window = output.window.as_ref().unwrap();
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        let scale = output.monitor.scale;
        let logical_size = (
            (f64::from(size.width) / scale).round().max(1.0) as u32,
            (f64::from(size.height) / scale).round().max(1.0) as u32,
        );
        let presented = self.gpu.as_ref().unwrap().draw(
            output.target.as_mut().unwrap(),
            (size.width, size.height),
            logical_size,
            || output.snow.frame(logical_size),
            || window.pre_present_notify(),
        )?;
        if presented && self.mouse_snowballs {
            output.next_input_rects.clear();
            output.snow.snow_input(&mut output.next_input_rects);
            if output.input_rects != output.next_input_rects {
                self.windows
                    .update_input(xid(window)?, &output.next_input_rects, scale)?;
                std::mem::swap(&mut output.input_rects, &mut output.next_input_rects);
            }
        }
        Ok(())
    }
}

impl ApplicationHandler<UserEvent> for Host {
    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Quit => event_loop.exit(),
            UserEvent::Wake => {
                if self.error.is_none()
                    && let Err(error) = self.tick(event_loop)
                {
                    self.fail(event_loop, error);
                }
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.error.is_none()
            && let Err(error) = self.tick(event_loop)
        {
            self.fail(event_loop, error);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WinitEvent) {
        match event {
            WinitEvent::RedrawRequested => {
                if self.error.is_none()
                    && let Err(error) = self.draw(id)
                {
                    self.fail(event_loop, error);
                }
            }
            WinitEvent::CloseRequested => event_loop.exit(),
            event if self.mouse_snowballs => {
                let time = self.started.elapsed().as_millis() as u32;
                if let Some(output) = self.outputs.iter_mut().find(|output| {
                    output
                        .window
                        .as_ref()
                        .is_some_and(|window| window.id() == id)
                }) {
                    match event {
                        WinitEvent::CursorMoved { position, .. } => {
                            let scale = output.monitor.scale;
                            let pos = [(position.x / scale) as f32, (position.y / scale) as f32];
                            output.pointer = Some(pos);
                            output.snow.pointer(SnowPointer::Move, pos, time);
                        }
                        WinitEvent::MouseInput {
                            state,
                            button: MouseButton::Left,
                            ..
                        } => {
                            if let Some(pos) = output.pointer {
                                let (action, cursor) = match state {
                                    ElementState::Pressed => {
                                        (SnowPointer::Press, CursorIcon::Grabbing)
                                    }
                                    ElementState::Released => {
                                        (SnowPointer::Release, CursorIcon::Grab)
                                    }
                                };
                                output.snow.pointer(action, pos, time);
                                if let Some(window) = &output.window {
                                    window.set_cursor(cursor);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}
