"""Windows browser cleanup regression, using only disposable owned profiles."""
from __future__ import annotations

import argparse
import ctypes
from ctypes import wintypes
import json
from pathlib import Path
import tempfile
import threading
import time

import anyio
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client
from rust_compat_test import Server
from extended_compat_test import call


async def exercise(server, engine, baseline):
    async with streamable_http_client(server.base + "/wjk") as (r, w):
        async with ClientSession(r, w) as session:
            await session.initialize()
            status = await call(session, "browser_control", {"action": "status"})
            if not status[engine + "_available"]:
                print(f"Browser cleanup SKIP: {engine} not installed", flush=True)
                return
            browser = await call(session, "browser_control", {
                "action": "launch", "engine": engine, "headless": True, "confirm": True})
            profile = server.data / "browser-sessions" / browser["browser_id"]
            assert profile.is_dir()
            locked = profile / "webjk-cleanup-fixture.txt"
            locked.write_bytes(b"temporary sharing violation")
            unrelated = profile.parent / "unrelated-fixture.txt"
            unrelated.write_bytes(b"keep")
            kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
            kernel.CreateFileW.restype = wintypes.HANDLE
            kernel.CloseHandle.argtypes = [wintypes.HANDLE]
            kernel.CloseHandle.restype = wintypes.BOOL
            kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
            kernel.OpenProcess.restype = wintypes.HANDLE
            kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
            kernel.WaitForSingleObject.restype = wintypes.DWORD
            job = await call(session, "process_control", {
                "action": "status", "process_id": browser["process_id"]})
            process = kernel.OpenProcess(0x100000, False, job["pid"])
            assert process, ctypes.get_last_error()
            handle = kernel.CreateFileW(str(locked), 0x80000000, 1, None, 3, 0, None)
            assert handle not in (None, ctypes.c_void_p(-1).value), ctypes.get_last_error()
            # Mimic a delayed release by a descendant or an OS file scanner.
            # Hold the read handle until the owned browser has stopped,
            # then for another 1.5s. No actual user profile is touched.
            released = threading.Event()
            def release():
                try:
                    kernel.WaitForSingleObject(process, 10000)
                    time.sleep(1.5)
                finally:
                    kernel.CloseHandle(handle)
                    kernel.CloseHandle(process)
                    released.set()
            thread = threading.Thread(target=release, daemon=True)
            thread.start()
            try:
                start = time.monotonic()
                closed = await call(session, "browser_control", {
                    "action": "close", "browser_id": browser["browser_id"], "confirm": True})
                elapsed = time.monotonic() - start
                assert closed["closed"]
                assert not (await call(session, "browser_control", {"action": "status"}))["sessions"]
                assert unrelated.read_bytes() == b"keep"
                print(json.dumps({"engine":engine,"baseline":baseline,
                    "profile_removed":closed["profile_removed"],"profile_exists":profile.exists(),
                    "elapsed_seconds":round(elapsed,3)}),flush=True)
                if not baseline:
                    assert closed["profile_removed"] and not profile.exists(),closed
            finally:
                await anyio.to_thread.run_sync(thread.join, 15)
                assert released.is_set()


async def main(exe, baseline):
    with tempfile.TemporaryDirectory(prefix="webjk-browser-cleanup-") as tmp:
        with Server(exe, Path(tmp) / "fixture", browser_control=True) as server:
            for engine in ("chrome", "edge"):
                await exercise(server, engine, baseline)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("--baseline", action="store_true")
    args = parser.parse_args()
    anyio.run(main, args.exe.resolve(), args.baseline)
