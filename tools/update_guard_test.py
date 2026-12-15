"""Actual PowerShell update regression using only temporary installations.

Run with the previous and current release ZIPs; never targets the live server.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import zipfile

import httpx2
from rust_compat_test import Server, parse_sse_json


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(previous: Path, candidate: Path, updater: Path) -> None:
    with zipfile.ZipFile(candidate) as archive:
        expected_hashes = {name: hashlib.sha256(archive.read(name)).hexdigest()
                           for name in ("wejksv.exe", "webjku.exe")}
    with tempfile.TemporaryDirectory(prefix="webjk-update-guard-") as tmp:
        root = Path(tmp)
        for old in (True, False):
            installation = root / ("legacy" if old else "protected")
            installation.mkdir()
            with zipfile.ZipFile(previous if old else candidate) as archive:
                for name in ("wejksv.exe", "webjku.exe"):
                    (installation / name).write_bytes(archive.read(name))
            hashes = {name: digest(installation / name) for name in ("wejksv.exe", "webjku.exe")}
            fixture = root / ("legacy-data" if old else "protected-data")
            with Server(installation / "wejksv.exe", fixture) as server:
                # The fixture uses a random explicit port; the PowerShell
                # updater reads this same value from its disposable config.
                config_path = server.data / "webjk.config.json"
                config = json.loads(config_path.read_text(encoding="utf-8"))
                config.setdefault("server", {})["port"] = server.port
                config_path.write_text(json.dumps(config), encoding="utf-8")
                env = dict(os.environ, WEBJK_DATA_DIR=str(server.data), WEBJK_ROOT=str(server.root))
                command = [
                    "powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                    "-File", str(updater), "-ArchivePath", str(candidate), "-TargetRoot", str(installation),
                ]
                def update(allow=False):
                    return subprocess.run(command+ (["-AllowIdleSessions"] if allow else []),
                                          env=env, capture_output=True, timeout=90)
                def unchanged(result):
                    assert result.returncode != 0, result.stdout
                    assert server.process.poll() is None
                    assert all(digest(installation / name) == sha for name, sha in hashes.items())
                    health = httpx2.get(server.base + "/healthz", timeout=5).json()
                    assert health["ok"]
                current = httpx2.get(server.base+"/healthz",timeout=5).json()
                if old and current.get("update_shutdown_guard") != "session_idle_v2":
                    result = update()
                    unchanged(result)
                    assert b"protected shutdown is unavailable" in result.stderr, result.stderr
                    print("PowerShell legacy guard PASS: no forced stop or file change", flush=True)
                    continue
                allow_idle = current.get("idle_session_restart_supported") is True
                old_pid = server.process.pid
                with httpx2.Client(timeout=15) as client:
                    url = server.base + "/wjk"
                    headers = {"Accept": "application/json, text/event-stream"}
                    response = client.post(url, headers=headers, json={
                        "jsonrpc": "2.0", "id": 1, "method": "initialize",
                        "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                                   "clientInfo": {"name": "update-cli-test", "version": "1"}},
                    })
                    response.raise_for_status()
                    headers.update({"Mcp-Session-Id": response.headers["mcp-session-id"],
                                    "Mcp-Protocol-Version": "2025-06-18"})
                    try:
                        with client.stream("GET", url, headers=headers) as stream:
                            stream.raise_for_status()
                            result = update()
                            unchanged(result)
                            assert b"update deferred" in result.stderr, result.stderr
                            ping = client.post(url, headers=headers, json={
                                "jsonrpc": "2.0", "id": 2, "method": "ping"})
                            assert parse_sse_json(ping)["id"] == 2
                        # No GET stream is required for an open MCP session
                        # to be protected during a short transport outage.
                        result = update()
                        unchanged(result)
                        assert b"update deferred" in result.stderr, result.stderr
                    finally:
                        # For the new policy leave the detached session alive.
                        # The explicit flag (not an unconditional force stop)
                        # must retire it as part of real file replacement.
                        if not allow_idle:
                            client.delete(url, headers=headers).raise_for_status()
                    print("PowerShell live/detached session guard PASS: old PID and hashes preserved", flush=True)
                try:
                    result = update(allow_idle)
                    assert result.returncode == 0, (result.stdout, result.stderr)
                    health = httpx2.get(server.base + "/healthz", timeout=5).json()
                    assert health["ok"] and health["server_pid"] != old_pid, health
                    assert health["update_shutdown_guard"] == "session_idle_v2"
                    assert server.process.wait(10) == 0
                    assert all(digest(installation / name) == sha for name, sha in expected_hashes.items())
                    print("PowerShell idle protected restart PASS: verified candidate package, new PID", flush=True)
                    if allow_idle:
                        print("PowerShell confirmed idle session restart PASS: explicit opt-in updates despite retained idle record",flush=True)
                finally:
                    # Only the freshly launched disposable installation's
                    # endpoint is eligible; never touch a live installation.
                    try:
                        health = httpx2.get(server.base + "/healthz", timeout=2).json()
                        if health.get("server_pid") not in (None, old_pid):
                            pid = health["server_pid"]
                            response = httpx2.post(
                                server.base + f"/admin/shutdown?idle=1&pid={pid}", timeout=5)
                            response.raise_for_status()
                            deadline = time.monotonic() + 10
                            while (server.data / "wejksv.pid").exists() and time.monotonic() < deadline:
                                time.sleep(.1)
                    except httpx2.TransportError:
                        pass


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("previous", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--updater", type=Path, default=Path(__file__).with_name("safe_update.ps1"))
    args = parser.parse_args()
    run(args.previous.resolve(), args.candidate.resolve(), args.updater.resolve())
