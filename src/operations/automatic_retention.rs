//! Freshly scoped, explicitly authorized cleanup after a persisted successful backup.
use super::*;

fn authorized(
    runtime: &Runtime<'_>,
    plan_id: &str,
    path: &Path,
    authorization: &crate::plans::AutomaticRetention,
) -> Result<()> {
    let plans = crate::plans::Plans::load(path)?;
    let plan = plans
        .items
        .iter()
        .find(|p| p.id == plan_id)
        .context("Plan was removed; automatic retention stopped")?;
    ensure!(
        plan.config == *runtime.config
            && plan.automatic_retention.as_ref() == Some(authorization)
            && plan.retention == authorization.policy,
        "Plan, repository or retention authorization changed; automatic retention stopped"
    );
    Ok(())
}
fn validate_scope(
    preview: &crate::retention::Preview,
    snapshots: &[Snapshot],
    tag: &str,
    protected: &str,
) -> Result<()> {
    ensure!(
        (8..=64).contains(&protected.len()) && protected.bytes().all(|b| b.is_ascii_hexdigit()),
        "A valid successful snapshot ID is required; nothing was deleted"
    );
    preview.validate_apply()?;
    let matches: Vec<_> = snapshots
        .iter()
        .filter(|s| s.id.starts_with(protected))
        .collect();
    ensure!(
        matches.len() == 1,
        "The successful backup could not be identified uniquely; nothing was deleted"
    );
    ensure!(
        preview.keep.contains(&matches[0].id),
        "Retention would not keep the successful backup; nothing was deleted"
    );
    for id in preview.keep.iter().chain(&preview.remove) {
        let snapshot = snapshots
            .iter()
            .find(|s| s.id == *id)
            .context("Snapshot list changed; nothing was deleted")?;
        ensure!(
            snapshot.tags.iter().any(|t| t == tag)
                && !snapshot
                    .tags
                    .iter()
                    .any(|t| t.starts_with("vaultbox-plan-") && t != tag),
            "A snapshot has missing or shared plan tags; automatic retention stopped"
        );
    }
    Ok(())
}
pub(super) fn execute(
    runtime: &Runtime<'_>,
    cancel: &AtomicBool,
    plan_id: &str,
    plans_path: &Path,
    authorization: &crate::plans::AutomaticRetention,
    protected: &str,
    notify: Arc<impl Fn(Update) + Send + Sync + 'static>,
) -> Result<Output> {
    authorized(runtime, plan_id, plans_path, authorization)?;
    let tag = format!("vaultbox-plan-{plan_id}");
    let preview = retention_preview(runtime, cancel, &tag, &authorization.policy)?;
    if preview.remove.is_empty() {
        return Ok(Output::Completed(
            "Automatic retention: no snapshots need removal. No prune was run.".into(),
        ));
    }
    let capture = |cmd: &mut Command| process::capture(cmd, Duration::from_secs(180), cancel);
    let snapshots: Vec<Snapshot> = serde_json::from_str(&capture(runtime.restic().args([
        "--json",
        "snapshots",
        "--tag",
        &tag,
    ]))?)?;
    validate_scope(&preview, &snapshots, &tag, protected)?;
    notify(Update::Log(format!(
        "Automatic retention for {tag}: {}",
        preview.description()
    )));
    let run = |cmd: &mut Command| {
        let notify = notify.clone();
        process::run(cmd, Duration::from_secs(86400), cancel, move |line| {
            notify(Update::Log(line))
        })
    };
    let browsing_mounted = || -> Result<bool> {
        Ok(runtime.config.backup_mount.try_exists()?
            && vaultbox::mounted(&runtime.config.backup_mount)?)
    };
    if browsing_mounted()? {
        run(Command::new("fusermount")
            .arg("-u")
            .arg(&runtime.config.backup_mount))?;
    }
    ensure!(
        !browsing_mounted()?,
        "Snapshot browsing is still mounted; automatic retention stopped"
    );
    authorized(runtime, plan_id, plans_path, authorization)?;
    let current = retention_preview(runtime, cancel, &tag, &authorization.policy)?;
    ensure!(
        current == preview,
        "Retention decisions changed; nothing was deleted. Cleanup will be considered after a later successful backup"
    );
    let snapshots: Vec<Snapshot> = serde_json::from_str(&capture(runtime.restic().args([
        "--json",
        "snapshots",
        "--tag",
        &tag,
    ]))?)?;
    validate_scope(&current, &snapshots, &tag, protected)?;
    run(runtime.restic().args(["--retry-lock", "15s", "forget"]).args(&current.remove))
        .context("Automatic snapshot expiration did not complete; prune was not started. Inspect snapshots before further cleanup")?;
    if authorization.prune {
        authorized(runtime, plan_id, plans_path, authorization)
            .context("Snapshots were expired, but authorization changed before prune")?;
        run(runtime.restic().args(["--retry-lock", "15s", "prune"]))
            .context("Snapshots were expired, but reclaiming space failed. Backup remains saved; inspect the repository before maintenance")?;
    }
    Ok(Output::Completed(format!(
        "Automatic retention removed {} snapshots for this plan; protected the successful backup. {}",
        current.remove.len(),
        if authorization.prune {
            "Prune reclaimed unreferenced repository data."
        } else {
            "Prune is off: space is reclaimed only by later repository maintenance."
        }
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(id: &str, tags: &[&str]) -> Snapshot {
        serde_json::from_value(
            serde_json::json!({"id":id,"time":"2026-01-01T00:00:00Z","tags":tags}),
        )
        .unwrap()
    }

    #[test]
    fn automatic_retention_rejects_unprotected_ambiguous_and_shared_snapshots() {
        let tag = "vaultbox-plan-fixture";
        let kept = "a".repeat(64);
        let removed = "b".repeat(64);
        let preview = crate::retention::Preview {
            keep: vec![kept.clone()],
            remove: vec![removed.clone()],
        };
        let mut snapshots = vec![snapshot(&kept, &[tag]), snapshot(&removed, &[tag])];
        assert!(validate_scope(&preview, &snapshots, tag, &kept[..8]).is_ok());
        for invalid in ["", "aaaaaaa", "not-hex!", &removed, &"c".repeat(64)] {
            assert!(validate_scope(&preview, &snapshots, tag, invalid).is_err());
        }
        snapshots[1].tags.push("vaultbox-plan-another".into());
        assert!(validate_scope(&preview, &snapshots, tag, &kept).is_err());
        snapshots[1].tags.clear();
        assert!(validate_scope(&preview, &snapshots, tag, &kept).is_err());
        snapshots.pop();
        assert!(validate_scope(&preview, &snapshots, tag, &kept).is_err());
        snapshots.push(snapshot(&format!("{}b", "a".repeat(63)), &[tag]));
        assert!(validate_scope(&preview, &snapshots, tag, &kept[..8]).is_err());
    }

    #[test]
    fn automatic_retention_real_repository_preserves_new_backup_and_other_plans() {
        let d = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(d.path());
        config.repository = d.path().join("repository").display().to_string();
        config.password_file = None;
        let runtime = Runtime {
            config: &config,
            password: "isolated-retention-test-password",
            rclone_config: None,
        };
        let cancel = AtomicBool::new(false);
        let capture =
            |cmd: &mut Command| process::capture(cmd, Duration::from_secs(60), &cancel).unwrap();
        capture(runtime.restic().arg("init"));
        let source = d.path().join("source");
        fs::create_dir(&source).unwrap();
        let policy = crate::plans::Retention {
            last: 1,
            daily: 0,
            weekly: 0,
            monthly: 0,
        };
        let authorization = crate::plans::AutomaticRetention {
            policy: policy.clone(),
            prune: true,
        };
        let plan: crate::plans::Plan = serde_json::from_value(serde_json::json!({
            "id":"fixture", "name":"Test plan", "provider_id":"test", "config":config,
            "folders":[source], "interval_hours":24, "enabled":false, "next_due":0,
            "retention":policy, "automatic_retention":authorization
        }))
        .unwrap();
        let path = d.path().join("plans.json");
        let mut plans = crate::plans::Plans::load(&path).unwrap();
        plans.items.push(plan.clone());
        plans.save(&path).unwrap();
        let tag = plan.tag();
        let backup = |time: &str, tags: &str, content: &str| {
            fs::write(source.join("file.txt"), content).unwrap();
            capture(
                runtime
                    .restic()
                    .args(["backup", "--time", time, "--tag", tags])
                    .arg(&source),
            );
        };
        backup("2026-01-01 01:00:00", &tag, "old plan data");
        backup(
            "2026-01-02 01:00:00",
            "vaultbox-plan-other",
            "other plan data",
        );
        backup("2026-01-03 01:00:00", &tag, "new plan data");
        let catalog = || -> Vec<Snapshot> {
            serde_json::from_str(&capture(runtime.restic().args(["snapshots", "--json"]))).unwrap()
        };
        let before = catalog();
        assert_eq!(before.len(), 3);
        let latest = before
            .iter()
            .find(|s| s.time.starts_with("2026-01-03"))
            .unwrap()
            .id
            .clone();
        let other = before
            .iter()
            .find(|s| s.tags.contains(&"vaultbox-plan-other".into()))
            .unwrap()
            .id
            .clone();
        // Revocation and changed repository config fail before any deletion.
        plans.items[0].automatic_retention = None;
        plans.save(&path).unwrap();
        assert!(
            execute(
                &runtime,
                &cancel,
                &plan.id,
                &path,
                &authorization,
                &latest,
                Arc::new(|_| {})
            )
            .is_err()
        );
        assert_eq!(catalog().len(), 3);
        plans.items[0].automatic_retention = Some(authorization.clone());
        plans.save(&path).unwrap();
        let mut changed_config = config.clone();
        changed_config.repository.push_str("-other");
        assert!(
            authorized(
                &Runtime {
                    config: &changed_config,
                    password: "",
                    rclone_config: None
                },
                &plan.id,
                &path,
                &authorization
            )
            .is_err()
        );
        // Shared tags must not allow this plan to remove another plan's recovery point.
        let old = before
            .iter()
            .find(|s| s.time.starts_with("2026-01-01"))
            .unwrap()
            .id
            .clone();
        capture(
            runtime
                .restic()
                .args(["tag", "--add", "vaultbox-plan-other", &old]),
        );
        assert!(
            execute(
                &runtime,
                &cancel,
                &plan.id,
                &path,
                &authorization,
                &latest,
                Arc::new(|_| {})
            )
            .is_err()
        );
        assert_eq!(catalog().len(), 3);
        let shared = catalog()
            .into_iter()
            .find(|s| s.tags.len() == 2)
            .unwrap()
            .id;
        capture(
            runtime
                .restic()
                .args(["tag", "--remove", "vaultbox-plan-other", &shared]),
        );
        execute(
            &runtime,
            &cancel,
            &plan.id,
            &path,
            &authorization,
            &latest[..8],
            Arc::new(|_| {}),
        )
        .unwrap();
        let after = catalog();
        assert_eq!(after.len(), 2);
        assert!(after.iter().any(|s| s.id == latest));
        assert!(after.iter().any(|s| s.id == other));
        capture(runtime.restic().args(["check", "--read-data"]));
        for (id, expected) in [(latest, "new plan data"), (other, "other plan data")] {
            let restored = capture(
                runtime
                    .restic()
                    .arg("dump")
                    .arg(id)
                    .arg(source.join("file.txt")),
            );
            assert_eq!(restored.trim(), expected);
        }
    }
}
