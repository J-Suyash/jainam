#![cfg(all(target_os = "linux", target_env = "gnu"))]

#[path = "invoice_support/mod.rs"]
#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use jainam_inventory::invoice::{
    archive::{ArchiveNamespace, ArchiveStage, ArchiveStore, RecoveryState, prepare_sample},
    presentation::PresentationOverrides,
    requests::{RequestGate, RequestKey},
    settings::{LogoChoice, SettingsSnapshot, SettingsStore, ShopSettings},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use support::{Fixture, snapshot};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root =
            PathBuf::from("/tmp/opencode").join(format!("jainam-invoice-b-{}", Uuid::new_v4()));
        fs::DirBuilder::new().create(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        Self(root)
    }
    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn shop() -> ShopSettings {
    ShopSettings {
        display_name: "Synthetic shop".into(),
        legal_name: "Synthetic legal identity".into(),
        address: vec!["Synthetic address".into()],
        contact: "9000000001".into(),
        logo: LogoChoice::ReviewedKitV1,
        ..ShopSettings::default()
    }
}

fn settings(root: &Path) -> (SettingsStore, SettingsSnapshot) {
    let store = SettingsStore::create(root).unwrap();
    let snapshot = store.save(0, shop()).unwrap();
    (store, snapshot)
}

fn namespace() -> ArchiveNamespace {
    ArchiveNamespace::new(Uuid::new_v4()).unwrap()
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
fn settings_require_explicit_hash_confirmation_and_edits_always_clear_it() {
    let scratch = Scratch::new();
    let (store, original) = settings(&scratch.join("settings"));
    assert_eq!(original.version(), 1);
    assert!(!original.is_confirmed().unwrap());
    assert!(store.confirm(1, &"0".repeat(64)).is_err());
    assert!(store.confirm(0, original.content_hash()).is_err());
    let confirmed = store.confirm(1, original.content_hash()).unwrap();
    assert_eq!(confirmed.version(), 2);
    assert!(confirmed.is_confirmed().unwrap());
    assert_eq!(confirmed.content_hash(), original.content_hash());
    assert_ne!(confirmed.record_hash(), original.record_hash());
    assert!(store.save(1, shop()).is_err());
    let same_content_edit = store.save(2, shop()).unwrap();
    assert!(!same_content_edit.is_confirmed().unwrap());
    let mut changed = shop();
    changed.logo = LogoChoice::None;
    let edited = store.save(3, changed).unwrap();
    assert_ne!(edited.content_hash(), original.content_hash());
    assert!(store.confirm(4, original.content_hash()).is_err());
    assert!(
        !store
            .load_latest()
            .unwrap()
            .unwrap()
            .is_confirmed()
            .unwrap()
    );
}

#[test]
fn blank_identity_is_not_confirmed_and_no_legacy_terms_or_gstin_are_invented() {
    let scratch = Scratch::new();
    let store = SettingsStore::create(&scratch.join("settings")).unwrap();
    let blank = store.save(0, ShopSettings::default()).unwrap();
    assert!(!blank.is_confirmed().unwrap());
    assert!(store.confirm(1, blank.content_hash()).is_err());
    assert!(blank.content().terms.is_empty());
    assert!(blank.content().gstin.is_empty());
    assert_eq!(blank.content().logo, LogoChoice::None);
    assert!(blank.content().logo.frozen_bytes().unwrap().is_none());
    assert_eq!(
        sha(LogoChoice::ReviewedKitV1.frozen_bytes().unwrap().unwrap()),
        LogoChoice::ReviewedKitV1.sha256().unwrap()
    );
}

#[test]
fn settings_content_confirmation_history_and_unknown_fields_fail_closed() {
    for field in [
        "content",
        "content_sha256",
        "confirmation",
        "record_sha256",
        "predecessor_sha256",
    ] {
        let scratch = Scratch::new();
        let (store, original) = settings(&scratch.join("settings"));
        let confirmed = store.confirm(1, original.content_hash()).unwrap();
        let path = scratch.join("settings/versions/v00000002.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        match field {
            "content" => record["body"]["content"]["legal_name"] = "Changed".into(),
            "content_sha256" => record["body"][field] = "0".repeat(64).into(),
            "confirmation" => record["body"][field]["confirmed_version"] = 1.into(),
            "predecessor_sha256" => record["body"][field] = "0".repeat(64).into(),
            "record_sha256" => record[field] = "0".repeat(64).into(),
            _ => unreachable!(),
        }
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(store.load_latest().is_err(), "accepted {field}");
        assert!(store.save(2, shop()).is_err());
        // An earlier detached snapshot still validates, not silently replaced.
        assert!(confirmed.is_confirmed().unwrap());
    }
    let scratch = Scratch::new();
    let (store, _) = settings(&scratch.join("settings"));
    fs::rename(
        scratch.join("settings/versions/v00000001.json"),
        scratch.join("settings/versions/v00000002.json"),
    )
    .unwrap();
    assert!(store.load_latest().is_err());
    assert!(
        serde_json::from_value::<ShopSettings>(serde_json::json!({"confirmed": true})).is_err()
    );
}

#[test]
fn settings_are_private_and_refuse_symlink_hardlink_and_oversized_records() {
    for kind in ["symlink", "hardlink", "oversize", "public"] {
        let scratch = Scratch::new();
        let (store, _) = settings(&scratch.join("settings"));
        let path = scratch.join("settings/versions/v00000001.json");
        match kind {
            "symlink" => {
                fs::rename(&path, scratch.join("moved")).unwrap();
                symlink(scratch.join("moved"), &path).unwrap();
            }
            "hardlink" => fs::hard_link(&path, scratch.join("second-link")).unwrap(),
            "oversize" => fs::write(&path, vec![b'x'; 32 * 1024 + 1]).unwrap(),
            "public" => fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap(),
            _ => unreachable!(),
        }
        assert!(store.load_latest().is_err(), "accepted {kind}");
    }
    let scratch = Scratch::new();
    let (store, _) = settings(&scratch.join("settings"));
    drop(store);
    symlink(scratch.join("settings"), scratch.join("linked-root")).unwrap();
    assert!(SettingsStore::open(&scratch.join("linked-root")).is_err());
    symlink(&scratch.0, scratch.join("ancestor-link")).unwrap();
    assert!(SettingsStore::open(&scratch.join("ancestor-link/settings")).is_err());
    assert!(SettingsStore::open(Path::new("relative/settings")).is_err());
    assert!(SettingsStore::create(&scratch.join("settings")).is_err());
    let scratch = Scratch::new();
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(SettingsStore::create(&scratch.join("settings")).is_err());
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn preexisting_empty_prepared_destination_is_not_replaced_or_claimed_valid() {
    let scratch = Scratch::new();
    let (_, settings) = settings(&scratch.join("settings"));
    let ns = namespace();
    let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
    let mut f = Fixture::new();
    f.complete();
    let prepared =
        prepare_sample(ns, &f.facts(None).unwrap(), &settings, &Default::default()).unwrap();
    let destination = scratch
        .join("archives/prepared")
        .join(prepared.reference().archive_id());
    fs::create_dir(&destination).unwrap();
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(store.publish_prepared(&prepared).is_err());
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    assert!(store.verify_prepared(&prepared.reference()).is_err());
}

#[test]
fn archive_root_and_pending_symlinks_are_refused_without_following_them() {
    let scratch = Scratch::new();
    let ns = namespace();
    let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
    symlink(scratch.join("archives"), scratch.join("linked")).unwrap();
    assert!(ArchiveStore::open(&scratch.join("linked"), ns).is_err());
    let name = Uuid::new_v4().to_string();
    let pending = scratch.join("archives/pending").join(&name);
    symlink(&scratch.0, &pending).unwrap();
    let entries = store.recover().unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry.name == format!("pending/{name}")
                && entry.state == RecoveryState::Invalid)
    );
    assert!(
        fs::symlink_metadata(&pending)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    fs::rename(
        scratch.join("archives/pending"),
        scratch.join("moved-pending"),
    )
    .unwrap();
    symlink(
        scratch.join("moved-pending"),
        scratch.join("archives/pending"),
    )
    .unwrap();
    assert!(store.recover().is_err());
}

#[test]
fn finite_directory_budgets_fail_closed_without_deleting_or_claiming_readiness() {
    let scratch = Scratch::new();
    let (_, settings) = settings(&scratch.join("settings"));
    let ns = namespace();
    let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
    for _ in 0..64 {
        let pending = scratch
            .join("archives/pending")
            .join(Uuid::new_v4().to_string());
        fs::create_dir(&pending).unwrap();
        fs::set_permissions(&pending, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut f = Fixture::new();
    f.complete();
    let prepared =
        prepare_sample(ns, &f.facts(None).unwrap(), &settings, &Default::default()).unwrap();
    assert!(store.publish_prepared(&prepared).is_err());
    assert_eq!(store.recover().unwrap().len(), 64);
    assert_eq!(
        fs::read_dir(scratch.join("archives/prepared"))
            .unwrap()
            .count(),
        0
    );
    let extra = scratch
        .join("archives/pending")
        .join(Uuid::new_v4().to_string());
    fs::create_dir(&extra).unwrap();
    fs::set_permissions(&extra, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(store.recover().is_err());
    assert_eq!(
        fs::read_dir(scratch.join("archives/pending"))
            .unwrap()
            .count(),
        65
    );
}

#[test]
fn settings_and_presentation_text_bounds_and_bidi_controls_are_shared() {
    let scratch = Scratch::new();
    let (store, _) = settings(&scratch.join("settings"));
    for control in [
        '\u{061c}', '\u{200e}', '\u{200f}', '\u{202e}', '\u{2066}', '\0',
    ] {
        let mut invalid = shop();
        invalid.terms = vec![format!("terms{control}bad")];
        assert!(store.save(1, invalid).is_err());
        let override_ = PresentationOverrides {
            notes: vec![format!("note{control}bad")],
            ..Default::default()
        };
        assert!(override_.validate().is_err());
    }
    let mut invalid = shop();
    invalid.address = vec!["x".repeat(81)];
    assert!(store.save(1, invalid).is_err());
    let mut invalid = shop();
    invalid.terms = vec!["term".into(); 9];
    assert!(store.save(1, invalid).is_err());
    let override_ = PresentationOverrides {
        notes: vec!["note".into(); 5],
        ..Default::default()
    };
    assert!(override_.validate().is_err());
}

#[test]
fn only_explicit_nonfinancial_presentation_fields_can_be_deserialized() {
    let original = serde_json::to_value(PresentationOverrides::default()).unwrap();
    for field in [
        "rate",
        "amount",
        "quantity",
        "gstin",
        "customer_gstin",
        "date",
        "number",
        "item_id",
        "payments",
        "paid",
        "seller",
        "logo",
        "sample",
    ] {
        let mut invalid = original.clone();
        invalid[field] = "override".into();
        assert!(
            serde_json::from_value::<PresentationOverrides>(invalid).is_err(),
            "accepted {field}"
        );
    }
}

#[test]
fn prepared_sample_freezes_exact_bytes_and_never_becomes_issued_or_render_ready() {
    let scratch = Scratch::new();
    let (settings_store, first) = settings(&scratch.join("settings"));
    let confirmed = settings_store.confirm(1, first.content_hash()).unwrap();
    let ns = namespace();
    let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
    let mut f = Fixture::new();
    f.complete();
    let before = snapshot(&f.database);
    let facts = f.facts(None).unwrap();
    let presentation = PresentationOverrides {
        customer_name: Some("Literal #panic(\"not code\")".into()),
        customer_address: Some(vec!["Override address".into()]),
        customer_contact: Some("9000000002".into()),
        terms: Some(vec!["Explicit presentation terms".into()]),
        notes: vec!["Nonfinancial note".into()],
        show_mrp: Some(false),
    };
    let prepared = prepare_sample(ns, &facts, &confirmed, &presentation).unwrap();
    assert_eq!(prepared.manifest().stage(), ArchiveStage::PreparedSample);
    let reference = store.publish_prepared(&prepared).unwrap();
    let verified = store.verify_prepared(&reference).unwrap();
    let old_bytes: BTreeMap<_, _> = verified
        .manifest()
        .files()
        .keys()
        .map(|key| (key.clone(), verified.file_bytes(key).unwrap().to_vec()))
        .collect();
    let invoice: Value =
        serde_json::from_slice(verified.file_bytes("invoice.json").unwrap()).unwrap();
    assert_eq!(invoice["sample"], true);
    assert_eq!(invoice["copy-label"], "SAMPLE — NOT FOR ISSUE");
    assert!(
        invoice["note"]
            .as_str()
            .unwrap()
            .contains("issuance is not enabled")
    );
    assert!(
        !invoice["note"]
            .as_str()
            .unwrap()
            .contains("Shop settings are unconfirmed")
    );
    assert_eq!(
        invoice["customer"]["name"],
        presentation.customer_name.unwrap()
    );
    assert_eq!(invoice["customer"]["gstin"], facts.capture.customer.gstin);
    assert_eq!(invoice["number"], facts.capture.sale_number);
    assert_eq!(invoice["items"][0]["rate"], "90.00");
    assert_eq!(invoice["items"][0]["amount"], "180.00");
    assert!(verified.file_bytes("invoice.pdf").is_none());
    assert!(verified.file_bytes("../../outside").is_none());
    assert_eq!(reference, store.publish_prepared(&prepared).unwrap());
    assert_eq!(before, snapshot(&f.database));

    let mut changed = shop();
    changed.legal_name = "Changed current settings".into();
    changed.logo = LogoChoice::None;
    let latest = settings_store.save(2, changed).unwrap();
    let new_prepared =
        prepare_sample(ns, &facts, &latest, &PresentationOverrides::default()).unwrap();
    assert_ne!(new_prepared.reference(), reference);
    store.publish_prepared(&new_prepared).unwrap();
    // Remove today's settings entirely: exact verification still uses only the
    // archive and caller's old reference, not any current implementation input.
    fs::remove_dir_all(scratch.join("settings")).unwrap();
    let reprint = store.verify_prepared(&reference).unwrap();
    for (key, old) in old_bytes {
        assert_eq!(reprint.file_bytes(&key).unwrap(), old);
    }
    assert_eq!(before, snapshot(&f.database));
}

#[test]
fn archive_namespace_and_reference_association_are_explicit_and_fail_closed() {
    let scratch = Scratch::new();
    let (_, settings) = settings(&scratch.join("settings"));
    let ns = namespace();
    let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
    assert!(ArchiveNamespace::new(Uuid::nil()).is_err());
    assert!(ArchiveStore::open(&scratch.join("archives"), namespace()).is_err());
    let mut f = Fixture::new();
    f.complete();
    let prepared =
        prepare_sample(ns, &f.facts(None).unwrap(), &settings, &Default::default()).unwrap();
    let reference = store.publish_prepared(&prepared).unwrap();
    let other = ArchiveStore::create(&scratch.join("other"), namespace()).unwrap();
    assert!(other.publish_prepared(&prepared).is_err());
    assert!(other.verify_prepared(&reference).is_err());
    let mut invalid = serde_json::to_value(&reference).unwrap();
    invalid["archive_id"] = "../../outside".into();
    assert!(
        store
            .verify_prepared(&serde_json::from_value(invalid).unwrap())
            .is_err()
    );
    let mut invalid = serde_json::to_value(&reference).unwrap();
    invalid["revision"] = 99.into();
    assert!(
        store
            .verify_prepared(&serde_json::from_value(invalid).unwrap())
            .is_err()
    );
}

#[test]
fn archived_file_manifest_size_and_link_tampering_cannot_be_reprinted_or_overwritten() {
    for kind in [
        "file",
        "manifest",
        "missing",
        "extra",
        "hardlink",
        "symlink",
        "directory",
        "oversize",
        "public",
    ] {
        let scratch = Scratch::new();
        let (_, settings) = settings(&scratch.join("settings"));
        let ns = namespace();
        let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
        let mut f = Fixture::new();
        f.complete();
        let prepared =
            prepare_sample(ns, &f.facts(None).unwrap(), &settings, &Default::default()).unwrap();
        let reference = store.publish_prepared(&prepared).unwrap();
        let directory = scratch
            .join("archives/prepared")
            .join(reference.archive_id());
        let path = directory.join("invoice.json");
        match kind {
            "file" => fs::write(&path, b"changed").unwrap(),
            "manifest" => fs::write(directory.join("manifest.json"), b"{}").unwrap(),
            "missing" => fs::remove_file(&path).unwrap(),
            "extra" => fs::write(directory.join("unexpected"), b"extra").unwrap(),
            "hardlink" => fs::hard_link(&path, scratch.join("linked")).unwrap(),
            "symlink" => {
                fs::rename(&path, scratch.join("moved")).unwrap();
                symlink(scratch.join("moved"), &path).unwrap();
            }
            "directory" => {
                fs::remove_file(&path).unwrap();
                fs::create_dir(&path).unwrap();
            }
            "oversize" => fs::write(&path, vec![b'x'; 2 * 1024 * 1024 + 1]).unwrap(),
            "public" => fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap(),
            _ => unreachable!(),
        }
        assert!(
            store.verify_prepared(&reference).is_err(),
            "accepted {kind}"
        );
        assert!(
            store.publish_prepared(&prepared).is_err(),
            "replaced {kind}"
        );
        assert!(directory.exists());
        assert!(
            store
                .recover()
                .unwrap()
                .iter()
                .any(|record| record.state == RecoveryState::Invalid)
        );
        assert!(directory.exists());
    }
}

#[test]
fn interrupted_pending_and_complete_prepared_recovery_is_diagnostic_only() {
    let scratch = Scratch::new();
    let (_, settings) = settings(&scratch.join("settings"));
    let ns = namespace();
    let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
    let mut f = Fixture::new();
    f.complete();
    let prepared =
        prepare_sample(ns, &f.facts(None).unwrap(), &settings, &Default::default()).unwrap();
    let reference = store.publish_prepared(&prepared).unwrap();
    let published = scratch
        .join("archives/prepared")
        .join(reference.archive_id());
    let pending_id = Uuid::new_v4().to_string();
    let pending = scratch.join("archives/pending").join(&pending_id);
    fs::rename(&published, &pending).unwrap();
    assert!(
        store
            .recover()
            .unwrap()
            .iter()
            .any(|entry| entry.state == RecoveryState::PendingCompleteNotPublished)
    );
    assert!(!published.exists());
    assert!(store.verify_prepared(&reference).is_err());
    fs::remove_file(pending.join("manifest.json")).unwrap();
    assert!(
        store
            .recover()
            .unwrap()
            .iter()
            .any(|entry| entry.state == RecoveryState::PendingIncomplete)
    );
    assert!(pending.exists());
    let repeated = store.publish_prepared(&prepared).unwrap();
    assert_eq!(repeated, reference);
    assert!(pending.exists());
    assert!(published.exists());
    let before = fs::read(published.join("manifest.json")).unwrap();
    store.recover().unwrap();
    assert_eq!(before, fs::read(published.join("manifest.json")).unwrap());
}

#[test]
fn settings_interrupted_record_recovery_does_not_adopt_or_delete_it() {
    let scratch = Scratch::new();
    let (store, original) = settings(&scratch.join("settings"));
    let name = format!("{}.json", Uuid::new_v4());
    let pending = scratch.join("settings/pending").join(&name);
    fs::write(&pending, b"{incomplete").unwrap();
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o600)).unwrap();
    let records = store.pending_records().unwrap();
    assert_eq!(records.len(), 1);
    assert!(!records[0].valid_record);
    assert_eq!(original, store.load_latest().unwrap().unwrap());
    assert!(pending.exists());
}

#[test]
fn stale_success_and_failure_are_suppressed_even_when_same_key_is_selected_again() {
    let scratch = Scratch::new();
    let (_, settings) = settings(&scratch.join("settings"));
    let mut f = Fixture::new();
    f.complete();
    let prepared = prepare_sample(
        namespace(),
        &f.facts(None).unwrap(),
        &settings,
        &Default::default(),
    )
    .unwrap();
    let key = RequestKey::for_prepared(&prepared.reference()).unwrap();
    let mut gate = RequestGate::default();
    let old = gate.select(key.clone()).unwrap();
    assert!(gate.accept(&old, Ok::<_, ()>("current")).is_some());
    let current = gate.select(key.clone()).unwrap();
    assert!(old.is_cancelled());
    assert!(old.check().is_err());
    assert!(gate.accept(&old, Ok::<_, ()>("stale success")).is_none());
    assert!(gate.accept(&old, Err::<(), _>("stale failure")).is_none());
    assert!(
        gate.accept(&current, Err::<(), _>("current failure"))
            .is_some()
    );
    let different_gate = RequestGate::default();
    assert!(!different_gate.is_current(&current));
    gate.cancel().unwrap();
    assert!(gate.accept(&current, Ok::<_, ()>("cancelled")).is_none());
    let after_drop = {
        let mut dropped = RequestGate::default();
        dropped.select(key).unwrap()
    };
    assert!(after_drop.is_cancelled());
}

#[test]
fn preparation_bounds_serialize_before_archival_and_never_mutate_logical_database() {
    let scratch = Scratch::new();
    let (_, settings) = settings(&scratch.join("settings"));
    let mut f = Fixture::new();
    f.complete();
    let original = f.facts(None).unwrap();
    let before = snapshot(&f.database);
    let mut invalid = original.clone();
    invalid.capture.lines[0].mrp = "x".repeat(2 * 1024 * 1024 + 1);
    assert!(prepare_sample(namespace(), &invalid, &settings, &Default::default()).is_err());
    let mut invalid = original.clone();
    invalid.completion.snapshot.lines[0].total = "1".into();
    assert!(prepare_sample(namespace(), &invalid, &settings, &Default::default()).is_err());
    assert_eq!(before, snapshot(&f.database));
}

// Real independent processes exercise kernel CAS rather than just threads or
// one shared Rust mutex. This worker only reads a newly created synthetic path.
#[test]
fn invoice_b_process_worker() {
    let Some(root) = std::env::var_os("JAINAM_INVOICE_B_SYNTHETIC_WORKER") else {
        return;
    };
    let root = PathBuf::from(root);
    assert_eq!(root.parent().unwrap(), Path::new("/tmp/opencode"));
    assert!(
        root.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("jainam-invoice-b-")
    );
    assert_eq!(
        fs::read(root.join("synthetic-marker")).unwrap(),
        b"invoice-b-tests-only"
    );
    let mode = std::env::var("JAINAM_INVOICE_B_WORKER_MODE").unwrap();
    let slot = std::env::var("JAINAM_INVOICE_B_WORKER_SLOT").unwrap();
    assert!(slot == "0" || slot == "1");
    let rendezvous = || {
        fs::write(
            root.join(format!("rendezvous-{slot}")),
            b"staged-before-kernel-CAS",
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !root.join("rendezvous-go").exists() {
            if Instant::now() >= deadline {
                std::process::exit(18);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    if mode == "settings" {
        let store = SettingsStore::open(&root.join("settings")).unwrap();
        let candidate = store.prepare_save(1, shop()).unwrap();
        rendezvous();
        if store.commit_update(candidate).is_err() {
            fs::write(root.join(format!("result-{slot}")), b"conflict").unwrap();
            std::process::exit(17);
        }
        fs::write(root.join(format!("result-{slot}")), b"published").unwrap();
    } else {
        assert_eq!(mode, "archive");
        let ns = ArchiveNamespace::new(
            Uuid::parse_str(&fs::read_to_string(root.join("namespace-input")).unwrap()).unwrap(),
        )
        .unwrap();
        let facts =
            serde_json::from_slice(&fs::read(root.join("facts-input.json")).unwrap()).unwrap();
        let settings = SettingsStore::open(&root.join("settings"))
            .unwrap()
            .load_latest()
            .unwrap()
            .unwrap();
        let prepared = prepare_sample(ns, &facts, &settings, &Default::default()).unwrap();
        let store = ArchiveStore::open(&root.join("archives"), ns).unwrap();
        let staged = store.stage_prepared(&prepared).unwrap();
        rendezvous();
        let outcome = store.publish_staged(staged).unwrap();
        fs::write(
            root.join(format!("result-{slot}")),
            if outcome.newly_published {
                b"published".as_slice()
            } else {
                b"reused".as_slice()
            },
        )
        .unwrap();
    }
}

fn workers(root: &Path, mode: &str) -> Vec<std::process::ExitStatus> {
    struct Children(Vec<Child>);
    impl Drop for Children {
        fn drop(&mut self) {
            // Armed before the first spawn. Every spawn/assert/timeout failure
            // terminates and reaps every child already created.
            for child in &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    let mut children = Children(vec![]);
    for slot in 0..2 {
        children.0.push(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "invoice_b_process_worker", "--nocapture"])
                .env("JAINAM_INVOICE_B_SYNTHETIC_WORKER", root)
                .env("JAINAM_INVOICE_B_WORKER_MODE", mode)
                .env("JAINAM_INVOICE_B_WORKER_SLOT", slot.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while !(root.join("rendezvous-0").exists() && root.join("rendezvous-1").exists()) {
        assert!(
            Instant::now() < deadline,
            "workers did not both stage before CAS deadline"
        );
        for child in &mut children.0 {
            assert!(
                child.try_wait().unwrap().is_none(),
                "worker exited before rendezvous"
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::write(
        root.join("rendezvous-go"),
        b"both-staged-at-contested-operation",
    )
    .unwrap();
    let mut statuses = vec![None, None];
    while statuses.iter().any(Option::is_none) {
        assert!(
            Instant::now() < deadline,
            "workers did not finish CAS before deadline"
        );
        for (slot, child) in children.0.iter_mut().enumerate() {
            if statuses[slot].is_none() {
                statuses[slot] = child.try_wait().unwrap();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    statuses.into_iter().map(Option::unwrap).collect()
}

#[test]
fn independent_process_settings_race_has_one_winner_and_no_overwrite() {
    let scratch = Scratch::new();
    let (store, _) = settings(&scratch.join("settings"));
    fs::write(scratch.join("synthetic-marker"), b"invoice-b-tests-only").unwrap();
    let statuses = workers(&scratch.0, "settings");
    assert_eq!(statuses.iter().filter(|status| status.success()).count(), 1);
    assert_eq!(
        statuses
            .iter()
            .filter(|status| status.code() == Some(17))
            .count(),
        1
    );
    assert_eq!(store.load_latest().unwrap().unwrap().version(), 2);
    assert_eq!(
        fs::read_dir(scratch.join("settings/versions"))
            .unwrap()
            .count(),
        2
    );
    let results = [
        fs::read_to_string(scratch.join("result-0")).unwrap(),
        fs::read_to_string(scratch.join("result-1")).unwrap(),
    ];
    assert_eq!(results.iter().filter(|s| *s == "published").count(), 1);
    assert_eq!(results.iter().filter(|s| *s == "conflict").count(), 1);
    assert_eq!(store.pending_records().unwrap().len(), 1);
}

#[test]
fn independent_process_archive_race_reuses_one_exact_content_addressed_record() {
    let scratch = Scratch::new();
    let (_, settings) = settings(&scratch.join("settings"));
    let ns = namespace();
    let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
    let mut f = Fixture::new();
    f.complete();
    let facts = f.facts(None).unwrap();
    let before = snapshot(&f.database);
    fs::write(scratch.join("synthetic-marker"), b"invoice-b-tests-only").unwrap();
    fs::write(scratch.join("namespace-input"), ns.id().to_string()).unwrap();
    fs::write(
        scratch.join("facts-input.json"),
        serde_json::to_vec(&facts).unwrap(),
    )
    .unwrap();
    assert!(
        workers(&scratch.0, "archive")
            .iter()
            .all(|status| status.success())
    );
    assert_eq!(
        fs::read_dir(scratch.join("archives/prepared"))
            .unwrap()
            .count(),
        1
    );
    let prepared = prepare_sample(ns, &facts, &settings, &Default::default()).unwrap();
    store.verify_prepared(&prepared.reference()).unwrap();
    let results = [
        fs::read_to_string(scratch.join("result-0")).unwrap(),
        fs::read_to_string(scratch.join("result-1")).unwrap(),
    ];
    assert_eq!(results.iter().filter(|s| *s == "published").count(), 1);
    assert_eq!(results.iter().filter(|s| *s == "reused").count(), 1);
    assert_eq!(
        store
            .recover()
            .unwrap()
            .iter()
            .filter(|entry| entry.state == RecoveryState::PendingCompleteNotPublished)
            .count(),
        1
    );
    assert!(
        store
            .recover()
            .unwrap()
            .iter()
            .filter(|entry| entry.state == RecoveryState::PreparedRecordVerified)
            .count()
            == 1
    );
    assert_eq!(before, snapshot(&f.database));
}

fn archive_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(root)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, fs::read(entry.path()).unwrap())
        })
        .collect()
}

#[test]
fn recovery_budget_exhaustion_is_incomplete_not_corruption_and_verification_is_unchanged() {
    let scratch = Scratch::new();
    let (settings_store, first) = settings(&scratch.join("settings"));
    let mut snapshots = vec![first];
    for version in 1..4 {
        let mut shop = shop();
        shop.thank_you = format!("Synthetic snapshot {version}");
        snapshots.push(settings_store.save(version, shop).unwrap());
    }
    let ns = namespace();
    let store = ArchiveStore::create(&scratch.join("archives"), ns).unwrap();
    let mut f = Fixture::new();
    f.complete();
    let facts = f.facts(None).unwrap();
    let mut references = Vec::new();
    for settings in snapshots {
        let prepared = prepare_sample(ns, &facts, &settings, &Default::default()).unwrap();
        references.push(store.publish_prepared(&prepared).unwrap());
    }
    references.sort_by(|a, b| a.archive_id().cmp(b.archive_id()));
    let before: Vec<_> = references
        .iter()
        .map(|reference| {
            archive_snapshot(
                &scratch
                    .join("archives/prepared")
                    .join(reference.archive_id()),
            )
        })
        .collect();
    // `verify_at` is reached after an identity pre-read, so the manifest is
    // consumed twice per fully verified prepared record.
    let costs: Vec<usize> = before
        .iter()
        .map(|files| {
            files.values().map(Vec::len).sum::<usize>() + files.get("manifest.json").unwrap().len()
        })
        .collect();
    // Stop after one, two and three complete records. In each case the next
    // record is unread/incompletely read, never corrupt.
    for (complete, budget) in [
        (1, costs[0] + 100),
        (2, costs[..2].iter().sum::<usize>() + 100),
        (3, costs[..3].iter().sum::<usize>() + costs[3] / 2),
    ] {
        let scan = store.recover_with_budget(budget).unwrap();
        assert_eq!(scan.len(), complete + 1, "budget {budget}");
        assert_eq!(
            scan[..complete]
                .iter()
                .map(|entry| &entry.state)
                .collect::<Vec<_>>(),
            vec![&RecoveryState::PreparedRecordVerified; complete]
        );
        assert_eq!(scan[complete].state, RecoveryState::ScanIncompleteBudget);
        assert!(
            !scan
                .iter()
                .any(|entry| entry.state == RecoveryState::Invalid)
        );
        for (index, reference) in references.iter().enumerate() {
            assert!(store.verify_prepared(reference).is_ok());
            assert_eq!(
                before[index],
                archive_snapshot(
                    &scratch
                        .join("archives/prepared")
                        .join(reference.archive_id())
                )
            );
        }
    }
}
