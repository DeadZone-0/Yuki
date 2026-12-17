//! Wayland layer-shell overlay for Hyprland.

#![cfg(target_os = "linux")]

mod pause;
mod pointer;
mod windows;

use std::ptr::NonNull;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
    WaylandWindowHandle, WindowHandle,
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_dispatch2, delegate_registry,
    error::GlobalError,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{self, EventLoop, LoopSignal},
        calloop_wayland_source::WaylandSource,
        client::{
            Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
            globals::{BindError, GlobalError as RegistryError, registry_queue_init},
            protocol::{wl_output::Transform, wl_output::WlOutput, wl_surface::WlSurface},
        },
        protocols::{
            wp::fractional_scale::v1::client::{
                wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
                wp_fractional_scale_v1::{self, WpFractionalScaleV1},
            },
            wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{SeatState, pointer::ThemedPointer},
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler},
};
use wayland_backend::client::{Backend, WaylandError};
pub use windows::{HyprlandWindows, IpcError, OutputStatus};
pub use yuki_platform::{FrameSource, SnowPointer, WakeFn};
use yuki_platform::{MonitorId, MonitorInfo, OverlayHost, Rect, WindowInfo, WindowProvider};
use yuki_render::{FlakeRenderer, Gpu};

const SCALE_UNIT: u32 = 120;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not connect to Wayland")]
    Connect(#[from] smithay_client_toolkit::reexports::client::ConnectError),
    #[error("could not read the Wayland registry")]
    Registry(#[from] RegistryError),
    #[error("Wayland compositor is missing {0}")]
    Bind(&'static str, #[source] BindError),
    #[error("could not create an empty Wayland input region")]
    InputRegion(#[from] GlobalError),
    #[error("Wayland output {0} has disappeared")]
    Output(MonitorId),
    #[error("could not create a GPU surface for the overlay")]
    Surface(#[from] wgpu::CreateSurfaceError),
    #[error(transparent)]
    Render(#[from] yuki_render::Error),
    #[error("Wayland event loop failed")]
    EventLoop(#[from] calloop::Error),
    #[error("could not install Ctrl+C and SIGTERM handlers")]
    Signal(#[from] ctrlc::Error),
    #[error("could not flush Wayland requests")]
    Flush(#[from] WaylandError),
    #[error(transparent)]
    Ipc(#[from] IpcError),
    #[error("could not start Wayland window tracking")]
    Provider(#[source] Box<dyn std::error::Error + Send + Sync>),
}

pub fn run(
    flake_count: u32,
    animate: bool,
    mouse_snowballs: bool,
    on_wake: impl FnOnce(WakeFn),
    new_snow: impl Fn(MonitorId) -> Box<dyn FrameSource> + 'static,
) -> Result<(), Error> {
    run_wayland(
        flake_count,
        animate,
        true,
        mouse_snowballs,
        on_wake,
        |wake| Ok(Box::new(HyprlandWindows::connect(wake)?)),
        new_snow,
    )
}

pub trait WaylandWindows {
    fn refresh(&mut self);
    fn revision(&self) -> u64;
    fn known_windows(&self) -> &[WindowInfo];
    fn output(&self, name: &str) -> Option<OutputStatus>;
    fn enabled(&self) -> bool {
        true
    }
    fn idle_inhibited(&self) -> bool {
        false
    }
}

impl WaylandWindows for HyprlandWindows {
    fn refresh(&mut self) {
        for update in self.changes() {
            if let Err(error) = update {
                tracing::warn!(%error, "could not refresh Hyprland windows");
            }
        }
    }

    fn revision(&self) -> u64 {
        self.revision
    }
    fn known_windows(&self) -> &[WindowInfo] {
        self.known_windows()
    }
    fn output(&self, name: &str) -> Option<OutputStatus> {
        self.output(name)
    }
    fn enabled(&self) -> bool {
        self.enabled()
    }
    fn idle_inhibited(&self) -> bool {
        self.idle_inhibited()
    }
}

pub fn run_wayland(
    flake_count: u32,
    animate: bool,
    hyprland: bool,
    mouse_snowballs: bool,
    on_wake: impl FnOnce(WakeFn),
    connect_windows: impl FnOnce(Box<dyn Fn() + Send + Sync>) -> Result<Box<dyn WaylandWindows>, Error>,
    new_snow: impl Fn(MonitorId) -> Box<dyn FrameSource> + 'static,
) -> Result<(), Error> {
    let connection = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&connection)?;
    let qh = queue.handle();

    let mut event_loop = EventLoop::try_new()?;
    let signal = event_loop.get_signal();
    let wake_signal = signal.clone();
    on_wake(std::sync::Arc::new(move || wake_signal.wakeup()));
    ctrlc::set_handler({
        let signal = signal.clone();
        move || {
            signal.stop();
            signal.wakeup();
        }
    })?;
    let windows = connect_windows(Box::new({
        let signal = signal.clone();
        move || signal.wakeup()
    }))?;

    let mut host = WaylandHost {
        compositor: CompositorState::bind(&globals, &qh)
            .map_err(|err| Error::Bind("wl_compositor", err))?,
        layer_shell: LayerShell::bind(&globals, &qh)
            .map_err(|err| Error::Bind("zwlr_layer_shell_v1", err))?,
        fractional_scaling: globals
            .bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, ())
            .ok()
            .zip(globals.bind::<WpViewporter, _, _>(&qh, 1..=1, ()).ok()),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        shm: Shm::bind(&globals, &qh).ok(),
        pointer: None,
        last_pointer_time: 0,
        mouse_snowballs,
        registry: RegistryState::new(&globals),
        instance: wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        }),
        gpu: None,
        flake_count,
        animate,
        new_snow: Box::new(new_snow),
        overlays: Vec::new(),
        locked: false,
        idle_inhibited: hyprland && pause::subscribe(&globals, &qh),
        hyprland,
        windows,
        backend: connection.backend(),
        qh,
        signal,
        error: None,
    };

    WaylandSource::new(connection.clone(), queue)
        .insert(event_loop.handle())
        .map_err(|err| err.error)?;
    event_loop.run(None, &mut host, WaylandHost::draw)?;
    host.overlays.clear();
    connection.flush()?;
    host.error.map_or(Ok(()), Err)
}

struct WaylandHost {
    compositor: CompositorState,
    layer_shell: LayerShell,
    fractional_scaling: Option<(WpFractionalScaleManagerV1, WpViewporter)>,
    outputs: OutputState,
    seats: SeatState,
    pointer: Option<ThemedPointer>,
    last_pointer_time: u32,
    shm: Option<Shm>,
    mouse_snowballs: bool,
    registry: RegistryState,
    instance: wgpu::Instance,
    gpu: Option<Gpu>,
    flake_count: u32,
    animate: bool,
    new_snow: Box<dyn Fn(MonitorId) -> Box<dyn FrameSource>>,
    overlays: Vec<Overlay>,
    locked: bool,
    idle_inhibited: bool,
    hyprland: bool,
    windows: Box<dyn WaylandWindows>,
    backend: Backend,
    qh: QueueHandle<Self>,
    signal: LoopSignal,
    error: Option<Error>,
}

struct Overlay {
    snow: Box<dyn FrameSource>,
    layer: Option<LayerOverlay>,
    output: WlOutput,
    output_size: (u32, u32),
    integer_scale: u32,
    window_revision: Option<u64>,
    fullscreen_focused: bool,
    margins: [i32; 4],
}

struct LayerOverlay {
    target: FlakeRenderer,
    surface: LayerSurface,
    viewport: Option<(WpFractionalScaleV1, WpViewport)>,
    configured_size: Option<(u32, u32)>,
    fractional_scale: Option<u32>,
    last_frame: Option<((u32, u32), u32)>,
    frame_pending: bool,
    input_rects: Vec<[i32; 4]>,
    next_input_rects: Vec<[i32; 4]>,
}

impl Drop for LayerOverlay {
    fn drop(&mut self) {
        if let Some((fractional_scale, viewport)) = &self.viewport {
            fractional_scale.destroy();
            viewport.destroy();
        }
    }
}

struct WaylandWindow {
    layer: LayerSurface,
    backend: Backend,
}

impl HasWindowHandle for WaylandWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.layer.wl_surface().id().as_ptr().cast())
            .ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Wayland(WaylandWindowHandle::new(ptr));
        // The owned layer keeps the wl_surface alive for the lifetime of this handle.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for WaylandWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.backend.display_handle()
    }
}

impl OverlayHost for WaylandHost {
    type Overlay = Overlay;
    type Error = Error;

    fn create_overlay(&mut self, monitor: &MonitorInfo) -> Result<Overlay, Error> {
        let output = self
            .outputs
            .outputs()
            .find(|output| {
                self.outputs.info(output).is_some_and(|info| {
                    monitor_id_for_output(info.id, info.name.as_deref(), &*self.windows)
                        == monitor.id
                })
            })
            .ok_or(Error::Output(monitor.id))?;

        Ok(Overlay {
            snow: (self.new_snow)(monitor.id),
            layer: None,
            output,
            output_size: (monitor.rect.width as u32, monitor.rect.height as u32),
            integer_scale: monitor.scale as u32,
            window_revision: None,
            fullscreen_focused: false,
            margins: [0; 4],
        })
    }
}

impl WaylandHost {
    fn overlay_for_surface(&mut self, surface: &WlSurface) -> Option<&mut Overlay> {
        Self::find_overlay(&mut self.overlays, surface)
    }

    fn find_overlay<'a>(
        overlays: &'a mut [Overlay],
        surface: &WlSurface,
    ) -> Option<&'a mut Overlay> {
        overlays.iter_mut().find(|overlay| {
            overlay
                .layer
                .as_ref()
                .is_some_and(|layer| layer.surface.wl_surface() == surface)
        })
    }

    fn create_layer(
        &mut self,
        output: &WlOutput,
        [top, right, bottom, left]: [i32; 4],
    ) -> Result<LayerOverlay, Error> {
        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            surface,
            if self.hyprland {
                Layer::Overlay
            } else {
                Layer::Top
            },
            Some("yuki"),
            Some(output),
        );
        layer.set_anchor(Anchor::all());
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_margin(top, right, bottom, left);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);

        let surface = layer.wl_surface();
        let region = Region::new(&self.compositor)?;
        surface.set_input_region(Some(region.wl_region()));

        let target = self.instance.create_surface(WaylandWindow {
            layer: layer.clone(),
            backend: self.backend.clone(),
        })?;
        if self.gpu.is_none() {
            self.gpu = Some(pollster::block_on(Gpu::new(&self.instance, &target))?);
        }
        let target = self
            .gpu
            .as_ref()
            .unwrap()
            // KWin is already pacing us via frame callbacks. Avoid an extra FIFO wait.
            .attach(target, self.flake_count, !self.hyprland)?;
        let viewport = self
            .fractional_scaling
            .as_ref()
            .map(|(manager, viewporter)| {
                (
                    manager.get_fractional_scale(surface, &self.qh, surface.clone()),
                    viewporter.get_viewport(surface, &self.qh, ()),
                )
            });

        layer.commit();
        Ok(LayerOverlay {
            target,
            surface: layer,
            viewport,
            configured_size: None,
            fractional_scale: None,
            last_frame: None,
            frame_pending: false,
            input_rects: Vec::new(),
            next_input_rects: Vec::new(),
        })
    }
}

impl WaylandHost {
    fn fail(&mut self, error: Error) {
        if self.error.is_none() {
            self.error = Some(error);
            self.signal.stop();
        }
    }

    fn draw(&mut self) {
        if self.error.is_some() {
            return;
        }
        self.windows.refresh();
        // Let every output park its piles before any output draws.
        for overlay in &mut self.overlays {
            if overlay.window_revision != Some(self.windows.revision()) {
                let status = self
                    .outputs
                    .info(&overlay.output)
                    .and_then(|info| self.windows.output(info.name.as_deref()?));
                overlay.fullscreen_focused =
                    status.map_or(!self.hyprland, |status| status.fullscreen_focused);
                let margins = status.map_or([0; 4], |status| status.margins);
                if margins != overlay.margins {
                    overlay.margins = margins;
                    if let Some(layer) = &overlay.layer {
                        let [top, right, bottom, left] = margins;
                        layer.surface.set_margin(top, right, bottom, left);
                        layer.surface.wl_surface().commit();
                    }
                }
                overlay.snow.set_windows(
                    self.windows.known_windows(),
                    status.map(|status| status.monitor),
                    status.map_or(0.0, |status| status.bottom_reserved),
                );
                overlay.window_revision = Some(self.windows.revision());
            }
        }
        let idle_inhibited = self.idle_inhibited || self.windows.idle_inhibited();
        for index in 0..self.overlays.len() {
            let overlay = &mut self.overlays[index];
            let active = self.windows.enabled()
                && self.animate
                && overlay
                    .snow
                    .active(overlay.fullscreen_focused, self.locked, idle_inhibited);
            if !active {
                if overlay.layer.take().is_some() {
                    overlay.snow.paused();
                    tracing::debug!(output = ?overlay.output.id(), "paused snow");
                }
                continue;
            }
            if overlay.layer.is_none() {
                let output = overlay.output.clone();
                let margins = overlay.margins;
                match self.create_layer(&output, margins) {
                    Ok(layer) => self.overlays[index].layer = Some(layer),
                    Err(error) => {
                        self.fail(error);
                        return;
                    }
                }
            }
            let overlay = &mut self.overlays[index];
            let layer = overlay.layer.as_mut().unwrap();
            let presented = match layer.draw(
                self.gpu.as_ref().unwrap(),
                &self.qh,
                overlay.integer_scale,
                &mut *overlay.snow,
            ) {
                Ok(presented) => presented,
                Err(error) => {
                    self.fail(error.into());
                    return;
                }
            };
            if presented
                && self.mouse_snowballs
                && let Err(error) = layer.update_input(&self.compositor, &*overlay.snow)
            {
                self.fail(error.into());
                return;
            }
        }
    }
}

impl LayerOverlay {
    fn update_input(
        &mut self,
        compositor: &CompositorState,
        snow: &dyn FrameSource,
    ) -> Result<(), GlobalError> {
        self.next_input_rects.clear();
        snow.snow_input(&mut self.next_input_rects);
        if self.input_rects != self.next_input_rects {
            let region = Region::new(compositor)?;
            for &[x, y, width, height] in &self.next_input_rects {
                region.wl_region().add(x, y, width, height);
            }
            let surface = self.surface.wl_surface();
            surface.set_input_region(Some(region.wl_region()));
            surface.commit();
            std::mem::swap(&mut self.input_rects, &mut self.next_input_rects);
        }
        Ok(())
    }

    fn draw(
        &mut self,
        gpu: &Gpu,
        qh: &QueueHandle<WaylandHost>,
        integer_scale: u32,
        snow: &mut dyn FrameSource,
    ) -> Result<bool, yuki_render::Error> {
        let Some(size) = self.configured_size else {
            return Ok(false);
        };
        let scale = self.fractional_scale.unwrap_or(integer_scale * SCALE_UNIT);
        if self.frame_pending {
            return Ok(false);
        }

        let surface = self.surface.wl_surface();
        let (width, height) = size;
        let buffer = (scaled_size(width, scale), scaled_size(height, scale));
        let request_frame = || {
            surface.frame(qh, FrameCallbackData(surface.clone()));
        };
        let presented = gpu.draw(
            &mut self.target,
            buffer,
            size,
            || snow.frame(size),
            || {
                if self.last_frame != Some((size, scale)) {
                    if let Some((_, viewport)) = &self.viewport {
                        viewport.set_destination(width as i32, height as i32);
                    } else {
                        surface.set_buffer_scale(integer_scale as i32);
                    }
                }
                request_frame();
            },
        )?;
        if presented {
            self.last_frame = Some((size, scale));
            self.frame_pending = true;
        } else if self.last_frame.is_some() {
            request_frame();
            surface.commit();
            self.frame_pending = true;
        }
        Ok(presented)
    }
}

fn monitor_id_for_output(
    global_id: u32,
    name: Option<&str>,
    windows: &dyn WaylandWindows,
) -> MonitorId {
    name.and_then(|name| windows.output(name))
        .map_or_else(|| global_id.into(), |status| status.monitor.id)
}

fn scaled_size(logical: u32, scale: u32) -> u32 {
    let unit = u64::from(SCALE_UNIT);
    let pixels = (u64::from(logical) * u64::from(scale) + unit / 2) / unit;
    u32::try_from(pixels.max(1)).unwrap_or(u32::MAX)
}

impl OutputHandler for WaylandHost {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        let Some(info) = self.outputs.info(&output) else {
            return;
        };
        let scale = info.scale_factor.max(1);
        let (x, y) = info.logical_position.unwrap_or(info.location);
        let (width, height) = info.logical_size.unwrap_or_else(|| {
            info.modes
                .iter()
                .find(|mode| mode.current)
                .map_or((1, 1), |mode| {
                    (mode.dimensions.0 / scale, mode.dimensions.1 / scale)
                })
        });
        let monitor = MonitorInfo {
            id: monitor_id_for_output(info.id, info.name.as_deref(), &*self.windows),
            rect: Rect {
                x: x.into(),
                y: y.into(),
                width: width.max(1).into(),
                height: height.max(1).into(),
            },
            scale: scale.into(),
        };
        match self.create_overlay(&monitor) {
            Ok(overlay) => {
                tracing::debug!(output = ?info.name, "created overlay");
                self.overlays.push(overlay);
            }
            Err(error) => self.fail(error),
        }
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        let Some(info) = self.outputs.info(&output) else {
            return;
        };
        if let Some(overlay) = self.overlays.iter_mut().find(|o| o.output == output) {
            overlay.window_revision = None;
            overlay.integer_scale = info.scale_factor.max(1) as u32;
            if let Some((width, height)) = info.logical_size {
                overlay.output_size = (width.max(1) as u32, height.max(1) as u32);
            }
        }
    }

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.overlays.retain(|overlay| overlay.output != output);
    }
}

impl LayerShellHandler for WaylandHost {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.overlays.retain(|overlay| {
            overlay
                .layer
                .as_ref()
                .is_none_or(|active| active.surface != *layer)
        });
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if let Some(overlay) = self.overlay_for_surface(layer.wl_surface()) {
            let (width, height) = configure.new_size;
            let (fallback_width, fallback_height) = overlay.output_size;
            overlay.layer.as_mut().unwrap().configured_size = Some((
                if width == 0 { fallback_width } else { width },
                if height == 0 { fallback_height } else { height },
            ));
        }
    }
}

impl CompositorHandler for WaylandHost {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        factor: i32,
    ) {
        if let Some(overlay) = self.overlay_for_surface(surface) {
            overlay.integer_scale = factor.max(1) as u32;
        }
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &WlSurface, _: u32) {
        if let Some(overlay) = self.overlay_for_surface(surface) {
            overlay.layer.as_mut().unwrap().frame_pending = false;
        }
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: Transform,
    ) {
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
}

impl Dispatch<WpFractionalScaleV1, WlSurface> for WaylandHost {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        surface: &WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && scale > 0
            && let Some(overlay) = state.overlay_for_surface(surface)
        {
            overlay.layer.as_mut().unwrap().fractional_scale = Some(scale);
        }
    }
}

delegate_noop!(WaylandHost: ignore WpFractionalScaleManagerV1);
delegate_noop!(WaylandHost: ignore WpViewporter);
delegate_noop!(WaylandHost: ignore WpViewport);
delegate_registry!(WaylandHost);
delegate_dispatch2!(WaylandHost);

impl ProvidesRegistryState for WaylandHost {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }

    registry_handlers![OutputState, SeatState];
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Outputs;

    impl WaylandWindows for Outputs {
        fn refresh(&mut self) {}
        fn revision(&self) -> u64 {
            0
        }
        fn known_windows(&self) -> &[WindowInfo] {
            &[]
        }
        fn output(&self, name: &str) -> Option<OutputStatus> {
            let id = match name {
                "DP-1" => 3,
                "HDMI-A-1" => 5,
                _ => return None,
            };
            Some(OutputStatus {
                monitor: MonitorInfo {
                    id,
                    rect: Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 1920.0,
                        height: 1080.0,
                    },
                    scale: 1.0,
                },
                bottom_reserved: 0.0,
                margins: [0; 4],
                fullscreen_focused: false,
            })
        }
    }

    #[test]
    fn maps_wayland_outputs_to_platform_monitor_ids_by_name() {
        let outputs = Outputs;
        assert_eq!(monitor_id_for_output(10, Some("DP-1"), &outputs), 3);
        assert_eq!(monitor_id_for_output(20, Some("HDMI-A-1"), &outputs), 5);
        assert_eq!(monitor_id_for_output(30, Some("missing"), &outputs), 30);
        assert_eq!(monitor_id_for_output(30, None, &outputs), 30);
    }

    #[test]
    fn fractional_scale_rounds_to_the_nearest_buffer_pixel() {
        assert_eq!(scaled_size(801, 150), 1001);
        assert_eq!(scaled_size(802, 150), 1003);
    }
}
