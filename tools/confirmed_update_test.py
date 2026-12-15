"""Actual idle-restart policy regression on disposable servers only."""
from pathlib import Path
import sys, tempfile, json
import anyio, httpx2
sys.path.insert(0,str(Path.cwd()/"tools"))
from rust_compat_test import Server,parse_sse_json
from stability_test import initialize,rpc

async def main(exe):
    with tempfile.TemporaryDirectory(prefix="webjk-confirmed-restart-") as temp:
        with Server(exe,Path(temp)/"fixture") as server:
            async with httpx2.AsyncClient(timeout=20) as client:
                base=server.base
                url=base+"/wjk"
                stop=base+f"/admin/shutdown?idle=1&pid={server.process.pid}"
                approved=stop+"&allow_idle_sessions=1"
                h=await initialize(client,url)
                detached=await initialize(client,url)
                async with client.stream("GET",url,headers=h) as stream:
                    assert stream.status_code==200
                    health=(await client.get(base+"/healthz")).json()
                    assert health["idle_session_restart_supported"] is True
                    assert health["mcp_session_records"]==2
                    assert (await client.post(stop)).status_code==409
                    assert (await client.post(base+"/admin/shutdown?idle=1&allow_idle_sessions=1")).status_code==409
                    assert (await client.post(stop+"0&allow_idle_sessions=1")).status_code==409
                    # A confirmed restart must not interrupt an actual call.
                    marker=server.root/"started.txt"
                    command=f"[IO.File]::WriteAllText('{marker}','started'); Start-Sleep -Seconds 3; Write-Output 'completed'"
                    async with client.stream("POST",url,headers=detached,json={"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"exec_command","arguments":{"command":command,"cwd":str(server.root),"timeout_seconds":10}}}) as work:
                        assert work.status_code==200
                        with anyio.fail_after(6):
                            while not marker.exists(): await anyio.sleep(.025)
                        assert (await client.post(approved)).status_code==409
                        response=await work.aread()
                        assert b"completed" in response,response
                    # A handed-off background job is protected as well.
                    job=await rpc(client,url,detached,3,"exec_command",{"command":"Start-Sleep -Seconds 15","cwd":str(server.root),"background":True,"max_runtime_seconds":30})
                    try:
                        assert (await client.post(approved)).status_code==409
                    finally:
                        await rpc(client,url,detached,4,"process_control",{"action":"stop","process_id":job["process_id"]})
                    # Both existing clients still work after all refusals.
                    for hdr in (h,detached):
                        ping=await client.post(url,headers=hdr,json={"jsonrpc":"2.0","id":5,"method":"ping"})
                        assert parse_sse_json(ping)["id"]==5
                    assert (await client.post(stop)).status_code==409
                    assert (await client.post(approved)).status_code==200
                await anyio.to_thread.run_sync(server.process.wait,15)
                assert server.process.returncode==0
                print(json.dumps({"default_idle_protection":"PASS","explicit_live_and_detached_idle_restart":"PASS","active_call_guard":"PASS","background_job_guard":"PASS","pid_guard":"PASS","graceful_exit":"PASS"}),flush=True)

anyio.run(main,Path(sys.argv[1]).resolve())
