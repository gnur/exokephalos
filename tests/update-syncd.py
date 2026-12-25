#!/usr/bin/env python3
"""Verify offline config validation and durable SIGTERM/SIGINT daemon restarts."""

import argparse
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time
import urllib.request


def run(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="xo-shutdown-") as temporary:
        root = Path(temporary)
        state = root / "state"
        config = root / "config.scm"
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        source = f'(xo-syncd-config (schema 1) (state-dir {json.dumps(str(state))}) (bind "127.0.0.1:{port}"))\n'
        config.write_text(source)
        env = dict(os.environ, HOME=str(root))
        invalid = subprocess.run([binary, "--config", config, "config-check"], env=env, capture_output=True)
        assert invalid.returncode != 0 and b"oidc-issuer" in invalid.stderr
        checked = json.loads(subprocess.check_output([binary, "--config", config, "--unsafe-disable-auth", "config-check"], env=env))
        assert checked["bind"] == f"127.0.0.1:{port}"
        assert not state.exists(), "config-check must not create/open workspace state"
        workspace_id = None
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        for shutdown in [signal.SIGTERM, signal.SIGINT]:
            with (root / "daemon.log").open("wb") as log:
                child = subprocess.Popen([binary, "--config", config, "--unsafe-disable-auth"], env=env, stdout=log, stderr=log)
                try:
                    for _ in range(100):
                        assert child.poll() is None, (root / "daemon.log").read_text()
                        try:
                            with opener.open(f"http://127.0.0.1:{port}/healthz", timeout=1) as response:
                                if response.read() == b"ok\n":
                                    break
                        except OSError:
                            pass
                        time.sleep(0.1)
                    else:
                        raise AssertionError("daemon did not become healthy")
                    if workspace_id is not None:
                        assert (state / "workspace-id").read_bytes() == workspace_id
                    child.send_signal(shutdown)
                    assert child.wait(timeout=30) == 0, (root / "daemon.log").read_text()
                    workspace_id = (state / "workspace-id").read_bytes()
                    assert config.read_text() == source
                finally:
                    if child.poll() is None:
                        child.kill()
                        child.wait()
        print("Config validation opened no state; SIGTERM/SIGINT shutdown and workspace identity survived restart.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    run(parser.parse_args().binary.resolve())
