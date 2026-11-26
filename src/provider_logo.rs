//! Bundled service marks; display identity is never used to authorize a connection.
use eframe::egui::{self, Color32};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    GoogleDrive,
    OneDrive,
    ICloud,
    Hetzner,
    Nextcloud,
    Dropbox,
    Backblaze,
}
impl Brand {
    pub const ALL: [Self; 7] = [
        Self::GoogleDrive,
        Self::OneDrive,
        Self::ICloud,
        Self::Hetzner,
        Self::Nextcloud,
        Self::Dropbox,
        Self::Backblaze,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::GoogleDrive => "Google Drive",
            Self::OneDrive => "Microsoft OneDrive",
            Self::ICloud => "iCloud Drive",
            Self::Hetzner => "Hetzner Storage Box",
            Self::Nextcloud => "Nextcloud",
            Self::Dropbox => "Dropbox",
            Self::Backblaze => "Backblaze B2",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::GoogleDrive => "googledrive",
            Self::OneDrive => "microsoftonedrive",
            Self::ICloud => "icloud",
            Self::Hetzner => "hetzner",
            Self::Nextcloud => "nextcloud",
            Self::Dropbox => "dropbox",
            Self::Backblaze => "backblaze",
        }
    }
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.key() == key)
    }
    pub fn from_backend(backend: &str) -> Option<Self> {
        match backend {
            "drive" => Some(Self::GoogleDrive),
            "onedrive" => Some(Self::OneDrive),
            "iclouddrive" => Some(Self::ICloud),
            "dropbox" => Some(Self::Dropbox),
            "b2" => Some(Self::Backblaze),
            _ => None,
        }
    }
    /// Only exact service labels are recognized for legacy profiles, never substrings.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|b| b.name().eq_ignore_ascii_case(name.trim()))
            .or_else(|| match name.trim().to_ascii_lowercase().as_str() {
                "onedrive" => Some(Self::OneDrive),
                "icloud" => Some(Self::ICloud),
                "hetzner" => Some(Self::Hetzner),
                _ => None,
            })
    }
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::GoogleDrive => include_bytes!("../assets/providers/googledrive.rgba"),
            Self::OneDrive => include_bytes!("../assets/providers/microsoftonedrive.rgba"),
            Self::ICloud => include_bytes!("../assets/providers/icloud.rgba"),
            Self::Hetzner => include_bytes!("../assets/providers/hetzner.rgba"),
            Self::Nextcloud => include_bytes!("../assets/providers/nextcloud.rgba"),
            Self::Dropbox => include_bytes!("../assets/providers/dropbox.rgba"),
            Self::Backblaze => include_bytes!("../assets/providers/backblaze.rgba"),
        }
    }
    pub fn image(self, ctx: &egui::Context, size: f32) -> egui::Image<'static> {
        let id = egui::Id::new(("provider-logo", self.key()));
        let cached = ctx.data_mut(|data| data.get_temp::<egui::TextureHandle>(id));
        let texture = cached.unwrap_or_else(|| {
            // Loading accesses Context internally; never hold its data lock here.
            let texture = ctx.load_texture(
                self.key(),
                egui::ColorImage::from_rgba_unmultiplied([64, 64], self.bytes()),
                egui::TextureOptions::LINEAR,
            );
            ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
            texture
        });
        egui::Image::new((texture.id(), egui::vec2(size, size)))
    }
    pub fn paint(self, ui: &egui::Ui, rect: egui::Rect) {
        // A neutral solid tile preserves brand colors on light and dark themes.
        ui.painter()
            .rect_filled(rect.expand(2.), 4., Color32::from_rgb(248, 248, 248));
        self.image(ui.ctx(), rect.width())
            .paint_at(ui, rect.shrink(1.));
    }
    pub fn show(self, ui: &mut egui::Ui, size: f32) {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
        self.paint(ui, rect);
        response.on_hover_text(self.name()).widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), self.name())
        });
    }
}

pub fn resolve(saved: Option<&str>, backend: Option<&str>, name: &str) -> Option<Brand> {
    match saved {
        Some(key) => Brand::from_key(key),
        None => match backend {
            Some("sftp") => Brand::from_name(name).filter(|b| *b == Brand::Hetzner),
            Some("webdav") => Brand::from_name(name).filter(|b| *b == Brand::Nextcloud),
            Some("crypt") | None => Brand::from_name(name),
            Some(backend) => Brand::from_backend(backend),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_logos_render_and_reuse_their_textures() {
        let ctx = egui::Context::default();
        let draw = || {
            ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    for brand in Brand::ALL {
                        brand.show(ui, 28.);
                    }
                });
            })
        };
        let first = draw();
        assert!(first.textures_delta.set.len() >= Brand::ALL.len());
        let second = draw();
        assert!(second.textures_delta.set.is_empty());
    }

    #[test]
    fn logos_are_embedded_and_generic_protocols_are_not_brands() {
        for brand in Brand::ALL {
            assert_eq!(brand.bytes().len(), 64 * 64 * 4);
            assert_eq!(Brand::from_key(brand.key()), Some(brand));
        }
        for backend in ["sftp", "webdav", "s3", "crypt"] {
            assert_eq!(resolve(None, Some(backend), "My storage"), None);
        }
        assert_eq!(
            resolve(Some("hetzner"), Some("sftp"), "Renamed storage"),
            Some(Brand::Hetzner)
        );
        assert_eq!(
            resolve(None, Some("drive"), "Work account"),
            Some(Brand::GoogleDrive)
        );
        assert_eq!(resolve(None, None, "not Google Drive"), None);
        assert_eq!(
            resolve(Some("generic"), Some("drive"), "Google Drive"),
            None
        );
    }
}
