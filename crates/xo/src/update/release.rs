#![cfg_attr(windows, allow(dead_code))]

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

pub const REPOSITORY: &str = "gnur/exokephalos";
pub const STATE_EPOCH: u16 = 1;
const MAX_ARCHIVE: u64 = 256 * 1024 * 1024;
const MAX_BINARY: u64 = 256 * 1024 * 1024;
const COMPONENTS: &[&str] = &["xo", "xo-lsp", "xo-syncd"];

#[derive(Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub protocol: u16,
    pub version: String,
    pub commit: String,
    pub state_epoch: u16,
    pub native_schema: u16,
    pub syncd_schema: u16,
    pub archives: BTreeMap<String, String>,
}

pub fn target() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") if cfg!(target_env = "gnu") => Ok("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") if cfg!(target_env = "gnu") => Ok("aarch64-unknown-linux-gnu"),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("windows", "x86_64") if cfg!(target_env = "msvc") => Ok("x86_64-pc-windows-msvc"),
        _ => bail!(
            "unsupported self-update platform: {} / {} / {}; use your installation manager",
            std::env::consts::OS,
            std::env::consts::ARCH,
            if cfg!(target_env = "gnu") {
                "gnu"
            } else {
                "other runtime"
            }
        ),
    }
}

pub fn binary(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

pub fn client() -> Result<Client> {
    Client::builder()
        .user_agent(concat!("xo-update/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .https_only(true)
        .build()
        .context("create release download client")
}

pub fn resolve(client: &Client, version: Option<&str>) -> Result<Release> {
    if let Some(version) = version {
        ensure!(
            timestamp(version),
            "release must be a UTC timestamp such as 20261225T120000Z"
        );
    }
    let endpoint = version.map_or_else(|| "latest".to_owned(), |v| format!("tags/{v}"));
    let response = client
        .get(format!(
            "https://api.github.com/repos/{REPOSITORY}/releases/{endpoint}"
        ))
        .send()?
        .error_for_status()?;
    let mut bytes = Vec::new();
    response.take(2 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 2 * 1024 * 1024,
        "release metadata exceeds 2 MiB"
    );
    let release: Release = serde_json::from_slice(&bytes)?;
    ensure!(
        !release.draft && !release.prerelease,
        "only stable published releases can be installed"
    );
    ensure!(timestamp(&release.tag_name), "invalid release version");
    if let Some(version) = version {
        ensure!(
            release.tag_name == version,
            "release API returned a different version"
        );
    }
    Ok(release)
}

pub fn timestamp(version: &str) -> bool {
    let bytes = version.as_bytes();
    bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 8 | 15) || byte.is_ascii_digit())
}

pub fn asset<'a>(release: &'a Release, name: &str) -> Result<&'a Asset> {
    let matches = release
        .assets
        .iter()
        .filter(|asset| asset.name == name)
        .collect::<Vec<_>>();
    ensure!(
        matches.len() == 1,
        "release has no unique {name}; use the installer to bootstrap a release with self-update metadata"
    );
    let asset = matches[0];
    let expected = format!(
        "https://github.com/{REPOSITORY}/releases/download/{}/{name}",
        release.tag_name
    );
    ensure!(
        asset.browser_download_url == expected,
        "unexpected release asset URL"
    );
    Ok(asset)
}

pub fn download(client: &Client, asset: &Asset, path: &Path, limit: u64) -> Result<()> {
    let mut response = client
        .get(&asset.browser_download_url)
        .send()?
        .error_for_status()?
        .take(limit + 1);
    let mut file = File::create(path)?;
    let length = std::io::copy(&mut response, &mut file)?;
    ensure!(
        length <= limit,
        "{} exceeds the download size limit",
        asset.name
    );
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

pub fn manifest(client: &Client, release: &Release, directory: &Path) -> Result<Manifest> {
    let path = directory.join("xo-update.json");
    download(client, asset(release, "xo-update.json")?, &path, 64 * 1024)?;
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(&path)?)?;
    ensure!(
        manifest.commit.len() == 40 && manifest.commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid source commit"
    );
    // Checksums are not a trust root. GitHub CLI validates the Sigstore chain,
    // transparency evidence, repository, signing workflow, ref and source SHA.
    let output = Command::new("gh")
        .args(["attestation", "verify"])
        .arg(&path)
        .args([
            "--repo", REPOSITORY,
            "--signer-workflow", "gnur/exokephalos/.github/workflows/build.yml",
            "--source-ref", "refs/heads/main",
            "--source-digest", &manifest.commit,
        ])
        .output()
        .context("release verification requires GitHub CLI (`gh`) with attestation support; install it and authenticate with `gh auth login` if requested")?;
    ensure!(
        output.status.success(),
        "release provenance verification failed; no installed files or services changed. Check `gh auth status` and retry. To diagnose trust, download this release's xo-update.json and run `gh attestation verify xo-update.json --repo {REPOSITORY}`"
    );
    validate_manifest(&manifest, &release.tag_name)?;
    Ok(manifest)
}

fn validate_manifest(manifest: &Manifest, version: &str) -> Result<()> {
    ensure!(
        manifest.version == version,
        "manifest/release version mismatch"
    );
    ensure!(
        manifest.protocol == xo_config::UPDATE_PROTOCOL,
        "updater protocol {} is unsupported; install a compatible bridge release",
        manifest.protocol
    );
    ensure!(
        manifest.state_epoch == STATE_EPOCH,
        "state format changed: automatic rollback is not safe; follow the release's state migration/backup instructions"
    );
    for digest in manifest.archives.values() {
        ensure!(
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid archive digest"
        );
    }
    Ok(())
}

pub fn archive(
    client: &Client,
    release: &Release,
    manifest: &Manifest,
    directory: &Path,
) -> Result<()> {
    let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
    let name = format!("xo-{}.{extension}", target()?);
    let digest = manifest
        .archives
        .get(&name)
        .context("manifest does not include this platform")?;
    let path = directory.join(&name);
    download(client, asset(release, &name)?, &path, MAX_ARCHIVE)?;
    ensure!(&hash(&path)? == digest, "release archive checksum mismatch");
    extract(&path, directory, cfg!(windows))?;
    for component in COMPONENTS {
        let output = Command::new(directory.join(binary(component)))
            .arg("--version")
            .output()
            .with_context(|| {
                format!("the target {component} cannot execute on this platform/runtime")
            })?;
        ensure!(
            output.status.success(),
            "target {component} version check failed"
        );
        ensure!(
            String::from_utf8(output.stdout)?.trim() == format!("{component} {}", release.tag_name),
            "target {component} has an unexpected embedded version"
        );
    }
    Ok(())
}

pub fn hash(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut bytes = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut bytes)?;
        if read == 0 {
            break;
        }
        digest.update(&bytes[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn extract(path: &Path, directory: &Path, windows: bool) -> Result<()> {
    let mut remaining = COMPONENTS
        .iter()
        .map(|name| format!("{name}{}", if windows { ".exe" } else { "" }))
        .collect::<Vec<_>>();
    if windows {
        let mut archive = zip::ZipArchive::new(File::open(path)?)?;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            let name = entry.name().to_owned();
            ensure!(
                !entry.is_dir() && !entry.is_symlink(),
                "non-file archive entry"
            );
            extract_entry(&name, entry.size(), &mut entry, directory, &mut remaining)?;
        }
    } else {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(File::open(path)?));
        for entry in archive.entries()? {
            let mut entry = entry?;
            let name = entry
                .path()?
                .to_str()
                .context("non-UTF-8 archive entry")?
                .to_owned();
            ensure!(
                entry.header().entry_type().is_file(),
                "non-file archive entry"
            );
            extract_entry(&name, entry.size(), &mut entry, directory, &mut remaining)?;
        }
    }
    ensure!(
        remaining.is_empty(),
        "archive is missing components: {}",
        remaining.join(", ")
    );
    Ok(())
}

fn extract_entry(
    name: &str,
    size: u64,
    reader: &mut impl std::io::Read,
    directory: &Path,
    remaining: &mut Vec<String>,
) -> Result<()> {
    let index = remaining
        .iter()
        .position(|expected| expected == name)
        .context("unexpected, unsafe or duplicate archive entry")?;
    ensure!(size <= MAX_BINARY, "binary exceeds extraction size limit");
    let path = directory.join(name);
    let mut file = File::create(&path)?;
    let copied = std::io::copy(&mut reader.take(MAX_BINARY + 1), &mut file)?;
    ensure!(
        copied == size && copied <= MAX_BINARY,
        "invalid extracted file size"
    );
    file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    remaining.remove(index);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_versions_are_not_semver() {
        assert!(timestamp("20261225T120000Z"));
        for invalid in [
            "v1.0.0",
            "../../etc/passwd",
            "20261225T12000Z",
            "20261225t120000z",
        ] {
            assert!(!timestamp(invalid));
        }
        assert!("20261225T120000Z" > "20261224T235959Z");
    }

    #[test]
    fn manifest_blocks_incompatible_storage_and_protocol() {
        let mut manifest = Manifest {
            protocol: 1,
            version: "20261225T120000Z".into(),
            commit: "a".repeat(40),
            state_epoch: 1,
            native_schema: 5,
            syncd_schema: 1,
            archives: BTreeMap::new(),
        };
        assert!(validate_manifest(&manifest, &manifest.version).is_ok());
        manifest.state_epoch = 2;
        assert!(validate_manifest(&manifest, &manifest.version).is_err());
        manifest.state_epoch = 1;
        manifest.protocol = 2;
        assert!(validate_manifest(&manifest, &manifest.version).is_err());
    }

    #[test]
    fn extraction_rejects_traversal_duplicates_and_missing_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut remaining = vec!["xo".to_owned()];
        assert!(
            extract_entry("../xo", 1, &mut &b"x"[..], directory.path(), &mut remaining).is_err()
        );
        extract_entry("xo", 1, &mut &b"x"[..], directory.path(), &mut remaining)?;
        assert!(extract_entry("xo", 1, &mut &b"x"[..], directory.path(), &mut remaining).is_err());
        assert!(
            extract_entry(
                "xo",
                MAX_BINARY + 1,
                &mut &b"x"[..],
                directory.path(),
                &mut vec!["xo".into()]
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn release_assets_must_match_the_selected_official_release() {
        let mut release = Release {
            tag_name: "20261225T120000Z".into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: "xo-update.json".into(),
                browser_download_url: "https://untrusted.example/manifest".into(),
            }],
        };
        assert!(asset(&release, "xo-update.json").is_err());
        release.assets[0].browser_download_url = format!(
            "https://github.com/{REPOSITORY}/releases/download/{}/xo-update.json",
            release.tag_name
        );
        assert!(asset(&release, "xo-update.json").is_ok());
        assert!(asset(&release, "missing").is_err());
        release.assets.push(Asset {
            name: "xo-update.json".into(),
            browser_download_url: release.assets[0].browser_download_url.clone(),
        });
        assert!(asset(&release, "xo-update.json").is_err());
    }

    #[test]
    fn downloads_are_bounded_and_http_errors_fail_closed() -> Result<()> {
        use std::net::TcpListener;
        let _ = rustls::crypto::ring::default_provider().install_default();
        for status in ["200 OK", "404 Not Found"] {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let address = listener.local_addr()?;
            let thread = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().expect("accept fixture request");
                let mut request = [0; 1024];
                let _ = socket.read(&mut request);
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Length: 8\r\nConnection: close\r\n\r\n12345678"
                );
            });
            let directory = tempfile::tempdir()?;
            let asset = Asset {
                name: "fixture".into(),
                browser_download_url: format!("http://{address}/archive"),
            };
            let client = Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()?;
            assert!(download(&client, &asset, &directory.path().join("download"), 4).is_err());
            thread.join().expect("fixture server");
        }
        Ok(())
    }

    #[test]
    fn full_tar_extraction_requires_exactly_the_three_regular_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("release.tar.gz");
        let gzip = flate2::write::GzEncoder::new(File::create(&path)?, flate2::Compression::fast());
        let mut builder = tar::Builder::new(gzip);
        for name in COMPONENTS {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o755);
            header.set_size(1);
            header.set_cksum();
            builder.append_data(&mut header, name, &b"x"[..])?;
        }
        builder.into_inner()?.finish()?;
        extract(&path, directory.path(), false)?;
        assert_eq!(std::fs::read(directory.path().join("xo"))?, b"x");
        Ok(())
    }
}
