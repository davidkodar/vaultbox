//! Shared visual language for navigation and everyday actions.
use eframe::egui::{self, Color32, Pos2, Response, Sense, Stroke, Vec2};

/// Keep footer actions clear of long job/provider names at every window width.
pub fn status_header(
    ui: &mut egui::Ui,
    text: &str,
    busy: bool,
    actions: impl FnOnce(&mut egui::Ui),
) -> Response {
    let label = |ui: &mut egui::Ui, wrap: bool| {
        ui.horizontal(|ui| {
            if busy {
                ui.spinner();
            }
            let label = egui::Label::new(text);
            ui.add(if wrap { label.wrap() } else { label.truncate() })
                .on_hover_text(text)
        })
        .inner
    };
    if ui.available_width() < 680. {
        let response = label(ui, true);
        ui.horizontal_wrapped(actions);
        response
    } else {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                actions(ui);
                let width = ui.available_width();
                ui.allocate_ui_with_layout(
                    egui::vec2(width, ui.spacing().interact_size.y),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| label(ui, false),
                )
                .inner
            })
            .inner
        })
        .inner
    }
}

#[derive(Clone, Copy)]
pub enum Icon {
    Storage,
    Overview,
    Folder,
    Backup,
    Shield,
    Activity,
    Settings,
    Quit,
    Add,
    File,
    Provider(crate::provider_logo::Brand),
}

pub fn icon(ui: &egui::Ui, rect: egui::Rect, icon: Icon, color: Color32) {
    let p = ui.painter();
    let point = |x, y| {
        Pos2::new(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        )
    };
    let stroke = Stroke::new(1.5_f32, color);
    let line = |a: (f32, f32), b: (f32, f32)| {
        p.line_segment([point(a.0, a.1), point(b.0, b.1)], stroke);
    };
    let box_at = |x, y, w, h| {
        p.rect_stroke(
            egui::Rect::from_min_max(point(x, y), point(x + w, y + h)),
            2.,
            stroke,
        );
    };
    match icon {
        Icon::Provider(brand) => brand.paint(ui, rect),
        Icon::Storage => {
            box_at(0.12, 0.15, 0.76, 0.3);
            box_at(0.12, 0.55, 0.76, 0.3);
            p.circle_filled(point(0.72, 0.3), 1., color);
            p.circle_filled(point(0.72, 0.7), 1., color);
        }
        Icon::Overview => {
            for (x, y) in [(0.12, 0.12), (0.58, 0.12), (0.12, 0.58), (0.58, 0.58)] {
                box_at(x, y, 0.3, 0.3);
            }
        }
        Icon::Folder => {
            p.add(egui::Shape::closed_line(
                vec![
                    point(0.08, 0.25),
                    point(0.4, 0.25),
                    point(0.5, 0.38),
                    point(0.92, 0.38),
                    point(0.92, 0.82),
                    point(0.08, 0.82),
                ],
                stroke,
            ));
        }
        Icon::Backup => {
            p.circle_stroke(point(0.5, 0.5), rect.width() * 0.36, stroke);
            line((0.5, 0.25), (0.5, 0.5));
            line((0.5, 0.5), (0.7, 0.62));
        }
        Icon::Shield => {
            p.add(egui::Shape::closed_line(
                vec![
                    point(0.5, 0.08),
                    point(0.85, 0.22),
                    point(0.8, 0.65),
                    point(0.5, 0.92),
                    point(0.2, 0.65),
                    point(0.15, 0.22),
                ],
                stroke,
            ));
            line((0.32, 0.48), (0.46, 0.62));
            line((0.46, 0.62), (0.7, 0.35));
        }
        Icon::Activity => {
            line((0.06, 0.55), (0.28, 0.55));
            line((0.28, 0.55), (0.42, 0.18));
            line((0.42, 0.18), (0.6, 0.85));
            line((0.6, 0.85), (0.73, 0.45));
            line((0.73, 0.45), (0.94, 0.45));
        }
        Icon::Settings => {
            for (y, x) in [(0.25, 0.35), (0.5, 0.65), (0.75, 0.4)] {
                line((0.1, y), (0.9, y));
                p.circle_filled(point(x, y), 3., ui.visuals().panel_fill);
                p.circle_stroke(point(x, y), 3., stroke);
            }
        }
        Icon::Quit => {
            p.circle_stroke(point(0.5, 0.55), rect.width() * 0.33, stroke);
            line((0.5, 0.08), (0.5, 0.5));
        }
        Icon::Add => {
            line((0.5, 0.18), (0.5, 0.82));
            line((0.18, 0.5), (0.82, 0.5));
        }
        Icon::File => {
            box_at(0.22, 0.1, 0.56, 0.8);
            line((0.35, 0.45), (0.65, 0.45));
            line((0.35, 0.62), (0.65, 0.62));
        }
    }
}

pub fn nav(ui: &mut egui::Ui, label: &str, glyph: Icon, selected: bool) -> Response {
    nav_status(ui, label, glyph, selected, None)
}

pub fn nav_status(
    ui: &mut egui::Ui,
    label: &str,
    glyph: Icon,
    selected: bool,
    status: Option<&str>,
) -> Response {
    let accessible = status
        .map(|status| format!("{label}: {status}"))
        .unwrap_or_else(|| label.to_owned());
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 42.), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &accessible)
    });
    let active = selected || response.hovered();
    let fill = if selected {
        ui.visuals().selection.bg_fill.gamma_multiply(0.22)
    } else {
        ui.visuals().widgets.hovered.weak_bg_fill
    };
    if active {
        ui.painter().rect_filled(rect, 7., fill);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(1.),
            7.,
            Stroke::new(2_f32, ui.visuals().text_color()),
        );
        if response.gained_focus() {
            response.scroll_to_me(Some(egui::Align::Center));
        }
    }
    let color = if ui.is_enabled() {
        ui.visuals().text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    icon(
        ui,
        egui::Rect::from_min_size(rect.min + egui::vec2(12., 11.), egui::vec2(20., 20.)),
        glyph,
        color,
    );
    let font = egui::FontId::proportional(14.);
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(),
        font,
        color,
        (rect.width() - if status.is_some() { 70. } else { 54. }).max(1.),
    );
    job.wrap.max_rows = 1;
    let galley = ui.fonts(|f| f.layout_job(job));
    ui.painter().galley(
        rect.min + egui::vec2(44., (rect.height() - galley.size().y) / 2.),
        galley,
        color,
    );
    if let Some(status) = status {
        let (color, _) = crate::activity_ui::status_style(ui, status);
        ui.painter()
            .circle_filled(egui::pos2(rect.right() - 12., rect.center().y), 4., color);
    }
    response
        .on_disabled_hover_text(&accessible)
        .on_hover_text(accessible)
}

/// Search shortcuts stay local to an enabled page and never clear a hidden field.
/// egui clears focus on Escape at frame start, so include the previous focus owner.
pub fn search_shortcuts(ui: &mut egui::Ui, id: egui::Id, text: &mut String) -> bool {
    if !ui.is_enabled() {
        return false;
    }
    let focus = ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::F));
    if ui.memory(|m| m.has_focus(id) || m.had_focus_last_frame(id))
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        text.clear();
        return true;
    }
    focus
}

pub fn primary(ui: &mut egui::Ui, label: &str) -> Response {
    let fill = ui.visuals().selection.bg_fill;
    ui.add(
        egui::Button::new(egui::RichText::new(label).color(crate::theme::contrast(fill)))
            .fill(fill),
    )
}

/// Shorten tool timestamps for tables, preserving the reported timezone.
/// The original value remains available in tooltips; unknown formats pass through.
pub fn timestamp(value: &str) -> String {
    if value.get(10..11) != Some("T") || !value.is_ascii() || value.len() < 20 {
        return value.to_owned();
    }
    let tail = &value[19..];
    let zone = tail.find(['Z', '+', '-']).map(|i| &tail[i..]);
    let zone = match zone {
        Some("Z") => "UTC".to_owned(),
        Some(offset) if offset.len() == 6 && offset.as_bytes()[3] == b':' => format!("UTC{offset}"),
        _ => return value.to_owned(),
    };
    format!("{} {} {zone}", &value[..10], &value[11..16])
}

/// Readable, copyable filesystem paths without a fixed dark-theme background.
pub fn path_field(ui: &mut egui::Ui, label: &str, path: &std::path::Path) {
    ui.push_id(label, |ui| {
        ui.small(label);
        egui::Frame::group(ui.style())
            .fill(ui.visuals().extreme_bg_color)
            .inner_margin(8.)
            .rounding(5.)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button("Copy path")
                        .on_hover_text(format!("Copy {label}"))
                        .clicked()
                    {
                        ui.output_mut(|o| o.copied_text = path.display().to_string());
                    }
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(path.display().to_string()).monospace(),
                        )
                        .wrap(),
                    );
                });
            });
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn status_header_keeps_long_names_clear_of_actions() {
        use eframe::egui;
        for width in [320., 550., 720., 900.] {
            let ctx = egui::Context::default();
            for _ in 0..3 {
                let _ = ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let bounds = ui.available_rect_before_wrap();
                        let mut buttons = Vec::new();
                        let text = super::status_header(ui,
                            "Back up folders · A storage provider with a long descriptive account name · 12 queued",
                            true,
                            |ui| {
                                buttons.push(ui.small_button("Hide details").rect);
                                buttons.push(ui.small_button("View activity").rect);
                                buttons.push(ui.small_button("Cancel operation").rect);
                                buttons.push(ui.small_button("Unlock cloud credentials").rect);
                                buttons.push(ui.small_button("Resume schedules").rect);
                            });
                        for rect in buttons {
                            assert!(!text.rect.intersects(rect), "Text overlaps an action at width {width}");
                            assert!(rect.left() >= bounds.left() && rect.right() <= bounds.right() + 1., "Action is clipped at width {width}");
                        }
                    });
                });
            }
        }
    }

    #[test]
    fn table_dates_keep_timezone_and_unknown_formats() {
        assert_eq!(
            super::timestamp("2026-11-23T22:47:50.193426618+01:00"),
            "2026-11-23 22:47 UTC+01:00"
        );
        assert_eq!(
            super::timestamp("2026-11-23T21:47:50Z"),
            "2026-11-23 21:47 UTC"
        );
        assert_eq!(super::timestamp("unknown"), "unknown");
        assert_eq!(
            super::timestamp("2026-11-23T21:47:50"),
            "2026-11-23T21:47:50"
        );
    }
}
