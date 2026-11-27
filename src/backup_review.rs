//! Visible confirmation for both manual backup entry points.
use eframe::egui;
use std::path::PathBuf;
use vaultbox::catalog::Profile;

pub enum Choice {
    Start,
    Edit,
    Exclusions,
    Cancel,
}
pub fn show(
    ctx: &egui::Context,
    profile: &Profile,
    folders: &[PathBuf],
    exclusions: &str,
) -> Option<Choice> {
    let mut choice = None;
    crate::dialog::window(ctx, "Review backup")
        .default_width(520.)
        .resizable(false)
        .show(ctx, |ui| {
            ui.heading(&profile.config.name);
            ui.label("Create one encrypted restic backup of the selected folders.");
            ui.small("This does not enable or change a recurring backup plan.");
            ui.small("For saved source-drive protection, use Run now on the protected plan. This one-off backup checks folder access only.");
            ui.add_space(10.);
            ui.strong(format!("{} source folders", folders.len()));
            egui::ScrollArea::vertical().max_height(160.).show(ui, |ui| {
                for folder in folders { ui.label(folder.display().to_string()); }
            });
            if folders.is_empty() { ui.colored_label(ui.visuals().warn_fg_color, "Choose at least one folder before starting."); }
            ui.collapsing("Saved exclusion patterns", |ui| {
                if exclusions.trim().is_empty() { ui.label("No saved exclusion patterns."); }
                else { egui::ScrollArea::vertical().max_height(120.).show(ui, |ui| { ui.monospace(exclusions); }); }
                ui.small("These saved patterns apply to this backup. Unsaved editor changes do not apply. If this file changes before execution, the backup stops for review.");
                if ui.button("Edit exclusions").clicked() { choice = Some(Choice::Exclusions); }
            });
            ui.label("Vaultbox will queue the backup and ask for the repository password if needed. Progress and any errors appear on the Backups page.");
            ui.add_space(10.);
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(!folders.is_empty(), egui::Button::new("Start backup")).clicked() { choice = Some(Choice::Start); }
                if ui.button("Choose folders").clicked() { choice = Some(Choice::Edit); }
                if ui.button("Cancel").clicked() { choice = Some(Choice::Cancel); }
            });
        });
    // Escape dismisses review; Enter never implicitly starts a storage operation.
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        choice = Some(Choice::Cancel);
    }
    choice
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_shows_provider_sources_and_explicit_next_step() {
        let ctx = egui::Context::default();
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(std::path::Path::new("/fixture")),
        };
        for folders in [vec![], vec![PathBuf::from("/fixture/Documents")]] {
            let mut labels = Vec::new();
            for _ in 0..3 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(900., 700.),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        assert!(show(ctx, &profile, &folders, "node_modules\n").is_none());
                    },
                );
                labels = output
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::epaint::Shape::Text(t) => Some(t.galley.text().to_owned()),
                        _ => None,
                    })
                    .collect();
            }
            for expected in [
                "Review backup",
                "Start backup",
                "Choose folders",
                "Cancel",
                &profile.config.name,
            ] {
                assert!(
                    labels.iter().any(|s| s == expected),
                    "missing {expected}: {labels:?}"
                );
            }
            if folders.is_empty() {
                assert!(
                    labels
                        .iter()
                        .any(|s| s.contains("Choose at least one folder"))
                );
            } else {
                assert!(labels.iter().any(|s| s == "/fixture/Documents"));
            }
        }
    }
}
