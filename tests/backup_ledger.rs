use std::path::{Path, PathBuf};
use tdrive::backup_ledger::*;

fn temp_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tdrive-ledger-test-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn scope() -> BackupScope {
    BackupScope {
        account_id: "acct".into(),
        drive_id: 42,
    }
}

fn source(id: &str, root: &Path) -> BackupSource {
    BackupSource {
        id: id.into(),
        kind: "folder".into(),
        root: root.to_path_buf(),
        name: "Camera".into(),
        enabled: true,
        added_at: 1,
        scan_cursor: String::new(),
        scan_complete: false,
    }
}

fn asset(rel: &str, version: &str, size: i64) -> BackupAsset {
    BackupAsset {
        asset_id: rel.into(),
        version: version.into(),
        path: PathBuf::from(format!("/photos/{rel}")),
        name: rel.rsplit('/').next().unwrap().into(),
        media_type: if rel.ends_with(".mov") {
            "video"
        } else {
            "photo"
        }
        .into(),
        resource_id: String::new(),
        modified_at: 10,
        captured_at: 0,
        rel_dir: rel
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default(),
        size,
    }
}

fn open_test_ledger() -> (BackupLedger, PathBuf) {
    let path = temp_path("photo-backup.jsonl");
    let mut ledger = BackupLedger::open(&path, scope()).unwrap();
    ledger
        .upsert_source(source("src", Path::new("/photos")))
        .unwrap();
    (ledger, path)
}

#[test]
fn ledger_round_trips_settings_sources_jobs_and_pause() {
    let (mut ledger, path) = open_test_ledger();
    let mut settings = BackupSettings::scoped_default();
    settings.destination_parent_id = "d:root".into();
    ledger.put_settings(settings).unwrap();
    let n = ledger
        .enqueue_assets("src", &[asset("a.jpg", "10:1", 10)], 100)
        .unwrap();
    assert_eq!(n, 1);
    ledger.set_manual_paused(true).unwrap();
    drop(ledger);

    let ledger = BackupLedger::open(&path, scope()).unwrap();
    assert_eq!(ledger.settings().destination_parent_id, "d:root");
    assert!(ledger.settings().manual_paused);
    assert!(ledger.settings().encrypt);
    assert_eq!(ledger.list_sources().len(), 1);
    assert_eq!(ledger.status().pending, 1);
}

#[test]
fn compaction_preserves_exact_state() {
    let (mut ledger, path) = open_test_ledger();
    for i in 0..20 {
        ledger
            .enqueue_assets("src", &[asset(&format!("{i}.jpg"), "10:1", 10)], 100 + i)
            .unwrap();
    }
    let before = ledger.status();
    ledger.compact().unwrap();
    drop(ledger);
    let ledger = BackupLedger::open(&path, scope()).unwrap();
    assert_eq!(ledger.status(), before);
    assert_eq!(ledger.jobs().len(), 20);
}

#[test]
fn discovery_deduplicates_same_version_and_supersedes_unfinished_versions() {
    let (mut ledger, _path) = open_test_ledger();
    let a = asset("a.jpg", "10:1", 10);
    assert_eq!(ledger.enqueue_assets("src", &[a.clone()], 1).unwrap(), 1);
    assert_eq!(ledger.enqueue_assets("src", &[a], 2).unwrap(), 0);
    assert_eq!(ledger.jobs().len(), 1);

    let newer = asset("a.jpg", "11:2", 11);
    assert_eq!(ledger.enqueue_assets("src", &[newer], 3).unwrap(), 1);
    assert_eq!(ledger.jobs().len(), 1);
    assert_eq!(ledger.jobs()[0].version, "11:2");
}

#[test]
fn completed_receipt_suppresses_discovery_of_same_version_only() {
    let (mut ledger, _path) = open_test_ledger();
    ledger
        .enqueue_assets("src", &[asset("a.jpg", "10:1", 10)], 1)
        .unwrap();
    let job = ledger.claim_next(2).unwrap().unwrap();
    ledger.complete_job(&job.key, 99, 3).unwrap();
    assert_eq!(
        ledger
            .enqueue_assets("src", &[asset("a.jpg", "10:1", 10)], 4)
            .unwrap(),
        0
    );
    assert_eq!(
        ledger
            .enqueue_assets("src", &[asset("a.jpg", "10:2", 10)], 5)
            .unwrap(),
        1
    );
    assert_eq!(ledger.jobs().len(), 2);
    assert_eq!(ledger.job(&job.key).unwrap().remote_file_id, "f:99");
}

#[test]
fn backoff_is_exponential_and_pauses_after_default_attempts() {
    let (mut ledger, _path) = open_test_ledger();
    ledger
        .enqueue_assets("src", &[asset("a.jpg", "10:1", 10)], 1)
        .unwrap();
    let job = ledger.claim_next(2).unwrap().unwrap();
    let mut now = 100;
    for attempt in 1..=8 {
        let status = ledger
            .fail_job_with_policy(&job.key, "boom", now, 8, 60)
            .unwrap();
        let stored = ledger.job(&job.key).unwrap();
        assert_eq!(stored.attempts, attempt);
        if attempt < 8 {
            assert_eq!(status, BackupJobStatus::Error);
            assert_eq!(stored.next_attempt_at, now + 60 * (1i64 << (attempt - 1)));
            now = stored.next_attempt_at;
            let next = ledger.claim_next(now).unwrap().unwrap();
            assert_eq!(next.key, job.key);
        } else {
            assert_eq!(status, BackupJobStatus::Paused);
        }
    }
    assert_eq!(
        ledger.job(&job.key).unwrap().status,
        BackupJobStatus::Paused
    );
    assert!(ledger.claim_next(now + 999_999).unwrap().is_none());
}

#[test]
fn retry_resets_error_paused_and_missing_jobs() {
    let (mut ledger, _path) = open_test_ledger();
    ledger
        .enqueue_assets("src", &[asset("a.jpg", "10:1", 10)], 1)
        .unwrap();
    let job = ledger.claim_next(2).unwrap().unwrap();
    ledger.hold_uncertain_job(&job.key, "uncertain", 3).unwrap();
    assert_eq!(ledger.status().paused, 1);
    assert_eq!(ledger.retry_errors(4).unwrap(), 1);
    let stored = ledger.job(&job.key).unwrap();
    assert_eq!(stored.status, BackupJobStatus::Pending);
    assert_eq!(stored.attempts, 0);
    assert!(stored.last_error.is_empty());
}

#[test]
fn recovery_holds_interrupted_uploading_rows() {
    let (mut ledger, path) = open_test_ledger();
    ledger
        .enqueue_assets("src", &[asset("a.jpg", "10:1", 10)], 1)
        .unwrap();
    let job = ledger.claim_next(2).unwrap().unwrap();
    drop(ledger);
    let mut ledger = BackupLedger::open(&path, scope()).unwrap();
    assert_eq!(ledger.recover_interrupted(3).unwrap(), 1);
    assert_eq!(
        ledger.job(&job.key).unwrap().status,
        BackupJobStatus::Paused
    );
}

#[test]
fn receipt_reconciliation_marks_gone_restores_and_uses_cursor() {
    let (mut ledger, _path) = open_test_ledger();
    for i in 0..3 {
        ledger
            .enqueue_assets("src", &[asset(&format!("{i}.jpg"), "10:1", 10)], i)
            .unwrap();
        let job = ledger.claim_next(10).unwrap().unwrap();
        ledger.complete_job(&job.key, 100 + i, 11).unwrap();
    }
    let sweep = ledger
        .reconcile_receipts(
            |id| {
                if id == 101 {
                    ReceiptPresence::Gone
                } else {
                    ReceiptPresence::Present
                }
            },
            2,
            20,
        )
        .unwrap();
    assert_eq!(sweep.examined, 2);
    assert_eq!(sweep.gone, 1);
    assert!(!sweep.complete);
    assert_eq!(ledger.status().missing, 1);

    let sweep = ledger
        .reconcile_receipts(|_| ReceiptPresence::Present, 2, 21)
        .unwrap();
    assert!(sweep.complete);
    assert_eq!(sweep.restored, 0);

    // Restoration is picked up on the next full cycle after the durable
    // cursor rewinds; it never re-uploads or loses the receipt meanwhile.
    let sweep = ledger
        .reconcile_receipts(|_| ReceiptPresence::Present, 10, 22)
        .unwrap();
    assert_eq!(sweep.restored, 1);
    assert_eq!(ledger.status().complete, 3);
}

#[test]
fn projection_unknown_defers_receipt_decisions() {
    let (mut ledger, _path) = open_test_ledger();
    ledger
        .enqueue_assets("src", &[asset("a.jpg", "10:1", 10)], 1)
        .unwrap();
    let job = ledger.claim_next(2).unwrap().unwrap();
    ledger.complete_job(&job.key, 100, 3).unwrap();
    let sweep = ledger
        .reconcile_receipts(|_| ReceiptPresence::Unknown, 10, 4)
        .unwrap();
    assert_eq!(sweep.gone, 0);
    assert_eq!(ledger.status().complete, 1);
}

#[test]
fn discovery_requeues_missing_assets_on_next_scan() {
    let (mut ledger, _path) = open_test_ledger();
    let a = asset("a.jpg", "10:1", 10);
    ledger.enqueue_assets("src", &[a.clone()], 1).unwrap();
    let job = ledger.claim_next(2).unwrap().unwrap();
    ledger.complete_job(&job.key, 100, 3).unwrap();
    ledger
        .reconcile_receipts(|_| ReceiptPresence::Gone, 10, 4)
        .unwrap();
    assert_eq!(
        ledger.job(&job.key).unwrap().status,
        BackupJobStatus::Missing
    );
    ledger.enqueue_assets("src", &[a], 5).unwrap();
    assert_eq!(
        ledger.job(&job.key).unwrap().status,
        BackupJobStatus::Pending
    );
}

#[test]
fn removing_source_keeps_completed_receipts_and_drops_unfinished() {
    let (mut ledger, _path) = open_test_ledger();
    ledger
        .enqueue_assets(
            "src",
            &[
                asset("a.jpg", "10:1", 10),
                asset("b.jpg", "10:1", 10),
                asset("c.jpg", "10:1", 10),
            ],
            1,
        )
        .unwrap();
    let job = ledger.claim_next(2).unwrap().unwrap();
    ledger.complete_job(&job.key, 100, 3).unwrap();
    let uploading = ledger.claim_next(3).unwrap().unwrap();
    assert_eq!(uploading.status, BackupJobStatus::Uploading);
    ledger.remove_source("src").unwrap();
    assert!(ledger.list_sources().is_empty());
    assert_eq!(ledger.jobs().len(), 1);
    assert_eq!(ledger.status().complete, 1);
}

#[test]
fn oversize_assets_are_rejected_with_visible_error_state() {
    let (mut ledger, _path) = open_test_ledger();
    ledger
        .enqueue_assets(
            "src",
            &[asset("huge.mov", "10:1", BACKUP_MAX_FILE_BYTES + 1)],
            1,
        )
        .unwrap();
    let job = ledger.jobs()[0];
    assert_eq!(job.status, BackupJobStatus::Error);
    assert_eq!(job.last_error, OVERSIZE_REASON);
    assert!(ledger.claim_next(2).unwrap().is_none());
}

#[test]
fn scan_checkpoint_round_trip_and_stale_rejection() {
    let (mut ledger, _path) = open_test_ledger();
    ledger
        .commit_scan_checkpoint("src", "", "cursor-1", false)
        .unwrap();
    assert!(
        ledger
            .commit_scan_checkpoint("src", "", "cursor-2", false)
            .is_err()
    );
    ledger
        .commit_scan_checkpoint("src", "cursor-1", "", true)
        .unwrap();
    assert!(ledger.source("src").unwrap().scan_complete);
}

#[test]
fn malformed_tail_is_ignored() {
    let (mut ledger, path) = open_test_ledger();
    ledger
        .enqueue_assets("src", &[asset("a.jpg", "10:1", 10)], 1)
        .unwrap();
    std::fs::write(
        &path,
        format!("{}\n{{bad", std::fs::read_to_string(&path).unwrap()),
    )
    .unwrap();
    assert_eq!(BackupLedger::open(&path, scope()).unwrap().jobs().len(), 1);
}

#[test]
fn sanitize_folder_components() {
    assert_eq!(sanitize_folder_component("  Summer/2024  "), "Summer 2024");
    assert_eq!(sanitize_folder_component(".."), "folder");
    assert_eq!(sanitize_rel_dir("a/b/../c\\d"), vec!["a", "b", "c", "d"]);
}

#[test]
fn scope_mismatch_is_rejected() {
    let path = temp_path("photo-backup.jsonl");
    BackupLedger::open(&path, scope()).unwrap();
    let other = BackupScope {
        account_id: "other".into(),
        drive_id: 42,
    };
    assert!(BackupLedger::open(&path, other).is_err());
}
