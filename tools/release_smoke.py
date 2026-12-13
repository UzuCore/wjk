"""Quick stdlib-only smoke for the actual packaged Windows server."""
import argparse
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("version")
    args = parser.parse_args()
    exe = args.exe.resolve()
    with tempfile.TemporaryDirectory(prefix="wjk-release-smoke-") as tmp:
        root = Path(tmp)
        (root / "한글.txt").write_bytes("한글🙂\n".encode("utf-8"))
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        env = dict(os.environ, WEBJK_ROOT=str(root), WEBJK_TOOL_MODE="compact")
        # No production credentials or settings; only the isolated root and port.
        child = subprocess.Popen([str(exe), "--headless", "--data-dir", str(root / "data"),
                                  "--port", str(port)], cwd=exe.parent, env=env,
                                 creationflags=subprocess.CREATE_NO_WINDOW)
        headers = {"Accept": "application/json, text/event-stream", "Content-Type": "application/json"}
        def request(method, path, obj=None):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                conn.request(method, path, body=None if obj is None else json.dumps(obj).encode(), headers=headers)
                r = conn.getresponse()
                raw = r.read(2 * 1024 * 1024 + 1)
                assert len(raw) <= 2 * 1024 * 1024
                return r.status, dict((k.lower(), v) for k,v in r.getheaders()), raw
            finally:
                conn.close()
        def rpc(rid, method, params):
            code, h, raw = request("POST", "/wjk", {"jsonrpc":"2.0","id":rid,"method":method,"params":params})
            assert code == 200 and h["content-type"].startswith("text/event-stream")
            result = json.loads(next(line[6:] for line in raw.decode("utf-8").splitlines() if line.startswith("data: ")))
            assert result["id"] == rid and "result" in result, result
            return h, result["result"]
        try:
            deadline = time.monotonic() + 12
            while time.monotonic() < deadline:
                assert child.poll() is None
                try:
                    status, _, raw = request("GET", "/healthz")
                    if status == 200:
                        h = json.loads(raw)
                        assert h["ok"] and h["version"] == args.version and h["tool_count"] == 16
                        break
                except OSError:
                    pass
                time.sleep(.1)
            else:
                raise RuntimeError("Packaged server failed to start")
            h, r = rpc(1, "initialize", {"protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"wjk-release-smoke","version":"1"}})
            assert r["protocolVersion"] == "2025-06-18"
            headers.update({"Mcp-Session-Id":h["mcp-session-id"],"Mcp-Protocol-Version":"2025-06-18"})
            assert request("POST", "/wjk", {"jsonrpc":"2.0","method":"notifications/initialized"})[0] == 202
            _, r = rpc(2, "tools/list", {})
            assert len(r["tools"]) == 16 and len({x["name"] for x in r["tools"]}) == 16
            _, r = rpc(3, "tools/call", {"name":"read_text_file","arguments":{"path":str(root / "한글.txt")}})
            assert r["structuredContent"]["content"] == "한글🙂\n"
            assert request("DELETE", "/wjk")[0] in (200,204)
            print("Release smoke PASS: version, actual HTTP/SSE, Compact 16, Unicode read")
        finally:
            if child.poll() is None:
                child.terminate()
                try: child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill(); child.wait()
if __name__ == "__main__":
    main()
