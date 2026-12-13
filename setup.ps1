$ErrorActionPreference = 'Stop'

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$venvPython = Join-Path $projectRoot '.venv\Scripts\python.exe'
$rustManifest = Join-Path $projectRoot 'wejksv-rust\Cargo.toml'

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'Rust 개발 도구(cargo)가 필요합니다. 배포본 사용자에게는 필요하지 않습니다.'
}

if (-not (Test-Path -LiteralPath $venvPython)) {
    python -m venv (Join-Path $projectRoot '.venv')
}

& $venvPython -m pip install --disable-pip-version-check -r (Join-Path $projectRoot 'requirements.txt')
& dotnet restore (Join-Path $projectRoot 'webjku-winforms\WebJku.csproj') --nologo
& dotnet restore (Join-Path $projectRoot 'webjku-winforms-tests\WebJku.Tests.csproj') --nologo
if (-not (Test-Path -LiteralPath (Join-Path $projectRoot 'tools\rg.exe'))) {
    & (Join-Path $projectRoot 'tools\fetch_ripgrep.ps1')
}
& cargo fetch --manifest-path $rustManifest
Write-Host 'webjku WinForms / wejksv Rust development setup complete.'
