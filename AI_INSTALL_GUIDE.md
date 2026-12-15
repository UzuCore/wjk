# 웹쫀쿠 AI 설치 가이드

이 문서는 웹쫀쿠 설치를 돕는 AI 에이전트를 위한 절차서다. 사용자가 요청한 범위 안에서만 작업하고, 개인 도메인·OAuth 암호·OAuth 토큰을 대화나 로그에 노출하지 않는다.

## 제품 정보

- 지원 환경: Windows 10/11 x64
- UI: `webjku.exe` — C# WinForms / .NET Framework 4.8
- 서버: `wejksv.exe --headless`
- 서버 런타임: Rust 네이티브 단일 실행 파일(별도 런타임 설치 불필요)
- 기본 MCP 주소: `http://127.0.0.1:32147/wjk`
- 설정 폴더: `%LOCALAPPDATA%\webjk`
- 설정 파일: `%LOCALAPPDATA%\webjk\webjk.config.json`
- OAuth 상태 파일: `%LOCALAPPDATA%\webjk\webjk.oauth.json`
- 서버 PID 파일: `%LOCALAPPDATA%\webjk\wejksv.pid`
- 기본 도구 모드: `compact`(24개 도구, full 43개)
- v0.9.41부터 UI의 **부가 기능**에서 Compact/Full 및 GUI/브라우저 제어를 저장하고 안전하게 재시작할 수 있다. 설정을 명시적으로 저장하면 설정 파일의 extensions 값이 기존 환경 변수보다 우선한다. 설정을 저장하지 않은 기존 CLI 설치는 종전 환경 변수 방식을 유지한다.

웹쫀쿠는 로그인한 Windows 사용자의 권한으로 모든 로컬 드라이브와 PowerShell 명령에 접근할 수 있다. 외부 연결을 승인하는 것은 해당 사용자 권한을 원격 AI에 제공하는 것과 같다.

필요하면 UI 왼쪽 `접근 제한`에서 제한할 디렉터리를 추가한다. 목록 밖 경로는 항상 허용하며, 새 항목은 읽기·쓰기가 모두 체크된 상태다. 제한할 권한의 체크를 끄고 저장한다. 읽기만 체크하면 읽기 전용이고, `C:\`를 추가해 둘 다 끄면 C 드라이브 전체가 차단된다. 중첩 경로는 가장 구체적인 규칙이 우선한다. 저장 전 행과 체크 변경은 서버 상태 자동 갱신 중에도 유지된다.

## AI가 먼저 확인할 사항

1. 사용 목적이 로컬 MCP인지, 공인 도메인을 통한 ChatGPT OAuth 연결인지 확인한다.
2. 압축을 푼 위치가 최종 설치 위치인지 확인한다. 자동 실행을 켠 뒤 폴더를 옮기면 등록 경로가 깨진다.
3. `webjku.exe`, `wejksv.exe`, `tools\rg.exe`, `README.md`, `AI_INSTALL_GUIDE.md`, `SHA256SUMS.txt`가 같은 배포 트리 안에 있는지 확인한다.
4. 기존 `%LOCALAPPDATA%\webjk`가 있으면 삭제하거나 덮어쓰지 않는다. 변경 전에 필요한 파일을 백업한다.
5. 관리자 권한은 요구하지 않는다. 방화벽·라우터·DNS·인증서 변경은 사용자의 명시적 허락을 받은 뒤 수행한다.
6. 두 실행 파일에 `Get-AuthenticodeSignature`를 실행해 서명 상태를 확인한다. 서명되지 않은 실행파일 경고를 자동으로 우회하거나 보안 제품의 예외로 자동 등록하지 않는다.

## 로컬 설치 절차

1. ZIP을 `%LOCALAPPDATA%\Programs\webjku` 또는 사용자가 정한 쓰기 가능한 고정 폴더에 완전히 압축 해제한다.
2. ZIP에 인터넷 차단 표시가 있으면 Windows 파일 속성의 `차단 해제` 여부를 사용자에게 확인한다. 출처가 불분명하면 실행하지 않는다.
3. `tools`와 `third_party` 폴더를 실행파일과 분리하거나 일부 파일만 복사하지 않는다.
4. `.\tools\rg.exe --version`이 실행되는지 확인한다. 웹쫀쿠는 이 파일을 사용하므로 친구 PC에 ripgrep을 별도 설치할 필요가 없다.
5. `webjku.exe`를 실행한다. UI는 상태만 읽으며 서버가 없으면 사용자가 `시작` 버튼을 눌러 같은 폴더의 `wejksv.exe`를 실행한다.
6. 다음 명령으로 서버 상태를 확인한다.

```powershell
Invoke-RestMethod http://127.0.0.1:32147/healthz
```

정상 응답은 `ok: true`, `name: wejksv`, `tool_mode: compact`를 포함한다.

0.9.13부터 브라우저 확장 프로그램은 포함하지 않으며, 설치하지 않고 사용한다.

로컬 MCP 클라이언트에는 다음 주소를 등록한다.

```text
http://127.0.0.1:32147/wjk
```

Codex CLI 예시:

```powershell
codex mcp add wejksv --url "http://127.0.0.1:32147/wjk"
```

## UI 사용 규칙

- UI와 서버는 별도 프로세스다. UI를 닫아도 서버와 서버가 시작한 작업은 계속 실행된다.
- UI 창의 닫기(X)는 UI를 종료하지 않고 작업표시줄 알림 영역으로 숨긴다. 트레이 아이콘을 두 번 누르거나 `웹쫀쿠 열기`로 복원하며, UI 프로세스를 끝낼 때는 트레이 메뉴의 `UI 종료`를 누른다. 이 동작도 서버를 중지하지 않는다.
- UI를 여는 것만으로 서버를 자동 시작하지 않는다. 자동 실행 체크박스도 Windows 시작 시 서버만 실행한다.
- 서버를 종료하면 서버가 시작한 장기 작업도 함께 종료된다.
- 자동 실행은 압축 해제 폴더를 최종 위치에 둔 뒤 켠다. 폴더를 옮긴 경우 자동 실행을 껐다가 다시 켜 경로를 갱신한다.
- `wejksv.exe`를 서버로 직접 실행할 때는 반드시 `--headless`를 붙인다.
- 시작에 실패하면 UI의 오류 창과 `%LOCALAPPDATA%\webjk\wejksv-error.log`를 확인한다. UI가 계속 무기한 `시작 중`으로 남아 있는 것은 정상 동작이 아니다.
- `오류 진단` 탭의 `환경 점검`은 설정 분리, 원자적 저장, 서버 포트 응답, 자식 프로세스 환경 보호, OAuth 저장소, ripgrep, 서버 런타임, 필수 배포 파일과 실행 파일 SHA-256을 검사한다. 최근 진단은 최대 10,000건을 영속 보관하며 `CSV 리포트 저장`으로 현재 표를 Excel 호환 UTF-8 CSV로 내보내거나 `기록 지우기`로 초기화할 수 있다.
- 마지막 `권위 문서` 탭은 현재 도구 모드와 MCP가 실제로 전달하는 웹쫀쿠 기본 지침을 읽기 전용으로 보여준다. 프로젝트별 `AGENTS.md` 편집기는 아니다.
- UI의 `실행 작업` 탭은 0.4.6에서 제거됐다. 백그라운드 실행과 조회·중지는 MCP의 `exec_command`와 `process_control`에서 계속 지원한다.
- OAuth 암호 옆의 `갱신 | 표시 | 복사`에서 새 암호 생성, 마스킹 해제, 클립보드 복사를 수행한다. 갱신 값은 즉시 설정 파일에 저장되지만 실행 중 서버에는 다음 재시작부터 적용된다. 기존 access/refresh token은 폐기하지 않는다.
- 서버/UI 0.9.2부터 MCP 세션 압력과 연결·보관 수치는 UI 메뉴에 표시하지 않는다. 서버의 제한·정리·거절 보호와 `/healthz` 상태값은 유지된다. `접근 제한` 저장은 서버 재시작 뒤 적용된다.
- 서버/UI 0.9.5부터 형식이 없거나 기존 파일을 추가하려 한 `apply_patch` 요청은 진단 경고로 분류한다. 업데이트 전 같은 사유로 오류 처리된 기록도 재시작 시 경고로 바뀌며 실제 I/O·롤백 장애는 오류로 남는다.

```powershell
.\wejksv.exe --headless --data-dir "$env:LOCALAPPDATA\webjk"
```

## MCP 도구 구조

기본 compact 모드는 21개, full 모드는 40개를 노출한다. 기존 이름을 유지하고 0.9.40부터 아래 전용 도구를 추가한다.

도구 descriptor는 항상 plain MCP로 정리된다. Apps UI용 `_meta`, `ui.resourceUri`, `openai/outputTemplate`, `openai/toolInvocation/*`와 `execution`은 전달하지 않는다. `taskSupport`는 생략 시 MCP 기본값이 `forbidden`이다. 모든 도구는 사람이 읽는 `title`과 실제 반환값에 맞춘 `outputSchema`를 가지며, 성공 결과의 기본 `isError=false`는 생략하고 실패에만 `isError=true`를 보낸다. 성공 데이터는 `structuredContent`에 두고 텍스트 `content`에는 짧은 완료 요약만 넣으며, 정적인 도구 목록에 `listChanged` 지원을 광고하지 않는다. 환경 점검의 `일반 MCP 도구` 항목이 이 상태를 실행 중인 서버에서 다시 확인한다. 도구 정의가 변경된 버전으로 교체한 뒤에는 ChatGPT 앱 연결을 새로 고치거나 새 채팅에서 확인한다.

MCP POST 응답은 완성된 문자열에 SSE 헤더만 붙이는 방식이 아니다. 서버는 도구 실행 전에 실제 스트리밍 응답을 열고 결과 이벤트를 쓴 뒤 반드시 닫는다. GET `/wjk`는 같은 `Mcp-Session-Id`의 장기 이벤트 스트림을 제공하며, 활성 GET이 이미 있으면 `409`, 알 수 없는 세션이면 `404`를 반환한다. DELETE `/wjk`는 세션과 열린 GET 스트림을 함께 종료한다.

- `open_workspace`: 프로젝트 루트와 AGENTS.md digest를 24시간 재사용하고 `@작업공간ID/` 경로 접두사 발급
- `list_directory`, `read_text_file`, `search_files`: 목록·읽기·ripgrep 검색. 디렉터리 목록은 기본 100개의 정렬된 이름만 반환하며 `next_cursor`를 다음 호출의 `cursor`로 전달한다. 크기·수정시각·전체 경로가 필요할 때만 `details=true`를 사용한다.
- `read_text_files`, `search_files_batch`: 최대 20개의 독립 읽기·검색을 한 번에 처리하며 전체 반환량 제한 적용
- `workflow_inspect`, `workflow_apply`: 변경 대상을 먼저 스냅샷한 뒤 파일·지침 drift를 확인하고 적용·프로젝트별 검증·실패 rollback을 한 흐름으로 처리
- `apply_patch`: 여러 파일의 추가·수정·삭제·이동을 한 번에 사전 검증 후 적용하고 안전한 `undo_id` 반환
- `undo_edit`: 해당 편집 뒤 파일이 달라지지 않았을 때만 최근 편집을 복원
- `path_operation`: 디렉터리 생성과 직접 복사·이동·삭제
- `exec_command`: PowerShell을 대기 또는 백그라운드 방식으로 실행. 연속 중복 행은 압축하고 잘린 원문은 로컬 artifact 파일에 보존
- `process_control`: 백그라운드 작업 목록·상태·중지. `next_output_cursor`를 다음 `output_cursor`로 전달하면 새 출력만 조회
- `show_changes`: Git staged·unstaged 변경을 요청 시에만 반환
- `translation_batch`: 줄 대응 번역 전용. `start` 후 `commit_next`마다 현재 묶음 저장·완료선 기록·다음 묶음 반환을 한 호출로 처리
- `translation_review_batch`: 기존 줄 대응 번역 검수 전용. 묶음 `pass` 기록 또는 수정 행 적용·완료선 기록·다음 묶음 반환을 한 호출로 처리
- `task_plan`: 영속 계획·단계·체크포인트. 변경 시 최신 expected_revision을 전달하고 재시작 뒤 get으로 수동 재개한다. 자동 실행은 하지 않는다.
- `desktop_control`: 부가 기능 설정에서 명시적 활성화(저장 설정이 없는 기존 설치는 WEBJK_ENABLE_DESKTOP_CONTROL=1). 현재 window_token을 확인하고 사용자 요청에 한해 confirm=true로 창을 제어한다. 실제 입력 전 동일 전경 창을 확인한다. active/monitors/inspect는 창·DPI·모니터 정보를 반환한다. uia_tree는 스냅샷 인덱스만 반환하며 입력 값은 읽지 않는다. wait는 제한 시간 창 상태 대기, capture는 새 BMP 경로에 대상 클라이언트만 저장한다. 캡처 및 입력은 명시적 confirm=true가 필요하다.
- `browser_control`: 부가 기능 설정에서 명시적 활성화(저장 설정이 없는 기존 설치는 WEBJK_ENABLE_BROWSER_CONTROL=1). 새 격리 Chrome/Edge 세션만 제어하고 완료 후 close한다. 기존 프로필·임의 JavaScript·암호 입력은 지원하지 않는다. ax_tree는 값 제외 접근성 스냅샷, wait는 제한 시간 조건 대기, fill_fields는 exact expected_url 및 confirm=true로 최대 8개 일반 텍스트 입력(자동 제출 요청 없음), capture는 새 PNG 경로에 뷰포트를 저장한다. 부분 실행은 다시 조회해 검증하며 무작정 재시도하지 않는다.
- `inspect_document`: DOCX/XLSX/PPTX 및 지원 텍스트의 읽기 전용 추출. next_cursor와 expected_sha256을 함께 전달한다. PDF 페이지 텍스트와 지원 이미지 메타데이터를 읽을 수 있다. 구형 Office 및 OCR은 미지원이다.
- `document_operation`: 원본 SHA-256을 확인하고 새 output_path로 단일 OOXML 노드/셀 편집, 제한된 ASCII PDF 생성, 비활성 PDF 페이지 선택·병합, PNG 미리보기 또는 비밀값 제외 진단 보고서를 저장한다. 항상 confirm=true 및 현재 경로 권한을 확인한다.
- `system_control`: 별도 시스템 도구 활성화 후 사용자 요청과 확인 범위 안에서 사용한다. 클립보드 쓰기는 현재 해시와 일치해야 하며 레지스트리는 WebJK 전용 HKCU 영역 및 새 백업 경로로 제한한다. 프로세스 조회만 제공하며 알림은 로컬 UI 이벤트다.
- `project_review`: 제한된 파일 검토, TODO/비밀값 의심 패턴 위치, 정확한 내용 해시 캐시, 로컬 스킬 기본 헤더와 허용 목록 기반 진단. 전체 보안 감사나 스킬 실행·외부 터널 실측이 아니다.
- `resumable_copy`: 목적지가 없는 일반 파일 복사를 명시적으로 시작하고 중단 후 status에서 recovery_id를 확인해 resume한다. 소스 및 접두부를 검증하며 기존 파일을 덮어쓰지 않는다. 다른 파일 전송은 기존 path_operation을 사용한다.

파일 변경 도구의 선택적 `request_id`는 8~80자의 고유 ASCII 식별자다. 네트워크 재시도 때 동일 ID와 동일 인수를 보내면 완료 결과가 재생되고 변경은 다시 실행되지 않는다. 같은 ID를 다른 인수에 재사용하지 않는다. `workflow_apply`에서는 `request_id`가 필수다.

번역 전용 도구의 기본 묶음은 250행이고 최대 1,000행이다. 반환 문자 예산에 닿으면 묶음 크기를 자동으로 줄인다. 번역 생성에는 `translation_batch`, 기존 번역 검수에는 `translation_review_batch`를 선택하며 일반 파일 작업에는 사용하지 않는다. 정상 흐름에서는 별도 읽기·쓰기·상태 조회를 끼우지 않고 `start` 한 번 뒤 `commit_next`만 반복한다. 응답이 종료되면 같은 원문·대상 경로로 `start`를 다시 호출하면 마지막 확정 완료선 다음의 미확정 묶음을 반환한다.

기본 장부는 번역 대상 파일 옆의 `.webjk-translation.json` 또는 `.webjk-translation-review.json` 파일이다. 원문이나 대상이 도구 밖에서 바뀌거나 오래된 `batch_id`를 보내면 기록 전에 거부한다. 번역 저장과 장부 갱신은 장애 복구용 트랜잭션을 사용하며, 검수 `pass`처럼 대상 내용이 바뀌지 않는 작업은 장부만 원자적으로 갱신해 디스크 쓰기를 줄인다.

명령 프로세스에는 웹쫀쿠를 실행한 부모 환경의 토큰·암호·API 키와 `NODE_OPTIONS`, `PYTHONPATH` 같은 시작 주입 변수가 전달되지 않는다. 따라서 환경변수 기반 인증이 꼭 필요한 외부 CLI는 별도 인증 저장소나 해당 CLI의 안전한 로그인 방식을 사용한다. 긴 명령 출력은 제한 안에서 처음과 끝을 함께 반환하며 생략 문자 수를 명시한다.

`apply_patch`는 다음 형식을 사용한다. 패치 안의 모든 파일과 문맥이 유효해야 적용되며, 사전 검증 실패 시 어떤 파일도 바꾸지 않는다.

```text
*** Begin Patch
*** Update File: D:\project\old.txt
*** Move to: D:\project\new.txt
@@
-old text
+new text
*** Add File: D:\project\added.txt
+new file
*** Delete File: D:\project\unused.txt
*** End Patch
```

기존 개별 도구 이름이 필요한 경우 부가 기능에서 Full(43개)을 선택하고 저장 및 안전 재시작을 사용한다. 기본 Compact(24개)로 돌아갈 때도 같은 화면에서 변경한다. 저장 설정이 없는 기존 설치는 아래 환경 변수 방식을 유지한다.

`project_instructions`는 기존 클라이언트를 위한 full 모드 호환 도구다. compact에서는 `open_workspace`가 AGENTS.md 본문·digest 반환과 작업공간 등록을 한 호출로 처리한다.

작업공간과 되돌리기 이력은 서버 메모리에만 유지되므로 서버 재시작 뒤에는 `open_workspace`를 다시 호출한다. 작업공간은 24시간·최대 128개, 되돌리기는 최근 32건·원본 합계 16MiB 한도다. 잘린 출력 파일은 설정 폴더의 `tool-output`에 저장되며 서버 시작 시 7일·128개 한도로 정리된다. 명령 출력 본문의 비밀정보를 가리는 기능은 제공하지 않는다.

```powershell
[Environment]::SetEnvironmentVariable("WEBJK_TOOL_MODE", "full", "User")
```

## AGENTS.md 적용 방식

- AI는 프로젝트에서 첫 변경이나 명령 실행 전에 `open_workspace`를 프로젝트 루트와 함께 한 번 호출한다.
- 서버는 대상 폴더까지의 상위 경로에서 `AGENTS.md`를 찾아 넓은 범위부터 구체적인 범위 순서로 반환한다.
- 하위 폴더의 지침이 상위 폴더의 지침보다 우선한다.
- 변경·이동·복사·삭제·PowerShell 실행 도구는 적용되는 지침이 있는데 올바른 `instructions_digest`가 없으면 실행을 거부한다. 같은 프로젝트에서는 받은 digest를 계속 재사용한다.
- 읽기·목록·검색 결과에는 지침 본문 대신 작은 변경 알림만 포함된다. 지침이 바뀌면 `open_workspace`를 다시 호출해 새 본문과 digest를 받는다.
- 경로 제한이 없는 프로그램이므로 다른 프로젝트를 수정한다면 해당 프로젝트도 `open_workspace`로 별도 등록한다. full 호환 모드에서는 기존 `project_instructions` 흐름도 사용할 수 있다.

## 공인 도메인과 OAuth 연결

이 단계는 로컬 사용에는 필요 없다. ChatGPT가 인터넷을 통해 이 PC에 접속해야 할 때만 진행한다.

필수 조건:

- 사용자가 관리하는 공인 도메인
- 해당 PC까지 도달하는 HTTPS 리버스 프록시
- 유효한 TLS 인증서
- 프록시 환경에서 Windows 서버의 `127.0.0.1:32147` 또는 Windows 호스트 주소로 접속 가능

### 1. 설정 생성 및 변경

UI를 한 번 실행해 설정 파일을 생성한 다음 서버를 중지한다. `%LOCALAPPDATA%\webjk\webjk.config.json`을 백업하고 다음 두 값만 변경한다. 기존 `owner_token`은 보존한다.

```json
{
  "oauth": {
    "enabled": true,
    "public_endpoint": "https://your-domain.example/wjk",
    "owner_token": "기존 값을 그대로 유지"
  }
}
```

`public_endpoint`는 반드시 실제 HTTPS 주소이며 경로는 `/wjk`여야 한다. 설정 후 UI에서 서버를 다시 시작한다. 서버는 여기에 입력된 호스트와 로컬 호스트만 MCP 요청의 `Host`로 허용한다.

### 2. 프록시 경로

다음 경로만 같은 웹쫀쿠 서버로 전달한다.

```text
/wjk
/.well-known/oauth-protected-resource/wjk
/.well-known/oauth-authorization-server
/authorize
/approve
/token
/register
/revoke
```

`/admin/*`과 `/healthz`는 외부에 프록시하지 않는다. 로컬 포트 `32147`을 인터넷에 직접 노출하지 않는다.

프록시는 원래 호스트를 전달하거나 `127.0.0.1:32147`로 고정할 수 있다. 원래 호스트를 전달한다면 설정 파일의 `public_endpoint` 호스트와 정확히 일치해야 한다. WSL의 Nginx를 사용하는 경우 WSL 안에서 다음 연결이 실제로 되는지 먼저 확인한다.

```bash
curl http://127.0.0.1:32147/healthz
```

연결되지 않으면 WSL 네트워크 모드에 맞는 Windows 호스트 주소를 사용한다.

### 3. 외부 점검

```powershell
Invoke-RestMethod https://your-domain.example/.well-known/oauth-protected-resource/wjk
```

응답의 `resource`가 `https://your-domain.example/wjk`인지 확인한다. 인증되지 않은 `/wjk` 요청은 `401 Unauthorized`와 `WWW-Authenticate` 헤더를 반환하는 것이 정상이다.

ChatGPT 연결 승인 화면에서는 UI에 표시되는 OAuth 암호를 사용한다. 이 값은 ChatGPT 계정 암호가 아니며 다른 사람이나 AI 대화에 전달하지 않는다.

## 업데이트 절차

1. UI에서 서버를 중지한다.
2. `%LOCALAPPDATA%\webjk`를 백업한다.
3. 새 ZIP을 별도 폴더에 완전히 압축 해제한다. 구버전과 신버전 파일을 섞지 않는다.
4. 새 `webjku.exe`를 실행해 상태를 확인한다.
5. 설치 경로가 바뀌었다면 자동 실행을 껐다가 다시 켠다.
6. 기존 OAuth 연결이 `Client ID not found`로 실패하면 상태 파일이 보존됐는지 확인하고, 유실됐다면 클라이언트에서 연결을 삭제한 뒤 새로 등록한다.

## 제거 절차

1. UI에서 자동 실행을 끈다.
2. 서버를 중지한다.
3. 설치 폴더를 삭제한다.
4. 설정과 OAuth 등록까지 완전히 제거할 때만 사용자 확인 후 `%LOCALAPPDATA%\webjk`를 삭제한다. 이 폴더를 삭제하면 기존 클라이언트 ID와 토큰은 복구할 수 없다.

## 문제 해결표

| 증상 | 확인할 항목 |
|---|---|
| UI 또는 서버 실행 시 구성 오류 | 두 EXE와 `tools`, `third_party`가 같은 배포 폴더에 있는지, 구버전 파일과 섞이지 않았는지 확인 |
| Windows SmartScreen 또는 백신 경고 | `Get-AuthenticodeSignature`로 상태 확인. 신뢰되는 인증서 서명이 없다면 출처와 `SHA256SUMS.txt`를 확인하고 자동 예외 등록 금지 |
| 서버가 시작되지 않음 | 포트 `32147` 점유 여부, `%LOCALAPPDATA%\webjk\wejksv-error.log`, 실행파일 격리 여부 확인 |
| 검색에서 ripgrep 오류 | `tools\rg.exe` 누락 또는 백신 격리 여부 확인. 정상 배포본은 `engine: rg`를 반환 |
| 변경 도구가 AGENTS.md 확인 오류를 반환 | compact에서는 `open_workspace`, full에서는 `open_workspace` 또는 `project_instructions`를 호출하고 새 지침을 따른 뒤 재시도 |
| 예전 도구 이름을 찾을 수 없음 | 0.4.0부터 기본값은 compact. 클라이언트를 새 도구 이름으로 갱신하거나 부가 기능에서 Full 저장 후 서버 재시작 |
| `show_changes`가 Git 저장소 오류를 반환 | 대상 경로가 Git 저장소 안인지, `git.exe`가 PATH에 있는지 확인 |
| 외부 요청이 `421` | 프록시의 `Host`와 `oauth.public_endpoint`의 호스트가 일치하는지 확인 |
| 외부 요청이 `401` | 인증 전이라면 정상. 토큰이 있다면 OAuth 재연결 및 리소스 주소 확인 |
| `Client ID not found` | OAuth 상태 파일 유실 또는 초기화 가능성. 클라이언트 연결을 삭제하고 다시 등록 |
| `/.well-known/openid-configuration`이 `404` | OAuth Authorization Server 메타데이터가 정상이라면 일반적인 탐색 요청일 수 있으며 단독 원인으로 보지 않음 |
| UI를 닫았는데 서버가 계속 실행됨 | 정상 동작. 서버는 UI와 독립 실행됨 |
| 자동 실행이 되지 않음 | 설치 폴더 이동 여부와 HKCU Run의 `wejksv` 경로 확인 후 UI에서 자동 실행 재등록 |

## 설치 완료 판정

다음을 모두 만족해야 완료로 보고한다.

- `webjku.exe`, `wejksv.exe`, `tools`, `third_party`, `SHA256SUMS.txt`가 같은 최종 폴더에 있다.
- `tools\rg.exe --version`이 정상 실행된다.
- UI의 `오류 진단` → `환경 점검`에서 모든 항목이 정상이다.
- `/healthz`가 `ok: true`, 현재 배포 버전, `tool_mode: compact`를 반환한다.
- 로컬 MCP 주소가 `http://127.0.0.1:<설정 포트>/wjk`로 응답한다.
- 외부 모드라면 OAuth 메타데이터의 `resource`와 설정의 공개 주소가 정확히 일치한다.
- UI를 닫아도 서버가 유지되고, UI를 다시 열면 상태를 읽는다.
- 자동 실행은 사용자가 원한 경우에만 켜져 있다.
- OAuth 암호나 OAuth 토큰이 로그·채팅·설치 기록에 남지 않았다.
