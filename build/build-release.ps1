<#
.SYNOPSIS
    Builds every release artifact of Reshot: reshot.exe, a portable ZIP and (when
    Inno Setup is present) the installer.
.DESCRIPTION
    Reshot ships as one executable plus the pinned GPL ffmpeg.exe beside it, where
    reshot-recording looks for it first. The settings window is part of reshot.exe now,
    so there is no second binary.
.PARAMETER Version
    Version stamped into the artifact names. Defaults to [workspace.package] version in
    Cargo.toml, so bumping it there is enough.
.PARAMETER SkipFfmpeg
    Skip fetching the pinned FFmpeg binary and verify the existing build/ffmpeg/ffmpeg.exe.
.EXAMPLE
    pwsh build/build-release.ps1
#>
[CmdletBinding()]
param(
    [string]$Version,
    [switch]$SkipFfmpeg
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $repo 'dist'
$stage = Join-Path $dist 'reshot'

function Step($text) { Write-Host "`n=== $text ===" -ForegroundColor Cyan }
function Fail($text) { Write-Host "ERROR: $text" -ForegroundColor Red; exit 1 }

if (-not $Version) {
    $toml = Get-Content (Join-Path $repo 'Cargo.toml') -Raw
    if ($toml -match '(?ms)\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { $Version = $Matches[1] }
    else { Fail 'Could not read [workspace.package] version from Cargo.toml.' }
}
Write-Host "reshot $Version" -ForegroundColor Green

# Only copies in build output can block this build; an installed copy can keep running.
$lockedOutputs = @((Join-Path $repo 'target/release/reshot.exe'), (Join-Path $stage 'reshot.exe'))
Get-Process 'reshot' -ErrorAction SilentlyContinue | Where-Object { $_.Path -in $lockedOutputs } | ForEach-Object {
    Write-Host "Stopping running reshot (pid $($_.Id))"
    Stop-Process -Id $_.Id -Force
}

Step 'Preparing dist/'
if (Test-Path $dist) {
    $resolvedDist = (Resolve-Path -LiteralPath $dist).ProviderPath
    if ($resolvedDist -ne (Join-Path $repo 'dist') -or (Get-Item -LiteralPath $dist).LinkType) {
        Fail "Refusing to clean an unexpected or linked output directory: $resolvedDist"
    }
    Get-ChildItem $dist -Force | Remove-Item -Recurse -Force
    Remove-Item $dist -Force -ErrorAction SilentlyContinue
}
New-Item -ItemType Directory -Path $stage -Force | Out-Null

if (-not $SkipFfmpeg) {
    Step 'Fetching the pinned FFmpeg binary'
    & (Join-Path $PSScriptRoot 'fetch-ffmpeg.ps1')
}
$ffmpegExe = Join-Path $PSScriptRoot 'ffmpeg/ffmpeg.exe'
if (-not (Test-Path $ffmpegExe)) { Fail "FFmpeg binary missing: $ffmpegExe (run without -SkipFfmpeg)." }
$expectedFfmpegHash = (Get-Content -LiteralPath (Join-Path $PSScriptRoot 'ffmpeg.sha256') -Raw).Trim()
if ($expectedFfmpegHash -cnotmatch '^[0-9a-f]{64}$') { Fail 'Invalid pinned FFmpeg SHA-256.' }
if ((Get-FileHash -LiteralPath $ffmpegExe -Algorithm SHA256).Hash.ToLowerInvariant() -cne $expectedFfmpegHash) {
    Fail 'FFmpeg SHA-256 mismatch; refusing to build or package this binary.'
}

# rustc writes the full path of every source file into the executable, and the crates lie under
# the user's folder: whoever has the file could read the account name of whoever built it. Of
# several matches the last one counts. From Rust 1.101 `trim-paths` in Cargo.toml does this.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$noPrivatePaths = "build.rustflags=['--remap-path-prefix=$env:USERPROFILE=/home', " +
    "'--remap-path-prefix=$cargoHome=/cargo', '--remap-path-prefix=$repo=/reshot']"

Step 'Running tests'
cargo test --config $noPrivatePaths --manifest-path (Join-Path $repo 'Cargo.toml') --workspace --release --locked
if ($LASTEXITCODE -ne 0) { Fail 'Tests failed; refusing to package.' }

Step 'Building reshot.exe (release)'
cargo build --config $noPrivatePaths --manifest-path (Join-Path $repo 'Cargo.toml') -p reshot --release --locked
if ($LASTEXITCODE -ne 0) { Fail 'cargo build failed.' }

# The flags above are ignored when RUSTFLAGS is set, and do not cover C++ code. Without the zero
# bytes UTF-16 text reads like the rest.
$builtExe = [IO.File]::ReadAllBytes((Join-Path $repo 'target/release/reshot.exe'))
$builtText = [Text.Encoding]::GetEncoding(28591).GetString($builtExe).Replace("`0", '')
foreach ($private in $env:USERPROFILE, $repo) {
    foreach ($spelling in $private, $private.Replace('\', '/')) {
        if ($builtText.IndexOf($spelling, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            Fail "reshot.exe contains the path $spelling of this computer; refusing to package."
        }
    }
}
Write-Host '  no paths of this computer in reshot.exe'

Copy-Item (Join-Path $repo 'target/release/reshot.exe') (Join-Path $stage 'reshot.exe') -Force
Copy-Item $ffmpegExe (Join-Path $stage 'ffmpeg.exe') -Force
if ((Get-FileHash -LiteralPath (Join-Path $stage 'ffmpeg.exe') -Algorithm SHA256).Hash.ToLowerInvariant() -cne $expectedFfmpegHash) {
    Fail 'Staged FFmpeg SHA-256 mismatch; refusing to package.'
}
# reshot.exe links the Visual C++ runtime dynamically (the prebuilt Skia is C++ built with /MD)
# and a fresh Windows does not have it: without these DLLs beside it reshot.exe does not start.
# App-local copies are Microsoft's supported alternative to vc_redist, which needs admin rights
# and would not help the portable ZIP.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { Fail "vswhere.exe not found; Visual Studio (Build Tools) with the C++ workload is required." }
$crtDir = & $vswhere -latest -products * -find 'VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\msvcp140.dll' |
    Split-Path -Parent | Sort-Object { [version](Split-Path (Split-Path (Split-Path $_ -Parent) -Parent) -Leaf) } |
    Select-Object -Last 1
if (-not $crtDir) { Fail 'Visual C++ redistributable DLLs (VC\Redist\MSVC\...\x64) not found.' }
Write-Host "  VC++ runtime from $crtDir"
foreach ($dll in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
    $src = Join-Path $crtDir $dll
    if (-not (Test-Path $src)) { Fail "Missing $src" }
    Copy-Item $src (Join-Path $stage $dll) -Force
}
Copy-Item (Join-Path $repo 'LICENSE') $stage -Force
Copy-Item (Join-Path $repo 'README.md') $stage -Force
Copy-Item (Join-Path $repo 'THIRD-PARTY-NOTICES.md') $stage -Force

Step 'Packing the portable ZIP'
$zip = Join-Path $dist "reshot-$Version-win-x64-portable.zip"
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
Write-Host "  $zip"

# The installer shows the notices as plain text, so the Markdown is flattened for it.
$noticeTxt = Join-Path $dist 'THIRD-PARTY-NOTICES.txt'
$md = Get-Content (Join-Path $repo 'THIRD-PARTY-NOTICES.md') -Raw
$text = foreach ($block in [regex]::Split($md, '(?:\r?\n){2,}')) {
    $t = $block.Trim()
    if (-not $t) { continue }
    $t = (($t -split '\r?\n') | ForEach-Object { $_.Trim() }) -join ' '
    $t = $t -replace '^#{1,6}\s*', ''
    $t = $t -replace '\[([^\]]+)\]\((https?://[^)]+)\)', '$1: $2'
    $t = $t -replace '\[([^\]]+)\]\([^)]*\)', '$1'
    $t = $t -replace '\*\*([^*]+)\*\*', '$1'
    $t -replace '`', ''
    ''
}
$text -join "`r`n" | Set-Content $noticeTxt -Encoding utf8

Step 'Building the installer'
$iscc = Get-Command 'ISCC.exe' -ErrorAction SilentlyContinue
if (-not $iscc) {
    foreach ($guess in @(
            "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
            "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
            "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe")) {
        if (Test-Path $guess) { $iscc = Get-Item $guess; break }
    }
}
if ($iscc) {
    & $iscc.FullName (Join-Path $PSScriptRoot 'installer.iss') `
        /DAppVersion=$Version /DPayloadDir=$stage /DOutputDir=$dist /DNoticeFile=$noticeTxt
    if ($LASTEXITCODE -ne 0) { Fail 'Inno Setup failed.' }
    Write-Host "  $(Join-Path $dist "reshot-$Version-setup.exe")"
}
else {
    Write-Host '  Inno Setup 6 not found; skipping the installer.' -ForegroundColor Yellow
}

Step 'Checksums'
$sums = Join-Path $dist 'SHA256SUMS.txt'
Get-ChildItem (Join-Path $dist '*') -File -Include '*.zip', '*.exe' | ForEach-Object {
    $h = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower()
    "$h  $($_.Name)"
} | Set-Content $sums -Encoding ascii
Write-Host "  $sums"
