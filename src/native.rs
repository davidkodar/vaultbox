//! Keep the Wayland event loop alive even when no Vaultbox window exists.
use anyhow::{Context, Result};
use glutin::{
    config::ConfigTemplateBuilder,
    context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentContext},
    display::{GetGlDisplay, GlDisplay},
    prelude::*,
    surface::{Surface, SurfaceAttributesBuilder, WindowSurface},
};
use raw_window_handle::HasWindowHandle;
use std::{
    ffi::CString,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};
struct View {
    egui: egui_glow::EguiGlow,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    window: Window,
    transparent: bool,
}
impl View {
    fn new(event_loop: &ActiveEventLoop) -> Result<Self> {
        let attributes = Window::default_attributes()
            .with_title("Vaultbox")
            .with_transparent(true)
            .with_inner_size(winit::dpi::LogicalSize::new(1180., 820.))
            .with_min_inner_size(winit::dpi::LogicalSize::new(780., 600.));
        let attributes = winit::platform::wayland::WindowAttributesExtWayland::with_name(
            attributes, "vaultbox", "Vaultbox",
        );
        let attributes = winit::platform::x11::WindowAttributesExtX11::with_name(
            attributes, "vaultbox", "Vaultbox",
        );
        let (window, config) = glutin_winit::DisplayBuilder::new()
            .with_window_attributes(Some(attributes))
            .build(event_loop, ConfigTemplateBuilder::new(), |configs| {
                configs
                    .max_by_key(|c| (c.supports_transparency().unwrap_or(false), c.num_samples()))
                    .expect("No OpenGL display configuration")
            })
            .map_err(|e| anyhow::anyhow!("Cannot create native window: {e}"))?;
        let transparent = config.alpha_size() > 0 && config.supports_transparency() != Some(false);
        let window = window.context("Native window was not created")?;
        let display = config.display();
        let raw = window.window_handle()?.as_raw();
        let attributes = ContextAttributesBuilder::new().build(Some(raw));
        let fallback = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(None))
            .build(Some(raw));
        let context = unsafe {
            display
                .create_context(&config, &attributes)
                .or_else(|_| display.create_context(&config, &fallback))
        }?;
        let size = window.inner_size();
        let width = NonZeroU32::new(size.width.max(1)).unwrap();
        let height = NonZeroU32::new(size.height.max(1)).unwrap();
        let attributes = SurfaceAttributesBuilder::<WindowSurface>::new().build(raw, width, height);
        let surface = unsafe { display.create_window_surface(&config, &attributes) }?;
        let context = context.make_current(&surface)?;
        let gl = Arc::new(unsafe {
            egui_glow::glow::Context::from_loader_function(|name| {
                display.get_proc_address(&CString::new(name).unwrap())
            })
        });
        let egui = egui_glow::EguiGlow::new(
            event_loop,
            gl,
            None,
            Some(window.scale_factor() as f32),
            false,
        );
        Ok(Self {
            egui,
            surface,
            context,
            window,
            transparent,
        })
    }
    fn draw(&mut self, app: &mut crate::gui::Gui) -> Result<()> {
        self.context.make_current(&self.surface)?;
        app.transparency_supported = self.transparent;
        self.egui.run(&self.window, |ctx| app.draw(ctx));
        self.egui
            .painter
            .clear(self.window.inner_size().into(), [0., 0., 0., 0.]);
        self.egui.paint(&self.window);
        self.surface.swap_buffers(&self.context)?;
        Ok(())
    }
}
impl Drop for View {
    fn drop(&mut self) {
        let _ = self.context.make_current(&self.surface);
        self.egui.destroy();
    }
}
struct Resident {
    app: crate::gui::Gui,
    view: Option<View>,
    headless: eframe::egui::Context,
    error: Option<String>,
    last_redraw: Instant,
}
impl ApplicationHandler for Resident {
    fn resumed(&mut self, _: &ActiveEventLoop) {}
    fn window_event(&mut self, _event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(view) = self.view.as_mut().filter(|v| v.window.id() == id) else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => {
                self.app.quit = true;
            }
            WindowEvent::Resized(size) => {
                if let (Some(w), Some(h)) =
                    (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
                {
                    view.surface.resize(&view.context, w, h);
                }
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = view.draw(&mut self.app) {
                    eprintln!("Vaultbox window failed: {e:#}. Backups continue in the background.");
                    self.error = Some(format!("{e:#}"));
                    self.app.window_unavailable(&format!("{e:#}"));
                }
            }
            _ => {
                let response = view.egui.on_window_event(&view.window, &event);
                if response.repaint {
                    view.window.request_redraw();
                }
            }
        }
    }
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.app.poll(&self.headless);
        if self.app.closed {
            self.view = None;
            event_loop.exit();
            return;
        }
        if !self.app.hidden && self.error.is_some() {
            self.error = None;
        }
        if self.app.hidden || self.error.is_some() {
            self.view = None;
        } else if self.view.is_none() && self.error.is_none() {
            match View::new(event_loop) {
                Ok(view) => {
                    self.app.reset_theme();
                    self.view = Some(view);
                }
                Err(e) => {
                    eprintln!("Vaultbox window failed: {e:#}. Backups continue in the background.");
                    self.error = Some(format!("{e:#}"));
                    self.app.window_unavailable(&format!("{e:#}"));
                    event_loop.set_control_flow(ControlFlow::WaitUntil(
                        Instant::now() + Duration::from_millis(50),
                    ));
                    return;
                }
            }
        }
        let interval = Duration::from_millis(if self.app.active_work() { 80 } else { 500 });
        if self.last_redraw.elapsed() >= interval {
            if let Some(view) = &self.view {
                view.window.request_redraw();
            }
            self.last_redraw = Instant::now();
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.last_redraw + interval));
    }
}
pub fn run(app: crate::gui::Gui) -> Result<()> {
    run_prepared(app, EventLoop::new()?)
}
pub(crate) fn run_prepared(app: crate::gui::Gui, event_loop: EventLoop<()>) -> Result<()> {
    let mut resident = Resident {
        app,
        view: None,
        headless: Default::default(),
        error: None,
        last_redraw: Instant::now() - Duration::from_secs(1),
    };
    event_loop.run_app(&mut resident)?;
    if let Some(error) = resident.error {
        anyhow::bail!(error);
    }
    Ok(())
}
