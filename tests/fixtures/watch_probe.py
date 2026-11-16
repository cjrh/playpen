"""Synthetic watch workload. No persistent files; optional public HTTPS request."""
import argparse
import pathlib
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

parser = argparse.ArgumentParser()
parser.add_argument("--network", action="store_true")
args = parser.parse_args()

cache = pathlib.Path.home() / ".cache"
cache.mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(prefix="playpen-watch-", dir="/tmp") as tmp:
    with tempfile.TemporaryDirectory(prefix="playpen-watch-", dir=cache) as cached:
        for directory in (tmp, cached):
            path = pathlib.Path(directory) / "probe.txt"
            path.write_text("synthetic watch data")
            assert path.read_text() == "synthetic watch data"
            print(f"PROBE_PATH={path}", flush=True)
        subprocess.run(
            [sys.executable, "-c", "from pathlib import Path; Path('child.txt').write_text('child')"],
            cwd=tmp,
            check=True,
        )
        try:
            (pathlib.Path(tmp) / "missing.txt").read_text()
        except FileNotFoundError:
            pass
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.sendto(b"synthetic watch probe", ("127.0.0.1", 9))
        if args.network:
            with urllib.request.urlopen("https://google.com", timeout=20) as response:
                print(f"HTTPS_STATUS={response.status}", flush=True)
        allocation = bytearray(32 * 1024 * 1024)
        deadline = time.monotonic() + 2.5
        while time.monotonic() < deadline:
            pass
print("PROBE_DONE", flush=True)
