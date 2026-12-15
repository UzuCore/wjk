param(
    [Parameter(Mandatory = $true)][string]$ArchivePath,
    [string]$TargetRoot = '',
    [switch]$VerifyOnly,
    [switch]$AllowIdleSessions,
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

function Test-WebJKPort {
    param([int]$Port)
    return @([System.Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners() |
        Where-Object { $_.Port -eq $Port }).Count -gt 0
}

function Get-WebJKServerTarget {
    param([string]$ExecutablePath, [string]$DataDir, [int]$Port)
    $full = [System.IO.Path]::GetFullPath($ExecutablePath)
    $matches = @(Get-CimInstance Win32_Process -ErrorAction Stop |
        Where-Object { $_.ExecutablePath -and ([System.IO.Path]::GetFullPath($_.ExecutablePath) -eq $full) })
    if ($matches.Count -eq 0) {
        if (Test-WebJKPort $Port) { throw 'An unidentified server owns the configured port. No files were replaced.' }
        return $null
    }
    if ($matches.Count -ne 1) { throw 'Multiple matching servers; update refused.' }
    $pidFile = Join-Path $DataDir 'wejksv.pid'
    $record = Get-Content -LiteralPath $pidFile -Raw | ConvertFrom-Json
    if ([int]$record.pid -ne [int]$matches[0].ProcessId) { throw 'Server PID does not match the installation.' }
    $targetProcess = [System.Diagnostics.Process]::GetProcessById([int]$record.pid)
    try {
        $null = $targetProcess.Handle # keep identity across shutdown, never reuse a PID
        if ($targetProcess.HasExited -or [System.IO.Path]::GetFullPath($targetProcess.MainModule.FileName) -ne $full) {
            throw 'Server identity changed.'
        }
        return $targetProcess
    } catch {
        $targetProcess.Dispose()
        throw
    }
}

function Assert-WebJKIdle {
    param([int]$Port, [System.Diagnostics.Process]$TargetProcess)
    $health = Invoke-RestMethod -Uri ("http://127.0.0.1:{0}/healthz" -f $Port) -TimeoutSec 4
    if ($health.ok -ne $true -or $health.name -ne 'wejksv' -or
        $health.update_shutdown_guard -ne 'session_idle_v2' -or
        $health.server_pid -ne $TargetProcess.Id -or $TargetProcess.HasExited) {
        throw 'Server identity or protected shutdown is unavailable. Finish work and stop the server manually before updating. No files were replaced.'
    }
    $allow = $AllowIdleSessions -and $health.idle_session_restart_supported -eq $true
    foreach ($field in @('running_processes','active_mcp_sse_connections','mcp_session_records')) {
        $property = $health.PSObject.Properties[$field]
        if ($null -eq $property -or $null -eq $property.Value -or
            ([string]$property.Value) -notmatch '^\d+$' -or
            ([long]$property.Value -ne 0 -and ($field -eq 'running_processes' -or -not $allow))) {
            throw 'MCP sessions or server work remain; update deferred. No files were replaced.'
        }
    }
    foreach ($field in @('active_calls','live_sse','records')) {
        if ($null -eq $health.session_pressure) { throw 'Cannot verify MCP sessions; update deferred.' }
        $property = $health.session_pressure.PSObject.Properties[$field]
        if ($null -eq $property -or $null -eq $property.Value -or
            ([string]$property.Value) -notmatch '^\d+$' -or
            ([long]$property.Value -ne 0 -and ($field -eq 'active_calls' -or -not $allow))) {
            throw 'MCP sessions or server work remain; update deferred. No files were replaced.'
        }
    }
}

function Stop-WebJKServerForUpdate {
    param([int]$Port, [System.Diagnostics.Process]$TargetProcess)
    Assert-WebJKIdle -Port $Port -TargetProcess $TargetProcess
    # The server checks and closes admission atomically. A 409 or timeout
    # must never fall back to a force stop or file replacement.
    $uri = "http://127.0.0.1:{0}/admin/shutdown?idle=1&pid={1}" -f $Port,$TargetProcess.Id
    if ($AllowIdleSessions) { $uri += '&allow_idle_sessions=1' }
    Invoke-WebRequest -UseBasicParsing -Method Post -Uri $uri -TimeoutSec 4 | Out-Null
    if (-not $TargetProcess.WaitForExit(30000)) { throw 'Server graceful shutdown timed out. No files were replaced.' }
    if (Test-WebJKPort $Port) { throw 'Server port is still occupied. No files were replaced.' }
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
$preserveTemp = $false
$serverProcess = $null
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
    $serverProcess = Get-WebJKServerTarget -ExecutablePath $serverTarget -DataDir $dataDir -Port $port
    $wasServerRunning = $null -ne $serverProcess
    if ($wasServerRunning) {
        Assert-WebJKIdle -Port $port -TargetProcess $serverProcess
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
    $serverStopped = $false
    $uiStopped = $false
    $filesTouched = $false
    $newServer = $null
    try {
        if ($wasServerRunning) {
            Stop-WebJKServerForUpdate -Port $port -TargetProcess $serverProcess
            $serverStopped = $true
        }
        if ($wasUiRunning) { Stop-WebJKExecutable -ExecutablePath $uiTarget; $uiStopped = $true }
        if (Test-WebJKPort $port) { throw 'A server started during update; no files were replaced.' }
        $filesTouched = $true
        foreach ($item in $destinations) {
            Copy-WebJKWithRetry -Source $item.Source -Destination $item.Destination
        }
        $health = $null
        if ($wasServerRunning) {
            $newServer = Start-Process -FilePath $serverTarget -ArgumentList @('--headless', '--data-dir', ('"' + $dataDir + '"')) -WorkingDirectory (Split-Path -Parent $serverTarget) -WindowStyle Hidden -PassThru
            $health = Wait-WebJKHealth -Port $port -Version $package.Version -TimeoutSeconds $HealthTimeoutSeconds
            if ($health.server_pid -ne $newServer.Id) { throw 'Updated server PID does not match.' }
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
            # A rejected stop must not enter rollback, kill a live server,
            # or restart a UI that has never been stopped.
            if ($filesTouched -or $serverStopped -or $uiStopped) {
                $preserveTemp = $true
                if (($null -ne $newServer -and -not $newServer.HasExited) -or (Test-WebJKPort $port)) {
                    throw "Automatic rollback deferred: a server is still running. No process was force-stopped. Recovery files: $temp"
                }
                if ($filesTouched) {
                    foreach ($item in $destinations) {
                        if (Test-Path -LiteralPath $item.Backup -PathType Leaf) {
                            Copy-WebJKWithRetry -Source $item.Backup -Destination $item.Destination
                        } elseif (Test-Path -LiteralPath $item.Destination -PathType Leaf) {
                            throw "No original backup for this path; refusing to remove an unverified file. Recovery files: $temp"
                        }
                    }
                }
                if ($serverStopped -and (Test-Path -LiteralPath $serverTarget -PathType Leaf)) {
                    Start-Process -FilePath $serverTarget -ArgumentList @('--headless', '--data-dir', ('"' + $dataDir + '"')) -WorkingDirectory (Split-Path -Parent $serverTarget) -WindowStyle Hidden | Out-Null
                }
                if ($uiStopped -and (Test-Path -LiteralPath $uiTarget -PathType Leaf)) {
                    Start-Process -FilePath $uiTarget -WorkingDirectory $target -WindowStyle Hidden | Out-Null
                }
                $preserveTemp = $false
            }
        }
    }
} finally {
    if ($null -ne $serverProcess) { $serverProcess.Dispose() }
    if (-not $preserveTemp) { Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue }
}
