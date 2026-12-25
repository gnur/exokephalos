#!/usr/bin/env python3
"""Offline tests for the authenticated updater manifest's release inputs."""

import hashlib
from pathlib import Path
import runpy
import tempfile
import unittest

BUILD = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts/release-manifest.py"))["build"]


class ManifestTests(unittest.TestCase):
    def test_inventory_and_all_platform_digests_are_bound(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            assets = Path(temporary)
            names = [
                "xo-x86_64-unknown-linux-gnu.tar.gz",
                "xo-aarch64-unknown-linux-gnu.tar.gz",
                "xo-aarch64-apple-darwin.tar.gz",
                "xo-x86_64-pc-windows-msvc.zip",
            ]
            for name in names:
                (assets / name).write_bytes(name.encode())
            inventory = {"protocol": 1, "state_epoch": 1, "native_schema": 5, "syncd_schema": 1}
            manifest = BUILD(assets, inventory, "20261225T120000Z", "a" * 40)
            for key, value in inventory.items():
                self.assertEqual(manifest[key], value)
            self.assertEqual(manifest["archives"], {name: hashlib.sha256(name.encode()).hexdigest() for name in names})
            (assets / names[0]).unlink()
            with self.assertRaises(FileNotFoundError):
                BUILD(assets, inventory, "20261225T120000Z", "a" * 40)

    def test_invalid_versions_and_source_commits_are_rejected(self) -> None:
        for version, commit in [("../../escape", "a" * 40), ("20261225T120000Z", "main")]:
            with self.assertRaises(ValueError):
                BUILD(Path("unused"), {}, version, commit)


if __name__ == "__main__":
    unittest.main()
