param(
    [Parameter(Mandatory = $true)][string]$ArchivePath,
    [string]$TargetRoot = '',
    [switch]$VerifyOnly,
    [int]$HealthTimeoutSeconds = 15
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Get-WebJKPackageInfo {
    param([Parameter(Mandatory = $true)][string]$PackageRoot)

    $versionPath = Join-Path $PackageRoot 'VERSION.txt'
    $hashPath = Join-Path $PackageRoot 'SHA256SUMS.txt'
    $uiPath = Join-Path $PackageRoot 'webjku.exe'
    $serverPath = Join-Path $PackageRoot 'wejksv.exe'
    foreach ($required in @($versionPath, $hashPath, $uiPath, $serverPath)) {
        if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
            throw "Update package is missing: $required"
        }
    }
    $expected = @{}
    foreach ($line in Get-Content -LiteralPath $hashPath) {
        if ($line -match '^([0-9a-fA-F]{64})\s+(.+)$') {
            $expected[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
        }
    }
    foreach ($name in @('webjku.exe', 'wejksv.exe')) {
        if (-not $expected.ContainsKey($name)) {
            throw "SHA256SUMS.txt does not contain $name"
        }
        $actual = (Get-FileHash -LiteralPath (Join-Path $PackageRoot $name) -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected[$name]) {
            throw "SHA-256 mismatch for $name"
        }
    }
    [pscustomobject]@{
        Version = (Get-Content -LiteralPath $versionPath -Raw).Trim()
        UiPath = $uiPath
        ServerPath = $serverPath
    }
}

function Get-WebJKPort {
    param([Parameter(Mandatory = $true)][string]$DataDir)
    $configPath = Join-Path $DataDir 'webjk.config.json'
    if (Test-Path -LiteralPath $configPath) {
        try {
            $config = Get-Content -LiteralPath $configPath -Raw | ConvertFrom-Json
            if ($config.server.port -ge 1024 -and $config.server.port -le 65535) {
                return [int]$config.server.port
            }
        } catch { }
    }
    return 32147
}

function Stop-WebJKExecutable {
    param([Parameter(Mandatory = $true)][string]$ExecutablePath)
    $full = [System.IO.Path]::GetFullPath($ExecutablePath)
    Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
        Where-Object { $_.ExecutablePath -and ([System.IO.Path]::GetFullPath($_.ExecutablePath) -eq $full) } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}

function Copy-WebJKWithRetry {
    param(
        [Parameter(Mandatory = $true)][string]$Source,
        [Parameter(Mandatory = $true)][string]$Destination
    )
    $parent = Split-Path -Parent $Destination
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    $last = $null
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        try {
            Copy-Item -LiteralPath $Source -Destination $Destination -Force
            return
        } catch {
            $last = $_
            Start-Sleep -Milliseconds (50 + ($attempt * 10))
        }
    }
    throw $last
}

function Wait-WebJKHealth {
    param(
        [Parameter(Mandatory = $true)][int]$Port,
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][int]$TimeoutSeconds
    )
    $deadline = [DateTime]::UtcNow.AddSeconds([Math]::Max(2, $TimeoutSeconds))
    while ([DateTime]::UtcNow -lt $deadline) {
        try {
            $health = Invoke-RestMethod -Uri ("http://127.0.0.1:{0}/healthz" -f $Port) -TimeoutSec 1
            if ($health.ok -eq $true -and [string]$health.version -eq $Version) {
                return $health
            }
        } catch { }
        Start-Sleep -Milliseconds 150
    }
    throw "Updated server did not become healthy as version $Version"
}

$archive = [System.IO.Path]::GetFullPath($ArchivePath)
if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) {
    throw "Update archive was not found: $archive"
}
$temp = Join-Path ([System.IO.Path]::GetTempPath()) ("webjk-update-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $temp | Out-Null
try {
    Expand-Archive -LiteralPath $archive -DestinationPath $temp -Force
    $packageRoot = $temp
    if (-not (Test-Path -LiteralPath (Join-Path $packageRoot 'VERSION.txt'))) {
        $versionFile = Get-ChildItem -LiteralPath $temp -Filter VERSION.txt -File -Recurse | Select-Object -First 1
        if (-not $versionFile) { throw 'VERSION.txt was not found in the update archive' }
        $packageRoot = Split-Path -Parent $versionFile.FullName
    }
    $package = Get-WebJKPackageInfo -PackageRoot $packageRoot
    if ($VerifyOnly) {
        [pscustomobject]@{
            ok = $true
            mode = 'verify_only'
            version = $package.Version
            archive = $archive
        } | ConvertTo-Json -Compress
        exit 0
    }

    if ([string]::IsNullOrWhiteSpace($TargetRoot)) {
        $TargetRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
    }
    $target = [System.IO.Path]::GetFullPath($TargetRoot)
    if (-not (Test-Path -LiteralPath $target -PathType Container)) {
        throw "Target root was not found: $target"
    }
    $dataDir = if ($env:WEBJK_DATA_DIR) {
        [System.IO.Path]::GetFullPath($env:WEBJK_DATA_DIR)
    } else {
        Join-Path $env:LOCALAPPDATA 'webjk'
    }
    $port = Get-WebJKPort -DataDir $dataDir
    $uiTarget = Join-Path $target 'webjku.exe'
    $serverTarget = if (Test-Path -LiteralPath (Join-Path $target 'dist\wejksv') -PathType Container) {
        Join-Path $target 'dist\wejksv\wejksv.exe'
    } else {
        Join-Path $target 'wejksv.exe'
    }
    $uiDistTarget = Join-Path $target 'dist\webjku\webjku.exe'
    $wasUiRunning = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
        Where-Object { $_.ExecutablePath -and ([System.IO.Path]::GetFullPath($_.ExecutablePath) -eq $uiTarget) }).Count -gt 0
    $wasServerRunning = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
        Where-Object { $_.ExecutablePath -and ([System.IO.Path]::GetFullPath($_.ExecutablePath) -eq $serverTarget) }).Count -gt 0
    if ($wasServerRunning) {
        $currentHealth = Invoke-RestMethod -Uri ("http://127.0.0.1:{0}/healthz" -f $port) -TimeoutSec 4
        if ($currentHealth.ok -ne $true -or [int]$currentHealth.running_processes -gt 0 -or
            [int]$currentHealth.active_mcp_sse_connections -gt 0) {
            throw 'The existing WebJK server is busy or unhealthy. No files were replaced.'
        }
    }
    $backup = Join-Path $temp 'backup'
    New-Item -ItemType Directory -Force -Path $backup | Out-Null
    $destinations = @(
        [pscustomobject]@{ Source = $package.UiPath; Destination = $uiTarget; Backup = (Join-Path $backup 'webjku.exe') },
        [pscustomobject]@{ Source = $package.ServerPath; Destination = $serverTarget; Backup = (Join-Path $backup 'wejksv.exe') }
    )
    if (Test-Path -LiteralPath (Split-Path -Parent $uiDistTarget) -PathType Container) {
        $destinations += [pscustomobject]@{ Source = $package.UiPath; Destination = $uiDistTarget; Backup = (Join-Path $backup 'webjku-dist.exe') }
    }
    foreach ($item in $destinations) {
        if (Test-Path -LiteralPath $item.Destination -PathType Leaf) {
            Copy-Item -LiteralPath $item.Destination -Destination $item.Backup -Force
        }
    }
    $updateSucceeded = $false
    try {
        if ($wasUiRunning) { Stop-WebJKExecutable -ExecutablePath $uiTarget }
        if ($wasServerRunning) {
            try { Invoke-WebRequest -Method Post -Uri ("http://127.0.0.1:{0}/admin/shutdown" -f $port) -TimeoutSec 2 | Out-Null } catch { }
            $deadline = [DateTime]::UtcNow.AddSeconds(8)
            while ([DateTime]::UtcNow -lt $deadline) {
                $alive = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
                    Where-Object { $_.ExecutablePath -and ([System.IO.Path]::GetFullPath($_.ExecutablePath) -eq $serverTarget) }).Count -gt 0
                if (-not $alive) { break }
                Start-Sleep -Milliseconds 100
            }
            Stop-WebJKExecutable -ExecutablePath $serverTarget
        }
        foreach ($item in $destinations) {
            Copy-WebJKWithRetry -Source $item.Source -Destination $item.Destination
        }
        $health = $null
        if ($wasServerRunning) {
            Start-Process -FilePath $serverTarget -ArgumentList @('--headless', '--data-dir', $dataDir) -WorkingDirectory (Split-Path -Parent $serverTarget) -WindowStyle Hidden | Out-Null
            $health = Wait-WebJKHealth -Port $port -Version $package.Version -TimeoutSeconds $HealthTimeoutSeconds
        }
        if ($wasUiRunning) {
            Start-Process -FilePath $uiTarget -WorkingDirectory $target -WindowStyle Hidden | Out-Null
        }
        $updateSucceeded = $true
        New-Item -ItemType Directory -Force -Path (Join-Path $dataDir 'state') | Out-Null
        [pscustomobject]@{
            ok = $true
            version = $package.Version
            updated_at = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
            archive_sha256 = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
            health = $health
        } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $dataDir 'state\safe-update-receipt.json') -Encoding UTF8
    } finally {
        if (-not $updateSucceeded) {
            Stop-WebJKExecutable -ExecutablePath $uiTarget
            Stop-WebJKExecutable -ExecutablePath $serverTarget
            foreach ($item in $destinations) {
                if (Test-Path -LiteralPath $item.Backup -PathType Leaf) {
                    Copy-WebJKWithRetry -Source $item.Backup -Destination $item.Destination
                }
            }
            if ($wasServerRunning -and (Test-Path -LiteralPath $serverTarget -PathType Leaf)) {
                Start-Process -FilePath $serverTarget -ArgumentList @('--headless', '--data-dir', $dataDir) -WorkingDirectory (Split-Path -Parent $serverTarget) -WindowStyle Hidden | Out-Null
            }
            if ($wasUiRunning -and (Test-Path -LiteralPath $uiTarget -PathType Leaf)) {
                Start-Process -FilePath $uiTarget -WorkingDirectory $target -WindowStyle Hidden | Out-Null
            }
        }
    }
} finally {
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
