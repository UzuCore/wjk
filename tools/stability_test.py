"""Regression for known stability failures; all fixtures are disposable."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import tempfile
import time

import anyio
import httpx2
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client
from rust_compat_test import Server, parse_sse_json
from extended_compat_test import call


async def initialize(client, url, version="2025-06-18"):
    headers = {"Accept": "application/json, text/event-stream"}
    response = await client.post(url, headers=headers, json={
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": version, "capabilities": {},
                   "clientInfo": {"name": "stability-fixture", "version": "1"}},
    })
    assert response.status_code == 200, response.text
    headers.update({"Mcp-Session-Id": response.headers["mcp-session-id"],
                    "Mcp-Protocol-Version": version})
    return headers


async def rpc(client, url, headers, rid, name, args):
    result = await client.post(url, headers=headers, json={
        "jsonrpc": "2.0", "id": rid, "method": "tools/call",
        "params": {"name": name, "arguments": args}})
    assert result.status_code == 200, result.text
    data = parse_sse_json(result)["result"]
    assert not data.get("isError"), data
    return data["structuredContent"]


async def cache_fixture(server, baseline=False):
    project = server.root / "project"
    project.mkdir()
    for i in range(384):
        (project / f"f{i:04}.rs").write_text(
            f"// {i}\n" + ("fn sample() { let a = 1; }\n" * 1800) + "// TODO fixture\n",
            encoding="utf-8")
    async with streamable_http_client(server.base + "/wjk") as (r, w):
        async with ClientSession(r, w) as session:
            await session.initialize()
            timings = []
            first = None
            for i in range(4):
                start = time.perf_counter()
                row = await call(session, "project_review", {
                    "path": str(project), "max_files": 512, "max_findings": 100})
                elapsed = (time.perf_counter() - start) * 1000
                assert row["scanned_files"] == 384, row
                if first is None:
                    first = row
                else:
                    assert first["snapshot_sha256"] == row["snapshot_sha256"]
                    assert first["findings"] == row["findings"]
                    if not baseline:
                        assert row["cache_hits"] == 384 and row["files_reparsed"] == 0, row
                timings.append({"ms": round(elapsed, 3), "hits": row["cache_hits"],
                                "reparsed": row["files_reparsed"]})
            print(json.dumps({"review_files":384, "scanned_bytes":first["scanned_bytes"],
                              "samples":timings, "warm_median_ms":statistics.median(t["ms"] for t in timings[1:])}), flush=True)
            if not baseline:
                path = project / "f0000.rs"
                stat = path.stat()
                original = path.read_bytes()
                path.write_bytes(original.replace(b"TODO", b"HACK"))
                os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))
                row = await call(session, "project_review", {
                    "path":str(project), "max_files":512, "max_findings":100})
                assert row["snapshot_sha256"] != first["snapshot_sha256"]
                assert row["cache_hits"] == 383 and row["files_reparsed"] == 1, row
                # The supported maximum must also fit the cache.
                other = server.root / "max-project"
                other.mkdir()
                for i in range(1024):
                    (other/f"f{i:04}.rs").write_text(f"// TODO {i}\n", encoding="utf-8")
                args = {"path":str(other), "max_files":1024}
                a = await call(session,"project_review",args)
                b = await call(session,"project_review",args)
                assert a["scanned_files"] == 1024 and b["cache_hits"] == 1024
                assert a["snapshot_sha256"] == b["snapshot_sha256"]
                assert a["findings"] == b["findings"]
                print("Cache PASS: 384 and 1024 file scans; same-size/restored-mtime edit reparsed only changed file", flush=True)


async def cancelled_handoff(server, baseline=False):
    async with httpx2.AsyncClient(timeout=15) as client:
        url = server.base + "/wjk"
        for version in ("2025-06-18", "2025-11-25"):
            headers = await initialize(client, url, version)
            marker = server.root / ("started-" + version)
            finished = server.root / ("finished-" + version)
            command = (
                f"[IO.File]::WriteAllText('{marker}', 'started'); "
                "Start-Sleep -Seconds 8; "
                f"[IO.File]::WriteAllText('{finished}', 'finished')"
            )
            async with client.stream("POST", url, headers=headers, json={
                "jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                    "name":"exec_command","arguments":{"command":command,"cwd":str(server.root),
                    "background_after_seconds":5,"max_runtime_seconds":12}}}) as stream:
                assert stream.status_code == 200
                with anyio.fail_after(6):
                    while not marker.exists():
                        await anyio.sleep(.02)
                started = time.perf_counter()
                result = await client.post(url, headers=headers, json={
                    "jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}})
                assert result.status_code == 202
                # Modern SSE can contain an event ID before the cancellation.
                body = await stream.aread()
                assert b'"structuredContent"' not in body, body
            with anyio.fail_after(8):
                while True:
                    health = (await client.get(server.base + "/healthz")).json()
                    if health["session_pressure"]["active_calls"] == 0:
                        break
                    await anyio.sleep(.025)
            elapsed = (time.perf_counter() - started) * 1000
            rows = (await rpc(client,url,headers,3,"process_control",{"action":"list"}))["processes"]
            running = [x for x in rows if x["status"]=="running"]
            print(json.dumps({"protocol":version,"cancel_ms":round(elapsed,3),
                              "running_after_cancel":len(running),"finished":finished.exists()}),flush=True)
            try:
                if not baseline:
                    assert health["running_processes"] == 0 and not running and not finished.exists(),rows
                    assert any(x["status"]=="stopped" and str(marker) in x["command"] for x in rows), rows
                ping = await client.post(url,headers=headers,json={"jsonrpc":"2.0","id":4,"method":"ping"})
                assert parse_sse_json(ping)["id"] == 4
            finally:
                for row in running:
                    await rpc(client,url,headers,5,"process_control",{"action":"stop","process_id":row["process_id"]})
                assert (await client.delete(url,headers=headers)).status_code==200


async def cancel_copy(server):
    source = server.root / "cancel-source.bin"
    target = server.root / "cancel-target.bin"
    size = 384 * 1024 * 1024
    block = bytes(range(256))*4096
    expected = hashlib.sha256()
    with source.open("wb") as f:
        for _ in range(size//len(block)):
            f.write(block)
            expected.update(block)
    expected = expected.hexdigest()
    async with httpx2.AsyncClient(timeout=120) as client:
        url = server.base+"/wjk"
        headers = await initialize(client,url)
        request = {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"resumable_copy","arguments":{"action":"start","path":str(source),
            "destination":str(target),"confirm":True}}}
        async with client.stream("POST",url,headers=headers,json=request) as stream:
            assert stream.status_code==200
            rid=3
            with anyio.fail_after(45):
                while True:
                    status=await rpc(client,url,headers,rid,"resumable_copy",{"action":"status"});rid+=1
                    record=status.get("record",{})
                    checkpoint=record.get("resume",{}).get("checkpoint_bytes",0)
                    if status["active"] and 0<checkpoint<size:
                        break
                    assert not target.exists(),status
                    await anyio.sleep(.005)
            response=await client.post(url,headers=headers,json={"jsonrpc":"2.0",
                "method":"notifications/cancelled","params":{"requestId":2}})
            assert response.status_code==202
            await stream.aread()
        status=await rpc(client,url,headers,rid,"resumable_copy",{"action":"status"});rid+=1
        assert status["pending"] and not status["active"] and not target.exists(),status
        assert status["record"]["recovery_id"]==record["recovery_id"]
        result=await rpc(client,url,headers,rid,"resumable_copy",{
            "action":"resume","recovery_id":record["recovery_id"],"confirm":True});rid+=1
        assert result["copied"] and result["reused_prefix_bytes"]>=checkpoint,result
        assert not (await rpc(client,url,headers,rid,"resumable_copy",{"action":"status"}))["pending"]
        for path in (source,target):
            with path.open("rb") as f:
                assert hashlib.file_digest(f,"sha256").hexdigest()==expected
        assert (await client.delete(url,headers=headers)).status_code==200
        print(json.dumps({"copy_cancel_resume":"PASS","bytes":size,"checkpoint":checkpoint,
                          "reused_prefix":result["reused_prefix_bytes"],"sha256":expected}),flush=True)


async def sustained_load(server, seconds):
    project=server.root/"load-project";project.mkdir()
    for i in range(32):
        (project/f"f{i:03}.rs").write_text(f"// TODO {i}\n"+"fn example() {}\n"*200,encoding="utf-8")
    plain=server.root/"large-text.txt"
    plain.write_bytes(b"fixture line 1234567890\n"*87382)
    sha=hashlib.sha256(plain.read_bytes()).hexdigest()
    pdf=server.root/"load.pdf"
    url=server.base+"/wjk"
    async with httpx2.AsyncClient(timeout=60) as client:
        headers=await initialize(client,url)
        await rpc(client,url,headers,2,"document_operation",{
            "action":"pdf_create","output_path":str(pdf),"confirm":True,
            "text":"\n".join(f"fixture {i}" for i in range(4500))})
        assert (await client.delete(url,headers=headers)).status_code==200
    latencies={"plain":[],"pdf":[],"mixed":[]}
    peak_helpers=0
    peak_working_set=0
    health_samples=[]
    start=anyio.current_time()
    end=start+seconds

    async def worker(kind):
        async with httpx2.AsyncClient(timeout=60) as client:
            headers=await initialize(client,url);rid=2
            try:
                while anyio.current_time()<end:
                    t=time.perf_counter()
                    if kind=="plain":
                        row=await rpc(client,url,headers,rid,"read_text_files",{
                            "requests":[{"path":str(plain),"file_hash":True,"max_lines":2} for _ in range(8)],
                            "max_total_chars":20000})
                        assert row["succeeded"]==8 and all(r["file_sha256"]==sha for r in row["results"]),row
                    elif kind=="pdf":
                        row=await rpc(client,url,headers,rid,"inspect_document",{
                            "path":str(pdf),"max_chars":50000,"max_units":100})
                        assert row["page_count"]==87 and "fixture 0" in row["units"][0]["text"],row
                    else:
                        row=await rpc(client,url,headers,rid,"read_text_files",{
                            "requests":[{"kind":"review","path":str(project)},
                                        {"kind":"document","path":str(pdf),"document_max_units":1},
                                        {"kind":"read","path":str(plain),"max_lines":2}],
                            "max_total_chars":30000})
                        assert row["succeeded"]==3,row
                    rid+=1
                    latencies[kind].append((time.perf_counter()-t)*1000)
                    # Reconnect transport periodically without replacing the
                    # logical session, exercising the normal reconnect gap.
                    if rid%25==0:
                        async with client.stream("GET",url,headers=headers) as stream:
                            assert stream.status_code==200
                            ping=await client.post(url,headers=headers,json={"jsonrpc":"2.0","id":rid,"method":"ping"})
                            assert parse_sse_json(ping)["id"]==rid
                            rid+=1
                    await anyio.sleep(.06)
            finally:
                assert (await client.delete(url,headers=headers)).status_code==200

    async def monitor():
        nonlocal peak_helpers,peak_working_set
        async with httpx2.AsyncClient(timeout=15) as client:
            headers=await initialize(client,url);rid=2
            try:
                while anyio.current_time()<end:
                    t=time.perf_counter()
                    response=await client.get(server.base+"/healthz")
                    assert response.status_code==200 and response.json()["ok"]
                    health_samples.append((time.perf_counter()-t)*1000)
                    rows=await rpc(client,url,headers,rid,"system_control",{
                        "action":"processes","name_prefix":"wejksv.exe","max_processes":256});rid+=1
                    assert not rows["truncated"],rows
                    children=[p for p in rows["processes"] if p["parent_pid"]==server.process.pid]
                    peak_helpers=max(peak_helpers,len(children))
                    # The helper concurrency must be bounded even with
                    # multiple simultaneous direct and mixed document calls.
                    assert len(children)<=2,children
                    own=next(p for p in rows["processes"] if p["pid"]==server.process.pid)
                    peak_working_set=max(peak_working_set,own.get("working_set_bytes") or 0)
                    await anyio.sleep(.2)
            finally:
                assert (await client.delete(url,headers=headers)).status_code==200

    async with anyio.create_task_group() as group:
        group.start_soon(monitor)
        for kind in ("plain","plain","plain","pdf","pdf","pdf","mixed","mixed"):
            group.start_soon(worker,kind)
    def summary(rows):
        assert rows
        ordered=sorted(rows)
        return {"calls":len(rows),"median_ms":round(statistics.median(rows),3),
                "p95_ms":round(ordered[min(len(ordered)-1,int(len(ordered)*.95))],3),
                "max_ms":round(max(rows),3)}
    health=(await anyio.to_thread.run_sync(lambda:httpx2.get(server.base+"/healthz",timeout=5))).json()
    assert health["running_processes"]==0 and health["session_pressure"]["active_calls"]==0
    assert health["mcp_session_records"]==0,health
    print(json.dumps({"sustained_load":"PASS","seconds":round(anyio.current_time()-start,3),
        "workers":8,"errors":0,"peak_codec_children_sampled":peak_helpers,
        "peak_server_working_set_sampled":peak_working_set,
        "health":summary(health_samples),"workloads":{k:summary(v) for k,v in latencies.items()}}),flush=True)


async def pressure_fixture(server):
    url=server.base+"/wjk"
    async with httpx2.AsyncClient(timeout=15) as client:
        sessions=[]
        try:
            for _ in range(512):
                sessions.append(await initialize(client,url))
            r=await client.post(url,headers={"Accept":"application/json, text/event-stream"},json={
                "jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2025-06-18","capabilities":{},
                          "clientInfo":{"name":"capacity-test","version":"1"}}})
            assert r.status_code==503,r.text
            for headers in (sessions[0],sessions[256],sessions[-1]):
                r=await client.post(url,headers=headers,json={"jsonrpc":"2.0","id":2,"method":"ping"})
                assert r.status_code==200 and parse_sse_json(r)["id"]==2
            assert (await client.delete(url,headers=sessions.pop())).status_code==200
            sessions.append(await initialize(client,url))
            health=(await client.get(server.base+"/healthz")).json()
            assert health["session_pressure"]["records"]==512 and health["session_pressure"]["rejected"]>=1
            print("Capacity PASS: 512 live logical records, 513th rejected, old sessions respond, closed slot reused",flush=True)
        finally:
            for headers in sessions:
                assert (await client.delete(url,headers=headers)).status_code==200
        health=(await client.get(server.base+"/healthz")).json()
        assert health["mcp_session_records"]==0,health


async def main(exe, suite, baseline, seconds):
    with tempfile.TemporaryDirectory(prefix="webjk-stability-") as temp:
        root=Path(temp)
        if suite in ("quick","all"):
            with Server(exe,root/"cache") as server:
                await cache_fixture(server,baseline)
            with Server(exe,root/"cancel") as server:
                await cancelled_handoff(server,baseline)
        if suite in ("copy","all"):
            with Server(exe,root/"copy") as server:
                await cancel_copy(server)
        if suite=="load":
            with Server(exe,root/"load",system_control=True) as server:
                await sustained_load(server,seconds)
        if suite in ("pressure","all") and not baseline:
            with Server(exe,root/"pressure") as server:
                await pressure_fixture(server)


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("executable",type=Path)
    parser.add_argument("--suite",choices=("quick","copy","all","load","pressure"),default="quick")
    parser.add_argument("--baseline",action="store_true")
    parser.add_argument("--seconds",type=int,default=180)
    args=parser.parse_args()
    assert 10<=args.seconds<=600
    anyio.run(main,args.executable.resolve(),args.suite,args.baseline,args.seconds)
