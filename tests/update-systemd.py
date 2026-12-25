#!/usr/bin/env python3
"""Opt-in real systemd-user transaction test using temporary, uniquely named units.

Requires a working user bus and built xo/xo-syncd. Never touches xo-syncd.service.
It registers only its own runtime unit links and removes them in finally.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import socket
import subprocess
import tempfile
import time
import uuid
import urllib.request

PROPERTIES = "LoadState,ActiveState,MainPID,ExecStart,WorkingDirectory,User,Environment,EnvironmentFiles,RootDirectory,RootImage,DynamicUser,Transient,NeedDaemonReload,FragmentPath,DropInPaths"


def systemctl(*args: str, check: bool = True) -> str:
    result = subprocess.run(["systemctl", "--no-ask-password", "--no-pager", "--user", *args], check=check, capture_output=True, text=True)
    return result.stdout.strip()


def digest(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def service(unit: str, health: str, fail_health: bool) -> dict:
    fields = dict(line.split("=", 1) for line in systemctl("show", unit, "--property=" + PROPERTIES).splitlines() if "=" in line)
    stable = {key: value for key, value in fields.items() if key not in ["MainPID", "ActiveState", "ExecStart", "NeedDaemonReload"]}
    for part in fields["ExecStart"].split(" ; "):
        if part.startswith("{ "):
            part = part[2:]
        if part.startswith(("path=", "argv[]=")):
            stable[part] = ""
    for key in ["FragmentPath", "DropInPaths"]:
        for path in shlex.split(fields.get(key, "")):
            stable["file:" + path] = digest(Path(path))
    pid = int(fields.get("MainPID", "0")) or None
    if pid:
        args = Path(f"/proc/{pid}/cmdline").read_bytes().rstrip(b"\0").decode().split("\0")
    else:
        declared = next(part[len("argv[]="):] for part in fields["ExecStart"].split(" ; ") if part.startswith("argv[]="))
        args = shlex.split(declared)
    return {
        "controller": "SystemdUser", "name": unit, "arguments": args[1:],
        "working_directory": fields["WorkingDirectory"] or str(Path.home()),
        "running": fields["ActiveState"] == "active", "pid": pid,
        "definition": hashlib.sha256(json.dumps(stable, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()).hexdigest(),
        "health_url": "http://127.0.0.1:1/healthz" if fail_health else health,
        "rollback_health_url": health, "expected_version": None, "rollback_version": None,
    }


def port() -> int:
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def wait_health(url: str) -> None:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    for _ in range(100):
        try:
            with opener.open(url, timeout=1) as response:
                if response.read() == b"ok\n":
                    return
        except OSError:
            pass
        time.sleep(0.1)
    raise AssertionError("fixture service did not become healthy")


def run(xo: Path, syncd: Path) -> None:
    root_parent = Path("/tmp/opencode")
    root_parent.mkdir(exist_ok=True)
    units = [f"xo-updater-test-{uuid.uuid4().hex}-{state}.service" for state in ["running", "stopped"]]
    with tempfile.TemporaryDirectory(prefix="systemd-update-", dir=root_parent) as temporary:
        root = Path(temporary).resolve()
        installation = root / "bin"
        installation.mkdir()
        shutil.copy2(xo, installation / "xo")
        shutil.copy2(syncd, installation / "xo-syncd")
        config = root / "native.scm"
        original_config = '; preserve my comment\n(xo-config (schema 4) (state-dir "~/state") (projection "~/notes"))\n'
        config.write_text(original_config)
        health = []
        registered = []
        try:
            for index, unit in enumerate(units):
                bind = f"127.0.0.1:{port()}"
                health.append(f"http://{bind}/healthz")
                daemon_config = root / f"syncd-{index}.scm"
                daemon_config.write_text(f'(xo-syncd-config (schema 1) (state-dir {json.dumps(str(root / f"state-{index}"))}) (bind "{bind}"))\n')
                definition = root / unit
                definition.write_text(f"[Service]\nType=simple\nWorkingDirectory={root}\nExecStart={installation / 'xo-syncd'} --config {daemon_config} --unsafe-disable-auth\nTimeoutStopSec=10s\n")
                systemctl("link", "--runtime", str(definition))
                registered.append(unit)
            systemctl("daemon-reload")
            systemctl("start", units[0])
            wait_health(health[0])
            enablement = [systemctl("is-enabled", unit, check=False) for unit in units]
            old_pid = systemctl("show", units[0], "--property=MainPID", "--value")
            for should_fail in [True, False]:
                work = installation / ".xo-update"
                if work.exists():
                    work.rename(installation / ".previous-test-transaction")
                work.mkdir(mode=0o700)
                shutil.copy2(xo, work / "helper")
                replacements = []
                for index, destination in enumerate([installation / "xo", installation / "xo-syncd", config]):
                    backup = work / f"backup-{index}"
                    candidate = work / f"candidate-{index}"
                    shutil.copy2(destination, backup)
                    candidate.write_bytes(destination.read_bytes() + b"updater-test-overlay" if destination != config else original_config.replace("(schema 4)", "(schema 5)").encode())
                    metadata = destination.stat()
                    replacements.append({
                        "path": str(destination), "backup": str(backup), "candidate": str(candidate),
                        "original_hash": digest(backup), "candidate_hash": digest(candidate), "intent": False,
                        "mode": metadata.st_mode, "uid": metadata.st_uid, "gid": metadata.st_gid,
                    })
                journal = {"protocol": 1, "version": "systemd-fixture", "phase": "Prepared", "replacements": replacements, "services": [service(unit, url, should_fail) for unit, url in zip(units, health)], "services_touched": False}
                (work / "journal.json").write_text(json.dumps(journal))
                result = subprocess.run([work / "helper", "update-apply", "--directory", work, "--parent-pid", "0"], capture_output=True, timeout=120)
                assert (result.returncode != 0) == should_fail, result.stderr
                assert json.loads((work / "journal.json").read_text())["phase"] == ("Recovered" if should_fail else "Committed"), result.stderr
                assert config.read_text() == (original_config if should_fail else original_config.replace("(schema 4)", "(schema 5)"))
                if should_fail:
                    assert all(digest(Path(entry["path"])) == entry["original_hash"] for entry in replacements)
                wait_health(health[0])
                assert systemctl("show", units[0], "--property=MainPID", "--value") != old_pid
                assert systemctl("is-active", units[1], check=False) == "inactive"
                assert not (root / "state-1").exists()
                assert [systemctl("is-enabled", unit, check=False) for unit in units] == enablement
            print("Real systemd stop/restart, failed-health rollback, config preservation, stopped-service and enablement preservation passed.")
        finally:
            for unit in registered:
                systemctl("stop", unit, check=False)
                systemctl("disable", "--runtime", unit, check=False)
                systemctl("reset-failed", unit, check=False)
            if registered:
                systemctl("daemon-reload", check=False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--xo", type=Path, required=True)
    parser.add_argument("--syncd", type=Path, required=True)
    args = parser.parse_args()
    run(args.xo.resolve(), args.syncd.resolve())
