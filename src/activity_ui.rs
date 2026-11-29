//! Consistent, responsive presentation for jobs and the action journal.
use eframe::egui::{self, Color32, RichText};

pub struct Row<'a> {
    pub operation: &'a str,
    pub provider: &'a str,
    pub status: &'a str,
    pub source: &'a str,
    pub time: u64,
    pub seconds: Option<f64>,
}

pub fn status_style(ui: &egui::Ui, status: &str) -> (Color32, &'static str) {
    let dark = ui.visuals().dark_mode;
    let (color, explanation) = match status {
        "Failed" => (
            ui.visuals().error_fg_color,
            "Failed: review the details before retrying.",
        ),
        "Needs attention" => (
            ui.visuals().warn_fg_color,
            "Review the latest failed operation or unresolved interruption in Activity.",
        ),
        "Interrupted" => (
            ui.visuals().warn_fg_color,
            "Interrupted: completion is unknown; inspect the result.",
        ),
        "Succeeded" => (
            if dark {
                Color32::from_rgb(124, 198, 151)
            } else {
                Color32::from_rgb(30, 112, 63)
            },
            "Completed successfully.",
        ),
        "Running" => (
            if dark {
                Color32::from_rgb(135, 190, 240)
            } else {
                Color32::from_rgb(30, 100, 165)
            },
            "Operation in progress.",
        ),
        "Waiting" | "Waiting for password" | "Waiting for network" | "Drive disconnected" => (
            ui.visuals().warn_fg_color,
            "Waiting for a prerequisite; the operation has not started.",
        ),
        "Queued" => (
            ui.visuals().text_color(),
            "Queued for execution. Waiting jobs show their unmet prerequisite separately.",
        ),
        "Cancelled" => (
            ui.visuals().text_color(),
            "Cancelled: deliberately stopped; partial transfers may need review.",
        ),
        _ => (
            ui.visuals().text_color(),
            "Waiting or informational status.",
        ),
    };
    (
        crate::theme::readable_status(
            color,
            &[ui.visuals().window_fill, ui.visuals().extreme_bg_color],
        ),
        explanation,
    )
}

pub fn badge(ui: &mut egui::Ui, status: &str) {
    let (color, explanation) = status_style(ui, status);
    egui::Frame::none()
        .fill(color.gamma_multiply(0.10))
        .rounding(5.)
        .inner_margin(egui::Margin::symmetric(8., 4.))
        .show(ui, |ui| {
            ui.label(RichText::new(status).size(13.).color(color))
                .on_hover_text(explanation);
        });
}

fn widths(width: f32) -> [f32; 6] {
    let flexible = (width - 472.).max(240.);
    let storage = (flexible * 0.42).clamp(170., 420.);
    [
        (flexible - storage).max(100.),
        storage,
        108.,
        72.,
        178.,
        64.,
    ]
}
fn cell(ui: &mut egui::Ui, width: f32, body: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 32.),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_width(width);
            body(ui);
        },
    );
}
fn duration(seconds: Option<f64>) -> String {
    match seconds.filter(|s| s.is_finite() && *s >= 0.) {
        None => "—".into(),
        Some(s) if s < 60. => format!("{s:.0}s"),
        Some(s) if s < 3600. => format!("{}m {}s", s as u64 / 60, s as u64 % 60),
        Some(s) => format!("{}h {}m", s as u64 / 3600, s as u64 / 60 % 60),
    }
}

pub fn empty_state(ui: &mut egui::Ui, title: &str, description: &str) {
    egui::Frame::group(ui.style())
        .inner_margin(24.)
        .rounding(8.)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong(title);
            ui.add_space(6.);
            ui.label(description);
        });
}

pub fn table_header(ui: &mut egui::Ui) {
    if ui.available_width() < 850. {
        return;
    }
    egui::Frame::none()
        .inner_margin(egui::Margin::symmetric(12., 0.))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(ui.spacing().indent);
                let widths = widths(ui.available_width());
                for (label, width) in [
                    "Operation",
                    "Storage",
                    "Status",
                    "Source",
                    "Time (local)",
                    "Duration",
                ]
                .into_iter()
                .zip(widths)
                {
                    cell(ui, width, |ui| {
                        ui.label(RichText::new(label).small().weak());
                    });
                }
            });
        });
}

pub fn row(
    ui: &mut egui::Ui,
    id: egui::Id,
    row: Row<'_>,
    live: impl FnOnce(&mut egui::Ui, bool),
    details: impl FnOnce(&mut egui::Ui),
) {
    let wide = ui.available_width() >= 850.;
    egui::Frame::none()
        .fill(ui.visuals().window_fill)
        .inner_margin(12.)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut toggle = false;
            let mut header = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                false,
            )
            .show_header(ui, |ui| {
                if wide {
                    let widths = widths(ui.available_width());
                    cell(ui, widths[0], |ui| {
                        toggle = ui
                            .add(
                                egui::Label::new(RichText::new(row.operation).strong())
                                    .truncate()
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text("Show operation details")
                            .clicked();
                    });
                    cell(ui, widths[1], |ui| {
                        ui.add(egui::Label::new(row.provider).truncate())
                            .on_hover_text(row.provider);
                    });
                    cell(ui, widths[2], |ui| badge(ui, row.status));
                    cell(ui, widths[3], |ui| {
                        ui.small(row.source);
                    });
                    cell(ui, widths[4], |ui| {
                        ui.small(crate::history::local_timestamp(row.time));
                    });
                    cell(ui, widths[5], |ui| {
                        ui.small(duration(row.seconds));
                    });
                } else {
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            toggle = ui
                                .add(
                                    egui::Label::new(RichText::new(row.operation).strong())
                                        .sense(egui::Sense::click()),
                                )
                                .on_hover_text("Show operation details")
                                .clicked();
                            badge(ui, row.status);
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.add(egui::Label::new(row.provider).truncate())
                                .on_hover_text(row.provider);
                            ui.small(row.source);
                            ui.small(crate::history::local_timestamp(row.time));
                            ui.small(duration(row.seconds));
                        });
                    });
                }
            });
            if toggle {
                header.toggle();
            }
            let expanded = header.is_open();
            header.body(|ui| {
                ui.add_space(8.);
                details(ui);
                ui.add_space(4.);
            });
            live(ui, expanded);
        });
    ui.add_space(2.);
}
