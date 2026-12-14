"""Quick stdlib-only smoke for the actual packaged Windows server."""
import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time

def smoke(args, mode, count):
    exe = args.exe.resolve()
    with tempfile.TemporaryDirectory(prefix="wjk-release-smoke-") as tmp:
        root = Path(tmp)
        (root / "한글.txt").write_bytes("한글🙂\n".encode("utf-8"))
        (root / "Cargo.toml").write_text("[package]\nname='smoke'\n", encoding="utf-8")
        (root / "lib.rs").write_text("pub fn release_probe() {}\n", encoding="utf-8")
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        env = dict(os.environ, WEBJK_ROOT=str(root), WEBJK_TOOL_MODE=mode)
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
                        assert h["ok"] and h["version"] == args.version and h["tool_count"] == count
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
            names = {x["name"] for x in r["tools"]}
            assert len(r["tools"]) == count and len(names) == count
            specialists = {"repo_map","repo_symbols","project_profile","detect_test_commands","git_status","git_diff","file_info","workspace_doctor"}
            assert specialists <= names if mode == "full" else not (specialists & names)
            _, r = rpc(3, "tools/call", {"name":"read_text_file","arguments":{"path":str(root / "한글.txt")}})
            assert r["structuredContent"]["content"] == "한글🙂\n"
            _, r = rpc(4, "tools/call", {"name":"read_text_files","arguments":{"requests":[
                {"kind":"repo_symbols","path":str(root),"analysis_symbol_query":"release_probe"},
                {"kind":"detect_test_commands","path":str(root),"analysis_command_kind":"test"},
                {"kind":"file_info","path":str(root/"한글.txt"),"hash_sha256":True}
            ],"max_total_chars":15000}})
            assert not r.get("isError"),r
            result = r["structuredContent"]
            assert result["succeeded"] == 3, result
            rows = [row["result"] for row in result["results"]]
            assert rows[0]["symbols"][0]["name"] == "release_probe", rows
            assert rows[1]["commands"][0]["command"] == "cargo test" and rows[1]["commands_executed"] is False, rows
            assert rows[2]["sha256"] == hashlib.sha256((root/"한글.txt").read_bytes()).hexdigest(),rows
            if mode == "full":
                _, r = rpc(5, "tools/call", {"name":"repo_map","arguments":{"path":str(root)}})
                assert r["structuredContent"]["view"] == "map",r
                _, r = rpc(6, "tools/call", {"name":"workspace_doctor","arguments":{"path":str(root)}})
                assert r["structuredContent"]["checks_are_read_only"],r
            assert request("DELETE", "/wjk")[0] in (200,204)
            print(f"Release smoke PASS: version, actual HTTP/SSE, {mode} {count}, Unicode read, specialist batch")
        finally:
            if child.poll() is None:
                child.terminate()
                try: child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill(); child.wait()

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("version")
    args = parser.parse_args()
    smoke(args, "compact", 16)
    smoke(args, "full", 35)
if __name__ == "__main__":
    main()
