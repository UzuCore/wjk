"""Phase31-40 real Windows stability fixtures. Never targets a live installation."""
from __future__ import annotations

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import uuid

import anyio
import httpx2
from rust_compat_test import Server, parse_sse_json
from stability_test import initialize, rpc


def hash_file(path):
    with Path(path).open("rb") as f:
        return hashlib.file_digest(f,"sha256").hexdigest()


def duplicate_fixture(server, expect_rejection):
    config=server.data/"webjk.config.json"
    before=config.read_bytes()
    pid_path=server.data/"wejksv.pid"
    old_pid=server.process.pid
    with socket.socket() as s:
        s.bind(("127.0.0.1",0))
        port=s.getsockname()[1]
    env=dict(os.environ,WEBJK_ROOT=str(server.root))
    second=subprocess.Popen(
        [str(server.executable),"--headless","--data-dir",str(server.data),"--port",str(port)],
        cwd=server.executable.parent,env=env,creationflags=subprocess.CREATE_NO_WINDOW,
        stdout=subprocess.DEVNULL,stderr=subprocess.PIPE)
    try:
        try:
            code=second.wait(5)
            detail=second.stderr.read().decode("utf-8",errors="replace")
            assert expect_rejection and code!=0 and "already in use" in detail, (code,detail)
            assert config.read_bytes()==before
            assert json.loads(pid_path.read_text())["pid"]==old_pid
            assert httpx2.get(server.base+"/healthz",timeout=5).json()["server_pid"]==old_pid
            print("Duplicate server PASS: rejected before config/PID/state changes, existing server healthy",flush=True)
        except subprocess.TimeoutExpired:
            assert not expect_rejection,"duplicate instance accepted"
            assert json.loads(config.read_bytes())["server"]["port"]==port
            assert json.loads(pid_path.read_text())["pid"]==second.pid
            print("Baseline duplicate server reproduced: second writer changed shared config and PID",flush=True)
    finally:
        if second.poll() is None:
            second.kill()
            second.wait(5)
        second.stderr.close()
    # A killed process must not leave a permanently blocking stale lock.
    server.process.kill();server.process.wait(8)
    server.start()
    assert json.loads(pid_path.read_text())["pid"]==server.process.pid
    assert httpx2.get(server.base+"/healthz",timeout=5).json()["ok"]
    print("Restart after killed owner PASS: operating-system lock released",flush=True)


async def result(client,url,headers,rid,name,args):
    response=await client.post(url,headers=headers,json={
        "jsonrpc":"2.0","id":rid,"method":"tools/call",
        "params":{"name":name,"arguments":args}})
    assert response.status_code==200,response.text
    return parse_sse_json(response)["result"]


async def concurrent_fixture(server):
    root=server.root
    shared=root/"shared.txt"
    shared.write_bytes(b"initial\n")
    url=server.base+"/wjk"
    replies=[]
    gate=anyio.Event()
    ready=0
    async def worker(i):
        nonlocal ready
        async with httpx2.AsyncClient(timeout=30) as client:
            headers=await initialize(client,url)
            try:
                before=await rpc(client,url,headers,2,"read_text_files",{
                    "requests":[{"path":str(shared),"file_hash":True}]})
                assert before["results"][0]["file_sha256"]==hashlib.sha256(b"initial\n").hexdigest()
                ready+=1
                if ready==8:gate.set()
                await gate.wait()
                args={"patch":f"*** Begin Patch\n*** Update File: {shared}\n@@\n-initial\n+winner-{i}\n*** End Patch",
                      "strict_context":True,"request_id":f"collision-{i:03}"}
                r=await result(client,url,headers,3,"apply_patch",args)
                replies.append((i,r,args))
                # Mutate separate files and interleave real reads/searches
                # from each independent MCP session.
                path=root/f"worker-{i}.txt"
                for n in range(12):
                    body=f"fixture-{i}-{n}"
                    patch=(f"*** Begin Patch\n*** Add File: {path}\n+{body}\n*** End Patch" if n==0 else
                           f"*** Begin Patch\n*** Update File: {path}\n@@\n-fixture-{i}-{n-1}\n+{body}\n*** End Patch")
                    await rpc(client,url,headers,4+n*3,"apply_patch",{
                        "patch":patch,"strict_context":True,"request_id":f"independent-{i}-{n}"})
                    read=await rpc(client,url,headers,5+n*3,"read_text_files",{
                        "requests":[{"path":str(path),"file_hash":True}]})
                    assert read["results"][0]["file_sha256"]==hashlib.sha256((body+"\n").encode()).hexdigest()
                    search=await rpc(client,url,headers,6+n*3,"search_files",{
                        "query":body,"path":str(path),"max_results":3})
                    assert search["count"]==1,search
            finally:
                assert (await client.delete(url,headers=headers)).status_code==200
    async with anyio.create_task_group() as group:
        for i in range(8):group.start_soon(worker,i)
    accepted=[r for r in replies if not r[1].get("isError")]
    assert len(accepted)==1,replies
    winner,receipt,args=accepted[0]
    assert shared.read_bytes()==f"winner-{winner}\n".encode()
    for i in range(8):
        assert (root/f"worker-{i}.txt").read_bytes()==f"fixture-{i}-11\n".encode()
    # Verify durable successful receipt is not re-executed across a hard
    # restart. This is a completed mutation, not an automatic replay of a
    # pending side effect.
    server.process.kill();await anyio.to_thread.run_sync(server.process.wait,8)
    server.start()
    async with httpx2.AsyncClient(timeout=15) as client:
        h=await initialize(client,url)
        replay=await rpc(client,url,h,2,"apply_patch",args)
        assert replay["mutation_receipt"]["replayed"] is True,replay
        assert shared.read_bytes()==f"winner-{winner}\n".encode()
        assert (await client.delete(url,headers=h)).status_code==200
    print(json.dumps({"concurrent_sessions":8,"same_file_attempts":8,
                      "accepted":1,"conflicts":7,"independent_mutations":96,
                      "reads":96,"searches":96,"receipt_after_crash":"PASS",
                      "content_integrity":"PASS"}),flush=True)


async def locked_destination(server):
    source=server.root/"source.bin";destination=server.root/"destination.bin"
    source.write_bytes(b"new data"*131072)
    destination.write_bytes(b"original data")
    before=hash_file(destination)
    kernel=ctypes.WinDLL("kernel32",use_last_error=True)
    kernel.CreateFileW.argtypes=[wintypes.LPCWSTR,wintypes.DWORD,wintypes.DWORD,
        wintypes.LPVOID,wintypes.DWORD,wintypes.DWORD,wintypes.HANDLE]
    kernel.CreateFileW.restype=wintypes.HANDLE
    kernel.CloseHandle.argtypes=[wintypes.HANDLE]
    # Read sharing only, deliberately deny rename/delete while the
    # destination is open, without touching any non-fixture files.
    handle=kernel.CreateFileW(str(destination),0x80000000,1,None,3,0,None)
    assert handle not in (None,ctypes.c_void_p(-1).value),ctypes.get_last_error()
    url=server.base+"/wjk"
    async with httpx2.AsyncClient(timeout=45) as client:
        headers=await initialize(client,url)
        try:
            args={"operation":"copy","path":str(source),"destination":str(destination),"overwrite":True}
            try:
                r=await result(client,url,headers,2,"path_operation",args)
                assert r.get("isError"),r
                assert hash_file(destination)==before
                assert source.exists()
            finally:
                kernel.CloseHandle(handle)
            # A failed publication with all original identities preserved
            # must not block the next valid operation.
            after=await rpc(client,url,headers,3,"path_operation",args)
            assert after["copied"] and hash_file(source)==hash_file(destination),after
            print("Locked destination PASS: original bytes preserved; retry succeeds after handle release",flush=True)
        finally:
            assert (await client.delete(url,headers=headers)).status_code==200


async def retention_fixture(server):
    folder=server.data/"tool-output"
    folder.mkdir(exist_ok=True)
    url=server.base+"/wjk"
    async with httpx2.AsyncClient(timeout=20) as client:
        headers=await initialize(client,url)
        job=None
        try:
            job=await rpc(client,url,headers,2,"exec_command",{
                "command":"[Console]::Write('x'*240000); Start-Sleep -Seconds 100",
                "cwd":str(server.root),"background":True,"max_runtime_seconds":120})
            rid=3
            artifact=None
            with anyio.fail_after(15):
                while artifact is None:
                    row=await rpc(client,url,headers,rid,"process_control",{
                        "action":"status","process_id":job["process_id"],"tail_chars":1000})
                    rid+=1
                    if row.get("output_artifact_path"):
                        artifact=Path(row["output_artifact_path"])
                    else:await anyio.sleep(.1)
            assert artifact.parent==folder and artifact.is_file()
            for _ in range(150):
                (folder/f"{uuid.uuid4().hex}-stdout.log").write_bytes(b"old fixture")
            note=folder/"user-notes.log";note.write_bytes(b"preserve")
            start=time.monotonic()
            with anyio.fail_after(75):
                while len(list(folder.glob("*.log")))>130:
                    assert artifact.is_file() and note.read_bytes()==b"preserve"
                    await anyio.sleep(.5)
            row=await rpc(client,url,headers,rid,"process_control",{
                "action":"status","process_id":job["process_id"],"tail_chars":1000})
            rid+=1
            assert row["status"]=="running" and Path(row["output_artifact_path"])==artifact
            assert artifact.read_bytes()==b"x"*240000
            assert note.read_bytes()==b"preserve"
            stopped=await rpc(client,url,headers,rid,"process_control",{
                "action":"stop","process_id":job["process_id"]});rid+=1
            assert stopped["status"]=="stopped"
            row=await rpc(client,url,headers,rid,"process_control",{
                "action":"status","process_id":job["process_id"],"tail_chars":1000})
            assert Path(row["output_artifact_path"])==artifact
            print(json.dumps({"periodic_retention":"PASS","elapsed_seconds":round(time.monotonic()-start,3),
                "managed_unreferenced_remaining":len(list(folder.glob("*.log")))-2,
                "active_output_preserved":True,"unrelated_file_preserved":True,
                "finished_output_retrievable":True}),flush=True)
        finally:
            if job is not None:
                await rpc(client,url,headers,9999,"process_control",{"action":"stop","process_id":job["process_id"]})
            assert (await client.delete(url,headers=headers)).status_code==200


async def main(exe,baseline,retention):
    with tempfile.TemporaryDirectory(prefix="webjk-long-operation-") as tmp:
        root=Path(tmp)
        if retention:
            with Server(exe,root/"retention") as server:
                await retention_fixture(server)
            return
        with Server(exe,root/"duplicate") as server:
            await anyio.to_thread.run_sync(duplicate_fixture,server,not baseline)
        if not baseline:
            with Server(exe,root/"concurrent") as server:
                await concurrent_fixture(server)
            with Server(exe,root/"locked") as server:
                await locked_destination(server)


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("exe",type=Path)
    parser.add_argument("--baseline",action="store_true")
    parser.add_argument("--retention",action="store_true")
    args=parser.parse_args()
    anyio.run(main,args.exe.resolve(),args.baseline,args.retention)
