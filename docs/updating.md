# Updating an existing installation

Run `xo update`. It detects the published native platform, installed sibling
components, local configuration and matching services, shows the proposed
changes, and asks before applying them. It does not update a remote sync server.
Run the command on each host you want to update.

```console
xo update --check
xo update --dry-run
xo update
xo update --yes
xo update --version 20261225T120000Z
```

`--check` fetches authenticated release metadata, not binaries. It exits 10 when
a newer release is available and 0 when current. `--dry-run` stages binaries and
validates target-version configuration/runtime compatibility, without changing
installed files or services. Other failures exit nonzero. Neither option
promises a future update will succeed if files/services change afterward.
Noninteractive updates require `--yes`; it never bypasses safety checks.
Dry runs use private download staging and short-lived permission probes; they
do not replace installed files, create configs, or change service state.

## Release trust and prerequisites

The updater trusts only `gnur/exokephalos` releases signed by its
`.github/workflows/build.yml` workflow on `refs/heads/main`, bound to the exact
source commit in the manifest. Install GitHub CLI (`gh`) with
`gh attestation verify` support; run `gh auth login` if GitHub requires
authentication. GitHub CLI validates the Sigstore certificate, signature and
transparency evidence. There is deliberately no insecure/checksum-only bypass.
The authenticated manifest binds the release version, platform archive digests,
updater protocol, config schemas and storage rollback-compatibility epoch.

Downloads use HTTPS and size/time limits. Archives may contain only the three
expected regular executable files: no traversal, symlinks, duplicate entries or
extra files. Target executables are version-checked before services stop.
Releases use UTC timestamps, not SemVer. Downgrades are rejected.

Supported release targets are Linux GNU x86_64/ARM64, macOS Apple Silicon and
Windows x86_64 MSVC. Actual target execution is preflighted for runtime/libc
compatibility. Source builds, recognized package-manager directories and
containers are not overwritten. Update those with their build/package/container
manager. The updater does not elevate privileges implicitly.

## Configuration and services

Existing native and daemon configs are discovered independently under the same
HOME-based paths the applications currently use (Windows falls back to
USERPROFILE when HOME is absent). Missing optional configs are not generated.
Override nonstandard paths with `--config PATH` and
`--syncd-config PATH`. An explicit daemon path must agree with discovered
services. Relative service config paths use the service working directory.

The updater handles the existing `xo-syncd.service` in systemd user/system scopes;
add custom units with `--service NAME.service`. On macOS it inspects matching
plists in `~/Library/LaunchAgents` and `/Library/LaunchDaemons`. On Windows it
inspects matching registered services with explicit `--config` paths. Only
services whose executable resolves to this installation are managed. It never
creates/enables services or rewrites customized definitions/drop-ins.

Only previously running services are stopped/restarted. Downloads, provenance,
configuration migrations and permission checks happen first. Services must
gracefully stop before replacements; `xo-syncd` handles SIGINT and Unix SIGTERM.
Restart checks require an active service, local `/healthz`, and the matching
embedded PWA `/version.json` release version. Stopped services stay stopped.

Complex/ambiguous service environments, other-user/private-root/image deployments,
unresolved arguments and transitioning services block automation with guidance.
Transient systemd jobs are rejected: they can disappear on stop and therefore
cannot reliably be restarted by unit name. Use a persistent unit instead.
Close affected running TUI/editor/LSP sessions or stop unmanaged daemons before
updating: arbitrary processes are never killed by name. Windows uses a detached
helper after the parent updater exits; the parent reports **handoff, not
completion**. Read `.xo-update/result.txt` for the final outcome.

## Migrations and recovery

The verified **target release** supplies migration logic through a stable JSON
protocol; installed updaters need not know future schemas. Current native schema
4→5 changes only the schema token, preserving all comments, values and portable
paths. An omitted server retains its existing localhost default; configure the
remote server explicitly when appropriate. Current daemon schema is 1.

Unknown/newer schemas and non-literal/unsafe forms are never rewritten. The
updater explains manual action and exits before stopping services. It does not
invent OIDC settings, regenerate config from defaults or modify replicated
workspace behavior. A newer updater protocol requires a compatible bridge
release. A different persistent-state epoch blocks automated updating until a
separate state backup/migration procedure is available.

An installation lock, source hashes and private durable journal protect the
transaction. Backups and staged files are kept in `INSTALL_DIR/.xo-update`
(mode 0700 on Unix; updating-account-only inherited ACLs on Windows). Unix ownership/modes
and Windows destination ACLs are preserved. Replacements use per-file atomic renames on destination
filesystems; a multi-file upgrade is **not** claimed to be atomic. Failure rolls
back changed binaries/configs and restores the original running-service set.
Recovery never overwrites a file edited after replacement.

After interruption, run:

```console
xo update --recover
```

If the main executable is unavailable, the retained helper can recover directly
(use `helper.exe` on Windows and absolute paths):

```console
/INSTALL_DIR/.xo-update/helper update-apply --directory /INSTALL_DIR/.xo-update --parent-pid 0 --recover
```

If recovery reports a changed file, missing/corrupt backup, changed service
definition or restart failure, preserve the entire journal directory, inspect
the service logs, resolve the reported problem and retry. Never delete an
unfinished transaction to bypass recovery. A staging failure before a journal
exists has not stopped services; inspect and move that staging directory aside.

The next update retains completed transactions as `.xo-update-backup-TIMESTAMP`.
These backups may contain sensitive configuration. Remove old completed backups
only after verifying the installation and retaining your normal workspace
backups. Incompatible persistent-state writes are not reversible by merely
restoring an old executable.

Older installations without updater metadata need one bootstrap run of
`install.sh`; that legacy bootstrap cannot offer the new transactional migration
guarantees. Back up state/configuration and review release instructions first.
Once installed, repeat installer runs delegate to `xo update` rather than a
second upgrade implementation.

## Required policy for future schema changes

1. Register every schema transition in `crates/xo-config`, with a real automatic
   transform or explicit manual-action instructions. Inventory constants drive
   the release manifest. Adding an unimplemented automatic transition fails.
2. Manual instructions identify the affected file and fields, required values
   (without exposing secrets), an example and a target-version validation
   command. Missing deployment-specific input blocks before downtime.
3. Keep historical fixtures and tests for complete skipped-release chains,
   source preservation, idempotence, validation and manual blockers. Never drop
   migration history just because the runtime stops reading an old schema.
4. Document changes in release notes. Keymap/plugin/replicated behavior schemas
   need their own contract; they are not local native/server config files.
5. Review the state compatibility epoch for durable format changes. Do not mark
   an incompatible state change rollback-safe to make an update pass.

Required CI covers migration/rollback fault tests and offline native protocol and
interrupted-update recovery on every published platform, including Windows
executable handoff. Native library tests also exercise preparation, flushes,
replacement and rollback on each platform's actual filesystem. Unix shutdown
signal tests are intentionally not run on Windows, where that signal interface
does not exist. Live GitHub provenance/update requests are intentionally not
part of offline tests; they fail closed at runtime and are exercised against
actual published releases, not bypassed in tests.

An additional opt-in Linux integration test requires a working systemd user bus:

```console
python3 tests/update-systemd.py --xo target/debug/xo --syncd target/debug/xo-syncd
```

It registers uniquely named temporary runtime units, tests real stop/restart,
failed-health rollback, stopped-service/enablement preservation, and removes its
units afterward. It never uses the real `xo-syncd.service`. This is not a required
CI test because most hosted runners do not provide a systemd user session.
