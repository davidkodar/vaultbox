//! Applying background filesystem results without replacing newer UI edits.
use super::*;
impl Gui {
    pub(super) fn poll_inspections(&mut self, ctx: &egui::Context) {
        if self.file_managers_loading
            && let Some(apps) = self.file_manager_inspection.get((), ctx).cloned()
        {
            self.file_managers = apps;
            self.file_managers_loading = false;
        }
        if let Some(path) = &self.c.password_file {
            self.file_inspection.get(path.clone(), ctx);
        }
        if self.access_pending.is_some()
            && self.legacy_permit.is_none()
            && !self.workbench.active()
            && self.pending.is_none()
        {
            let ready = self.access_pending.as_ref().is_some_and(|(config, _)| {
                config != &self.c
                    || config
                        .password_file
                        .as_ref()
                        .is_none_or(|path| self.file_inspection.peek(path).is_some())
            });
            if ready {
                let (config, action) = self.access_pending.take().unwrap();
                if config == self.c {
                    self.start(action);
                } else {
                    self.error = Some("Storage changed while checking password access. Start the operation again for the intended storage.".into());
                }
            }
        }
        if self.history_loading
            && let Some(result) = self
                .history_inspection
                .get(self.history_path.clone(), ctx)
                .cloned()
        {
            self.history_loading = false;
            match result {
                Ok(mut entries) => {
                    // Events delivered while the read was pending must not disappear.
                    for entry in &self.entries {
                        if !entries.contains(entry) {
                            entries.push(entry.clone());
                        }
                    }
                    entries.sort_by_key(|entry| entry.time);
                    if entries.len() > 500 {
                        entries.drain(..entries.len() - 500);
                    }
                    self.entries = entries;
                }
                Err(error) => self.error = Some(format!("Activity history: {error}")),
            }
        }
        if self.excludes_loading {
            let result = if self.c.backup_enabled {
                self.exclude_inspection
                    .get(self.c.excludes.clone(), ctx)
                    .cloned()
            } else {
                Some(Ok(String::new()))
            };
            if let Some(result) = result {
                self.excludes_loading = false;
                match result {
                    Ok(text) => {
                        self.original = text.clone();
                        self.excludes = text;
                    }
                    Err(error) => self.error = Some(format!("Cannot read exclusions: {error}")),
                }
            }
        }
    }
}
