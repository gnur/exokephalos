//! Explicit, authenticated self-update transactions. No workspace is opened.

mod migration;
mod release;
mod service;
mod transaction;

use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, ensure};
use clap::Args;
use xo_config::Kind;

pub use migration::produce as produce_migration_plan;

#[derive(Debug, Args)]
// Clap flags are mutually constrained above; a boolean is its idiomatic API.
#[allow(clippy::struct_excessive_bools)]
pub struct Options {
    /// Check authenticated release metadata without changing installed files.
    #[arg(long, conflicts_with_all = ["dry_run", "recover", "yes"])]
    pub check: bool,
    /// Stage and validate an upgrade without changing installed files/services.
    #[arg(long, conflicts_with_all = ["recover", "yes"])]
    pub dry_run: bool,
    /// Select a UTC timestamp release instead of the latest stable release.
    #[arg(long, conflicts_with = "recover")]
    pub version: Option<String>,
    /// Accept routine confirmation, never integrity or manual-migration blockers.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Explicit native config file instead of ~/.config/xo/config.scm.
    #[arg(long, conflicts_with = "recover")]
    pub config: Option<PathBuf>,
    /// Explicit daemon config; must agree with discovered service arguments.
    #[arg(long, conflicts_with = "recover")]
    pub syncd_config: Option<PathBuf>,
    /// Also inspect a custom systemd unit (user and system managers).
    #[arg(long, conflicts_with = "recover")]
    pub service: Vec<String>,
    /// Restore an interrupted transaction from its durable local journal.
    #[arg(long)]
    pub recover: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Outcome {
    Current,
    Updated,
    Available,
    HandedOff,
}

struct Installation {
    directory: PathBuf,
    binaries: Vec<PathBuf>,
    hashes: Vec<String>,
}

impl Installation {
    fn detect(check_versions: bool) -> Result<Self> {
        let executable = std::fs::canonicalize(std::env::current_exe()?)?;
        let directory = executable
            .parent()
            .context("executable has no installation directory")?
            .to_path_buf();
        ensure!(
            executable
                .file_name()
                .is_some_and(|name| name == release::binary("xo").as_str()),
            "self-update requires the installed executable to be named {}",
            release::binary("xo")
        );
        let display = directory.to_string_lossy().replace('\\', "/");
        for marker in [
            "/nix/store/",
            "/Cellar/",
            "/snap/",
            "/.cargo/bin",
            "/target/debug",
            "/target/release",
        ] {
            ensure!(
                !display.contains(marker),
                "this is a source/package-managed installation; update it with its installation manager or bootstrap a native release with install.sh"
            );
        }
        ensure!(
            !matches!(display.as_str(), "/usr/bin" | "/bin"),
            "system package directory: use your package manager"
        );
        ensure!(
            !Path::new("/.dockerenv").exists() && !Path::new("/run/.containerenv").exists(),
            "container installation: pull and recreate the container with its existing volumes; do not self-update an image"
        );
        let mut binaries = Vec::new();
        let mut hashes = Vec::new();
        for component in ["xo", "xo-lsp", "xo-syncd"] {
            let path = directory.join(release::binary(component));
            if !path.exists() {
                continue;
            }
            ensure!(
                std::fs::canonicalize(&path)? == path,
                "component {} links to another installation; use its installation manager",
                path.display()
            );
            if check_versions {
                let output = Command::new(&path).arg("--version").output()?;
                ensure!(
                    output.status.success()
                        && String::from_utf8_lossy(&output.stdout).trim()
                            == format!("{component} {}", xo_core::version::VERSION),
                    "mixed component versions in {}; bring them to one release before self-updating",
                    directory.display()
                );
            }
            hashes.push(release::hash(&path)?);
            binaries.push(path);
        }
        Ok(Self {
            directory,
            binaries,
            hashes,
        })
    }

    fn syncd(&self) -> PathBuf {
        self.directory.join(release::binary("xo-syncd"))
    }
}

pub fn run(options: &Options) -> Result<Outcome> {
    release::target()?;
    let installation = Installation::detect(!options.recover)?;
    let home = crate::config::home_dir()?;
    if options.recover {
        return recover(&installation, &home, options.yes);
    }
    ensure!(
        !transaction::incomplete(&installation.directory)?,
        "an interrupted update requires `xo update --recover`; do not remove its journal/backups"
    );
    let client = release::client()?;
    let selected = release::resolve(&client, options.version.as_deref())?;
    let current = xo_core::version::VERSION;
    ensure!(
        !release::timestamp(current) || selected.tag_name.as_str() >= current,
        "downgrades are not supported; configuration/state rollback compatibility is not guaranteed"
    );
    println!(
        "Platform: {}\nInstallation: {}\nRelease: {current} → {}",
        release::target()?,
        installation.directory.display(),
        selected.tag_name
    );
    let temporary = tempfile::tempdir()?;
    transaction::make_private(temporary.path())?;
    let manifest = release::manifest(&client, &selected, temporary.path())?;
    if options.check {
        println!(
            "Authenticated target schemas: native {}, daemon {}. Use --dry-run for target-version config/runtime validation.",
            manifest.native_schema, manifest.syncd_schema
        );
        return Ok(if selected.tag_name == current {
            println!("Already at the latest selected release.");
            Outcome::Current
        } else {
            println!("Update available.");
            Outcome::Available
        });
    }
    ensure!(
        options.service.is_empty() || cfg!(target_os = "linux"),
        "--service selects systemd units and is only supported on Linux"
    );
    let services = if installation.syncd().is_file() {
        service::discover(&installation.syncd(), &home, &options.service)?
    } else {
        Vec::new()
    };
    service::ensure_no_unmanaged(&installation.binaries, &services, std::process::id())?;
    let request = configurations(options, &installation, &home, &services)?;
    if selected.tag_name == current
        && !options.dry_run
        && migration::plan(&request)?
            .files
            .iter()
            .all(|file| !file.changed)
    {
        println!("Already current; no configuration migrations needed.");
        return Ok(Outcome::Current);
    }
    println!("Downloading and validating the target release before stopping services…");
    release::archive(&client, &selected, &manifest, temporary.path())?;
    let prepared = preflight(
        temporary.path(),
        &installation,
        &request,
        services,
        &manifest,
        &selected,
    )?;
    transaction::preflight_storage(&installation.directory, &prepared.files)?;
    if options.dry_run {
        println!("Dry run passed. No installed files or services changed.");
        return Ok(Outcome::Available);
    }
    apply_prepared(
        temporary.path(),
        &installation,
        &home,
        selected.tag_name,
        prepared,
        options.yes,
    )
}

fn recover(installation: &Installation, home: &Path, yes: bool) -> Result<Outcome> {
    confirm(
        yes,
        "Restore the interrupted update's original files and running services?",
    )?;
    #[cfg(windows)]
    {
        let _ = home;
        handoff(
            &installation.directory.join(transaction::WORK_DIRECTORY),
            true,
        )
    }
    #[cfg(not(windows))]
    {
        let _lock = transaction::lock(&installation.directory)?;
        let directory = installation.directory.join(transaction::WORK_DIRECTORY);
        let mut journal =
            transaction::read(&directory).context("no usable interrupted update journal")?;
        if journal.services_touched {
            service::refresh_recovery(&mut journal.services, &installation.syncd(), home)?;
        }
        service::ensure_no_unmanaged(
            &installation.binaries,
            &journal.services,
            std::process::id(),
        )?;
        transaction::rollback(&directory, &mut journal, &service::NativeManager)?;
        println!(
            "Recovery verified. Original files and previously running services restored. Backups: {}",
            directory.display()
        );
        Ok(Outcome::Updated)
    }
}

struct PreparedUpdate {
    files: Vec<(PathBuf, PathBuf)>,
    expected: Vec<String>,
    services: Vec<service::Service>,
}

fn preflight(
    staged: &Path,
    installation: &Installation,
    request: &migration::Request,
    mut services: Vec<service::Service>,
    manifest: &release::Manifest,
    selected: &release::Release,
) -> Result<PreparedUpdate> {
    let plan = migration::target_plan(staged, request)?;
    ensure!(
        plan.native_schema == manifest.native_schema && plan.syncd_schema == manifest.syncd_schema,
        "manifest and target configuration schema inventory differ"
    );
    let mut files = Vec::new();
    let mut expected = Vec::new();
    for (binary, hash) in installation.binaries.iter().zip(&installation.hashes) {
        files.push((
            binary.clone(),
            staged.join(binary.file_name().context("binary name")?),
        ));
        expected.push(hash.clone());
    }
    let mut candidates = std::collections::BTreeMap::new();
    for (index, file) in plan.files.iter().enumerate() {
        println!("Config {}: {}", file.path.display(), file.summary);
        let candidate = staged.join(format!("config-{index}.scm"));
        std::fs::write(&candidate, &file.document)?;
        candidates.insert(file.path.clone(), candidate.clone());
        files.push((file.path.clone(), candidate));
        expected.push(file.original_hash.clone());
    }
    for service in &mut services {
        service.expected_version = Some(selected.tag_name.clone());
        service.rollback_version = Some(xo_core::version::VERSION.into());
        let source = migration::service_config(service, &request.home)?;
        let canonical = std::fs::canonicalize(&source).ok();
        let candidate = canonical.as_ref().and_then(|path| candidates.get(path));
        service.rollback_health_url = Some(migration::validate_service(
            &installation.directory,
            service,
            canonical.as_deref(),
        )?);
        service.health_url = Some(migration::validate_service(
            staged,
            service,
            candidate.map(PathBuf::as_path),
        )?);
        println!(
            "Service {}: {}",
            service.name,
            if service.running {
                "stop, update, restart and verify"
            } else {
                "leave stopped"
            }
        );
    }
    Ok(PreparedUpdate {
        files,
        expected,
        services,
    })
}

fn apply_prepared(
    staged: &Path,
    installation: &Installation,
    home: &Path,
    version: String,
    prepared: PreparedUpdate,
    yes: bool,
) -> Result<Outcome> {
    confirm(
        yes,
        "Apply this update in place (with backups and automatic recovery on failure)?",
    )?;
    let _lock = transaction::lock(&installation.directory)?;
    for service in &prepared.services {
        service::recheck(service, &installation.syncd(), home)?;
    }
    service::ensure_no_unmanaged(
        &installation.binaries,
        &prepared.services,
        std::process::id(),
    )?;
    for ((destination, _), hash) in prepared.files.iter().zip(&prepared.expected) {
        ensure!(
            release::hash(destination)? == *hash,
            "{} changed during preflight; retry",
            destination.display()
        );
    }
    let directory = transaction::workspace(&installation.directory)?;
    transaction::copy_helper(
        &staged.join(release::binary("xo")),
        &directory.join(release::binary("helper")),
    )?;
    let journal = transaction::prepare(&directory, version, &prepared.files, prepared.services)?;
    for (replacement, expected) in journal.replacements.iter().zip(&prepared.expected) {
        ensure!(
            replacement.original_hash == *expected,
            "destination changed during transaction preparation; recover this prepared transaction and retry"
        );
    }
    for service in &journal.services {
        service::recheck(service, &installation.syncd(), home)?;
    }
    #[cfg(windows)]
    {
        // A copy outside the destination path can replace xo.exe after this
        // process exits. Everything needed is persisted before handoff.
        return handoff(&directory, false);
    }
    #[cfg(not(windows))]
    {
        let mut journal = journal;
        transaction::execute(&directory, &mut journal, &service::NativeManager)?;
        println!(
            "Updated to {}. Previously running services verified. Backups: {}",
            journal.version,
            directory.display()
        );
        Ok(Outcome::Updated)
    }
}

fn configurations(
    options: &Options,
    installation: &Installation,
    home: &Path,
    services: &[service::Service],
) -> Result<migration::Request> {
    let mut files = Vec::new();
    let native = options
        .config
        .clone()
        .unwrap_or_else(|| crate::config::config_path(home));
    add_config(&mut files, Kind::Native, &native, options.config.is_some())?;
    let daemon = options
        .syncd_config
        .clone()
        .unwrap_or_else(|| xo_config::syncd::default_path(home));
    if installation.syncd().exists() || options.syncd_config.is_some() {
        add_config(
            &mut files,
            Kind::Syncd,
            &daemon,
            options.syncd_config.is_some(),
        )?;
    }
    for service in services {
        let path = migration::service_config(service, home)?;
        if options.syncd_config.is_some() {
            ensure!(
                std::fs::canonicalize(&path)? == std::fs::canonicalize(&daemon)?,
                "--syncd-config disagrees with service {}; update the service's actual configuration instead",
                service.name
            );
        }
        let explicit = service
            .arguments
            .iter()
            .any(|arg| arg == "--config" || arg.starts_with("--config="));
        add_config(&mut files, Kind::Syncd, &path, explicit)?;
    }
    Ok(migration::Request {
        protocol: xo_config::UPDATE_PROTOCOL,
        home: home.to_path_buf(),
        files,
    })
}

fn add_config(
    files: &mut Vec<migration::Input>,
    kind: Kind,
    path: &Path,
    required: bool,
) -> Result<()> {
    if !path.exists() && !required {
        return Ok(());
    }
    let path = std::fs::canonicalize(path)
        .with_context(|| format!("cannot locate configuration {}", path.display()))?;
    if let Some(existing) = files.iter().find(|file| file.path == path) {
        ensure!(
            existing.kind == kind,
            "one file cannot be both native and daemon configuration"
        );
    } else {
        files.push(migration::Input { kind, path });
    }
    Ok(())
}

fn confirm(yes: bool, message: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    ensure!(
        std::io::stdin().is_terminal(),
        "noninteractive update requires --yes; no installed files or services changed"
    );
    print!("{message} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    ensure!(
        matches!(answer.trim(), "y" | "Y" | "yes"),
        "update cancelled; no installed files or services changed"
    );
    Ok(())
}

#[cfg(windows)]
fn handoff(directory: &Path, recover: bool) -> Result<Outcome> {
    let mut command = Command::new(directory.join("helper.exe"));
    command
        .arg("update-apply")
        .arg("--directory")
        .arg(directory)
        .arg("--parent-pid")
        .arg(std::process::id().to_string());
    if recover {
        command.arg("--recover");
    }
    command
        .spawn()
        .context("could not start Windows replacement helper; installed files unchanged")?;
    println!(
        "Update handed to the helper; it will finish after this process exits. This is not a completion report. Check {} for the final outcome.",
        directory.join("result.txt").display()
    );
    Ok(Outcome::HandedOff)
}

/// Internal replacement/recovery helper; never opens a workspace or logs in.
pub fn apply_helper(directory: &Path, parent_pid: u32, recover: bool) -> Result<()> {
    let result = finish_helper(directory, parent_pid, recover);
    let status = match &result {
        Ok(status) => status.clone(),
        Err(error) => format!("FAILED: {error:#}"),
    };
    std::fs::write(directory.join("result.txt"), &status)?;
    println!("{status}");
    result.map(|_| ())
}

fn finish_helper(directory: &Path, parent_pid: u32, recover: bool) -> Result<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while service::process_exists(parent_pid) {
        ensure!(
            std::time::Instant::now() < deadline,
            "parent updater did not exit; installed files unchanged"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let installation = directory
        .parent()
        .context("missing installation directory")?;
    ensure!(
        directory == installation.join(transaction::WORK_DIRECTORY),
        "invalid helper journal directory"
    );
    let _lock = transaction::lock(installation)?;
    let mut journal = transaction::read(directory)?;
    let paths = journal
        .replacements
        .iter()
        .map(|replacement| replacement.path.clone())
        .collect::<Vec<_>>();
    let result = (|| {
        let home = crate::config::home_dir()?;
        let executable = installation.join(release::binary("xo-syncd"));
        if recover && journal.services_touched {
            service::refresh_recovery(&mut journal.services, &executable, &home)?;
        } else if !recover {
            for service in &journal.services {
                service::recheck(service, &executable, &home)?;
            }
        }
        service::ensure_no_unmanaged(&paths, &journal.services, parent_pid)?;
        if recover {
            transaction::rollback(directory, &mut journal, &service::NativeManager)
        } else {
            transaction::execute(directory, &mut journal, &service::NativeManager)
        }
    })();
    result?;
    Ok(format!(
        "Completed: {:?}, release {}",
        journal.phase, journal.version
    ))
}

/// Release tooling uses the executable's inventory, not duplicated constants.
#[must_use]
pub fn inventory() -> serde_json::Value {
    serde_json::json!({
        "protocol": xo_config::UPDATE_PROTOCOL,
        "state_epoch": release::STATE_EPOCH,
        "native_schema": xo_config::NATIVE_SCHEMA,
        "native_read_schemas": xo_config::NATIVE_READ_SCHEMAS,
        "native_schema_history": xo_config::NATIVE_SCHEMA_HISTORY,
        "syncd_schema": xo_config::SYNCD_SCHEMA,
        "syncd_schema_history": xo_config::SYNCD_SCHEMA_HISTORY,
        "migrations": xo_config::RULES.iter().map(|rule| serde_json::json!({
            "kind": rule.kind, "from": rule.from, "to": rule.to,
            "manual": rule.manual,
        })).collect::<Vec<_>>()
    })
}
