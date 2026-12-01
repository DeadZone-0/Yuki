//! Wayland layer-shell overlay for Hyprland.

#![cfg(target_os = "linux")]

mod mouse;
mod pause;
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
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
};
use wayland_backend::client::{Backend, WaylandError};
pub use windows::{HyprlandWindows, IpcError};
use yuki_platform::{MonitorId, MonitorInfo, OverlayHost, Rect, WindowInfo, WindowProvider};
use yuki_render::{FlakeRenderer, Frame, Gpu};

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
}

#[derive(Clone, Copy)]
pub enum SnowballAction {
    Use,
    Drop,
}

pub trait FrameSource {
    fn set_windows(
        &mut self,
        windows: &[WindowInfo],
        monitor: Option<MonitorInfo>,
        ground_inset: f32,
    );
    fn paused(&mut self);
    fn snowball(&mut self, action: SnowballAction, pos: [f32; 2]);
    fn is_holding_snowball(&self) -> bool;
    fn take_held_snowball(&mut self) -> Option<(f32, u64)>;
    fn carry_snowball(&mut self, pos: [f32; 2], incoming: Option<(f32, u64)>);
    fn frame(&mut self, size: (u32, u32)) -> Frame<'_>;
}

pub fn run(
    flake_count: u32,
    animate: bool,
    mouse_snowballs: bool,
    new_snow: impl Fn(MonitorId) -> Box<dyn FrameSource> + 'static,
) -> Result<(), Error> {
    let connection = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&connection)?;
    let qh = queue.handle();

    let mut event_loop = EventLoop::try_new()?;
    let signal = event_loop.get_signal();
    ctrlc::set_handler({
        let signal = signal.clone();
        move || {
            signal.stop();
            signal.wakeup();
        }
    })?;
    let windows = HyprlandWindows::connect({
        let signal = signal.clone();
        move || signal.wakeup()
    })?;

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
        idle_inhibited: pause::subscribe(&globals, &qh),
        windows,
        backend: connection.backend(),
        qh,
        signal,
        error: None,
    };

    WaylandSource::new(connection.clone(), queue)
        .insert(event_loop.handle())
        .map_err(|err| err.error)?;
    let _mouse = (animate && mouse_snowballs).then(mouse::MouseBindings::install);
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
    registry: RegistryState,
    instance: wgpu::Instance,
    gpu: Option<Gpu>,
    flake_count: u32,
    animate: bool,
    new_snow: Box<dyn Fn(MonitorId) -> Box<dyn FrameSource>>,
    overlays: Vec<Overlay>,
    locked: bool,
    idle_inhibited: bool,
    windows: HyprlandWindows,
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
}

struct LayerOverlay {
    target: FlakeRenderer,
    surface: LayerSurface,
    viewport: Option<(WpFractionalScaleV1, WpViewport)>,
    configured_size: Option<(u32, u32)>,
    fractional_scale: Option<u32>,
    last_frame: Option<((u32, u32), u32)>,
    frame_pending: bool,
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
                self.outputs
                    .info(output)
                    .is_some_and(|info| u64::from(info.id) == monitor.id)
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
        })
    }
}

impl WaylandHost {
    fn overlay_at(&self, [x, y]: [f64; 2]) -> Option<(usize, [f32; 2])> {
        self.overlays
            .iter()
            .enumerate()
            .find_map(|(index, overlay)| {
                if overlay.fullscreen_focused {
                    return None;
                }
                let info = self.outputs.info(&overlay.output)?;
                let rect = self.windows.monitor(info.name.as_deref()?)?.rect;
                let (x, y) = (x - rect.x, y - rect.y);
                ((0.0..rect.width).contains(&x) && (0.0..rect.height).contains(&y))
                    .then_some((index, [x as f32, y as f32]))
            })
    }

    fn carry_snowball(&mut self, index: usize, pos: [f32; 2]) {
        let incoming = if self.overlays[index].snow.is_holding_snowball() {
            None
        } else {
            self.overlays
                .iter_mut()
                .filter(|overlay| !overlay.fullscreen_focused)
                .find_map(|overlay| overlay.snow.take_held_snowball())
        };
        self.overlays[index].snow.carry_snowball(pos, incoming);
    }

    fn overlay_for_surface(&mut self, surface: &WlSurface) -> Option<&mut Overlay> {
        self.overlays.iter_mut().find(|overlay| {
            overlay
                .layer
                .as_ref()
                .is_some_and(|layer| layer.surface.wl_surface() == surface)
        })
    }

    fn create_layer(&mut self, output: &WlOutput) -> Result<LayerOverlay, Error> {
        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            surface,
            Layer::Overlay,
            Some("yuki"),
            Some(output),
        );
        layer.set_anchor(Anchor::all());
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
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
            .attach(target, self.flake_count)?;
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
        for update in self.windows.changes() {
            if let Err(error) = update {
                tracing::warn!(%error, "could not refresh Hyprland windows");
            }
        }
        // Let every output park its piles before any output draws.
        for overlay in &mut self.overlays {
            if overlay.window_revision != Some(self.windows.revision) {
                let status = self
                    .outputs
                    .info(&overlay.output)
                    .and_then(|info| self.windows.output(info.name.as_deref()?));
                overlay.fullscreen_focused = status.is_some_and(|status| status.fullscreen_focused);
                overlay.snow.set_windows(
                    self.windows.known_windows(),
                    status.map(|status| status.monitor),
                    status.map_or(0.0, |status| status.bottom_reserved),
                );
                overlay.window_revision = Some(self.windows.revision);
            }
        }
        let paused = self.locked
            || !self.windows.enabled()
            || self.idle_inhibited
            || self.windows.idle_inhibited();
        let cursor = self.windows.take_cursor();
        let actions = self.windows.take_snowball_actions();
        if !paused && self.animate {
            if let Some((index, pos)) = cursor.and_then(|pos| self.overlay_at(pos)) {
                self.carry_snowball(index, pos);
            }
            for (action, pos) in actions {
                if let Some((index, pos)) = self.overlay_at(pos) {
                    self.carry_snowball(index, pos);
                    self.overlays[index].snow.snowball(action, pos);
                }
            }
        }
        for index in 0..self.overlays.len() {
            let overlay = &mut self.overlays[index];
            if paused || overlay.fullscreen_focused || !self.animate {
                if overlay.layer.take().is_some() {
                    overlay.snow.paused();
                    tracing::debug!(output = ?overlay.output.id(), "paused snow");
                }
                continue;
            }
            if overlay.layer.is_none() {
                let output = overlay.output.clone();
                match self.create_layer(&output) {
                    Ok(layer) => self.overlays[index].layer = Some(layer),
                    Err(error) => {
                        self.fail(error);
                        return;
                    }
                }
            }
            let overlay = &mut self.overlays[index];
            if let Err(error) = overlay.layer.as_mut().unwrap().draw(
                self.gpu.as_ref().unwrap(),
                &self.qh,
                overlay.integer_scale,
                &mut *overlay.snow,
            ) {
                self.fail(error.into());
                return;
            }
        }
        self.windows.track_cursor(
            !paused
                && self.animate
                && self.overlays.iter().any(|overlay| {
                    !overlay.fullscreen_focused && overlay.snow.is_holding_snowball()
                }),
        );
    }
}

impl LayerOverlay {
    fn draw(
        &mut self,
        gpu: &Gpu,
        qh: &QueueHandle<WaylandHost>,
        integer_scale: u32,
        snow: &mut dyn FrameSource,
    ) -> Result<(), yuki_render::Error> {
        let Some(size) = self.configured_size else {
            return Ok(());
        };
        let scale = self.fractional_scale.unwrap_or(integer_scale * SCALE_UNIT);
        if self.frame_pending {
            return Ok(());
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
        Ok(())
    }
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
            id: info.id.into(),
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

    registry_handlers![OutputState];
}

#[cfg(test)]
mod tests {
    use super::scaled_size;

    #[test]
    fn fractional_scale_rounds_to_the_nearest_buffer_pixel() {
        assert_eq!(scaled_size(801, 150), 1001);
        assert_eq!(scaled_size(802, 150), 1003);
    }
}
