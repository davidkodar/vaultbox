//! Consistent, contextual entry for a restic repository password.
use eframe::egui;
use zeroize::Zeroize;

/// A clearly identifiable secret input, shared by setup and unlock screens.
/// Visibility is controlled by the caller; no secret is copied into UI state.
pub fn field(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    label: &str,
    hint: &str,
    value: &mut String,
    masked: bool,
) -> egui::Response {
    let id = ui.make_persistent_id(id);
    ui.strong(label);
    ui.add_space(4.);
    let focused = ui.memory(|memory| memory.has_focus(id));
    let response = ui
        .scope(|ui| {
            let text = ui.visuals().text_color();
            let border = text.gamma_multiply(0.55);
            let focus = ui.visuals().selection.bg_fill;
            let visuals = ui.visuals_mut();
            visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.2_f32, border);
            visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.5_f32, text);
            visuals.selection.stroke = egui::Stroke::new(2_f32, focus);
            ui.add(
                egui::TextEdit::singleline(value)
                    .id(id)
                    .password(masked)
                    .hint_text(hint)
                    .desired_width(f32::INFINITY)
                    .margin(egui::vec2(12., 12.)),
            )
        })
        .inner;
    if focused {
        ui.painter().rect_stroke(
            response.rect.expand(2.),
            4.,
            egui::Stroke::new(2_f32, ui.visuals().selection.bg_fill),
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, ui.is_enabled(), label)
    });
    ui.add_space(6.);
    response
}

#[derive(Default)]
pub struct Prompt {
    request: Option<String>,
    reveal: bool,
    focused: bool,
    pub retention: crate::credentials::Retention,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    Pending,
    Submit,
    Cancel,
}
impl Prompt {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        request: &str,
        provider: &str,
        repository: &str,
        operation: &str,
        password: &mut String,
    ) -> Decision {
        if self.request.as_deref() != Some(request) {
            self.request = Some(request.into());
            self.reveal = false;
            self.focused = false;
        }
        let mut decision = Decision::Pending;
        crate::dialog::window(ctx, "Backup password required")
            .id(egui::Id::new(("repository-password", request)))
            .resizable(false)
            .show(ctx, |ui| {
                ui.set_width(500.0_f32.min((ctx.screen_rect().width() - 64.).max(240.)));
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                ui.heading("Enter your backup password");
                ui.label("Vaultbox needs this password to run restic for the operation below.");
                ui.add_space(10.);
                egui::Frame::group(ui.style())
                    .inner_margin(12.)
                    .show(ui, |ui| {
                        ui.strong(provider);
                        ui.label(format!("Requested operation: {operation}"));
                        ui.small("Backup repository");
                        egui::ScrollArea::vertical()
                            .id_salt("password-repository")
                            .max_height(64.)
                            .show(ui, |ui| {
                                ui.add(egui::Label::new(repository).wrap());
                            });
                    });
                ui.add_space(12.);
                ui.label("Use the password chosen when this backup repository was created.");
                let field = field(ui, ("backup-password-field", request),
                    "Backup repository password", "Enter your backup password", password, !self.reveal);
                if !self.focused {
                    field.request_focus();
                    self.focused = true;
                }
                ui.checkbox(&mut self.reveal, "Show password");
                ui.add_space(8.);
                ui.radio_value(&mut self.retention, crate::credentials::Retention::Session, "Unlock for this session (locks after 15 minutes idle)");
                ui.radio_value(&mut self.retention, crate::credentials::Retention::Keyring, "Remember in my desktop keyring");
                ui.radio_value(&mut self.retention, crate::credentials::Retention::Once, "Use for this operation only");
                ui.small("Session passwords stay in memory. Keyring storage is optional and happens only after successful access. Your desktop may ask to unlock its wallet.");
                ui.separator();
                let enter = (field.has_focus() || field.lost_focus())
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if enter && password.is_empty() {
                    field.request_focus();
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            !password.is_empty(),
                            egui::Button::new("Unlock and continue")
                                .min_size(egui::vec2(180., 36.)),
                        )
                        .clicked()
                        || (enter && !password.is_empty())
                    {
                        decision = Decision::Submit;
                    }
                    if ui
                        .add_sized([140., 36.], egui::Button::new("Cancel operation"))
                        .clicked()
                    {
                        decision = Decision::Cancel;
                    }
                });
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    decision = Decision::Cancel;
                }
            });
        if decision != Decision::Pending {
            let retention = self.retention;
            *self = Self {
                retention,
                ..Default::default()
            };
            if decision == Decision::Cancel {
                password.zeroize();
            }
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(
        prompt: &mut Prompt,
        ctx: &egui::Context,
        password: &mut String,
        events: Vec<egui::Event>,
    ) -> (Decision, egui::FullOutput) {
        let mut result = Decision::Pending;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800., 700.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                result = prompt.show(
                    ctx,
                    "fixture",
                    "Test provider",
                    "sftp:example:backups/repo",
                    "Load snapshots",
                    password,
                )
            },
        );
        (result, output)
    }
    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }
    #[test]
    fn focused_password_is_masked_and_enter_preserves_exact_value() {
        let ctx = egui::Context::default();
        let mut prompt = Prompt::default();
        let mut password = String::new();
        frame(&mut prompt, &ctx, &mut password, vec![]);
        frame(
            &mut prompt,
            &ctx,
            &mut password,
            vec![key(egui::Key::Enter)],
        );
        assert!(prompt.request.is_some(), "Empty passwords cannot submit");
        let secret = "fixture secret with spaces å";
        let (_, output) = frame(
            &mut prompt,
            &ctx,
            &mut password,
            vec![egui::Event::Text(secret.into())],
        );
        assert_eq!(
            password, secret,
            "Typing works without first clicking the field"
        );
        for shape in output.shapes {
            if let egui::epaint::Shape::Text(text) = shape.shape {
                assert!(!text.galley.text().contains(secret));
            }
        }
        assert_eq!(
            frame(
                &mut prompt,
                &ctx,
                &mut password,
                vec![key(egui::Key::Enter)]
            )
            .0,
            Decision::Submit
        );
        assert_eq!(password, secret);
        assert!(prompt.request.is_none());
    }
    #[test]
    fn escape_clears_password_and_resets_visibility() {
        let ctx = egui::Context::default();
        let mut prompt = Prompt::default();
        let mut password = "fixture-only".into();
        frame(&mut prompt, &ctx, &mut password, vec![]);
        prompt.reveal = true;
        assert_eq!(
            frame(
                &mut prompt,
                &ctx,
                &mut password,
                vec![key(egui::Key::Escape)]
            )
            .0,
            Decision::Cancel
        );
        assert!(password.is_empty());
        assert!(!prompt.reveal);
        assert!(prompt.request.is_none());
    }
}
