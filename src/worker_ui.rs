//! A display-only client plus explicit worker lifecycle controls. It never opens
//! the job journal as an owner and never executes storage commands locally.
use crate::worker_protocol::{self as wire, Command, Snapshot};
use anyhow::Result;
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

struct Client {
    tx: mpsc::SyncSender<(Command, String)>,
    rx: mpsc::Receiver<(Result<Snapshot, String>, bool)>,
    stop: Arc<AtomicBool>,
}
impl Client {
    fn new(config: PathBuf, ctx: egui::Context) -> Self {
        let (tx, commands) = mpsc::sync_channel::<(Command, String)>(4);
        let (updates, rx) = mpsc::sync_channel(2);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        std::thread::spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                let (result, acknowledged) = match commands.recv_timeout(Duration::from_millis(500))
                {
                    Ok((command, instance)) => {
                        (wire::request(&config, command, Some(&instance)), true)
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        (wire::request(&config, Command::Status, None), false)
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let result = result.map_err(|e| format!("{e:#}"));
                // No retry of mutation commands. If the reply is lost, the next
                // status refresh reconciles what happened before another click.
                let mut packet = (result, acknowledged);
                loop {
                    if stopping.load(Ordering::Relaxed) {
                        return;
                    }
                    match updates.try_send(packet) {
                        Ok(()) => break,
                        Err(mpsc::TrySendError::Full(returned)) => {
                            packet = returned;
                            ctx.request_repaint();
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(mpsc::TrySendError::Disconnected(_)) => return,
                    }
                }
                ctx.request_repaint();
            }
        });
        Self { tx, rx, stop }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
struct Window {
    client: Client,
    snapshot: Snapshot,
    theme: crate::theme::Theme,
    settings: vaultbox::catalog::Settings,
    last_update: Instant,
    error: Option<String>,
    confirm: Option<Command>,
    pending: bool,
    closing: bool,
    close_confirmed: bool,
}
impl Window {
    fn send(&mut self, command: Command) {
        match self
            .client
            .tx
            .try_send((command, self.snapshot.instance.clone()))
        {
            Ok(()) => self.pending = true,
            Err(_) => {
                self.error = Some(
                    "Worker controls are busy. Wait for status to refresh before retrying.".into(),
                )
            }
        }
    }
    fn draw(&mut self, ctx: &egui::Context) {
        if ctx.input(|input| input.viewport().close_requested()) && !self.close_confirmed {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.closing = true;
        }
        self.theme
            .apply(ctx, self.settings.appearance, self.settings.text_scale, 1.0);
        while let Ok((result, acknowledged)) = self.client.rx.try_recv() {
            if acknowledged {
                self.pending = false;
            }
            match result {
                Ok(snapshot) => {
                    self.snapshot = snapshot;
                    self.last_update = Instant::now();
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
        }
        let fresh = self.last_update.elapsed() < Duration::from_secs(3) && self.error.is_none();
        egui::TopBottomPanel::bottom("worker-footer").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(if fresh {
                    "Connected to background backups"
                } else {
                    "Connection unavailable — last known status shown"
                });
                if ui.button("Close window").clicked() {
                    self.closing = true;
                }
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(12.);
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(28., 28.), egui::Sense::hover());
                crate::design::icon(ui, rect, crate::design::Icon::Backup, ui.visuals().text_color());
                ui.heading("Background backups");
            });
            ui.label("You can close this window. Backups will keep running.");
            ui.add_space(12.);
            if let Some(error) = &self.error { ui.colored_label(ui.visuals().warn_fg_color, error); }
            if let Some(error) = &self.snapshot.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            if self.snapshot.stopping { ui.strong("Finishing the current backup, then stopping background backups. Queued runs will be cancelled."); }
            ui.horizontal_wrapped(|ui| {
                let enabled = fresh && !self.pending && !self.snapshot.stopping;
                if ui.add_enabled(enabled, egui::Button::new(if self.snapshot.paused {"Resume schedules"} else {"Pause schedules"})).clicked() { self.send(Command::Pause(!self.snapshot.paused)); }
                if ui.add_enabled(enabled, egui::Button::new("Finish backup and stop…")).clicked() { self.confirm = Some(Command::Stop { cancel_running: false }); }
                if ui.add_enabled(enabled, egui::Button::new("Cancel backups and stop…")).clicked() { self.confirm = Some(Command::Stop { cancel_running: true }); }
            });
            ui.small("To browse files or change settings, stop background backups, close this window, and reopen Vaultbox.");
            ui.separator();
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Backup plans");
                if self.snapshot.plans.is_empty() { ui.label("No saved backup plans. Stop background mode and reopen Vaultbox to create one."); }
                for plan in &self.snapshot.plans {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(ui.available_width().max(0.));
                        ui.strong(format!("{} · {}", plan.name, plan.provider));
                        ui.label(&plan.state);
                        ui.label(&plan.detail);
                    });
                    ui.add_space(6.);
                }
                ui.add_space(12.); ui.heading("Recent jobs");
                for job in &self.snapshot.jobs {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(ui.available_width().max(0.));
                        ui.horizontal_wrapped(|ui| { ui.strong(&job.provider); ui.label(job.state.label()); });
                        if let Some(progress) = &job.progress {
                            if let Some(phase) = &progress.phase { ui.label(phase); }
                            if let Some(total) = progress.total.filter(|total| *total > 0) {
                                ui.add(egui::ProgressBar::new((progress.bytes as f64 / total as f64).clamp(0., 1.) as f32).show_percentage());
                            } else if job.state == crate::jobs::State::Running { ui.spinner(); }
                            ui.label(format!("{} processed", vaultbox::capacity::format_bytes(Some(progress.bytes), self.settings.binary_units)));
                            if let Some(files) = progress.files {
                                ui.label(match progress.total_files { Some(total) => format!("{files} of {total} files processed"), None => format!("{files} files processed") });
                            }
                            if let Some(file) = progress.current_files.first() { ui.add(egui::Label::new(file).truncate()).on_hover_text(file); }
                        }
                        if !job.detail.is_empty() { ui.collapsing("Details", |ui| { ui.label(&job.detail); }); }
                    });
                    ui.add_space(6.);
                }
                ui.small("Shows up to 100 plans and 100 recent jobs. Full retained Activity is available in the main app after the worker stops.");
            });
        });
        if let Some(command) = self.confirm.clone() {
            let mut dismiss = false;
            crate::dialog::window(ctx, "Stop background backups?").default_width(470.).show(ctx, |ui| {
                let cancel = matches!(command, Command::Stop { cancel_running: true });
                ui.label(if cancel { "The running backup will be cancelled safely and its result recorded before background backups stop." } else { "The current backup will finish before background backups stop." });
                ui.label("Queued backups will be cancelled. Automatic backups will not run again until you start Vaultbox or background mode again. Closing this window alone keeps backups running.");
                ui.horizontal(|ui| {
                    if ui.add_enabled(fresh && !self.pending, egui::Button::new(if cancel {"Cancel backups and stop"} else {"Finish backup and stop"})).clicked() { self.send(command); dismiss = true; }
                    if ui.button("Keep running").clicked() { dismiss = true; }
                });
            });
            if dismiss {
                self.confirm = None;
            }
        }
        if self.closing {
            crate::dialog::window(ctx, "Close Vaultbox?").default_width(470.).show(ctx, |ui| {
                ui.label("Your backups can continue with this window closed. Choose whether to keep them running or finish the current backup and stop background mode.");
                if ui.button("Keep backups running and close").clicked() {
                    self.close_confirmed = true; self.closing = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if ui.add_enabled(fresh && !self.pending && !self.snapshot.stopping, egui::Button::new("Finish backup and stop…")).clicked() {
                    self.closing = false; self.confirm = Some(Command::Stop { cancel_running: false });
                }
                if ui.button("Keep window open").clicked() { self.closing = false; }
            });
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}
impl eframe::App for Window {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}
pub fn launch(snapshot: Snapshot, settings: vaultbox::catalog::Settings) -> Result<()> {
    eframe::run_native(
        "Vaultbox — Background backups",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1000., 760.])
                .with_min_inner_size([640., 480.])
                .with_app_id("vaultbox"),
            ..Default::default()
        },
        Box::new(move |cc| {
            Ok(Box::new(Window {
                client: Client::new(snapshot.config.clone(), cc.egui_ctx.clone()),
                snapshot,
                theme: crate::theme::Theme::new(),
                settings,
                last_update: Instant::now(),
                error: None,
                confirm: None,
                pending: false,
                closing: false,
                close_confirmed: false,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Cannot open worker monitor: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(app: &mut Window, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000., 760.),
                )),
                events,
                ..Default::default()
            },
            |ctx| app.draw(ctx),
        )
    }
    fn click(app: &mut Window, ctx: &egui::Context, label: &str) {
        for _ in 0..3 {
            frame(app, ctx, vec![]);
        }
        let output = frame(app, ctx, vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing {label}"));
        frame(
            app,
            ctx,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        frame(
            app,
            ctx,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
    }
    #[test]
    fn monitor_controls_wait_for_ack_and_closing_never_sends_worker_stop() {
        let (tx, commands) = mpsc::sync_channel(4);
        let (updates, rx) = mpsc::sync_channel(2);
        let stop = Arc::new(AtomicBool::new(false));
        let snapshot = Snapshot {
            version: wire::VERSION,
            instance: "fixture-instance".into(),
            config: "/fixture/config".into(),
            paused: false,
            stopping: false,
            plans: vec![],
            jobs: vec![],
            error: None,
        };
        let mut app = Window {
            client: Client {
                tx,
                rx,
                stop: stop.clone(),
            },
            snapshot,
            theme: crate::theme::Theme::new(),
            settings: vaultbox::catalog::Settings {
                appearance: vaultbox::catalog::Appearance::Dark,
                ..Default::default()
            },
            last_update: Instant::now(),
            error: None,
            confirm: None,
            pending: false,
            closing: false,
            close_confirmed: false,
        };
        let ctx = egui::Context::default();
        click(&mut app, &ctx, "Pause schedules");
        let (command, instance) = commands.try_recv().unwrap();
        assert!(matches!(command, Command::Pause(true)));
        assert_eq!(instance, "fixture-instance");
        assert!(app.pending);
        updates.send((Ok(app.snapshot.clone()), false)).unwrap();
        frame(&mut app, &ctx, vec![]);
        assert!(app.pending);
        let mut paused = app.snapshot.clone();
        paused.paused = true;
        updates.send((Ok(paused), true)).unwrap();
        frame(&mut app, &ctx, vec![]);
        assert!(!app.pending);
        assert!(app.snapshot.paused);
        click(&mut app, &ctx, "Cancel backups and stop…");
        assert!(app.confirm.is_some());
        assert!(commands.try_recv().is_err());
        click(&mut app, &ctx, "Keep running");
        assert!(app.confirm.is_none());
        assert!(commands.try_recv().is_err());
        drop(app);
        assert!(stop.load(Ordering::Relaxed));
        assert!(commands.try_recv().is_err());
    }
}
