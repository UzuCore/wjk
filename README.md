# 웹쫀쿠 (webjku / wejksv)

### 현재 버전: 0.9.39

- 구문 기반 심볼 분석: repo_symbols 및 프로젝트 혼합 조회에서 analysis_symbol_mode=syntax를 선택하면 Rust, C#, Python, JavaScript, TypeScript/TSX의 내장 Tree-sitter 파서를 사용합니다. 선언 이름의 UTF-8 바이트 위치(행/열은 1부터, 파일 바이트 오프셋은 0부터, 끝은 제외), 전체 선언 범위, 상위 스코프 및 구문 오류 여부를 반환합니다. analysis_include_references=true는 호출/가져오기/생성자/매크로 등의 미해결 구문 후보입니다. 타입·오버로드·동적 호출 해석이나 LSP는 아닙니다. 기존 lexical 모드는 기본값이며 지원하지 않는 언어는 syntax 모드에서 명시적으로 제외합니다.
- 프로젝트 트리: repo_map의 analysis_include_tree=true로 정렬된 경로/종류/크기/수정시각 페이지를 조회합니다. analysis_tree_max_rows(최대 1000), analysis_tree_cursor 및 expected_tree_sha256을 사용해 이어가며 관측한 목록/메타데이터가 바뀌면 재조회합니다. 내용 해시 또는 원자적 파일시스템 스냅샷은 아니며 탐색 깊이/개수/출력 한도와 경로 정책을 따릅니다.
- 정적 의존성: project_profile의 analysis_include_dependencies=true로 Cargo.toml, package.json, .NET 프로젝트/중앙 패키지 설정 및 pyproject.toml에 선언된 의존성과 스캔 범위 안에서 발견한 로컬 manifest 연결 후보를 반환합니다. 잠금 파일의 전이 의존성, MSBuild 조건/변수 및 실제 버전 해석은 수행하지 않습니다. 원격 URL·인증 값이나 프로젝트 스크립트 본문을 반환하지 않으며 네트워크 요청과 빌드를 실행하지 않습니다.
- Compact 16 / Full 35 및 기존 UI, 설정, 도구 이름 유지. open_workspace(analyze_project=true) 또는 read_text_files(kind=project)에서 새 분석 옵션을 함께 사용할 수 있습니다. 파서는 네이티브 실행 파일에 링크되어 별도 프로그램 설치가 필요 없습니다. 신규 라이선스는 [third_party/project-analysis/NOTICES.md](third_party/project-analysis/NOTICES.md)와 배포 ZIP의 README에 포함합니다.

- 선택형 검증 계획: 기존 workflow_inspect의 기본 legacy 모드는 유지합니다. verification_mode=reviewed는 변경 대상의 가장 가까운 프로젝트 manifest를 기준으로 test/check/lint/build 후보와 실행 cwd, 대상 매핑, 알려진 설정 파일 해시 및 미매핑 대상을 반환합니다. verification_kinds 및 verification_timeout_seconds(1~300초/단계)를 선택할 수 있습니다. 최대 8단계, 대상의 상위 디렉터리만 탐색하며 임의의 스크립트 본문을 명령으로 받지 않습니다.
- workflow_apply는 reviewed 모드에서 verify=true일 때 반환된 verification_plan.plan_sha256을 approved_plan_sha256으로 정확하게 전달해야 합니다. 검증 계획, 대상 및 AGENTS.md 변경을 검사하고, 알려진 명령/설정/지침 파일을 같은 패치로 수정하는 자동 검증을 거절합니다. 해당 변경은 verify=false로 분리 후 명령을 다시 검토하십시오. 검증 전후 알려진 입력 및 대상 파일 해시를 확인하고 실패하면 가드된 undo를 시도합니다. 검사 대상 밖의 테스트/빌드 부작용은 롤백하지 않으며 외부 변경은 덮어쓰지 않습니다. 모든 스크립트·의존성을 해시하는 샌드박스가 아닙니다.
- workflow_inspect(action=status, workflow_id=...)는 패치 적용/검증/롤백 및 단계별 종료코드·시간·출력 크기 등의 영속 기록을 실행 중에도 확인합니다. include_plan/include_output은 선택 사항이며 출력은 제한된 발췌입니다. action=list는 소유자별 최근 기록을 프로젝트별로 조회하고 cursor/expected_listing_sha256으로 이어갑니다. 변경된 목록은 다시 조회하십시오. 서버 재시작 후 pending은 interrupted로 보고하며 자동 명령 재실행이나 자동 복구를 하지 않습니다. 기록과 undo_id를 검토한 뒤 명시적 복구를 선택하십시오.
- AGENTS.md 검증: 길이/수정시각만으로 캐시 적중을 판단하던 방식 대신 실제 열린 파일의 내용을 매번 확인합니다. 같은 깊이의 여러 지침은 결정적인 순서로 처리하고, 반환 텍스트는 기존 128KiB 한도를 유지하면서 해시는 전체 내용(파일당 2MiB, 총 8MiB, 최대 128개)을 포함합니다. 한도 초과는 명시적으로 거절합니다. 이전 버전에서 여러 지침의 순서가 달랐거나 잘린 내용을 해시한 작업은 재검사가 필요할 수 있습니다. workflow 대상 해시는 스트리밍 처리합니다.
- Compact 16개와 Full 35개, WinForms 화면과 기존 설정 및 도구 이름을 유지합니다. 신규 외부 의존성은 없습니다.
- 작업공간/지침 조회와 변경 승인에서 실제 AGENTS.md 파일의 경로 접근 정책을 확인합니다. 기본 경로의 지침 접근이 정책으로 거절되면 초기 MCP 연결은 유지하되 해당 지침은 전송하지 않습니다.

- Compact 16개 도구와 기존 Full 27개 호환 도구를 유지하고, Full에 전문 조회 도구 8개를 추가하여 총 35개를 제공합니다: `repo_map`, `repo_symbols`, `project_profile`, `detect_test_commands`, `git_status`, `git_diff`, `file_info`, `workspace_doctor`. 두 모드에서 모두 `read_text_files`의 동일한 kind로 혼합 일괄 조회할 수 있습니다. 기존 클라이언트의 스키마 갱신은 재접속 후 수행합니다.
- 프로젝트 분석은 언어·manifest·파일 표본을 읽기 전용으로 조회하며, 선언 이름/언어 필터 및 중첩 프로젝트의 test/build/check/lint 후보를 지원합니다. `analysis_include_commands=true`는 개요와 명령 후보를 한 번에 수집합니다. package.json의 알려진 스크립트 이름만 확인하고 스크립트 본문을 반환하거나 실행하지 않습니다. 탐지 결과는 검토용 후보이며 AST/LSP 분석 또는 설치된 검증 환경의 보증이 아닙니다.
- `git_status`는 staged/unstaged/untracked/conflict 및 rename 원래 경로를 구조화하고 scope와 상태 목록 해시로 페이지 일관성을 확인합니다. 후속 페이지에 status_cursor와 expected_status_sha256을 전달합니다. 파일 내용의 스냅샷은 아닙니다. `git_diff`는 지정한 리터럴 경로의 staged/unstaged/both 결과를 제한 출력하며 untracked 내용과 서브모듈 변경은 포함하지 않습니다. 내부 Git 호출은 선택적 인덱스 잠금·fsmonitor·외부 diff/textconv를 억제하고 상속 Git 환경을 제거합니다. 신뢰 가능한 로컬 저장소에서만 사용하며 Git 자체는 OS 샌드박스가 아닙니다.
- `file_info`는 일반 파일/디렉터리 메타데이터 및 선택적 128MiB 이하 파일의 스트리밍 SHA256을 제공합니다. `workspace_doctor`는 경로 정책, 지침 digest, Git/ConPTY 가용성을 조회합니다. 파일 쓰기 허용 여부는 설정 정책 검사이지 실제 Windows ACL 쓰기 시험이 아닙니다.
- ConPTY의 일반 짧은 드라이브 실행 파일/작업 디렉터리는 동일한 정규 경로로 확인된 경우에만 확장 경로 접두사를 제거하여 Windows PowerShell 5.1 시작 오류를 수정했습니다. 긴 경로와 UNC는 유지합니다.

- 파일 전송 영속 저널: transfer_action=recovery_status로 중단 기록을 조회하고 recovery_id로 recover 또는 acknowledge를 명시적으로 요청합니다. recover는 동일한 파일 및 부모 디렉터리 식별자가 확인된 누락 경로에만 보존본을 복원하며 기존 경로를 덮어쓰거나 파일을 삭제하지 않습니다. acknowledge는 보존된 파일을 확인한 뒤 기록을 해제합니다. 미해결 기록은 내부 파일 변경을 차단합니다. 자동 이어받기나 모든 전원 장애 복구는 보장하지 않습니다.
- 실제 Windows ConPTY: Compact exec_command(background=true) 또는 Full start_process에 program, arguments, terminal=true, columns/rows를 지정합니다. 기존 input/status/stop과 출력 커서, action=resize, Job Object, 제한시간을 사용합니다. 원시 UTF-8/VT 출력이며 화면 렌더러 및 재시작 세션 복원은 아닙니다.
- 프로젝트 개요: open_workspace(analyze_project=true) 또는 read_text_files(kind=project)로 언어 분포, manifest 및 선언 위치를 조회합니다. 경로 권한, 생성 디렉터리 제외, 탐색/출력 한도를 적용합니다. 선언은 어휘 패턴 기반이며 AST/LSP 의미 분석은 아닙니다.


- 복사 및 다른 볼륨 이동의 `security_mode=access`는 원본 소유자, 그룹, DACL 및 상속 보호를 보존하고 ACE 단위로 검증합니다. `audit`는 SACL도 요청하며 필요한 기존 권한이 없으면 거절합니다(권한 상승 없음). 기본 `inherit`는 이전 정책과 동일합니다. 동일 볼륨 이동은 네이티브 이름 변경으로 처리합니다. 게시 후 권한 검증이 실패하면 경고 및 기존 대상 백업 경로를 반환하고 다른 볼륨 이동에서는 원본을 삭제하지 않습니다. 자동 상속 이력 플래그, 특수 보안 속성, 모든 전원 장애 복구는 보장하지 않습니다.

- 대용량 복사/이동: Compact path_operation 또는 Full copy_path/move_path의 transfer_action=start와 고유 request_id로 시작합니다. transfer_action=status/cancel에 transfer_id를 전달하고 list로 작업을 확인합니다. 취소는 게시 직전까지 가능하며 진행률은 일반 데이터 바이트 기준입니다. 진행 상태는 메모리에 보관되므로 재시작 후에는 기존 mutation receipt를 확인합니다.
- Windows 파일 편집은 기존 보호 DACL, 생성 시각, 일반 속성 및 NTFS ADS 병합을 유지하고 읽기 전용 대상은 거절합니다. 기본 복사 대상의 ACL은 기존 목적지 상속 정책을 따릅니다. 디렉터리의 이름 있는 스트림, 특수 파일 시스템 속성 및 완전한 장애 복구는 별도 개선 대상입니다.
- 직접 실행은 command 대신 program(.exe) 및 arguments 배열을 사용합니다. 관리 작업에는 max_runtime_seconds(1~86400)를 선택 지정할 수 있습니다. 기존 PowerShell, stdin, Job Object 격리 및 출력 커서는 유지합니다. ConPTY는 아래 별도 terminal 옵션으로 선택합니다.

- search_files의 action=start는 소유자별 실시간 검색 세션을 시작합니다. status에서 search_id와 next_cursor를 사용해 이미 수집된 구조화 결과를 순서대로 읽습니다. wait_seconds는 최대 10초, 검색 자체 제한시간은 60초입니다. cancel은 검색 종료를 요청하고 수집된 결과를 보존하며, list는 소유 세션을 조회하고 close는 결과를 해제합니다. 최대 5000개/100만 출력 문자, 동시 검색 4개, 전체 보존 8개, 소유자별 동시 2개/보존 4개입니다. 완료 후 300초 또는 서버 재시작 시 만료됩니다. 기존 동기 및 혼합 배치 검색은 유지됩니다.
- 패치 적용 시 UTF-8 BOM과 원래 줄별 CRLF/LF/CR 개행, 마지막 개행 유무를 보존합니다. 새 줄은 주변 문맥의 개행을 따르며 기존 해시/롤백 검증을 유지합니다. UTF-16/CP949 쓰기와 파일 속성 전반의 보존은 아직 별도 개선 대상입니다.
- 활성 검색은 서버 유휴 종료/업데이트 판단에 포함되며 인증 폐기 시 소유자의 검색 세션을 해제합니다.

- 디렉터리 snapshot=true는 정렬된 이름/종류 목록을 120초간 보존합니다. snapshot_id와 next_cursor로 이어서 조회하면 재탐색하지 않습니다. 최대 10만 항목/16MiB 추정 용량, 전체 8개 및 소유자별 4개 제한. 파일 크기와 수정일은 details=true 요청 시 현재 값으로 조회합니다. 재시작하면 스냅샷은 만료됩니다.
- search_files 및 일괄 검색 structured=true는 ripgrep JSON 레코드 기반 경로, 행 번호, 텍스트, 0-based 바이트 범위와 1-based 바이트 열을 반환합니다. 기존 검색 결과는 유지하며 두 표현을 출력 예산에 포함합니다. 아직 장기 검색 세션이나 진행 중 스트리밍은 지원하지 않습니다.
- apply_patch strict_context=true는 여러 위치에서 일치하는 문맥을 거부하고 명시적 EOF 앵커를 적용합니다. 기본 동작과 기존 workflow 호환성은 유지합니다.
- exec_command(background=true 또는 background_after_seconds) 및 full 모드 start_process/run_command에서 enable_stdin=true로 명시적 UTF-8 stdin 파이프를 엽니다. process_control(또는 full 모드 process_status)의 action=input으로 정확한 입력을 전달하며 close_stdin=true로 EOF를 보냅니다. 한 번에 최대 64KiB, 제한시간 5초. 입력 실패 또는 불확실한 결과는 자동 재시도하지 않습니다. 일반 stdin 파이프 모드는 ConPTY와 구분됩니다.
- action=status_batch는 최대 32개 소유자별 관리 프로세스의 상태 및 출력 커서를 한 번에 조회합니다. 오류는 각 항목에 반환되며 공유 출력 예산을 준수합니다.

- 기본 텍스트 조회는 기존 응답 및 8MiB 한도를 유지하면서 필요한 줄만 디코딩하고 SIMD 기반 줄 수 계산을 사용합니다.
- 선택 옵션: encoding(legacy/auto/utf8/utf16le/utf16be/cp949), tail_lines, file_hash, expected_file_sha256. auto는 UTF-8 및 UTF-16 BOM만 판별하며 CP949는 명시적으로 선택합니다. 인코딩 변환·원본 해시 옵션은 제한된 전체 읽기를 사용합니다.
- 디렉터리는 요청 페이지 범위만 정렬하며 기존 숫자 커서를 유지합니다. entry_type/name_contains/descending/listing_hash/expected_listing_sha256 옵션을 지원합니다. 목록 해시는 정렬된 이름과 종류만 확인하며 파일 내용이나 메타데이터는 포함하지 않습니다. 동일한 필터로 이어서 요청하세요.
- 검색은 단일 파일 결과 상한의 잘림 표시를 수정했습니다. case/whole_word/include_hidden/max_depth/globs/column 옵션은 단독·일괄·혼합 조회에서 지원합니다. 기본 검색 결과 형식은 유지합니다.
- apply_patch dry_run=true는 적용 계획, 변경 전후 바이트 수·SHA-256을 반환하며 실제 파일이나 복구 저널을 수정하지 않습니다. 이후 적용 시 별도의 workflow_inspect/apply로 대상 변경을 검증할 수 있습니다.
- full 모드 replace_text expected_occurrences는 실제 전체 일치 개수가 다르면 변경을 거부합니다.
- 기존 Rust/WinForms 디자인, 설정, MCP 도구 수를 유지합니다. 인코딩 처리용 라이브러리와 SIMD 검색 라이브러리는 네이티브 바이너리에 포함됩니다.

- 구조 변경 전 0.9.25의 화면 구성으로 복원했습니다. 기존 다섯 메뉴, 공통 서버 연결 폼과 수치 카드, 전체 표, 권위 문서 및 업데이트 버튼 위치를 유지합니다. 0.9.26~0.9.27에서 추가된 메일형 분할 화면과 별도 서버 연결 페이지는 제거했습니다.
- 참조 이미지에서는 청록색 상단/강조색, 차콜 사이드바, 평평한 폼과 얇은 테두리, 작은 모서리만 가져왔습니다. 기존 창 크기, 컨트롤 배치, 표의 열과 행 크기 및 기능은 유지합니다.
- 0.9.25 오류/경고 분류와 후속 기록 선택 보존 수정은 유지합니다. 서버 로직 및 설정/데이터 형식 변경 없음.


- 참고 이미지의 실제 색상과 비율을 적용한 3분할 메일 클라이언트형 화면으로 정리했습니다. 서버 설정과 요약 카드는 목록 화면 상단에서 제거하고 별도 서버 연결 화면에 배치합니다. 기존 모든 제어 및 업데이트 버튼 정렬을 유지합니다.
- 아이콘 위주 메뉴, 전체 높이의 받은편지함형 목록(작업 영역 34%), 제목/상태·시각/메타데이터/내용으로 나뉜 상세 화면, 얇은 구분선을 사용합니다. 검색·전체 표 전환·실제 선택 기록과 오류/경고 구분은 유지합니다.
- 서버 동작 및 설정/저장 형식 변경 없음.


- 청록색 상단 바, 차콜 사이드바, 플랫 폼과 얇은 구분선의 운영 콘솔 디자인으로 개편했습니다. 실제 실행 버전과 쿠키 아이콘, 기존 서버 제어와 업데이트 위치를 유지합니다.
- 채팅 세션·접속 기록·오류 진단은 목록과 상세 정보로 분리했습니다. 검색은 현재 기록의 모든 필드에서 다음 일치 항목을 찾으며, 전체 표 보기에서 이전 열과 값을 모두 확인할 수 있습니다. 진단 복사·CSV와 접근 제한 및 권위 문서는 기존 동작을 유지합니다.
- 별도 가상 MCP 서버·임의 통계는 추가하지 않았습니다. 서버 및 데이터 동작은 동일하며 0.9.25 오류/경고 분류 개선을 포함합니다.


- 정상적인 입력 거절(잘못된 경로/정규식/NUL, 빈 패치, 접근 제한, 작업 충돌)을 오류 진단에서 경고로 분류합니다. 저장 실패, 데이터 손상, 실제 실행 실패와 복구 실패는 오류로 유지합니다. 도구의 실패 응답 자체는 기존대로 반환합니다.
- 기존 로컬 도구 오류 기록도 확인 가능한 입력 거절만 경고로 재분류합니다. ID·시간·메시지 및 기록 수를 유지하고, 새 기록과 재시도는 검증된 분류를 보존합니다. 확인할 수 없는 외부 연동 오류는 삭제하거나 임의로 낮추지 않습니다.
- 라운드 반경을 카드 3px, 입력/버튼 2px로 줄이고, 오른쪽 정렬 메뉴 아이콘, 선택 표시, 세부 구분선, 컴팩트한 행 간격과 수치 강조선을 적용했습니다. 기존 기능과 배치는 유지합니다.


- 밝은 회색 배경, 흰색 사이드바, 슬레이트 네이비 선택 메뉴와 공통 라운드 카드로 WinForms 화면을 개편했습니다. 기존 5개 메뉴와 기능, 실제 버전/쿠키 표시, 서버 상태, 업데이트 버튼의 위치를 유지합니다.
- 서버 연결 폼과 실제 활성 채팅/누적 오류/누적 경고 요약 카드, 목록 및 접근 제한 양식, 권위 문서를 동일한 디자인으로 정리했습니다. 연결이 없으면 수치 대신 대시를 표시합니다. 기본 창 너비 1120, 기존 최소 900×800 유지.
- 기존 로컬 서버, 데이터 형식, 설정, MCP 도구는 변경하지 않았습니다.


- 기존 `read_text_files`의 요청에 선택적 `kind`를 지정하면 파일 읽기, 검색, 목록, Git 변경, 작업 지침을 한 번에 묶어 실행합니다. 전체 공유 출력 예산, 입력 순서, 부분 오류를 유지합니다. 기존 kind 없는 읽기 요청은 기존 응답 형식 그대로 동작합니다. Compact 16개 / Full 27개 도구 수 유지.
- `exec_command` / `run_command`의 선택적 `background_after_seconds`(1~20)는 지정 시간 내 끝나지 않는 명령을 동일 프로세스로 계속 실행하고 ID를 반환합니다. 이 옵션은 기존 동기 종료 제한 대신 관리형 백그라운드 실행을 선택합니다. `process_control` / `process_status`의 `wait_seconds`(0~20)는 새 출력이나 종료까지 기다릴 수 있습니다. 기본값은 이전과 동일합니다. 커넥터의 도구 스키마 갱신 후 새 옵션을 사용할 수 있습니다.
- 백그라운드 프로세스는 활성 32개, 완료 기록 최대128개/24시간 보존. 승인별 조회/정지 및 승인 취소 시 종료, 주기적 종료·출력 정리, 출력 파일당 64MiB 상한과 Unicode 경계 보호. 서버 자체 재시작 이후 실행 프로세스 복구 또는 ChatGPT 플랫폼 제한 우회 기능은 아닙니다.
- 잘못된 작업공간·드라이브 상대 경로, NUL 문자열, 정규식 구문 오류를 명시적 입력 오류로 분류합니다. 유효한 변경과 함께 제공되는 문맥 전용 패치 구간은 정확히 검증만 하며, 전체 무변경 패치는 거절합니다. 문맥 불일치 시 제한된 범위의 정확한 앵커 줄 번호를 안내합니다.
- 참고 소스 및 설계 출처는 `UPSTREAM_REFERENCES.md`를 참조하십시오. Rust 엔진과 기존 의존성을 유지합니다.


- 다중 파일 패치/실행 취소 전 원본 이미지와 신규 이미지 해시를 단일 영속 복구 저널에 기록합니다. 중단 후 내부 파일 변경은 차단하고 읽기/검사는 유지합니다. 소유 승인에서 반환되는 `recovery-...` ID를 확인한 뒤 `undo_edit(edit_id=...)`를 명시적으로 호출하면 기록된 원본 상태로 복구합니다. 외부 변경이나 경로 정체성 불일치는 복구하지 않고 자료를 보존합니다. 서버 시작 시 자동으로 사용자 파일을 복원하지 않습니다.
- 복구 ID는 기존 승인 소유자에게만 표시됩니다. Compact 모드는 차단된 변경 응답 또는 `open_workspace`, Full 모드는 `server_status`로 확인할 수 있습니다. 기존 승인이 취소됐거나 저널이 손상됐다면 로컬 검수가 필요합니다. 명령 실행은 OS 샌드박스가 아니므로 외부 쓰기 경합/전원 장애 전체를 보장하지 않습니다.
- 작업공간, undo, 진단 기록의 JSON 저장을 공통화합니다. 외부 수정 또는 손상 상태를 덮어쓰지 않고 저장 한도를 적용합니다. 유효한 기존 JSON 형식은 유지하고 불필요한 초기 저장, undo 전체 복제와 중복 파일 해시 검사를 줄입니다.
- 큰 파일의 예상 상태는 64KiB 단위로 비교하여 전체 검증용 복사본을 추가로 할당하지 않습니다. 다중 파일 패치 계획의 원본/신규 이미지도 불필요하게 복제하지 않습니다.

- 번역 저널 v2의 원본/신규 이미지 해시를 검증하며, 복구 충돌 시 원본·저널·백업을 보존합니다. 상태 조회는 읽기 전용입니다. 해시가 없는 기존 v1 미완료 저널은 수동 확인이 필요합니다.
- 변경 receipt는 저장 용량 32MiB, 개별 레코드 512KiB를 제한합니다. 큰 완료 응답은 요청 ID와 결과 생략 표시를 남겨 중복 실행을 차단합니다. 기존 7일/512개 보존 정책과 미완료 기록 보존을 유지합니다.
- workflow 저장소 용량과 검사 해시를 검증하고, 만료된 정상 기록만 정리합니다. 저장된 검증 옵션 변경과 외부 상태 변경을 거절합니다.
- 실제 열린 Windows 파일 핸들의 경로를 제한 정책과 대조하며, 다른 볼륨으로 이동할 때 복사본/원본의 일반 데이터와 경로 구조를 검증합니다. 불일치 또는 삭제 실패 시 원본이나 보존 경로를 남깁니다. 모든 외부 쓰기 경합을 제거하는 OS 트랜잭션은 아닙니다.
- SSE 응답이 버퍼에 있어도 세션 종료/취소/권한 폐기 시 아직 전달되지 않은 내용을 차단합니다. 기존 메모리 복구 범위를 유지합니다.

- Windows 프로세스는 Job Object 등록 전에 실행되지 않도록 일시 정지 생성과 검증된 재개를 적용합니다. 격리 설정 실패 시 명령을 실행하지 않습니다.
- 재귀 파일 작업의 하위 경로 제한 확인, 자기 하위 디렉터리로의 복사 방지, 복사 중 재분석 지점 미추적, 격리 임시 경로 복사와 충돌 없는 게시를 적용합니다.
- 패치·실행 취소·텍스트 수정은 파일의 예상 상태를 재검증합니다. 새 파일의 기존 경로 덮어쓰기와 복구 중 다른 프로그램의 변경 덮어쓰기를 방지합니다. 일반 파일의 외부 수정과 원자적 교체 사이 경합을 모두 제거하는 OS 트랜잭션은 아닙니다.
- MCP 2025-11-25 도구 응답은 동일 서버 실행 중 Last-Event-ID로 복구할 수 있습니다. 요청은 재실행하지 않으며 메모리 제한 256개 스트림/32MiB/완료 후 120초입니다. 서버 재시작 이후에는 새 세션이 필요하며 영속 변경 receipt의 기존 재실행 방지 기능을 사용합니다.

- 최상단과 트레이에 실제 실행 중인 UI 버전을 표시합니다.
- OAuth 승인 단위로 MCP 세션과 신규 실행 기록을 구분하며, 토큰 갱신 시 동일 승인에 대한 연결을 유지합니다. 동시 요청 ID 중복을 거절하고, 취소 및 연결 종료 후에도 이미 실행 중인 작업의 완료를 추적합니다. 시작 전 또는 일괄 작업의 다음 단계에서 취소를 확인하며, 이미 시작된 파일 변경이나 명령을 강제 중단하지 않습니다.
- 업데이트 시 서버의 유휴 확인과 신규 작업 차단을 함께 처리합니다. 내부 파일 변경과 workflow 검증을 공통 작업 경로에서 직렬화합니다. 외부 프로그램의 파일 수정은 이 범위에 포함되지 않습니다.
- 변경되지 않은 진단 기록은 반복 전송하지 않으며, 이전 서버와의 전체 조회 호환성을 유지합니다.

- Rust 파일 저장·읽기 및 해시 처리 공통화, 프로세스 관리 모듈 분리, WinForms 설정·서버·레이아웃·툴팁·컨트롤 분리. 기존 UI 및 도구 계약 유지.
- 손상된 작업공간/실행 취소 기록과 실패한 번역 복구 자료 보존, OAuth 저장 실패 시 인증 차단, 파일 크기 제한 및 프로세스 종료·출력 처리 보강. UI 설정은 디스크의 최신 값에 변경분만 반영하며 업데이트된 파일과 실행 중인 버전을 구분합니다.

- 업데이트 버튼을 윈도우 시작 시 서버 자동 실행 오른쪽, OAuth 암호 복사 버튼 아래로 이동했습니다. 권위 문서 탭에서는 기존 서버 메뉴와 함께 숨겨지며 트레이 메뉴에서 업데이트를 확인할 수 있습니다.

- 시작 시 GitHub Releases의 최신 안정 버전을 비동기로 확인하고, 본창 또는 트레이 메뉴에서도 확인할 수 있습니다. 동의하면 공식 ZIP의 SHA-256과 내부 실행 파일의 SHA-256·버전을 검증합니다. 작업 중인 서버는 정상 종료할 수 있을 때까지 제한 시간 동안 기다린 뒤 파일을 갱신하고, 새 서버의 버전과 상태를 확인한 후 UI도 자동으로 다시 실행합니다. 연결은 잠시 끊어질 수 있습니다. 정상 종료에 실패하면 강제 종료하지 않으며, 새 서버가 시작하지 못하고 안전하게 멈춰 있는 경우 이전 파일과 서버를 복구합니다. 기존 실행 파일은 설치 폴더의 .webjk-update에 복구용으로 보존됩니다. 0.9.16 이하에서 처음 이 버전으로 올릴 때는 이전 업데이터의 동작에 따라 수동 재시작이 한 번 필요합니다.
- Windows Actions는 Rust Release 테스트·WinForms 테스트와 ZIP 무결성 검증을 수행하고 새 버전만 릴리스합니다. 전체 MCP/OAuth 통합 시험은 기본 build.ps1에서 실행합니다. -Fast는 배포용 빠른 빌드이며 전체 통합 시험을 생략합니다.
- 다운로드: https://github.com/UzuCore/wjk/releases/latest

- 프로젝트를 열면서 루트 파일 목록도 필요한 경우 `open_workspace`의 `first_page_entries`(1–50)를 사용합니다. 다음 페이지는 기존 `list_directory`에서 반환된 커서를 이어 씁니다. 파일명만 반환하며 기존 접근 제한을 그대로 따릅니다.
- MCP 도구 설명은 서버 시작 시 한 번 준비합니다. 상태 화면은 세션 통계를 한 번만 읽고, 진단 오류·경고 건수는 전체 기록을 다시 훑지 않고 표시합니다.
- Rust 잠금 파일을 갱신하고 사용하지 않는 Tokio 기능 플래그를 제거했습니다. 기존 도구 16개와 연결·인증 방식은 유지합니다.

- 웹쫀쿠 브라우저 확장 프로그램을 소스·빌드·배포본에서 제거했습니다. Windows 앱과 MCP 서버는 확장 프로그램 없이 사용합니다.
- 기존에 브라우저에 로드한 ‘웹쫀쿠 애드온’은 해당 브라우저의 확장 프로그램 관리에서 제거합니다.

### 0.9.12 변경 기록

- ‘자동 입력’의 예약·반복 전송과 ‘기타 설정’의 EmuCap 연결을 제거했습니다. 서버는 이전에 저장된 예약을 불러오거나 실행하지 않습니다.
- 채팅 세션·접속 기록·오류 진단·접근 제한·권위 문서와 브라우저 연결, 일반 대화 오류 이어가기, 현재 탭 우클릭 해제는 유지합니다.
- 아래 버전별 기록에 나오는 삭제 기능과 브라우저 확장은 최신 버전에 적용되지 않습니다.

### 0.9.11 자동 입력 복구 상태 우선순위

- 사용자가 실행한 예약 작업은 같은 탭의 일반대화 시간초과 복구 상태보다 우선합니다. 해당 탭에 다른 자동 입력이 실제 실행 중이지 않다면 `recovering` 상태에서도 서버가 명령을 전달하고 애드온이 기존 복구를 취소한 뒤 예약 프롬프트를 실행합니다.

### 애드온 0.4.28 브라우저 호환성 확대

- Chrome·Opera·Vivaldi·Firefox용 애드온을 제공합니다. Chrome·Opera·Vivaldi는 Chromium용 manifest를 사용하고, Firefox는 background script와 Gecko용 manifest를 사용합니다.
- 공통 자동입력·브라우저 heartbeat·시간초과 복구 소스는 브라우저별로 복제하지 않고 Firefox 패키지에 빌드 때 조립합니다.

### 0.9.10 자동 입력 및 애드온 안정화

- 자동 입력 대기열·실행/정지 상태 표시와 입력 폼 배치를 정리하고 종료 시간 입력을 제거했습니다.
- 자동 입력 시작 및 해당 실행의 시간초과 복구 시 입력창에 남은 초안을 예약 프롬프트 또는 이어가기 문구로 교체해 전송합니다.
- Chrome·Opera·Vivaldi·Firefox 애드온 `0.4.28`의 우클릭 금지 해제는 체크한 현재 탭에만 적용됩니다.

웹쫀쿠는 Windows 로컬 파일시스템과 PowerShell을 Codex·ChatGPT에 제공하는 1인용 저부하 Streamable HTTP MCP 도구입니다.

UI(`webjku`)는 C# .NET Framework 4.8, 서버(`wejksv`)는 Rust로 만든 독립 프로세스입니다. UI를 닫아도 서버와 서버가 시작한 작업은 계속 유지되며, UI를 다시 열면 현재 상태를 읽어 표시합니다.

## 기본 구성

- MCP 주소: `http://127.0.0.1:32147/wjk`
- MCP 전송은 실제 Streamable HTTP 수명주기를 사용합니다. POST는 도구 실행 전에 길이가 정해지지 않은 `text/event-stream` 응답을 먼저 열고, 결과 JSON-RPC 이벤트를 전송한 직후 스트림을 닫습니다. GET은 세션별 서버 이벤트 스트림을 하나 유지하며 재연결과 충돌을 검사하고, DELETE는 세션과 열린 스트림을 함께 종료합니다. 초기화 때 `Mcp-Session-Id`를 발급하고 이후 요청·알림에서 세션과 프로토콜 버전을 검증합니다. 세션은 최대 512개이며 유휴 세션을 단계적으로 정리하되 열린 SSE와 실행 중 호출은 제거하지 않습니다. 전부 사용 중이면 새 초기화를 503으로 거절하며 실제 압력·정리·거절 수치는 관리 상태에만 유지하고 UI 메뉴에는 표시하지 않습니다.
- 외부 OAuth 주소 예시: `https://your-domain.example/wjk`
- 서버 바인딩: `127.0.0.1` 전용
- UI 기능: 서버 시작·중지·재시작, 채팅 세션·접속 기록, 오류 진단·환경 점검·CSV 리포트 저장, 웹쫀쿠 권위 문서 조회, 디렉터리별 읽기/쓰기 접근 제한
- 브라우저 확장으로 ChatGPT 탭을 닫으면 다른 브라우저에 열려 있지 않은 비활성 연결 행을 `채팅 세션`에서도 자동 정리합니다. 진행 중인 도구 호출과 브라우저에 연결되지 않은 일반 MCP 세션은 유지합니다.
- UI 창의 닫기(X)는 프로세스를 종료하지 않고 작업표시줄 알림 영역으로 숨깁니다. 트레이 아이콘을 두 번 누르거나 `웹쫀쿠 열기`로 복원하고, 메뉴의 `UI 종료`로만 UI를 완전히 종료합니다.
- 자동 실행: Windows 시작 시 UI가 아니라 `wejksv` 서버만 실행
- 파일 권한: 기본값과 목록 밖 경로는 전체 허용입니다. 왼쪽 `접근 제한`에 추가한 경로와 그 하위에만 규칙을 적용합니다. 새 항목은 읽기·쓰기가 모두 체크되어 있으며, 제한할 권한의 체크를 끕니다. `읽기`만 켜면 읽기 전용이고, `C:\`를 추가해 둘 다 끄면 C 드라이브 전체를 차단합니다. 중첩 경로는 가장 구체적인 규칙이 우선하며 심볼릭 링크·junction의 실제 경로도 확인합니다.

기본 compact 모드는 16개 도구를 제공합니다. `open_workspace`가 프로젝트 지침 확인과 작업공간 등록을 함께 처리하며, 중복이던 `project_instructions`는 full 호환 모드에만 남겼습니다. 여러 파일의 추가·수정·삭제·이동은 `apply_patch` 한 번으로 묶을 수 있고, 디렉터리·복사 작업은 `path_operation`, PowerShell은 `exec_command`, 백그라운드 작업 관리는 `process_control`이 담당합니다. 번역과 번역 검수는 각각 전용 일괄 도구가 현재 묶음 저장·체크포인트 갱신·다음 묶음 반환을 한 호출로 처리합니다. 큰 변경은 `workflow_inspect`로 대상 해시·지침·검증 명령을 고정한 뒤 `workflow_apply`로 적용할 수 있습니다.

### 0.9.9 선택형 EmuCap 연동

- 왼쪽 `기타 설정`에서 EmuCap 프로젝트 폴더, 배포 폴더 또는 `emucap-mcp.exe` 경로를 지정할 수 있습니다. 경로가 비어 있으면 EmuCap을 실행하거나 도구를 노출하지 않습니다.
- 유효한 경로를 저장하면 서버 재시작 때 EmuCap Control과 Tracking MCP를 자식 프로세스로 초기화하고, 각각 `emucap_*`, `emucap_track_*` 이름으로 기존 웹쫀쿠 도구 목록에 합칩니다. Control은 `emucap_bootstrap`, Tracking은 `emucap_track_bootstrap`부터 사용합니다.
- 프로젝트 빌드 구조의 `target\release`, 배포 구조의 루트 또는 `bin`을 지원합니다. Control 실행 파일은 필수이며 Tracking 실행 파일이 있으면 함께 연결합니다.
- 잘못되거나 사라진 외부 경로는 웹쫀쿠 서버 전체를 중단시키지 않습니다. EmuCap 도구만 비활성화하고 `기타 설정`과 `오류 진단`에 원인을 표시합니다.
- EmuCap, 에뮬레이터, BIOS와 게임 파일은 웹쫀쿠 배포본에 포함하지 않습니다. 사용자가 관리하는 외부 설치를 연결만 하며 웹쫀쿠가 해당 파일을 수정하거나 삭제하지 않습니다.

- 검색은 배포본에 포함된 ripgrep(`rg 15.2.0`)을 우선 사용합니다. 개발용 `dist\wejksv` 또는 Rust `target` 아래에서 실행할 때도 프로젝트의 `tools\rg.exe`를 찾아 사용하므로 PATH에 ripgrep이 없어도 검색할 수 있습니다.
- `read_text_files`와 `search_files_batch`는 작업 모드에 따라 일괄 크기와 실제 동시 실행 수를 함께 조절합니다. 속도 우선은 최대 64개/동시 8개, 균형은 최대 32개/동시 4개, 안정성 우선은 최대 10개/동시 1개이며 전체 반환 문자 예산은 각 모드의 상한으로 제한됩니다. 일부 요청이 실패해도 같은 묶음의 나머지 요청은 계속 처리합니다.
- 디렉터리 검색 중 깨진 reparse 파일, 사라진 하위 경로 또는 접근 불가 파일을 만나도 정상 검색 결과는 버리지 않습니다. 해당 항목만 건너뛰고 `skipped_inaccessible=true`와 경고 내용을 함께 반환합니다.
- 여러 파일 패치가 실패하면 실제로 변경이 완료된 파일만 역순으로 복구합니다. 첫 쓰기가 실패해 아무 파일도 바뀌지 않은 경우 불필요한 롤백 쓰기를 시도하지 않습니다.
- Windows에서 파일 이동·삭제 중 다른 프로세스의 일시적인 공유 잠금(오류 32·33)을 만나면 짧게 재시도하고, 잠금이 계속될 때만 실패로 반환합니다.
- `translation_batch`는 줄 대응 번역을 새로 만들거나 이어갈 때만 사용합니다. `start`가 원문·현재 번역을 `[행, 원문, 번역]` 배열로 묶어 반환하고, 이후 `commit_next` 한 번이 현재 번역 저장·완료선 기록·다음 묶음 반환을 모두 수행합니다.
- `translation_review_batch`는 이미 존재하는 줄 대응 번역을 검수할 때만 사용합니다. 오류가 없으면 묶음 전체를 `pass`로 기록하고, 오류가 있으면 수정 행만 보내 저장과 다음 묶음 조회를 한 번에 끝냅니다.
- 두 전용 도구는 기본 250행, 최대 1,000행을 처리하며 문자 예산 안에서 자동으로 묶음을 줄입니다. 체크포인트는 대상 옆 JSON 장부에 저장되고 오래된 배치 ID, 작업 중 원문·번역문 외부 변경, 누락된 번역 행을 기록 전에 거부합니다. 응답이 끝나면 같은 경로로 `start`를 다시 호출해 미확정 묶음부터 재개합니다.
- `show_changes`는 Git 저장소의 staged·unstaged 변경을 요청할 때만 계산하며 상시 인덱스나 감시 작업을 만들지 않습니다.
- 대상 경로에 적용되는 `AGENTS.md`를 상위 폴더부터 자동 탐색합니다. AI는 프로젝트별로 지침 본문을 한 번 읽고 digest를 계속 재사용하며, 일반 조회에는 짧은 변경 알림만 붙습니다. 지침이 바뀌면 변경·삭제·명령 도구가 자동으로 재확인을 요구합니다.
- 서버 시작이 실패하면 UI에 원인과 `%LOCALAPPDATA%\webjk\wejksv-error.log` 경로가 표시됩니다.
- 일반 파일 쓰기와 문자열 치환은 임시 파일을 완전히 기록한 뒤 원자적으로 교체합니다. 중간 실패 시 기존 파일을 보존합니다.
- 변경 도구에 고유 `request_id`를 보내면 pending/completed/failed 영수증을 먼저 원자 저장합니다. 같은 ID·같은 인수의 재전송은 저장된 결과를 반환하고, 다른 인수 재사용이나 중단 후 상태가 불명확한 pending 재실행은 안전하게 거부합니다. 영수증은 7일·최대 512건을 유지합니다.
- `workflow_inspect`/`workflow_apply` 2단계 흐름은 선언하지 않은 파일 변경, 검사 후 파일 또는 `AGENTS.md` 변경을 적용 전에 거부합니다. Rust·Node·Python·Go·.NET 프로젝트 검증을 자동 선택하며 검증 실패 시 해당 패치의 `undo_id`로 즉시 되돌립니다.
- 실행 명령에는 부모 프로세스의 토큰·암호·API 키와 시작 주입 환경변수를 넘기지 않습니다. Windows에서는 실행 프로세스를 Job Object에 묶고 `KILL_ON_JOB_CLOSE`를 적용하며, Job Object를 만들 수 없는 환경에서는 기존 프로세스 트리 종료를 fallback으로 사용합니다. 긴 표준 출력과 오류 출력은 전체를 메모리에 쌓지 않고 처음과 끝만 보관하며 중간 생략량을 표시합니다.
- `오류 진단` 탭은 최근 진단 요약을 최대 10,000건까지 영속 보관하며 원문과 명령 출력은 저장하지 않습니다. 웹쫀쿠 구현·실행환경에서 고쳐야 할 예상 밖 실패는 `오류`, 파일 없음·잘못된 인수·권한 거부처럼 요청을 바꾸면 해결되는 실패는 `경고`로 구분합니다. `CSV 리포트 저장`은 현재 표를 Excel 호환 UTF-8 CSV로 사용자가 고른 위치에 저장합니다. `환경 점검`은 설정 분리·원자적 저장·서버 포트·자식 환경 보호·OAuth 저장소·ripgrep·서버 런타임·배포 구성·실행 파일 SHA-256을 로컬에서 검사합니다.
- 디렉터리 커서 범위 초과, 패치 형식 오류, 중복 `request_id` 충돌과 workflow 대상·범위·만료 검증 거부도 `경고`로 분류합니다. 기존에 오류로 저장된 같은 기록은 다음 서버 시작 때 내용을 보존한 채 재분류합니다. workflow 저장 파일의 읽기 실패·손상, 영수증 저장 실패와 롤백 실패는 계속 `오류`로 남습니다.
- `채팅 세션` 탭은 ChatGPT가 도구 호출에 제공하는 익명 세션 ID를 기준으로 작업 중·최근 활동·대기 상태와 최근 도구를 표시합니다. 브라우저에 열려 있기만 하고 도구를 호출하지 않은 채팅은 표시되지 않습니다.
- `권위 문서` 탭은 웹쫀쿠가 MCP 초기화 때 클라이언트에 실제로 전달하는 기본 지침을 읽기 전용으로 표시합니다. C# 리소스는 빌드 때 권위 원문에서 자동 생성하므로 같은 버전 안에서 서로 달라지지 않습니다.
- OAuth 암호는 UI에서 `갱신 | 표시 | 복사` 순서로 관리합니다. 갱신한 암호는 설정 파일에 즉시 저장되고 다음 서버 재시작부터 승인 페이지에 적용되며, 이미 발급된 OAuth 접속 토큰은 유지됩니다.
- 메인 화면의 작업 모드 선택에서 `속도 우선 / 균형 / 안정성 우선`을 고를 수 있습니다. 설정은 다음 서버 재시작부터 적용되며 MCP 도구 수는 바뀌지 않습니다. 속도 우선은 최대 64개·동시 8개/8만 자, 기본값인 균형은 최대 32개·동시 4개/6.4만 자(기본 반환 예산 4.8만 자), 안정성 우선은 최대 10개·동시 1개/3만 자로 동작합니다. 원자적 저장, `AGENTS.md` digest 확인, 안전한 undo, 패치 사전 검증 같은 핵심 안전장치는 모든 모드에서 동일하게 유지합니다.
- 작업공간 등록과 일반 undo 이력은 `%LOCALAPPDATA%\webjk\state`에 원자적으로 저장합니다. 작업공간 ID와 undo는 24시간 TTL 안에서 서버 재시작 뒤에도 복구되며, undo는 기존과 같이 최근 32건·원본 16MiB 한도와 현재 파일 SHA-256·`AGENTS.md` digest 검증을 통과해야 실행됩니다.
- 배포 ZIP의 `tools\safe_update.ps1`은 새 패키지 SHA-256 검증 → 서버 정상 종료 → 바이너리 교체 → `/healthz` 버전 확인 순으로 업데이트하고, 실패하면 이전 바이너리를 복구해 다시 실행합니다. `-VerifyOnly`를 주면 파일을 바꾸지 않고 ZIP 무결성만 확인합니다.
- 모든 도구는 MCP Apps 위젯이 아닌 일반 MCP 도구로 등록됩니다. Apps `_meta`, `ui.resourceUri`, `openai/outputTemplate`, 도구 상태 문구와 `execution`을 descriptor에 넣지 않습니다. `taskSupport`는 생략 시에도 MCP 기본값이 `forbidden`이므로 장기 Task 실행은 허용되지 않습니다. 각 도구에는 사람이 읽는 `title`과 실제 구조를 표현하는 `outputSchema`를 제공합니다. 성공 결과는 모델이 사용하는 `structuredContent`에만 실제 데이터를 두고 사용자에게 노출될 수 있는 텍스트 `content`는 빈 배열로 반환합니다. 실패만 `isError=true`와 짧은 오류 텍스트를 반환합니다. ChatGPT 자체가 표시하는 도구 사용 표시 여부는 클라이언트 UI 영역이므로 서버가 강제로 숨기지는 않습니다.

기존 개별 도구 이름이 필요한 클라이언트는 서버를 시작하기 전에 `WEBJK_TOOL_MODE=full`을 설정할 수 있습니다. Full 모드는 기존 27개 호환 도구와 8개 전문 조회 도구(총 35개)를 제공하며, 기본값은 더 가벼운 Compact 16개입니다. 두 모드 모두 2단계 작업 흐름과 전문 조회의 혼합 일괄 실행을 제공합니다.

### 애드온 0.4.5 연결 끊김 이어가기

- 기존 전송 시간 초과뿐 아니라 ChatGPT의 `연결이 끊어졌습니다. 전체 답변을 기다리는 중입니다` 상태도 같은 자동 이어가기 대상으로 감지합니다.
- 늦은 원래 답변을 위한 5초 유예, 사용자 초안 보호와 한 번만 재전송하는 제한은 그대로 적용됩니다.

### 0.9.8 애드온 팝업 토글

- Chrome 애드온 0.4.4 팝업의 `자동 프롬프트` 영역에 `전송 시간 초과 이어가기` 토글을 추가했습니다.
- 기본값은 켜짐이며 끄면 시간 초과를 감지해도 내장 이어가기 문구를 보내지 않고 해당 자동 입력을 오류로 종료합니다.

### 0.9.7 전송 시간 초과 이어가기 내장

- 자동 입력 화면에서 `전송 실패` 복구 문구와 대기시간 입력을 제거하고 `입력 내용`을 전체 너비 66px 상자로 표시합니다.
- 애드온 0.4.3이 ChatGPT의 전송 시간 초과를 감지하면 5초간 늦은 원래 답변을 기다린 뒤 고정 문구 `전송 시간 초과 이어가기`를 한 번 전송합니다.
- 대기 중 원래 답변이 시작되면 이어가기를 취소하고, 사용자가 입력한 다른 초안은 덮어쓰지 않습니다.
- MCP 도구가 경로만 반환한 파일 없음·기존 파일 충돌 같은 입력 거절은 도구 종류와 관계없이 진단 경고로 분류합니다.

### 0.9.6 자동 입력 높이 정돈

- 자동 입력의 기존 상단 브라우저 목록은 늘리고 하단 예약 목록은 줄여 실제 표시 높이를 각각 166px로 통일했습니다.
- `입력 내용`과 `전송 실패` 텍스트박스는 각각 66px로 통일했습니다. 남는 세로 공간은 목록을 불필요하게 늘리지 않고 아래 여백으로 유지합니다.
- 대상 채팅과 반복 횟수 입력 폼은 버튼과 같은 32px 높이로 통일하고 글자를 세로 중앙에 맞췄습니다. 반복 횟수 숫자는 왼쪽 8px 여백을 두며 위·아래 화살표가 외곽 프레임에 잘리지 않도록 안쪽 높이와 오른쪽 여백을 맞췄습니다.
- Chrome 애드온에는 변경이 없어 버전 `0.4.2`를 유지합니다.

### 0.9.5 접근 제한·자동 입력·진단 정리

- 저장 전 접근 제한 목록을 주기적 서버 상태 갱신이 덮어쓰던 문제를 수정했습니다. 추가한 행과 체크 변경은 저장하거나 직접 삭제할 때까지 유지됩니다.
- 새로 추가한 경로는 읽기·쓰기가 모두 체크된 상태로 시작합니다. 제한하려는 권한의 체크를 끈 뒤 저장합니다.
- 자동 입력의 브라우저 목록은 세 행이 보이도록 넓히고 채팅 제목을 앞쪽에 배치했습니다. 실행 설정은 두 행으로 정리하고 `입력 내용`과 `전송 실패`는 나란한 동일 크기 4줄 입력 상자로 통일했습니다.
- 프로그램 창은 기본 높이와 최소 높이를 모두 800px로 맞췄습니다. 기본 너비는 1000px, 최소 너비는 900px입니다.
- 입력이 잘못된 `apply_patch`, 누락 경로 검색, 만료된 `undo_edit`, 비 UTF-8 텍스트 패치와 잠긴 파일 같은 예상 가능한 요청 실패가 서버 오류로 집계되지 않도록 했습니다. 기존에 오분류된 같은 기록도 서버 시작 시 경고로 바로잡되 실제 I/O·롤백 장애는 오류로 유지합니다.
- Chrome 애드온에는 변경이 없어 버전 `0.4.2`를 유지합니다.

### 0.9.4 선택 경로 접근 제한

- 기존 허용 목록 방식 대신 선택 경로에만 적용되는 접근 제한 방식으로 변경했습니다. 목록 밖 경로는 항상 허용합니다.
- 새로 추가한 경로는 읽기·쓰기 모두 꺼진 완전 차단 상태이며, 체크박스로 읽기 전용 또는 필요한 권한을 허용할 수 있습니다.
- 메뉴 이름을 `경로 제한`에서 `접근 제한`으로 변경했습니다. Chrome 애드온은 `0.4.2`를 유지합니다.

### 0.9.3 자동 입력 레이아웃 개선

- `입력 내용` 편집 상자는 4줄, 이름을 줄인 `전송 실패` 편집 상자는 2줄이 보이도록 높이와 여백을 조정했습니다.
- 전송 실패 대기시간을 별도 묶음으로 정렬해 작은 창에서도 입력 상자나 안내 문구와 겹치지 않습니다.
- 경로 제한과 자동 입력을 포함한 UI 버튼 폭을 문구 길이에 맞춰 계산해 글자가 잘리지 않습니다.
- Chrome 애드온에는 변경이 없어 버전 `0.4.2`를 유지합니다.

### 0.9.2 세션 압력 UI 제거

- MCP 세션 압력 배너와 상단 요약의 MCP 연결·보관 수치를 모든 메뉴에서 제거했습니다.
- 서버의 실제 세션 제한·정리·거절 보호와 `/healthz` 상태값은 그대로 유지합니다.
- Chrome 애드온에는 변경이 없어 버전 `0.4.2`를 유지합니다.

### 0.9.1 UI 메뉴 정리

- MCP 세션 압력은 `접속 기록`과 `오류 진단`에 표시합니다.
- 별도 `브라우저` 메뉴를 없애고 열린 브라우저 목록을 `자동 입력` 상단에 배치했습니다. 이 화면에서는 공통 서버 메뉴 대신 브라우저 목록을 표시합니다.
- `경로 제한`을 `오류 진단` 바로 아래로 옮기고 `권위 문서`를 마지막 메뉴로 배치했습니다. 권위 문서 화면에서는 공통 서버 메뉴를 숨깁니다.
- 기존 `자동 프롬프트` UI 명칭은 `자동 입력`으로 통일했습니다. Chrome 애드온은 변경하지 않아 버전 `0.4.2`를 유지합니다.

### 0.9.0 안전 작업·경로·세션 고도화

- 변경 영수증, drift 차단형 2단계 적용·검증·자동 rollback, 실제 MCP 호출 수명 기반 세션 압력 제어를 추가했습니다.
- UI의 `채팅 세션`에 압력·여유·실행 호출·정리·거절 지표를 표시하고, `경로 제한`에서 여러 디렉터리의 읽기/쓰기를 별도로 저장할 수 있습니다.
- Chrome 애드온에는 변경이 없어 버전 `0.4.2`를 유지합니다.

### 0.6.9 경량 작업 기능

- `open_workspace`는 프로젝트를 한 번 열고 반환된 `@작업공간ID/상대경로`를 24시간 재사용합니다. 서버가 재시작되면 등록은 초기화되며, 절대 경로는 계속 사용할 수 있습니다.
- 명령 출력의 연속 중복 행은 횟수 표기로 압축됩니다. 백그라운드 출력은 `next_output_cursor`를 다음 호출의 `output_cursor`로 보내면 새 내용만 받습니다.
- 제한을 넘어 잘린 명령 출력의 원문은 `%LOCALAPPDATA%\webjk\tool-output`에 저장되고 결과의 artifact 경로로 반환됩니다. 7일이 지났거나 최신 128개를 넘은 파일은 서버 시작 시 정리됩니다.
- `apply_patch`(full 모드에서는 `write_text_file`, `replace_text` 포함)는 `undo_id`를 반환합니다. `undo_edit`는 편집 뒤 파일이 바뀌지 않았을 때만 안전하게 되돌립니다. 이력은 메모리에서 최근 32건·원본 16MiB 한도로 유지되며 서버 재시작 시 초기화됩니다.
- 명령 출력의 비밀정보를 바꾸거나 가리는 기능은 넣지 않았습니다. 기존 자식 프로세스 환경변수 격리와 배포 ZIP 비밀정보 검사는 그대로 유지됩니다.

### 0.6.10 소스 정리

- compact에서는 `project_instructions`를 제외해 도구를 14개로 줄였습니다. 기존 클라이언트를 위한 full 모드에는 계속 제공됩니다.
- 배포에 쓰이지 않던 구형 Python 서버와 중복 회귀 테스트를 제거했습니다. Python은 실제 Rust EXE 호환 시험과 배포 보조 스크립트에만 사용됩니다.
- 상태 조회는 전체 도구 스키마를 다시 만들지 않으며, 진단 집계·descriptor 할당·출력 버퍼와 불필요한 async 경로를 정리했습니다.
- 빌드는 Rust release 캐시를 재사용하므로 첫 빌드 뒤의 반복 빌드가 더 빨라집니다.

### 0.6.11 UI 정리

- 왼쪽 `웹쫀쿠` 브랜드의 쿠키를 글꼴 이모지가 아닌 실행 파일 내장 컬러 아이콘으로 표시합니다.
- 서버와 UI의 제품·파일 버전 및 배포 ZIP 이름을 `0.6.11`로 통일했습니다.

### 0.6.12 작업 모드 프리셋

- UI에 `속도 우선 / 균형 / 안정성 우선` 작업 모드를 추가했습니다. 기본값은 `균형`이며 일반적인 GPT 로컬 작업의 권장 프리셋입니다.
- 작업 모드 셀렉트에는 UI와 같은 흰 배경·보더 색상의 툴팁을 적용해 세 모드의 용도와 일괄 처리 한도를 한 번에 비교할 수 있습니다.
- 서버는 선택한 모드에 따라 `read_text_files`와 `search_files_batch`의 스키마·실행 상한·기본 반환 예산을 함께 조정합니다. 도구 수는 compact 14개/full 25개 그대로입니다.
- `/healthz`와 관리 상태에 현재 `work_profile`과 실제 batch 상한을 표시해 실행 중 정책을 바로 확인할 수 있습니다.

### 0.6.13 장기 작업 안정성·실행 성능

- 일괄 읽기·검색을 bounded concurrency로 실제 병렬 실행합니다. 속도/균형/안정성 모드는 각각 동시 8/4/1개를 사용하면서 기존 총 반환 문자 예산을 유지합니다.
- `open_workspace` 등록과 일반 `undo_edit` 이력을 사용자별 state 디렉터리에 durable하게 저장해 서버 재시작 뒤에도 24시간 TTL 안에서 복구합니다.
- PowerShell 자식 프로세스를 Windows Job Object에 묶어 timeout·중지·서버 종료 시 하위 프로세스까지 정리하고, Job Object 사용이 불가능하면 기존 process-tree 종료로 fallback합니다.
- 도구 오류에 typed user-error 분류를 도입했습니다. 우선 `not found`와 필수 인수 오류부터 타입 기반 경고로 분류하며 기존 문자열 분류는 호환 fallback으로 유지합니다.
- 배포 ZIP에 `tools\safe_update.ps1`을 포함하고 빌드 시 `-VerifyOnly` 무결성 검사를 자동 수행합니다.

### 0.6.2 성공 도구 출력 최소화

- 성공한 MCP 도구 호출은 사용자 화면에 노출될 수 있는 텍스트 `content`를 빈 배열로 반환하고 실제 결과 데이터는 `structuredContent`에만 둡니다. 모델은 기존과 동일하게 결과를 사용할 수 있지만 성공 결과 요약 텍스트가 중복 노출되는 현상을 줄입니다.
- 실패한 도구 호출은 원인을 확인할 수 있도록 기존처럼 `isError=true`와 짧은 오류 텍스트를 유지합니다.
- ChatGPT 자체가 표시하는 도구 사용/활동 행은 클라이언트 UI 영역이므로 MCP 서버에서 강제로 숨기지는 않습니다.

### 0.6.3 오류 진단 영속화

- UI의 `오류 진단` 기록을 `%LOCALAPPDATA%\webjk\state\diagnostics.json`에 원자적으로 저장해 서버 재시작·업데이트 뒤에도 복구합니다.
- 오류·경고·정보 기록은 최근 최대 `10,000`건을 유지하고 한도를 넘으면 가장 오래된 항목부터 제거합니다.
- UI에서 진단 기록을 지우면 메모리와 디스크 기록을 함께 비웁니다.
- `/healthz`에서 `durable_state.diagnostics=true`와 `limits.diagnostic_max_records=10000`을 확인할 수 있습니다.

### 0.7.0 브라우저 연동

- 로컬 전용 `/browser/heartbeat`, `/browser/state`, `/browser/disconnect` API를 추가하고 15초 heartbeat TTL로 Chromium·Firefox 확장 연결 상태를 관리합니다.
- 확장이 연결된 동안만 WinForms 왼쪽 메뉴의 다섯 번째 `브라우저` 탭을 표시합니다. 탭에는 확장 버전, 마지막 heartbeat, ChatGPT 채팅 제목, URL과 conversation ID가 표시됩니다.
- 새 MCP 세션의 첫 도구 호출 시 최신 활성 브라우저 대화를 연결합니다. ChatGPT conversation ID와 MCP 세션 ID는 직접 비교하지 않으며, 연결 뒤 같은 conversation ID의 제목만 갱신합니다.
- `채팅 세션` 표는 연결된 실제 ChatGPT 제목을 우선 표시하고, 연결 정보가 없으면 기존 `채팅 N` 이름을 그대로 사용합니다.

### 0.7.1 MCP 연결 지표 정리

- `/healthz`와 관리 상태에서 실제 열린 SSE 연결은 `active_mcp_sse_connections`, 보관 중인 전송 세션 레코드는 `mcp_session_records`로 분리합니다. 기존 `mcp_sessions`는 실제 SSE 연결 수를 반환합니다.
- SSE가 열려 있지 않은 유휴 전송 세션은 15분 뒤 자동 정리합니다. 실제 열린 SSE 세션은 기존 24시간 상한을 유지합니다.
- UI 상단 상태 요약은 `MCP <실제 연결>연결/<보관 레코드>보관`으로 두 값을 구분해 표시합니다.

### 0.7.2 자동 정리 안전성

- 완료 도구 행을 DOM에서 삭제하지 않고 `display: none`으로만 숨겨 React가 관리하는 답변 영역을 보존합니다.
- 자동 정리를 끄면 이미 숨긴 완료 행은 그대로 유지하고, 이후 새 완료 행부터 정리를 중단합니다.
- 숨겨진 행 자체가 실제 답변 내용으로 바뀌면 자동 정리 설정과 관계없이 표시 상태를 복구해 답변 손상을 막습니다.

### 0.7.3 최신 완료 행 보호 삭제

- 현재 채팅 DOM의 가장 마지막 완료 도구 행 하나는 항상 화면에 유지하고, 그보다 앞선 완료 행만 실제 DOM에서 삭제합니다.
- 새 완료 행이 생기면 보호 대상이 새 행으로 이동하며 이전 완료 행만 삭제됩니다.
- 완료 행 노드만 삭제하고 assistant turn, `article`, 빈 상위 wrapper는 연쇄 삭제하지 않습니다.
- 자동 정리를 끄면 이미 삭제한 행은 복원하지 않고 이후 삭제만 중단합니다.

### 0.7.4 빈 완료 wrapper DOM 정리

- 이전 완료 행을 삭제한 뒤 완전히 비어 있는 중간 wrapper만 `article`/`main` 경계 전까지 DOM에서 함께 삭제해 빈 줄과 잔여 DOM 누적을 줄입니다.
- 실제 답변, 컨트롤 또는 미디어가 남은 wrapper와 assistant turn 경계는 보존합니다.
- 안전 업데이트가 headless 서버를 숨김 창으로 재시작해 빈 콘솔창이 나타나지 않도록 수정했습니다.
- Chrome 확장 목록과 툴바 아이콘을 웹쫀쿠 쿠키 아이콘으로 통일했습니다.

### 0.8.0 자동 프롬프트 1차 초안

- UI의 `자동 입력` 탭에서 현재 열려 있는 ChatGPT 채팅, 프롬프트와 실행 횟수(1~100회)를 지정해 대기열에 추가할 수 있습니다. 추가만으로 전송되지 않으며 해당 행의 `실행` 버튼을 눌러 시작합니다.
- 서버가 `%LOCALAPPDATA%\webjk\state\auto-prompts.json`에 작업 큐를 원자적으로 저장하며, 애드온 heartbeat가 실행할 명령을 가져가 대상 탭에 입력·전송합니다.
- 애드온은 새 assistant 답변이 시작된 뒤 생성 중 표시가 사라지고 대화 DOM이 10초 이상 변하지 않을 때만 1회를 완료합니다. 시작을 30초 안에 확인하지 못하면 오류로 멈춥니다. 생성이 시작된 뒤에는 1분마다 생존 보고를 보내므로 작업 시간에 고정 2시간 제한이 없고, 생존 보고가 10분 동안 완전히 끊긴 경우에만 오류로 전환합니다.
- 동일 명령 ID의 중복 전송을 막고 완료 보고가 서버에 도착하지 않으면 로컬 확장 저장소에 보관해 다음 heartbeat에서 다시 보고합니다.
- 대상 탭이 닫혀 있으면 예약을 기다리고, 같은 탭이 다른 conversation ID로 이동하면 자동으로 일시정지합니다. 한 탭에는 한 작업만 순차 실행합니다.
- 대상 ChatGPT 입력창에 사용자가 작성 중인 내용이 있으면 덮어쓰지 않고 작업을 오류 상태로 멈춥니다.
- 실행하면 버튼이 `정지`로 바뀝니다. `정지`와 `취소`는 이미 생성 중인 ChatGPT 답변을 강제로 중단하지 않으며 현재 1회가 끝난 뒤 다음 실행을 막습니다. 정지 완료 후 버튼은 다시 `실행`으로 바뀝니다.
- 최초 실행 시각, 반복 간격과 종료 시간은 UI에서 사용하지 않습니다. 각 회차는 이전 답변 완료와 10초 안정화를 확인한 직후 이어집니다.

### 0.8.1 웹쫀쿠야호 완료 모드

- `자동 프롬프트` 화면에 `웹쫀쿠야호 모드` 선택을 추가했습니다. 선택하면 100% 완료 전에는 종료 문구를 사용하지 않고 완료 시 마지막 줄에만 출력하도록 지시하는 기본 프롬프트를 자동으로 채웁니다.
- 이 모드에서는 횟수를 무제한으로 전환하고, 완료된 매 답변의 마지막 비어 있지 않은 줄이 정확히 `웹쫀쿠야호`인지 애드온에서 검사합니다.
- 문구가 답변 중간이나 설명에 포함된 경우에는 종료하지 않습니다. 정확히 일치하면 남은 예약 조건보다 우선해 `조건 달성`으로 끝내고, 일치하지 않으면 지정 간격 뒤 같은 프롬프트를 다시 전송합니다.
- 일반 자동 프롬프트는 선택을 끈 상태에서 기존 횟수·예약 방식으로 계속 사용할 수 있습니다.

### 0.8.2 전송 시간초과 자동 복구

- `자동 프롬프트` 화면에 별도 `전송 실패 복구` 프롬프트와 대기시간(5초~60분)을 추가했습니다. 기본값은 중단 상황과 오류를 점검한 뒤 이어서 작업하도록 요청합니다.
- ChatGPT의 `메시지 전송 시간이 초과되었습니다. 다시 시도해 주세요.` 표시를 정확히 감지하면 설정한 시간 동안 늦은 원래 응답을 먼저 기다립니다.
- 대기 중 원래 답변이 시작되면 복구 전송을 취소하고 그 답변을 정상 추적합니다. 계속 멈춰 있을 때만 복구 프롬프트를 한 번 전송하며, 복구 전송까지 실패하면 반복 전송하지 않고 오류로 종료합니다.
- 입력창에 원래 프롬프트가 남아 있는 경우에만 안전하게 교체하며, 사용자가 작성한 다른 내용이 있으면 덮어쓰지 않습니다.

### Chrome 애드온 0.3.4: 웹쫀쿠 애드온·우클릭 제한 해제

- Chrome에 표시되는 확장 이름을 `webjk-chrome-plugin`에서 `웹쫀쿠 애드온`으로 변경했습니다. 기존 설치 경로 호환성을 위해 기술 폴더명은 유지합니다.
- 팝업에 독립적인 `우클릭 금지 해제` 스위치를 추가했습니다. 처음 켤 때만 모든 웹사이트 접근 권한을 선택적으로 요청합니다.
- 승인 후 일반 웹페이지와 iframe에서 페이지의 우클릭 차단 이벤트를 선점하되 브라우저 기본 context menu 동작은 취소하지 않습니다.
- 최신 애드온에서는 전역 적용 대신 체크 당시의 현재 탭과 해당 사이트 권한에만 적용하며, 다른 탭에는 자동 주입하지 않습니다.
- 팝업의 기본 `ChatGPT 탭에서 자동으로 적용됩니다.` 문구는 제거하고 실제 상태 메시지가 있을 때만 영역을 표시합니다.

### Chrome 애드온 0.3.7: 채팅 이름 연결 안정화

- content script 응답이 없거나 갱신 중이어도 background가 현재 ChatGPT 탭 URL에서 conversation ID를 직접 복구하고 탭 제목을 대체값으로 사용합니다.
- 애드온 새로고침으로 이전 content script 컨텍스트가 무효화될 때 상태 전송 오류를 잡고 이전 전송 타이머를 중단합니다.
- URL 파서를 현재 페이지 전역과 완전히 분리하고, 예외 가능한 `URL`·`decodeURIComponent` 처리 없이 전달받은 ChatGPT URL 문자열에서 conversation ID를 직접 추출합니다.

### Chrome 애드온 0.3.8: 소스 구조 정리

- ChatGPT URL·conversation ID·제목 정규화와 우클릭 권한 패턴을 `shared.js` 한 곳으로 통합해 background/content/popup의 중복을 제거했습니다.
- 팝업의 모든 비동기 이벤트를 내부에서 완료·실패 처리해 권한 거부나 확장 갱신 중 실패가 처리되지 않은 Promise 오류로 남지 않게 했습니다.
- 기존 탭에 content script를 다시 주입할 때 `shared.js`를 먼저 주입하고, 우클릭 권한이 제거되면 저장 상태와 동적 스크립트도 자동으로 정리합니다.
- 패키지 검증이 애드온의 모든 실행 소스·문서·아이콘을 필수 파일로 확인하며, 팝업 권한·재주입·ON/OFF 전용 Chromium 테스트를 추가했습니다.

### Chrome 애드온 0.3.9: 탭 종료 수명주기 정리

- ChatGPT 탭 새로고침·종료의 `pagehide` 시점에 브라우저 상태 전송 타이머를 먼저 중단해 `Extension context invalidated` 오류 기록을 방지합니다.
- content script 메시지 응답 전체를 방어해 문서 종료와 background snapshot 요청이 겹쳐도 처리되지 않은 오류가 남지 않습니다.

### Chrome 애드온 0.3.11: 새 대화 전용 정리

- 도구 요청 DOM 정리는 `chatgpt.com`의 새 대화 화면에서 시작해 그 탭에서 처음 생성된 대화에만 적용합니다.
- 기존 대화 URL을 직접 열거나 다른 탭에서 기존 대화를 열면 이전 도구 행을 일괄 스캔·삭제하지 않습니다.
- 정리 중인 새 대화 탭에서 다른 conversation ID로 이동하면 즉시 DOM 정리를 중단하며, 브라우저 heartbeat와 채팅 제목 연결은 계속 유지합니다.

### Chrome 애드온 0.4.0: 자동 프롬프트 실행

- 모든 열린 ChatGPT 탭의 conversation ID, 제목과 `대기/생성 중/완료 확인 중` 상태를 heartbeat에 포함합니다.
- 웹쫀쿠 서버가 전달한 자동 프롬프트 명령을 지정된 탭에서만 실행하고, 답변 완료 또는 오류를 서버에 보고합니다.
- 자동 프롬프트 실행과 새 대화 전용 도구 요청 DOM 정리는 독립적으로 동작합니다.

### Chrome 애드온 0.4.1: 응답 종료 문구 감지

- 안정화가 끝난 최신 assistant 답변의 마지막 비어 있지 않은 줄을 검사하고 종료 문구 정확히 일치 여부를 서버에 보고합니다.
- 완료 보고 재전송이나 동일 명령 복구 때도 종료 문구 일치 결과를 함께 보존합니다.

### Chrome 애드온 0.4.4: 전송 시간 초과 이어가기 토글

- 팝업에서 자동 이어가기를 직접 켜거나 끌 수 있으며 설정은 확장 로컬 저장소에 유지됩니다.

### Chrome 애드온 0.4.5: 연결 끊김 이어가기

- `연결이 끊어졌습니다. 전체 답변을 기다리는 중입니다` 상태도 기존 시간 초과와 같은 이어가기 흐름으로 처리합니다.

### Chrome 애드온 0.4.3: 전송 시간 초과 이어가기 내장

- UI 설정 없이 애드온이 5초 유예 후 고정 문구 `전송 시간 초과 이어가기`를 한 번 전송합니다.
- 서버가 전달하는 구형 복구 문구·대기시간 값은 무시하며 늦은 원래 답변 우선과 사용자 초안 보호는 유지합니다.

### Chrome 애드온 0.4.2: 전송 시간초과 복구

- ChatGPT 전송 시간초과 문구를 감지하고 서버가 전달한 대기시간 후 복구 프롬프트를 한 번만 전송합니다.
- 늦게 시작된 원래 답변을 복구 전송보다 우선하며, 복구 중 상태도 브라우저 heartbeat에 보고합니다.

### 과거 브라우저 애드온 0.4.29 (0.9.13에서 제거)

- `browser-extension\webjk-chrome-plugin`에 Chrome·Opera·Vivaldi용 `웹쫀쿠 애드온` Manifest V3 확장 프로그램이 있습니다. 당시 애드온 버전은 `0.4.29`입니다. Vivaldi에서는 `vivaldi://extensions`에서 같은 폴더를 압축해제 확장으로 로드합니다.
- Firefox용 공통 패키지는 빌드 결과의 `browser-extension\webjk-firefox-plugin`과 `webjk-firefox-addon-0.4.29.xpi`로 제공됩니다. Firefox는 service worker 대신 background script를 사용합니다.
- 확장은 열린 모든 ChatGPT 탭의 대화 제목·URL·conversation ID·브라우저 종류와 생성 상태를 로컬 `127.0.0.1:32147` 서버에 heartbeat로 전달합니다. 서버는 15초 TTL로 연결을 판단하며, 애드온 팝업에 연결 여부를 표시합니다.
- MCP 세션 ID와 ChatGPT conversation ID는 직접 비교하지 않습니다. 새 MCP 세션이 시작될 때 최신 활성 브라우저 대화를 연결하고, UI의 채팅 이름에는 연결된 실제 ChatGPT 제목을 우선 표시합니다.

### Chrome 애드온 0.4.14: 장시간 실행과 기능 단순화

- 생성 중인 자동 입력은 1분마다 생존 보고를 보내며, 작업 자체에는 고정 2시간 제한을 두지 않습니다.
- 오류 가능성이 있던 `이전 도구 요청 정리` UI·설정·DOM 삭제 로직과 전용 테스트를 제거했습니다.

### Chrome 애드온 0.4.15: 연결 상태 표시

- 애드온 팝업 제목 오른쪽에 로컬 웹쫀쿠 서버의 실제 heartbeat 결과를 `🔗 연결됨`, `⛓️‍💥 연결 안 됨`으로 표시합니다.

### Chrome 애드온 0.4.17: 웹쫀쿠야호 복구 문구 유지

- 웹쫀쿠야호 모드 실행 중 응답 오류를 복구할 때는 완료 전 표식 금지와 100% 완료 시 마지막 줄 출력 조건을 이어가기 문구에 다시 명시합니다.

### Chrome 애드온 0.4.18: 실행 중 새로고침 복구

- 자동 입력 실행 상태를 탭의 `sessionStorage`에 보존해 애드온 업데이트·재주입 또는 페이지 새로고침 뒤에도 같은 명령의 답변 완료를 계속 추적합니다.
- 복구된 실행은 중복 전송하지 않고 기존 답변의 생성 종료·10초 안정화·웹쫀쿠야호 마지막 줄 조건만 이어서 판정합니다.

## 실행

개발 환경에서는 다음처럼 한 번 설치한 뒤 UI를 실행합니다.

```powershell
cd <repository-directory>
.\setup.ps1
dotnet run --project .\webjku-winforms\WebJku.csproj -c Release
```

서버만 실행하려면 다음 명령을 사용합니다. 설정은 기존 OAuth 값을 보존하기 위해 `%LOCALAPPDATA%\webjk\webjk.config.json`에 저장됩니다.

```powershell
cargo run --release --manifest-path .\wejksv-rust\Cargo.toml -- --headless
```

## 외부 OAuth 연결

외부 접속을 사용할 때만 HTTPS 리버스 프록시를 설정합니다.

1. 프록시가 `/wjk`와 OAuth 경로를 로컬 `127.0.0.1:32147`로 전달합니다.
2. 설정 파일의 `oauth.enabled`를 `true`로, `oauth.public_endpoint`를 외부 `https://도메인/wjk` 주소로 설정합니다.
3. ChatGPT 개발자 모드에서 해당 MCP 주소를 OAuth 방식으로 등록합니다.
4. 승인 화면에서 UI의 OAuth 암호를 입력합니다.

프록시는 `/wjk`, `/.well-known/oauth-protected-resource/wjk`, `/.well-known/oauth-authorization-server`, `/authorize`, `/approve`, `/token`, `/register`, `/revoke`를 같은 서버로 전달해야 합니다.

## Codex 연결 예시

```powershell
codex mcp add wejksv --url "http://127.0.0.1:32147/wjk"
```

## 배포본 만들기

```powershell
.\build.ps1
```

결과물 이름은 Cargo 패키지 버전을 자동 반영한 `release\webjku-<버전>-windows-x64.zip`입니다. ZIP 내부의 `VERSION.txt`에도 같은 버전이 기록됩니다. 압축을 풀고 같은 폴더의 `webjku.exe`를 실행하면 됩니다. UI·서버 실행 파일, 서버용 `tools\rg.exe`, ripgrep 라이선스, Chrome·Opera·Vivaldi용 `browser-extension\webjk-chrome-plugin`, Firefox용 `browser-extension\webjk-firefox-plugin` 및 Firefox `.xpi`를 한 ZIP으로 배포합니다. 친구 PC에는 Python이나 Rust 설치가 필요하지 않습니다.
설치를 돕는 AI에는 배포본의 `AI_INSTALL_GUIDE.md`를 먼저 읽게 하세요.
빌드가 끝나면 개발용 독립 UI 실행파일 `webjku.exe`도 프로젝트 루트에 생성됩니다. 이 파일은 `dist\wejksv\wejksv.exe`를 서버로 사용합니다.

실행 파일에는 제품명과 버전 리소스가 들어갑니다. 신뢰되는 코드서명 인증서가 있는 빌드 PC에서는 다음 환경변수로 Authenticode 서명을 적용할 수 있습니다.

```powershell
$env:WEBJK_SIGN_CERT_THUMBPRINT = "인증서 지문"
$env:WEBJK_TIMESTAMP_URL = "인증기관의 타임스탬프 서버 주소"
$env:WEBJK_REQUIRE_SIGNED = "1"
.\build.ps1
```

인증서가 없으면 빌드는 계속되지만 서명되지 않았다는 경고를 출력합니다. ZIP의 `SHA256SUMS.txt`에는 두 실행 파일의 SHA-256이 기록됩니다.
ZIP 생성 직전에는 개인 설정 파일, OAuth/소유자 토큰, 개인 Windows 경로, 개인 도메인과 개인 키가 들어갔는지 자동 검사합니다. 하나라도 발견하면 빌드가 실패하고 ZIP을 만들지 않습니다.

## 테스트

```powershell
cargo test --manifest-path .\wejksv-rust\Cargo.toml
dotnet run --project .\webjku-winforms-tests\WebJku.Tests.csproj -c Release
.\.venv\Scripts\python.exe .\tools\rust_compat_test.py .\dist\wejksv\wejksv.exe
```


## Third-party notices for the text engine

The following upstream notices are included in this packaged README to preserve the existing updater file allowlist.

### encoding_rs-0.8.44 - LICENSE-MIT

~~~text
Copyright Mozilla Foundation

Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
~~~

### encoding_rs-0.8.44 - LICENSE-WHATWG

~~~text
Copyright © WHATWG (Apple, Google, Mozilla, Microsoft).

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
~~~

### core_detect-1.0.0 - LICENSE-MIT

~~~text
Copyright (c) 2017-2020 The Rust Project Developers

Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
~~~

### multiversion_no_op-1.0.0 - LICENSE-MIT

~~~text
Copyright Mozilla Foundation

Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
~~~

### simdutf8-0.1.5 - LICENSE-MIT

~~~text
MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
~~~

### memchr-2.8.4 - LICENSE-MIT

~~~text
The MIT License (MIT)

Copyright (c) 2015 Andrew Gallant

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
~~~

### rustversion-1.0.23 - LICENSE-MIT

~~~text
Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
~~~
