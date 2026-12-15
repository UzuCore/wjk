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
        env.update(WEBJK_ENABLE_DESKTOP_CONTROL="0",WEBJK_ENABLE_BROWSER_CONTROL="0")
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
            _, r = rpc(7,"tools/call",{"name":"workflow_inspect","arguments":{"path":str(root),
                "changed_paths":["lib.rs"],"verification_mode":"reviewed","verification_kinds":["test","check"]}})
            assert not r.get("isError"),r
            inspection=r["structuredContent"]
            plan=inspection["verification_plan"]
            assert [s["command"] for s in plan["steps"]]==["cargo check","cargo test"],plan
            wid=inspection["workflow_id"]
            _,r=rpc(8,"tools/call",{"name":"workflow_inspect","arguments":{"action":"status","workflow_id":wid,"include_plan":True}})
            assert r["structuredContent"]["status"]=="ready" and r["structuredContent"]["verification_plan"]["plan_sha256"]==plan["plan_sha256"],r
            _,r=rpc(9,"tools/call",{"name":"workflow_inspect","arguments":{"action":"list","path":str(root)}})
            assert any(row["workflow_id"]==wid for row in r["structuredContent"]["workflows"]),r
            _,r=rpc(10,"tools/call",{"name":"workflow_apply","arguments":{"workflow_id":wid,"request_id":"smoke-no-approval",
                "patch":f"*** Begin Patch\n*** Update File: {root/'lib.rs'}\n@@\n-pub fn release_probe() {{}}\n+pub fn changed_probe() {{}}\n*** End Patch"}})
            assert r.get("isError") and (root/"lib.rs").read_text(encoding="utf-8")=="pub fn release_probe() {}\n",r
            _,r=rpc(11,"tools/call",{"name":"read_text_files","arguments":{"requests":[
                {"kind":"repo_symbols","path":str(root),"analysis_symbol_mode":"syntax","analysis_symbol_query":"release_probe"},
                {"kind":"repo_map","path":str(root),"analysis_include_tree":True,"analysis_tree_max_rows":1},
                {"kind":"project_profile","path":str(root),"analysis_include_dependencies":True}
            ],"max_total_chars":20000}})
            assert not r.get("isError") and r["structuredContent"]["succeeded"]==3,r
            syntax,tree,profile=[row["result"] for row in r["structuredContent"]["results"]]
            assert syntax["symbols"][0]["name"]=="release_probe" and syntax["symbols"][0]["source"]=="syntax",syntax
            assert not syntax["syntax"]["semantic_resolution"] and tree["tree"]["returned"]==1 and tree["tree"]["listing_sha256"],tree
            assert any(p["name"]=="smoke" and p["ecosystem"]=="cargo" for p in profile["dependency_analysis"]["projects"]),profile
            assert {"task_plan","desktop_control","browser_control","inspect_document","resumable_copy"} <= names
            def call(rid,name,arguments):
                _, result=rpc(rid,"tools/call",{"name":name,"arguments":arguments})
                assert not result.get("isError"),result
                return result["structuredContent"]
            task=call(12,"task_plan",{"action":"create","path":str(root),"title":"Smoke","steps":["Verify"],"request_id":"smoke-plan"})
            task=call(13,"task_plan",{"action":"update","plan_id":task["plan_id"],"expected_revision":1,"step_index":0,"step_state":"done","note":"Verified"})
            assert task["complete"] and task["revision"]==2 and not task["execution_automatic"]
            assert not call(14,"desktop_control",{"action":"status"})["enabled"]
            assert not call(15,"browser_control",{"action":"status"})["enabled"]
            assert not call(16,"resumable_copy",{"action":"status"})["pending"]
            doc=call(17,"inspect_document",{"path":str(root/"한글.txt")})
            assert doc["units"][0]["text"]=="한글🙂" and doc["read_only"]
            repeat=call(18,"read_text_files",{"requests":[{"kind":"repo_symbols","path":str(root),"analysis_symbol_mode":"syntax","analysis_symbol_query":"release_probe"}],"max_total_chars":20000})
            assert repeat["results"][0]["result"]["syntax"]["cache_hits"]>=1
            assert request("DELETE", "/wjk")[0] in (200,204)
            print(f"Release smoke PASS: version, HTTP/SSE, {mode} {count}, Unicode, workflow, syntax/cache/tree/dependencies, durable plan, document, disabled GUI/browser, transfer status")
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
    smoke(args, "compact", 21)
    smoke(args, "full", 40)
if __name__ == "__main__":
    main()
