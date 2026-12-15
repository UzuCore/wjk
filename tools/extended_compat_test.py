"""Isolated end-to-end tests for the extended tool surface."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import anyio
import httpx2
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client
from rust_compat_test import Server, parse_sse_json


async def call(session, name, args, *, error=False):
    result = await session.call_tool(name, args)
    if error:
        assert result.is_error, (name, result)
        return result
    assert not result.is_error, (name, result)
    assert result.structured_content is not None, result
    return result.structured_content


def office(path, parts):
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("[Content_Types].xml", "<Types/>")
        for name, text in parts.items():
            archive.writestr(name, text)


async def exercise_documents_and_plans(server):
    root = server.root
    docx = root / "fixture.docx"
    pptx = root / "fixture.pptx"
    xlsx = root / "fixture.xlsx"
    office(docx, {"word/document.xml": "<document><body><p><r><t>First 한글🙂</t></r></p><p><r><t>Second</t></r></p></body></document>"})
    office(pptx, {"ppt/presentation.xml":"<presentation/>", "ppt/slides/slide2.xml": "<sld><p><r><t>Slide two</t></r></p></sld>", "ppt/slides/slide1.xml": "<sld><p><r><t>Slide one</t></r></p></sld>"})
    office(xlsx, {"xl/workbook.xml": '<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Budget" r:id="rId1"/></sheets></workbook>', "xl/_rels/workbook.xml.rels": '<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>', "xl/sharedStrings.xml": "<sst><si><t>Revenue</t></si></sst>", "xl/worksheets/sheet1.xml": '<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><f>1+2</f><v>3</v></c></row></sheetData></worksheet>'})
    bad = root / "bad.docx"
    office(bad, {"word/document.xml": '<!DOCTYPE x [<!ENTITY y SYSTEM "file:///missing">]><document><body><p><t>&y;</t></p></body></document>'})
    before = {p: hashlib.sha256(p.read_bytes()).hexdigest() for p in (docx, pptx, xlsx, bad)}
    async with streamable_http_client(server.base+"/wjk") as (r,w):
        async with ClientSession(r,w) as session:
            await session.initialize()
            args = {"action":"create","path":str(root),"title":"Extended fixture","steps":["Inspect","Verify"],"request_id":"durable-fixture"}
            plan = await call(session,"task_plan",args)
            pid = plan["plan_id"]
            replay = await call(session,"task_plan",args)
            assert replay["plan_id"]==pid and replay["replayed"]
            await call(session,"task_plan",dict(args,title="Different"),error=True)
            plan=await call(session,"task_plan",{"action":"update","plan_id":pid,"expected_revision":1,"step_index":0,"step_state":"running"})
            await call(session,"task_plan",{"action":"update","plan_id":pid,"expected_revision":1,"step_index":0,"step_state":"done"},error=True)
            plan=await call(session,"task_plan",{"action":"checkpoint","plan_id":pid,"expected_revision":2,"note":"Checkpoint survives restart"})
            assert plan["revision"]==3 and plan["checkpoints"][-1]["note"]=="Checkpoint survives restart"
            assert not (await call(session,"desktop_control",{"action":"status"}))["enabled"]
            assert not (await call(session,"browser_control",{"action":"status"}))["enabled"]
            await call(session,"desktop_control",{"action":"list"},error=True)
            await call(session,"browser_control",{"action":"launch","confirm":True},error=True)
            row=await call(session,"inspect_document",{"path":str(docx),"max_units":1})
            assert row["units"][0]["text"]=="First 한글🙂" and row["next_cursor"]==1
            assert row["file_sha256"]==before[docx]
            second=await call(session,"inspect_document",{"path":str(docx),"cursor":1,"expected_sha256":row["file_sha256"]})
            assert second["units"][0]["text"]=="Second" and second["next_cursor"] is None
            await call(session,"inspect_document",{"path":str(docx),"cursor":1,"expected_sha256":"0"*64},error=True)
            slides=await call(session,"inspect_document",{"path":str(pptx)})
            assert [x["text"] for x in slides["units"]]==["Slide one","Slide two"],slides
            sheet=await call(session,"inspect_document",{"path":str(xlsx)})
            rendered=json.dumps(sheet,ensure_ascii=False)
            assert "Revenue" in rendered and "Budget" in rendered and "3" in rendered and not sheet["macros_or_formulas_executed"],sheet
            await call(session,"inspect_document",{"path":str(bad)},error=True)
            mixed=await call(session,"read_text_files",{"requests":[{"kind":"document","path":str(docx),"document_max_units":1},{"kind":"document","path":str(xlsx)}],"max_total_chars":16000})
            assert mixed["succeeded"]==2 and mixed["results"][0]["result"]["next_cursor"]==1,mixed
            source=root/"ordinary.bin"; destination=root/"ordinary-copy.bin"
            source.write_bytes(b"WebJK verified copy"*5000)
            copied=await call(session,"resumable_copy",{"action":"start","path":str(source),"destination":str(destination),"confirm":True})
            assert copied["copied"] and source.read_bytes()==destination.read_bytes(),copied
            await call(session,"resumable_copy",{"action":"start","path":str(source),"destination":str(destination),"confirm":True},error=True)
            assert not (await call(session,"resumable_copy",{"action":"status"}))["pending"]
            assert all(hashlib.sha256(p.read_bytes()).hexdigest()==digest for p,digest in before.items())
    assert server.process is not None
    server.process.terminate();server.process.wait(8);server.start()
    async with streamable_http_client(server.base+"/wjk") as (r,w):
        async with ClientSession(r,w) as session:
            await session.initialize()
            plan=await call(session,"task_plan",{"action":"get","plan_id":pid})
            assert plan["revision"]==3 and plan["steps"][0]["state"]=="running"
            assert plan["checkpoints"][-1]["note"]=="Checkpoint survives restart" and not plan["execution_automatic"]
            listed=await call(session,"task_plan",{"action":"list","path":str(root)})
            assert any(p["plan_id"]==pid for p in listed["plans"])
    print(f"Extended {server.mode} PASS: durable revision/restart, OOXML/Unicode/pagination/mixed read/DTD refusal, ordinary copy and overwrite refusal, opt-in disabled",flush=True)


async def exercise_resume_after_crash(server):
    source=server.root/"large.bin";destination=server.root/"destination.bin"
    block=bytes(range(256))*4096
    size=384*1024*1024
    digest=hashlib.sha256()
    with source.open("wb") as f:
        for _ in range(size//len(block)):
            f.write(block);digest.update(block)
    expected=digest.hexdigest()
    headers={"Accept":"application/json, text/event-stream"}
    async with httpx2.AsyncClient(timeout=120) as http:
        initialized=await http.post(server.base+"/wjk",headers=headers,json={"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"resume-test","version":"1"}}})
        headers.update({"Mcp-Session-Id":initialized.headers["mcp-session-id"],"Mcp-Protocol-Version":"2025-06-18"})
        assert (await http.post(server.base+"/wjk",headers=headers,json={"jsonrpc":"2.0","method":"notifications/initialized"})).status_code==202
        async def rpc(i,action,**kwargs):
            response=await http.post(server.base+"/wjk",headers=headers,json={"jsonrpc":"2.0","id":i,"method":"tools/call","params":{"name":"resumable_copy","arguments":{"action":action,**kwargs}}})
            assert response.status_code==200,response.text
            return parse_sse_json(response)["result"]["structuredContent"]
        outcome={}
        async def start():
            try:
                outcome["result"]=await rpc(2,"start",path=str(source),destination=str(destination),confirm=True)
            except Exception as exc:
                outcome["disconnect"]=type(exc).__name__
        async with anyio.create_task_group() as group:
            group.start_soon(start)
            deadline=anyio.current_time()+45
            rid=3
            while True:
                status=await rpc(rid,"status");rid+=1
                record=status.get("record",{})
                checkpoint=record.get("resume",{}).get("checkpoint_bytes",0)
                if status["active"] and record.get("resumable") and 0<checkpoint<size:
                    break
                assert "result" not in outcome and anyio.current_time()<deadline,(status,outcome)
                await anyio.sleep(.005)
            assert server.process is not None
            server.process.kill();await anyio.to_thread.run_sync(server.process.wait,8)
    assert "disconnect" in outcome and not destination.exists(),outcome
    recovery_id=record["recovery_id"]
    staged=Path(record["stage_path"])/"payload"
    assert staged.stat().st_size>=checkpoint
    server.start()
    async with streamable_http_client(server.base+"/wjk") as (r,w):
        async with ClientSession(r,w) as session:
            await session.initialize()
            status=await call(session,"resumable_copy",{"action":"status"})
            assert not status["active"] and status["record"]["recovery_id"]==recovery_id,status
            result=await call(session,"resumable_copy",{"action":"resume","recovery_id":recovery_id,"confirm":True})
            assert result["copied"] and result["reused_prefix_bytes"]>=checkpoint,result
            assert not (await call(session,"resumable_copy",{"action":"status"}))["pending"]
    for path in (source,destination):
        with path.open("rb") as f:
            assert hashlib.file_digest(f,"sha256").hexdigest()==expected
    assert not staged.exists()
    print(f"Real crash resume PASS: source={size} bytes checkpoint={checkpoint} reused={result['reused_prefix_bytes']} SHA256={expected}",flush=True)


class Page(BaseHTTPRequestHandler):
    def do_GET(self):
        body=b'''<!doctype html><meta charset="utf-8"><title>Isolated fixture</title>
<h1>Browser fixture</h1>
<label for="entry">First field</label><input id="entry" class="ordinary">
<label for="second">Second field</label><input id="second" class="ordinary" value="initial">
<label for="password">Password</label><input id="password" type="password" value="FIXTURE_PASSWORD_SENTINEL">
<input id="otp" autocomplete="one-time-code" value="FIXTURE_OTP_SENTINEL">
<button id="apply" onclick="document.getElementById('out').textContent=document.getElementById('entry').value+' / '+document.getElementById('second').value">Apply</button>
<div id="out"></div><div id="later" style="display:none">Delayed fixture marker</div>
<button id="delay" onclick="setTimeout(()=>document.getElementById('later').style.display='block',300)">Delay</button>
'''
        try:
            self.send_response(200);self.send_header("Content-Type","text/html; charset=utf-8");self.send_header("Content-Length",str(len(body)));self.end_headers();self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass
    def log_message(self,*args):
        pass


async def exercise_browser(server, requested_engine=None):
    http=ThreadingHTTPServer(("127.0.0.1",0),Page)
    thread=threading.Thread(target=http.serve_forever,daemon=True);thread.start()
    try:
        async with streamable_http_client(server.base+"/wjk") as (r,w):
            async with ClientSession(r,w) as session:
                await session.initialize()
                status=await call(session,"browser_control",{"action":"status"})
                assert status["enabled"] and not status["sessions"]
                engine=requested_engine or ("chrome" if status["chrome_available"] else "edge")
                if not (status["chrome_available"] or status["edge_available"]):
                    print("Browser SKIP: Chrome/Edge not installed",flush=True);return
                if not status[engine+"_available"]:
                    print(f"Browser SKIP: {engine} not installed",flush=True);return
                await call(session,"browser_control",{"action":"launch","engine":engine},error=True)
                launched=await call(session,"browser_control",{"action":"launch","engine":engine,"headless":True,"confirm":True})
                bid=launched["browser_id"]
                try:
                    base={"browser_id":bid}
                    tabs=await call(session,"browser_control",dict(base,action="list_tabs"))
                    tab=tabs["tabs"][0]["tab_id"]
                    target=dict(base,tab_id=tab)
                    await call(session,"browser_control",dict(target,action="navigate",url="file:///C:/missing",confirm=True),error=True)
                    url=f"http://127.0.0.1:{http.server_port}/"
                    await call(session,"browser_control",dict(target,action="navigate",url=url,confirm=True))
                    deadline=anyio.current_time()+12
                    while True:
                        page=await call(session,"browser_control",dict(target,action="snapshot"))
                        if "Browser fixture" in page["text"] and page["ready"]=="complete":break
                        assert anyio.current_time()<deadline,page
                        await anyio.sleep(.1)
                    ready=await call(session,"browser_control",dict(target,action="wait",condition="ready",timeout_ms=2000))
                    assert ready["matched"] and not ready["timed_out"],ready
                    tree=await call(session,"browser_control",dict(target,action="ax_tree",max_nodes=128,max_depth=8))
                    assert tree["values_omitted"] and tree["ids_snapshot_only"]
                    assert any(n["name"]=="Browser fixture" for n in tree["nodes"]),tree
                    assert "FIXTURE_PASSWORD_SENTINEL" not in json.dumps(tree) and "FIXTURE_OTP_SENTINEL" not in json.dumps(tree)
                    assert all("value" not in n for n in tree["nodes"])
                    batch=dict(target,action="fill_fields",expected_url=url,confirm=True)
                    await call(session,"browser_control",dict(batch,fields=[{"selector":"#entry","text":"must-not-type"},{"selector":"#password","text":"reject"}]),error=True)
                    await call(session,"browser_control",dict(batch,fields=[{"selector":"#entry","text":"must-not-type"},{"selector":"#otp","text":"reject"}]),error=True)
                    await call(session,"browser_control",dict(batch,fields=[{"selector":".ordinary","text":"ambiguous"}]),error=True)
                    await call(session,"browser_control",dict(batch,fields=[{"selector":"#entry","text":"duplicate"},{"selector":"input#entry","text":"duplicate alias"}]),error=True)
                    await call(session,"browser_control",dict(batch,expected_url=url+"wrong",fields=[{"selector":"#entry","text":"wrong URL"}]),error=True)
                    await call(session,"browser_control",dict(target,action="click",selector="#apply",confirm=True))
                    page=await call(session,"browser_control",dict(target,action="snapshot"))
                    assert "must-not-type" not in page["text"] and "/ initial" in page["text"],page
                    fields=[{"selector":"#entry","text":"한글 fixture"},{"selector":"#second","text":"replaced","replace":True}]
                    await call(session,"browser_control",dict(batch,confirm=False,fields=fields),error=True)
                    filled=await call(session,"browser_control",dict(batch,fields=fields))
                    assert filled["all_completed"] and filled["completed"]==2 and not filled["submit_requested"],filled
                    await call(session,"browser_control",dict(target,action="click",selector="#apply",confirm=True))
                    page=await call(session,"browser_control",dict(target,action="snapshot"))
                    assert "한글 fixture / replaced" in page["text"],page
                    hidden=await call(session,"browser_control",dict(target,action="wait",condition="selector_hidden",selector="#later",timeout_ms=1000))
                    assert hidden["matched"],hidden
                    timed=await call(session,"browser_control",dict(target,action="wait",condition="selector_visible",selector="#missing",timeout_ms=300))
                    assert timed["timed_out"] and not timed["matched"],timed
                    await call(session,"browser_control",dict(target,action="click",selector="#delay",confirm=True))
                    delayed=await call(session,"browser_control",dict(target,action="wait",condition="selector_visible",selector="#later",timeout_ms=2000))
                    assert delayed["matched"],delayed
                    marker=await call(session,"browser_control",dict(target,action="wait",condition="text_contains",text="Delayed fixture marker",timeout_ms=2000))
                    assert marker["matched"],marker
                    image=server.root/f"{engine}-capture.png"
                    capture=dict(target,action="capture",output_path=str(image))
                    await call(session,"browser_control",capture,error=True)
                    assert not image.exists()
                    saved=await call(session,"browser_control",dict(capture,confirm=True))
                    raw=image.read_bytes()
                    assert raw[:8]==b"\x89PNG\r\n\x1a\n" and saved["sha256"]==hashlib.sha256(raw).hexdigest()
                    assert int.from_bytes(raw[16:20],"big")==saved["width"] and int.from_bytes(raw[20:24],"big")==saved["height"]
                    await call(session,"browser_control",dict(capture,confirm=True),error=True)
                    assert image.read_bytes()==raw
                    await call(session,"browser_control",dict(capture,confirm=True,output_path=str(server.root/"missing"/"new.png")),error=True)
                    new=await call(session,"browser_control",dict(base,action="new_tab",url="about:blank",confirm=True))
                    assert (await call(session,"browser_control",dict(base,action="close_tab",tab_id=new["tab_id"],confirm=True)))["closed"]
                finally:
                    closed=await call(session,"browser_control",{"action":"close","browser_id":bid,"confirm":True})
                    assert closed["closed"],closed
                assert not (await call(session,"browser_control",{"action":"status"}))["sessions"]
                print(f"Real {engine} isolated CDP PASS: AX value redaction, wait/timeout/dynamic element, validated multi-input and rejection, Unicode replace, PNG {saved['width']}x{saved['height']} {saved['bytes']} bytes/SHA256/no-overwrite, tabs, profile cleanup={closed['profile_removed']}",flush=True)
    finally:
        http.shutdown();http.server_close();thread.join(3)


async def exercise_desktop(server):
    # Only our disposable non-activating WinForms fixture; never send input
    # to the user's desktop or focus an existing application.
    script=server.root/"window.ps1"
    script.write_text('''Add-Type -AssemblyName System.Windows.Forms
Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing -TypeDefinition @"
using System.Windows.Forms;
public class FixtureForm : Form { protected override bool ShowWithoutActivation { get { return true; } } }
"@
$f=New-Object FixtureForm
$f.Text='WebJK isolated window fixture'; $f.ShowInTaskbar=$false
$f.StartPosition='Manual'; $f.Location=New-Object Drawing.Point(-2000,-2000)
$f.Size=New-Object Drawing.Size(320,200)
$f.BackColor=[Drawing.Color]::White
$label=New-Object System.Windows.Forms.Label
$label.Text='Fixture label'; $label.Location=New-Object Drawing.Point(12,12); $label.AutoSize=$true
$button=New-Object System.Windows.Forms.Button
$button.Text='Fixture button'; $button.AccessibleName='Fixture button'; $button.Location=New-Object Drawing.Point(12,44)
$password=New-Object System.Windows.Forms.TextBox
$password.UseSystemPasswordChar=$true; $password.Text='FIXTURE_SECRET_PASSWORD'; $password.Location=New-Object Drawing.Point(12,82)
$f.Controls.Add($label); $f.Controls.Add($button); $f.Controls.Add($password)
[System.Windows.Forms.Application]::Run($f)
''',encoding="utf-8")
    proc=subprocess.Popen(["powershell.exe","-NoProfile","-STA","-File",str(script)],creationflags=subprocess.CREATE_NO_WINDOW,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    try:
        async with streamable_http_client(server.base+"/wjk") as (r,w):
            async with ClientSession(r,w) as session:
                await session.initialize()
                assert (await call(session,"desktop_control",{"action":"status"}))["enabled"]
                deadline=anyio.current_time()+12
                while True:
                    listing=await call(session,"desktop_control",{"action":"list","pid":proc.pid})
                    windows=listing["windows"]
                    if windows:break
                    if proc.poll() is not None or anyio.current_time()>=deadline:
                        print("Desktop SKIP: isolated WinForms fixture not visible in server desktop",flush=True);return
                    await anyio.sleep(.15)
                token=next(w["window_token"] for w in windows if w["title"]=="WebJK isolated window fixture")
                target={"window_token":token}
                row=await call(session,"desktop_control",dict(target,action="inspect"))
                assert row["pid"]==proc.pid,row
                assert row["dpi"]>0 and row["client_origin"] is not None,row
                displays=await call(session,"desktop_control",{"action":"monitors"})
                assert displays["monitors"] and any(m["primary"] for m in displays["monitors"]),displays
                wait=await call(session,"desktop_control",dict(target,action="wait",condition="title_contains",title_contains="isolated window",timeout_ms=1000))
                assert wait["matched"],wait
                timed=await call(session,"desktop_control",dict(target,action="wait",condition="title_contains",title_contains="not present",timeout_ms=300))
                assert timed["timed_out"] and not timed["matched"],timed
                tree=await call(session,"desktop_control",dict(target,action="uia_tree",max_nodes=64,max_depth=8,timeout_ms=10000))
                assert tree["values_omitted"] and tree["indices_snapshot_only"] and any(n["name"]=="Fixture button" for n in tree["nodes"]),tree
                assert "FIXTURE_SECRET_PASSWORD" not in json.dumps(tree)
                image=server.root/"window-capture.bmp"
                capture=dict(target,action="capture",output_path=str(image),timeout_ms=10000)
                await call(session,"desktop_control",capture,error=True)
                assert not image.exists()
                saved=await call(session,"desktop_control",dict(capture,confirm=True))
                raw=image.read_bytes()
                assert raw[:2]==b"BM" and saved["sha256"]==hashlib.sha256(raw).hexdigest(),saved
                assert saved["width"]==int.from_bytes(raw[18:22],"little",signed=True)
                assert saved["height"]==abs(int.from_bytes(raw[22:26],"little",signed=True))
                assert len(raw)==54+saved["width"]*saved["height"]*4 and any(raw[54:]),saved
                await call(session,"desktop_control",dict(capture,confirm=True),error=True)
                assert image.read_bytes()==raw
                # The fixture is never activated; all actual input must be
                # rejected. No cursor movement or keystrokes are sent to the user.
                if not row["foreground"]:
                    for action,opts in [("click",{"x":5,"y":5,"button":"right"}),("scroll",{"x":5,"y":5,"notches":1}),("drag",{"x":5,"y":5,"end_x":15,"end_y":15}),("mouse_move",{"x":5,"y":5})]:
                        await call(session,"desktop_control",dict(target,action=action,confirm=True,**opts),error=True)
                await call(session,"desktop_control",dict(target,action="move_resize",x=-2100,y=-2100,width=360,height=240),error=True)
                await call(session,"desktop_control",dict(target,action="move_resize",x=-2100,y=-2100,width=360,height=240,confirm=True))
                await anyio.sleep(.2)
                row=await call(session,"desktop_control",dict(target,action="inspect"))
                assert row["rect"]["width"]==360 and row["rect"]["height"]==240,row
                async def close_fixture():
                    await anyio.sleep(.3)
                    proc.terminate()
                    await anyio.to_thread.run_sync(proc.wait,5)
                async with anyio.create_task_group() as group:
                    group.start_soon(close_fixture)
                    closed=await call(session,"desktop_control",dict(target,action="wait",condition="closed",timeout_ms=3000))
                    assert closed["matched"],closed
                # The original logical target is already gone before this
                # second call. A close wait must still succeed, never
                # require a live HWND and report an InvalidInput error.
                already=await call(session,"desktop_control",dict(target,action="wait",condition="closed",timeout_ms=300))
                assert already["matched"] and already["closed"],already
                await call(session,"desktop_control",{"action":"wait","condition":"closed","window_token":"bad-token"},error=True)
                await call(session,"desktop_control",dict(target,action="inspect"),error=True)
                print(f"Real Win32 fixture PASS: UIA {len(tree['nodes'])} nodes/password omission, monitor/DPI, wait/timeout/closed, BMP {saved['width']}x{saved['height']} SHA256/no-overwrite, no-activation resize, confirmation and foreground gates, stale refusal; no desktop input sent",flush=True)
    finally:
        if proc.poll() is None:proc.terminate();proc.wait(5)


async def run(executable, suite):
    with tempfile.TemporaryDirectory(prefix="webjk-extended-") as tmp:
        root=Path(tmp)
        if suite in ("all","documents"):
            for mode in ("compact","full"):
                with Server(executable,root/mode,mode=mode) as server:
                    await exercise_documents_and_plans(server)
        if suite in ("all","resume"):
            with Server(executable,root/"resume") as server:await exercise_resume_after_crash(server)
        if suite in ("all","browser"):
            with Server(executable,root/"browser",browser_control=True) as server:
                for engine in ("chrome","edge"):
                    await exercise_browser(server,engine)
        if suite in ("all","desktop"):
            with Server(executable,root/"desktop",desktop_control=True) as server:await exercise_desktop(server)


if __name__=="__main__":
    parser=argparse.ArgumentParser();parser.add_argument("executable",type=Path)
    parser.add_argument("--suite",choices=("all","documents","resume","browser","desktop"),default="all")
    args=parser.parse_args();anyio.run(run,args.executable.resolve(),args.suite)
