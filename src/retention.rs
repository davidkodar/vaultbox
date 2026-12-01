use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Preview {
    pub keep: Vec<String>,
    pub remove: Vec<String>,
}
impl Preview {
    pub fn parse(text: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        let mut result = Self {
            keep: vec![],
            remove: vec![],
        };
        for group in value.as_array().context("Invalid retention response")? {
            for (key, target) in [("keep", &mut result.keep), ("remove", &mut result.remove)] {
                if let Some(items) = group.get(key).filter(|v| !v.is_null()) {
                    for item in items
                        .as_array()
                        .context("Invalid retention snapshot list")?
                    {
                        let id = item
                            .get("id")
                            .and_then(|v| v.as_str())
                            .context("Snapshot ID missing from preview")?;
                        ensure!(
                            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                            "Invalid snapshot ID in retention preview"
                        );
                        target.push(id.into());
                    }
                }
            }
        }
        result.keep.sort();
        result.keep.dedup();
        result.remove.sort();
        result.remove.dedup();
        ensure!(
            !result.remove.iter().any(|id| result.keep.contains(id)),
            "Retention preview contains conflicting decisions"
        );
        Ok(result)
    }
    pub fn description(&self) -> String {
        format!(
            "Keep {} snapshots; remove {} snapshots.\n{}",
            self.keep.len(),
            self.remove.len(),
            self.remove
                .iter()
                .map(|id| format!("Remove: {id}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }
    pub fn validate_apply(&self) -> Result<()> {
        ensure!(
            !self.keep.is_empty(),
            "Refusing a retention operation with no kept snapshots"
        );
        ensure!(
            !self.remove.is_empty(),
            "No snapshots are selected for removal"
        );
        for id in self.keep.iter().chain(&self.remove) {
            ensure!(
                id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                "Retention requires full snapshot IDs"
            );
        }
        let mut ids = std::collections::HashSet::new();
        ensure!(
            self.keep
                .iter()
                .chain(&self.remove)
                .all(|id| ids.insert(id)),
            "Retention preview contains duplicate or conflicting snapshot IDs; generate a new preview"
        );
        Ok(())
    }
}
/// No retrospective replay: called only for a newly persisted successful backup.
pub fn automatic_followup(
    job: &crate::jobs::Job,
    snapshot: &str,
    plans: &[crate::plans::Plan],
    plans_path: std::path::PathBuf,
) -> Option<crate::jobs::Task> {
    use crate::jobs::{State, Task};
    if job.state != State::Succeeded
        || !(8..=64).contains(&snapshot.len())
        || !snapshot.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let Task::Backup { tag: Some(tag), .. } = &job.task else {
        return None;
    };
    let plan = plans
        .iter()
        .find(|p| p.tag() == *tag && p.provider_id == job.provider_id && p.config == job.config)?;
    let authorization = plan.automatic_retention.as_ref()?;
    if authorization.policy != plan.retention {
        return None;
    }
    Some(Task::AutomaticRetention {
        plan_id: plan.id.clone(),
        plans_path,
        authorization: authorization.clone(),
        snapshot: snapshot.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_missing_or_conflicting_ids() {
        assert!(Preview::parse("[{\"remove\":[{}]}]").is_err());
        let id = "a".repeat(64);
        let text = format!("[{{\"keep\":[{{\"id\":\"{id}\"}}],\"remove\":[{{\"id\":\"{id}\"}}]}}]");
        assert!(Preview::parse(&text).is_err());
        let mut preview = Preview {
            keep: vec![id.clone()],
            remove: vec!["b".repeat(64)],
        };
        assert!(preview.validate_apply().is_ok());
        preview.remove.push(id);
        assert!(preview.validate_apply().is_err());
        preview.remove = vec!["b".repeat(64), "b".repeat(64)];
        assert!(preview.validate_apply().is_err());
    }
}
