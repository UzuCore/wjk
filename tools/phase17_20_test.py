"""Disposable real MCP fixtures. No existing Office, registry or clipboard data is edited."""
from __future__ import annotations
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import struct
import tempfile
import time
import uuid
import zipfile
import zlib
import xml.etree.ElementTree as ET

import anyio
import httpx2
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client
from rust_compat_test import Server
from extended_compat_test import call

W="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
S="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
A="http://schemas.openxmlformats.org/drawingml/2006/main"
P="http://schemas.openxmlformats.org/presentationml/2006/main"
R="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
PKG="http://schemas.openxmlformats.org/package/2006/relationships"
CT="http://schemas.openxmlformats.org/package/2006/content-types"
def digest(path):return hashlib.sha256(path.read_bytes()).hexdigest()
def package(path,kind,parts):
    rootpart={"docx":"word/document.xml","xlsx":"xl/workbook.xml","pptx":"ppt/presentation.xml"}[kind]
    main={"docx":"wordprocessingml.document","xlsx":"spreadsheetml.sheet","pptx":"presentationml.presentation"}[kind]
    types=f'<Types xmlns="{CT}"><Default Extension="xml" ContentType="application/xml"/><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/{rootpart}" ContentType="application/vnd.openxmlformats-officedocument.{main}.main+xml"/></Types>'
    rel=f'<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{R}/officeDocument" Target="{rootpart}"/></Relationships>'
    with zipfile.ZipFile(path,"w",zipfile.ZIP_DEFLATED) as f:
        f.comment=b"fixture-zip-comment"
        f.writestr("[Content_Types].xml",types);f.writestr("_rels/.rels",rel)
        for name,value in parts.items():f.writestr(name,value)
def parts_equal(source,dest,changed):
    with zipfile.ZipFile(source) as a,zipfile.ZipFile(dest) as b:
        assert a.namelist()==b.namelist() and a.comment==b.comment
        assert b.testzip() is None
        for name in a.namelist():
            if name!=changed:assert a.read(name)==b.read(name),name
        return ET.fromstring(b.read(changed))
def png(path,w=320,h=200):
    def chunk(kind,payload):return struct.pack(">I",len(payload))+kind+payload+struct.pack(">I",zlib.crc32(kind+payload)&0xffffffff)
    raw=b"".join(b"\0"+bytes([30,100,200])*w for _ in range(h))
    path.write_bytes(b"\x89PNG\r\n\x1a\n"+chunk(b"IHDR",struct.pack(">IIBBBBB",w,h,8,2,0,0,0))+chunk(b"IDAT",zlib.compress(raw))+chunk(b"IEND",b""))
def passive_pdf(path,active=False):
    catalog=b"<< /Type /Catalog /Pages 2 0 R"+(b" /OpenAction << /S /JavaScript /JS (test) >>" if active else b"")+b" >>"
    objs=[catalog,b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 300] /Resources << >> >>",b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>",b"<< /Length 0 >>\nstream\n\nendstream"]
    raw=bytearray(b"%PDF-1.4\n");offsets=[0]
    for i,obj in enumerate(objs,1):
        offsets.append(len(raw));raw.extend(f"{i} 0 obj\n".encode()+obj+b"\nendobj\n")
    xref=len(raw);raw.extend(b"xref\n0 5\n0000000000 65535 f \n")
    for o in offsets[1:]:raw.extend(f"{o:010d} 00000 n \n".encode())
    raw.extend(f"trailer\n<< /Root 1 0 R /Size 5 >>\nstartxref\n{xref}\n%%EOF\n".encode());path.write_bytes(raw)

async def docs_review(server):
    root=server.root
    docx=root/"source.docx";xlsx=root/"source.xlsx";pptx=root/"source.pptx"
    word=f'<w:document xmlns:w="{W}"><w:body><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>First &amp; original</w:t></w:r></w:p><w:sectPr/></w:body></w:document>'
    package(docx,"docx",{"word/document.xml":word,"word/styles.xml":f'<w:styles xmlns:w="{W}"/>'})
    sheet=f'<worksheet xmlns="{S}"><sheetData><row r="1"><c r="A1" t="inlineStr" s="1"><is><t>First</t></is></c><c r="B1" s="1"><v>12</v></c><c r="C1"><f>1+2</f><v>3</v></c></row></sheetData></worksheet>'
    package(xlsx,"xlsx",{"xl/workbook.xml":f'<workbook xmlns="{S}" xmlns:r="{R}"><sheets><sheet name="Budget" sheetId="1" r:id="rId1"/></sheets></workbook>',
        "xl/_rels/workbook.xml.rels":f'<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{R}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>',
        "xl/worksheets/sheet1.xml":sheet,"xl/styles.xml":f'<styleSheet xmlns="{S}"><cellXfs count="2"><xf/><xf numFmtId="2"/></cellXfs></styleSheet>'})
    slide=f'<p:sld xmlns:p="{P}" xmlns:a="{A}"><p:cSld><p:spTree><p:sp><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr b="1"/><a:t>Slide fixture</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>'
    package(pptx,"pptx",{"ppt/presentation.xml":f'<p:presentation xmlns:p="{P}" xmlns:r="{R}"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>',
        "ppt/_rels/presentation.xml.rels":f'<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{R}/slide" Target="slides/slide1.xml"/></Relationships>',
        "ppt/slides/slide1.xml":slide})
    before={p:digest(p) for p in (docx,xlsx,pptx)}
    image=root/"fixture.png";png(image);before[image]=digest(image)
    active=root/"active.pdf";passive_pdf(active,True);before[active]=digest(active)
    project=root/"review-project";project.mkdir()
    source=project/"main.rs";source.write_text("// TODO: fixture\nconst API_KEY: &str = \"fixture\";\n",encoding="utf-8")
    secret=project/".env";secret.write_text("API_KEY=fixture-not-real-secret-value\n",encoding="utf-8")
    (project/"README.md").write_text("# Test\n",encoding="utf-8")
    (project/"target").mkdir();(project/"target"/"excluded.rs").write_text("// TODO exclude\n")
    good=project/".agents"/"skills"/"fixture";good.mkdir(parents=True)
    (good/"SKILL.md").write_text("---\nname: fixture\ndescription: Fixture skill\n---\n# Instructions\n",encoding="utf-8")
    bad=project/"skills"/"broken";bad.mkdir(parents=True);(bad/"SKILL.md").write_text("# Missing header",encoding="utf-8")
    async with streamable_http_client(server.base+"/wjk") as (r,w):
        async with ClientSession(r,w) as session:
            await session.initialize()
            assert len((await session.list_tools()).tools)==(24 if server.mode=="compact" else 43)
            async def operate(**args):return await call(session,"document_operation",dict(confirm=True,**args))
            for path,part,old,new,ns,cell in [
                (docx,"word/document.xml","First & original","한글 & <new>",W,None),
                (xlsx,"xl/worksheets/sheet1.xml","12","123.45",S,"B1"),
                (pptx,"ppt/slides/slide1.xml","Slide fixture","한글 slide",A,None)]:
                output=root/("edited"+path.suffix)
                args=dict(action="office_replace",path=str(path),expected_sha256=before[path],part=part,old_text=old,new_text=new,output_path=str(output))
                if cell:args["cell"]=cell
                await call(session,"document_operation",dict(args,confirm=False),error=True)
                assert not output.exists()
                saved=await operate(**args)
                assert saved["sha256"]==digest(output) and saved["originals_untouched"]
                node=parts_equal(path,output,part)
                assert any(v.text==new for v in node.iter()),node
                if path==xlsx:
                    assert node.find(f".//{{{S}}}c[@r='B1']").attrib["s"]=="1"
                    assert node.find(f".//{{{S}}}f").text=="1+2"
                    await call(session,"document_operation",dict(args,confirm=True,cell="C1",old_text="3",output_path=str(root/"formula.xlsx")),error=True)
                await call(session,"document_operation",dict(args,confirm=True),error=True)
                assert saved["sha256"]==digest(output)
                await call(session,"document_operation",dict(args,confirm=True,expected_sha256="0"*64,output_path=str(root/("stale"+path.suffix))),error=True)
                read=await call(session,"inspect_document",{"path":str(output)})
                assert new in "\n".join(u["text"] for u in read["units"]),read
            inline=root/"inline.xlsx"
            await operate(action="office_replace",path=str(xlsx),expected_sha256=before[xlsx],part="xl/worksheets/sheet1.xml",cell="A1",old_text="First",new_text="한글 inline",output_path=str(inline))
            assert "한글 inline" in "".join(parts_equal(xlsx,inline,"xl/worksheets/sheet1.xml").itertext())
            pdf=root/"created.pdf"
            await operate(action="pdf_create",output_path=str(pdf),text="\n".join(["First page"]+["line"]*51+["Second page"]))
            before[pdf]=digest(pdf)
            info=await call(session,"inspect_document",{"path":str(pdf),"max_units":1})
            assert info["page_count"]==2 and info["next_cursor"]==1 and "First page" in info["units"][0]["text"],info
            second=await call(session,"inspect_document",{"path":str(pdf),"cursor":1,"expected_sha256":before[pdf]})
            assert second["next_cursor"] is None and "Second page" in second["units"][0]["text"],second
            await call(session,"inspect_document",{"path":str(pdf),"cursor":1,"expected_sha256":"0"*64},error=True)
            merged=root/"merged.pdf"
            await operate(action="pdf_pages",output_path=str(merged),sources=[{"path":str(pdf),"expected_sha256":before[pdf],"pages":[2]},{"path":str(pdf),"expected_sha256":before[pdf],"pages":[1]}])
            result=await call(session,"inspect_document",{"path":str(merged)})
            assert result["page_count"]==2 and "Second page" in result["units"][0]["text"] and "First page" in result["units"][1]["text"],result
            await call(session,"document_operation",{"action":"pdf_pages","output_path":str(root/"rejected.pdf"),"confirm":True,"sources":[{"path":str(active),"expected_sha256":before[active]}]},error=True)
            assert not (root/"rejected.pdf").exists()
            meta=await call(session,"inspect_document",{"path":str(image)})
            assert meta["image"]["width"]==320 and meta["image"]["height"]==200,meta
            preview=root/"preview.png";thumb=await operate(action="image_preview",path=str(image),expected_sha256=before[image],output_path=str(preview),max_side=64)
            assert thumb["details"]["width"]==64 and thumb["details"]["height"]==40 and preview.read_bytes()[:8]==b"\x89PNG\r\n\x1a\n"
            assert all(digest(p)==h for p,h in before.items())
            review=await call(session,"project_review",{"path":str(project)})
            assert review["read_only"] and review["secret_values_omitted"] and review["scanned_files"]>=3
            assert any(f["rule"]=="todo" for f in review["findings"]) and any(f["rule"]=="credential_assignment_candidate" for f in review["findings"]),review
            assert "fixture-not-real-secret-value" not in json.dumps(review) and "excluded.rs" not in json.dumps(review)
            previous=review["snapshot_sha256"];stat=source.stat()
            cached=await call(session,"project_review",{"path":str(project)})
            assert cached["snapshot_sha256"]==previous and cached["cache_hits"]==cached["scanned_files"] and cached["files_reparsed"]==0,cached
            source.write_text(source.read_text().replace("TODO","HACK"),encoding="utf-8");os.utime(source,ns=(stat.st_atime_ns,stat.st_mtime_ns))
            changed=await call(session,"project_review",{"path":str(project)})
            assert changed["snapshot_sha256"]!=previous
            assert changed["files_reparsed"]==1 and changed["cache_hits"]==changed["scanned_files"]-1,changed
            skills=await call(session,"project_review",{"action":"skills","path":str(project)})
            assert sorted(s["basic_header_valid"] for s in skills["skills"])==[False,True],skills
            batch=await call(session,"read_text_files",{"requests":[{"kind":"review","path":str(project)},{"kind":"document","path":str(pdf),"document_max_units":1}],"max_total_chars":20000})
            assert batch["succeeded"]==2,batch
            report=await call(session,"project_review",{"action":"diagnostics"})
            assert report["sensitive_fields_omitted"] and not report["external_tunnel_verified"]
            output=root/"report.json";await operate(action="diagnostic_export",output_path=str(output))
            raw=output.read_text(encoding="utf-8")
            assert json.loads(raw)["metrics"]["tool_count"]==(24 if server.mode=="compact" else 43)
            assert "owner_token" not in raw and "fixture-not-real-secret-value" not in raw and str(root) not in raw
            assert not (await call(session,"system_control",{"action":"status"}))["enabled"]
            await call(session,"system_control",{"action":"processes"},error=True)
            await call(session,"system_control",{"action":"clipboard_read","confirm":True},error=True)
            print(f"Phase17/19/20 {server.mode} PASS: Office three formats and original SHA/untouched parts/formulas/style, PDF page order/create/merge/active rejection, image 320x200 ->64x40, redacted review/drift/skills/mixed/diagnostic export",flush=True)

async def system(server):
    import winreg
    key="fixture-"+uuid.uuid4().hex
    path="Software\\WebJK\\Automation\\"+key
    parents=["Software\\WebJK","Software\\WebJK\\Automation"]
    existed=[]
    for parent in parents:
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER,parent):existed.append(True)
        except FileNotFoundError:existed.append(False)
    try:
        async with streamable_http_client(server.base+"/wjk") as (r,w):
            async with ClientSession(r,w) as session:
                await session.initialize()
                assert (await call(session,"system_control",{"action":"status"}))["enabled"]
                listing=await call(session,"system_control",{"action":"processes","pid":server.process.pid})
                assert len(listing["processes"])==1 and listing["processes"][0]["pid"]==server.process.pid,listing
                assert listing["command_lines_omitted"] and not listing["unmanaged_stop"]
                base={"registry_key":key,"value_name":"Fixture","confirm":True}
                empty=await call(session,"system_control",dict(base,action="registry_read"))
                assert empty["entry"] is None and empty["sha256"] is None
                backup=server.root/"registry-backup.json"
                args=dict(base,action="registry_set",expected_sha256=None,value_kind="string",value="한글 fixture",output_path=str(backup))
                await call(session,"system_control",dict(args,confirm=False),error=True)
                row=await call(session,"system_control",args)
                assert row["written"] and json.loads(backup.read_text(encoding="utf-8"))["previous"] is None
                actual=await call(session,"system_control",dict(base,action="registry_read"))
                assert actual["entry"]["value"]=="한글 fixture"
                await call(session,"system_control",dict(args,output_path=str(server.root/"stale.json")),error=True)
                assert not (server.root/"stale.json").exists()
                backup2=server.root/"registry-backup2.json"
                await call(session,"system_control",dict(args,expected_sha256=actual["sha256"],value_kind="dword",value=42,output_path=str(backup2)))
                assert json.loads(backup2.read_text(encoding="utf-8"))["previous"]["value"]=="한글 fixture"
                with winreg.OpenKey(winreg.HKEY_CURRENT_USER,path) as k:assert winreg.QueryValueEx(k,"Fixture")==(42,winreg.REG_DWORD)
                await call(session,"system_control",{"action":"notify","title":"Fixture notice","text":"Disposable test notice","confirm":True})
                state=httpx2.get(server.base+"/admin/state").json()
                assert any(e["source"]=="user_notice" and e["operation"]=="Fixture notice" for e in state["diagnostic_events"]),state
                await call(session,"system_control",{"action":"clipboard_read","confirm":False},error=True)
                print("Phase18 PASS: real owned registry fixture CAS/backup/readback, process PID/resource inventory, local UI notice event, explicit gates; no active clipboard accessed",flush=True)
    finally:
        try:winreg.DeleteKey(winreg.HKEY_CURRENT_USER,path)
        except FileNotFoundError:pass
        for parent,was_present in reversed(list(zip(parents,existed))):
            if was_present:continue
            try:
                with winreg.OpenKey(winreg.HKEY_CURRENT_USER,parent) as k:
                    sub,values,_=winreg.QueryInfoKey(k)
                if sub==values==0:winreg.DeleteKey(winreg.HKEY_CURRENT_USER,parent)
            except FileNotFoundError:pass

async def private_clipboard(exe,root):
    # A private noninteractive WINDOW STATION, not merely another desktop:
    # clipboard is station-wide. Verify identity both in server and child.
    from ctypes import wintypes
    u=ctypes.WinDLL("user32",use_last_error=True)
    u.GetProcessWindowStation.restype=wintypes.HANDLE
    u.CreateWindowStationW.argtypes=[wintypes.LPCWSTR,wintypes.DWORD,wintypes.DWORD,ctypes.c_void_p]
    u.CreateWindowStationW.restype=wintypes.HANDLE
    u.SetProcessWindowStation.argtypes=[wintypes.HANDLE];u.SetProcessWindowStation.restype=wintypes.BOOL
    u.CreateDesktopW.argtypes=[wintypes.LPCWSTR,wintypes.LPCWSTR,ctypes.c_void_p,wintypes.DWORD,wintypes.DWORD,ctypes.c_void_p];u.CreateDesktopW.restype=wintypes.HANDLE
    u.CloseDesktop.argtypes=[wintypes.HANDLE];u.CloseWindowStation.argtypes=[wintypes.HANDLE]
    original=u.GetProcessWindowStation();name="WebJKClipboard"+uuid.uuid4().hex
    station=u.CreateWindowStationW(name,0,0x000F037F,None)
    if not station:
        print(f"Private clipboard SKIP: station creation denied {ctypes.get_last_error()}",flush=True);return
    desktop=None
    try:
        if not u.SetProcessWindowStation(station):
            print(f"Private clipboard SKIP: station association denied {ctypes.get_last_error()}",flush=True);return
        try:desktop=u.CreateDesktopW("Default",None,None,0,0x01FF,None)
        finally:
            if not u.SetProcessWindowStation(original):raise RuntimeError("could not restore test process station")
        if not desktop:
            print(f"Private clipboard SKIP: desktop creation denied {ctypes.get_last_error()}",flush=True);return
        with Server(exe,root,system_control=True,desktop_name=name+"\\Default") as server:
            async with streamable_http_client(server.base+"/wjk") as (r,w):
                async with ClientSession(r,w) as session:
                    await session.initialize()
                    status=await call(session,"system_control",{"action":"status"})
                    if status.get("window_station")!=name:
                        print("Private clipboard SKIP: station not verified; no clipboard access",flush=True);return
                    common={"confirm":True,"expected_window_station":name}
                    empty=await call(session,"system_control",dict(common,action="clipboard_read"))
                    assert empty["window_station"]==name and empty["text"] is None,empty
                    written=await call(session,"system_control",dict(common,action="clipboard_write",expected_sha256=None,text="한글 fixture"))
                    actual=await call(session,"system_control",dict(common,action="clipboard_read"))
                    assert actual["text"]=="한글 fixture" and actual["sha256"]==written["sha256"]
                    await call(session,"system_control",dict(common,action="clipboard_write",expected_sha256=None,text="wrong"),error=True)
                    await call(session,"system_control",dict(common,action="clipboard_write",expected_sha256=actual["sha256"],text="second"))
                    assert (await call(session,"system_control",dict(common,action="clipboard_read")))["text"]=="second"
                    print("Private clipboard PASS: actual Unicode read/write/CAS on separate verified window station; user clipboard untouched",flush=True)
    finally:
        if desktop:u.CloseDesktop(desktop)
        u.CloseWindowStation(station)

async def run(exe,suite):
    with tempfile.TemporaryDirectory(prefix="webjk-phase17-20-") as temp:
        root=Path(temp)
        if suite in ("all","documents"):
            for mode in ("compact","full"):
                with Server(exe,root/mode,mode=mode) as server:await docs_review(server)
        if suite in ("all","system"):
            with Server(exe,root/"system",system_control=True) as server:await system(server)
        if suite in ("all","clipboard"):
            await private_clipboard(exe,root/"clipboard")

if __name__=="__main__":
    parser=argparse.ArgumentParser();parser.add_argument("executable",type=Path);parser.add_argument("--suite",choices=("all","documents","system","clipboard"),default="all")
    args=parser.parse_args();anyio.run(run,args.executable.resolve(),args.suite)
