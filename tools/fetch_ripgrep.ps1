$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$version = '15.2.0'
$name = "ripgrep-$version-x86_64-pc-windows-msvc"
$sha = '71b2fef860abe467217a538ff31de02f5258807c0129f771846f87bd029aafc5'
$target = Join-Path $PSScriptRoot 'rg.exe'
if (Test-Path -LiteralPath $target -PathType Leaf) { return }
$temp = Join-Path ([IO.Path]::GetTempPath()) ("webjk-rg-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $temp | Out-Null
try {
    $archive = Join-Path $temp "$name.zip"
    Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/BurntSushi/ripgrep/releases/download/$version/$name.zip" -OutFile $archive
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant() -ne $sha) {
        throw 'Official ripgrep archive SHA-256 mismatch'
    }
    Expand-Archive -LiteralPath $archive -DestinationPath $temp
    $exe = Join-Path $temp "$name\rg.exe"
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'ripgrep archive missing rg.exe' }
    Copy-Item -LiteralPath $exe -Destination $target
    & $target --version
    if ($LASTEXITCODE -ne 0) { throw 'ripgrep execution failed' }
} finally { Remove-Item -LiteralPath $temp -Recurse -Force }
