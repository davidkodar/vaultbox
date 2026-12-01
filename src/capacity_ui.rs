//! Quota visualization with explicit missing, unclassified and stale states.
use eframe::egui::{self, Color32, Rect, Sense, Stroke};
use vaultbox::capacity::{CapacityBytes, SpacePressure, format_bytes};

fn percentage(value: u64, total: u64) -> String {
    if value == 0 {
        return "0%".into();
    }
    if value == total {
        return "100%".into();
    }
    if u128::from(value) * 1000 < u128::from(total) {
        return "<0.1%".into();
    }
    if u128::from(value) * 1000 > u128::from(total) * 999 {
        return ">99.9%".into();
    }
    format!("{:.1}%", value as f64 / total as f64 * 100.)
}
fn hatch(ui: &egui::Ui, rect: Rect, color: Color32) {
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let mut x = rect.left() - rect.height();
    while x < rect.right() {
        painter.line_segment(
            [
                egui::pos2(x, rect.bottom()),
                egui::pos2(x + rect.height(), rect.top()),
            ],
            Stroke::new(1.0_f32, color),
        );
        x += 8.;
    }
}
pub fn show(ui: &mut egui::Ui, capacity: &CapacityBytes, binary: bool, stale: bool) {
    let breakdown = match capacity.breakdown() {
        Ok(value) => value,
        Err(reason) => {
            ui.small(reason);
            return;
        }
    };
    let used_color = if stale {
        ui.visuals().widgets.noninteractive.fg_stroke.color
    } else {
        match capacity.pressure() {
            SpacePressure::Full | SpacePressure::Critical => ui.visuals().error_fg_color,
            SpacePressure::Low => ui.visuals().warn_fg_color,
            _ => ui.visuals().selection.bg_fill,
        }
    };
    let available_color = ui.visuals().widgets.inactive.bg_fill;
    let unknown_color = ui.visuals().faint_bg_color;
    let border = ui.visuals().widgets.noninteractive.fg_stroke.color;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 18.), Sense::hover());
    ui.painter().rect_filled(rect, 3., available_color);
    let segments = [
        (breakdown.used.unwrap_or(0), used_color, false),
        (breakdown.unclassified, unknown_color, true),
        (breakdown.available.unwrap_or(0), available_color, false),
    ];
    let mut offset = 0u64;
    for (bytes, color, unknown) in segments {
        if bytes == 0 {
            continue;
        }
        let left = rect.left() + rect.width() * (offset as f64 / breakdown.total as f64) as f32;
        offset += bytes;
        let right = rect.left() + rect.width() * (offset as f64 / breakdown.total as f64) as f32;
        let segment = Rect::from_min_max(
            egui::pos2(left, rect.top()),
            egui::pos2(right, rect.bottom()),
        );
        ui.painter().rect_filled(segment, 0., color);
        if unknown {
            hatch(ui, segment, border);
        }
    }
    ui.painter()
        .rect_stroke(rect, 3., Stroke::new(1.0_f32, border));
    response.on_hover_text(format!(
        "{}\nUsed: {}\nAvailable: {}\nNot classified: {} bytes\nTotal: {} bytes",
        if stale {
            "Last known figures — not current"
        } else {
            "Reported storage quota"
        },
        breakdown
            .used
            .map(|v| format!("{v} bytes"))
            .unwrap_or_else(|| "Not reported".into()),
        breakdown
            .available
            .map(|v| format!("{v} bytes"))
            .unwrap_or_else(|| "Not reported".into()),
        breakdown.unclassified,
        breakdown.total
    ));
    ui.add_space(5.);
    ui.horizontal_wrapped(|ui| {
        for (label, bytes, color, unknown) in [
            ("Used", breakdown.used, used_color, false),
            ("Available", breakdown.available, available_color, false),
            (
                "Not classified",
                Some(breakdown.unclassified),
                unknown_color,
                true,
            ),
        ] {
            if unknown && breakdown.unclassified == 0 {
                continue;
            }
            ui.horizontal(|ui| {
                let (swatch, _) = ui.allocate_exact_size(egui::vec2(12., 12.), Sense::hover());
                ui.painter().rect_filled(swatch, 2., color);
                if unknown {
                    hatch(ui, swatch, border);
                }
                ui.painter()
                    .rect_stroke(swatch, 2., Stroke::new(1.0_f32, border));
                ui.label(match bytes {
                    Some(bytes) if unknown => format!(
                        "{label} · {} ({})",
                        format_bytes(Some(bytes), binary),
                        percentage(bytes, breakdown.total)
                    ),
                    Some(bytes) => format!("{label} · {}", percentage(bytes, breakdown.total)),
                    None => format!("{label} · Not reported"),
                });
            });
        }
    });
    if breakdown.unclassified > 0 {
        ui.small("The striped remainder is total minus the reported counters. It may include reserved space or missing usage information; it is not assumed to be available.");
    }
    if stale {
        ui.small("Last known distribution — refresh to check current space.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tiny_segments_do_not_round_to_empty_or_full() {
        assert_eq!(percentage(0, 100), "0%");
        assert_eq!(percentage(100, 100), "100%");
        assert_eq!(percentage(1, u64::MAX), "<0.1%");
        assert_eq!(percentage(u64::MAX - 1, u64::MAX), ">99.9%");
        assert_eq!(percentage(25, 100), "25.0%");
    }
}
