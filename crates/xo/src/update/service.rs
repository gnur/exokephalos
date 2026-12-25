use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::release;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Controller {
    SystemdUser,
    SystemdSystem,
    Launchd { domain: String, plist: PathBuf },
    Windows,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Service {
    pub controller: Controller,
    pub name: String,
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
    pub running: bool,
    pub pid: Option<u32>,
    /// Definition changes invalidate a prepared update, even if argv is equal.
    pub definition: String,
    pub health_url: Option<String>,
    pub rollback_health_url: Option<String>,
    pub expected_version: Option<String>,
    pub rollback_version: Option<String>,
}

pub trait Manager {
    fn stop(&self, service: &Service) -> Result<()>;
    fn start(&self, service: &Service) -> Result<()>;
    fn healthy(&self, service: &Service) -> Result<()>;
    fn quiescent(&self, _paths: &[PathBuf]) -> Result<()> {
        Ok(())
    }
}

pub struct NativeManager;

impl Manager for NativeManager {
    fn quiescent(&self, paths: &[PathBuf]) -> Result<()> {
        ensure_no_unmanaged(paths, &[], std::process::id())
    }
    fn stop(&self, service: &Service) -> Result<()> {
        match &service.controller {
            Controller::SystemdUser | Controller::SystemdSystem => {
                checked(systemctl(&service.controller).args(["stop", &service.name]))?;
            }
            Controller::Launchd { domain, .. } => {
                let target = format!("{domain}/{}", service.name);
                if Command::new("launchctl")
                    .args(["print", &target])
                    .output()?
                    .status
                    .success()
                {
                    checked(Command::new("launchctl").args(["bootout", &target]))?;
                }
            }
            Controller::Windows => {
                if windows_running(&service.name)? {
                    checked(Command::new("sc.exe").args(["stop", &service.name]))?;
                }
            }
        }
        wait_for(|| Ok(!active(service)?), "service did not stop")?;
        if let Some(pid) = service.pid {
            wait_for(
                || Ok(!process_exists(pid)),
                "service process has not exited",
            )?;
        }
        Ok(())
    }

    fn start(&self, service: &Service) -> Result<()> {
        match &service.controller {
            Controller::SystemdUser | Controller::SystemdSystem => {
                checked(systemctl(&service.controller).args(["start", &service.name]))?;
            }
            Controller::Launchd { domain, plist } => {
                let target = format!("{domain}/{}", service.name);
                if !Command::new("launchctl")
                    .args(["print", &target])
                    .output()?
                    .status
                    .success()
                {
                    checked(
                        Command::new("launchctl")
                            .arg("bootstrap")
                            .arg(domain)
                            .arg(plist),
                    )?;
                }
                checked(Command::new("launchctl").args(["kickstart", &target]))?;
            }
            Controller::Windows => {
                if !windows_running(&service.name)? {
                    checked(Command::new("sc.exe").args(["start", &service.name]))?;
                }
            }
        }
        Ok(())
    }

    fn healthy(&self, service: &Service) -> Result<()> {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()?;
        wait_for(
            || {
                if !active(service)? {
                    return Ok(false);
                }
                let Some(url) = &service.health_url else {
                    return Ok(true);
                };
                let healthy = client
                    .get(url)
                    .send()
                    .is_ok_and(|response| response.status().is_success());
                if !healthy {
                    return Ok(false);
                }
                let Some(version) = &service.expected_version else {
                    return Ok(true);
                };
                let version_url = url
                    .strip_suffix("healthz")
                    .context("invalid local health URL")?
                    .to_owned()
                    + "version.json";
                let Ok(response) = client.get(version_url).send() else {
                    return Ok(false);
                };
                if !response.status().is_success() {
                    return Ok(false);
                }
                let mut bytes = Vec::new();
                response.take(64 * 1024).read_to_end(&mut bytes)?;
                Ok(serde_json::from_slice::<serde_json::Value>(&bytes)
                    .is_ok_and(|value| value["version"].as_str() == Some(version)))
            },
            "service did not become healthy",
        )
    }
}

fn checked(command: &mut Command) -> Result<()> {
    // Arguments and output may contain configuration values. Do not echo them.
    let output = command.output().context("execute service manager")?;
    ensure!(
        output.status.success(),
        "service manager operation failed ({}); inspect its service logs and permissions",
        output.status
    );
    Ok(())
}

fn wait_for(mut condition: impl FnMut() -> Result<bool>, message: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if condition()? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!("{message}")
}

fn systemctl(controller: &Controller) -> Command {
    let mut command = Command::new("systemctl");
    command.args(["--no-ask-password", "--no-pager"]);
    if *controller == Controller::SystemdUser {
        command.arg("--user");
    }
    command
}

fn active(service: &Service) -> Result<bool> {
    match &service.controller {
        Controller::SystemdUser | Controller::SystemdSystem => {
            let output = systemctl(&service.controller)
                .args(["show", &service.name, "--property=ActiveState", "--value"])
                .output()?;
            ensure!(output.status.success(), "cannot query service state");
            Ok(matches!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "active" | "activating" | "deactivating"
            ))
        }
        Controller::Launchd { domain, .. } => {
            let output = Command::new("launchctl")
                .args(["print", &format!("{domain}/{}", service.name)])
                .output()?;
            Ok(output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|line| line.trim() == "state = running"))
        }
        Controller::Windows => windows_running(&service.name),
    }
}

pub fn discover(executable: &Path, home: &Path, extra_units: &[String]) -> Result<Vec<Service>> {
    let mut result = Vec::new();
    if cfg!(target_os = "linux") {
        let mut units = vec!["xo-syncd.service".to_owned()];
        units.extend_from_slice(extra_units);
        units.sort();
        units.dedup();
        for controller in [Controller::SystemdUser, Controller::SystemdSystem] {
            for unit in &units {
                ensure!(
                    unit.ends_with(".service") && !unit.starts_with('-') && !unit.contains('/'),
                    "invalid systemd service unit"
                );
                if let Some(service) = inspect_systemd(&controller, unit, executable, home)? {
                    result.push(service);
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        result = discover_launchd(executable, home)?;
    } else if cfg!(windows) {
        result = discover_windows(executable)?;
    }
    Ok(result)
}

pub fn recheck(service: &Service, executable: &Path, home: &Path) -> Result<()> {
    let current = match &service.controller {
        Controller::SystemdUser | Controller::SystemdSystem => {
            inspect_systemd(&service.controller, &service.name, executable, home)?
        }
        Controller::Launchd { .. } => {
            discover_launchd(executable, home)?
                .into_iter()
                .find(|candidate| {
                    candidate.name == service.name && candidate.controller == service.controller
                })
        }
        Controller::Windows => discover_windows(executable)?
            .into_iter()
            .find(|candidate| candidate.name == service.name),
    };
    let mut expected = service.clone();
    expected.health_url = None;
    expected.rollback_health_url = None;
    expected.expected_version = None;
    expected.rollback_version = None;
    ensure!(
        current.as_ref() == Some(&expected),
        "service {} changed while preparing the update; retry",
        service.name
    );
    Ok(())
}

pub fn refresh_recovery(services: &mut [Service], executable: &Path, home: &Path) -> Result<()> {
    for service in services {
        let current = match &service.controller {
            Controller::SystemdUser | Controller::SystemdSystem => {
                inspect_systemd(&service.controller, &service.name, executable, home)?
            }
            Controller::Launchd { .. } => {
                discover_launchd(executable, home)?
                    .into_iter()
                    .find(|candidate| {
                        candidate.name == service.name && candidate.controller == service.controller
                    })
            }
            Controller::Windows => discover_windows(executable)?
                .into_iter()
                .find(|candidate| candidate.name == service.name),
        };
        if let Some(current) = current {
            ensure!(
                current.definition == service.definition
                    && current.arguments == service.arguments
                    && current.working_directory == service.working_directory,
                "service {} definition changed after interruption; restore its recorded definition or recover manually",
                service.name
            );
            service.pid = current.pid;
        } else if let Controller::Launchd { plist, .. } = &service.controller {
            ensure!(
                release::hash(plist)? == service.definition,
                "launchd definition changed; recover manually"
            );
            service.pid = None;
        } else {
            bail!(
                "cannot identify the original service {}; recover its definition before retrying",
                service.name
            );
        }
    }
    Ok(())
}

fn inspect_systemd(
    controller: &Controller,
    name: &str,
    executable: &Path,
    home: &Path,
) -> Result<Option<Service>> {
    let output = match systemctl(controller).args([
        "show", name,
        "--property=LoadState,ActiveState,MainPID,ExecStart,WorkingDirectory,User,Environment,EnvironmentFiles,RootDirectory,RootImage,DynamicUser,Transient,NeedDaemonReload,FragmentPath,DropInPaths",
    ]).output() {
        Ok(output) if output.status.success() => output,
        _ => return Ok(None), // No manager/bus on many native-only installations.
    };
    let source = String::from_utf8(output.stdout)?;
    let fields = source
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect::<std::collections::BTreeMap<_, _>>();
    if fields.get("LoadState") != Some(&"loaded") {
        return Ok(None);
    }
    let definition = *fields
        .get("ExecStart")
        .context("service has no ExecStart")?;
    let Some(path) = definition
        .split(" ; ")
        .find_map(|part| part.trim_start_matches("{ ").strip_prefix("path="))
    else {
        return Ok(None);
    };
    if std::fs::canonicalize(path).ok().as_deref() != Some(executable) {
        return Ok(None);
    }
    let state = *fields
        .get("ActiveState")
        .context("service has no ActiveState")?;
    ensure!(
        matches!(state, "active" | "inactive" | "failed"),
        "service {name} is transitioning; retry after it settles"
    );
    check_systemd_environment(controller, name, home, &fields)?;
    let pid = fields
        .get("MainPID")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|pid| *pid != 0);
    let arguments = systemd_arguments(definition, pid, name)?;
    ensure!(
        arguments
            .first()
            .and_then(|path| std::fs::canonicalize(path).ok())
            .as_deref()
            == Some(executable),
        "service {name} executable/arguments do not match"
    );
    let working_directory = fields
        .get("WorkingDirectory")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || {
                if *controller == Controller::SystemdUser {
                    home.to_path_buf()
                } else {
                    PathBuf::from("/")
                }
            },
            PathBuf::from,
        );
    ensure!(
        working_directory.is_absolute(),
        "service has an unresolved working directory"
    );
    let stable_definition = systemd_fingerprint(&fields)?;
    Ok(Some(Service {
        controller: controller.clone(),
        name: name.into(),
        arguments: arguments.into_iter().skip(1).collect(),
        working_directory,
        running: state == "active",
        pid,
        definition: stable_definition,
        health_url: None,
        rollback_health_url: None,
        expected_version: None,
        rollback_version: None,
    }))
}

fn systemd_arguments(definition: &str, pid: Option<u32>, name: &str) -> Result<Vec<String>> {
    if let Some(pid) = pid {
        #[cfg(target_os = "linux")]
        {
            let bytes = std::fs::read(format!("/proc/{pid}/cmdline"))?;
            bytes
                .split(|byte| *byte == 0)
                .filter(|bytes| !bytes.is_empty())
                .map(|bytes| String::from_utf8(bytes.to_vec()).map_err(Into::into))
                .collect::<Result<Vec<_>>>()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pid;
            bail!("cannot inspect a Linux service process on this platform")
        }
    } else {
        let argv = definition
            .split(" ; ")
            .find_map(|part| part.strip_prefix("argv[]="))
            .context("cannot inspect service arguments")?;
        ensure!(
            !argv.contains(['\\', '$', '%']),
            "service {name} uses escaped/expanded arguments; stop it and update manually with resolved config paths"
        );
        shlex::split(argv).context("cannot parse service arguments")
    }
}

type SystemdFields<'a> = std::collections::BTreeMap<&'a str, &'a str>;

fn check_systemd_environment(
    controller: &Controller,
    name: &str,
    home: &Path,
    fields: &SystemdFields<'_>,
) -> Result<()> {
    ensure!(
        fields.get("Transient") != Some(&"yes"),
        "service {name} is transient and may disappear when stopped; create a persistent unit or update that deployment manually"
    );
    ensure!(
        fields.get("RootImage").is_none_or(|value| value.is_empty()),
        "service {name} uses a private image; update the image/deployment rather than host binaries"
    );
    ensure!(
        fields.get("NeedDaemonReload") != Some(&"yes"),
        "service {name} has unapplied unit edits; run systemctl daemon-reload for its scope and retry"
    );
    ensure!(
        fields
            .get("RootDirectory")
            .is_none_or(|value| value.is_empty())
            && fields.get("DynamicUser") != Some(&"yes"),
        "service {name} uses a private root/dynamic user; stop it and update its deployment manually"
    );
    ensure!(
        fields
            .get("EnvironmentFiles")
            .is_none_or(|value| value.is_empty()),
        "service {name} uses environment files; stop it and perform the update with its resolved configuration explicitly"
    );
    if *controller == Controller::SystemdSystem {
        let username = command_text(Command::new("id").arg("-un"))?;
        let configured = fields.get("User").copied().unwrap_or("");
        ensure!(
            configured == username || (configured.is_empty() && username == "root"),
            "system service {name} runs as another user; update with that account's configuration and appropriate service permissions"
        );
    }
    let environment = shlex::split(fields.get("Environment").copied().unwrap_or(""))
        .context("cannot safely parse service environment")?;
    for variable in &environment {
        if let Some(value) = variable.strip_prefix("HOME=") {
            ensure!(
                Path::new(value) == home,
                "service {name} uses a different HOME; update using that account/configuration"
            );
        }
    }
    Ok(())
}

fn systemd_fingerprint(fields: &SystemdFields<'_>) -> Result<String> {
    let mut stable = fields
        .iter()
        .filter(|(key, _)| {
            !matches!(
                **key,
                "MainPID" | "ActiveState" | "ExecStart" | "NeedDaemonReload"
            )
        })
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect::<std::collections::BTreeMap<_, _>>();
    if let Some(definition) = fields.get("ExecStart") {
        // Full ExecStart includes dynamic timestamps and last-exit status.
        for part in definition.split(" ; ") {
            let part = part.trim_start_matches("{ ");
            if part.starts_with("path=") || part.starts_with("argv[]=") {
                stable.insert(part.to_owned(), String::new());
            }
        }
    }
    for key in ["FragmentPath", "DropInPaths"] {
        let paths = fields.get(key).copied().unwrap_or("");
        ensure!(
            !paths.contains('\\'),
            "escaped service definition paths require manual deployment updating"
        );
        for path in shlex::split(paths).context("cannot parse service definition paths")? {
            stable.insert(format!("file:{path}"), release::hash(Path::new(&path))?);
        }
    }
    Ok(release::hash_bytes(&serde_json::to_vec(&stable)?))
}

fn command_text(command: &mut Command) -> Result<String> {
    let output = command.output()?;
    ensure!(output.status.success(), "platform inspection failed");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn discover_launchd(executable: &Path, home: &Path) -> Result<Vec<Service>> {
    let uid = command_text(Command::new("id").arg("-u"))?;
    let mut result = Vec::new();
    for (directory, domains) in [
        (
            home.join("Library/LaunchAgents"),
            vec![format!("gui/{uid}"), format!("user/{uid}")],
        ),
        (
            PathBuf::from("/Library/LaunchDaemons"),
            vec!["system".to_owned()],
        ),
    ] {
        if !directory.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(directory)? {
            let path = entry?.path();
            if path
                .extension()
                .is_none_or(|extension| extension != "plist")
            {
                continue;
            }
            let Some(value) = load_plist(&path)? else {
                continue;
            };
            let arguments = value["ProgramArguments"]
                .as_array()
                .map(|array| {
                    array
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let program = value["Program"]
                .as_str()
                .or_else(|| arguments.first().map(String::as_str));
            if program
                .and_then(|path| std::fs::canonicalize(path).ok())
                .as_deref()
                != Some(executable)
            {
                continue;
            }
            ensure!(
                !arguments.is_empty(),
                "launchd job needs explicit ProgramArguments for safe update"
            );
            ensure!(
                value.get("RootDirectory").is_none() && value.get("UserName").is_none(),
                "launchd job uses another user/root; update that deployment manually"
            );
            if let Some(service_home) = value["EnvironmentVariables"]["HOME"].as_str() {
                ensure!(
                    Path::new(service_home) == home,
                    "launchd job uses another HOME; update with that account/configuration"
                );
            }
            let name = value["Label"]
                .as_str()
                .context("launchd job has no Label")?;
            for domain in &domains {
                let output = Command::new("launchctl")
                    .args(["print", &format!("{domain}/{name}")])
                    .output()?;
                if !output.status.success() {
                    continue;
                }
                let info = String::from_utf8(output.stdout)?;
                let pid = info.lines().find_map(|line| {
                    line.trim()
                        .strip_prefix("pid = ")
                        .and_then(|v| v.parse().ok())
                });
                result.push(Service {
                    controller: Controller::Launchd {
                        domain: domain.clone(),
                        plist: path.clone(),
                    },
                    name: name.into(),
                    arguments: arguments.iter().skip(1).cloned().collect(),
                    working_directory: value["WorkingDirectory"]
                        .as_str()
                        .map_or_else(|| PathBuf::from("/"), PathBuf::from),
                    running: pid.is_some(),
                    pid,
                    definition: release::hash(&path)?,
                    health_url: None,
                    rollback_health_url: None,
                    expected_version: None,
                    rollback_version: None,
                });
                break;
            }
        }
    }
    Ok(result)
}

fn load_plist(path: &Path) -> Result<Option<serde_json::Value>> {
    let output = Command::new("plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&output.stdout)?))
}

fn powershell(script: &str) -> Result<serde_json::Value> {
    let script = format!("[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new(); {script}");
    let output = Command::new("powershell.exe")
        .env_remove("PSModulePath")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()?;
    ensure!(
        output.status.success(),
        "Windows process/service inspection failed"
    );
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(serde_json::Value::Array(Vec::new()));
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn rows(value: &serde_json::Value) -> Vec<&serde_json::Value> {
    value
        .as_array()
        .map_or_else(|| vec![value], |rows| rows.iter().collect())
}

fn discover_windows(executable: &Path) -> Result<Vec<Service>> {
    let value = powershell(
        "$ErrorActionPreference='Stop'; @(Get-CimInstance Win32_Service | Select-Object Name,PathName,State,ProcessId,StartName) | ConvertTo-Json -Compress",
    )?;
    let mut result = Vec::new();
    for value in rows(&value) {
        let Some(commandline) = value["PathName"].as_str() else {
            continue;
        };
        let args = windows_arguments(commandline)?;
        if args
            .first()
            .and_then(|path| std::fs::canonicalize(path).ok())
            .as_deref()
            != Some(executable)
        {
            continue;
        }
        ensure!(
            args.iter()
                .any(|arg| arg == "--config" || arg.starts_with("--config=")),
            "Windows service needs an explicit --config path; its account may not share your HOME"
        );
        let state = value["State"]
            .as_str()
            .context("missing Windows service state")?;
        ensure!(
            matches!(state, "Running" | "Stopped"),
            "Windows service is transitioning; retry"
        );
        result.push(Service {
            controller: Controller::Windows,
            name: value["Name"]
                .as_str()
                .context("missing service name")?
                .into(),
            arguments: args.into_iter().skip(1).collect(),
            working_directory: std::env::current_dir()?,
            running: state == "Running",
            pid: value["ProcessId"]
                .as_u64()
                .and_then(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid > 0),
            definition: commandline.into(),
            health_url: None,
            rollback_health_url: None,
            expected_version: None,
            rollback_version: None,
        });
    }
    Ok(result)
}

fn windows_running(name: &str) -> Result<bool> {
    // Only registry-returned service names are accepted; never interpolate
    // shell metacharacters into a PowerShell command.
    ensure!(
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
        "service name cannot safely be queried"
    );
    let value = powershell(&format!(
        "$ErrorActionPreference='Stop'; (Get-Service -Name '{name}').Status.ToString() | ConvertTo-Json"
    ))?;
    Ok(value
        .as_str()
        .is_some_and(|state| matches!(state, "Running" | "StartPending" | "StopPending")))
}

/// Windows command-line quoting (backslashes before quotes are significant).
fn windows_arguments(source: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut value = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let mut count = 1;
            while chars.peek() == Some(&'\\') {
                chars.next();
                count += 1;
            }
            if chars.peek() == Some(&'"') {
                value.extend(std::iter::repeat_n('\\', count / 2));
                chars.next();
                if count % 2 == 0 {
                    quoted = !quoted;
                } else {
                    value.push('"');
                }
            } else {
                value.extend(std::iter::repeat_n('\\', count));
            }
            started = true;
        } else if c == '"' {
            quoted = !quoted;
            started = true;
        } else if c.is_ascii_whitespace() && !quoted {
            if started {
                result.push(std::mem::take(&mut value));
                started = false;
            }
        } else {
            value.push(c);
            started = true;
        }
    }
    ensure!(!quoted, "unclosed Windows command-line quote");
    if started {
        result.push(value);
    }
    Ok(result)
}

pub fn processes() -> Result<Vec<(u32, PathBuf)>> {
    #[cfg(target_os = "linux")]
    {
        let mut result = Vec::new();
        for entry in std::fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|value| value.parse::<u32>().ok())
            else {
                continue;
            };
            if let Ok(path) = std::fs::read_link(entry.path().join("exe")) {
                result.push((pid, path));
            }
        }
        Ok(result)
    }
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("ps").args(["-axo", "pid=,comm="]).output()?;
        ensure!(output.status.success(), "cannot inspect processes");
        Ok(String::from_utf8(output.stdout)?
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                let boundary = line.find(char::is_whitespace)?;
                Some((
                    line[..boundary].parse().ok()?,
                    PathBuf::from(line[boundary..].trim()),
                ))
            })
            .collect())
    }
    #[cfg(windows)]
    {
        let value = powershell(
            "$ErrorActionPreference='Stop'; @(Get-CimInstance Win32_Process | Select-Object ProcessId,ExecutablePath) | ConvertTo-Json -Compress",
        )?;
        Ok(rows(&value)
            .into_iter()
            .filter_map(|row| {
                Some((
                    u32::try_from(row["ProcessId"].as_u64()?).ok()?,
                    PathBuf::from(row["ExecutablePath"].as_str()?),
                ))
            })
            .collect())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        bail!("process inspection is unsupported on this platform")
    }
}

pub fn process_exists(pid: u32) -> bool {
    // Be conservative on inspection errors: never replace an executable while
    // its managed process may still be alive.
    processes().map_or(true, |processes| {
        processes.iter().any(|(candidate, _)| *candidate == pid)
    })
}

pub fn ensure_no_unmanaged(
    paths: &[PathBuf],
    services: &[Service],
    updater_pid: u32,
) -> Result<()> {
    for (pid, path) in processes()? {
        if pid == updater_pid || pid == std::process::id() {
            continue;
        }
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        if paths.contains(&path) && !services.iter().any(|service| service.pid == Some(pid)) {
            bail!(
                "process {pid} is using {}; close that TUI/editor/LSP or stop that unmanaged daemon, then retry (it will not be killed automatically)",
                path.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_quoting_preserves_paths_and_empty_arguments() -> Result<()> {
        assert_eq!(
            windows_arguments(
                r#""C:\Program Files\xo\xo-syncd.exe" --config "C:\My Notes\config.scm" """#
            )?,
            vec![
                r"C:\Program Files\xo\xo-syncd.exe",
                "--config",
                r"C:\My Notes\config.scm",
                ""
            ]
        );
        assert!(windows_arguments("\"unterminated").is_err());
        Ok(())
    }

    #[test]
    fn systemd_arguments_are_literal_or_require_manual_action() -> Result<()> {
        assert_eq!(
            systemd_arguments(
                "{ path=/opt/xo-syncd ; argv[]=/opt/xo-syncd --config '/home/me/my config.scm' ; ignore_errors=no }",
                None,
                "xo.service"
            )?,
            vec!["/opt/xo-syncd", "--config", "/home/me/my config.scm"]
        );
        for value in ["$CONFIG", "%h/config.scm", r"/home/my\x20config.scm"] {
            assert!(
                systemd_arguments(
                    &format!("argv[]=/opt/xo-syncd --config {value} ; ignore_errors=no"),
                    None,
                    "xo.service"
                )
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn definition_fingerprint_ignores_runtime_timestamps_but_detects_edits() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let unit = directory.path().join("xo.service");
        std::fs::write(&unit, "[Service]\nExecStart=/opt/xo-syncd\n")?;
        // Simulate Linux systemd's slash-separated paths even on Windows.
        let unit_path = unit.to_str().context("unit path")?.replace('\\', "/");
        let mut fields = SystemdFields::from([
            ("MainPID", "123"),
            ("ActiveState", "active"),
            ("FragmentPath", unit_path.as_str()),
            (
                "ExecStart",
                "{ path=/opt/xo-syncd ; argv[]=/opt/xo-syncd --config /config ; start_time=[yesterday] ; pid=123 }",
            ),
        ]);
        let first = systemd_fingerprint(&fields)?;
        fields.insert("MainPID", "456");
        fields.insert("ActiveState", "inactive");
        fields.insert("ExecStart", "{ path=/opt/xo-syncd ; argv[]=/opt/xo-syncd --config /config ; start_time=[today] ; pid=456 }");
        assert_eq!(systemd_fingerprint(&fields)?, first);
        std::fs::write(
            &unit,
            "[Service]\nExecStart=/opt/xo-syncd --config /other\n",
        )?;
        assert_ne!(systemd_fingerprint(&fields)?, first);
        Ok(())
    }

    #[test]
    fn environment_and_unapplied_edits_are_preflight_blockers() {
        for fields in [
            SystemdFields::from([("NeedDaemonReload", "yes")]),
            SystemdFields::from([("EnvironmentFiles", "/private/env")]),
            SystemdFields::from([("DynamicUser", "yes")]),
            SystemdFields::from([("Transient", "yes")]),
            SystemdFields::from([("RootImage", "/private/image.raw")]),
            SystemdFields::from([("Environment", "HOME=/another/home")]),
        ] {
            assert!(
                check_systemd_environment(
                    &Controller::SystemdUser,
                    "xo.service",
                    Path::new("/my/home"),
                    &fields
                )
                .is_err()
            );
        }
    }
}
