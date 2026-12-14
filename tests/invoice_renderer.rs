#![cfg(all(target_os = "linux", target_env = "gnu"))]

#[path = "invoice_support/mod.rs"]
#[allow(dead_code)]
mod support;

use jainam_inventory::invoice::{
    archive::{ArchiveNamespace, ArchiveStore, RecoveryState, prepare_sample},
    draft::{self, DraftSaleFacts},
    presentation::PresentationOverrides,
    rendered::{RenderedReference, RenderedStore},
    renderer::{
        CompilerConfig, Format, RenderLimits, RenderPlan, RenderSource, RenderWorkspace, Renderer,
    },
    requests::{RequestGate, RequestKey},
    resources::ControlledResources,
    settings::{SettingsStore, ShopSettings},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use support::{Fixture, snapshot};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = PathBuf::from("/tmp/opencode")
            .join(format!("jainam-invoice-render-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fn unseal(path: &Path) {
            if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
                if let Ok(entries) = fs::read_dir(path) {
                    for entry in entries.flatten() {
                        unseal(&entry.path());
                    }
                }
            }
        }
        unseal(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn resources() -> ControlledResources {
    ControlledResources::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("invoice-resources"))
        .unwrap()
}

// Explicitly only test-fixture construction uses the installed Rust toolchain.
// The renderer itself accepts ONLY absolute ELF path + expected hash/version.
fn fake(scratch: &Scratch, mode: &str) -> CompilerConfig {
    static BUILD: OnceLock<Mutex<()>> = OnceLock::new();
    let _build = BUILD.get_or_init(|| Mutex::new(())).lock().unwrap();
    let source = format!(
        "const MODE: &str = {mode:?};\nconst TRACE: &str = {:?};\n{}",
        scratch.join("trace").to_str().unwrap(),
        include_str!("invoice_support/fake_typst.rs")
    );
    fs::write(scratch.join("fake.rs"), source).unwrap();
    let status = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(["--edition=2024", "-O", "--crate-name", "invoice_fake_typst"])
        .arg(scratch.join("fake.rs"))
        .arg("-o")
        .arg(scratch.join("typst"))
        .status()
        .unwrap();
    assert!(status.success());
    CompilerConfig {
        executable: scratch.join("typst"),
        expected_sha256: sha(&fs::read(scratch.join("typst")).unwrap()),
        expected_version: "typst 0.15.1 (synthetic)".into(),
    }
}

fn prepared(
    scratch: &Scratch,
) -> (
    Fixture,
    jainam_inventory::invoice::archive::VerifiedPreparedArchive,
) {
    let settings = SettingsStore::create(&scratch.join("settings"))
        .unwrap()
        .save(
            0,
            ShopSettings {
                display_name: "Synthetic render shop".into(),
                legal_name: "Synthetic legal".into(),
                address: vec!["Synthetic address".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let ns = ArchiveNamespace::new(Uuid::new_v4()).unwrap();
    let store = ArchiveStore::create(&scratch.join("prepared"), ns).unwrap();
    let mut fixture = Fixture::new();
    fixture.complete();
    let sample = prepare_sample(
        ns,
        &fixture.facts(None).unwrap(),
        &settings,
        &PresentationOverrides {
            customer_name: Some("Literal #panic(\"not code\")".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let reference = store.publish_prepared(&sample).unwrap();
    (fixture, store.verify_prepared(&reference).unwrap())
}
struct Rig {
    scratch: Scratch,
    fixture: Fixture,
    renderer: Renderer,
    plan: RenderPlan,
    workspace: RenderWorkspace,
    store: RenderedStore,
    gate: RequestGate,
}
impl Rig {
    fn new(mode: &str, limits: RenderLimits) -> Self {
        let scratch = Scratch::new();
        let config = fake(&scratch, mode);
        let (fixture, prepared) = prepared(&scratch);
        let renderer = Renderer::new(config, resources(), limits).unwrap();
        let plan = renderer.plan_sample(&prepared, Format::A4, 72).unwrap();
        let workspace = RenderWorkspace::create(&scratch.join("work")).unwrap();
        let store =
            RenderedStore::create(&scratch.join("rendered"), prepared.reference().namespace())
                .unwrap();
        Self {
            scratch,
            fixture,
            renderer,
            plan,
            workspace,
            store,
            gate: RequestGate::default(),
        }
    }
}

#[test]
fn fake_native_render_produces_pdf_png_same_frozen_inputs_and_exact_archive_without_database_changes()
 {
    let mut rig = Rig::new("multipage", RenderLimits::default());
    let before = snapshot(&rig.fixture.database);
    let ticket = rig.gate.select(rig.plan.request_key().unwrap()).unwrap();
    let output = rig
        .renderer
        .render(&rig.plan, &rig.workspace, &ticket)
        .unwrap();
    assert!(output.pdf_bytes().starts_with(b"%PDF-1.7"));
    assert_eq!(output.preview_pages().len(), 2);
    let reference = output.reference();
    let old_pdf = output.pdf_bytes().to_vec();
    let old_pngs: Vec<_> = output
        .preview_pages()
        .map(|p| p.png_bytes.to_vec())
        .collect();
    let published = rig.store.publish(&output, &ticket).unwrap();
    assert!(published.newly_published);
    assert!(!rig.store.publish(&output, &ticket).unwrap().newly_published);
    assert!(rig.workspace.pending_work().unwrap().is_empty());
    let trace = fs::read_to_string(rig.scratch.join("trace")).unwrap();
    let lines: Vec<_> = trace
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0][1], lines[1][1]);
    assert_eq!(lines[1][1], lines[2][1]);
    fs::remove_file(rig.scratch.join("typst")).unwrap();
    fs::remove_dir_all(rig.scratch.join("settings")).unwrap();
    fs::remove_dir_all(rig.scratch.join("prepared")).unwrap();
    drop(rig.renderer);
    let verified = rig.store.verify(&reference).unwrap();
    assert_eq!(verified.pdf_bytes(), old_pdf);
    for (index, page) in verified.preview_pages().enumerate() {
        assert_eq!(page.png_bytes, old_pngs[index]);
    }
    assert_eq!(verified.request_key().unwrap(), *ticket.key());
    assert_eq!(before, snapshot(&rig.fixture.database));
    assert!(
        rig.store
            .recover()
            .unwrap()
            .iter()
            .all(|entry| entry.state == RecoveryState::RenderedRecordVerified)
    );
}

#[test]
fn hash_absent_path_links_scripts_and_version_errors_fail_closed_before_pdf() {
    let scratch = Scratch::new();
    let config = fake(&scratch, "version-bad");
    let mut wrong = config.clone();
    wrong.expected_sha256 = "0".repeat(64);
    assert!(Renderer::new(wrong, resources(), RenderLimits::default()).is_err());
    assert!(!scratch.join("trace").exists());
    let mut absent = config.clone();
    absent.executable = scratch.join("missing");
    assert!(
        Renderer::new(absent, resources(), RenderLimits::default())
            .unwrap_err_text()
            .contains("automatic download")
    );
    symlink(&config.executable, scratch.join("linked")).unwrap();
    let mut linked = config.clone();
    linked.executable = scratch.join("linked");
    assert!(Renderer::new(linked, resources(), RenderLimits::default()).is_err());
    fs::write(scratch.join("script"), b"#!/bin/sh\nexit 0\n").unwrap();
    let script = CompilerConfig {
        executable: scratch.join("script"),
        expected_sha256: sha(&fs::read(scratch.join("script")).unwrap()),
        expected_version: config.expected_version,
    };
    assert!(Renderer::new(script, resources(), RenderLimits::default()).is_err());
    let mut rig = Rig::new("version-bad", RenderLimits::default());
    let ticket = rig.gate.select(rig.plan.request_key().unwrap()).unwrap();
    assert!(
        rig.renderer
            .render(&rig.plan, &rig.workspace, &ticket)
            .is_err()
    );
    assert!(
        fs::read_dir(rig.scratch.join("rendered/ready"))
            .unwrap()
            .next()
            .is_none()
    );
    assert!(rig.store.recover().unwrap().is_empty());
    assert_eq!(rig.workspace.pending_work().unwrap().len(), 1);
}
trait ResultText {
    fn unwrap_err_text(self) -> String;
}
impl<T> ResultText for jainam_inventory::invoice::Result<T> {
    fn unwrap_err_text(self) -> String {
        match self {
            Ok(_) => panic!("expected failure"),
            Err(e) => e.to_string(),
        }
    }
}

#[test]
fn fake_failure_matrix_never_claims_pdf_or_preview_ready() {
    for mode in [
        "nonzero",
        "stderr",
        "diagnostics",
        "no-pdf",
        "bad-pdf",
        "bad-xref",
        "huge-pdf",
        "too-many-pdf",
        "pdf-symlink",
        "input-write",
        "input-add",
        "compiler-write",
        "no-png",
        "bad-png",
        "png-crc",
        "png-deflate",
        "png-adler",
        "png-filter",
        "png-expansion",
        "png-size",
        "extra-page",
        "png-symlink",
        "excess-output",
    ] {
        let mut rig = Rig::new(mode, RenderLimits::default());
        let before = snapshot(&rig.fixture.database);
        let ticket = rig.gate.select(rig.plan.request_key().unwrap()).unwrap();
        assert!(
            rig.renderer
                .render(&rig.plan, &rig.workspace, &ticket)
                .is_err(),
            "accepted {mode}"
        );
        assert!(rig.store.recover().unwrap().is_empty());
        assert_eq!(before, snapshot(&rig.fixture.database));
        if ["bad-pdf", "bad-xref", "huge-pdf", "too-many-pdf"].contains(&mode) {
            assert!(
                !fs::read_to_string(rig.scratch.join("trace"))
                    .unwrap()
                    .contains("png "),
                "rasterized invalid PDF {mode}"
            );
        }
    }
}

#[test]
fn deadlines_kill_and_reap_compiler_groups_including_descendants() {
    for mode in ["version-hang", "compile-hang", "child-hang"] {
        let mut rig = Rig::new(
            mode,
            RenderLimits {
                wall_time: Duration::from_millis(500),
                ..Default::default()
            },
        );
        let ticket = rig.gate.select(rig.plan.request_key().unwrap()).unwrap();
        let start = Instant::now();
        assert!(
            rig.renderer
                .render(&rig.plan, &rig.workspace, &ticket)
                .unwrap_err_text()
                .contains("deadline")
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        let trace = fs::read_to_string(rig.scratch.join("trace")).unwrap();
        for line in trace.lines() {
            let pid = line.split_whitespace().nth(2).unwrap();
            assert!(
                !Path::new("/proc").join(pid).exists(),
                "direct compiler was not reaped"
            );
        }
        if mode == "child-hang" {
            let heartbeat = rig.scratch.join("trace.heartbeat");
            let before = fs::read(&heartbeat).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(
                before,
                fs::read(&heartbeat).unwrap(),
                "descendant still running"
            );
        }
    }
}

#[test]
fn render_stage_versions_format_ppi_and_generation_guard_both_stale_success_and_failure() {
    let mut rig = Rig::new("success", RenderLimits::default());
    let prepared_key =
        RequestKey::for_prepared(rig.plan.binding().prepared_reference().unwrap()).unwrap();
    let wrong = rig.gate.select(prepared_key.clone()).unwrap();
    assert!(
        rig.renderer
            .render(&rig.plan, &rig.workspace, &wrong)
            .is_err()
    );
    assert!(!rig.scratch.join("trace").exists());
    let key = rig.plan.request_key().unwrap();
    assert_ne!(key, prepared_key);
    let old = rig.gate.select(key.clone()).unwrap();
    let current = rig.gate.select(key.clone()).unwrap();
    assert!(rig.gate.accept(&old, Ok::<_, ()>("stale")).is_none());
    assert!(rig.gate.accept(&old, Err::<(), _>("stale error")).is_none());
    assert!(
        rig.renderer
            .render(&rig.plan, &rig.workspace, &old)
            .is_err()
    );
    let output = rig
        .renderer
        .render(&rig.plan, &rig.workspace, &current)
        .unwrap();
    rig.gate.cancel().unwrap();
    assert!(rig.store.publish(&output, &current).is_err());
    assert!(rig.store.recover().unwrap().is_empty());
    let mut changed = serde_json::to_value(rig.plan.binding()).unwrap();
    changed["ppi"] = 96.into();
    let binding = serde_json::from_value(changed).unwrap();
    assert_ne!(key, RequestKey::for_render(&binding).unwrap());
    let mut changed = serde_json::to_value(rig.plan.binding()).unwrap();
    changed["format"] = "thermal58".into();
    let binding = serde_json::from_value(changed).unwrap();
    assert_ne!(key, RequestKey::for_render(&binding).unwrap());
    let mut changed = serde_json::to_value(rig.plan.binding()).unwrap();
    changed["compiler"]["sha256"] = "1".repeat(64).into();
    let binding = serde_json::from_value(changed).unwrap();
    assert_ne!(key, RequestKey::for_render(&binding).unwrap());
}

#[test]
fn page_dimension_pixel_and_aggregate_output_limits_apply_before_rasterization() {
    for limits in [
        RenderLimits {
            max_pages: 1,
            ..Default::default()
        },
        RenderLimits {
            max_width: 100,
            ..Default::default()
        },
        RenderLimits {
            max_total_pixels: 100,
            ..Default::default()
        },
        RenderLimits {
            max_output_bytes: 100,
            ..Default::default()
        },
    ] {
        let mut rig = Rig::new("multipage", limits);
        let ticket = rig.gate.select(rig.plan.request_key().unwrap()).unwrap();
        assert!(
            rig.renderer
                .render(&rig.plan, &rig.workspace, &ticket)
                .is_err()
        );
        assert!(
            !fs::read_to_string(rig.scratch.join("trace"))
                .unwrap()
                .contains("png ")
        );
    }
}

fn copy_resource_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_resource_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn deployed_resources_reject_tamper_links_and_writable_modes_before_staging() {
    let scratch = Scratch::new();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("invoice-resources");
    let copy = scratch.join("resources-copy");
    copy_resource_tree(&source, &copy);
    ControlledResources::load(&copy).unwrap();

    let logo = copy.join("assets/logo.jpg");
    let original = fs::read(&logo).unwrap();
    fs::set_permissions(&logo, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&logo, b"modified logo").unwrap();
    assert!(ControlledResources::load(&copy).is_err());
    fs::write(&logo, original).unwrap();
    fs::set_permissions(&logo, fs::Permissions::from_mode(0o644)).unwrap();
    ControlledResources::load(&copy).unwrap();

    let font = copy.join("fonts/FiraSans-Regular.ttf");
    fs::set_permissions(&font, fs::Permissions::from_mode(0o664)).unwrap();
    assert!(ControlledResources::load(&copy).is_err());
    fs::set_permissions(&font, fs::Permissions::from_mode(0o644)).unwrap();

    let common = copy.join("common.typ");
    fs::remove_file(&common).unwrap();
    std::os::unix::fs::symlink(copy.join("fonts/OFL.txt"), &common).unwrap();
    assert!(ControlledResources::load(&copy).is_err());
}

#[test]
fn in_flight_cancellation_stops_compiler_and_reaps_it_without_archive_readiness() {
    let mut rig = Rig::new("compile-hang", RenderLimits::default());
    let key = rig.plan.request_key().unwrap();
    let ticket = rig.gate.select(key.clone()).unwrap();
    let renderer = &rig.renderer;
    let plan = &rig.plan;
    let workspace = &rig.workspace;
    let gate = &mut rig.gate;
    let trace = rig.scratch.join("trace");
    let result = std::thread::scope(|scope| {
        let render = scope.spawn(|| renderer.render(plan, workspace, &ticket));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !fs::read_to_string(&trace)
            .is_ok_and(|trace| trace.lines().any(|line| line.starts_with("pdf ")))
        {
            assert!(
                Instant::now() < deadline,
                "compiler never reached PDF phase"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // A different gate can mint a ticket for the same spec, but the
        // renderer's bounded single-flight lock must still refuse a second job.
        let mut other = RequestGate::default();
        let second = other.select(key).unwrap();
        assert!(
            renderer
                .render(plan, workspace, &second)
                .unwrap_err_text()
                .contains("busy")
        );
        gate.cancel().unwrap();
        render.join().unwrap()
    });
    assert!(result.unwrap_err_text().contains("cancel"));
    let trace = fs::read_to_string(&trace).unwrap();
    for line in trace.lines() {
        let pid = line.split_whitespace().nth(2).unwrap();
        assert!(
            !Path::new("/proc").join(pid).exists(),
            "cancelled compiler was not reaped"
        );
    }
    assert_eq!(rig.workspace.pending_work().unwrap().len(), 1);
    assert!(rig.store.recover().unwrap().is_empty());
}

#[test]
fn concurrent_rendered_publication_has_one_winner_and_retains_verified_loser() {
    let mut rig = Rig::new("success", RenderLimits::default());
    let ticket = rig.gate.select(rig.plan.request_key().unwrap()).unwrap();
    let output = rig
        .renderer
        .render(&rig.plan, &rig.workspace, &ticket)
        .unwrap();
    let reference = output.reference();
    let first = rig.store.stage(&output, &ticket).unwrap();
    let second = rig.store.stage(&output, &ticket).unwrap();
    let store = &rig.store;
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| store.publish_staged(first, &ticket));
        let b = scope.spawn(|| store.publish_staged(second, &ticket));
        (a.join().unwrap().unwrap(), b.join().unwrap().unwrap())
    });
    assert_eq!(
        [a.newly_published, b.newly_published]
            .into_iter()
            .filter(|published| *published)
            .count(),
        1
    );
    assert_eq!(a.archive.pdf_bytes(), b.archive.pdf_bytes());
    assert_eq!(
        store
            .recover()
            .unwrap()
            .iter()
            .filter(|entry| entry.state == RecoveryState::PendingCompleteNotPublished)
            .count(),
        1
    );
    assert_eq!(
        store.verify(&reference).unwrap().pdf_bytes(),
        output.pdf_bytes()
    );
}

#[test]
fn rendered_tamper_namespace_recovery_and_no_overwrite_are_separate_from_prepared() {
    let mut rig = Rig::new("success", RenderLimits::default());
    let ticket = rig.gate.select(rig.plan.request_key().unwrap()).unwrap();
    let output = rig
        .renderer
        .render(&rig.plan, &rig.workspace, &ticket)
        .unwrap();
    let reference = output.reference();
    let first = rig.store.stage(&output, &ticket).unwrap();
    let second = rig.store.stage(&output, &ticket).unwrap();
    assert!(
        rig.store
            .publish_staged(first, &ticket)
            .unwrap()
            .newly_published
    );
    assert!(
        !rig.store
            .publish_staged(second, &ticket)
            .unwrap()
            .newly_published
    );
    assert_eq!(
        rig.store
            .recover()
            .unwrap()
            .iter()
            .filter(|e| e.state == RecoveryState::PendingCompleteNotPublished)
            .count(),
        1
    );
    let directory = rig
        .scratch
        .join("rendered/ready")
        .join(reference.archive_id());
    let original = fs::read(directory.join("manifest.json")).unwrap();
    assert_eq!(
        rig.store.recover_with_budget(100).unwrap()[0].state,
        RecoveryState::ScanIncompleteBudget
    );
    assert_eq!(original, fs::read(directory.join("manifest.json")).unwrap());
    rig.store.verify(&reference).unwrap();
    let other = RenderedStore::create(
        &rig.scratch.join("other"),
        ArchiveNamespace::new(Uuid::new_v4()).unwrap(),
    )
    .unwrap();
    assert!(other.verify(&reference).is_err());
    for name in [
        "invoice.pdf",
        "page-1.png",
        "source.json",
        "manifest.json",
        "fonts/FiraSans-Regular.ttf",
    ] {
        let path = directory.join(name);
        let original = fs::read(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&path, b"tampered").unwrap();
        assert!(rig.store.verify(&reference).is_err());
        assert!(rig.store.publish(&output, &ticket).is_err());
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    }
    // A missing payload entry and a link substituted for a payload file must
    // both fail, even after the executable/resource/settings inputs are gone.
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let page = directory.join("page-1.png");
    let page_bytes = fs::read(&page).unwrap();
    fs::remove_file(&page).unwrap();
    assert!(rig.store.verify(&reference).is_err());
    fs::write(&page, page_bytes).unwrap();
    fs::set_permissions(&page, fs::Permissions::from_mode(0o400)).unwrap();
    let font = directory.join("fonts/FiraSans-Regular.ttf");
    let font_bytes = fs::read(&font).unwrap();
    let fonts = directory.join("fonts");
    fs::set_permissions(&fonts, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(&font).unwrap();
    std::os::unix::fs::symlink(directory.join("invoice.pdf"), &font).unwrap();
    assert!(rig.store.verify(&reference).is_err());
    fs::remove_file(&font).unwrap();
    fs::write(&font, font_bytes).unwrap();
    fs::set_permissions(&font, fs::Permissions::from_mode(0o400)).unwrap();
    fs::set_permissions(&fonts, fs::Permissions::from_mode(0o500)).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
    rig.store.verify(&reference).unwrap();
    let mut value = serde_json::to_value(&reference).unwrap();
    value["archive_id"] = "../../unsafe".into();
    let invalid: RenderedReference = serde_json::from_value(value).unwrap();
    assert!(rig.store.verify(&invalid).is_err());
}

#[test]
fn separate_draft_source_renders_labelled_unsettled_sample_and_exact_reprint_survives_removal() {
    let scratch = Scratch::new();
    let config = fake(&scratch, "success");
    let settings = SettingsStore::create(&scratch.join("settings"))
        .unwrap()
        .save(
            0,
            ShopSettings {
                display_name: "Synthetic draft shop".into(),
                legal_name: "Synthetic legal".into(),
                address: vec!["Synthetic address".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let mut fixture = Fixture::new();
    fixture.save(0);
    // Use only the frozen saved capture/calculation. The live party display is
    // deliberately outside DraftSaleFacts and cannot enter the draft invoice.
    let loaded = fixture
        .store
        .load_sale_document(fixture.capture.document_id)
        .unwrap()
        .unwrap();
    let facts = DraftSaleFacts::from_saved(&loaded.document).unwrap();
    assert!(facts.revision > 0);
    let mut missing = loaded.document.clone();
    missing.calculation = None;
    assert!(DraftSaleFacts::from_saved(&missing).is_err());
    let mut corrupt = facts.clone();
    corrupt.calculation.bill.payable = "1".into();
    assert!(corrupt.validate().is_err());

    let namespace = ArchiveNamespace::new(Uuid::new_v4()).unwrap();
    let prepared =
        draft::prepare_sample(namespace, &facts, &settings, &Default::default()).unwrap();
    let invoice: serde_json::Value =
        serde_json::from_slice(prepared.file_bytes("invoice.json").unwrap()).unwrap();
    assert_eq!(invoice["draft"], serde_json::json!(true));
    assert_eq!(invoice["sample"], serde_json::json!(true));
    assert_eq!(invoice["copy-label"], "DRAFT — SAMPLE — NOT FOR ISSUE");
    assert_eq!(invoice["number"], "DRAFT (number unassigned)");
    assert_eq!(invoice["paid"], "");
    assert_eq!(invoice["balance"], "");
    assert_eq!(invoice["payments"], serde_json::json!([]));
    assert!(
        invoice["note"]
            .as_str()
            .unwrap()
            .contains("Settlement is pending")
    );

    let renderer = Renderer::new(config, resources(), RenderLimits::default()).unwrap();
    let plan = renderer.plan_draft(&prepared, Format::A4, 72).unwrap();
    assert!(matches!(
        plan.binding().source(),
        RenderSource::DraftSample(_)
    ));
    assert!(plan.binding().prepared_reference().is_none());
    let workspace = RenderWorkspace::create(&scratch.join("work")).unwrap();
    let store = RenderedStore::create(&scratch.join("rendered"), namespace).unwrap();
    let mut gate = RequestGate::default();
    let ticket = gate.select(plan.request_key().unwrap()).unwrap();
    let before = snapshot(&fixture.database);
    let output = renderer.render(&plan, &workspace, &ticket).unwrap();
    assert!(output.manifest().is_draft());
    assert!(output.pdf_bytes().starts_with(b"%PDF-1.7"));
    assert!(!output.preview_pages().collect::<Vec<_>>().is_empty());
    let reference = output.reference();
    let old_pdf = output.pdf_bytes().to_vec();
    let old_pngs: Vec<_> = output
        .preview_pages()
        .map(|page| page.png_bytes.to_vec())
        .collect();
    let published = store.publish(&output, &ticket).unwrap();
    assert!(published.newly_published);
    let rendered = published.archive;
    assert!(rendered.manifest().is_draft());
    let archived_invoice: serde_json::Value =
        serde_json::from_slice(rendered.file_bytes("invoice.json").unwrap()).unwrap();
    assert_eq!(archived_invoice["draft"], serde_json::json!(true));
    assert_eq!(archived_invoice["paid"], "");
    assert_eq!(archived_invoice["balance"], "");
    // Exact reprint must not need the compiler, settings or the original
    // prepared draft, all of which are removed here.
    fs::remove_file(scratch.join("typst")).unwrap();
    fs::remove_dir_all(scratch.join("settings")).unwrap();
    drop(renderer);
    let verified = store.verify(&reference).unwrap();
    assert_eq!(verified.pdf_bytes(), old_pdf);
    for (index, page) in verified.preview_pages().enumerate() {
        assert_eq!(page.png_bytes, old_pngs[index]);
    }
    assert_eq!(before, snapshot(&fixture.database));
}

#[test]
#[ignore = "separate opt-in smoke: uses only the existing hash-pinned trusted kit compiler; never downloads"]
fn real_typst_draft_sample_all_three_formats() {
    let scratch = Scratch::new();
    let settings = SettingsStore::create(&scratch.join("settings"))
        .unwrap()
        .save(
            0,
            ShopSettings {
                display_name: "Synthetic draft shop".into(),
                legal_name: "Synthetic legal".into(),
                address: vec!["Synthetic address".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let mut fixture = Fixture::new();
    fixture.save(0);
    let loaded = fixture
        .store
        .load_sale_document(fixture.capture.document_id)
        .unwrap()
        .unwrap();
    let facts = DraftSaleFacts::from_saved(&loaded.document).unwrap();
    let namespace = ArchiveNamespace::new(Uuid::new_v4()).unwrap();
    let prepared =
        draft::prepare_sample(namespace, &facts, &settings, &Default::default()).unwrap();
    let before = snapshot(&fixture.database);
    let compiler = CompilerConfig {
        executable: "/tmp/opencode/jainam-typst-0.15.1/typst".into(),
        expected_sha256: "29273eaa04f6d00edd0c2bec578f565fc9c65be856bfbffc894567c68ed0b237".into(),
        expected_version: "typst 0.15.1 (9dfd3a08)".into(),
    };
    let renderer = Renderer::new(compiler, resources(), RenderLimits::default()).unwrap();
    let workspace = RenderWorkspace::create(&scratch.join("work")).unwrap();
    let store = RenderedStore::create(&scratch.join("rendered"), namespace).unwrap();
    let mut gate = RequestGate::default();
    for format in [Format::A4, Format::Thermal80, Format::Thermal58] {
        let plan = renderer.plan_draft(&prepared, format, 96).unwrap();
        let ticket = gate.select(plan.request_key().unwrap()).unwrap();
        let output = renderer.render(&plan, &workspace, &ticket).unwrap();
        assert!(output.manifest().is_draft());
        let reference = output.reference();
        let published = store.publish(&output, &ticket).unwrap();
        assert!(published.newly_published);
        let verified = store.verify(&reference).unwrap();
        assert_eq!(verified.pdf_bytes(), output.pdf_bytes());
        assert!(!verified.preview_pages().collect::<Vec<_>>().is_empty());
    }
    assert_eq!(before, snapshot(&fixture.database));
}

#[test]
#[ignore = "separate opt-in smoke: uses only the existing hash-pinned trusted kit compiler; never downloads"]
fn real_typst_sample_pdf_and_png_all_three_formats() {
    let scratch = Scratch::new();
    let (fixture, prepared) = prepared(&scratch);
    let before = snapshot(&fixture.database);
    let compiler = CompilerConfig {
        executable: "/tmp/opencode/jainam-typst-0.15.1/typst".into(),
        expected_sha256: "29273eaa04f6d00edd0c2bec578f565fc9c65be856bfbffc894567c68ed0b237".into(),
        expected_version: "typst 0.15.1 (9dfd3a08)".into(),
    };
    let renderer = Renderer::new(compiler, resources(), RenderLimits::default()).unwrap();
    let workspace = RenderWorkspace::create(&scratch.join("work")).unwrap();
    let store =
        RenderedStore::create(&scratch.join("rendered"), prepared.reference().namespace()).unwrap();
    let mut gate = RequestGate::default();
    for format in [Format::A4, Format::Thermal80, Format::Thermal58] {
        let plan = renderer.plan_sample(&prepared, format, 96).unwrap();
        let ticket = gate.select(plan.request_key().unwrap()).unwrap();
        let output = renderer.render(&plan, &workspace, &ticket).unwrap();
        let reference = output.reference();
        let published = store.publish(&output, &ticket).unwrap();
        assert!(published.newly_published);
        let verified = store.verify(&reference).unwrap();
        assert_eq!(verified.pdf_bytes(), output.pdf_bytes());
        assert!(!verified.preview_pages().collect::<Vec<_>>().is_empty());
    }
    assert_eq!(before, snapshot(&fixture.database));
}
