//! Centered, bounded dialogs that fit short content and scroll long content.
use eframe::egui;

pub struct Dialog {
    window: egui::Window<'static>,
    height: f32,
}

pub fn window(ctx: &egui::Context, title: impl Into<egui::WidgetText>) -> Dialog {
    let bounds = ctx.screen_rect().shrink(16.);
    let height = (bounds.height() - 48.).max(80.);
    Dialog {
        window: egui::Window::new(title)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .constrain_to(bounds)
            .default_width(520.)
            .default_height(height)
            .min_width(120.)
            .max_size(egui::vec2((bounds.width() - 24.).max(120.), height))
            .resizable(false)
            .movable(false)
            .collapsible(false),
        height,
    }
}

impl Dialog {
    pub fn id(mut self, id: egui::Id) -> Self {
        self.window = self.window.id(id);
        self
    }
    pub fn default_width(mut self, width: f32) -> Self {
        self.window = self.window.default_width(width);
        self
    }
    pub fn max_width(mut self, width: f32) -> Self {
        self.window = self.window.max_width(width);
        self
    }
    pub fn max_height(mut self, height: f32) -> Self {
        self.height = self.height.min(height);
        self
    }
    pub fn resizable(mut self, resizable: bool) -> Self {
        self.window = self.window.resizable(resizable);
        self
    }
    pub fn show<R>(
        self,
        ctx: &egui::Context,
        contents: impl FnOnce(&mut egui::Ui) -> R,
    ) -> Option<egui::InnerResponse<Option<R>>> {
        self.window.show(ctx, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            egui::ScrollArea::vertical()
                .id_salt("dialog-content")
                .max_height(self.height)
                .auto_shrink([false, true])
                .show(ui, contents)
                .inner
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialogs_fit_content_stay_centered_and_bound_long_content() {
        for size in [egui::vec2(780., 600.), egui::vec2(1440., 1000.)] {
            for lines in [1, 100] {
                let ctx = egui::Context::default();
                let mut rect = egui::Rect::NOTHING;
                for _ in 0..5 {
                    let _ = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                            ..Default::default()
                        },
                        |ctx| {
                            rect = window(ctx, "Review fixture")
                                .resizable(false)
                                .show(ctx, |ui| {
                                    for _ in 0..lines {
                                        ui.label("Review this operation before continuing.");
                                    }
                                    let _ = ui.button("Cancel");
                                })
                                .unwrap()
                                .response
                                .rect;
                        },
                    );
                }
                assert!(
                    (rect.center() - size.to_pos2() * 0.5).length() < 2.,
                    "{rect:?}"
                );
                assert!(rect.top() >= 0. && rect.bottom() <= size.y, "{rect:?}");
                assert!(rect.left() >= 0. && rect.right() <= size.x, "{rect:?}");
                if lines == 1 {
                    assert!(rect.height() < 200., "Short dialog grew: {rect:?}");
                }
            }
        }
    }
}
