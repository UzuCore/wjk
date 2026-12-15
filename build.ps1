param(
    [string]$OutputRoot = '',
    [switch]$Fast
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$resolvedOutputRoot = if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $projectRoot
} else {
    [System.IO.Path]::GetFullPath($OutputRoot)
}
$venvPython = Join-Path $projectRoot '.venv\Scripts\python.exe'
$rustManifest = Join-Path $projectRoot 'wejksv-rust\Cargo.toml'
$uiProject = Join-Path $projectRoot 'webjku-winforms\WebJku.csproj'
$uiTestProject = Join-Path $projectRoot 'webjku-winforms-tests\WebJku.Tests.csproj'
$buildRoot = Join-Path $resolvedOutputRoot 'build'
$distRoot = Join-Path $resolvedOutputRoot 'dist'
$uiDist = Join-Path $distRoot 'webjku'
$serverDist = Join-Path $distRoot 'wejksv'
$rootUiPath = Join-Path $resolvedOutputRoot 'webjku.exe'
$releaseRoot = Join-Path $resolvedOutputRoot 'release'
$iconPath = Join-Path $projectRoot 'assets\webjk.ico'
$authorityCompactPath = Join-Path $projectRoot 'assets\authority-compact.txt'
$authorityFullPath = Join-Path $projectRoot 'assets\authority-full.txt'
$aiGuidePath = Join-Path $projectRoot 'AI_INSTALL_GUIDE.md'
$rgPath = Join-Path $projectRoot 'tools\rg.exe'
$secretScanPath = Join-Path $projectRoot 'tools\release_secret_scan.py'
$safeUpdatePath = Join-Path $projectRoot 'tools\safe_update.ps1'
$ripgrepLicenseDir = Join-Path $projectRoot 'third_party\ripgrep'
$projectAnalysisNotices = Join-Path $projectRoot 'third_party\project-analysis\NOTICES.md'
$extendedToolsNotices = Join-Path $projectRoot 'third_party\extended-tools\NOTICES.md'
if (-not $Fast -and -not (Test-Path -LiteralPath $venvPython)) {
    python -m venv (Join-Path $projectRoot '.venv')
    if ($LASTEXITCODE -ne 0) { throw 'Python environment creation failed' }
}
$pythonExe = if ($Fast) { (Get-Command python -ErrorAction Stop).Source } else { $venvPython }
if (-not (Test-Path -LiteralPath $rgPath -PathType Leaf)) {
    & (Join-Path $projectRoot 'tools\fetch_ripgrep.ps1')
}
if (-not (Test-Path -LiteralPath $iconPath)) {
    throw "Icon file was not created: $iconPath"
}
if (-not (Test-Path -LiteralPath $aiGuidePath)) {
    throw "AI install guide was not found: $aiGuidePath"
}
foreach ($requiredPath in @($rustManifest, $uiProject, $uiTestProject, $authorityCompactPath, $authorityFullPath, $rgPath, $ripgrepLicenseDir, $projectAnalysisNotices, $extendedToolsNotices, $secretScanPath, $safeUpdatePath)) {
    if (-not (Test-Path -LiteralPath $requiredPath)) {
        throw "Required build input was not found: $requiredPath"
    }
}

$manifestText = Get-Content -LiteralPath $rustManifest -Raw
$versionMatch = [regex]::Match($manifestText, '(?m)^version\s*=\s*"([0-9A-Za-z][0-9A-Za-z.-]*)"\s*$')
if (-not $versionMatch.Success) {
    throw "Package version was not found in $rustManifest"
}
$releaseVersion = $versionMatch.Groups[1].Value
$archive = Join-Path $releaseRoot "webjku-$releaseVersion-windows-x64.zip"

function Get-WebJKCodeSigningCertificate {
    param([Parameter(Mandatory = $true)][string]$Thumbprint)

    $normalized = $Thumbprint.Replace(' ', '').ToUpperInvariant()
    foreach ($store in @('Cert:\CurrentUser\My', 'Cert:\LocalMachine\My')) {
        $certificate = Get-ChildItem -LiteralPath $store -CodeSigningCert -ErrorAction SilentlyContinue |
            Where-Object { $_.Thumbprint.Replace(' ', '').ToUpperInvariant() -eq $normalized } |
            Select-Object -First 1
        if ($certificate) {
            if (-not $certificate.HasPrivateKey) {
                throw "The code-signing certificate has no private key: $normalized"
            }
            if ($certificate.NotAfter -le (Get-Date)) {
                throw "The code-signing certificate has expired: $normalized"
            }
            return $certificate
        }
    }
    throw "Code-signing certificate was not found: $normalized"
}

function Invoke-WebJKCodeSigning {
    param([Parameter(Mandatory = $true)][string[]]$Paths)

    $thumbprint = [Environment]::GetEnvironmentVariable('WEBJK_SIGN_CERT_THUMBPRINT')
    if ([string]::IsNullOrWhiteSpace($thumbprint)) {
        if ([Environment]::GetEnvironmentVariable('WEBJK_REQUIRE_SIGNED') -eq '1') {
            throw 'WEBJK_REQUIRE_SIGNED=1, but WEBJK_SIGN_CERT_THUMBPRINT is not set.'
        }
        Write-Warning 'No code-signing certificate configured. Binaries will be built with version metadata but remain unsigned.'
        return
    }

    $certificate = Get-WebJKCodeSigningCertificate -Thumbprint $thumbprint
    $timestampUrl = [Environment]::GetEnvironmentVariable('WEBJK_TIMESTAMP_URL')
    foreach ($path in $Paths) {
        $parameters = @{
            FilePath = $path
            Certificate = $certificate
            HashAlgorithm = 'SHA256'
        }
        if (-not [string]::IsNullOrWhiteSpace($timestampUrl)) {
            $parameters.TimestampServer = $timestampUrl
        }
        $signature = Set-AuthenticodeSignature @parameters
        if ($signature.Status -ne 'Valid') {
            throw "Code signing failed for $path ($($signature.Status)): $($signature.StatusMessage)"
        }
    }
}

if (-not $Fast) {
    & $venvPython -c 'import anyio, httpx2, mcp' 2>$null
    if ($LASTEXITCODE -ne 0) {
        & $venvPython -m pip install --disable-pip-version-check -r (Join-Path $projectRoot 'requirements.txt')
        if ($LASTEXITCODE -ne 0) { throw 'Python build dependencies could not be installed.' }
    }
}
& dotnet run --project $uiTestProject -c Release --nologo
if ($LASTEXITCODE -ne 0) { throw 'WinForms UI tests failed' }
& cargo test --release --locked --manifest-path $rustManifest
if ($LASTEXITCODE -ne 0) { throw 'Rust server tests failed' }

Push-Location $projectRoot
try {
    # The test project already compiled the referenced Release UI.
    $uiBuild = Join-Path (Split-Path -Parent $uiProject) 'bin\Release\net48'

    $rustTarget = Join-Path $projectRoot 'wejksv-rust\target'
    & cargo build --locked --manifest-path $rustManifest --release --target-dir $rustTarget
    if ($LASTEXITCODE -ne 0) { throw 'Rust server build failed' }
    if (Test-Path -LiteralPath $serverDist) { Remove-Item -LiteralPath $serverDist -Recurse -Force }
    New-Item -ItemType Directory -Force -Path (Join-Path $serverDist 'tools') | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $serverDist 'third_party') | Out-Null
    Copy-Item -LiteralPath (Join-Path $rustTarget 'release\wejksv.exe') -Destination (Join-Path $serverDist 'wejksv.exe') -Force
    Copy-Item -LiteralPath $rgPath -Destination (Join-Path $serverDist 'tools\rg.exe') -Force
    Copy-Item -LiteralPath $safeUpdatePath -Destination (Join-Path $serverDist 'tools\safe_update.ps1') -Force
    Copy-Item -LiteralPath $ripgrepLicenseDir -Destination (Join-Path $serverDist 'third_party\ripgrep') -Recurse -Force
    if (Test-Path -LiteralPath $uiDist) { Remove-Item -LiteralPath $uiDist -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $uiDist | Out-Null
    Copy-Item -LiteralPath (Join-Path $uiBuild 'webjku.exe') -Destination (Join-Path $uiDist 'webjku.exe') -Force
}
finally {
    Pop-Location
}

if (-not (Test-Path -LiteralPath (Join-Path $uiDist 'webjku.exe'))) {
    throw "UI build output was not created: $uiDist"
}
if (-not (Test-Path -LiteralPath (Join-Path $serverDist 'wejksv.exe'))) {
    throw "Server build output was not created: $serverDist"
}
if (-not $Fast) {
    & $venvPython (Join-Path $projectRoot 'tools\rust_compat_test.py') (Join-Path $serverDist 'wejksv.exe')
    if ($LASTEXITCODE -ne 0) { throw 'Rust server compatibility tests failed' }
    & $venvPython (Join-Path $projectRoot 'tools\extended_compat_test.py') (Join-Path $serverDist 'wejksv.exe') --suite documents
    if ($LASTEXITCODE -ne 0) { throw 'Extended document/plan compatibility tests failed' }
    & $venvPython (Join-Path $projectRoot 'tools\phase17_20_test.py') (Join-Path $serverDist 'wejksv.exe') --suite documents
    if ($LASTEXITCODE -ne 0) { throw 'Phase17-20 derived document/review compatibility tests failed' }
    & $venvPython (Join-Path $projectRoot 'tools\stability_test.py') (Join-Path $serverDist 'wejksv.exe') --suite quick
    if ($LASTEXITCODE -ne 0) { throw 'Stability regressions failed' }
    & $venvPython (Join-Path $projectRoot 'tools\confirmed_update_test.py') (Join-Path $serverDist 'wejksv.exe')
    if ($LASTEXITCODE -ne 0) { throw 'Confirmed idle update policy regression failed' }
    & $venvPython (Join-Path $projectRoot 'tools\long_operation_test.py') (Join-Path $serverDist 'wejksv.exe')
    if ($LASTEXITCODE -ne 0) { throw 'Long-operation data integrity regressions failed' }
} else {
    & $pythonExe (Join-Path $projectRoot 'tools\release_smoke.py') (Join-Path $serverDist 'wejksv.exe') $releaseVersion
    if ($LASTEXITCODE -ne 0) { throw 'Release smoke test failed' }
}
Invoke-WebJKCodeSigning -Paths @(
    (Join-Path $uiDist 'webjku.exe'),
    (Join-Path $serverDist 'wejksv.exe')
)
Copy-Item -LiteralPath (Join-Path $uiDist 'webjku.exe') -Destination $rootUiPath -Force

Copy-Item -LiteralPath (Join-Path $projectRoot 'README.md') -Destination (Join-Path $uiDist 'README.md') -Force
Copy-Item -LiteralPath (Join-Path $projectRoot 'README.md') -Destination (Join-Path $serverDist 'README.md') -Force
# Keep the exact archive file set accepted by older release verifiers.
# The existing README carries the full notices for newly linked parsers.
[IO.File]::AppendAllText((Join-Path $serverDist 'README.md'), [Environment]::NewLine + [Environment]::NewLine + '---' + [Environment]::NewLine + [Environment]::NewLine + [IO.File]::ReadAllText($projectAnalysisNotices), [Text.UTF8Encoding]::new($false))
[IO.File]::AppendAllText((Join-Path $serverDist 'README.md'), [Environment]::NewLine + [Environment]::NewLine + '---' + [Environment]::NewLine + [Environment]::NewLine + [IO.File]::ReadAllText($extendedToolsNotices), [Text.UTF8Encoding]::new($false))
New-Item -ItemType Directory -Force -Path $releaseRoot | Out-Null
$packageRoot = Join-Path $releaseRoot 'webjku-package'
if (Test-Path -LiteralPath $packageRoot) {
    Remove-Item -LiteralPath $packageRoot -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $packageRoot | Out-Null
Copy-Item -LiteralPath (Join-Path $uiDist 'webjku.exe') -Destination (Join-Path $packageRoot 'webjku.exe') -Force
Copy-Item -LiteralPath (Join-Path $serverDist 'wejksv.exe') -Destination (Join-Path $packageRoot 'wejksv.exe') -Force
Copy-Item -LiteralPath (Join-Path $serverDist 'tools') -Destination (Join-Path $packageRoot 'tools') -Recurse -Force
Copy-Item -LiteralPath (Join-Path $serverDist 'README.md') -Destination (Join-Path $packageRoot 'README.md') -Force
Copy-Item -LiteralPath $aiGuidePath -Destination (Join-Path $packageRoot 'AI_INSTALL_GUIDE.md') -Force
New-Item -ItemType Directory -Force -Path (Join-Path $packageRoot 'third_party') | Out-Null
Copy-Item -LiteralPath (Join-Path $serverDist 'third_party\ripgrep') -Destination (Join-Path $packageRoot 'third_party\ripgrep') -Recurse -Force
$hashLines = @('webjku.exe', 'wejksv.exe') | ForEach-Object {
    $file = Join-Path $packageRoot $_
    $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $_"
}
[System.IO.File]::WriteAllLines((Join-Path $packageRoot 'SHA256SUMS.txt'), $hashLines, [System.Text.UTF8Encoding]::new($false))
[System.IO.File]::WriteAllText((Join-Path $packageRoot 'VERSION.txt'), $releaseVersion + "`n", [System.Text.UTF8Encoding]::new($false))
& $pythonExe $secretScanPath $packageRoot
if ($LASTEXITCODE -ne 0) {
    throw 'Release secret scan failed. The ZIP was not created.'
}
Compress-Archive -Path (Join-Path $packageRoot '*') -DestinationPath $archive -Force
& powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $safeUpdatePath -ArchivePath $archive -VerifyOnly
if ($LASTEXITCODE -ne 0) {
    throw 'Safe update package verification failed.'
}
Remove-Item -LiteralPath $packageRoot -Recurse -Force
if (Test-Path -LiteralPath $buildRoot) {
    Remove-Item -LiteralPath $buildRoot -Recurse -Force
}
Write-Host "Created $archive"
