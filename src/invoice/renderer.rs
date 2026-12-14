//! Bounded synchronous sample renderer. Schedule off the UI thread in phase C.
//! Trusted explicit compiler only; hash validation precedes ANY execution,
//! including --version. There is no shell, PATH fallback, installer or download.
//! Linux/glibc >=2.28 only today; see platform.rs and resource README for Windows
//! prerequisites. Process limits are not a hostile-code/network sandbox.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CompletedSaleFacts, Result,
    archive::{self, ArchiveReference, FileDigest, VerifiedPreparedArchive},
    draft::{DraftReference, PreparedDraft},
    files,
    output::{self, PixelSize},
    platform,
    presentation::PresentationOverrides,
    rendered::RenderedSample,
    requests::{RequestKey, RequestTicket},
    require,
    resources::{self, ControlledResources, ResourceManifest},
    settings::{LogoChoice, SettingsSnapshot},
};

pub const RENDER_VERSION: &str = "invoice-render-sample-v1";
pub const OUTPUT_VALIDATION_VERSION: &str = "typst-classic-pdf-png-v1";
pub const MAX_PDF_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PNG_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_BUNDLE_BYTES: usize = 48 * 1024 * 1024;
const MAX_COMPILER_BYTES: usize = 128 * 1024 * 1024;
const LOG_LIMIT: usize = 64 * 1024;
const INPUT_LIMIT: usize = 4 * 1024 * 1024;
const MAX_WORK: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    A4,
    Thermal80,
    Thermal58,
}
impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Self::A4 => "a4",
            Self::Thermal80 => "thermal80",
            Self::Thermal58 => "thermal58",
        }
    }
    fn template(self) -> &'static str {
        match self {
            Self::A4 => "invoice-a4.typ",
            _ => "receipt-thermal.typ",
        }
    }
    fn width(self) -> u32 {
        match self {
            Self::A4 => 210,
            Self::Thermal80 => 80,
            Self::Thermal58 => 58,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CompilerConfig {
    pub executable: PathBuf,
    pub expected_sha256: String,
    /// Exact single line, e.g. `typst 0.15.1 (9dfd3a08)`, not a prefix match.
    pub expected_version: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompilerIdentity {
    pub sha256: String,
    pub version: String,
}
impl CompilerIdentity {
    pub(crate) fn validate(&self) -> Result<()> {
        require(
            files::valid_hash(&self.sha256)
                && self.version.starts_with("typst 0.15.1 (")
                && self.version.ends_with(')')
                && self.version.len() <= 96
                && self.version.bytes().all(|b| (32..=126).contains(&b)),
            "Configure the reviewed Typst 0.15.1 exact version and SHA-256",
        )
    }
    pub(crate) fn matches_version(&self, bytes: &[u8]) -> bool {
        let expected = self.version.as_bytes();
        bytes == expected
            || bytes
                .strip_suffix(b"\n")
                .is_some_and(|line| line.strip_suffix(b"\r").unwrap_or(line) == expected)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderLimits {
    pub wall_time: Duration,
    pub max_pages: usize,
    pub max_width: u32,
    pub max_height: u32,
    pub max_total_pixels: u64,
    pub max_output_bytes: usize,
}
impl Default for RenderLimits {
    fn default() -> Self {
        Self {
            wall_time: Duration::from_secs(60),
            max_pages: 12,
            max_width: 4096,
            max_height: 8192,
            max_total_pixels: 24_000_000,
            max_output_bytes: MAX_OUTPUT_BYTES,
        }
    }
}
impl RenderLimits {
    fn validate(&self) -> Result<()> {
        require(
            !self.wall_time.is_zero()
                && self.wall_time <= Duration::from_secs(120)
                && (1..=16).contains(&self.max_pages)
                && (1..=4096).contains(&self.max_width)
                && (1..=8192).contains(&self.max_height)
                && (1..=24_000_000).contains(&self.max_total_pixels)
                && (1..=MAX_OUTPUT_BYTES).contains(&self.max_output_bytes),
            "invalid or excessive invoice render limits",
        )
    }
    fn pages(&self, pages: &[PixelSize], preflight: bool) -> Result<()> {
        require(
            !pages.is_empty() && pages.len() <= self.max_pages,
            "invoice preview page count exceeds limit",
        )?;
        let mut pixels = 0_u64;
        for page in pages {
            let margin = u32::from(preflight);
            require(
                page.width > 0
                    && page.height > 0
                    && page.width + margin <= self.max_width
                    && page.height + margin <= self.max_height,
                "invoice preview page dimensions exceed limit",
            )?;
            pixels += u64::from(page.width + margin) * u64::from(page.height + margin);
        }
        require(
            pixels <= self.max_total_pixels,
            "invoice preview aggregate pixels exceed limit",
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "reference",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub enum RenderSource {
    CompletedSample(ArchiveReference),
    DraftSample(DraftReference),
}

impl RenderSource {
    pub fn namespace(&self) -> archive::ArchiveNamespace {
        match self {
            Self::CompletedSample(r) => r.namespace(),
            Self::DraftSample(r) => r.namespace(),
        }
    }
    pub fn document_id(&self) -> Uuid {
        match self {
            Self::CompletedSample(r) => r.document_id(),
            Self::DraftSample(r) => r.document_id(),
        }
    }
    pub fn revision(&self) -> i64 {
        match self {
            Self::CompletedSample(r) => r.revision(),
            Self::DraftSample(r) => r.revision(),
        }
    }
    pub fn is_draft(&self) -> bool {
        matches!(self, Self::DraftSample(_))
    }
    pub fn prepared_reference(&self) -> Option<&ArchiveReference> {
        match self {
            Self::CompletedSample(r) => Some(r),
            Self::DraftSample(_) => None,
        }
    }
    fn validate(&self) -> Result<()> {
        match self {
            Self::CompletedSample(r) => r.validate(),
            Self::DraftSample(r) => r.validate(),
        }
    }
    fn reference_name(&self) -> &'static str {
        match self {
            Self::CompletedSample(_) => "prepared-reference.json",
            Self::DraftSample(_) => "draft-reference.json",
        }
    }
    fn source_hash(&self) -> &str {
        match self {
            Self::CompletedSample(r) => r.source_hash(),
            Self::DraftSample(r) => r.source_hash(),
        }
    }
    fn reference_bytes(&self) -> Result<Vec<u8>> {
        match self {
            Self::CompletedSample(r) => files::json(r, 4096),
            Self::DraftSample(r) => files::json(r, 4096),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderBinding {
    pub(crate) schema_version: u32,
    pub(crate) stage: String,
    pub(crate) source: RenderSource,
    pub(crate) render_version: String,
    pub(crate) validation_version: String,
    pub(crate) format: Format,
    pub(crate) ppi: u16,
    pub(crate) compiler: CompilerIdentity,
    pub(crate) resources: ResourceManifest,
    pub(crate) inputs: BTreeMap<String, FileDigest>,
}
impl RenderBinding {
    pub fn source(&self) -> &RenderSource {
        &self.source
    }
    pub fn prepared_reference(&self) -> Option<&ArchiveReference> {
        self.source.prepared_reference()
    }
    pub fn format(&self) -> Format {
        self.format
    }
    pub fn ppi(&self) -> u16 {
        self.ppi
    }
    pub fn compiler(&self) -> &CompilerIdentity {
        &self.compiler
    }
    pub fn resource_manifest(&self) -> &ResourceManifest {
        &self.resources
    }
    pub fn content_hash(&self) -> Result<String> {
        self.validate()?;
        Ok(files::hash(&files::json(self, 32 * 1024)?))
    }
    /// Version-1 structural verification intentionally does NOT compare to
    /// today's templates/compiler/adapter or shop confirmation state.
    pub(crate) fn validate(&self) -> Result<()> {
        self.source.validate()?;
        self.compiler.validate()?;
        require(
            self.schema_version == 1
                && self.stage == "rendered-sample"
                && self.render_version == "invoice-render-sample-v1"
                && self.validation_version == "typst-classic-pdf-png-v1"
                && (72..=144).contains(&self.ppi),
            "unsupported rendered sample binding",
        )?;
        require(
            self.resources.schema_version == 1
                && matches!(
                    self.resources.resource_version.as_str(),
                    "invoice-kit-v1-offline" | "invoice-kit-v2-draft-offline"
                )
                && self
                    .resources
                    .files
                    .keys()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
                    == resources::RESOURCE_NAMES_V1.iter().copied().collect(),
            "unsupported rendered resource manifest",
        )?;
        let names: BTreeSet<_> = resources::RESOURCE_NAMES_V1
            .iter()
            .copied()
            .chain([
                "invoice.json",
                "business.json",
                "source.json",
                "settings.json",
                "presentation.json",
                "terms.json",
                self.source.reference_name(),
            ])
            .collect();
        require(
            self.inputs
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                == names,
            "missing or unapproved frozen render inputs",
        )?;
        let mut total = 0_u64;
        for (name, digest) in &self.inputs {
            safe_name(name)?;
            require(
                files::valid_hash(&digest.sha256) && digest.bytes <= INPUT_LIMIT as u64,
                "invalid frozen input digest",
            )?;
            total += digest.bytes;
        }
        require(
            total <= 8 * 1024 * 1024,
            "frozen render inputs exceed budget",
        )?;
        for (name, digest) in &self.resources.files {
            require(
                self.inputs.get(name) == Some(digest),
                "render resource/input binding mismatch",
            )?;
        }
        require(
            self.inputs["source.json"].sha256 == self.source.source_hash()
                && self.inputs[self.source.reference_name()].sha256
                    == files::hash(&self.source.reference_bytes()?),
            "render source/reference/input binding mismatch",
        )?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct RenderPlan {
    pub(crate) binding: RenderBinding,
    inputs: BTreeMap<String, Vec<u8>>,
    limits: RenderLimits,
}
impl RenderPlan {
    pub fn binding(&self) -> &RenderBinding {
        &self.binding
    }
    pub fn request_key(&self) -> Result<RequestKey> {
        RequestKey::for_render(&self.binding)
    }
}

#[derive(Clone, Debug)]
pub struct RenderWorkspace {
    root: PathBuf,
}
impl RenderWorkspace {
    pub fn create(root: &Path) -> Result<Self> {
        files::create_private_directory(root)?;
        Self::open(root)
    }
    pub fn open(root: &Path) -> Result<Self> {
        files::private_directory(root)?;
        files::names(root, MAX_WORK)?;
        Ok(Self {
            root: root.to_path_buf(),
        })
    }
    /// Failed private work is retained, never a rendered archive or UI-ready.
    pub fn pending_work(&self) -> Result<Vec<String>> {
        Ok(files::names(&self.root, MAX_WORK)?.into_iter().collect())
    }
}

pub struct Renderer {
    compiler: CompilerIdentity,
    binary: Vec<u8>,
    resources: ControlledResources,
    limits: RenderLimits,
    flight: Mutex<()>,
}
impl Renderer {
    pub fn new(
        config: CompilerConfig,
        resources: ControlledResources,
        limits: RenderLimits,
    ) -> Result<Self> {
        platform::supported()?;
        limits.validate()?;
        let compiler = CompilerIdentity {
            sha256: config.expected_sha256,
            version: config.expected_version,
        };
        compiler.validate()?;
        let binary = files::read_deployment(&config.executable,MAX_COMPILER_BYTES)
            .map_err(|_| "Invoice compiler unavailable/unsafe: configure an absolute reviewed executable path, expected SHA-256 and exact version; automatic download is disabled")?;
        require(
            files::hash(&binary) == compiler.sha256,
            "Invoice compiler SHA-256 mismatch: restore the reviewed binary; nothing was executed",
        )?;
        platform::validate_executable(&binary)?;
        Ok(Self {
            compiler,
            binary,
            resources,
            limits,
            flight: Mutex::new(()),
        })
    }

    pub fn plan_sample(
        &self,
        prepared: &VerifiedPreparedArchive,
        format: Format,
        ppi: u16,
    ) -> Result<RenderPlan> {
        require(
            (72..=144).contains(&ppi),
            "preview PPI must be between 72 and 144",
        )?;
        // This is NEW rendering, not exact reprint: validate the prepared DTO
        // against frozen source/overrides through its version-1 constructor.
        let facts: CompletedSaleFacts = files::decode(
            prepared
                .file_bytes("source.json")
                .ok_or("prepared source missing")?,
        )?;
        let settings: SettingsSnapshot = files::decode(
            prepared
                .file_bytes("settings.json")
                .ok_or("prepared settings missing")?,
        )?;
        let presentation: PresentationOverrides = files::decode(
            prepared
                .file_bytes("presentation.json")
                .ok_or("prepared presentation missing")?,
        )?;
        require(
            archive::prepare_sample(
                prepared.reference().namespace(),
                &facts,
                &settings,
                &presentation,
            )?
            .reference()
                == *prepared.reference(),
            "prepared sample does not match frozen source/settings/presentation",
        )?;
        let mut inputs = self.resources.bytes.clone();
        for name in [
            "source.json",
            "settings.json",
            "presentation.json",
            "terms.json",
            "invoice.json",
        ] {
            inputs.insert(
                name.to_owned(),
                prepared
                    .file_bytes(name)
                    .ok_or("prepared sample file missing")?
                    .to_vec(),
            );
        }
        self.plan_inputs(
            RenderSource::CompletedSample(prepared.reference().clone()),
            inputs,
            &settings,
            format,
            ppi,
        )
    }

    /// Separate frozen DRAFT source; cannot select or replace a completed
    /// prepared reference, assert settlement, or remove SAMPLE/DRAFT labels.
    pub fn plan_draft(
        &self,
        prepared: &PreparedDraft,
        format: Format,
        ppi: u16,
    ) -> Result<RenderPlan> {
        // Rebuild from the frozen draft bytes. This prevents an in-memory
        // PreparedDraft from being assembled by hand or reusing a completed
        // archive's labels, while never reading the live draft/party display.
        let facts: super::draft::DraftSaleFacts = files::decode(
            prepared
                .file_bytes("source.json")
                .ok_or("draft source missing")?,
        )?;
        let settings: SettingsSnapshot = files::decode(
            prepared
                .file_bytes("settings.json")
                .ok_or("draft settings missing")?,
        )?;
        let presentation: PresentationOverrides = files::decode(
            prepared
                .file_bytes("presentation.json")
                .ok_or("draft presentation missing")?,
        )?;
        let rebuilt = super::draft::prepare_sample(
            prepared.reference.namespace(),
            &facts,
            &settings,
            &presentation,
        )?;
        require(
            rebuilt.reference == prepared.reference && rebuilt.files == prepared.files,
            "draft sample does not match frozen source/settings/presentation",
        )?;
        let mut inputs = self.resources.bytes.clone();
        inputs.extend(rebuilt.files);
        self.plan_inputs(
            RenderSource::DraftSample(rebuilt.reference),
            inputs,
            &rebuilt.settings,
            format,
            ppi,
        )
    }

    fn plan_inputs(
        &self,
        source: RenderSource,
        mut inputs: BTreeMap<String, Vec<u8>>,
        settings: &SettingsSnapshot,
        format: Format,
        ppi: u16,
    ) -> Result<RenderPlan> {
        require(
            (72..=144).contains(&ppi),
            "preview PPI must be between 72 and 144",
        )?;
        inputs.insert(source.reference_name().into(), source.reference_bytes()?);
        let shop = settings.content();
        let terms: Vec<String> = files::decode(&inputs["terms.json"])?;
        let business = serde_json::json!({"schema-version":1,"confirmed":false,"name":shop.display_name,"legal-name":shop.legal_name,
            "address":shop.address,"phone":shop.contact,"email":shop.email,"gstin":shop.gstin,
            "logo":if shop.logo == LogoChoice::ReviewedKitV1 {"assets/logo.jpg"} else {""},
            "terms":terms,"thank-you":shop.thank_you,"signature-label":shop.signature_label,"accent":"A32124",
            "thermal":{"width-mm":format.width(),"margin-mm":4}});
        inputs.insert("business.json".into(), files::json(&business, 32 * 1024)?);
        let binding = RenderBinding {
            schema_version: 1,
            stage: "rendered-sample".into(),
            source,
            render_version: RENDER_VERSION.into(),
            validation_version: OUTPUT_VALIDATION_VERSION.into(),
            format,
            ppi,
            compiler: self.compiler.clone(),
            resources: self.resources.manifest.clone(),
            inputs: resources::digests(&inputs),
        };
        binding.validate()?;
        Ok(RenderPlan {
            binding,
            inputs,
            limits: self.limits.clone(),
        })
    }

    /// Uses ONLY this plan's immutable inputs for BOTH PDF and PNG compilation.
    /// Returns owned verified bytes; no mutable output pathname escapes.
    pub fn render(
        &self,
        plan: &RenderPlan,
        workspace: &RenderWorkspace,
        ticket: &RequestTicket,
    ) -> Result<RenderedSample> {
        let _flight = self
            .flight
            .try_lock()
            .map_err(|_| "invoice renderer busy: cancel/coalesce before retrying")?;
        let deadline = Instant::now() + self.limits.wall_time;
        check_progress(plan, ticket, deadline)?;
        require(
            plan.binding.compiler == self.compiler
                && plan.binding.resources == self.resources.manifest
                && plan.limits == self.limits,
            "render plan belongs to a different renderer configuration",
        )?;
        files::private_directory(&workspace.root)?;
        require(
            files::names(&workspace.root, MAX_WORK)?.len() < MAX_WORK,
            "invoice work budget exhausted: review retained failed work",
        )?;
        let work = workspace.root.join(Uuid::new_v4().to_string());
        files::create_private_directory(&work)?;
        for name in ["inputs", "tool", "output", "logs", "empty", "tmp"] {
            files::create_private_directory(&work.join(name))?;
        }
        for name in ["assets", "fonts"] {
            files::create_private_directory(&work.join("inputs").join(name))?;
        }
        let executable = work.join("tool/typst");
        files::write_new(&executable, &self.binary)?;
        platform::seal_file(&executable, true)?;
        platform::seal_directory(&work.join("tool"))?;
        for (name, bytes) in &plan.inputs {
            check_progress(plan, ticket, deadline)?;
            let path = resources::relative(&work.join("inputs"), name)?;
            files::write_new(&path, bytes)?;
            platform::seal_file(&path, false)?;
        }
        for name in ["assets", "fonts", ""] {
            platform::seal_directory(&work.join("inputs").join(name))?;
        }
        platform::seal_directory(&work.join("empty"))?;
        self.verify_inputs(plan, &work)?;
        let mut version = self.command(&executable, &work);
        version.arg("--version");
        let version_bytes = self.run(version, plan, &work, "version", deadline, ticket)?;
        require(
            self.compiler.matches_version(&version_bytes),
            "Invoice compiler exact version mismatch; no PDF/preview published",
        )?;
        self.verify_inputs(plan, &work)?;
        let mut pdf = self.compile_command(plan, &executable, &work);
        pdf.args(["--format", "pdf", "--pdf-standard", "1.7"])
            .arg(work.join("inputs").join(plan.binding.format.template()))
            .arg(work.join("output/invoice.pdf"));
        self.run(pdf, plan, &work, "pdf", deadline, ticket)?;
        self.verify_inputs(plan, &work)?;
        let pdf_bytes = files::read(&work.join("output/invoice.pdf"), MAX_PDF_BYTES)?;
        let geometry = output::pdf(&pdf_bytes, plan.binding.ppi)?;
        self.limits.pages(&geometry, true)?;
        // Paper width and A4 height are independent sanity checks, including
        // variable-height thermal output before any raster allocation.
        let width = (f64::from(plan.binding.format.width()) / 25.4 * f64::from(plan.binding.ppi))
            .ceil() as u32;
        for page in &geometry {
            require(
                page.width.abs_diff(width) <= 1,
                "PDF paper width does not match selected format",
            )?;
            if plan.binding.format == Format::A4 {
                let height = (297.0 / 25.4 * f64::from(plan.binding.ppi)).ceil() as u32;
                require(page.height.abs_diff(height) <= 1, "PDF A4 height mismatch")?;
            }
        }
        platform::seal_file(&work.join("output/invoice.pdf"), false)?;
        let mut png = self.compile_command(plan, &executable, &work);
        png.args(["--format", "png", "--ppi"])
            .arg(plan.binding.ppi.to_string())
            .arg(work.join("inputs").join(plan.binding.format.template()))
            .arg(work.join("output/page-{p}.png"));
        self.run(png, plan, &work, "png", deadline, ticket)?;
        self.verify_inputs(plan, &work)?;
        require(
            files::read(&work.join("output/invoice.pdf"), MAX_PDF_BYTES)? == pdf_bytes,
            "PDF changed during preview generation",
        )?;
        let expected_names: BTreeSet<_> = (1..=geometry.len())
            .map(|p| format!("page-{p}.png"))
            .chain(["invoice.pdf".into()])
            .collect();
        require(
            files::names(&work.join("output"), 18)? == expected_names,
            "compiler produced missing/extra preview pages",
        )?;
        let mut files = plan.inputs.clone();
        files.insert("invoice.pdf".into(), pdf_bytes);
        let mut pages = Vec::new();
        for (i, expected) in geometry.iter().copied().enumerate() {
            check_progress(plan, ticket, deadline)?;
            let name = format!("page-{}.png", i + 1);
            let bytes = files::read(&work.join("output").join(&name), MAX_PNG_BYTES)?;
            pages.push(output::png(&bytes, expected)?);
            files.insert(name, bytes);
            check_progress(plan, ticket, deadline)?;
        }
        self.limits.pages(&pages, false)?;
        for phase in ["version", "pdf", "png"] {
            for stream in ["stdout", "stderr"] {
                let name = format!("{phase}.{stream}");
                files.insert(
                    name.clone(),
                    files::read(&work.join("logs").join(name), LOG_LIMIT)?,
                );
            }
        }
        files.insert(
            "render-binding.json".into(),
            files::json(&plan.binding, 32 * 1024)?,
        );
        files.insert(
            "resource-manifest.json".into(),
            files::json(&plan.binding.resources, 16 * 1024)?,
        );
        check_progress(plan, ticket, deadline)?;
        let rendered = RenderedSample::from_verified(plan.binding.clone(), pages, files)?;
        check_progress(plan, ticket, deadline)?;
        platform::remove_work(&work, 0)?;
        check_progress(plan, ticket, deadline)?;
        Ok(rendered)
    }

    fn command(&self, executable: &Path, work: &Path) -> Command {
        let mut command = Command::new(executable);
        command
            .current_dir(work.join("inputs"))
            .env_clear()
            .env("SOURCE_DATE_EPOCH", "0")
            .env("TZ", "UTC")
            .env("LANG", "C")
            .env("HOME", work.join("empty"))
            .env("XDG_CACHE_HOME", work.join("empty"))
            .env("XDG_DATA_HOME", work.join("empty"))
            .env("TMPDIR", work.join("tmp"));
        command
    }
    fn compile_command(&self, plan: &RenderPlan, executable: &Path, work: &Path) -> Command {
        let mut command = self.command(executable, work);
        command
            .args(["compile", "--root"])
            .arg(work.join("inputs"))
            .arg("--font-path")
            .arg(work.join("inputs/fonts"))
            .arg("--ignore-system-fonts")
            .arg("--package-path")
            .arg(work.join("empty"))
            .arg("--package-cache-path")
            .arg(work.join("empty"))
            .args([
                "--creation-timestamp",
                "0",
                "--jobs",
                "1",
                "--input",
                "business=business.json",
                "--input",
                "invoice=invoice.json",
            ]);
        if plan.binding.format != Format::A4 {
            command
                .arg("--input")
                .arg(format!("thermal-width={}", plan.binding.format.width()));
        }
        command
    }
    fn verify_inputs(&self, plan: &RenderPlan, work: &Path) -> Result<()> {
        require(
            files::names(work, 6)?
                == ["inputs", "tool", "output", "logs", "empty", "tmp"]
                    .map(str::to_owned)
                    .into(),
            "compiler work has unapproved root entries",
        )?;
        require(
            files::names(&work.join("tool"), 1)? == ["typst".to_owned()].into(),
            "private compiler directory changed",
        )?;
        platform::require_sealed(&work.join("tool"), true)?;
        platform::require_sealed(&work.join("tool/typst"), true)?;
        let input_root = work.join("inputs");
        let expected_names: BTreeSet<_> = plan
            .binding
            .inputs
            .keys()
            .map(|name| name.split('/').next().unwrap_or("").to_owned())
            .collect();
        require(
            files::names(&input_root, 32)? == expected_names,
            "frozen render input tree changed",
        )?;
        platform::require_sealed(&input_root, true)?;
        for subdir in ["assets", "fonts"] {
            let names: BTreeSet<_> = plan
                .binding
                .inputs
                .keys()
                .filter_map(|name| name.strip_prefix(&format!("{subdir}/")).map(str::to_owned))
                .collect();
            require(
                files::names(&input_root.join(subdir), 8)? == names,
                "frozen resource tree changed",
            )?;
            platform::require_sealed(&input_root.join(subdir), true)?;
        }
        require(
            files::hash(&files::read(&work.join("tool/typst"), MAX_COMPILER_BYTES)?)
                == self.compiler.sha256,
            "private staged compiler changed",
        )?;
        for (name, digest) in &plan.binding.inputs {
            let path = resources::relative(&input_root, name)?;
            platform::require_sealed(&path, false)?;
            let bytes = files::read(&path, INPUT_LIMIT)?;
            require(
                bytes.len() as u64 == digest.bytes && files::hash(&bytes) == digest.sha256,
                "frozen render input changed",
            )?;
        }
        require(
            files::names(&work.join("empty"), 1)?.is_empty()
                && files::names(&work.join("tmp"), 1)?.is_empty(),
            "compiler used unreviewed packages or temporary inputs",
        )?;
        platform::require_sealed(&work.join("empty"), true)?;
        Ok(())
    }
    fn run(
        &self,
        mut command: Command,
        plan: &RenderPlan,
        work: &Path,
        phase: &str,
        deadline: Instant,
        ticket: &RequestTicket,
    ) -> Result<Vec<u8>> {
        check_progress(plan, ticket, deadline)?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(files::new_output(
                &work.join("logs").join(format!("{phase}.stdout")),
            )?))
            .stderr(Stdio::from(files::new_output(
                &work.join("logs").join(format!("{phase}.stderr")),
            )?));
        platform::configure(
            &mut command,
            platform::ChildLimits {
                cpu_seconds: 20,
                memory_bytes: 1024 * 1024 * 1024,
                file_bytes: MAX_PDF_BYTES as u64,
            },
        )?;
        struct Running(Child);
        impl Drop for Running {
            fn drop(&mut self) {
                platform::terminate_and_reap(&mut self.0);
            }
        }
        let mut child = Running(command.spawn().map_err(|_| "Invoice compiler could not start from private staging; verify executable/deployment support")?);
        loop {
            check_progress(plan, ticket, deadline)?;
            let mut entries = 0;
            let mut bytes = 0;
            scan_work(
                work,
                0,
                &mut entries,
                &mut bytes,
                self.limits.max_output_bytes,
            )?;
            if let Some(status) = child.0.try_wait()? {
                // Drop kills any same-group descendants even on normal exit.
                require(
                    status.success(),
                    "invoice compiler failed; review retained private diagnostics, no PDF/preview published",
                )?;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(child);
        // A fast-exiting child can finish between the preceding scan and wait.
        // Enforce the same aggregate/per-file limits after all writers are dead.
        scan_work(work, 0, &mut 0, &mut 0, self.limits.max_output_bytes)?;
        check_progress(plan, ticket, deadline)?;
        let stderr = files::read(
            &work.join("logs").join(format!("{phase}.stderr")),
            LOG_LIMIT,
        )?;
        require(
            stderr.is_empty(),
            "invoice compiler warnings require review; no PDF/preview published",
        )?;
        let stdout = files::read(
            &work.join("logs").join(format!("{phase}.stdout")),
            LOG_LIMIT,
        )?;
        require(
            phase == "version" || stdout.is_empty(),
            "unexpected invoice compiler output; no preview published",
        )?;
        self.verify_inputs(plan, work)?;
        check_progress(plan, ticket, deadline)?;
        Ok(stdout)
    }
}

pub(crate) fn safe_name(name: &str) -> Result<()> {
    let path = Path::new(name);
    require(
        !name.is_empty()
            && name.len() <= 128
            && path.components().count() <= 2
            && path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "unsafe render manifest path",
    )
}
fn check_ticket(plan: &RenderPlan, ticket: &RequestTicket) -> Result<()> {
    ticket.check()?;
    require(
        *ticket.key() == plan.request_key()?,
        "invoice request stage/spec does not match render plan",
    )
}

fn check_progress(plan: &RenderPlan, ticket: &RequestTicket, deadline: Instant) -> Result<()> {
    check_ticket(plan, ticket)?;
    require(
        Instant::now() < deadline,
        "invoice render deadline exceeded; no PDF/preview published",
    )
}

fn scan_work(
    root: &Path,
    depth: usize,
    entries: &mut usize,
    bytes: &mut usize,
    output_limit: usize,
) -> Result<()> {
    require(depth <= 3, "compiler work directory depth exceeds limit")?;
    for name in files::names(root, 64)? {
        *entries += 1;
        require(*entries <= 96, "compiler work entry count exceeds limit")?;
        let path = root.join(&name);
        let metadata = std::fs::symlink_metadata(&path)?;
        require(
            !metadata.file_type().is_symlink(),
            "compiler work contains a symlink",
        )?;
        if metadata.is_dir() {
            scan_work(&path, depth + 1, entries, bytes, output_limit)?;
        } else {
            let parent = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .unwrap_or("");
            let limit = if parent == "tool" {
                MAX_COMPILER_BYTES
            } else if parent == "logs" {
                LOG_LIMIT
            } else if parent == "output" {
                MAX_PDF_BYTES
            } else {
                INPUT_LIMIT
            };
            let size = files::check_file(&path, limit)? as usize;
            if parent == "output" || parent == "logs" {
                *bytes = bytes
                    .checked_add(size)
                    .ok_or("compiler output byte overflow")?;
                require(
                    *bytes <= output_limit,
                    "compiler aggregate output exceeds limit",
                )?;
            }
        }
    }
    Ok(())
}
