//! Keep the Wayland event loop alive even when no Vaultbox window exists.
use anyhow::{Context, Result};
use glutin::{
    config::ConfigTemplateBuilder,
    context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentContext},
    display::{GetGlDisplay, GlDisplay},
    prelude::*,
    surface::{Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface},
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
mod file_drop;

struct View {
    file_drop: Option<file_drop::FileDrop>,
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
            attributes,
            if vaultbox::sandbox::flatpak() {
                "io.github.davidkodar.Vaultbox"
            } else {
                "vaultbox"
            },
            "Vaultbox",
        );
        let attributes = winit::platform::x11::WindowAttributesExtX11::with_name(
            attributes,
            if vaultbox::sandbox::flatpak() {
                "io.github.davidkodar.Vaultbox"
            } else {
                "vaultbox"
            },
            "Vaultbox",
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
        // A hidden Wayland surface may never be presented. Waiting for its
        // presentation here blocks the same thread that must answer xdg pings.
        // Winit frame callbacks pace redraws instead (see `present`).
        if matches!(raw, raw_window_handle::RawWindowHandle::Wayland(_)) {
            surface
                .set_swap_interval(&context, SwapInterval::DontWait)
                .context("Cannot enable nonblocking Wayland presentation")?;
        }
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
        let file_drop = file_drop::FileDrop::new(&window)?;
        Ok(Self {
            file_drop,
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
        self.present()?;
        Ok(())
    }
    fn present(&self) -> Result<()> {
        // Request compositor frame callbacks before committing the buffer. This
        // throttles hidden-window redraws without suspending background polling.
        self.window.pre_present_notify();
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
        let mut dragging = false;
        if let Some(view) = &mut self.view
            && let Some(receiver) = &mut view.file_drop
        {
            let scale = view.window.scale_factor() as f32 / view.egui.egui_ctx.pixels_per_point();
            match receiver.poll(view.egui.egui_winit.egui_input_mut(), scale) {
                Ok(true) => view.window.request_redraw(),
                Ok(false) => {}
                Err(error) => {
                    self.app.file_drop_failed(&format!("{error:#}"));
                    view.window.request_redraw();
                }
            }
            dragging = receiver.active();
        }
        let interval = Duration::from_millis(if dragging {
            16
        } else if self.app.active_work() {
            80
        } else {
            500
        });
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

#[cfg(test)]
mod tests {
    use super::*;

    // Run explicitly inside a Hyprland Wayland session. Only this test process's
    // window is moved; no real Vaultbox configuration or jobs are opened.
    #[test]
    #[ignore = "requires a live Hyprland Wayland session"]
    fn hidden_workspace_keeps_event_loop_responsive() {
        use winit::platform::wayland::EventLoopBuilderExtWayland;
        struct Probe {
            view: Option<View>,
            started: Instant,
            hidden: bool,
            polls: usize,
        }
        impl ApplicationHandler for Probe {
            fn resumed(&mut self, el: &ActiveEventLoop) {
                self.view = Some(View::new(el).unwrap());
            }
            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
                if matches!(event, WindowEvent::RedrawRequested) {
                    let view = self.view.as_mut().unwrap();
                    view.egui.run(&view.window, |_| {});
                    view.egui.paint(&view.window);
                    view.present().unwrap();
                }
            }
            fn about_to_wait(&mut self, el: &ActiveEventLoop) {
                if !self.hidden && self.started.elapsed() > Duration::from_millis(500) {
                    let pid = std::process::id();
                    let help = std::process::Command::new("hyprctl")
                        .arg("--help")
                        .output()
                        .unwrap();
                    let lua = String::from_utf8_lossy(&help.stdout).contains("eval <code>");
                    let mut command = std::process::Command::new("hyprctl");
                    if lua {
                        command.args(["eval", &format!(
                            "hl.dispatch(hl.dsp.window.move({{workspace = 'special:vaultbox-render-test', follow = false, window = 'pid:{pid}'}}))"
                        )]);
                    } else {
                        command.args([
                            "dispatch",
                            "movetoworkspacesilent",
                            &format!("special:vaultbox-render-test,pid:{pid}"),
                        ]);
                    }
                    assert!(command.status().unwrap().success());
                    let clients = std::process::Command::new("hyprctl")
                        .args(["clients", "-j"])
                        .output()
                        .unwrap();
                    let clients: serde_json::Value =
                        serde_json::from_slice(&clients.stdout).unwrap();
                    assert!(
                        clients.as_array().unwrap().iter().any(|client| {
                            client["pid"].as_u64() == Some(u64::from(pid))
                                && client["workspace"]["name"].as_str()
                                    == Some("special:vaultbox-render-test")
                        }),
                        "test window did not move to the hidden workspace"
                    );
                    self.hidden = true;
                }
                if self.hidden {
                    self.polls += 1;
                }
                if self.started.elapsed() > Duration::from_secs(4) {
                    assert!(self.polls > 20, "event loop stalled on hidden workspace");
                    el.exit();
                }
                self.view.as_ref().unwrap().window.request_redraw();
                el.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + Duration::from_millis(40),
                ));
            }
        }
        let el = EventLoop::builder()
            .with_wayland()
            .with_any_thread(true)
            .build()
            .unwrap();
        let mut probe = Probe {
            view: None,
            started: Instant::now(),
            hidden: false,
            polls: 0,
        };
        el.run_app(&mut probe).unwrap();
    }
}
