#!/usr/bin/env python3
"""Build the updater manifest from the release executable's schema inventory."""

import argparse
import hashlib
import json
from pathlib import Path
import re


def build(assets: Path, inventory: dict, version: str, commit: str) -> dict:
    if not re.fullmatch(r"\d{8}T\d{6}Z", version):
        raise ValueError("release version must be a UTC timestamp")
    if not re.fullmatch(r"[a-f0-9]{40}", commit):
        raise ValueError("commit must be a full source SHA")
    names = [
        "xo-x86_64-unknown-linux-gnu.tar.gz",
        "xo-aarch64-unknown-linux-gnu.tar.gz",
        "xo-aarch64-apple-darwin.tar.gz",
        "xo-x86_64-pc-windows-msvc.zip",
    ]
    archives = {}
    for name in names:
        with (assets / name).open("rb") as archive:
            archives[name] = hashlib.file_digest(archive, "sha256").hexdigest()
    return {
        "protocol": inventory["protocol"],
        "version": version,
        "commit": commit,
        "state_epoch": inventory["state_epoch"],
        "native_schema": inventory["native_schema"],
        "syncd_schema": inventory["syncd_schema"],
        "archives": archives,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--assets", type=Path, required=True)
    parser.add_argument("--inventory", type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--commit", required=True)
    args = parser.parse_args()
    manifest = build(args.assets, json.loads(args.inventory.read_text()), args.version, args.commit)
    (args.assets / "xo-update.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    main()
