#!/usr/bin/env python3
"""Windows self-update is intentionally disabled in favor of manual setup."""

import argparse
import os
from pathlib import Path
import subprocess
import tempfile


def run(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="xo-update-windows-notice-") as temporary:
        root = Path(temporary)
        home = root / "home"
        home.mkdir()
        environment = dict(os.environ, HOME=str(home), USERPROFILE=str(home))
        for args in [["update"], ["update", "--check"], ["update", "--dry-run"], ["update", "--recover", "--yes"]]:
            result = subprocess.run([binary, *args], env=environment, capture_output=True, text=True, timeout=30)
            output = result.stdout + result.stderr
            assert result.returncode != 0, (args, output)
            assert "Self-update is not supported on Windows" in output, (args, output)
            assert "manual Windows setup" in output, (args, output)
        assert not list(home.iterdir()), "Windows update notice must not initialize config/state"
        print("Windows update/check/dry-run/recovery all direct users to the manual release setup without modifying files.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    run(parser.parse_args().binary.resolve())
