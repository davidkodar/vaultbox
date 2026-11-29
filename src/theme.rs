use eframe::egui::{self, Color32};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use vaultbox::catalog::Appearance;

pub struct Theme {
    last: Instant,
    palette: crate::inspection::Cache<Vec<PathBuf>, Option<toml::Value>>,
    signature: String,
    pub source: String,
    system: Arc<AtomicU8>,
    follow_system: Arc<AtomicBool>,
}
impl Theme {
    pub fn new() -> Self {
        let system = Arc::new(AtomicU8::new(0));
        let weak = Arc::downgrade(&system);
        let follow_system = Arc::new(AtomicBool::new(false));
        let enabled = Arc::downgrade(&follow_system);
        std::thread::spawn(move || {
            while let Some(system) = weak.upgrade() {
                if enabled
                    .upgrade()
                    .is_some_and(|enabled| enabled.load(Ordering::Relaxed))
                    && let Ok(out) = std::process::Command::new("gdbus")
                        .args([
                            "call",
                            "--session",
                            "--dest",
                            "org.freedesktop.portal.Desktop",
                            "--object-path",
                            "/org/freedesktop/portal/desktop",
                            "--method",
                            "org.freedesktop.portal.Settings.Read",
                            "org.freedesktop.appearance",
                            "color-scheme",
                            "--timeout",
                            "2",
                        ])
                        .output()
                {
                    let value = String::from_utf8_lossy(&out.stdout);
                    let mode = if value.contains("uint32 1") {
                        1
                    } else if value.contains("uint32 2") {
                        2
                    } else {
                        0
                    };
                    system.store(mode, Ordering::Relaxed);
                }
                drop(system);
                std::thread::sleep(Duration::from_secs(3));
            }
        });
        Self {
            palette: crate::inspection::Cache::new(
                Duration::from_secs(1),
                |paths: Vec<PathBuf>| {
                    paths
                        .iter()
                        .find_map(|p| crate::inspection::read_text(p, 65536).ok())
                        .and_then(|s| toml::from_str(&s).ok())
                },
            ),
            last: Instant::now() - Duration::from_secs(5),
            signature: String::new(),
            source: String::new(),
            system,
            follow_system,
        }
    }
    pub fn apply(&mut self, ctx: &egui::Context, choice: Appearance, scale: f32, opacity: f32) {
        self.follow_system.store(
            matches!(choice, Appearance::Automatic | Appearance::System),
            Ordering::Relaxed,
        );
        let force = ctx.zoom_factor() != scale;
        if !force && self.last.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last = Instant::now();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let palette = if choice == Appearance::Automatic {
            self.palette
                .get(
                    vec![
                        home.join(".local/state/omarchy/current/theme/colors.toml"),
                        home.join(".config/omarchy/current/theme/colors.toml"),
                    ],
                    ctx,
                )
                .cloned()
                .flatten()
        } else {
            None
        };
        let system = self.system.load(Ordering::Relaxed);
        let signature = format!(
            "{choice:?}:{palette:?}:{system}:{:?}:{scale}:{opacity}",
            ctx.system_theme()
        );
        if signature == self.signature && !force {
            return;
        }
        self.signature = signature;
        let get = |key: &str| {
            palette
                .as_ref()
                .and_then(|p| p.get(key))
                .and_then(|v| v.as_str())
        };
        let dark = match choice {
            Appearance::Dark => true,
            Appearance::Light => false,
            _ => match get("mode") {
                Some("light") => false,
                Some("dark") => true,
                _ => match system {
                    1 => true,
                    2 => false,
                    _ => ctx.system_theme().unwrap_or(egui::Theme::Dark) == egui::Theme::Dark,
                },
            },
        };
        let mut visuals = if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        self.source = if palette.is_some() {
            "Omarchy palette (live)"
        } else if matches!(choice, Appearance::Light | Appearance::Dark) {
            "Manual appearance"
        } else if system != 0 {
            "Desktop portal (live)"
        } else {
            "System preference; dark fallback when unavailable"
        }
        .into();
        if let Some(color) = get("background").and_then(hex) {
            visuals.panel_fill = color;
            visuals.window_fill = color;
        }
        // Egui's fallback non-interactive text is too muted for dense storage forms.
        // Keep explicit desktop foreground colors; use a readable base on other desktops.
        visuals.override_text_color = Some(
            get("foreground")
                .and_then(hex)
                .unwrap_or_else(|| fallback_foreground(dark)),
        );
        if let Some(color) = get("dark_background").and_then(hex) {
            visuals.extreme_bg_color = color;
        }
        if let Some(color) = get("accent").and_then(hex) {
            visuals.hyperlink_color = color;
            visuals.selection.bg_fill = color;
            visuals.selection.stroke = egui::Stroke::new(1_f32, contrast(color));
            visuals.widgets.active.bg_stroke = egui::Stroke::new(1_f32, color);
        }
        if let Some(color) = get("selection").and_then(hex) {
            visuals.widgets.hovered.weak_bg_fill = color;
        }
        // Keep the desktop hue while giving the workspace, cards and controls
        // distinct surfaces. This also works for custom light Omarchy palettes.
        let base = visuals.panel_fill;
        let mix = |c: Color32, target: u8, amount: f32| {
            Color32::from_rgb(
                (c.r() as f32 * (1. - amount) + target as f32 * amount) as u8,
                (c.g() as f32 * (1. - amount) + target as f32 * amount) as u8,
                (c.b() as f32 * (1. - amount) + target as f32 * amount) as u8,
            )
        };
        visuals.extreme_bg_color = get("dark_background")
            .and_then(hex)
            .unwrap_or_else(|| mix(base, if dark { 0 } else { 255 }, 0.12));
        visuals.panel_fill = mix(base, if dark { 255 } else { 0 }, 0.025);
        visuals.window_fill = mix(base, if dark { 255 } else { 0 }, 0.065);
        visuals.faint_bg_color = visuals.window_fill;
        visuals.widgets.noninteractive.weak_bg_fill = mix(base, if dark { 255 } else { 0 }, 0.30);
        let border = mix(base, if dark { 255 } else { 0 }, 0.18);
        visuals.window_stroke = egui::Stroke::new(1_f32, border);
        visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1_f32, border);
        visuals.widgets.inactive.weak_bg_fill = mix(base, if dark { 255 } else { 0 }, 0.10);
        visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1_f32, border);
        visuals.widgets.hovered.weak_bg_fill = get("selection")
            .and_then(hex)
            .unwrap_or_else(|| mix(base, if dark { 255 } else { 0 }, 0.18));
        visuals.window_rounding = egui::Rounding::same(12.);
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
        ] {
            widget.rounding = egui::Rounding::same(6.);
        }
        // Let selected widgets use selection.stroke for their text. A global
        // override forces light text even on a light desktop accent.
        if let Some(foreground) = visuals.override_text_color.take() {
            for widget in [
                &mut visuals.widgets.noninteractive,
                &mut visuals.widgets.inactive,
                &mut visuals.widgets.hovered,
                &mut visuals.widgets.active,
                &mut visuals.widgets.open,
            ] {
                widget.fg_stroke.color = foreground;
            }
        }
        let backgrounds = [visuals.panel_fill, visuals.window_fill];
        visuals.error_fg_color = readable_status(visuals.error_fg_color, &backgrounds);
        visuals.warn_fg_color = readable_status(visuals.warn_fg_color, &backgrounds);
        ctx.set_theme(if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        // Translucent workspace only: cards, controls and dialogs stay opaque.
        let color = visuals.panel_fill;
        visuals.panel_fill = Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            (opacity * 255.).round() as u8,
        );
        ctx.set_visuals(visuals);
        ctx.style_mut(|s| {
            s.spacing.item_spacing = egui::vec2(10., 10.);
            s.spacing.interact_size.y = 34.;
            s.text_styles
                .insert(egui::TextStyle::Body, egui::FontId::proportional(15.));
            s.text_styles
                .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
            s.text_styles
                .insert(egui::TextStyle::Heading, egui::FontId::proportional(22.));
            s.text_styles
                .insert(egui::TextStyle::Small, egui::FontId::proportional(12.));
            s.spacing.button_padding = egui::vec2(14., 8.);
        });
        ctx.set_zoom_factor(scale);
    }
}
fn fallback_foreground(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(230, 230, 230)
    } else {
        Color32::from_rgb(32, 32, 32)
    }
}
fn luminance(c: Color32) -> f64 {
    let linear = |value: u8| {
        let s = f64::from(value) / 255.;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
}
fn contrast_ratio(a: Color32, b: Color32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}
/// Adjust status text only as far as needed to remain readable on the actual
/// panel/window backgrounds, including a live desktop palette.
pub(crate) fn readable_status(color: Color32, backgrounds: &[Color32]) -> Color32 {
    let score = |candidate| {
        backgrounds
            .iter()
            .map(|background| contrast_ratio(candidate, *background))
            .fold(f64::INFINITY, f64::min)
    };
    if score(color) >= 4.5 {
        return color;
    }
    let mut best = color;
    for amount in 1..=255_u32 {
        for target in [0_u32, 255] {
            let blend =
                |channel| ((u32::from(channel) * (255 - amount) + target * amount) / 255) as u8;
            let candidate = Color32::from_rgb(blend(color.r()), blend(color.g()), blend(color.b()));
            if score(candidate) >= 4.5 {
                return candidate;
            }
            if score(candidate) > score(best) {
                best = candidate;
            }
        }
    }
    best
}
pub fn contrast(c: Color32) -> Color32 {
    let l = luminance(c);
    if (l + 0.05) / 0.05 >= 1.05 / (l + 0.05) {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

fn hex(s: &str) -> Option<Color32> {
    let s = s.strip_prefix('#')?;
    if s.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(s, 16).ok()?;
    Some(Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn error_and_warning_text_adapt_to_light_dark_and_custom_backgrounds() {
        for visuals in [egui::Visuals::dark(), egui::Visuals::light()] {
            let backgrounds = [visuals.panel_fill, visuals.window_fill];
            for color in [visuals.error_fg_color, visuals.warn_fg_color] {
                let adjusted = readable_status(color, &backgrounds);
                assert!(
                    backgrounds
                        .iter()
                        .all(|bg| contrast_ratio(adjusted, *bg) >= 4.5)
                );
            }
        }
        for r in (0..=255).step_by(51) {
            for g in (0..=255).step_by(51) {
                for b in (0..=255).step_by(51) {
                    let bg = Color32::from_rgb(r, g, b);
                    for color in [Color32::RED, Color32::from_rgb(255, 165, 0)] {
                        assert!(contrast_ratio(readable_status(color, &[bg]), bg) >= 4.5);
                    }
                }
            }
        }
        assert_eq!(
            readable_status(Color32::WHITE, &[Color32::BLACK]),
            Color32::WHITE
        );
    }
    #[test]
    fn fallback_text_and_accent_labels_have_readable_contrast() {
        let ratio = |a: Color32, b: Color32| {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        assert!(ratio(fallback_foreground(true), egui::Visuals::dark().panel_fill) > 7.);
        assert!(
            ratio(
                fallback_foreground(false),
                egui::Visuals::light().panel_fill
            ) > 7.
        );
        for r in (0..=255).step_by(17) {
            for g in (0..=255).step_by(17) {
                for b in (0..=255).step_by(17) {
                    let color = Color32::from_rgb(r, g, b);
                    assert!(ratio(color, contrast(color)) >= 4.5);
                }
            }
        }
    }
    #[test]
    fn validates_colors() {
        assert_eq!(hex("#FAFCFB"), Some(Color32::from_rgb(250, 252, 251)));
        assert_eq!(hex("red"), None);
        assert_eq!(hex("#123"), None);
        assert_eq!(contrast(Color32::WHITE), Color32::BLACK);
    }
}
