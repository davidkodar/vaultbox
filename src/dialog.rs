//! Shared placement policy for every app-owned dialog.
use eframe::egui;

pub fn window(title: impl Into<egui::WidgetText>) -> egui::Window<'static> {
    egui::Window::new(title)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .movable(false)
        .collapsible(false)
}
