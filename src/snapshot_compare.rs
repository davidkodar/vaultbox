//! Read-only snapshot comparison results and the picker/result view.
use crate::operations::Snapshot;
use anyhow::{Context, Result, ensure};
use eframe::egui;
use serde::Deserialize;

const MAX_ROWS: usize = 10_000;
#[derive(Clone, Debug, Deserialize)]
pub struct Change {
    pub path: String,
    pub modifier: String,
}
impl Change {
    pub fn label(&self) -> &'static str {
        if self.modifier.contains('?') {
            "Needs investigation"
        } else if self.modifier.contains('+') {
            "Added"
        } else if self.modifier.contains('-') {
            "Removed"
        } else if self.modifier.contains('T') {
            "Type changed"
        } else if self.modifier.contains('M') {
            "Content changed"
        } else {
            "Metadata changed"
        }
    }
    pub fn exists_before(&self) -> bool {
        !self.modifier.contains('+')
    }
    pub fn exists_after(&self) -> bool {
        !self.modifier.contains('-')
    }
}
#[derive(Clone, Debug, Default)]
pub struct Comparison {
    pub before: String,
    pub after: String,
    pub changes: Vec<Change>,
    pub total: usize,
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
    pub suspicious: usize,
}
impl Comparison {
    pub fn parse(text: &str, before: &str, after: &str) -> Result<Self> {
        let mut result = Self {
            before: before.into(),
            after: after.into(),
            ..Default::default()
        };
        let mut finished = false;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            ensure!(
                !finished,
                "Unexpected output after snapshot comparison summary"
            );
            let value: serde_json::Value =
                serde_json::from_str(line).context("Invalid restic comparison response")?;
            match value["message_type"].as_str() {
                Some("change") => {
                    let change: Change = serde_json::from_value(value)?;
                    crate::operations::validate_snapshot_path(&change.path)?;
                    ensure!(
                        !change.modifier.is_empty()
                            && change.modifier.chars().all(|c| "+-TMU?".contains(c))
                            && !(change.modifier.contains('+') && change.modifier.contains('-')),
                        "Unsupported restic change type"
                    );
                    result.total += 1;
                    if change.modifier.contains('+') {
                        result.added += 1;
                    } else if change.modifier.contains('-') {
                        result.removed += 1;
                    } else {
                        result.changed += 1;
                    }
                    if change.modifier.contains('?') {
                        result.suspicious += 1;
                    }
                    if result.changes.len() < MAX_ROWS {
                        result.changes.push(change);
                    }
                }
                Some("statistics") => {
                    ensure!(
                        value["source_snapshot"].as_str() == Some(before)
                            && value["target_snapshot"].as_str() == Some(after),
                        "Comparison returned different snapshots; reload saved backups and retry"
                    );
                    finished = true;
                }
                _ => anyhow::bail!(
                    "Unsupported restic comparison response; no complete result is available"
                ),
            }
        }
        ensure!(
            finished,
            "Snapshot comparison is incomplete: missing summary"
        );
        Ok(result)
    }
}
#[derive(Default)]
pub struct View {
    pub before: String,
    pub after: String,
    pub result: Option<Comparison>,
    query: String,
    category: String,
}
pub enum Action {
    Compare { before: String, after: String },
    Select { snapshot: String, path: String },
}
impl View {
    pub fn accept(&mut self, result: Comparison) {
        if result.before == self.before && result.after == self.after {
            self.result = Some(result);
        }
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        snapshots: &[Snapshot],
        pending: bool,
    ) -> Option<Action> {
        let mut action = None;
        if snapshots.len() < 2 {
            ui.label("Load at least two saved backups to compare what changed.");
            return None;
        }
        if self.after.is_empty() {
            self.after = snapshots[0].id.clone();
        }
        if self.before.is_empty() {
            self.before = snapshots
                .iter()
                .skip(1)
                .find(|s| s.hostname == snapshots[0].hostname && s.paths == snapshots[0].paths)
                .unwrap_or(&snapshots[1])
                .id
                .clone();
        }
        ui.label("Compare from the first snapshot to the second. Removed means absent from the second snapshot, not necessarily deleted from your computer.");
        ui.add_enabled_ui(!pending, |ui| {
            picker(ui, "From", "compare-before", &mut self.before, snapshots);
            picker(ui, "To", "compare-after", &mut self.after, snapshots);
        });
        let before = snapshots.iter().find(|s| s.id == self.before);
        let after = snapshots.iter().find(|s| s.id == self.after);
        if let (Some(a), Some(b)) = (before, after)
            && (a.hostname != b.hostname || a.paths != b.paths)
        {
            ui.colored_label(ui.visuals().warn_fg_color, "Different computers or source folders: additions and removals may reflect different backup selections.");
        }
        if ui
            .add_enabled(
                !pending && before.is_some() && after.is_some() && self.before != self.after,
                egui::Button::new("Compare snapshots"),
            )
            .clicked()
        {
            action = Some(Action::Compare {
                before: self.before.clone(),
                after: self.after.clone(),
            });
        }
        ui.weak("Read-only. Includes metadata changes. Runs in the background; unlock and cancel controls are available in Activity. A comparison is not an integrity check.");
        let Some(result) = &self.result else {
            return action;
        };
        if result.before != self.before || result.after != self.after {
            return action;
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("{} added", result.added));
            ui.strong(format!("{} removed", result.removed));
            ui.strong(format!("{} changed", result.changed));
        });
        ui.small("Counts include files, folders and other entries. Changed includes content, metadata and entry-type changes.");
        if result.suspicious > 0 {
            ui.colored_label(ui.visuals().error_fg_color, "Restic reported content changes without matching metadata changes. Investigate and run an integrity check before relying on these files.");
        }
        if result.total == 0 {
            ui.label("No differences reported between these snapshots.");
        }
        if result.total > result.changes.len() {
            ui.colored_label(ui.visuals().warn_fg_color, format!("Showing the first {} of {} changed entries. Filters apply only to displayed results; a missing match does not prove absence.", result.changes.len(), result.total));
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Filter by path")
                    .desired_width(240.),
            );
            egui::ComboBox::from_id_salt("compare-filter")
                .selected_text(if self.category.is_empty() {
                    "All changes"
                } else {
                    &self.category
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.category, String::new(), "All changes");
                    for category in [
                        "Added",
                        "Removed",
                        "Content changed",
                        "Metadata changed",
                        "Type changed",
                        "Needs investigation",
                    ] {
                        ui.selectable_value(&mut self.category, category.into(), category);
                    }
                });
        });
        let query = self.query.to_lowercase();
        let visible: Vec<_> = result
            .changes
            .iter()
            .filter(|c| {
                c.path.to_lowercase().contains(&query)
                    && (self.category.is_empty() || c.label() == self.category)
            })
            .collect();
        ui.small(format!("{} matching entries", visible.len()));
        let row_height = ui.text_style_height(&egui::TextStyle::Body)
            + ui.spacing().interact_size.y
            + 2. * ui.spacing().item_spacing.y;
        egui::ScrollArea::vertical()
            .id_salt("snapshot-comparison-results")
            .max_height(360.)
            .show_rows(ui, row_height, visible.len(), |ui, range| {
                for index in range {
                    let change = visible[index];
                    ui.push_id(index, |ui| {
                        ui.add(egui::Label::new(&change.path).truncate())
                            .on_hover_text(&change.path);
                        ui.horizontal(|ui| {
                            let color = if change.modifier.contains('?') {
                                ui.visuals().error_fg_color
                            } else if change.modifier.contains('-') {
                                ui.visuals().warn_fg_color
                            } else {
                                ui.visuals().text_color()
                            };
                            ui.colored_label(color, change.label())
                                .on_hover_text(format!("Restic flags: {}", change.modifier));
                            if change.exists_before()
                                && ui
                                    .add_enabled(
                                        !pending,
                                        egui::Button::new("Select From snapshot"),
                                    )
                                    .clicked()
                            {
                                action = Some(Action::Select {
                                    snapshot: result.before.clone(),
                                    path: change.path.clone(),
                                });
                            }
                            if change.exists_after()
                                && ui
                                    .add_enabled(!pending, egui::Button::new("Select To snapshot"))
                                    .clicked()
                            {
                                action = Some(Action::Select {
                                    snapshot: result.after.clone(),
                                    path: change.path.clone(),
                                });
                            }
                        });
                    });
                }
            });
        action
    }
}
fn picker(ui: &mut egui::Ui, label: &str, id: &str, selected: &mut String, snapshots: &[Snapshot]) {
    let title = |s: &Snapshot| {
        format!(
            "{} · {} · {}",
            crate::design::timestamp(&s.time),
            s.hostname,
            s.id.chars().take(8).collect::<String>()
        )
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(label);
        egui::ComboBox::from_id_salt(id)
            .width(420.)
            .selected_text(
                snapshots
                    .iter()
                    .find(|s| s.id == *selected)
                    .map(&title)
                    .unwrap_or_else(|| "Choose snapshot".into()),
            )
            .show_ui(ui, |ui| {
                for snapshot in snapshots {
                    ui.selectable_value(selected, snapshot.id.clone(), title(snapshot))
                        .on_hover_text(snapshot.paths.join("\n"));
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        jobs::Task,
        operations::{Output, Runtime, execute},
        process,
    };
    use std::{fs, sync::atomic::AtomicBool, time::Duration};

    fn summary(a: &str, b: &str) -> String {
        serde_json::json!({"message_type":"statistics", "source_snapshot":a, "target_snapshot":b})
            .to_string()
    }
    #[test]
    fn rejects_incomplete_mismatched_and_unsafe_results() {
        let change = |path: &str, modifier: &str| {
            serde_json::json!({"message_type":"change","path":path,"modifier":modifier}).to_string()
        };
        assert!(Comparison::parse(&change("/x", "+"), "a", "b").is_err());
        assert!(Comparison::parse(&summary("b", "a"), "a", "b").is_err());
        for (path, modifier) in [
            ("/a/../x", "+"),
            ("relative", "M"),
            ("/x", "X"),
            ("/x", "+-"),
        ] {
            assert!(
                Comparison::parse(
                    &format!("{}\n{}", change(path, modifier), summary("a", "b")),
                    "a",
                    "b"
                )
                .is_err()
            );
        }
        let result = Comparison::parse(
            &format!("{}\n{}", change("/資料 [old].txt", "M?"), summary("a", "b")),
            "a",
            "b",
        )
        .unwrap();
        assert_eq!(result.suspicious, 1);
        assert_eq!(result.changes[0].label(), "Needs investigation");
        assert!(result.changes[0].exists_before() && result.changes[0].exists_after());
        assert_eq!(
            Comparison::parse(&summary("a", "b"), "a", "b")
                .unwrap()
                .total,
            0
        );
    }
    #[test]
    fn counts_all_changes_but_bounds_retained_rows() {
        let mut text = String::new();
        for n in 0..MAX_ROWS + 3 {
            text.push_str(&serde_json::json!({"message_type":"change","path":format!("/file-{n}"),"modifier":"+"}).to_string());
            text.push('\n');
        }
        text.push_str(&summary("a", "b"));
        let result = Comparison::parse(&text, "a", "b").unwrap();
        assert_eq!(result.added, MAX_ROWS + 3);
        assert_eq!(result.changes.len(), MAX_ROWS);
    }
    #[test]
    fn stale_comparison_is_not_adopted() {
        let mut view = View {
            before: "a".into(),
            after: "b".into(),
            ..Default::default()
        };
        view.accept(Comparison {
            before: "a".into(),
            after: "c".into(),
            ..Default::default()
        });
        assert!(view.result.is_none());
    }
    #[test]
    fn real_restic_comparison_and_restore_preserve_repository() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        let mut config = vaultbox::Config::defaults(temp.path());
        config.repository = temp.path().join("repo").display().to_string();
        config.password_file = None;
        let runtime = Runtime {
            config: &config,
            password: "disposable-compare-secret",
            rclone_config: None,
        };
        let cancel = AtomicBool::new(false);
        process::capture(
            runtime.restic().arg("init"),
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap();
        let backup = || {
            let text = process::capture(
                runtime.restic().args(["backup", "--json"]).arg(&source),
                Duration::from_secs(30),
                &cancel,
            )
            .unwrap();
            text.lines()
                .find_map(|line| {
                    serde_json::from_str::<serde_json::Value>(line)
                        .ok()
                        .and_then(|v| v["snapshot_id"].as_str().map(str::to_owned))
                })
                .unwrap()
        };
        fs::write(source.join("changed.txt"), "before").unwrap();
        fs::write(source.join("removed [version].txt"), "recover me").unwrap();
        fs::write(source.join("permissions.txt"), "same bytes").unwrap();
        fs::set_permissions(
            source.join("permissions.txt"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let before = backup();
        fs::write(source.join("changed.txt"), "after, longer content").unwrap();
        fs::remove_file(source.join("removed [version].txt")).unwrap();
        fs::write(source.join("added.txt"), "new").unwrap();
        fs::set_permissions(
            source.join("permissions.txt"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let after = backup();
        let task = Task::CompareSnapshots {
            before: before.clone(),
            after: after.clone(),
        };
        assert!(task.needs_password() && task.read_only() && task.retryable());
        let Output::Comparison(result) = execute(&task, &runtime, &cancel, |_| {}).unwrap() else {
            panic!()
        };
        for (name, flag) in [
            ("added.txt", '+'),
            ("removed [version].txt", '-'),
            ("changed.txt", 'M'),
            ("permissions.txt", 'U'),
        ] {
            assert!(
                result
                    .changes
                    .iter()
                    .any(|c| c.path.ends_with(name) && c.modifier.contains(flag)),
                "missing {flag} {name}: {:?}",
                result.changes
            );
        }
        let removed = result.changes.iter().find(|c| c.modifier == "-").unwrap();
        assert!(removed.exists_before() && !removed.exists_after());
        let destination = temp.path().join("restored");
        execute(
            &Task::Restore {
                snapshot: before.clone(),
                paths: vec![removed.path.clone()],
                destination: destination.clone(),
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(destination.join(removed.path.trim_start_matches('/'))).unwrap(),
            "recover me"
        );
        let Output::Comparison(reverse) = execute(
            &Task::CompareSnapshots {
                before: after,
                after: before,
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap() else {
            panic!()
        };
        assert!(
            reverse
                .changes
                .iter()
                .any(|c| c.path == removed.path && c.modifier == "+")
        );
        assert!(execute(&task, &runtime, &AtomicBool::new(true), |_| {}).is_err());
        let wrong = Runtime {
            config: &config,
            password: "wrong",
            rclone_config: None,
        };
        assert!(execute(&task, &wrong, &cancel, |_| {}).is_err());
        let Output::Snapshots(saved) =
            execute(&Task::Snapshots, &runtime, &cancel, |_| {}).unwrap()
        else {
            panic!()
        };
        assert_eq!(saved.len(), 2);
    }
}
