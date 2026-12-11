# ratfetch installer for Windows.
#
#   irm https://tuna4ll.github.io/ratfetch/install.ps1 | iex
#
# Downloads the prebuilt binary for this machine from the latest GitHub
# release, verifies its checksum, and puts it in a directory on the user PATH.
#
# Knobs (all optional):
#   $env:RATFETCH_VERSION = "v0.3.0"   install a specific tag instead of the latest
#   $env:RATFETCH_INSTALL_DIR = "DIR"  where ratfetch.exe lands
#   $env:RATFETCH_NO_MODIFY_PATH = "1" never touch the user PATH

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"  # the progress bar makes downloads crawl

$Repo = "tuna4ll/ratfetch"

function Fail($message) {
    Write-Host "error: $message" -ForegroundColor Red
    exit 1
}

# PROCESSOR_ARCHITEW6432 is set when a 32-bit shell runs on a 64-bit OS.
$machine = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
switch ($machine) {
    "AMD64" { $arch = "x86_64" }
    "ARM64" { $arch = "aarch64" }
    default { Fail "unsupported architecture: $machine. Build from source: cargo install --git https://github.com/$Repo" }
}
$target = "$arch-pc-windows-msvc"

$version = $env:RATFETCH_VERSION
if (-not $version) {
    Write-Host ":: resolving the latest release"
    try {
        $version = (Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest").tag_name
    } catch {
        Fail "could not resolve the latest release. Set `$env:RATFETCH_VERSION = 'vX.Y.Z'."
    }
}

$name = "ratfetch-$version-$target"
$base = "https://github.com/$Repo/releases/download/$version"
Write-Host ":: installing ratfetch $version for $target"

$tmp = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $zip = Join-Path $tmp "$name.zip"
    try { Invoke-WebRequest "$base/$name.zip" -OutFile $zip -UseBasicParsing }
    catch { Fail "no build published for $target in $version." }

    $sums = Join-Path $tmp "SHA256SUMS"
    try { Invoke-WebRequest "$base/SHA256SUMS" -OutFile $sums -UseBasicParsing }
    catch { Fail "could not download SHA256SUMS - refusing an unverified install." }

    # sha256sum marks files hashed in binary mode with a leading "*".
    $line = Get-Content $sums | Where-Object { $_ -match "\s\*?$([regex]::Escape("$name.zip"))$" } | Select-Object -First 1
    if (-not $line) { Fail "SHA256SUMS has no entry for $name.zip." }
    $expected = ($line -split "\s+")[0].ToLower()
    $actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
    if ($expected -ne $actual) { Fail "checksum mismatch for $name.zip - refusing to install." }
    Write-Host "checksum verified" -ForegroundColor Green

    Expand-Archive $zip -DestinationPath $tmp -Force
    $exe = Join-Path $tmp "$name\ratfetch.exe"
    if (-not (Test-Path $exe)) { Fail "the archive did not contain ratfetch.exe." }

    $dir = $env:RATFETCH_INSTALL_DIR
    if (-not $dir) { $dir = Join-Path $env:LOCALAPPDATA "Programs\ratfetch" }
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    Copy-Item $exe (Join-Path $dir "ratfetch.exe") -Force
    Write-Host "installed $dir\ratfetch.exe" -ForegroundColor Green
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
$onPath = ($userPath -split ";") -contains $dir
if (-not $onPath -and $env:RATFETCH_NO_MODIFY_PATH -ne "1") {
    $newPath = if ($userPath) { "$userPath;$dir" } else { $dir }
    [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
    $env:Path = "$env:Path;$dir"
    Write-Host "added $dir to your user PATH - open a new terminal to pick it up" -ForegroundColor Green
} elseif (-not $onPath) {
    Write-Host ":: $dir is not on your PATH."
}

Write-Host ""
Write-Host "ratfetch $version is ready. Run ratfetch to start, or ratfetch --once for a single frame." -ForegroundColor Green
