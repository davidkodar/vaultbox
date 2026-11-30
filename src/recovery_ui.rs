//! Guided selection and review; all filesystem inspection happens on workers.
use crate::recovery_apply::{
    self, Plan,
    catalog::{self, Catalog},
};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
};

enum ResultData {
    Inventories(Vec<PathBuf>),
    Catalog(Box<Catalog>),
    Compared(Plan),
}
pub enum Choice {
    Close,
    Apply(Plan),
    Install { manager: String, package: String },
}
pub struct Wizard {
    staging: PathBuf,
    home: PathBuf,
    inventory_path: String,
    inventories: Vec<PathBuf>,
    catalog: Option<Catalog>,
    selected: Option<usize>,
    destination: String,
    plan: Option<Plan>,
    rx: Option<Receiver<Result<ResultData, String>>>,
    cancel: Arc<AtomicBool>,
    error: Option<String>,
    closed_apps: bool,
    reviewed: bool,
    package_filter: String,
    package_review: Option<(String, String)>,
    tab: u8,
}
impl Wizard {
    pub fn new(staging: PathBuf, home: PathBuf) -> Self {
        let mut wizard = Self {
            staging,
            home,
            inventory_path: String::new(),
            inventories: vec![],
            catalog: None,
            selected: None,
            destination: String::new(),
            plan: None,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            error: None,
            closed_apps: false,
            reviewed: false,
            package_filter: String::new(),
            package_review: None,
            tab: 0,
        };
        let root = wizard.staging.clone();
        wizard
            .start(move |cancel| catalog::inventories(&root, cancel).map(ResultData::Inventories));
        wizard
    }
    fn start(
        &mut self,
        work: impl FnOnce(&AtomicBool) -> anyhow::Result<ResultData> + Send + 'static,
    ) {
        self.error = None;
        let cancel = self.cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(work(&cancel).map_err(|e| format!("{e:#}")));
        });
    }
    fn load(&mut self) {
        let home = self.home.clone();
        let staging = self.staging.clone();
        let path = PathBuf::from(&self.inventory_path);
        self.start(move |cancel| {
            catalog::load(
                &staging,
                &path,
                &std::fs::read_to_string("/etc/os-release").unwrap_or_default(),
                &home,
                cancel,
            )
            .map(|c| ResultData::Catalog(Box::new(c)))
        });
    }
    pub fn show(&mut self, ctx: &egui::Context) -> Option<Choice> {
        if vaultbox::sandbox::flatpak() {
            let mut close = false;
            crate::dialog::window(ctx, "Apply recovered settings").show(ctx, |ui| {
                ui.label(vaultbox::sandbox::COMPUTER);
                close = ui.button("Close").clicked();
            });
            return close.then_some(Choice::Close);
        }
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.rx = None;
                    match result {
                        Ok(ResultData::Inventories(paths)) => {
                            self.inventories = paths;
                            if self.inventories.len() == 1 {
                                self.inventory_path = self.inventories[0].display().to_string();
                                self.load();
                            } else if self.inventories.is_empty() {
                                self.error = Some("No recovery kit was found automatically. Restore its inventory.json with your selected folders, or enter its path below.".into());
                            }
                        }
                        Ok(ResultData::Catalog(catalog)) => self.catalog = Some(*catalog),
                        Ok(ResultData::Compared(plan)) => {
                            self.plan = Some(plan);
                            self.closed_apps = false;
                            self.reviewed = false;
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.error =
                        Some("Recovery comparison stopped. No live files were changed.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
        }
        let mut choice = None;
        crate::dialog::window(ctx, "Review and apply recovered setup").default_width(780.).show(ctx, |ui| {
            ui.heading("Bring back one part of your setup");
            ui.label("Choose a component, compare it with this computer, then apply only the files you approve. Existing files are kept by default.");
            ui.small(format!("Verified restore folder: {}", self.staging.display()));
            if self.rx.is_some() { ui.horizontal(|ui| { ui.spinner(); ui.label("Inspecting restored files in the background… No live files are changing."); }); }
            if self.catalog.is_none() && self.rx.is_none() {
                for path in self.inventories.clone() {
                    if ui.button(path.display().to_string()).clicked() { self.inventory_path = path.display().to_string(); self.load(); }
                }
                ui.label("Restored inventory.json path"); ui.text_edit_singleline(&mut self.inventory_path);
                if ui.button("Read recovered inventory").clicked() { self.load(); }
            }
            if let Some(catalog) = &self.catalog {
                ui.horizontal_wrapped(|ui| { ui.selectable_value(&mut self.tab, 0, "Files and settings"); ui.selectable_value(&mut self.tab, 1, "Reinstall apps"); });
                if !catalog.compatible_os { ui.colored_label(ui.visuals().warn_fg_color, "The OS/version differs or is unknown. Review app and desktop compatibility; settings are not migrated automatically."); }
                ui.collapsing("Original computer and recovery notices", |ui| {
                    ui.label(format!("Original home: {}", catalog.inventory.original_home.display()));
                    ui.label(format!("Original desktop: {}", catalog.inventory.desktop));
                    ui.monospace(&catalog.inventory.os_release);
                    for note in &catalog.notices { ui.label(note); }
                });
                if self.tab == 1 {
                    ui.label("Install apps before applying their settings. Select one app to review; your system package manager handles installation and administrator authentication in a terminal.");
                    ui.small("Uses current configured repositories, not old package binaries or pinned versions. Dependencies may change. AUR and cross-distribution installs are not automated. Flatpak inventories remain a manual checklist. Package installation is not covered by file undo.");
                    let proposals = catalog::package_proposals(&catalog.inventory, &std::fs::read_to_string("/etc/os-release").unwrap_or_default());
                    if proposals.is_empty() { ui.label("No compatible package list can be installed automatically. Use the recorded lists as a checklist with your distribution's app manager."); }
                    ui.add(egui::TextEdit::singleline(&mut self.package_filter).hint_text("Find an app in the recorded package list"));
                    let filtered: Vec<_> = proposals.into_iter().filter(|(_, package)| package.contains(self.package_filter.trim())).collect();
                    egui::ScrollArea::vertical().id_salt("reinstall-packages").max_height(200.).show_rows(ui, 32., filtered.len(), |ui, range| {
                        for index in range { let (manager, package) = &filtered[index]; ui.horizontal(|ui| { if ui.button("Review reinstall").clicked() { self.package_review = Some((manager.clone(), package.clone())); } ui.label(package); }); }
                    });
                    if let Some((manager, package)) = &self.package_review {
                        ui.separator(); ui.strong(format!("Reinstall {package}"));
                        if let Ok(command) = catalog::install_command(manager, package) {
                            ui.monospace(command.join(" "));
                            ui.label("The package manager shows the actual changes and asks for confirmation. Vaultbox does not collect your administrator password or mark the app installed just because a terminal opens.");
                            if ui.button("Open installer in terminal").clicked() { choice = Some(Choice::Install { manager: manager.clone(), package: package.clone() }); }
                        }
                    }
                    if matches!(choice, Some(Choice::Install { .. })) { self.package_review = None; }
                    ui.collapsing("Recorded package inventories", |ui| { for list in &catalog.inventory.packages { ui.strong(&list.tool); ui.add(egui::Label::new(&list.output).wrap()); } });
                } else if self.plan.is_none() {
                    let mut compare = None;
                    ui.strong("1. Choose what to recover");
                    egui::ScrollArea::vertical().id_salt("recovery-components").max_height(220.).show_rows(ui, 32., catalog.candidates.len(), |ui, range| {
                        for i in range {
                            if ui.selectable_label(self.selected == Some(i), &catalog.candidates[i].label).clicked() {
                                self.selected = Some(i); self.destination = catalog.candidates[i].destination.display().to_string();
                            }
                        }
                    });
                    if let Some(index) = self.selected {
                        let candidate = &catalog.candidates[index];
                        ui.label(&candidate.caution);
                        ui.small(format!("Recovered source: {}", candidate.source.display()));
                        ui.label("Destination folder, relative to your current home");
                        ui.add_enabled(!candidate.firefox, egui::TextEdit::singleline(&mut self.destination).desired_width(f32::INFINITY));
                        ui.label(format!("Will compare with: {}", self.home.join(&self.destination).display()));
                        ui.small("No deletions or automatic merging. Links and special files are skipped. Root/system folders cannot be applied from here.");
                        if ui.add_enabled(self.rx.is_none(), egui::Button::new("Compare with this computer")).clicked() { compare = Some((candidate.source.clone(), PathBuf::from(&self.destination), candidate.firefox)); }
                    }
                    if let Some((source, destination, firefox)) = compare {
                        let home = self.home.clone(); self.start(move |cancel| recovery_apply::compare(&source, &home, &destination, firefox, cancel).map(ResultData::Compared));
                    }
                } else if let Some(plan) = &mut self.plan {
                    ui.strong("2. Review exactly what will change");
                    ui.label(format!("Apply to: {}", plan.home.join(&plan.destination).display()));
                    let replacements = plan.entries().iter().filter(|e| e.selected() && e.before.is_some()).count();
                    ui.label(format!("{} selected files · {replacements} replacements · {} compared", plan.selected(), plan.entries().len()));
                    if ui.button("Select missing files only").clicked() { plan.select_missing(); }
                    ui.small("Select a conflict only if you want its backed-up version to replace the current file. Current files missing from the backup are kept.");
                    egui::ScrollArea::vertical().id_salt("recovery-file-review").max_height(240.).show_rows(ui, 30., plan.entries().len(), |ui, range| {
                        for index in range {
                            let entry = &plan.entries()[index];
                            let same = entry.same_contents();
                            let mut selected = entry.selected();
                            let status = if entry.before.is_none() { "Add" } else if same { "Same contents" } else { "Conflict · replace only if selected" };
                            ui.horizontal(|ui| {
                                ui.add_enabled_ui(!same, |ui| { ui.checkbox(&mut selected, status); });
                                ui.add(egui::Label::new(entry.path.display().to_string()).truncate()).on_hover_text(entry.path.display().to_string());
                            });
                            plan.select(index, selected);
                        }
                    });
                    if !plan.warnings.is_empty() { ui.collapsing(format!("{} skipped entries", plan.warnings.len()), |ui| { for warning in &plan.warnings { ui.label(warning); } }); }
                    ui.checkbox(&mut self.closed_apps, "I have closed the affected apps and paused their synchronization");
                    ui.checkbox(&mut self.reviewed, "I reviewed the destination, compatibility and selected replacements");
                    ui.small(format!("Undo copies will be saved privately in {} before any files change. File edits made after recovery are protected from undo. Recovered files use owner-only permissions.", plan.transaction().display()));
                    if ui.add_enabled(plan.selected() > 0 && self.closed_apps && self.reviewed, egui::Button::new("Apply selected files")).clicked() { choice = Some(Choice::Apply(plan.clone())); }
                    if ui.button("Back to components").clicked() { self.plan = None; }
                }
            }
            if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            ui.separator();
            if ui.button("Close recovery review").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) { choice = Some(Choice::Close); }
        });
        choice
    }
}
impl Drop for Wizard {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
