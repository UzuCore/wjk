[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$ServerDirectory,
    [Parameter(Mandatory=$true)][string]$OutputDirectory,
    [switch]$Verify,
    [switch]$VerifyObserver
)
$ErrorActionPreference = 'Stop'
function AbsolutePath([string]$Path) {
    if (-not [IO.Path]::IsPathRooted($Path)) { $Path = Join-Path (Get-Location).Path $Path }
    return [IO.Path]::GetFullPath($Path)
}
$server = AbsolutePath $ServerDirectory
$output = AbsolutePath $OutputDirectory
if (Test-Path -LiteralPath $output) { throw 'Output must be a new directory; existing installations are never overwritten.' }
foreach ($file in @('wejksv.exe','tools\rg.exe','tools\safe_update.ps1','third_party\ripgrep\LICENSE-MIT','third_party\ripgrep\UNLICENSE')) {
    if (-not (Test-Path -LiteralPath (Join-Path $server $file) -PathType Leaf)) { throw "Required server component missing: $file" }
}
$project = Join-Path $PSScriptRoot 'WebJku.WinUI.Preview.csproj'
$expected = ([xml](Get-Content -LiteralPath $project -Raw)).Project.PropertyGroup.AssemblyVersion
$serverVersion = (Get-Item -LiteralPath (Join-Path $server 'wejksv.exe')).VersionInfo
if (($serverVersion.FileMajorPart.ToString()+'.'+$serverVersion.FileMinorPart+'.'+$serverVersion.FileBuildPart+'.0') -ne $expected) {
    throw 'Server version must match the preview AssemblyVersion.'
}
& dotnet restore $project -p:Platform=x64 --locked-mode
if ($LASTEXITCODE) { throw 'Locked NuGet restore failed.' }
& dotnet build $project -c Release -p:Platform=x64 --no-restore --nologo
if ($LASTEXITCODE) { throw 'WinUI build failed.' }
$build = Join-Path $PSScriptRoot 'bin\x64\Release\net8.0-windows10.0.19041.0\win-x64'
foreach ($file in @('webjku-winui-preview.exe','webjku-winui-preview.dll','App.xbf','MainWindow.xbf','webjku-winui-preview.pri','Microsoft.UI.Xaml.dll')) {
    if (-not (Test-Path -LiteralPath (Join-Path $build $file) -PathType Leaf)) { throw "Missing native build resource: $file" }
}
# Copy the actual tested native output. A generic dotnet publish --no-build
# can omit the application's .xbf and .pri files.
New-Item -ItemType Directory -Path (Split-Path -Parent $output) -Force | Out-Null
Copy-Item -LiteralPath $build -Destination $output -Recurse
foreach ($name in @('wejksv.exe','tools','third_party')) {
    Copy-Item -LiteralPath (Join-Path $server $name) -Destination $output -Recurse
}
[IO.File]::WriteAllLines((Join-Path $output 'Start-Observe.cmd'), @('@echo off','cd /d "%~dp0"','start "" "%~dp0webjku-winui-preview.exe"'), [Text.Encoding]::ASCII)
[IO.File]::WriteAllLines((Join-Path $output 'Start-Sandbox.cmd'), @('@echo off','cd /d "%~dp0"','start "" "%~dp0webjku-winui-preview.exe" --sandbox'), [Text.Encoding]::ASCII)
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'README.md') -Destination (Join-Path $output 'PREVIEW-README.md')
function RunCheck([string]$Mode,[string]$Name,[string]$Marker) {
    $report = $output + '-qa'
    $target = Join-Path $report $Name
    New-Item -ItemType Directory -Path $target -Force | Out-Null
    $process = Start-Process -FilePath (Join-Path $output 'webjku-winui-preview.exe') -WorkingDirectory $output -ArgumentList @($Mode,'--capture',('"'+$target+'"')) -PassThru
    try {
        if (-not $process.WaitForExit(60000)) { throw "$Mode timed out" }
        $proof = Join-Path $target $Marker
        if (-not (Test-Path -LiteralPath $proof)) {
            Get-ChildItem -LiteralPath $target -Filter '*fail.txt' | Get-Content
            throw "$Mode did not pass"
        }
        Get-Content -LiteralPath $proof
    } finally { if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }; $process.Dispose() }
}
if ($Verify) {
    RunCheck '--fixture' 'screenshots' 'capture-pass.txt'
    RunCheck '--verify' 'sandbox' 'verify-pass.txt'
}
if ($VerifyObserver) { RunCheck '--verify-observer' 'observer' 'observer-pass.txt' }
Write-Output "Preview: $output"
Write-Output ('Bytes: '+(Get-ChildItem -LiteralPath $output -Recurse -File | Measure-Object Length -Sum).Sum)
