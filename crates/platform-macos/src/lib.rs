#[cfg(target_os = "macos")]
mod menu;
#[cfg(any(target_os = "macos", test))]
mod windows;

#[cfg(target_os = "macos")]
mod host {
    use std::{
        collections::HashMap,
        sync::Arc,
        time::{Duration, Instant},
    };

    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSColor, NSFloatingWindowLevel, NSView, NSWindow, NSWindowCollectionBehavior,
    };
    use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::{
        application::ApplicationHandler,
        dpi::{LogicalPosition, LogicalSize},
        error::{EventLoopError, OsError},
        event::WindowEvent,
        event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
        platform::macos::{
            ActivationPolicy, EventLoopBuilderExtMacOS, MonitorHandleExtMacOS,
            WindowAttributesExtMacOS,
        },
        window::{Window, WindowId},
    };
    use yuki_platform::{FrameSource, MonitorId, WakeFn};
    use yuki_render::{FlakeRenderer, Gpu};

    use crate::{
        menu::{MenuEvent, StatusMenu},
        windows::{
            DisplayGeometry, MacosWindows, WindowError, flip_display_y, fullscreen_on_display,
            is_screen_locked, query_displays,
        },
    };

    // ~30 Hz.
    const POLL_INTERVAL: Duration = Duration::from_millis(33);
    const DISPLAY_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

    #[derive(Debug, thiserror::Error)]
    pub enum Error {
        #[error("macOS event loop failed")]
        EventLoop(#[from] EventLoopError),
        #[error("could not create macOS overlay window")]
        Window(#[from] OsError),
        #[error("could not inspect native overlay window handle")]
        Handle(#[from] raw_window_handle::HandleError),
        #[error("overlay view has no owning NSWindow")]
        MissingNsWindow,
        #[error("macOS backend must run on the main thread")]
        MainThread,
        #[error("could not create a Metal GPU surface")]
        Surface(#[from] wgpu::CreateSurfaceError),
        #[error(transparent)]
        Render(#[from] yuki_render::Error),
        #[error(transparent)]
        Windows(#[from] WindowError),
    }

    struct Output {
        snow: Box<dyn FrameSource>,
        window: Option<Arc<Window>>,
        ns_window: Option<Retained<NSWindow>>,
        target: Option<FlakeRenderer>,
        display: DisplayGeometry,
        visible: bool,
        next_frame: Instant,
        window_revision: Option<u64>,
    }

    struct Host {
        windows: MacosWindows,
        instance: wgpu::Instance,
        gpu: Option<Gpu>,
        outputs: Vec<Output>,
        new_snow: Box<dyn Fn(MonitorId) -> Box<dyn FrameSource>>,
        flake_count: u32,
        animate: bool,
        enabled: bool,
        screen_locked: bool,
        status_menu: Option<StatusMenu>,
        proxy: EventLoopProxy<MenuEvent>,
        next_display_check: Instant,
        next_window_poll: Instant,
        error: Option<Error>,
    }

    pub fn run(
        flake_count: u32,
        animate: bool,
        _mouse_snowballs: bool,
        on_wake: impl FnOnce(WakeFn),
        new_snow: impl Fn(MonitorId) -> Box<dyn FrameSource> + 'static,
    ) -> Result<(), Error> {
        let mut builder = EventLoop::<MenuEvent>::with_user_event();
        builder
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_default_menu(false);
        let event_loop = builder.build()?;
        let proxy = event_loop.create_proxy();
        let wake_proxy = proxy.clone();
        on_wake(Arc::new(move || {
            let _ = wake_proxy.send_event(MenuEvent::Wake);
        }));
        let now = Instant::now();

        let mut host = Host {
            windows: MacosWindows::new(),
            instance: wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::METAL,
                ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
                    event_loop.owned_display_handle(),
                ))
            }),
            gpu: None,
            outputs: Vec::new(),
            new_snow: Box::new(new_snow),
            flake_count,
            animate,
            enabled: true,
            screen_locked: false,
            status_menu: None,
            proxy,
            next_display_check: now,
            next_window_poll: now,
            error: None,
        };
        event_loop.run_app(&mut host)?;
        host.error.map_or(Ok(()), Err)
    }

    fn apply_overlay_attrs(
        ns_window: &NSWindow,
        main_screen_height: f64,
        display: &DisplayGeometry,
    ) {
        ns_window.setOpaque(false);
        ns_window.setBackgroundColor(Some(&NSColor::clearColor()));
        ns_window.setHasShadow(false);
        ns_window.setIgnoresMouseEvents(true);
        ns_window.setLevel(NSFloatingWindowLevel);
        ns_window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        let rect = display.info.rect;
        let y = flip_display_y(main_screen_height, rect.y, rect.height);
        ns_window.setFrame_display(
            NSRect::new(
                NSPoint::new(rect.x, y),
                NSSize::new(rect.width, rect.height),
            ),
            false,
        );
    }

    impl Host {
        fn fail(&mut self, event_loop: &ActiveEventLoop, error: Error) {
            self.error = Some(error);
            event_loop.exit();
        }

        fn refresh_displays(
            &mut self,
            event_loop: &ActiveEventLoop,
            now: Instant,
        ) -> Result<bool, Error> {
            let mtm = MainThreadMarker::new().ok_or(Error::MainThread)?;
            let refresh_rates: HashMap<u32, Duration> = event_loop
                .available_monitors()
                .map(|handle| {
                    let rate = handle
                        .refresh_rate_millihertz()
                        .filter(|&rate| rate > 0)
                        .unwrap_or(60_000);
                    (
                        handle.native_id(),
                        Duration::from_secs_f64(1000.0 / f64::from(rate)),
                    )
                })
                .collect();

            let Some((main_height, displays)) = query_displays(mtm, |id| {
                refresh_rates
                    .get(&id)
                    .copied()
                    .unwrap_or_else(|| Duration::from_secs_f64(1.0 / 60.0))
            }) else {
                self.outputs.clear();
                return Ok(self.windows.set_displays(0.0, Vec::new()));
            };

            self.outputs
                .retain(|output| displays.iter().any(|d| d.info.id == output.display.info.id));

            for &display in &displays {
                if let Some(output) = self
                    .outputs
                    .iter_mut()
                    .find(|output| output.display.info.id == display.info.id)
                {
                    if output.display.info.rect != display.info.rect
                        || (output.display.info.scale - display.info.scale).abs() > f64::EPSILON
                    {
                        output.target = None;
                        output.ns_window = None;
                        output.window = None;
                        output.visible = false;
                        output.snow.paused();
                    }
                    output.display = display;
                } else {
                    self.outputs.push(Output {
                        snow: (self.new_snow)(display.info.id),
                        window: None,
                        ns_window: None,
                        target: None,
                        display,
                        visible: false,
                        next_frame: now,
                        window_revision: None,
                    });
                }
            }

            Ok(self.windows.set_displays(main_height, displays))
        }

        fn create_overlay(
            &mut self,
            event_loop: &ActiveEventLoop,
            idx: usize,
            now: Instant,
        ) -> Result<(), Error> {
            let output = &mut self.outputs[idx];
            let rect = output.display.info.rect;
            let window = Arc::new(
                event_loop.create_window(
                    Window::default_attributes()
                        .with_title("yuki")
                        .with_transparent(true)
                        .with_decorations(false)
                        .with_resizable(false)
                        .with_has_shadow(false)
                        .with_visible(false)
                        .with_position(LogicalPosition::new(rect.x, rect.y))
                        .with_inner_size(LogicalSize::new(rect.width, rect.height)),
                )?,
            );
            if let Err(error) = window.set_cursor_hittest(false) {
                tracing::warn!(%error, "set_cursor_hittest(false) failed");
            }
            let ns_window = match window.window_handle()?.as_raw() {
                RawWindowHandle::AppKit(handle) => {
                    let ns_view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
                    ns_view.window().ok_or(Error::MissingNsWindow)?
                }
                _ => return Err(Error::MissingNsWindow),
            };
            apply_overlay_attrs(&ns_window, self.windows.main_screen_height, &output.display);

            let surface = self.instance.create_surface(window.clone())?;
            if self.gpu.is_none() {
                self.gpu = Some(pollster::block_on(Gpu::new(&self.instance, &surface))?);
            }
            output.target = Some(self.gpu.as_ref().unwrap().attach(
                surface,
                self.flake_count,
                false,
            )?);
            output.window = Some(window);
            output.ns_window = Some(ns_window);
            output.visible = false;
            output.next_frame = now;
            Ok(())
        }

        fn tick(&mut self, event_loop: &ActiveEventLoop) -> Result<(), Error> {
            let now = Instant::now();
            let mut windows_dirty = false;

            if now >= self.next_display_check {
                windows_dirty |= self.refresh_displays(event_loop, now)?;
                self.next_display_check = now + DISPLAY_REFRESH_INTERVAL;
            }

            if windows_dirty || now >= self.next_window_poll {
                windows_dirty |= self.windows.refresh()?;
                self.screen_locked = is_screen_locked();
                self.next_window_poll = now + POLL_INTERVAL;
            }

            for output in &mut self.outputs {
                if !windows_dirty && output.window_revision == Some(self.windows.revision) {
                    continue;
                }
                output.snow.set_windows(
                    &self.windows.windows,
                    Some(output.display.info),
                    output.display.ground_inset as f32,
                );
                output.window_revision = Some(self.windows.revision);
            }

            let mut wake = self.next_display_check.min(self.next_window_poll);
            for idx in 0..self.outputs.len() {
                let fullscreen =
                    fullscreen_on_display(&self.windows.windows, self.outputs[idx].display.info.id);
                let active = self.enabled
                    && self.animate
                    && self.outputs[idx]
                        .snow
                        .active(fullscreen, self.screen_locked, false);
                if !active {
                    let output = &mut self.outputs[idx];
                    if output.visible {
                        if let Some(ns_window) = &output.ns_window {
                            ns_window.orderOut(None);
                        }
                        output.visible = false;
                        output.snow.paused();
                    }
                    continue;
                }

                if self.outputs[idx].window.is_none() {
                    self.create_overlay(event_loop, idx, now)?;
                }
                let output = &mut self.outputs[idx];
                if !output.visible {
                    if let Some(ns_window) = &output.ns_window {
                        apply_overlay_attrs(
                            ns_window,
                            self.windows.main_screen_height,
                            &output.display,
                        );
                        // Order front without making key so active apps keep focus.
                        ns_window.orderFrontRegardless();
                    }
                    output.visible = true;
                    output.next_frame = now;
                }
                if now >= output.next_frame {
                    if let Some(window) = &output.window {
                        window.request_redraw();
                    }
                    output.next_frame = now + output.display.refresh_interval;
                }
                wake = wake.min(output.next_frame);
            }

            event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
            Ok(())
        }

        fn draw(&mut self, window_id: WindowId) -> Result<(), Error> {
            if !self.enabled || !self.animate || self.screen_locked {
                return Ok(());
            }
            let Some(output) = self.outputs.iter_mut().find(|output| {
                output
                    .window
                    .as_ref()
                    .is_some_and(|window| window.id() == window_id)
            }) else {
                return Ok(());
            };
            if !output.visible {
                return Ok(());
            }
            let (Some(window), Some(target)) = (output.window.as_ref(), output.target.as_mut())
            else {
                return Ok(());
            };
            let size = window.inner_size();
            if size.width == 0 || size.height == 0 {
                return Ok(());
            }
            let scale = window.scale_factor().max(1.0);
            let logical_size = (
                (f64::from(size.width) / scale).round().max(1.0) as u32,
                (f64::from(size.height) / scale).round().max(1.0) as u32,
            );
            self.gpu.as_ref().unwrap().draw(
                target,
                (size.width, size.height),
                logical_size,
                || output.snow.frame(logical_size),
                || window.pre_present_notify(),
            )?;
            Ok(())
        }
    }

    impl ApplicationHandler<MenuEvent> for Host {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.status_menu.is_none() {
                match MainThreadMarker::new() {
                    Some(mtm) => {
                        self.status_menu =
                            Some(StatusMenu::new(mtm, self.enabled, self.proxy.clone()));
                    }
                    None => {
                        self.fail(event_loop, Error::MainThread);
                        return;
                    }
                }
            }
            if let Err(error) = self.tick(event_loop) {
                self.fail(event_loop, error);
            }
        }

        fn user_event(&mut self, event_loop: &ActiveEventLoop, event: MenuEvent) {
            match event {
                MenuEvent::Toggle => {
                    self.enabled = !self.enabled;
                    if let Some(menu) = &self.status_menu {
                        menu.set_enabled(self.enabled);
                    }
                    if let Err(error) = self.tick(event_loop) {
                        self.fail(event_loop, error);
                    }
                }
                MenuEvent::Wake => {
                    if let Err(error) = self.tick(event_loop) {
                        self.fail(event_loop, error);
                    }
                }
                MenuEvent::Quit => event_loop.exit(),
            }
        }

        fn window_event(
            &mut self,
            event_loop: &ActiveEventLoop,
            window_id: WindowId,
            event: WindowEvent,
        ) {
            match event {
                WindowEvent::RedrawRequested => {
                    if let Err(error) = self.draw(window_id) {
                        self.fail(event_loop, error);
                    }
                }
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    if let Some(output) = self.outputs.iter_mut().find(|output| {
                        output
                            .window
                            .as_ref()
                            .is_some_and(|window| window.id() == window_id)
                    }) {
                        output.next_frame = Instant::now();
                    }
                }
                WindowEvent::CloseRequested => event_loop.exit(),
                _ => {}
            }
        }

        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            if let Err(error) = self.tick(event_loop) {
                self.fail(event_loop, error);
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use host::{Error, run};
