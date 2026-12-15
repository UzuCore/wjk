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
            # The actual initialize response and the UI embed the same
            # mode-specific text, not just a decorative documentation page.
            assets = Path(__file__).resolve().parents[1] / "assets"
            authority = (assets / f"authority-{mode}.txt").read_text(encoding="utf-8").rstrip()
            actual_authority = r["instructions"].replace("\r\n", "\n")
            assert actual_authority == authority or actual_authority.startswith(
                authority + "\n\nAGENTS.md for the default path (digest ")
            assert len(authority) <= 4000
            assert all(word in authority for word in (
                "open_workspace", "instructions_digest", "request_id",
                "workflow_inspect", "task_plan", "next_output_cursor",
                "translation_batch", "translation_review_batch",
            ))
            headers.update({"Mcp-Session-Id":h["mcp-session-id"],"Mcp-Protocol-Version":"2025-06-18"})
            assert request("POST", "/wjk", {"jsonrpc":"2.0","method":"notifications/initialized"})[0] == 202
            _, r = rpc(2, "tools/list", {})
            names = {x["name"] for x in r["tools"]}
            assert len(r["tools"]) == count and len(names) == count
            catalog = {x["name"]:x["inputSchema"]["properties"] for x in r["tools"]}
            descriptions = {x["name"]:x["description"] for x in r["tools"]}
            assert "document_cursor" in descriptions["read_text_files"]
            assert "review" in catalog["read_text_files"]["requests"]["items"]["properties"]["kind"]["enum"]
            assert "never overwrites/deletes" in descriptions["path_operation" if mode == "compact" else "copy_path"]
            assert {"active","monitors","uia_tree","capture","wait","scroll","drag","maximize"} <= set(catalog["desktop_control"]["action"]["enum"])
            assert {"ax_tree","wait","fill_fields","capture"} <= set(catalog["browser_control"]["action"]["enum"])
            assert {"document_operation","system_control","project_review"} <= names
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
            desktop=call(14,"desktop_control",{"action":"status"})
            assert not desktop["enabled"] and desktop["capabilities"]["uia_tree"] and desktop["capabilities"]["window_capture_bmp"]
            assert not call(15,"browser_control",{"action":"status"})["enabled"]
            assert not call(16,"resumable_copy",{"action":"status"})["pending"]
            doc=call(17,"inspect_document",{"path":str(root/"한글.txt")})
            assert doc["units"][0]["text"]=="한글🙂" and doc["read_only"]
            repeat=call(18,"read_text_files",{"requests":[{"kind":"repo_symbols","path":str(root),"analysis_symbol_mode":"syntax","analysis_symbol_query":"release_probe"}],"max_total_chars":20000})
            assert repeat["results"][0]["result"]["syntax"]["cache_hits"]>=1
            _, denied=rpc(19,"tools/call",{"name":"desktop_control","arguments":{"action":"monitors"}})
            assert denied.get("isError"),denied
            image=root/"disabled.png"
            _, denied=rpc(20,"tools/call",{"name":"browser_control","arguments":{"action":"capture","browser_id":"disabled","tab_id":"disabled","output_path":str(image),"confirm":True}})
            assert denied.get("isError") and not image.exists(),denied
            assert not call(21,"system_control",{"action":"status"})["enabled"]
            _,denied=rpc(22,"tools/call",{"name":"system_control","arguments":{"action":"processes"}})
            assert denied.get("isError"),denied
            pdf=root/"release-fixture.pdf"
            created=call(23,"document_operation",{"action":"pdf_create","output_path":str(pdf),"text":"WebJK release fixture","confirm":True})
            assert created["sha256"]==hashlib.sha256(pdf.read_bytes()).hexdigest(),created
            info=call(24,"inspect_document",{"path":str(pdf)})
            assert info["page_count"]==1 and "WebJK release fixture" in info["units"][0]["text"],info
            report=call(25,"project_review",{"action":"diagnostics"})
            assert report["sensitive_fields_omitted"] and report["metrics"]["tool_count"]==count and not report["external_tunnel_verified"],report
            export=root/"report.json"
            assert call(26,"document_operation",{"action":"diagnostic_export","output_path":str(export),"confirm":True})["saved"]
            assert "owner_token" not in export.read_text(encoding="utf-8")
            # A smaller instruction prompt must not weaken existing gates.
            project = root / "authority-fixture"
            project.mkdir()
            rules = project / "AGENTS.md"
            rules.write_bytes(b"Keep fixture changes scoped.\n")
            target = project / "guarded.txt"
            patch = f"*** Begin Patch\n*** Add File: {target}\n+fixture\n*** End Patch"
            _, denied = rpc(27, "tools/call", {"name":"apply_patch", "arguments":{"patch":patch}})
            assert denied.get("isError") and not target.exists(), denied
            workspace = call(28, "open_workspace", {"path":str(project)})
            context = workspace["instructions"]
            assert any("Keep fixture changes scoped." in f["content"] for f in context["files"]), context
            mutation = {"patch":patch,"instructions_digest":context["digest"],"request_id":"authority-smoke-edit"}
            assert call(29,"apply_patch",mutation)["status"] == "applied"
            assert call(30,"apply_patch",mutation)["mutation_receipt"]["replayed"]
            assert target.read_bytes() == b"fixture\n"
            rules.write_bytes(b"Keep fixture changes scoped.\nUpdated.\n")
            second = project / "second.txt"
            _, denied = rpc(31,"tools/call",{"name":"apply_patch","arguments":{
                "patch":f"*** Begin Patch\n*** Add File: {second}\n+fixture\n*** End Patch",
                "instructions_digest":context["digest"]}})
            assert denied.get("isError") and not second.exists(), denied
            fresh = call(32,"open_workspace",{"path":str(project)})["instructions"]
            assert fresh["digest"] != context["digest"]
            delete_args = {"path":str(target),"confirm_path":str(second),"instructions_digest":fresh["digest"]}
            if mode == "compact":
                delete_args["operation"] = "delete"
            _, denied = rpc(33,"tools/call",{"name":"path_operation" if mode=="compact" else "delete_path",
                "arguments":delete_args})
            assert denied.get("isError") and target.read_bytes()==b"fixture\n",denied
            _, denied = rpc(34,"tools/call",{"name":"document_operation","arguments":{
                "action":"pdf_create","output_path":str(pdf),"text":"Must not overwrite","confirm":True}})
            assert denied.get("isError") and hashlib.sha256(pdf.read_bytes()).hexdigest()==created["sha256"],denied
            print(f"Authority contract PASS: {mode}, {len(authority)} chars; actual initialization text, digest drift, receipt replay, delete confirmation, no overwrite")
            assert request("DELETE", "/wjk")[0] in (200,204)
            print(f"Release smoke PASS: version, HTTP/SSE, {mode} {count}, Unicode, workflow, syntax/cache/tree/dependencies, durable plan, document, disabled GUI/browser, transfer status")
        finally:
            if child.poll() is None:
                child.terminate()
                try: child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill(); child.wait()

def extension_settings_smoke(args):
    """Verify settings persisted by the UI actually gate live tools."""
    exe = args.exe.resolve()
    with tempfile.TemporaryDirectory(prefix="wjk-extension-settings-") as tmp:
        root = Path(tmp)
        data = root / "data"
        data.mkdir()
        config = data / "webjk.config.json"
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        env = dict(os.environ, WEBJK_ROOT=str(root))
        keys = ("WEBJK_TOOL_MODE", "WEBJK_ENABLE_DESKTOP_CONTROL", "WEBJK_ENABLE_BROWSER_CONTROL", "WEBJK_ENABLE_SYSTEM_CONTROL")
        for key in keys:
            env.pop(key, None)
        owner = "extension-settings-test-token-123456"
        def launch_and_check(configured, legacy, expected, source):
            saved = {"version":1,"server":{"host":"127.0.0.1","port":port},"oauth":{"owner_token":owner},"work_profile":"safe","autostart":False}
            if configured is not None:
                saved["extensions"] = configured
            config.write_text(json.dumps(saved), encoding="utf-8")
            process = subprocess.Popen([str(exe), "--headless", "--data-dir", str(data)], cwd=exe.parent,
                env=dict(env, **legacy), creationflags=subprocess.CREATE_NO_WINDOW)
            headers = {"Accept":"application/json, text/event-stream","Content-Type":"application/json"}
            def request(method, path, payload=None):
                conn = http.client.HTTPConnection("127.0.0.1",port,timeout=5)
                try:
                    conn.request(method,path,body=None if payload is None else json.dumps(payload).encode(),headers=headers)
                    response=conn.getresponse()
                    return response.status, dict((k.lower(),v) for k,v in response.getheaders()), response.read(2*1024*1024)
                finally:
                    conn.close()
            def rpc(i,method,params):
                code, response_headers, raw=request("POST","/wjk",{"jsonrpc":"2.0","id":i,"method":method,"params":params})
                assert code==200, raw
                result=json.loads(next(line[6:] for line in raw.decode().splitlines() if line.startswith("data: ")))
                assert result["id"]==i and "result" in result,result
                return response_headers,result["result"]
            try:
                deadline=time.monotonic()+12
                while time.monotonic()<deadline:
                    assert process.poll() is None,process.returncode
                    try:
                        code,_,raw=request("GET","/healthz")
                        if code==200:
                            health=json.loads(raw)
                            break
                    except OSError:
                        pass
                    time.sleep(.1)
                else:
                    raise RuntimeError("extension settings server did not start")
                mode, desktop, browser, system=expected
                assert health["version"]==args.version and health["extension_settings_supported"],health
                runtime_config=None if configured is None else dict({"system_control":False},**configured)
                assert health["extension_settings_source"]==source and health["configured_extensions"]==runtime_config,health
                assert (health["tool_mode"],health["desktop_control_enabled"],health["browser_control_enabled"],health["system_control_enabled"])==expected,health
                assert health["tool_count"]==(43 if mode=="full" else 24),health
                capabilities=health["extension_capabilities"]
                assert all(capabilities[k] for k in ("task_plan","syntax_cache","inspect_document","resumable_copy","document_operations","project_review")),capabilities
                assert capabilities["desktop_uia_capture"] and capabilities["browser_ax_capture"],capabilities
                assert (capabilities["desktop_control"],capabilities["browser_control"],capabilities["system_control"])==(desktop,browser,system),capabilities
                response_headers,_=rpc(1,"initialize",{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"settings-smoke","version":"1"}})
                headers["Mcp-Session-Id"]=response_headers["mcp-session-id"]
                headers["Mcp-Protocol-Version"]="2025-06-18"
                assert request("POST","/wjk",{"jsonrpc":"2.0","method":"notifications/initialized"})[0]==202
                _,catalog=rpc(2,"tools/list",{})
                assert len(catalog["tools"])==health["tool_count"]
                for rid,name,enabled in [(3,"desktop_control",desktop),(4,"browser_control",browser),(5,"system_control",system)]:
                    _,result=rpc(rid,"tools/call",{"name":name,"arguments":{"action":"status"}})
                    assert not result.get("isError") and result["structuredContent"]["enabled"]==enabled,result
                assert request("DELETE","/wjk")[0] in (200,204)
                persisted=json.loads(config.read_text(encoding="utf-8"))
                assert persisted.get("extensions")==runtime_config and persisted["oauth"]["owner_token"]==owner and persisted["work_profile"]=="safe",persisted
                assert request("POST","/admin/shutdown?idle=1")[0]==200
                process.wait(12)
            finally:
                if process.poll() is None:
                    process.terminate()
                    try: process.wait(5)
                    except subprocess.TimeoutExpired: process.kill();process.wait()
        launch_and_check(None,{},("compact",False,False,False),"legacy_environment")
        launch_and_check(None,dict(zip(keys,("full","1","1","1"))),("full",True,True,True),"legacy_environment")
        launch_and_check({"tool_mode":"full","desktop_control":True,"browser_control":True,"system_control":True},dict(zip(keys,("compact","0","0","0"))),
            ("full",True,True,True),"config")
        launch_and_check({"tool_mode":"compact","desktop_control":False,"browser_control":False},dict(zip(keys,("full","1","1","1"))),
            ("compact",False,False,False),"config")
        print("Extension settings PASS: legacy migration/env, persisted full/enable, explicit disable overrides env, actual MCP tool counts/status, graceful restart and configuration preservation")

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=Path)
    parser.add_argument("version")
    args = parser.parse_args()
    smoke(args, "compact", 24)
    smoke(args, "full", 43)
    extension_settings_smoke(args)
if __name__ == "__main__":
    main()
