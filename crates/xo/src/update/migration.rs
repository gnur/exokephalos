use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use xo_config::{Kind, UPDATE_PROTOCOL};

use super::release;
use super::service::Service;

#[derive(Debug, Deserialize, Serialize)]
pub struct Input {
    pub kind: Kind,
    pub path: PathBuf,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Request {
    pub protocol: u16,
    pub home: PathBuf,
    pub files: Vec<Input>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct FilePlan {
    pub path: PathBuf,
    pub original_hash: String,
    pub document: String,
    pub changed: bool,
    pub summary: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Plan {
    pub protocol: u16,
    pub native_schema: u16,
    pub syncd_schema: u16,
    pub files: Vec<FilePlan>,
}

/// Internal stable protocol, executed from a verified staged target release.
pub fn produce(path: &Path) -> Result<()> {
    let bytes = std::fs::read(path)?;
    ensure!(bytes.len() <= 64 * 1024, "migration request is too large");
    let request: Request = serde_json::from_slice(&bytes)?;
    let plan = plan(&request)?;
    println!("{}", serde_json::to_string(&plan)?);
    Ok(())
}

pub fn plan(request: &Request) -> Result<Plan> {
    ensure!(
        request.protocol == UPDATE_PROTOCOL,
        "unsupported migration protocol; install a compatible bridge release"
    );
    ensure!(request.files.len() <= 16, "too many configuration files");
    let mut files = Vec::new();
    for input in &request.files {
        let source = std::fs::read_to_string(&input.path)?;
        let migration = xo_config::migrate(input.kind, &source)
            .with_context(|| format!("configuration {}", input.path.display()))?;
        let mut candidate = tempfile::NamedTempFile::new()?;
        candidate.write_all(migration.document.as_bytes())?;
        let validation = match input.kind {
            Kind::Native => {
                crate::config::XoConfig::inspect(&migration.document, &request.home).map(|_| ())
            }
            Kind::Syncd => xo_config::syncd::SyncdConfig::load_optional(
                candidate.path(),
                true,
                Some(&request.home),
            )
            .map(|_| ()),
        };
        validation.with_context(|| format!("configuration {}; validate the edited candidate with the target `{} config-check --config CANDIDATE_PATH`", input.path.display(), if input.kind == Kind::Native { "xo" } else { "xo-syncd" }))?;
        files.push(FilePlan {
            path: input.path.clone(),
            original_hash: release::hash_bytes(source.as_bytes()),
            changed: migration.from != migration.to,
            summary: migration.instructions.into(),
            document: migration.document,
        });
    }
    Ok(Plan {
        protocol: UPDATE_PROTOCOL,
        native_schema: xo_config::NATIVE_SCHEMA,
        syncd_schema: xo_config::SYNCD_SCHEMA,
        files,
    })
}

pub fn target_plan(staged: &Path, request: &Request) -> Result<Plan> {
    let path = staged.join("migration-request.json");
    std::fs::write(&path, serde_json::to_vec(request)?)?;
    let output = Command::new(staged.join(release::binary("xo")))
        .arg("update-plan")
        .arg("--request")
        .arg(path)
        .output()?;
    ensure!(
        output.status.success(),
        "target configuration preflight failed (no services stopped):\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(
        output.stdout.len() <= 2 * 1024 * 1024,
        "migration plan exceeds size limit"
    );
    let plan: Plan = serde_json::from_slice(&output.stdout)?;
    ensure!(
        plan.protocol == UPDATE_PROTOCOL && plan.files.len() == request.files.len(),
        "target returned an incompatible migration plan"
    );
    for (input, output) in request.files.iter().zip(&plan.files) {
        ensure!(
            input.path == output.path && release::hash(&input.path)? == output.original_hash,
            "configuration changed during migration preflight; retry"
        );
    }
    Ok(plan)
}

pub fn service_config(service: &Service, home: &Path) -> Result<PathBuf> {
    let mut arguments = service.arguments.iter();
    while let Some(argument) = arguments.next() {
        let path = if argument == "--config" {
            Some(
                arguments
                    .next()
                    .context("service --config is missing a path")?
                    .as_str(),
            )
        } else {
            argument.strip_prefix("--config=")
        };
        if let Some(path) = path {
            let path = PathBuf::from(path);
            return Ok(if path.is_absolute() {
                path
            } else {
                service.working_directory.join(path)
            });
        }
    }
    Ok(xo_config::syncd::default_path(home))
}

pub fn validate_service(
    staged: &Path,
    service: &Service,
    candidate: Option<&Path>,
) -> Result<String> {
    let mut args = Vec::new();
    let mut arguments = service.arguments.iter();
    while let Some(argument) = arguments.next() {
        if argument == "--config" {
            arguments.next().context("missing config argument")?;
        } else if !argument.starts_with("--config=") {
            args.push(argument.clone());
        }
    }
    if let Some(path) = candidate {
        args.push("--config".into());
        args.push(
            path.to_str()
                .context("service config path is not UTF-8")?
                .into(),
        );
    }
    let output = Command::new(staged.join(release::binary("xo-syncd")))
        .args(args)
        .arg("config-check")
        .current_dir(&service.working_directory)
        .output()?;
    ensure!(
        output.status.success(),
        "target configuration for service {} is invalid; validate its --config and command-line overrides with `xo-syncd config-check` before retrying",
        service.name
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let address: SocketAddr = value["bind"]
        .as_str()
        .context("config-check did not return bind address")?
        .parse()?;
    ensure!(
        address.port() != 0,
        "service {} uses an ephemeral bind port; configure a fixed local port for verified restart",
        service.name
    );
    let address = match address {
        SocketAddr::V4(mut address) => {
            if address.ip().is_unspecified() {
                address.set_ip(std::net::Ipv4Addr::LOCALHOST);
            }
            SocketAddr::V4(address)
        }
        SocketAddr::V6(mut address) => {
            if address.ip().is_unspecified() {
                address.set_ip(std::net::Ipv6Addr::LOCALHOST);
            }
            SocketAddr::V6(address)
        }
    };
    Ok(format!("http://{address}/healthz"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_schema_four_preflight_preserves_comments_and_paths() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.scm");
        let source = "; personal\n(xo-config (schema 4) (state-dir \"~/private-state\") (projection \"~/notes\"))\n";
        std::fs::write(&path, source)?;
        let request = Request {
            protocol: UPDATE_PROTOCOL,
            home: directory.path().into(),
            files: vec![Input {
                kind: Kind::Native,
                path: path.clone(),
            }],
        };
        let plan = plan(&request)?;
        assert!(plan.files[0].changed);
        assert_eq!(
            plan.files[0].document,
            source.replace("(schema 4)", "(schema 5)")
        );
        assert_eq!(std::fs::read_to_string(path)?, source);
        Ok(())
    }
}
