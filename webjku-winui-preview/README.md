# 웹쫀쿠 WinUI 3 독립 시험판

기존 WinForms 안정판 0.9.28을 교체하지 않는 실제 WinUI 3 / .NET 8 x64 미리보기입니다. Microsoft PC Manager 참고 이미지의 차콜 배경, 회색 패널, 하늘색 강조색과 네이티브 Fluent 컨트롤을 적용했습니다. 기존 5개 메뉴, 190 DIP 사이드바, 공통 서버 연결 폼, 통계 3개, 전체 목록/권위 문서 구조를 유지합니다. PC Manager 코드나 리소스는 사용하지 않았습니다.

## 실행

- `Start-Observe.cmd` 또는 `webjku-winui-preview.exe`: 기존 로컬 Rust 서버의 상태, 채팅/접속/진단 기록, 경로 규칙 및 권위 문서를 읽기 전용으로 조회합니다. OAuth 암호는 표시·복사하지 않습니다.
- `Start-Sandbox.cmd` 또는 `webjku-winui-preview.exe --sandbox`: 독립적인 임시 포트 및 별도 설정 폴더에서 실제 동일 버전 Rust 서버를 제어합니다. 시작/중지/재시작, 작업 모드, OAuth 암호 갱신·표시·복사, 경로 규칙, 진단 점검·삭제와 CSV를 시험할 수 있습니다. 운영 서버와 포트가 겹치거나 서버 실행 경로가 다르면 변경을 차단합니다.
- 시험 데이터는 `%LOCALAPPDATA%\webjk-winui-preview` 아래에 저장합니다. 기존 `%LOCALAPPDATA%\webjk` 설정과 설치본은 수정하지 않습니다. 창을 닫는 것만으로 시험 서버를 중지하지 않으므로 시험 후 중지 버튼을 사용합니다.

## 빌드

Windows에서 .NET 8 SDK를 사용합니다. Windows App SDK WinUI 1.8.260803003 및 DWrite 1.8.25122902와 필요한 전이 의존성만 사용합니다. Windows SDK BuildTools 10.0.26100.4948 및 lock 파일을 사용합니다. 전체 SDK 메타패키지, AI/ML/위젯 패키지는 포함하지 않습니다. .NET 8 x64 런타임은 PC에 한 번 설치된 것을 공유하며, 호환되는 WinUI 네이티브 런타임은 앱 폴더에 포함합니다. 이미 빌드한 같은 버전의 Rust 서버 배포 폴더를 입력하고 새 출력 디렉터리를 지정합니다. XAML .xbf 및 .pri 파일도 포함합니다.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File webjku-winui-preview/Build-Preview.ps1 -ServerDirectory .codex/batch-v0928/candidate/dist/wejksv -OutputDirectory .codex/winui-preview/new-run -Verify -VerifyObserver
```

`-Verify`는 격리된 예시 데이터로 5개 화면 × 3개 창 너비를 캡처하며 실제 시험 서버를 시작하고 설정·진단·재시작·종료 및 10,000행 목록을 검증합니다. `-VerifyObserver`는 운영 서버의 실제 상태 조회와 변경 차단을 검증합니다. 운영 서버가 정상 실행 중인 환경에서만 이 옵션을 사용합니다. 결과는 출력 폴더 옆 `-qa` 폴더에 생성됩니다.

## 현재 범위

경량 시험판은 공유 .NET 8 런타임이 필요합니다. 불필요한 AI/ML/위젯과 .NET 런타임 중복 파일을 빼고 같은 WinUI 버전을 유지합니다. Windows App Runtime 전체를 공유하려면 해당 SDK에 맞는 버전 설치가 추가로 필요하므로 현재는 WinUI만 앱에 포함합니다. 기존 WinForms보다는 용량이 큽니다. 기존 완전 독립 실행 시험판은 검증용으로 보존합니다. 기존 안정판의 10파일 ZIP 업데이트 규약과 다르기 때문에 시험판 자동 설치 업데이트, 트레이 상주, 운영 자동 시작 설정 전환은 아직 적용하지 않았습니다. 업데이트 버튼은 안정판 릴리스를 조회만 하며 시험판 파일을 교체하지 않습니다. 읽기 전용 모드는 의도적으로 운영 변경 버튼을 비활성화합니다. 실제 운영 UI 전환은 이러한 배포·수명주기 기능과 기존 안정판에서의 마이그레이션을 별도로 검증한 뒤 진행해야 합니다.
