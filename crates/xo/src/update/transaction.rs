use std::fs::{File, OpenOptions};
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use fs2::FileExt as _;
use serde::{Deserialize, Serialize};

use super::release::hash;
use super::service::{Manager, Service};

pub const WORK_DIRECTORY: &str = ".xo-update";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Phase {
    Prepared,
    Applying,
    Restarting,
    RollingBack,
    Committed,
    Recovered,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Replacement {
    pub path: PathBuf,
    pub backup: PathBuf,
    pub candidate: PathBuf,
    pub original_hash: String,
    pub candidate_hash: String,
    pub intent: bool,
    #[cfg(windows)]
    #[serde(default)]
    pub acl: Option<String>,
    #[cfg(unix)]
    pub mode: u32,
    #[cfg(unix)]
    pub uid: u32,
    #[cfg(unix)]
    pub gid: u32,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Journal {
    pub protocol: u16,
    pub version: String,
    pub phase: Phase,
    pub replacements: Vec<Replacement>,
    pub services: Vec<Service>,
    #[serde(default)]
    pub services_touched: bool,
}

pub fn lock(installation: &Path) -> Result<File> {
    let path = installation.join(".xo-update.lock");
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path).context("installation is not writable; use its owning account/installation manager (no implicit sudo)")?;
    file.try_lock_exclusive()
        .context("another updater is already running for this installation")?;
    Ok(file)
}

pub fn read(directory: &Path) -> Result<Journal> {
    let bytes = std::fs::read(directory.join("journal.json"))?;
    ensure!(
        bytes.len() <= 2 * 1024 * 1024,
        "update journal is too large"
    );
    let journal: Journal = serde_json::from_slice(&bytes)?;
    ensure!(
        journal.protocol == xo_config::UPDATE_PROTOCOL,
        "unsupported recovery journal; use the updater release that created it"
    );
    for (index, replacement) in journal.replacements.iter().enumerate() {
        ensure!(
            replacement.path.is_absolute(),
            "journal has a relative destination"
        );
        ensure!(
            replacement.backup == directory.join(format!("backup-{index}"))
                && replacement.candidate == directory.join(format!("candidate-{index}")),
            "invalid journal backup/candidate paths"
        );
    }
    Ok(journal)
}

pub fn incomplete(installation: &Path) -> Result<bool> {
    let directory = installation.join(WORK_DIRECTORY);
    if !directory.exists() {
        return Ok(false);
    }
    if !directory.join("journal.json").exists() {
        bail!(
            "unfinished staging at {}; inspect it and move it aside before retrying (no services are stopped before a journal exists)",
            directory.display()
        );
    }
    Ok(!matches!(
        read(&directory)?.phase,
        Phase::Committed | Phase::Recovered
    ))
}

pub fn workspace(installation: &Path) -> Result<PathBuf> {
    ensure!(
        !incomplete(installation)?,
        "an interrupted update needs `xo update --recover` before another update"
    );
    let directory = installation.join(WORK_DIRECTORY);
    if directory.exists() {
        let archive = installation.join(format!(
            ".xo-update-backup-{}",
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        std::fs::rename(&directory, archive)?;
        sync_directory(installation)?;
    }
    std::fs::create_dir(&directory)?;
    make_private(&directory)?;
    Ok(directory)
}

pub fn make_private(directory: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    private_windows_directory(directory)?;
    Ok(())
}

pub fn prepare(
    directory: &Path,
    version: String,
    files: &[(PathBuf, PathBuf)],
    services: Vec<Service>,
) -> Result<Journal> {
    let mut replacements = Vec::new();
    for (index, (destination, source)) in files.iter().enumerate() {
        ensure!(
            std::fs::canonicalize(destination)? == *destination,
            "destination symlink changed"
        );
        let metadata = std::fs::metadata(destination)?;
        ensure!(
            metadata.is_file() && !metadata.permissions().readonly(),
            "destination is not a writable regular file: {}",
            destination.display()
        );
        // Check the destination filesystem/permissions before any service stop.
        let probe =
            tempfile::NamedTempFile::new_in(destination.parent().context("destination parent")?)?;
        probe.as_file().sync_all()?;
        let backup = directory.join(format!("backup-{index}"));
        let candidate = directory.join(format!("candidate-{index}"));
        let original_hash = hash(destination)?;
        durable_copy(destination, &backup)?;
        ensure!(
            hash(&backup)? == original_hash && hash(destination)? == original_hash,
            "file changed during backup; retry"
        );
        durable_copy(source, &candidate)?;
        replacements.push(Replacement {
            path: destination.clone(),
            backup,
            candidate_hash: hash(&candidate)?,
            candidate,
            original_hash,
            intent: false,
            #[cfg(windows)]
            acl: Some(windows_acl(destination)?),
            #[cfg(unix)]
            mode: metadata.mode(),
            #[cfg(unix)]
            uid: metadata.uid(),
            #[cfg(unix)]
            gid: metadata.gid(),
        });
    }
    let journal = Journal {
        protocol: xo_config::UPDATE_PROTOCOL,
        version,
        phase: Phase::Prepared,
        replacements,
        services,
        services_touched: false,
    };
    save(directory, &journal)?;
    Ok(journal)
}

fn durable_copy(source: &Path, destination: &Path) -> Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    // Keep the write handle through FlushFileBuffers: flushing a read-only
    // File::open handle is not portable to Windows.
    let mut output = options.open(destination)?;
    std::io::copy(&mut File::open(source)?, &mut output)?;
    output.flush()?;
    output.sync_all()?;
    Ok(())
}

pub fn copy_helper(source: &Path, destination: &Path) -> Result<()> {
    durable_copy(source, destination)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(destination, std::fs::Permissions::from_mode(0o700))?;
        File::open(destination)?.sync_all()?;
    }
    Ok(())
}

/// Probe temporary files only, not installed files, including during dry runs.
pub fn preflight_storage(installation: &Path, files: &[(PathBuf, PathBuf)]) -> Result<()> {
    let mut needed = 1024 * 1024_u64;
    let mut directories = std::collections::BTreeSet::from([installation.to_path_buf()]);
    for (destination, source) in files {
        let metadata = std::fs::metadata(destination)?;
        ensure!(
            metadata.is_file() && !metadata.permissions().readonly(),
            "{} is not a writable regular file",
            destination.display()
        );
        let candidate_size = std::fs::metadata(source)?.len();
        needed = needed
            .checked_add(metadata.len())
            .and_then(|bytes| bytes.checked_add(candidate_size.checked_mul(3)?))
            .context("invalid update size")?;
        let parent = destination.parent().context("missing destination parent")?;
        directories.insert(parent.to_path_buf());
        let probe = tempfile::NamedTempFile::new_in(parent)
            .context("destination directory is not writable; use its owning account/manager")?;
        #[cfg(unix)]
        std::os::unix::fs::chown(probe.path(), Some(metadata.uid()), Some(metadata.gid()))
            .context("cannot preserve destination ownership; use its owning account/manager")?;
        #[cfg(windows)]
        set_windows_acl(probe.path(), &windows_acl(destination)?)?;
    }
    for directory in directories {
        ensure!(
            fs2::available_space(&directory)? >= needed,
            "insufficient free space at {} for backups, staging and atomic replacements (need at least {needed} bytes)",
            directory.display()
        );
    }
    Ok(())
}

pub fn save(directory: &Path, journal: &Journal) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut temporary, journal)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(directory.join("journal.json"))?;
    sync_directory(directory)
}

pub fn check_originals(journal: &Journal) -> Result<()> {
    for replacement in &journal.replacements {
        ensure!(
            std::fs::canonicalize(&replacement.path)? == replacement.path,
            "destination path changed; retry"
        );
        ensure!(
            hash(&replacement.path)? == replacement.original_hash,
            "{} changed while the update was being prepared; retry",
            replacement.path.display()
        );
        #[cfg(unix)]
        {
            let metadata = std::fs::metadata(&replacement.path)?;
            ensure!(
                metadata.mode() == replacement.mode
                    && metadata.uid() == replacement.uid
                    && metadata.gid() == replacement.gid,
                "destination ownership/permissions changed; retry"
            );
        }
        #[cfg(windows)]
        if let Some(acl) = &replacement.acl {
            ensure!(
                windows_acl(&replacement.path)? == *acl,
                "destination ACL changed; retry"
            );
        }
        ensure!(
            hash(&replacement.candidate)? == replacement.candidate_hash,
            "staged candidate changed"
        );
    }
    Ok(())
}

pub fn execute(directory: &Path, journal: &mut Journal, manager: &impl Manager) -> Result<()> {
    execute_with(directory, journal, manager, &NativeFiles)
}

trait Files {
    fn replace(&self, source: &Path, replacement: &Replacement) -> Result<()>;
}

struct NativeFiles;

impl Files for NativeFiles {
    fn replace(&self, source: &Path, replacement: &Replacement) -> Result<()> {
        install(source, replacement)
    }
}

fn execute_with(
    directory: &Path,
    journal: &mut Journal,
    manager: &impl Manager,
    files: &impl Files,
) -> Result<()> {
    ensure!(
        journal.phase == Phase::Prepared,
        "transaction is not prepared"
    );
    check_originals(journal)?;
    let result = apply(directory, journal, manager, files);
    if let Err(error) = result {
        match rollback_with(directory, journal, manager, files) {
            Ok(()) => bail!(
                "update failed ({error:#}); original binaries/configuration and running services were restored. Backups: {}",
                directory.display()
            ),
            Err(recovery) => bail!(
                "update failed ({error:#}); RECOVERY ALSO FAILED ({recovery:#}). Keep {} and run `xo update --recover` after resolving the reported problem",
                directory.display()
            ),
        }
    }
    Ok(())
}

fn apply(
    directory: &Path,
    journal: &mut Journal,
    manager: &impl Manager,
    files: &impl Files,
) -> Result<()> {
    // This write-ahead state is durable before the first service operation.
    journal.phase = Phase::Applying;
    journal.services_touched = journal.services.iter().any(|service| service.running);
    save(directory, journal)?;
    for service in &journal.services {
        if service.running {
            manager
                .stop(service)
                .with_context(|| format!("stop {}", service.name))?;
        }
    }
    manager.quiescent(
        &journal
            .replacements
            .iter()
            .map(|replacement| replacement.path.clone())
            .collect::<Vec<_>>(),
    )?;
    check_originals(journal)?;
    for index in 0..journal.replacements.len() {
        journal.replacements[index].intent = true;
        save(directory, journal)?;
        let replacement = &journal.replacements[index];
        files.replace(&replacement.candidate, replacement)?;
    }
    journal.phase = Phase::Restarting;
    save(directory, journal)?;
    for service in &journal.services {
        if service.running {
            manager
                .start(service)
                .with_context(|| format!("start {}", service.name))?;
        }
    }
    for service in &journal.services {
        if service.running {
            manager
                .healthy(service)
                .with_context(|| format!("health check {}", service.name))?;
        }
    }
    journal.phase = Phase::Committed;
    if let Err(error) = save(directory, journal) {
        journal.phase = Phase::Restarting;
        return Err(error);
    }
    Ok(())
}

pub fn rollback(directory: &Path, journal: &mut Journal, manager: &impl Manager) -> Result<()> {
    rollback_with(directory, journal, manager, &NativeFiles)
}

fn rollback_with(
    directory: &Path,
    journal: &mut Journal,
    manager: &impl Manager,
    files: &impl Files,
) -> Result<()> {
    ensure!(
        !matches!(journal.phase, Phase::Committed | Phase::Recovered),
        "transaction already completed; no interrupted update to recover"
    );
    let changed = journal
        .replacements
        .iter()
        .any(|replacement| replacement.intent);
    journal.phase = Phase::RollingBack;
    save(directory, journal)?;
    if changed {
        // Never restore config/binaries beneath a potentially running new daemon.
        for service in &journal.services {
            if service.running && journal.services_touched {
                manager
                    .stop(service)
                    .with_context(|| format!("stop {} before recovery", service.name))?;
            }
        }
        manager.quiescent(
            &journal
                .replacements
                .iter()
                .map(|replacement| replacement.path.clone())
                .collect::<Vec<_>>(),
        )?;
    }
    for replacement in journal
        .replacements
        .iter()
        .rev()
        .filter(|replacement| replacement.intent)
    {
        ensure!(
            hash(&replacement.backup)? == replacement.original_hash,
            "backup changed: {}",
            replacement.backup.display()
        );
        let current = match hash(&replacement.path) {
            Ok(hash) => Some(hash),
            Err(error) if !replacement.path.exists() => {
                let _ = error;
                None
            }
            Err(error) => return Err(error),
        };
        if current.as_deref() == Some(&replacement.original_hash) {
            continue;
        }
        ensure!(
            current
                .as_deref()
                .is_none_or(|hash| hash == replacement.candidate_hash),
            "{} was edited after replacement; recovery will not overwrite it. Preserve that file and restore the backup manually",
            replacement.path.display()
        );
        files.replace(&replacement.backup, replacement)?;
    }
    for service in &journal.services {
        if service.running && journal.services_touched {
            manager
                .start(service)
                .with_context(|| format!("restore {}", service.name))?;
        }
    }
    for service in &journal.services {
        if service.running && journal.services_touched {
            let mut original = service.clone();
            original.health_url.clone_from(&service.rollback_health_url);
            original
                .expected_version
                .clone_from(&service.rollback_version);
            manager
                .healthy(&original)
                .with_context(|| format!("verify recovered {}", service.name))?;
        }
    }
    journal.phase = Phase::Recovered;
    save(directory, journal)
}

fn install(source: &Path, replacement: &Replacement) -> Result<()> {
    let parent = replacement.path.parent().context("destination parent")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(windows)]
    if let Some(acl) = &replacement.acl {
        // Restrict the still-empty file before writing configuration contents,
        // even when its parent is a shared installation/config directory.
        set_windows_acl(temporary.path(), acl)?;
    }
    std::io::copy(&mut File::open(source)?, &mut temporary)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // Ownership before mode: chown can clear mode bits.
        std::os::unix::fs::chown(
            temporary.path(),
            Some(replacement.uid),
            Some(replacement.gid),
        )?;
        std::fs::set_permissions(
            temporary.path(),
            std::fs::Permissions::from_mode(replacement.mode),
        )?;
    }
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    #[cfg(windows)]
    {
        // ReplaceFile preserves destination security/metadata; a generic
        // MoveFileEx overwrite may reapply directory inheritance instead.
        let source = temporary.into_temp_path();
        replace_windows_file(&source, &replacement.path)?;
    }
    #[cfg(not(windows))]
    temporary.persist(&replacement.path)?;
    sync_directory(parent)
}

#[cfg(windows)]
fn replace_windows_file(source: &Path, destination: &Path) -> Result<()> {
    windows_powershell(&format!(
        "$source={}; $destination={}; if ([System.IO.File]::Exists($destination)) {{ [System.IO.File]::Replace($source,$destination,$null) }} else {{ [System.IO.File]::Move($source,$destination) }}",
        quote_powershell_path(source)?, quote_powershell_path(destination)?
    )).context("replace Windows destination while preserving its security metadata")?;
    Ok(())
}

#[cfg(windows)]
fn windows_acl(path: &Path) -> Result<String> {
    windows_powershell(&format!(
        "(Get-Acl -LiteralPath {}).Sddl",
        quote_powershell_path(path)?
    ))
}

#[cfg(windows)]
fn private_windows_directory(path: &Path) -> Result<()> {
    // Replace the entire DACL. Removing inheritance alone leaves explicit
    // entries from the directory's default security descriptor untouched.
    windows_powershell(&format!(
        "$identity=[System.Security.Principal.WindowsIdentity]::GetCurrent().User; $acl=[System.Security.AccessControl.DirectorySecurity]::new(); $acl.SetAccessRuleProtection($true,$false); $acl.SetOwner($identity); $rule=[System.Security.AccessControl.FileSystemAccessRule]::new($identity,'FullControl','ContainerInherit,ObjectInherit','None','Allow'); $acl.AddAccessRule($rule); [System.IO.Directory]::SetAccessControl({},$acl)",
        quote_powershell_path(path)?
    ))?;
    Ok(())
}

#[cfg(windows)]
fn set_windows_acl(path: &Path, descriptor: &str) -> Result<()> {
    windows_powershell(&format!(
        "$acl=New-Object System.Security.AccessControl.FileSecurity; $acl.SetSecurityDescriptorSddlForm({}); Set-Acl -LiteralPath {} -AclObject $acl",
        quote_powershell(descriptor),
        quote_powershell_path(path)?
    ))?;
    Ok(())
}

#[cfg(windows)]
fn quote_powershell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(windows)]
fn quote_powershell_path(path: &Path) -> Result<String> {
    let path = path.to_str().context("non-UTF-8 ACL path")?;
    // Rust canonical paths use Win32 verbatim prefixes. Windows PowerShell's
    // filesystem provider expects DOS/UNC paths, unlike native file APIs.
    let provider_path = if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
    };
    Ok(quote_powershell(&provider_path))
}

#[cfg(windows)]
fn windows_powershell(script: &str) -> Result<String> {
    // A caller hosted in pwsh 7 exports its .NET-Core module directories.
    // Windows PowerShell 5 must discover its own compatible system modules.
    let output = std::process::Command::new("powershell.exe").env_remove("PSModulePath").args(["-NoProfile", "-NonInteractive", "-Command", &format!("$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[System.Text.UTF8Encoding]::new(); try {{ {script} }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}")]).output()?;
    ensure!(
        output.status.success(),
        "cannot preserve Windows ACLs; use the installation's owning account/manager: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::update::service::Controller;

    fn canonical_tempdir() -> Result<tempfile::TempDir> {
        Ok(tempfile::tempdir_in(std::fs::canonicalize(
            std::env::temp_dir(),
        )?)?)
    }

    struct Mock {
        path: PathBuf,
        events: RefCell<Vec<String>>,
        fail_health: bool,
        fail_stop: bool,
        fail_start_new: bool,
    }
    impl Manager for Mock {
        fn stop(&self, service: &Service) -> Result<()> {
            self.events
                .borrow_mut()
                .push(format!("stop {}", service.name));
            ensure!(!self.fail_stop, "injected stop failure");
            Ok(())
        }
        fn start(&self, service: &Service) -> Result<()> {
            self.events
                .borrow_mut()
                .push(format!("start {}", service.name));
            ensure!(
                !self.fail_start_new || std::fs::read(&self.path)? == b"old",
                "injected new-service startup failure"
            );
            Ok(())
        }
        fn healthy(&self, service: &Service) -> Result<()> {
            self.events
                .borrow_mut()
                .push(format!("health {}", service.name));
            ensure!(
                !self.fail_health || std::fs::read(&self.path)? == b"old",
                "unhealthy new daemon"
            );
            Ok(())
        }
    }
    fn service(running: bool) -> Service {
        Service {
            controller: Controller::SystemdUser,
            name: if running { "running" } else { "stopped" }.into(),
            arguments: vec![],
            working_directory: PathBuf::from("/"),
            running,
            pid: None,
            definition: String::new(),
            health_url: None,
            rollback_health_url: None,
            expected_version: None,
            rollback_version: None,
        }
    }
    fn fixture(directory: &Path) -> Result<(Journal, Mock)> {
        let destination = directory.join("binary");
        let source = directory.join("new");
        std::fs::write(&destination, "old")?;
        std::fs::write(&source, "new")?;
        let journal = prepare(
            directory,
            "test".into(),
            &[(destination.clone(), source)],
            vec![service(true), service(false)],
        )?;
        Ok((
            journal,
            Mock {
                path: destination,
                events: RefCell::new(vec![]),
                fail_health: false,
                fail_stop: false,
                fail_start_new: false,
            },
        ))
    }

    #[test]
    fn success_preserves_stopped_services_and_keeps_backups() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, manager) = fixture(directory.path())?;
        execute(directory.path(), &mut journal, &manager)?;
        assert_eq!(std::fs::read(&manager.path)?, b"new");
        assert_eq!(
            *manager.events.borrow(),
            vec!["stop running", "start running", "health running"]
        );
        assert_eq!(read(directory.path())?.phase, Phase::Committed);
        assert_eq!(std::fs::read(&journal.replacements[0].backup)?, b"old");
        Ok(())
    }

    #[test]
    fn failed_health_restores_files_and_service_state() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, mut manager) = fixture(directory.path())?;
        manager.fail_health = true;
        assert!(execute(directory.path(), &mut journal, &manager).is_err());
        assert_eq!(std::fs::read(&manager.path)?, b"old");
        assert_eq!(read(directory.path())?.phase, Phase::Recovered);
        assert_eq!(
            manager
                .events
                .borrow()
                .iter()
                .filter(|event| event.starts_with("stop "))
                .count(),
            2
        );
        Ok(())
    }

    #[test]
    fn concurrent_edits_block_before_any_service_operation() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, manager) = fixture(directory.path())?;
        std::fs::write(&manager.path, "user edit")?;
        assert!(execute(directory.path(), &mut journal, &manager).is_err());
        assert!(manager.events.borrow().is_empty());
        assert_eq!(std::fs::read(&manager.path)?, b"user edit");
        Ok(())
    }

    #[test]
    fn interruption_after_replacement_recovers_from_disk() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, manager) = fixture(directory.path())?;
        journal.phase = Phase::Applying;
        journal.replacements[0].intent = true;
        save(directory.path(), &journal)?;
        install(&journal.replacements[0].candidate, &journal.replacements[0])?;
        let mut recovered = read(directory.path())?;
        rollback(directory.path(), &mut recovered, &manager)?;
        assert_eq!(std::fs::read(&manager.path)?, b"old");
        assert_eq!(recovered.phase, Phase::Recovered);
        Ok(())
    }

    #[test]
    fn recovery_never_overwrites_a_post_update_user_edit() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, manager) = fixture(directory.path())?;
        journal.phase = Phase::Applying;
        journal.replacements[0].intent = true;
        std::fs::write(&manager.path, "precious user edit")?;
        assert!(rollback(directory.path(), &mut journal, &manager).is_err());
        assert_eq!(std::fs::read(&manager.path)?, b"precious user edit");
        Ok(())
    }

    #[test]
    fn simultaneous_updaters_cannot_acquire_the_same_lock() -> Result<()> {
        let directory = canonical_tempdir()?;
        let _lock = lock(directory.path())?;
        assert!(lock(directory.path()).is_err());
        Ok(())
    }

    #[test]
    fn staging_directory_is_private_on_the_native_platform() -> Result<()> {
        let directory = canonical_tempdir()?;
        let work = workspace(directory.path())?;
        #[cfg(unix)]
        assert_eq!(std::fs::metadata(work)?.mode() & 0o777, 0o700);
        #[cfg(windows)]
        {
            let report = windows_powershell(&format!(
                "$acl=Get-Acl -LiteralPath {}; $identity=[System.Security.Principal.WindowsIdentity]::GetCurrent().User; $rules=@($acl.GetAccessRules($true,$true,[System.Security.Principal.SecurityIdentifier]) | ForEach-Object {{ [pscustomobject]@{{sid=$_.IdentityReference.Value; inherited=$_.IsInherited; allow=($_.AccessControlType -eq 'Allow'); full=((($_.FileSystemRights -band [System.Security.AccessControl.FileSystemRights]::FullControl)) -eq [System.Security.AccessControl.FileSystemRights]::FullControl); inheritance=[int]$_.InheritanceFlags; propagation=[int]$_.PropagationFlags}} }}); [pscustomobject]@{{protected=$acl.AreAccessRulesProtected; userSid=$identity.Value; sddl=$acl.Sddl; rules=$rules}} | ConvertTo-Json -Depth 4 -Compress",
                quote_powershell_path(&work)?
            ))?;
            let acl: serde_json::Value = serde_json::from_str(&report)?;
            assert_eq!(acl["protected"], true, "{report}");
            let rules = acl["rules"].as_array().context("missing ACL rules")?;
            assert!(!rules.is_empty(), "{report}");
            for rule in rules {
                assert_eq!(rule["sid"], acl["userSid"], "{report}");
                assert_eq!(rule["inherited"], false, "{report}");
                assert_eq!(rule["allow"], true, "{report}");
                assert_eq!(rule["full"], true, "{report}");
            }
            assert!(
                rules.iter().any(|rule| rule["propagation"]
                    .as_u64()
                    .is_some_and(|flags| flags & 2 == 0)),
                "directory itself must be accessible: {report}"
            );
            assert!(
                rules.iter().any(|rule| rule["inheritance"]
                    .as_u64()
                    .is_some_and(|flags| flags & 3 == 3)
                    && rule["propagation"]
                        .as_u64()
                        .is_some_and(|flags| flags & 1 == 0)),
                "private ACL must inherit to files and nested directories: {report}"
            );
        }
        Ok(())
    }

    #[test]
    fn stopping_failure_never_changes_binaries() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, mut manager) = fixture(directory.path())?;
        manager.fail_stop = true;
        assert!(execute(directory.path(), &mut journal, &manager).is_err());
        assert_eq!(std::fs::read(&manager.path)?, b"old");
        assert_eq!(read(directory.path())?.phase, Phase::Recovered);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn canonical_paths_are_normalized_only_at_the_powershell_boundary() -> Result<()> {
        assert_eq!(
            quote_powershell_path(Path::new(r"\\?\C:\Users\my notes\config.scm"))?,
            "'C:\\Users\\my notes\\config.scm'"
        );
        assert_eq!(
            quote_powershell_path(Path::new(r"\\?\UNC\server\share\config.scm"))?,
            "'\\\\server\\share\\config.scm'"
        );
        assert_eq!(
            quote_powershell_path(Path::new(r"C:\O'Brien\config.scm"))?,
            "'C:\\O''Brien\\config.scm'"
        );
        Ok(())
    }

    #[test]
    fn failed_new_service_start_is_rolled_back_and_old_service_starts() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, mut manager) = fixture(directory.path())?;
        manager.fail_start_new = true;
        assert!(execute(directory.path(), &mut journal, &manager).is_err());
        assert_eq!(std::fs::read(&manager.path)?, b"old");
        assert_eq!(read(directory.path())?.phase, Phase::Recovered);
        Ok(())
    }

    struct FaultyFiles {
        fail_backups: bool,
    }

    impl Files for FaultyFiles {
        fn replace(&self, source: &Path, replacement: &Replacement) -> Result<()> {
            let name = source
                .file_name()
                .context("missing filename")?
                .to_string_lossy();
            ensure!(
                name != "candidate-1",
                "injected partial-update/disk-full failure"
            );
            ensure!(
                !self.fail_backups || !name.starts_with("backup-"),
                "injected backup restore failure"
            );
            install(source, replacement)
        }
    }

    fn two_files(directory: &Path) -> Result<(Journal, Mock)> {
        let (mut journal, manager) = fixture(directory)?;
        let path = directory.join("second");
        let source = directory.join("source-second");
        std::fs::write(&path, "old-second")?;
        std::fs::write(&source, "new-second")?;
        journal = prepare(
            directory,
            "test".into(),
            &[
                (manager.path.clone(), directory.join("new")),
                (path, source),
            ],
            journal.services,
        )?;
        Ok((journal, manager))
    }

    #[test]
    fn partial_multifile_failure_restores_every_changed_file() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, manager) = two_files(directory.path())?;
        let error = execute_with(
            directory.path(),
            &mut journal,
            &manager,
            &FaultyFiles {
                fail_backups: false,
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("were restored"));
        assert_eq!(std::fs::read(&manager.path)?, b"old");
        assert_eq!(
            std::fs::read(directory.path().join("second"))?,
            b"old-second"
        );
        assert_eq!(read(directory.path())?.phase, Phase::Recovered);
        Ok(())
    }

    #[test]
    fn failed_rollback_keeps_a_recoverable_journal_and_never_claims_success() -> Result<()> {
        let directory = canonical_tempdir()?;
        let (mut journal, manager) = two_files(directory.path())?;
        let error = execute_with(
            directory.path(),
            &mut journal,
            &manager,
            &FaultyFiles { fail_backups: true },
        )
        .unwrap_err();
        assert!(error.to_string().contains("RECOVERY ALSO FAILED"));
        let mut interrupted = read(directory.path())?;
        assert_eq!(interrupted.phase, Phase::RollingBack);
        rollback(directory.path(), &mut interrupted, &manager)?;
        assert_eq!(std::fs::read(&manager.path)?, b"old");
        Ok(())
    }
}
