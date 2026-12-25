#!/usr/bin/env python3
"""Offline native updater protocol/recovery smoke test, including Windows handoff."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def digest(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def native(path: Path) -> str:
    value = str(path.resolve())
    return "\\\\?\\" + value if os.name == "nt" and not value.startswith("\\\\?\\") else value


def windows_acl(path: Path) -> str:
    value = str(path.resolve())
    if value.startswith("\\\\?\\UNC\\"):
        value = "\\\\" + value[len("\\\\?\\UNC\\"):]
    elif value.startswith("\\\\?\\"):
        value = value[len("\\\\?\\"):]
    quoted = "'" + value.replace("'", "''") + "'"
    script = f"$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[System.Text.UTF8Encoding]::new(); (Get-Acl -LiteralPath {quoted}).Sddl"
    # Windows normalizes os.environ keys to uppercase; a plain dict is not
    # case-insensitive, unlike CreateProcess/Rust's environment handling.
    env = {key: value for key, value in os.environ.items() if key.casefold() != "psmodulepath"}
    return subprocess.check_output(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script], env=env).decode("utf-8").strip()


def windows_acl_policy(path: Path) -> dict:
    value = str(path.resolve())
    if value.startswith("\\\\?\\UNC\\"):
        value = "\\\\" + value[len("\\\\?\\UNC\\"):]
    elif value.startswith("\\\\?\\"):
        value = value[len("\\\\?\\"):]
    quoted = "'" + value.replace("'", "''") + "'"
    script = (
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[System.Text.UTF8Encoding]::new(); "
        f"$acl=Get-Acl -LiteralPath {quoted}; "
        "$sid=[System.Security.Principal.SecurityIdentifier]; "
        "$rules=@($acl.GetAccessRules($true,$true,$sid) | ForEach-Object { "
        "[pscustomobject]@{sid=$_.IdentityReference.Value; rights=[int]$_.FileSystemRights; "
        "type=[int]$_.AccessControlType; inheritance=[int]$_.InheritanceFlags; "
        "propagation=[int]$_.PropagationFlags; inherited=$_.IsInherited} }); "
        "[pscustomobject]@{owner=$acl.GetOwner($sid).Value; group=$acl.GetGroup($sid).Value; "
        "protected=$acl.AreAccessRulesProtected; rules=$rules} | ConvertTo-Json -Depth 4 -Compress"
    )
    env = {key: value for key, value in os.environ.items() if key.casefold() != "psmodulepath"}
    return json.loads(subprocess.check_output(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script], env=env))


def run(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="xo-update-smoke-") as temporary:
        root = Path(temporary).resolve()
        home = root / "home"
        home.mkdir()
        env = dict(os.environ, HOME=str(home), USERPROFILE=str(home))
        suffix = ".exe" if os.name == "nt" else ""
        installation = root / "bin"
        installation.mkdir()
        installed = installation / ("xo" + suffix)
        shutil.copy2(binary, installed)
        inventory = json.loads(subprocess.check_output([installed, "update-inventory"], env=env))
        assert inventory["protocol"] == 1
        config = root / "config.scm"
        original = '; keep this comment\n(xo-config (schema 4) (state-dir "~/state") (projection "~/notes"))\n'
        if os.name == "nt":
            original = original.replace("\n", "\r\n")
        config.write_bytes(original.encode())
        request = root / "request.json"
        request.write_text(json.dumps({"protocol": 1, "home": str(home), "files": [{"kind": "native", "path": str(config)}]}))
        plan = json.loads(subprocess.check_output([installed, "update-plan", "--request", request], env=env))
        assert plan["files"][0]["document"] == original.replace("(schema 4)", "(schema 5)")
        assert plan["files"][0]["original_hash"] == digest(config)
        assert config.read_bytes().decode() == original
        assert not list(home.iterdir()), "migration preflight must not initialize workspace/runtime state"

        config.write_bytes(original.replace("(schema 4)", "(schema 99)").encode())
        rejected = subprocess.run([installed, "update-plan", "--request", request], env=env, capture_output=True)
        assert rejected.returncode != 0
        assert b"newer" in rejected.stderr
        config.write_bytes(original.encode())

        # Simulate interruption after replacing both a binary and a config.
        # A harmless ELF/PE overlay keeps the modified executable runnable.
        # Recovery must replace that executable after its parent exits on Windows.
        work = installation / ".xo-update"
        work.mkdir(mode=0o700)
        shutil.copy2(binary, work / ("helper" + suffix))
        replacements = []
        expected_policies = []
        for index, destination in enumerate([installed, config]):
            backup = work / f"backup-{index}"
            candidate = work / f"candidate-{index}"
            shutil.copy2(destination, backup)
            if destination == installed:
                candidate.write_bytes(destination.read_bytes() + b"xo-update-smoke-overlay")
            else:
                candidate.write_bytes(original.replace("(schema 4)", "(schema 5)").encode())
            metadata = destination.stat()
            entry = {
                "path": native(destination), "backup": native(backup), "candidate": native(candidate),
                "original_hash": digest(backup), "candidate_hash": digest(candidate), "intent": True,
            }
            if os.name != "nt":
                entry.update(mode=metadata.st_mode, uid=metadata.st_uid, gid=metadata.st_gid)
            else:
                entry["acl"] = windows_acl(destination)
                expected_policies.append(windows_acl_policy(destination))
            replacements.append(entry)
            # copyfile preserves the existing executable's permissions.
            shutil.copyfile(candidate, destination)
        (work / "journal.json").write_text(json.dumps({
            "protocol": 1, "version": "smoke", "phase": "Applying", "replacements": replacements, "services": [],
        }))
        completed = subprocess.run([installed, "update", "--recover", "--yes"], env=env, capture_output=True, timeout=120)
        if completed.returncode:
            raise RuntimeError(completed.stderr.decode(errors="replace"))
        assert json.loads((work / "journal.json").read_text())["phase"] == "Recovered", completed.stdout
        assert digest(installed) == digest(binary)
        assert config.read_bytes().decode() == original
        assert all(Path(entry["backup"]).exists() for entry in replacements)
        if os.name == "nt":
            assert "Completed" in (work / "result.txt").read_text()
            for entry, expected in zip(replacements, expected_policies):
                # Windows can normalize SDDL bookkeeping flags. Preserve the
                # complete authorization policy, including ACE order, owner,
                # group and inheritance/protection, not its textual encoding.
                actual = windows_acl_policy(Path(entry["path"]))
                assert actual == expected, {"expected_policy": expected, "actual_policy": actual,
                                            "expected_sddl": entry["acl"], "actual_sddl": windows_acl(Path(entry["path"]))}
        print("Updater target protocol, manual blocker, binary/config recovery and native handoff passed.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    run(parser.parse_args().binary.resolve())
