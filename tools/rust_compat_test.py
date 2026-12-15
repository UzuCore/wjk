from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import anyio
import httpx2
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


class Server:
    def __init__(self, executable: Path, root: Path, mode: str = "compact", oauth: bool = False, *, desktop_control: bool = False, browser_control: bool = False, system_control: bool = False, desktop_name: str | None = None) -> None:
        self.executable = executable
        self.root = root
        self.mode = mode
        self.oauth = oauth
        self.desktop_control = desktop_control
        self.browser_control = browser_control
        self.system_control = system_control
        self.desktop_name = desktop_name
        self.port = free_port()
        self.data = root / "data"
        self.process: subprocess.Popen[bytes] | None = None
        self.owner = "rust-compat-owner-token-123456789"

    def __enter__(self) -> "Server":
        self.data.mkdir(parents=True)
        (self.data / "state").mkdir()
        (self.data / "state" / "auto-prompts.json").write_text('{"legacy":"keep"}', encoding="utf-8")
        (self.data / "webjk.config.json").write_text(
            json.dumps({"emucap_path": str(self.root / "missing-emucap-mcp.exe")}), encoding="utf-8"
        )
        if self.oauth:
            (self.data / "webjk.config.json").write_text(
                json.dumps(
                    {
                        "version": 1,
                        "server": {"host": "127.0.0.1", "port": self.port},
                        "oauth": {
                            "enabled": True,
                            "public_endpoint": "https://example.com/wjk",
                            "issuer_url": "https://auth.example.com",
                            "owner_token": self.owner,
                        },
                        "autostart": False,
                    }
                ),
                encoding="utf-8",
            )
        return self.start()

    def start(self) -> "Server":
        environment = dict(os.environ)
        environment["WEBJK_ROOT"] = str(self.root)
        environment["WEBJK_TOOL_MODE"] = self.mode
        environment["OPENAI_API_KEY"] = "must-not-reach-tools"
        environment["WEBJK_COMPAT_SAFE"] = "safe-value"
        environment["WEBJK_ENABLE_DESKTOP_CONTROL"] = "1" if self.desktop_control else "0"
        environment["WEBJK_ENABLE_BROWSER_CONTROL"] = "1" if self.browser_control else "0"
        environment["WEBJK_ENABLE_SYSTEM_CONTROL"] = "1" if self.system_control else "0"
        startup = subprocess.STARTUPINFO()
        startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        if self.desktop_name:
            startup.lpDesktop = self.desktop_name
        self.process = subprocess.Popen(
            [str(self.executable), "--headless", "--data-dir", str(self.data), "--port", str(self.port)],
            cwd=self.executable.parent,
            env=environment,
            startupinfo=startup,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError(f"Rust server exited with {self.process.returncode}")
            try:
                response = httpx2.get(f"http://127.0.0.1:{self.port}/healthz", timeout=0.5)
                if response.status_code == 200:
                    return self
            except Exception:
                pass
            time.sleep(0.1)
        raise RuntimeError("Rust server did not start")

    def __exit__(self, *_: object) -> None:
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(5)
            except subprocess.TimeoutExpired:
                self.process.kill()

    @property
    def base(self) -> str:
        return f"http://127.0.0.1:{self.port}"


def parse_sse_json(response: httpx2.Response) -> dict:
    assert response.headers["content-type"].startswith("text/event-stream")
    for line in response.text.splitlines():
        if line.startswith("data: "):
            return json.loads(line[6:])
    raise AssertionError(f"SSE response did not contain a data event: {response.text!r}")


async def exercise_transport_sessions(server: Server) -> None:
    headers = {"Accept": "application/json, text/event-stream"}
    async with httpx2.AsyncClient(timeout=10) as client:
        initialized = await client.post(
            f"{server.base}/wjk",
            headers=headers,
            json={
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "webjk-transport-test", "version": "1"},
                },
            },
        )
        assert initialized.status_code == 200, initialized.text
        session_id = initialized.headers.get("mcp-session-id")
        assert session_id
        payload = parse_sse_json(initialized)
        assert payload["result"]["protocolVersion"] == "2025-06-18"
        assert "listChanged" not in payload["result"]["capabilities"]["tools"]
        assert "content-length" not in initialized.headers

        call_headers = {
            **headers,
            "Mcp-Session-Id": session_id,
            "Mcp-Protocol-Version": "2025-06-18",
        }
        started = time.monotonic()
        async with client.stream(
            "POST",
            f"{server.base}/wjk",
            headers=call_headers,
            json={
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "exec_command",
                    "arguments": {
                        "command": "Start-Sleep -Milliseconds 1200; Write-Output streamed",
                        "timeout_seconds": 5,
                    },
                },
            },
        ) as streamed:
            headers_elapsed = time.monotonic() - started
            assert streamed.status_code == 200
            assert streamed.headers["content-type"].startswith("text/event-stream")
            assert "content-length" not in streamed.headers
            assert headers_elapsed < 0.8, headers_elapsed
            streamed_body = (await streamed.aread()).decode("utf-8")
        total_elapsed = time.monotonic() - started
        assert total_elapsed >= 1.0, total_elapsed
        assert "streamed" in streamed_body

        mismatched = await client.post(
            f"{server.base}/wjk",
            headers={**call_headers, "Mcp-Protocol-Version": "2025-03-26"},
            json={"jsonrpc": "2.0", "id": 91, "method": "ping"},
        )
        assert mismatched.status_code == 400
        malformed_id = await client.post(
            f"{server.base}/wjk", headers=call_headers,
            json={"jsonrpc": "2.0", "id": True, "method": "ping"},
        )
        assert malformed_id.status_code == 400

        missing = await client.post(
            f"{server.base}/wjk",
            headers=headers,
            json={"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
        )
        assert missing.status_code == 400, missing.text

        unknown = await client.post(
            f"{server.base}/wjk",
            headers={**headers, "Mcp-Session-Id": "not-a-real-session"},
            json={"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}},
        )
        assert unknown.status_code == 404, unknown.text

        unsupported = await client.post(
            f"{server.base}/wjk",
            headers={
                **headers,
                "Mcp-Session-Id": session_id,
                "Mcp-Protocol-Version": "1900-01-01",
            },
            json={"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {}},
        )
        assert unsupported.status_code == 400, unsupported.text

        notification = await client.post(
            f"{server.base}/wjk",
            headers={**headers, "Mcp-Session-Id": session_id},
            json={"jsonrpc": "2.0", "method": "notifications/initialized"},
        )
        assert notification.status_code == 202, notification.text

        listed = await client.post(
            f"{server.base}/wjk",
            headers={
                **headers,
                "Mcp-Session-Id": session_id,
                "Mcp-Protocol-Version": "2025-06-18",
            },
            json={"jsonrpc": "2.0", "id": 5, "method": "tools/list", "params": {}},
        )
        assert listed.status_code == 200, listed.text
        listed_tools = parse_sse_json(listed)["result"]["tools"]
        assert listed_tools
        assert all("_meta" not in tool for tool in listed_tools)
        assert all("execution" not in tool for tool in listed_tools)
        assert all(tool.get("title") for tool in listed_tools)
        assert all(tool.get("outputSchema", {}).get("type") == "object" for tool in listed_tools)
        assert all(
            tool["outputSchema"] != {"type": "object", "additionalProperties": True}
            for tool in listed_tools
        )

        succeeded = await client.post(
            f"{server.base}/wjk",
            headers={
                **headers,
                "Mcp-Session-Id": session_id,
                "Mcp-Protocol-Version": "2025-06-18",
            },
            json={
                "jsonrpc": "2.0",
                "id": 55,
                "method": "tools/call",
                "params": {
                    "name": "list_directory",
                    "arguments": {"path": str(server.root)},
                },
            },
        )
        assert succeeded.status_code == 200, succeeded.text
        succeeded_result = parse_sse_json(succeeded)["result"]
        assert "isError" not in succeeded_result
        assert succeeded_result["structuredContent"]["path"] == str(server.root)
        assert succeeded_result["structuredContent"]["entry_format"] == "names"
        assert succeeded_result["content"] == []

        get_headers = {
            "Accept": "text/event-stream",
            "Mcp-Session-Id": session_id,
            "Mcp-Protocol-Version": "2025-06-18",
        }
        async with client.stream("GET", f"{server.base}/wjk", headers=get_headers) as events:
            assert events.status_code == 200
            assert events.headers["content-type"].startswith("text/event-stream")
            assert "content-length" not in events.headers
            conflict = await client.get(f"{server.base}/wjk", headers=get_headers)
            assert conflict.status_code == 409, conflict.text

        async with client.stream("GET", f"{server.base}/wjk", headers=get_headers) as reconnected:
            assert reconnected.status_code == 200

        closed = await client.delete(
            f"{server.base}/wjk",
            headers={"Mcp-Session-Id": session_id, "Mcp-Protocol-Version": "2025-06-18"},
        )
        assert closed.status_code == 200, closed.text

        reused = await client.post(
            f"{server.base}/wjk",
            headers={**headers, "Mcp-Session-Id": session_id},
            json={"jsonrpc": "2.0", "id": 6, "method": "tools/list", "params": {}},
        )
        assert reused.status_code == 404, reused.text


async def exercise_browser_api(server: Server) -> None:
    payload = {
        "instance_id": "compat-extension-instance",
        "extension_version": "0.4.2",
        "conversation_id": "browser-conversation-id",
        "title": "브라우저 연동 테스트",
        "url": "https://chatgpt.com/c/browser-conversation-id",
        "tab_id": 42,
        "tabs": [{
            "tab_id": 42,
            "conversation_id": "browser-conversation-id",
            "title": "브라우저 연동 테스트",
            "url": "https://chatgpt.com/c/browser-conversation-id",
            "active": True,
            "status": "idle",
        }],
    }
    async with httpx2.AsyncClient(timeout=10) as client:
        heartbeat = await client.post(f"{server.base}/browser/heartbeat", json=payload)
        assert heartbeat.status_code == 200, heartbeat.text
        assert heartbeat.json()["browser"]["title"] == payload["title"]
        state = (await client.get(f"{server.base}/browser/state")).json()
        assert state["connected"] is True
        assert state["browser"]["conversation_id"] == payload["conversation_id"]
        health = (await client.get(f"{server.base}/healthz")).json()
        assert health["browser_connected"] is True
        assert health["limits"]["browser_heartbeat_ttl_seconds"] == 15
        assert health["limits"]["mcp_idle_session_ttl_seconds"] == 900
        assert health["mcp_sessions"] == health["active_mcp_sse_connections"]
        assert health["mcp_session_records"] >= health["active_mcp_sse_connections"]
        assert health["mcp_session_records"] == health["session_pressure"]["records"]
        assert health["active_mcp_sse_connections"] == health["session_pressure"]["live_sse"]
        admin = (await client.get(f"{server.base}/admin/state")).json()
        assert admin["browser_state"]["extension_version"] == "0.4.2"
        assert admin["browser_state"]["tabs"][0]["tab_id"] == 42
        assert "command" not in heartbeat.json()
        assert "auto_prompt_jobs" not in admin
        assert "auto_prompts" not in health["durable_state"]
        assert "emucap" not in health
        for method, path in (
            ("GET", "/automation/state"),
            ("POST", "/automation/jobs"),
            ("POST", "/automation/jobs/legacy-job/action"),
            ("POST", "/automation/report"),
        ):
            response = await client.request(method, server.base + path, json={})
            assert response.status_code == 404, (path, response.status_code)
        assert (server.data / "state" / "auto-prompts.json").read_text(encoding="utf-8") == '{"legacy":"keep"}'
        disconnected = await client.post(
            f"{server.base}/browser/disconnect",
            json={"instance_id": payload["instance_id"]},
        )
        assert disconnected.status_code == 200, disconnected.text
        assert disconnected.json()["removed"] is True
        assert (await client.get(f"{server.base}/browser/state")).json()["connected"] is False


async def exercise_compact(server: Server, expected_version: str) -> None:
    project = server.root / "project"
    project.mkdir()
    (project / "AGENTS.md").write_text("Use the Rust compatibility rules.\n", encoding="utf-8")
    source = project / "source.txt"
    source.write_text("alpha\nbeta\n--scatter-compact\n", encoding="utf-8")
    translation_source = project / "translation-source.txt"
    translation_target = project / "translation-target.txt"
    translation_source.write_text("one\ntwo\nthree\n", encoding="utf-8")
    listing = server.root / "listing"
    listing.mkdir()
    for index in range(105):
        (listing / f"item-{index:03}.txt").write_text("", encoding="utf-8")
    git = shutil.which("git")
    if git:
        subprocess.run([git, "init", "--quiet", str(project)], check=True)
        subprocess.run([git, "-C", str(project), "config", "user.email", "compat@example.invalid"], check=True)
        subprocess.run([git, "-C", str(project), "config", "user.name", "webjk compatibility"], check=True)
        subprocess.run([git, "-C", str(project), "add", "."], check=True)
        subprocess.run([git, "-C", str(project), "commit", "--quiet", "-m", "baseline"], check=True)
    async with httpx2.AsyncClient(timeout=15) as http:
        async with streamable_http_client(
            f"{server.base}/wjk", http_client=http, terminate_on_close=False
        ) as (read, write):
            async with ClientSession(read, write) as session:
                initialized = await session.initialize()
                assert initialized.server_info.name == "wejksv"
                assert initialized.server_info.version == expected_version
                tools = (await session.list_tools()).tools
                assert len(tools) == 24
                assert all(tool.meta is None for tool in tools)
                assert all(tool.execution is None for tool in tools)
                assert all(tool.title for tool in tools)
                assert all(tool.output_schema and tool.output_schema.get("type") == "object" for tool in tools)
                tool_names = {tool.name for tool in tools}
                assert "open_workspace" in tool_names
                assert "project_instructions" not in tool_names
                assert "undo_edit" in tool_names
                assert "translation_batch" in tool_names
                assert "translation_review_batch" in tool_names
                assert "workflow_inspect" in tool_names
                assert "workflow_apply" in tool_names
                read_batch = next(tool for tool in tools if tool.name == "read_text_files")
                assert read_batch.input_schema["properties"]["requests"]["maxItems"] == 32
                health = (await http.get(f"{server.base}/healthz")).json()
                assert health["work_profile"] == "balanced"
                assert health["limits"]["batch_max_items"] == 32
                assert health["limits"]["batch_default_chars"] == 48000
                assert health["limits"]["batch_max_chars"] == 64000
                assert health["limits"]["batch_concurrency"] == 4
                assert health["durable_state"]["workspaces"] is True
                assert health["durable_state"]["undo"] is True
                assert health["durable_state"]["diagnostics"] is True
                assert health["session_pressure"]["hard_limit"] == 512
                assert health["path_policy"]["restricted"] is False
                assert health["mutation_receipts"]["max_records"] == 512
                assert health["limits"]["diagnostic_max_records"] == 10000
                assert health["process_isolation"].startswith("job_object")

                opened = await session.call_tool("open_workspace", {"path": str(project)})
                assert not opened.is_error, opened
                assert opened.content == []
                workspace = opened.structured_content
                assert workspace["reused"] is False
                assert workspace["path_prefix"].startswith("@")
                assert "first_page" not in workspace
                combined = await session.call_tool(
                    "open_workspace", {"path": str(listing), "first_page_entries": 25}
                )
                assert not combined.is_error, combined
                page = combined.structured_content["first_page"]
                assert page["entries"] == [f"item-{i:03}.txt" for i in range(25)]
                assert page["returned"] == 25 and page["total"] == 105
                continued = await session.call_tool(
                    "list_directory", {
                        "path": combined.structured_content["path_prefix"], "cursor": page["next_cursor"]
                    }
                )
                assert not continued.is_error, continued
                assert continued.structured_content["entries"][0] == "item-025.txt"
                assert continued.structured_content["returned"] == 80
                bad_limit = await session.call_tool(
                    "open_workspace", {"path": str(listing), "first_page_entries": 51}
                )
                assert bad_limit.is_error
                digest = workspace["instructions"]["digest"]
                assert "Rust compatibility" in workspace["instructions"]["files"][0]["content"]
                reopened = await session.call_tool("open_workspace", {"path": str(project)})
                assert reopened.structured_content["reused"] is True
                aliased_read = await session.call_tool(
                    "read_text_file", {"path": workspace["path_prefix"] + "source.txt"}
                )
                assert not aliased_read.is_error, aliased_read
                assert aliased_read.content == []
                assert "alpha" in aliased_read.structured_content["content"]

                first_page = await session.call_tool("list_directory", {"path": str(listing)})
                assert not first_page.is_error, first_page
                assert first_page.structured_content["entry_format"] == "names"
                assert first_page.structured_content["returned"] == 100
                assert first_page.structured_content["total"] == 105
                assert first_page.structured_content["next_cursor"] == "100"
                assert all(isinstance(item, str) for item in first_page.structured_content["entries"])
                second_page = await session.call_tool(
                    "list_directory", {"path": str(listing), "cursor": "100", "details": True}
                )
                assert not second_page.is_error, second_page
                assert second_page.structured_content["entry_format"] == "full"
                assert second_page.structured_content["returned"] == 5
                assert second_page.structured_content["next_cursor"] is None
                assert all(isinstance(item, dict) for item in second_page.structured_content["entries"])

                # Exercise the optional extensions without changing the legacy
                # cursor/response contract or the original fixture data.
                encoding_fixture = project / "encoding-extension-test.txt"
                encoding_fixture.write_bytes("first\n한글🙂\nlast".encode("utf-16"))
                try:
                    encoded = await session.call_tool("read_text_file", {
                        "path": str(encoding_fixture), "encoding": "auto",
                        "tail_lines": 2, "file_hash": True,
                    })
                    assert not encoded.is_error, encoded
                    info = encoded.structured_content
                    assert info["content"] == "한글🙂\nlast" and info["start_line"] == 2
                    assert info["encoding"] == "utf16le" and len(info["file_sha256"]) == 64
                    protected_read = await session.call_tool("read_text_files", {
                        "requests": [{"path": str(encoding_fixture), "encoding": "auto",
                                      "expected_file_sha256": info["file_sha256"]}]
                    })
                    assert not protected_read.is_error, protected_read
                    assert protected_read.structured_content["succeeded"] == 1
                    encoding_fixture.write_bytes("changed".encode("utf-16"))
                    stale = await session.call_tool("read_text_file", {
                        "path": str(encoding_fixture), "encoding": "auto",
                        "expected_file_sha256": info["file_sha256"],
                    })
                    assert stale.is_error, stale
                finally:
                    encoding_fixture.unlink()
                filtered = await session.call_tool("list_directory", {
                    "path": str(listing), "entry_type": "file", "name_contains": "ITEM-",
                    "descending": True, "max_entries": 1, "listing_hash": True,
                })
                assert not filtered.is_error, filtered
                assert filtered.structured_content["entries"] == ["item-104.txt"]
                listing_guard = filtered.structured_content["listing_sha256"]
                mixed_extensions = await session.call_tool("read_text_files", {
                    "requests": [
                        {"kind": "read", "path": str(source), "encoding": "utf8", "file_hash": True},
                        {"kind": "search", "path": str(source), "query": "ALPHA",
                         "case": "insensitive", "whole_word": True, "column": True},
                        {"kind": "list", "path": str(listing), "entry_type": "file",
                         "name_contains": "ITEM-", "descending": True, "max_entries": 1,
                         "cursor": "1", "expected_listing_sha256": listing_guard},
                    ]
                })
                assert not mixed_extensions.is_error, mixed_extensions
                ext_results = mixed_extensions.structured_content
                assert ext_results["succeeded"] == 3, ext_results
                assert ext_results["results"][1]["result"]["count"] >= 1
                assert ext_results["results"][2]["result"]["entries"] == ["item-103.txt"]
                preview_target = project / "dry-run-extension-test.txt"
                preview_patch = "\n".join([
                    "*** Begin Patch", f"*** Add File: {preview_target}",
                    "+preview only", "*** End Patch",
                ])
                preview = await session.call_tool("apply_patch", {
                    "patch": preview_patch, "dry_run": True, "instructions_digest": digest,
                })
                assert not preview.is_error, preview
                assert preview.structured_content["status"] == "preview"
                assert preview.structured_content["preview_images"][0]["after_bytes"] == 13
                assert not preview_target.exists()
                print("Extended file options PASS: encoding, tail/hash, filtered listing, search, dry-run")

                snap = await session.call_tool("list_directory", {
                    "path": str(listing), "snapshot": True, "max_entries": 2,
                })
                assert not snap.is_error, snap
                snapshot = snap.structured_content
                extra = listing / "item-000-extra.txt"
                extra.write_text("temporary", encoding="utf-8")
                try:
                    next_page = await session.call_tool("list_directory", {
                        "snapshot_id": snapshot["snapshot_id"], "cursor": snapshot["next_cursor"],
                        "max_entries": 2,
                    })
                    assert not next_page.is_error, next_page
                    assert next_page.structured_content["entries"] == ["item-002.txt", "item-003.txt"]
                    assert next_page.structured_content["total"] == 105
                    assert next_page.structured_content["listing_sha256"] == snapshot["listing_sha256"]
                finally:
                    extra.unlink()
                structured = await session.call_tool("search_files", {
                    "path": str(source), "query": "alpha", "structured": True,
                })
                assert not structured.is_error, structured
                match = structured.structured_content["structured_matches"][0]
                assert match["line_number"] == 1 and match["spans"][0]["column_byte"] == 1, match
                strict_target = project / "duplicate-patch-test.txt"
                strict_target.write_bytes(b"same\nsame\n")
                try:
                    duplicate_patch = "\n".join([
                        "*** Begin Patch", f"*** Update File: {strict_target}", "@@",
                        "-same", "+changed", "*** End Patch",
                    ])
                    rejected = await session.call_tool("apply_patch", {
                        "patch": duplicate_patch, "strict_context": True, "instructions_digest": digest,
                    })
                    assert rejected.is_error, rejected
                    assert strict_target.read_bytes() == b"same\nsame\n"
                finally:
                    strict_target.unlink()
                print("Snapshot, structured rg and strict patch PASS", flush=True)

                search_fixture = project / "session-search-test.txt"
                search_fixture.write_bytes(("needle 한글\n" * 850).encode("utf-8"))
                try:
                    started = await session.call_tool("search_files", {
                        "action": "start", "query": "needle", "path": str(search_fixture),
                        "session_max_results": 700,
                    })
                    assert not started.is_error, started
                    page = started.structured_content
                    search_id = page["search_id"]
                    lines = [m["line_number"] for m in page["structured_matches"]]
                    deadline = anyio.current_time() + 15
                    while page["running"] or page["has_more"]:
                        assert anyio.current_time() < deadline, page
                        result = await session.call_tool("search_files", {
                            "action": "status", "search_id": search_id, "cursor": page["next_cursor"],
                            "max_results": 73, "max_chars": 50000, "wait_seconds": 3,
                        })
                        assert not result.is_error, result
                        page = result.structured_content
                        lines.extend(m["line_number"] for m in page["structured_matches"])
                    assert page["status"] == "completed" and page["search_truncated"] is True, page
                    assert lines == list(range(1, 701)), lines
                    search_fixture.write_bytes(b"changed")
                    captured = await session.call_tool("search_files", {
                        "action": "status", "search_id": search_id, "cursor": 0, "max_results": 1,
                    })
                    assert not captured.is_error, captured
                    assert captured.structured_content["structured_matches"][0]["line_text"] == "needle 한글"
                    listed = await session.call_tool("search_files", {"action": "list"})
                    assert not listed.is_error, listed
                    assert any(row["search_id"] == search_id for row in listed.structured_content["search_sessions"])
                    second = await session.call_tool("search_files", {
                        "action": "start", "query": "changed", "path": str(search_fixture),
                    })
                    assert not second.is_error, second
                    second_id = second.structured_content["search_id"]
                    cancelled = await session.call_tool("search_files", {
                        "action": "cancel", "search_id": second_id, "wait_seconds": 1,
                    })
                    assert not cancelled.is_error, cancelled
                    deadline = anyio.current_time() + 10
                    page = cancelled.structured_content
                    while page["running"]:
                        assert anyio.current_time() < deadline
                        status = await session.call_tool("search_files", {
                            "action": "status", "search_id": second_id, "cursor": page["next_cursor"], "wait_seconds": 2,
                        })
                        assert not status.is_error, status
                        page = status.structured_content
                    assert page["status"] in {"cancelled", "completed"}, page
                    for identifier in [search_id, second_id]:
                        closed = await session.call_tool("search_files", {"action":"close","search_id":identifier})
                        assert not closed.is_error and closed.structured_content["closed"] is True, closed
                        rejected = await session.call_tool("search_files", {"action":"status","search_id":identifier})
                        assert rejected.is_error, rejected
                finally:
                    search_fixture.unlink()
                mixed_target = project / "mixed-newline-test.txt"
                original = b"\xef\xbb\xbfalpha\r\nbeta\nkeep\rlast"
                mixed_target.write_bytes(original)
                try:
                    mixed_patch = "\n".join([
                        "*** Begin Patch", f"*** Update File: {mixed_target}", "@@",
                        "-alpha", "+ALPHA", " beta", "@@", "-last", "+LAST", "*** End Patch",
                    ])
                    applied = await session.call_tool("apply_patch", {
                        "patch": mixed_patch, "strict_context": True, "instructions_digest": digest,
                    })
                    assert not applied.is_error, applied
                    assert mixed_target.read_bytes() == b"\xef\xbb\xbfALPHA\r\nbeta\nkeep\rLAST"
                    undone = await session.call_tool("undo_edit", {
                        "edit_id": applied.structured_content["undo_id"], "instructions_digest": digest,
                    })
                    assert not undone.is_error, undone
                    assert mixed_target.read_bytes() == original
                finally:
                    mixed_target.unlink()
                print("Live search session pagination/cancellation and BOM/mixed newline patch undo PASS", flush=True)

                for cursor in ("invalid", "-1", "999"):
                    rejected = await session.call_tool(
                        "list_directory", {"path": str(listing), "cursor": cursor}
                    )
                    assert rejected.is_error, rejected
                missing_workflow = await session.call_tool(
                    "workflow_apply",
                    {
                        "workflow_id": "missing-workflow",
                        "request_id": "missing-request",
                        "patch": "*** Begin Patch\n*** End Patch",
                    },
                )
                assert missing_workflow.is_error, missing_workflow
                malformed_patch = await session.call_tool(
                    "apply_patch",
                    {
                        "patch": f"*** Begin Patch\n*** Update File: {source}\n@@\nunprefixed line\n*** End Patch",
                        "instructions_digest": digest,
                    },
                )
                assert malformed_patch.is_error, malformed_patch
                assert source.read_text(encoding="utf-8").startswith("alpha\n")
                diagnostic_state = (await http.get(f"{server.base}/admin/state")).json()
                assert diagnostic_state["diagnostic_errors"] == 0, diagnostic_state
                assert diagnostic_state["diagnostic_warnings"] >= 5, diagnostic_state

                blocked = await session.call_tool(
                    "apply_patch",
                    {
                        "patch": "\n".join(
                            [
                                "*** Begin Patch",
                                f"*** Add File: {project / 'blocked.txt'}",
                                "+blocked",
                                "*** End Patch",
                            ]
                        )
                    },
                )
                assert blocked.is_error
                assert blocked.content
                assert any(getattr(item, "text", "") for item in blocked.content)

                patched = await session.call_tool(
                    "apply_patch",
                    {
                        "patch": "\n".join(
                            [
                                "*** Begin Patch",
                                f"*** Update File: {source}",
                                "@@",
                                "-alpha",
                                "+ALPHA",
                                " beta",
                                " --scatter-compact",
                                f"*** Add File: {project / 'added.txt'}",
                                "+added",
                                "*** End Patch",
                            ]
                        ),
                        "instructions_digest": digest,
                    },
                )
                assert not patched.is_error, patched
                assert source.read_text(encoding="utf-8").startswith("ALPHA")
                assert (project / "added.txt").read_text(encoding="utf-8") == "added\n"

                undo_probe = project / "undo-probe.txt"
                undo_patch = await session.call_tool(
                    "apply_patch",
                    {
                        "patch": "\n".join(
                            [
                                "*** Begin Patch",
                                f"*** Add File: {undo_probe}",
                                "+temporary",
                                "*** End Patch",
                            ]
                        ),
                        "instructions_digest": digest,
                    },
                )
                undo_id = undo_patch.structured_content["undo_id"]
                assert undo_probe.is_file()
                undone = await session.call_tool("undo_edit", {"edit_id": undo_id})
                assert not undone.is_error, undone
                assert not undo_probe.exists()

                read_result = await session.call_tool(
                    "read_text_files", {"requests": [{"path": str(source)}, {"path": str(project / "missing.txt")}]}
                )
                assert not read_result.is_error
                assert read_result.structured_content["succeeded"] == 1
                assert read_result.structured_content["errors"] == 1
                assert read_result.structured_content["parallelism"] == 4

                mixed_requests = [
                    {"kind":"read","path":str(source)},
                    {"kind":"search","path":str(project),"query":"ALPHA"},
                    {"kind":"list","path":str(project),"max_entries":20},
                    {"kind":"instructions","path":str(source)},
                ]
                if git:
                    mixed_requests.append({"kind":"changes","path":str(project),"max_chars":2000})
                mixed = await session.call_tool("read_text_files", {
                    "requests":mixed_requests,"max_total_chars":32000
                })
                assert not mixed.is_error, mixed
                values = mixed.structured_content
                assert values["succeeded"] == len(mixed_requests), values
                assert [r["request_index"] for r in values["results"]] == list(range(len(mixed_requests)))
                assert "ALPHA" in json.dumps(values["results"][0]["result"])
                assert values["results"][1]["result"]["count"] >= 1
                assert "source.txt" in values["results"][2]["result"]["entries"]
                assert values["results"][3]["result"]["digest"] == digest
                assert values["returned_chars"] <= 32000
                small = await session.call_tool("read_text_files", {
                    "requests":mixed_requests,"max_total_chars":1000
                })
                assert not small.is_error, small
                assert small.structured_content["returned_chars"] <= 1000
                assert small.structured_content["completed"] >= 1
                assert small.structured_content["truncated"] is True
                bad = await session.call_tool("read_text_files", {"requests":[
                    {"kind":"list","path":"@deadbeef00/nope"},
                    {"kind":"read","path":str(source)},
                    {"kind":"search","path":str(project),"query":"bad\u0000query"},
                    {"kind":"read","path":"D:relative.txt"},
                ],"max_total_chars":16000})
                assert not bad.is_error, bad
                assert bad.structured_content["succeeded"] == 1, bad
                assert bad.structured_content["errors"] == 3
                print(f"Mixed inspection PASS: {len(mixed_requests)} operations in one call; partial errors, ordering and budget",flush=True)

                translation = await session.call_tool(
                    "translation_batch",
                    {
                        "action": "start",
                        "source_path": str(translation_source),
                        "target_path": str(translation_target),
                        "batch_lines": 2,
                        "instructions_digest": digest,
                    },
                )
                assert not translation.is_error, translation
                first_translation_id = translation.structured_content["pending"]["batch_id"]
                assert translation.structured_content["pending"]["columns"] == ["line", "source", "target"]
                translation = await session.call_tool(
                    "translation_batch",
                    {
                        "action": "commit_next",
                        "source_path": str(translation_source),
                        "target_path": str(translation_target),
                        "batch_lines": 2,
                        "batch_id": first_translation_id,
                        "translations": [
                            {"line": 1, "text": "하나"},
                            {"line": 2, "text": "둘"},
                        ],
                        "instructions_digest": digest,
                    },
                )
                assert not translation.is_error, translation
                assert translation.structured_content["completed_through"] == 2
                pending_translation_id = translation.structured_content["pending"]["batch_id"]
                resumed_translation = await session.call_tool(
                    "translation_batch",
                    {
                        "action": "start",
                        "source_path": str(translation_source),
                        "target_path": str(translation_target),
                        "instructions_digest": digest,
                    },
                )
                assert resumed_translation.structured_content["pending"]["batch_id"] == pending_translation_id
                translation = await session.call_tool(
                    "translation_batch",
                    {
                        "action": "commit_next",
                        "source_path": str(translation_source),
                        "target_path": str(translation_target),
                        "batch_id": pending_translation_id,
                        "translations": [{"line": 3, "text": "셋"}],
                        "instructions_digest": digest,
                    },
                )
                assert not translation.is_error, translation
                assert translation.structured_content["done"] is True
                assert translation_target.read_text(encoding="utf-8") == "하나\n둘\n셋\n"

                # Simulate a process interruption after the target changed but
                # before its ledger was committed. Status must never restore
                # files, and an unrelated external edit must block recovery.
                ledger_path = Path(translation.structured_content["ledger_path"])
                old_target = translation_target.read_bytes()
                old_ledger = ledger_path.read_bytes()
                new_target = b"partial transaction\n"
                new_ledger = b"new ledger fixture\n"
                txn_id = "0123456789abcdef0123456789abcdef"
                target_backup = Path(f"{ledger_path}.target.{txn_id}.bak")
                ledger_backup = Path(f"{ledger_path}.ledger.{txn_id}.bak")
                journal = Path(f"{ledger_path}.txn")
                target_backup.write_bytes(old_target)
                ledger_backup.write_bytes(old_ledger)
                journal.write_text(json.dumps({
                    "schema_version": 2, "target_path": str(translation_target),
                    "ledger_path": str(ledger_path), "target_existed": True, "ledger_existed": True,
                    "target_backup": str(target_backup), "ledger_backup": str(ledger_backup),
                    "old_target_sha256": hashlib.sha256(old_target).hexdigest(),
                    "old_ledger_sha256": hashlib.sha256(old_ledger).hexdigest(),
                    "new_target_sha256": hashlib.sha256(new_target).hexdigest(),
                    "new_ledger_sha256": hashlib.sha256(new_ledger).hexdigest(),
                }), encoding="utf-8")
                translation_target.write_bytes(new_target)
                ledger_path.write_bytes(b"external ledger change")
                recovery_args = {"source_path": str(translation_source), "target_path": str(translation_target),
                                 "ledger_path": str(ledger_path), "instructions_digest": digest}
                status = await session.call_tool("translation_batch", {**recovery_args, "action": "status"})
                assert status.is_error and translation_target.read_bytes() == new_target
                conflict = await session.call_tool("translation_batch", {**recovery_args, "action": "start"})
                assert conflict.is_error and journal.exists() and target_backup.exists() and ledger_backup.exists()
                assert translation_target.read_bytes() == new_target
                assert ledger_path.read_bytes() == b"external ledger change"
                ledger_path.write_bytes(old_ledger)
                recovered = await session.call_tool("translation_batch", {**recovery_args, "action": "start"})
                assert not recovered.is_error, recovered
                assert recovered.structured_content["recovered_transaction"] is True
                assert translation_target.read_bytes() == old_target
                assert ledger_path.read_bytes() == old_ledger
                assert not journal.exists() and not target_backup.exists() and not ledger_backup.exists()
                print("Translation journal PASS: read-only status, external conflict preservation, checked recovery")

                review = await session.call_tool(
                    "translation_review_batch",
                    {
                        "action": "start",
                        "source_path": str(translation_source),
                        "target_path": str(translation_target),
                        "batch_lines": 2,
                        "instructions_digest": digest,
                    },
                )
                assert not review.is_error, review
                review = await session.call_tool(
                    "translation_review_batch",
                    {
                        "action": "commit_next",
                        "source_path": str(translation_source),
                        "target_path": str(translation_target),
                        "batch_lines": 2,
                        "batch_id": review.structured_content["pending"]["batch_id"],
                        "verdict": "pass",
                        "instructions_digest": digest,
                    },
                )
                assert not review.is_error, review
                review = await session.call_tool(
                    "translation_review_batch",
                    {
                        "action": "commit_next",
                        "source_path": str(translation_source),
                        "target_path": str(translation_target),
                        "batch_id": review.structured_content["pending"]["batch_id"],
                        "verdict": "corrected",
                        "corrections": [{"line": 3, "text": "셋!"}],
                        "note": "punctuation correction",
                        "instructions_digest": digest,
                    },
                )
                assert not review.is_error, review
                assert review.structured_content["done"] is True
                assert translation_target.read_text(encoding="utf-8") == "하나\n둘\n셋!\n"

                searched = await session.call_tool(
                    "search_files", {"query": "--scatter-compact", "path": str(project)}
                )
                assert not searched.is_error, searched
                assert searched.structured_content["engine"] == "rg"
                assert searched.structured_content["count"] >= 1

                command = await session.call_tool(
                    "exec_command",
                    {
                        "command": "Write-Output rust-command-ok",
                        "cwd": str(project),
                        "instructions_digest": digest,
                    },
                )
                assert not command.is_error, command
                assert "rust-command-ok" in command.structured_content["stdout"]
                assert command.structured_content["return_code"] == 0
                assert command.structured_content["timed_out"] is False
                assert command.structured_content["process_isolation"] == "job_object"

                environment = await session.call_tool(
                    "exec_command",
                    {
                        "command": "Write-Output ([string]::IsNullOrEmpty($env:OPENAI_API_KEY)); Write-Output $env:WEBJK_COMPAT_SAFE",
                        "cwd": str(project),
                        "instructions_digest": digest,
                    },
                )
                assert not environment.is_error, environment
                assert "True" in environment.structured_content["stdout"]
                assert "safe-value" in environment.structured_content["stdout"]

                large_output = await session.call_tool(
                    "exec_command",
                    {
                        "command": "$OutputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); 1..3000 | ForEach-Object { '웹쫀쿠' }",
                        "cwd": str(project),
                        "max_output_chars": 1000,
                        "instructions_digest": digest,
                    },
                )
                assert not large_output.is_error, large_output
                large_body = large_output.structured_content
                assert large_body["output_truncated"] is True
                assert large_body["returned_output_chars"] <= 1000
                assert "webjk: output truncated" in large_body["stdout"]
                assert "�" not in large_body["stdout"]
                assert Path(large_body["stdout_artifact_path"]).is_file()
                assert len(Path(large_body["stdout_artifact_path"]).read_text(encoding="utf-8")) > 1000

                repeated = await session.call_tool(
                    "exec_command",
                    {
                        "command": "1..10 | ForEach-Object { Write-Output repeated-line }",
                        "cwd": str(project),
                        "instructions_digest": digest,
                    },
                )
                assert repeated.structured_content["output_compressed"] is True
                assert "webjk:" in repeated.structured_content["stdout"]

                timed_out = await session.call_tool(
                    "exec_command",
                    {
                        "command": "Start-Sleep -Seconds 2",
                        "cwd": str(project),
                        "timeout_seconds": 1,
                        "instructions_digest": digest,
                    },
                )
                assert not timed_out.is_error, timed_out
                assert timed_out.structured_content["timed_out"] is True

                background = await session.call_tool(
                    "exec_command",
                    {
                        "command": "Write-Output rust-background-first; Start-Sleep -Milliseconds 600; Write-Output rust-background-second; Start-Sleep -Seconds 1",
                        "cwd": str(project),
                        "background": True,
                        "instructions_digest": digest,
                    },
                )
                process_id = background.structured_content["process_id"]
                deadline = anyio.current_time() + 3
                while True:
                    status = await session.call_tool(
                        "process_control", {"action": "status", "process_id": process_id}
                    )
                    if "rust-background-first" in status.structured_content["output"]:
                        break
                    assert anyio.current_time() < deadline, status
                    await anyio.sleep(0.1)
                assert "rust-background-first" in status.structured_content["output"]
                output_cursor = status.structured_content["next_output_cursor"]
                deadline = anyio.current_time() + 3
                while True:
                    next_status = await session.call_tool(
                        "process_control",
                        {
                            "action": "status",
                            "process_id": process_id,
                            "output_cursor": output_cursor,
                        },
                    )
                    if "rust-background-second" in next_status.structured_content["output"]:
                        break
                    assert anyio.current_time() < deadline, next_status
                    await anyio.sleep(0.1)
                assert "rust-background-first" not in next_status.structured_content["output"]
                assert "rust-background-second" in next_status.structured_content["output"]
                await session.call_tool("process_control", {"action": "stop", "process_id": process_id})

                promoted = await session.call_tool("exec_command",{
                    "command":"Write-Output start; Start-Sleep -Seconds 2; Write-Output finish",
                    "cwd":str(project),"background_after_seconds":1,"instructions_digest":digest,
                })
                assert not promoted.is_error, promoted
                job = promoted.structured_content
                assert job["background_continues"] is True, job
                follow = await session.call_tool("process_control",{
                    "action":"status","process_id":job["process_id"],
                    "output_cursor":job["next_output_cursor"],"wait_seconds":5,
                })
                assert not follow.is_error, follow
                result = follow.structured_content
                assert result["process_id"] == job["process_id"] and result["pid"] == job["pid"]
                observed = job["output"] + result["output"]
                deadline = anyio.current_time() + 8
                while result["status"] == "running":
                    assert anyio.current_time() < deadline, result
                    done = await session.call_tool("process_control",{
                        "action":"status","process_id":job["process_id"],
                        "output_cursor":result["next_output_cursor"],"wait_seconds":5,
                    })
                    assert not done.is_error, done
                    result = done.structured_content
                    observed += result["output"]
                assert result["status"] == "completed" and "finish" in observed,result
                assert (await session.call_tool("exec_command",{
                    "command":"echo bad\u0000argument","cwd":str(project),"instructions_digest":digest,
                })).is_error
                print("Background promotion PASS: same PID, cursor output, bounded wait and invalid argument",flush=True)

                input_job = await session.call_tool("exec_command", {
                    "command": "[Console]::InputEncoding=[Text.Encoding]::UTF8; [Console]::OutputEncoding=[Text.Encoding]::UTF8; [Console]::Write([Console]::In.ReadToEnd())",
                    "cwd": str(project), "instructions_digest": digest,
                    "background": True, "enable_stdin": True,
                })
                assert not input_job.is_error, input_job
                input_id = input_job.structured_content["process_id"]
                assert input_job.structured_content["stdin_open"] is True
                sent = await session.call_tool("process_control", {
                    "action": "input", "process_id": input_id,
                    "input": "compact 한글🙂", "close_stdin": True,
                })
                assert not sent.is_error, sent
                assert sent.structured_content["stdin_write_complete"] is True
                assert sent.structured_content["stdin_bytes_written"] == len("compact 한글🙂".encode("utf-8"))
                deadline = anyio.current_time() + 10
                while True:
                    batch_status = await session.call_tool("process_control", {
                        "action": "status_batch", "requests": [
                            {"process_id": input_id}, {"process_id": "unknown-job"},
                        ],
                    })
                    assert not batch_status.is_error, batch_status
                    rows = batch_status.structured_content["results"]
                    assert "error" in rows[1], rows
                    if rows[0]["status"] != "running":
                        assert rows[0]["status"] == "completed" and "compact 한글🙂" in rows[0]["output"], rows
                        break
                    assert anyio.current_time() < deadline
                    await anyio.sleep(0.1)
                print("Managed stdin and batch process status PASS", flush=True)
                await exercise_transfer_and_argv(session, project, "compact", digest)

                non_git = server.root / "not-a-git-repository"
                non_git.mkdir()
                rejected_changes = await session.call_tool(
                    "show_changes", {"path": str(non_git), "max_output_chars": 1000}
                )
                assert rejected_changes.is_error

                if git:
                    (project / "large-diff.txt").write_text("before\n", encoding="utf-8")
                    subprocess.run([git, "-C", str(project), "add", "large-diff.txt"], check=True)
                    subprocess.run([git, "-C", str(project), "commit", "--quiet", "-m", "diff baseline"], check=True)
                    (project / "large-diff.txt").write_text("웹쫀쿠\n" * 10000, encoding="utf-8")
                    changes = await session.call_tool(
                        "show_changes", {"path": str(project), "max_output_chars": 1000}
                    )
                    assert not changes.is_error, changes
                    assert changes.structured_content["truncated"] is True
                    returned = sum(
                        len(changes.structured_content[field])
                        for field in ("status", "stat", "unstaged_diff", "staged_diff")
                    )
                    assert returned <= 1000

    state = (await httpx2.AsyncClient(timeout=10).get(f"{server.base}/admin/state")).json()
    assert state["diagnostic_warnings"] >= 2
    assert state["diagnostic_errors"] == 0
    report = (await httpx2.AsyncClient(timeout=10).get(f"{server.base}/admin/diagnostics")).json()
    assert report["ok"], report


async def exercise_transfer_and_argv(session: ClientSession, root: Path, mode: str, digest: str | None = None) -> None:
    fixture = root / "phase04-transfer"
    fixture.mkdir()
    source = fixture / "source"
    source.mkdir()
    payload = source / "large.bin"
    with payload.open("wb") as stream:
        for _ in range(128):
            stream.write(b"phase04!" * 131072)
    ads = Path(str(payload) + ":webjk-fixture")
    ads.write_bytes(b"alternate stream")
    stamp = 1577836800
    os.utime(source, (stamp, stamp))
    destination = fixture / "destination"
    transfer_tool = "path_operation" if mode == "compact" else "copy_path"
    args = {"transfer_action": "start", "destination": str(destination),
            "request_id": "phase04-copy-test", "overwrite": False}
    args.update({"operation": "copy", "path": str(source)} if mode == "compact" else {"source": str(source)})
    if digest:
        args["instructions_digest"] = digest
    started = await session.call_tool(transfer_tool, args)
    assert not started.is_error, started
    row = started.structured_content
    transfer_id = row["transfer_id"]
    deadline = anyio.current_time() + 40
    previous = 0
    while not row["finished"]:
        assert anyio.current_time() < deadline, row
        assert row["copied_bytes"] >= previous, row
        previous = row["copied_bytes"]
        await anyio.sleep(0.025)
        status = await session.call_tool(transfer_tool, {"transfer_action": "status", "transfer_id": transfer_id})
        assert not status.is_error, status
        row = status.structured_content
    assert row["status"] == "completed" and row["result"]["copied"] is True, row
    assert row["total_files"] == row["copied_files"] == 1, row
    assert row["total_bytes"] == row["copied_bytes"] == payload.stat().st_size, row
    copied = destination / "large.bin"
    with payload.open("rb") as stream:
        before = hashlib.file_digest(stream, "sha256").hexdigest()
    with copied.open("rb") as stream:
        assert hashlib.file_digest(stream, "sha256").hexdigest() == before
    assert Path(str(copied) + ":webjk-fixture").read_bytes() == b"alternate stream"
    assert abs(destination.stat().st_mtime - stamp) < 2, destination.stat()
    replay = await session.call_tool(transfer_tool, args)
    assert not replay.is_error and replay.structured_content["transfer_id"] == transfer_id, replay
    # Verify owner, group, protected DACL and data through the actual MCP API.
    secure_source = fixture / "security-source"
    secure_source.mkdir()
    secure_file = secure_source / "data.txt"
    secure_file.write_bytes(b"protected payload")
    for path in (secure_source, secure_file):
        subprocess.run(["icacls.exe", str(path), "/inheritance:d"], check=True, capture_output=True)
    secure_destination = fixture / "security-destination"
    secure_args = {"destination": str(secure_destination), "security_mode": "access"}
    secure_args.update({"operation":"copy", "path":str(secure_source)} if mode == "compact" else {"source":str(secure_source)})
    if digest:
        secure_args["instructions_digest"] = digest
    secure = await session.call_tool(transfer_tool, secure_args)
    assert not secure.is_error, secure
    assert secure.structured_content["security_verified"] is True, secure
    assert (secure_destination / "data.txt").read_bytes() == b"protected payload"
    def descriptor(path: Path) -> str:
        env = dict(os.environ, WEBJK_FIXTURE_ACL=str(path))
        output = subprocess.check_output(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "(Get-Acl -LiteralPath $env:WEBJK_FIXTURE_ACL).Sddl"], env=env, text=True).strip()
        # Windows may clear the AI provenance bit when setting a protected ACL.
        return output.replace("D:PAI", "D:P")
    assert descriptor(secure_source) == descriptor(secure_destination)
    assert descriptor(secure_file) == descriptor(secure_destination / "data.txt")
    invalid_args = dict(secure_args, destination=str(fixture / "invalid-security"), security_mode="unknown")
    invalid = await session.call_tool(transfer_tool, invalid_args)
    assert invalid.is_error and not (fixture / "invalid-security").exists(), invalid
    managed_secure_args = dict(secure_args, destination=str(fixture / "managed-security"),
                               transfer_action="start", request_id="phase05-security-test")
    managed_secure = await session.call_tool(transfer_tool, managed_secure_args)
    assert not managed_secure.is_error, managed_secure
    row = managed_secure.structured_content
    deadline = anyio.current_time() + 20
    while not row["finished"]:
        assert anyio.current_time() < deadline, row
        await anyio.sleep(0.025)
        managed_secure = await session.call_tool(transfer_tool, {"transfer_action":"status", "transfer_id":row["transfer_id"]})
        assert not managed_secure.is_error, managed_secure
        row = managed_secure.structured_content
    assert row["status"] == "completed" and row["result"]["security_verified"] is True, row
    assert descriptor(secure_file) == descriptor(fixture / "managed-security" / "data.txt")
    conflict = await session.call_tool(transfer_tool, dict(managed_secure_args, security_mode="inherit"))
    assert conflict.is_error, conflict
    if mode == "compact":
        cancel_source = fixture / "cancel-source"
        cancel_source.mkdir()
        for index in range(1600):
            (cancel_source / f"{index:04}.bin").write_bytes(b"x" * 32768)
        cancel_destination = fixture / "cancel-destination"
        cancel_destination.write_bytes(b"previous destination")
        cancel_args = {"operation":"copy", "path":str(cancel_source), "destination":str(cancel_destination),
                       "overwrite":True, "transfer_action":"start", "request_id":"phase04-cancel-test"}
        if digest:
            cancel_args["instructions_digest"] = digest
        queued = await session.call_tool(transfer_tool, cancel_args)
        assert not queued.is_error, queued
        cancel_id = queued.structured_content["transfer_id"]
        cancel = await session.call_tool(transfer_tool, {"transfer_action":"cancel","transfer_id":cancel_id})
        assert not cancel.is_error and cancel.structured_content["cancel_accepted"], cancel
        deadline = anyio.current_time() + 20
        row = cancel.structured_content
        while not row["finished"]:
            assert anyio.current_time() < deadline, row
            await anyio.sleep(0.025)
            status = await session.call_tool(transfer_tool, {"transfer_action":"status","transfer_id":cancel_id})
            assert not status.is_error, status
            row = status.structured_content
        assert row["status"] == "cancelled" and row["result"]["published"] is False, row
        assert cancel_destination.read_bytes() == b"previous destination"
        assert len(list(cancel_source.iterdir())) == 1600
        assert not list(fixture.glob(".webjk-copy-*")), list(fixture.iterdir())
    command_tool = "exec_command" if mode == "compact" else "run_command"
    values = ["", "a b", 'quoted "value"', "한글🙂", "C:\\path with space\\", "& | > $HOME %PATH%"]
    launch = {"program":sys.executable, "arguments":["-c","import json,sys; print(json.dumps(sys.argv[1:]))",*values], "cwd":str(root)}
    if digest:
        launch["instructions_digest"] = digest
    direct = await session.call_tool(command_tool, launch)
    assert not direct.is_error, direct
    result = direct.structured_content
    assert result["execution_mode"] == "direct" and result["return_code"] == 0, result
    assert json.loads(result["stdout"].strip()) == values, result
    timeout_args = {"program":sys.executable,"arguments":["-c","import time; time.sleep(30)"],
                    "cwd":str(root),"max_runtime_seconds":1}
    if digest:
        timeout_args["instructions_digest"] = digest
    if mode == "compact":
        timeout_args["background"] = True
    timeout = await session.call_tool("exec_command" if mode == "compact" else "start_process", timeout_args)
    assert not timeout.is_error, timeout
    job = timeout.structured_content
    deadline = anyio.current_time() + 10
    while job["status"] == "running":
        assert anyio.current_time() < deadline, job
        await anyio.sleep(0.15)
        status = await session.call_tool("process_control" if mode == "compact" else "process_status",
                                         {"action":"status","process_id":job["process_id"]})
        assert not status.is_error, status
        job = status.structured_content
    assert job["status"] == "timed_out" and job["timed_out"] is True, job
    await exercise_terminal(session, root, mode, digest)
    await exercise_project_analysis(session, root, mode)
    print(f"Phase04 {mode}: 128MiB transfer, SHA256/ADS/directory time, replay, direct argv, runtime deadline PASS", flush=True)


async def exercise_reviewed_workflow(session: ClientSession, root: Path, mode: str) -> None:
    fixture = root / "reviewed-workflow"
    project = fixture / "nested" / "rust"
    (project / "src").mkdir(parents=True, exist_ok=True)
    manifest = project / "Cargo.toml"
    manifest_text = '[package]\nname="review_fixture"\nversion="0.1.0"\nedition="2024"\n'
    manifest.write_text(manifest_text, encoding="utf-8")
    source = project / "src" / "lib.rs"
    source.write_text("pub fn value() -> u32 { 1 }\n#[test]\nfn contract() { std::thread::sleep(std::time::Duration::from_millis(800)); if value()==4 { std::fs::write(\"src/lib.rs\", \"// verifier changed target\\n\").unwrap(); return; } assert_eq!(value(), 2); }\n",encoding="utf-8")
    subprocess.run(["cargo","generate-lockfile","--offline","--manifest-path",str(manifest)],check=True,capture_output=True)
    async def call(name,args,*,error=False):
        result=await session.call_tool(name,args)
        assert bool(result.is_error)==error,(name,result)
        return result if error else result.structured_content
    async def inspect():
        return await call("workflow_inspect",{"path":str(fixture),
            "changed_paths":["nested/rust/src/lib.rs"],"verification_mode":"reviewed",
            "verification_kinds":["check","test"],"verification_timeout_seconds":60})
    def patch(before,after):
        return f"*** Begin Patch\n*** Update File: {source}\n@@\n-pub fn value() -> u32 {{ {before} }}\n+pub fn value() -> u32 {{ {after} }}\n*** End Patch"
    inspected=await inspect()
    plan=inspected["verification_plan"]
    assert [step["command"] for step in plan["steps"]]==["cargo check","cargo test"],plan
    assert all(os.path.samefile(step["cwd"],project) for step in plan["steps"]),plan
    id=inspected["workflow_id"]
    args={"workflow_id":id,"request_id":"reviewed-apply-"+mode,"patch":patch(1,2)}
    await call("workflow_apply",args,error=True)
    args["approved_plan_sha256"]="0"*64
    await call("workflow_apply",args,error=True)
    args["approved_plan_sha256"]=plan["plan_sha256"]
    manifest.write_text(manifest_text+"\n",encoding="utf-8")
    await call("workflow_apply",args,error=True)
    manifest.write_text(manifest_text,encoding="utf-8")
    assert "{ 1 }" in source.read_text(encoding="utf-8")
    listed=await call("workflow_inspect",{"action":"list","path":str(fixture)})
    assert any(row["workflow_id"]==id and row["status"]=="ready" for row in listed["workflows"]),listed
    outcome={}
    observed=False
    async def apply():
        outcome["row"]=await call("workflow_apply",args)
    async with anyio.create_task_group() as group:
        group.start_soon(apply)
        deadline=anyio.current_time()+60
        while "row" not in outcome:
            status=await call("workflow_inspect",{"action":"status","workflow_id":id})
            if status["active"] and status["phase"]=="verifying" and status["current_step"]:
                assert status["patch_applied"] and status["undo_id"],status
                observed=True
                break
            assert anyio.current_time()<deadline,status
            await anyio.sleep(.05)
    assert observed,"status must be readable during verification, not queued behind mutation lane"
    applied=outcome["row"]
    assert applied["status"]=="completed" and len(applied["verification_summary"])==2 and applied["verification_targets_unchanged"],applied
    assert all(step["passed"] for step in applied["verification_summary"]),applied
    status=await call("workflow_inspect",{"action":"status","workflow_id":id,"include_plan":True,"include_output":True})
    assert status["status"]=="completed" and status["completed_steps"]==2 and status["verification_plan"]["plan_sha256"]==plan["plan_sha256"],status
    assert len(status["verification_output_excerpts"])==2,status
    assert (await call("workflow_apply",args))["replayed"]
    failed=await inspect()
    failed_id=failed["workflow_id"]
    bad={"workflow_id":failed_id,"request_id":"reviewed-failure-"+mode,"patch":patch(2,3),
        "approved_plan_sha256":failed["verification_plan"]["plan_sha256"]}
    await call("workflow_apply",bad,error=True)
    failure=await call("workflow_inspect",{"action":"status","workflow_id":failed_id,"include_output":True})
    assert failure["status"]=="failed" and failure["rollback"]=="completed" and failure["completed_steps"]==2,failure
    assert not failure["verification_steps"][-1]["passed"] and failure["verification_steps"][-1]["return_code"]!=0,failure
    assert "{ 2 }" in source.read_text(encoding="utf-8"),source.read_text(encoding="utf-8")
    changed=await inspect()
    changed_id=changed["workflow_id"]
    await call("workflow_apply",{"workflow_id":changed_id,"request_id":"reviewed-target-drift-"+mode,
        "patch":patch(2,4),"approved_plan_sha256":changed["verification_plan"]["plan_sha256"]},error=True)
    changed_status=await call("workflow_inspect",{"action":"status","workflow_id":changed_id})
    assert changed_status["status"]=="failed" and changed_status["rollback"]=="failed",changed_status
    assert source.read_text(encoding="utf-8")=="// verifier changed target\n","guarded rollback must preserve verifier/external changes"
    print(f"Reviewed workflow {mode} PASS: nested check/test, approval+manifest drift rejection, live status, replay, failed-test rollback and retained report",flush=True)


async def exercise_project_analysis(session: ClientSession, root: Path, mode: str) -> None:
    fixture = root / "analysis-fixture"
    (fixture / "src").mkdir(parents=True, exist_ok=True)
    (fixture / "target").mkdir(exist_ok=True)
    (fixture / "Cargo.toml").write_text("[package]\nname='analysis-fixture'\n", encoding="utf-8")
    (fixture / "src" / "lib.rs").write_text("pub struct Example;\npub async fn run() {}\n", encoding="utf-8")
    (fixture / "src" / "main.py").write_text("class Example:\n    async def work(self): pass\n", encoding="utf-8")
    (fixture / "target" / "generated.rs").write_text("fn generated() {}", encoding="utf-8")
    result = await session.call_tool("open_workspace", {"path":str(fixture),"analyze_project":True,"analysis_max_symbols":100,"analysis_max_chars":10000})
    assert not result.is_error, result
    overview = result.structured_content["project_analysis"]
    assert overview["languages"]["Rust"] == 1 and overview["languages"]["Python"] == 1, overview
    assert {s["name"] for s in overview["symbols"]} == {"Example", "run", "work"}, overview
    assert len(overview["symbols"]) == 4 and overview["skipped_generated"] == 1, overview
    assert "Cargo.toml" in overview["manifests"], overview
    batch = await session.call_tool("read_text_files", {"requests":[{"kind":"project","path":str(fixture),"analysis_max_symbols":1,"max_chars":3000}],"max_total_chars":5000})
    assert not batch.is_error and batch.structured_content["succeeded"] == 1, batch
    limited = batch.structured_content["results"][0]["result"]
    assert len(limited["symbols"]) == 1 and limited["symbols_truncated"], limited
    assert batch.structured_content["returned_chars"] <= 5000, batch
    await exercise_specialists(session, fixture, mode)
    await exercise_native_project_analysis(session, fixture / "native-analysis", mode)
    print(f"Project analysis {mode} PASS: manifests, languages, lexical declarations, generated exclusion, mixed batch bounds", flush=True)


async def exercise_native_project_analysis(session: ClientSession, fixture: Path, mode: str) -> None:
    fixture.mkdir(parents=True,exist_ok=True)
    sources={
        "lib.rs":"/*\nfn fake() {}\n*/\nstruct Worker;\nimpl Worker {\n pub\n fn run(&self) { helper(); }\n}\n",
        "app.cs":"namespace Demo; class Worker { public void Run() { Helper(); } }",
        "app.py":"class Worker:\n    def run(self):\n        helper()\n",
        "app.js":"class Worker { run(){ helper(); } }\nimport x from './mod.js';",
        "app.tsx":"class Worker { run(){ helper(); return <div/>; } }",
    }
    for name,text in sources.items():
        (fixture/name).write_bytes(text.encode("utf-8"))
    (fixture/"Cargo.toml").write_bytes(b"[package]\nname='native'\n[dependencies]\nchild={path='child'}\n")
    (fixture/"child").mkdir(exist_ok=True)
    (fixture/"child/Cargo.toml").write_bytes(b"[package]\nname='child'\nversion='0.1.0'\n")
    (fixture/"package.json").write_text(json.dumps({"name":"native","dependencies":{"remote":"https://SECRET_NATIVE_FIXTURE@example.invalid/remote"}}),encoding="utf-8")
    async def invoke(name,args,*,error=False):
        if mode=="full":
            result=await session.call_tool(name,args)
            assert bool(result.is_error)==error,(name,result)
            return None if error else result.structured_content
        result=await session.call_tool("read_text_files",{"requests":[dict(args,kind=name)],"max_total_chars":40000})
        assert not result.is_error,result
        row=result.structured_content["results"][0]
        assert row["kind"]==name and ("error" in row)==error,(name,row)
        return None if error else row["result"]
    path=str(fixture)
    row=await invoke("repo_symbols",{"path":path,"analysis_symbol_mode":"syntax","analysis_include_references":True,
        "analysis_max_symbols":100,"analysis_max_references":100,"max_chars":25000})
    assert row["syntax"]["files_parsed"]==5 and not row["syntax"]["semantic_resolution"],row
    assert {s["language"] for s in row["symbols"]}=={"Rust","C#","Python","JavaScript","TypeScript"},row
    assert not any(s["name"]=="fake" for s in row["symbols"]),row
    for item in row["symbols"]:
        raw=(fixture/item["path"]).read_bytes()
        assert raw[item["start_byte"]:item["end_byte"]].decode("utf-8")==item["name"],item
    assert any(s["name"]=="run" and s["scope"]==["Worker"] and s["language"]=="Rust" for s in row["symbols"]),row
    assert len([r for r in row["references"] if r["kind"]=="call" and r["name"].lower()=="helper"])==5,row
    profile=await invoke("project_profile",{"path":path,"analysis_include_dependencies":True,"max_chars":12000})
    graph=profile["dependency_analysis"]
    assert any(e["name"]=="child" and e["target_manifest"]=="child/Cargo.toml" for e in graph["edges"]),graph
    assert "SECRET_NATIVE_FIXTURE" not in json.dumps(profile),profile
    assert not graph["resolved_dependency_graph"] and not graph["commands_executed"],graph
    first=(await invoke("repo_map",{"path":path,"analysis_include_tree":True,"analysis_tree_max_rows":2}))["tree"]
    next_page=(await invoke("repo_map",{"path":path,"analysis_include_tree":True,"analysis_tree_max_rows":2,
        "analysis_tree_cursor":first["next_cursor"],"expected_tree_sha256":first["listing_sha256"]}))["tree"]
    assert next_page["cursor"]==2 and first["listing_sha256"]==next_page["listing_sha256"],next_page
    assert {r["path"] for r in first["entries"]}.isdisjoint(r["path"] for r in next_page["entries"])
    (fixture/"changed.txt").write_bytes(b"changed")
    await invoke("repo_map",{"path":path,"analysis_include_tree":True,"analysis_tree_cursor":first["next_cursor"],
        "expected_tree_sha256":first["listing_sha256"]},error=True)
    combined=await session.call_tool("read_text_files",{"requests":[{"kind":"project","path":path,"analysis_symbol_mode":"syntax",
        "analysis_include_references":True,"analysis_include_dependencies":True,"analysis_include_tree":True,
        "analysis_include_commands":True,"max_chars":30000}],"max_total_chars":40000})
    assert not combined.is_error and combined.structured_content["succeeded"]==1,combined
    info=combined.structured_content["results"][0]["result"]
    assert info["syntax"]["files_parsed"]==5 and info["tree"]["total"]>=9 and info["dependency_analysis"]["edge_count"]==2,info
    print(f"Native project analysis {mode} PASS: five languages, byte spans/scopes, reference candidates, static local dependencies, digest-checked tree paging and mixed batch",flush=True)


async def exercise_specialists(session: ClientSession, fixture: Path, mode: str) -> None:
    async def invoke(name, args, *, error=False):
        if mode == "full":
            result = await session.call_tool(name, args)
            assert bool(result.is_error) == error, (name, result)
            return None if error else result.structured_content
        result = await session.call_tool("read_text_files", {"requests":[dict(args, kind=name)],"max_total_chars":20000})
        assert not result.is_error, (name,result)
        row = result.structured_content["results"][0]
        assert row["kind"] == name and ("error" in row) == error, (name,row)
        return None if error else row["result"]

    package = fixture / "web"
    package.mkdir(exist_ok=True)
    (package / "package.json").write_text(json.dumps({"name":"fixture","scripts":{"test":"echo DO_NOT_EXECUTE","build":"echo build","lint":"echo lint","custom":"never run"}}), encoding="utf-8")
    (package / "pnpm-lock.yaml").write_text("lockfileVersion: '9.0'\n",encoding="utf-8")
    path = str(fixture)
    repo_map = await invoke("repo_map", {"path":path})
    assert repo_map["view"] == "map" and repo_map["symbol_files_read"] == 0 and "symbols" not in repo_map, repo_map
    symbols = await invoke("repo_symbols", {"path":path,"analysis_symbol_query":"RUN","analysis_symbol_language":"Rust"})
    assert [row["name"] for row in symbols["symbols"]] == ["run"], symbols
    profile = await invoke("project_profile", {"path":path})
    assert profile["commands_executed"] is False, profile
    commands = {(row["cwd"],row["kind"],row["command"]) for row in profile["commands"]}
    assert (".","test","cargo test") in commands and ("web","test","pnpm run test") in commands, profile
    assert "DO_NOT_EXECUTE" not in json.dumps(profile) and "never run" not in json.dumps(profile), profile
    tests = await invoke("detect_test_commands", {"path":path,"analysis_command_kind":"test"})
    assert len(tests["commands"]) == 2 and all(c["kind"]=="test" and c["requires_review"] for c in tests["commands"]), tests
    file = fixture / "src" / "lib.rs"
    metadata = await invoke("file_info", {"path":str(file),"hash_sha256":True})
    assert metadata["sha256"] == hashlib.sha256(file.read_bytes()).hexdigest() and metadata["hash_bytes"] == file.stat().st_size, metadata
    doctor = await invoke("workspace_doctor", {"path":path})
    assert doctor["read_allowed"] and doctor["write_policy_allowed"] and doctor["checks_are_read_only"], doctor
    git = shutil.which("git")
    assert git, "Git is required for specialist integration verification"
    project = fixture / "git-fixture"
    project.mkdir(exist_ok=True)
    def git_call(*args):
        subprocess.run([git,"--literal-pathspecs","-C",str(project),*args],check=True,capture_output=True)
    git_call("init","--quiet")
    git_call("config","user.email","compat@example.invalid")
    git_call("config","user.name","webjk compatibility")
    git_call("config","core.autocrlf","false")
    (project / "old name.txt").write_text("rename me\n",encoding="utf-8")
    (project / "a[1].txt").write_text("original literal\n",encoding="utf-8")
    (project / "a1.txt").write_text("original other\n",encoding="utf-8")
    git_call("add",".")
    git_call("commit","--quiet","-m","baseline")
    git_call("mv","old name.txt","new name.txt")
    (project / "a[1].txt").write_text("staged literal\n",encoding="utf-8")
    git_call("add","a[1].txt")
    (project / "a[1].txt").write_text("unstaged literal\n",encoding="utf-8")
    (project / "a1.txt").write_text("unstaged other\n",encoding="utf-8")
    (project / "untracked.txt").write_text("untracked\n",encoding="utf-8")
    first = await invoke("git_status", {"path":str(project),"status_max_entries":1})
    assert first["total"] == 4 and first["staged"] == 2 and first["unstaged"] == 2 and first["untracked"] == 1 and first["next_cursor"] == 1, first
    second = await invoke("git_status", {"path":str(project),"status_cursor":1,"expected_status_sha256":first["status_sha256"]})
    rows = first["entries"] + second["entries"]
    assert len(rows) == 4 and any(r["path"]=="new name.txt" and r["old_path"]=="old name.txt" for r in rows), rows
    scoped = await invoke("git_status", {"path":str(project / "a[1].txt")})
    assert scoped["total"] == 1 and scoped["entries"][0]["path"] == "a[1].txt", scoped
    diff = await invoke("git_diff", {"path":str(project / "a[1].txt")})
    assert "+staged literal" in diff["staged_diff"] and "+unstaged literal" in diff["unstaged_diff"] and "unstaged other" not in json.dumps(diff), diff
    (project / "another.txt").write_text("drift\n",encoding="utf-8")
    await invoke("git_status", {"path":str(project),"status_cursor":1,"expected_status_sha256":first["status_sha256"]}, error=True)
    mixed = await session.call_tool("read_text_files", {"requests":[
        {"kind":"repo_map","path":path},
        {"kind":"repo_symbols","path":path,"analysis_symbol_query":"run"},
        {"kind":"project_profile","path":path},
        {"kind":"detect_test_commands","path":path,"analysis_command_kind":"test"},
        {"kind":"git_status","path":str(project)},
        {"kind":"git_diff","path":str(project / "a[1].txt")},
        {"kind":"file_info","path":str(file),"hash_sha256":True},
        {"kind":"workspace_doctor","path":path}
    ],"max_total_chars":40000})
    assert not mixed.is_error and mixed.structured_content["succeeded"]==8, mixed
    assert mixed.structured_content["returned_chars"] <= 40000, mixed
    print(f"Specialist {mode} PASS: all eight operations, literal Git scope/rename/pagination/drift, SHA256, command discovery, mixed batch",flush=True)


async def exercise_terminal(session: ClientSession, root: Path, mode: str, digest: str | None) -> None:
    start_tool = "exec_command" if mode == "compact" else "start_process"
    control = "process_control" if mode == "compact" else "process_status"
    launch = {"program":sys.executable, "cwd":str(root), "terminal":True,
              "columns":80, "rows":24, "max_runtime_seconds":25}
    if mode == "compact":
        launch["background"] = True
    if digest:
        launch["instructions_digest"] = digest
    code = ("import os,sys; print('PTY_READY', flush=True); "
            "print('PTY_TTY='+str(sys.stdin.isatty() and sys.stdout.isatty()), flush=True); "
            "print('PTY_ENV='+str('OPENAI_API_KEY' not in os.environ), flush=True); "
            "line=input(); print('PTY_INPUT='+line, flush=True)")
    started = await session.call_tool(start_tool, dict(launch, arguments=["-u","-c",code]))
    assert not started.is_error, started
    row = started.structured_content
    assert row["terminal"] is True and row["process_isolation"] == "job_object", row
    pid = row["process_id"]
    deadline = anyio.current_time() + 12
    while True:
        status = await session.call_tool(control, {"action":"status", "process_id":pid,"output_cursor":0})
        assert not status.is_error, status
        row = status.structured_content
        if "PTY_ENV=True" in row["output"]:
            assert "PTY_TTY=True" in row["output"], row
            break
        assert row["status"] == "running" and anyio.current_time() < deadline, row
        await anyio.sleep(.05)
    resized = await session.call_tool(control, {"action":"resize","process_id":pid,"columns":100,"rows":37})
    assert not resized.is_error and resized.structured_content["columns"] == 100 and resized.structured_content["rows"] == 37, resized
    sent = await session.call_tool(control, {"action":"input","process_id":pid,"input":"probe 한글\r"})
    assert not sent.is_error and sent.structured_content["stdin_write_complete"], sent
    deadline = anyio.current_time() + 10
    while True:
        status = await session.call_tool(control, {"action":"status","process_id":pid,"output_cursor":0})
        assert not status.is_error, status
        row = status.structured_content
        if row["status"] != "running":
            assert row["status"] == "completed" and "PTY_INPUT=probe 한글" in row["output"] and "\x1b" in row["output"], row
            break
        assert anyio.current_time() < deadline, row
        await anyio.sleep(.05)
    timed = await session.call_tool(start_tool, dict(launch, arguments=["-c","import time; time.sleep(30)"], max_runtime_seconds=1))
    assert not timed.is_error, timed
    pid = timed.structured_content["process_id"]
    deadline = anyio.current_time() + 10
    while True:
        status = await session.call_tool(control, {"action":"status","process_id":pid})
        assert not status.is_error, status
        row = status.structured_content
        if row["status"] != "running":
            assert row["status"] == "timed_out" and row["stdin_open"] is False, row
            break
        assert anyio.current_time() < deadline, row
        await anyio.sleep(.1)
    started = await session.call_tool(start_tool, dict(launch, arguments=["-c","import time; time.sleep(30)"]))
    assert not started.is_error, started
    pid = started.structured_content["process_id"]
    stop_args = {"process_id":pid}
    if mode == "compact":
        stop_args["action"] = "stop"
    stopped = await session.call_tool("process_control" if mode == "compact" else "stop_process", stop_args)
    assert not stopped.is_error and stopped.structured_content["status"] == "stopped", stopped
    powershell = Path(os.environ["SystemRoot"]) / "System32" / "WindowsPowerShell" / "v1.0" / "powershell.exe"
    if powershell.is_file():
        started = await session.call_tool(start_tool,dict(launch,program=str(powershell),arguments=["-NoLogo","-NoProfile"],max_runtime_seconds=30))
        assert not started.is_error, started
        pid = started.structured_content["process_id"]
        deadline = anyio.current_time()+12
        while True:
            status = await session.call_tool(control,{"action":"status","process_id":pid,"output_cursor":0})
            assert not status.is_error,status
            row = status.structured_content
            assert row["status"]=="running" and anyio.current_time()<deadline,row
            if "PS " in row["output"]: break
            await anyio.sleep(.1)
        sent = await session.call_tool(control,{"action":"input","process_id":pid,"input":"Write-Output ('WEBJK_PS_'+'OK')\r"})
        assert not sent.is_error,sent
        deadline = anyio.current_time()+10
        while True:
            status = await session.call_tool(control,{"action":"status","process_id":pid,"output_cursor":0})
            assert not status.is_error,status
            row = status.structured_content
            if "WEBJK_PS_OK" in row["output"]: break
            assert row["status"]=="running" and anyio.current_time()<deadline,row
            await anyio.sleep(.1)
        stopped = await session.call_tool("process_control" if mode=="compact" else "stop_process",dict({"process_id":pid},**({"action":"stop"} if mode=="compact" else {})))
        assert not stopped.is_error and stopped.structured_content["status"]=="stopped",stopped
        print(f"PowerShell 5.1 ConPTY {mode} PASS: interactive startup and command result",flush=True)
    print(f"ConPTY {mode} PASS: actual console, sanitized environment, Unicode input, VT, resize, timeout, stop", flush=True)


async def exercise_full(server: Server) -> None:
    async with streamable_http_client(f"{server.base}/wjk") as (read, write):
        async with ClientSession(read, write) as session:
            await session.initialize()
            tools = (await session.list_tools()).tools
            names = {tool.name for tool in tools}
            assert len(names) == 43
            assert {"repo_map","repo_symbols","project_profile","detect_test_commands","git_status","git_diff","file_info","workspace_doctor"} <= names
            assert "project_instructions" in names
            assert all(tool.meta is None for tool in tools)
            assert all(tool.execution is None for tool in tools)
            assert all(tool.title for tool in tools)
            assert all(tool.output_schema and tool.output_schema.get("type") == "object" for tool in tools)
            assert "write_text_file" in names
            assert "run_command" in names
            assert "exec_command" not in names
            await exercise_transfer_and_argv(session, server.root, "full")
            promoted = await session.call_tool("run_command",{
                "command":"Start-Sleep -Seconds 2; Write-Output full-finish",
                "cwd":str(server.root),"background_after_seconds":1,
            })
            assert not promoted.is_error, promoted
            row = promoted.structured_content
            assert row["background_continues"] is True, row
            deadline = anyio.current_time() + 8
            output = row["output"]
            while row["status"] == "running":
                assert anyio.current_time() < deadline, row
                status = await session.call_tool("process_status",{
                    "process_id":row["process_id"],"output_cursor":row["next_output_cursor"],
                    "wait_seconds":5,
                })
                assert not status.is_error, status
                row = status.structured_content
                output += row["output"]
            assert row["status"] == "completed" and "full-finish" in output, row
            input_job = await session.call_tool("start_process", {
                "command": "[Console]::Write([Console]::In.ReadToEnd())",
                "cwd": str(server.root), "enable_stdin": True,
            })
            assert not input_job.is_error, input_job
            input_id = input_job.structured_content["process_id"]
            sent = await session.call_tool("process_status", {
                "action": "input", "process_id": input_id, "input": "full-input", "close_stdin": True,
            })
            assert not sent.is_error, sent
            assert sent.structured_content["stdin_write_complete"] is True
            deadline = anyio.current_time() + 10
            while True:
                batch = await session.call_tool("process_status", {
                    "action": "status_batch", "requests": [{"process_id": input_id}],
                })
                assert not batch.is_error, batch
                status = batch.structured_content["results"][0]
                if status["status"] != "running":
                    assert status["status"] == "completed" and "full-input" in status["output"], status
                    break
                assert anyio.current_time() < deadline
                await anyio.sleep(0.1)


async def exercise_oauth(server: Server) -> None:
    callback = "http://127.0.0.1/callback"
    verifier = "oauth-test-verifier-abcdefghijklmnopqrstuvwxyz-0123456789"
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")
    async with httpx2.AsyncClient(timeout=10, follow_redirects=False) as client:
        metadata = await client.get(f"{server.base}/.well-known/oauth-authorization-server")
        assert metadata.json()["issuer"] == "https://auth.example.com"
        registration = await client.post(
            f"{server.base}/register",
            json={
                "redirect_uris": [callback],
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "client_name": "Rust compatibility test",
            },
        )
        assert registration.status_code == 201, registration.text
        client_id = registration.json()["client_id"]
        authorization = await client.get(
            f"{server.base}/authorize",
            params={
                "response_type": "code",
                "client_id": client_id,
                "redirect_uri": callback,
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "scope": "wjk",
                "state": "rust-state",
                "resource": "https://example.com/wjk",
            },
        )
        assert authorization.status_code == 302, authorization.text
        request = parse_qs(urlsplit(authorization.headers["location"]).query)["request"][0]
        approved = await client.post(
            f"{server.base}/approve", data={"request": request, "owner_token": server.owner}
        )
        assert approved.status_code == 302, approved.text
        callback_query = parse_qs(urlsplit(approved.headers["location"]).query)
        token = await client.post(
            f"{server.base}/token",
            data={
                "grant_type": "authorization_code",
                "client_id": client_id,
                "code": callback_query["code"][0],
                "redirect_uri": callback,
                "code_verifier": verifier,
                "resource": "https://example.com/wjk",
            },
        )
        assert token.status_code == 200, token.text
        tokens = token.json()
        unauthorized = await client.post(
            f"{server.base}/wjk",
            json={"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
        )
        assert unauthorized.status_code == 401
        blocked_host = await client.post(
            f"{server.base}/wjk",
            json={"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
            headers={"Authorization": f"Bearer {tokens['access_token']}", "Host": "not-allowed.invalid"},
        )
        assert blocked_host.status_code == 421
        refreshed = await client.post(
            f"{server.base}/token",
            data={
                "grant_type": "refresh_token",
                "client_id": client_id,
                "refresh_token": tokens["refresh_token"],
                "scope": "wjk",
            },
        )
        assert refreshed.status_code == 200, refreshed.text
        refreshed_tokens = refreshed.json()
        reused = await client.post(
            f"{server.base}/token",
            data={
                "grant_type": "refresh_token",
                "client_id": client_id,
                "refresh_token": tokens["refresh_token"],
            },
        )
        assert reused.status_code == 400

        # Refresh stays within the original grant, whereas a second approval
        # for the very same client is a separate authorization.
        authorization = await client.get(f"{server.base}/authorize", params={
            "response_type": "code", "client_id": client_id, "redirect_uri": callback,
            "code_challenge": challenge, "code_challenge_method": "S256", "scope": "wjk",
            "state": "second-grant", "resource": "https://example.com/wjk",
        })
        assert authorization.status_code == 302
        request = parse_qs(urlsplit(authorization.headers["location"]).query)["request"][0]
        approved = await client.post(f"{server.base}/approve",
            data={"request": request, "owner_token": server.owner})
        assert approved.status_code == 302
        second_code = parse_qs(urlsplit(approved.headers["location"]).query)["code"][0]
        second = await client.post(f"{server.base}/token", data={
            "grant_type": "authorization_code", "client_id": client_id,
            "code": second_code, "redirect_uri": callback, "code_verifier": verifier,
            "resource": "https://example.com/wjk",
        })
        assert second.status_code == 200
        separate_tokens = second.json()
        def auth_headers(access):
            return {"Accept": "application/json, text/event-stream",
                    "Authorization": f"Bearer {access}"}
        url = f"{server.base}/wjk"
        init = {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                           "clientInfo": {"name": "grant-test", "version": "1"}}}
        first = await client.post(url, headers=auth_headers(tokens["access_token"]), json=init)
        assert first.status_code == 200
        session = {"Mcp-Session-Id": first.headers["mcp-session-id"],
                   "Mcp-Protocol-Version": "2025-06-18"}
        refreshed_headers = {**auth_headers(refreshed_tokens["access_token"]), **session}
        other_headers = {**auth_headers(separate_tokens["access_token"]), **session}
        ping = {"jsonrpc": "2.0", "id": 2, "method": "ping"}
        assert (await client.post(url, headers=refreshed_headers, json=ping)).status_code == 200
        assert (await client.post(url, headers=other_headers, json=ping)).status_code == 404
        assert (await client.get(url, headers=other_headers)).status_code == 404
        assert (await client.delete(url, headers=other_headers)).status_code == 404
        other_init = await client.post(url, headers=auth_headers(separate_tokens["access_token"]), json=init)
        assert other_init.status_code == 200
        separate_headers = {**auth_headers(separate_tokens["access_token"]),
            "Mcp-Session-Id": other_init.headers["mcp-session-id"],
            "Mcp-Protocol-Version": "2025-06-18"}
        target = server.root / "grant-test.txt"
        patch = f"*** Begin Patch\n*** Add File: {target}\n+grant fixture\n*** End Patch"
        args = {"patch": patch, "request_id": "grant-receipt-001"}
        call = {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "apply_patch", "arguments": args}}
        first_effect = parse_sse_json(await client.post(url, headers=refreshed_headers, json=call))["result"]
        assert first_effect["structuredContent"]["mutation_receipt"]["replayed"] is False
        cross_grant = parse_sse_json(await client.post(url, headers=separate_headers, json=call))["result"]
        assert cross_grant.get("isError") is True
        replay = parse_sse_json(await client.post(url, headers=refreshed_headers, json=call))["result"]
        assert replay["structuredContent"]["mutation_receipt"]["replayed"] is True
        assert target.read_text(encoding="utf-8") == "grant fixture\n"
        # Revoke the independently approved family without affecting the
        # refreshed original session, including its active standalone stream.
        async with client.stream("GET", url, headers=separate_headers) as stream:
            assert stream.status_code == 200
            revoked = await client.post(f"{server.base}/revoke",
                                        data={"token": separate_tokens["refresh_token"]})
            assert revoked.status_code == 200
            assert not await stream.aread()
        assert (await client.post(url, headers=separate_headers, json=ping)).status_code == 401
        assert (await client.post(url, headers=refreshed_headers, json=ping)).status_code == 200
        assert (await client.delete(url, headers=refreshed_headers)).status_code == 200
        print("OAuth grant PASS: refresh continuity, cross-grant session/receipt rejection, revocation stream close")

        for method in ("client_secret_post", "client_secret_basic"):
            secret_registration = await client.post(
                f"{server.base}/register",
                json={
                    "redirect_uris": [callback],
                    "token_endpoint_auth_method": method,
                    "grant_types": ["authorization_code", "refresh_token"],
                    "response_types": ["code"],
                    "client_name": f"Rust {method} test",
                },
            )
            assert secret_registration.status_code == 201, secret_registration.text
            registered = secret_registration.json()
            assert registered["client_secret"]
            rejected = await client.post(
                f"{server.base}/token",
                data={"grant_type": "unsupported", "client_id": registered["client_id"]},
            )
            assert rejected.status_code == 401
            if method == "client_secret_post":
                authenticated = await client.post(
                    f"{server.base}/token",
                    data={
                        "grant_type": "unsupported",
                        "client_id": registered["client_id"],
                        "client_secret": registered["client_secret"],
                    },
                )
            else:
                credentials = base64.b64encode(
                    f"{registered['client_id']}:{registered['client_secret']}".encode()
                ).decode()
                authenticated = await client.post(
                    f"{server.base}/token",
                    data={"grant_type": "unsupported"},
                    headers={"Authorization": f"Basic {credentials}"},
                )
            assert authenticated.status_code == 400

    async with httpx2.AsyncClient(
        timeout=10, headers={"Authorization": f"Bearer {refreshed_tokens['access_token']}"}
    ) as authenticated:
        async with streamable_http_client(
            f"{server.base}/wjk", http_client=authenticated, terminate_on_close=False
        ) as (read, write):
            async with ClientSession(read, write) as session:
                await session.initialize()
                assert len((await session.list_tools()).tools) == 24


async def exercise_cancel_and_idle_shutdown(server: Server) -> None:
    # Cancellation must not forget an already started effect or allow update
    # shutdown to race past it. Numeric/string JSON-RPC IDs remain distinct.
    async with httpx2.AsyncClient(timeout=10) as client:
        url = f"{server.base}/wjk"
        headers = {"Accept": "application/json, text/event-stream"}
        r = await client.post(url, headers=headers, json={
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                       "clientInfo": {"name": "lifecycle-test", "version": "1"}},
        })
        assert r.status_code == 200
        headers.update({"Mcp-Session-Id": r.headers["mcp-session-id"],
                        "Mcp-Protocol-Version": "2025-06-18"})
        started = server.root / "started.txt"
        finished = server.root / "finished.txt"
        command = (
            f"[IO.File]::WriteAllText('{started}', 'started'); "
            "Start-Sleep -Milliseconds 1800; "
            f"[IO.File]::WriteAllText('{finished}', 'finished')"
        )
        async with client.stream("POST", url, headers=headers, json={
            "jsonrpc": "2.0", "id": 22, "method": "tools/call",
            "params": {"name": "exec_command", "arguments": {
                "command": command, "cwd": str(server.root), "timeout_seconds": 8}},
        }) as stream:
            assert stream.status_code == 200
            with anyio.fail_after(4):
                while not started.exists():
                    await anyio.sleep(.02)
            duplicate = await client.post(url, headers=headers, json={
                "jsonrpc": "2.0", "id": 22, "method": "ping"})
            assert duplicate.status_code == 409
            distinct = await client.post(url, headers=headers, json={
                "jsonrpc": "2.0", "id": "22", "method": "ping"})
            assert parse_sse_json(distinct)["id"] == "22"
            cancel = await client.post(url, headers=headers, json={
                "jsonrpc": "2.0", "method": "notifications/cancelled",
                "params": {"requestId": 22}})
            assert cancel.status_code == 202
            assert (await client.delete(url, headers=headers)).status_code == 200
            health = (await client.get(f"{server.base}/healthz")).json()
            assert health["session_pressure"]["active_calls"] >= 1
            busy = await client.post(f"{server.base}/admin/shutdown?idle=1")
            assert busy.status_code == 409
            assert not await stream.aread()
        assert finished.read_text(encoding="utf-8") == "finished"
        with anyio.fail_after(3):
            while (await client.get(f"{server.base}/healthz")).json()["session_pressure"]["active_calls"]:
                await anyio.sleep(.02)
        full = (await client.get(f"{server.base}/admin/state")).json()
        revision = full["diagnostic_revision"]
        unchanged = (await client.get(f"{server.base}/admin/state",
            headers={"X-WebJK-Diagnostics-Revision": revision})).json()
        assert unchanged["diagnostic_revision"] == revision and "diagnostic_events" not in unchanged
        assert (await client.post(f"{server.base}/admin/diagnostics/clear")).status_code == 200
        cleared = (await client.get(f"{server.base}/admin/state",
            headers={"X-WebJK-Diagnostics-Revision": revision})).json()
        assert cleared["diagnostic_revision"] != revision and cleared["diagnostic_events"] == []
        print("Lifecycle PASS: typed IDs, duplicate rejection, cancel, retained active call, idle gate, diagnostic revision")


async def exercise_sse_resume(server: Server) -> None:
    async with httpx2.AsyncClient(timeout=12) as client:
        url = f"{server.base}/wjk"
        headers = {"Accept": "application/json, text/event-stream"}
        init = {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                           "clientInfo": {"name": "resume-test", "version": "1"}}}
        initialized = await client.post(url, headers=headers, json=init)
        assert initialized.status_code == 200
        session = initialized.headers["mcp-session-id"]
        headers.update({"Mcp-Session-Id": session, "Mcp-Protocol-Version": "2025-11-25"})
        marker = server.root / "resume-marker.txt"
        command = ("Start-Sleep -Milliseconds 1600; "
                   f"[IO.File]::AppendAllText('{marker}', 'once'); Write-Output resumed")
        call = {"jsonrpc": "2.0", "id": "resume-request", "method": "tools/call",
                "params": {"name": "exec_command", "arguments": {
                    "cwd": str(server.root), "command": command, "timeout_seconds": 8}}}
        cursor = None
        async with client.stream("POST", url, headers=headers, json=call) as stream:
            assert stream.status_code == 200
            async for line in stream.aiter_lines():
                if line.startswith("id: "):
                    cursor = line[4:]
                    break
        assert cursor and cursor.endswith(":0")
        other = await client.post(url, headers={"Accept": headers["Accept"]}, json=init)
        other_headers = {**headers, "Mcp-Session-Id": other.headers["mcp-session-id"],
                         "Last-Event-ID": cursor}
        assert (await client.get(url, headers=other_headers)).status_code == 404
        resume_headers = {**headers, "Last-Event-ID": cursor}
        # A transport may take a moment to observe the disconnected POST.
        with anyio.fail_after(6):
            while True:
                response = await client.get(url, headers=resume_headers)
                if response.status_code != 409:
                    break
                await anyio.sleep(.05)
        assert response.status_code == 200, response.text
        result = parse_sse_json(response)
        assert result["id"] == "resume-request"
        assert "resumed" in result["result"]["structuredContent"]["stdout"]
        assert marker.read_text(encoding="utf-8") == "once"
        replayed = await client.get(url, headers=resume_headers)
        assert replayed.status_code == 200 and replayed.content == response.content
        assert marker.read_text(encoding="utf-8") == "once"
        terminal = await client.get(url, headers={**headers, "Last-Event-ID": cursor[:-1]+"1"})
        assert terminal.status_code == 200 and not terminal.content
        assert (await client.delete(url, headers=headers)).status_code == 200
        assert (await client.get(url, headers=resume_headers)).status_code == 404
        assert (await client.delete(url, headers=other_headers)).status_code == 200
        print("SSE resume PASS: disconnected POST, pending/terminal redelivery, cross-session rejection, exactly one effect")


async def exercise_graceful_shutdown(server: Server) -> None:
    assert server.process is not None
    async with httpx2.AsyncClient(timeout=15) as client:
        url = f"{server.base}/wjk"
        stop = f"{server.base}/admin/shutdown?idle=1&pid={server.process.pid}"
        headers = {"Accept":"application/json, text/event-stream"}
        r = await client.post(url, headers=headers, json={
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-06-18","capabilities":{},
                      "clientInfo":{"name":"update-protection-test","version":"1"}}})
        assert r.status_code == 200
        headers.update({"Mcp-Session-Id":r.headers["mcp-session-id"],
                        "Mcp-Protocol-Version":"2025-06-18"})
        assert (await client.post(stop)).status_code == 409
        async with client.stream("GET",url,headers=headers) as stream:
            assert stream.status_code == 200
            health = (await client.get(f"{server.base}/healthz")).json()
            assert health["update_shutdown_guard"] == "session_idle_v2"
            assert health["server_pid"] == server.process.pid
            assert health["session_pressure"]["active_calls"] == 0
            assert health["active_mcp_sse_connections"] == 1
            assert (await client.post(stop)).status_code == 409
            ping = await client.post(url,headers=headers,json={"jsonrpc":"2.0","id":2,"method":"ping"})
            assert parse_sse_json(ping)["id"] == 2
        with anyio.fail_after(5):
            while (await client.get(f"{server.base}/healthz")).json()["active_mcp_sse_connections"]:
                await anyio.sleep(.05)
        assert (await client.post(stop)).status_code == 409
        async with client.stream("GET",url,headers=headers) as stream:
            assert stream.status_code == 200
            ping = await client.post(url,headers=headers,json={"jsonrpc":"2.0","id":3,"method":"ping"})
            assert parse_sse_json(ping)["id"] == 3
            assert (await client.delete(url,headers=headers)).status_code == 200
        assert (await client.post(stop+"0")).status_code == 409
        response = await client.post(stop)
    assert response.status_code == 200, response.text
    await anyio.to_thread.run_sync(server.process.wait, 8)
    assert server.process.returncode == 0
    assert not (server.data / "wejksv.pid").exists()
    print("Update protection PASS: open/idle SSE, detached session, same-session reconnect, PID guard, explicit close permits shutdown")


async def exercise_transfer_recovery(server: Server) -> None:
    source = server.root / "crash-source"
    source.mkdir()
    destination = server.root / "crash-destination"
    destination.write_bytes(b"previous destination")
    # Many files keep the real staging operation active without allocating
    # gigabytes or relying on a production crash-injection switch.
    for index in range(5000):
        (source / f"{index:05}.bin").write_bytes(b"x" * 1024)
    async with httpx2.AsyncClient(timeout=30) as http:
        async with streamable_http_client(f"{server.base}/wjk", http_client=http, terminate_on_close=False) as (r, w):
            async with ClientSession(r, w) as session:
                await session.initialize()
                result = await session.call_tool("path_operation", {
                    "operation": "copy", "path": str(source), "destination": str(destination),
                    "overwrite": True, "transfer_action": "start", "request_id": "phase05b-real-crash"
                })
                assert not result.is_error, result
    deadline = anyio.current_time() + 15
    while not list(server.root.glob(".webjk-copy-*")):
        assert anyio.current_time() < deadline, "real copy never entered staging"
        await anyio.sleep(.005)
    assert server.process is not None
    server.process.kill()
    await anyio.to_thread.run_sync(server.process.wait, 8)
    assert destination.read_bytes() == b"previous destination"
    assert len(list(source.iterdir())) == 5000
    server.start()
    async with httpx2.AsyncClient(timeout=30) as http:
        health = (await http.get(f"{server.base}/healthz")).json()
        assert health["interrupted_transfer"]["pending"] is True, health
        assert "record" not in health["interrupted_transfer"], health
        async with streamable_http_client(f"{server.base}/wjk", http_client=http, terminate_on_close=False) as (r, w):
            async with ClientSession(r, w) as session:
                await session.initialize()
                status = await session.call_tool("path_operation", {"transfer_action":"recovery_status"})
                assert not status.is_error and status.structured_content["pending"], status
                record = status.structured_content["record"]
                assert record["phase"] == "preparing", record
                denied = await session.call_tool("path_operation", {"operation":"mkdir", "path":str(server.root / "blocked")})
                assert denied.is_error and not (server.root / "blocked").exists(), denied
                recovered = await session.call_tool("path_operation", {"transfer_action":"recover", "recovery_id":record["recovery_id"]})
                assert not recovered.is_error and recovered.structured_content["pending"], recovered
                retained = recovered.structured_content["retained_artifacts"]
                assert record["stage_path"] in retained, recovered
                ack = await session.call_tool("path_operation", {"transfer_action":"acknowledge","recovery_id":record["recovery_id"]})
                assert not ack.is_error and not ack.structured_content["pending"], ack
                assert all(Path(p).exists() for p in retained)
                assert destination.read_bytes() == b"previous destination"
                permitted = await session.call_tool("path_operation", {"operation":"mkdir", "path":str(server.root / "unblocked")})
                assert not permitted.is_error, permitted
    print("Transfer recovery PASS: real server killed during staging, restart, mutation gate, explicit acknowledgment and original preservation")


async def exercise_workflow_recovery(server: Server) -> None:
    fixture=server.root / "crash-project"
    (fixture/"src").mkdir(parents=True)
    manifest=fixture/"Cargo.toml"
    manifest.write_text('[package]\nname="workflow_crash_fixture"\nversion="0.1.0"\nedition="2024"\n',encoding="utf-8")
    source=fixture/"src"/"lib.rs"
    before='pub fn value() -> u32 { 1 }\n#[test]\nfn slow() { std::fs::write("test-started", "yes").unwrap(); std::thread::sleep(std::time::Duration::from_secs(30)); std::fs::write("test-finished", "yes").unwrap(); }\n'
    source.write_text(before,encoding="utf-8")
    subprocess.run(["cargo","generate-lockfile","--offline","--manifest-path",str(manifest)],check=True,capture_output=True)
    headers={"Accept":"application/json, text/event-stream"}
    async with httpx2.AsyncClient(timeout=60) as http:
        response=await http.post(server.base+"/wjk",headers=headers,json={"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"workflow-crash","version":"1"}}})
        assert response.status_code==200,response.text
        headers.update({"Mcp-Session-Id":response.headers["mcp-session-id"],"Mcp-Protocol-Version":"2025-06-18"})
        assert (await http.post(server.base+"/wjk",headers=headers,json={"jsonrpc":"2.0","method":"notifications/initialized"})).status_code==202
        async def call(rid,name,args):
            response=await http.post(server.base+"/wjk",headers=headers,json={"jsonrpc":"2.0","id":rid,"method":"tools/call","params":{"name":name,"arguments":args}})
            assert response.status_code==200,response.text
            return parse_sse_json(response)["result"]
        inspected=(await call(2,"workflow_inspect",{"path":str(fixture),"changed_paths":["src/lib.rs"],"verification_mode":"reviewed","verification_timeout_seconds":60}))["structuredContent"]
        id=inspected["workflow_id"]
        args={"workflow_id":id,"request_id":"real-workflow-crash","approved_plan_sha256":inspected["verification_plan"]["plan_sha256"],
            "patch":f"*** Begin Patch\n*** Update File: {source}\n@@\n-pub fn value() -> u32 {{ 1 }}\n+pub fn value() -> u32 {{ 2 }}\n*** End Patch"}
        outcome={}
        async def applying():
            try:
                outcome["result"]=await call(3,"workflow_apply",args)
            except Exception as error:
                outcome["disconnect"]=type(error).__name__
        async with anyio.create_task_group() as group:
            group.start_soon(applying)
            deadline=anyio.current_time()+20
            rid=4
            while True:
                status=(await call(rid,"workflow_inspect",{"action":"status","workflow_id":id}))["structuredContent"]
                rid+=1
                if status["active"] and status["current_step"]==1 and (fixture/"test-started").is_file():
                    assert status["patch_applied"] and status["undo_id"],status
                    break
                assert "result" not in outcome and anyio.current_time()<deadline,(status,outcome)
                await anyio.sleep(.05)
            assert server.process is not None
            server.process.kill()
            await anyio.to_thread.run_sync(server.process.wait,8)
        assert "disconnect" in outcome,outcome
    assert "{ 2 }" in source.read_text(encoding="utf-8")
    server.start()
    async with streamable_http_client(server.base+"/wjk") as (r,w):
        async with ClientSession(r,w) as session:
            await session.initialize()
            result=await session.call_tool("workflow_inspect",{"action":"status","workflow_id":id,"include_plan":True})
            assert not result.is_error,result
            status=result.structured_content
            assert status["status"]=="interrupted" and not status["active"] and status["requires_review"] and status["patch_applied"],status
            assert status["current_step"]==1 and status["undo_id"],status
            repeated=await session.call_tool("workflow_apply",args)
            assert repeated.is_error,repeated
            listed=await session.call_tool("workflow_inspect",{"action":"list","path":str(fixture)})
            assert not listed.is_error and any(row["workflow_id"]==id and row["status"]=="interrupted" for row in listed.structured_content["workflows"]),listed
            undone=await session.call_tool("undo_edit",{"edit_id":status["undo_id"],"instructions_digest":inspected["instruction_digest"]})
            assert not undone.is_error,undone
            assert source.read_text(encoding="utf-8")==before and not (fixture/"test-finished").exists()
    print("Workflow recovery PASS: real server killed during cargo test, restart, interrupted checkpoint, replay refusal, explicit guarded undo",flush=True)


async def run(executable: Path, expected_version: str) -> None:
    with tempfile.TemporaryDirectory(prefix="webjk-rust-compat-") as temporary:
        base = Path(temporary)
        with Server(executable, base / "compact") as server:
            await exercise_transport_sessions(server)
            await exercise_browser_api(server)
            await exercise_compact(server, expected_version)
        with Server(executable, base / "full", mode="full") as server:
            await exercise_full(server)
        # These tests intentionally trigger genuine verification/rollback
        # errors. Keep them isolated from the legacy zero-error diagnostics test.
        for mode in ("compact","full"):
            with Server(executable,base/("reviewed-"+mode),mode=mode) as server:
                async with streamable_http_client(server.base+"/wjk") as (r,w):
                    async with ClientSession(r,w) as session:
                        await session.initialize()
                        await exercise_reviewed_workflow(session,server.root,mode)
                async with httpx2.AsyncClient(timeout=10) as http:
                    health=(await http.get(server.base+"/healthz")).json()
                    assert health["diagnostic_errors"]==2 and health["diagnostic_warnings"]>=3,health
                    print(f"Reviewed workflow diagnostics {mode} PASS: two genuine failures preserved, approval/drift rejections are warnings",flush=True)
        with Server(executable, base / "oauth", oauth=True) as server:
            await exercise_oauth(server)
        with Server(executable, base / "transfer-recovery") as server:
            await exercise_transfer_recovery(server)
        with Server(executable, base / "workflow-recovery") as server:
            await exercise_workflow_recovery(server)
        with Server(executable, base / "shutdown") as server:
            await exercise_sse_resume(server)
            await exercise_cancel_and_idle_shutdown(server)
            await exercise_graceful_shutdown(server)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("executable", type=Path)
    args = parser.parse_args()
    manifest = Path(__file__).resolve().parents[1] / "wejksv-rust" / "Cargo.toml"
    version = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]["version"]
    anyio.run(run, args.executable.resolve(), version)
    print("Rust server compatibility tests passed")


if __name__ == "__main__":
    main()
