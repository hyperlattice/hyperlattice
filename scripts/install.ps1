param(
    [string]$Version = "latest",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\Hyperlattice\bin"),
    [string]$Repo = "hyperlattice/hyperlattice",
    [string]$ReleaseBase = "",
    [switch]$NoPath
)

$ErrorActionPreference = "Stop"

$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
switch -Regex ($arch) {
    "^(AMD64|x86_64)$" { $rustArch = "x86_64" }
    "^(ARM64|aarch64)$" { $rustArch = "x86_64" }
    default { throw "Unsupported architecture: $arch" }
}

$target = "$rustArch-pc-windows-msvc"
$asset = "hyperlattice-$target.zip"
$checksum = "$asset.sha256"

if ($ReleaseBase) {
    $baseUrl = $ReleaseBase.TrimEnd("/")
} elseif ($Version -eq "latest") {
    $baseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
    $baseUrl = "https://github.com/$Repo/releases/download/$tag"
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("hyperlattice-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

try {
    Write-Host "Installing Hyperlattice for $target..."
    $assetPath = Join-Path $tmp $asset
    $checksumPath = Join-Path $tmp $checksum
    $downloaded = $false
    if (-not $ReleaseBase -and (Get-Command gh -ErrorAction SilentlyContinue)) {
        $ghArgs = @("release", "download")
        if ($tag) { $ghArgs += $tag }
        $ghArgs += @("--repo", $Repo, "--pattern", $asset, "--pattern", $checksum, "--dir", $tmp, "--clobber")
        try {
            & gh @ghArgs 2>$null | Out-Null
            $downloaded = ($LASTEXITCODE -eq 0) -and (Test-Path $assetPath) -and (Test-Path $checksumPath)
        } catch {
            $downloaded = $false
        }
    }
    if (-not $downloaded) {
        try {
            Invoke-WebRequest -Uri "$baseUrl/$asset" -OutFile $assetPath
            Invoke-WebRequest -Uri "$baseUrl/$checksum" -OutFile $checksumPath
        } catch {
            throw "Could not download the Hyperlattice release. Check the release tag or build from source with Cargo (see README). $_"
        }
    }

    $expected = ((Get-Content $checksumPath -TotalCount 1) -split "\s+")[0].ToLowerInvariant()
    $actual = (Get-FileHash -Path $assetPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "Checksum verification failed for $asset."
    }

    $packageDir = Join-Path $tmp "package"
    Expand-Archive -Path $assetPath -DestinationPath $packageDir -Force
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Copy-Item (Join-Path $packageDir "hyperlattice.exe") (Join-Path $InstallDir "hyperlattice.exe") -Force
    $handoff = Join-Path $packageDir "hl-handoff.exe"
    if (Test-Path $handoff) {
        Copy-Item $handoff (Join-Path $InstallDir "hl-handoff.exe") -Force
    }
    $muxServer = Join-Path $packageDir "hyperlattice-mux-server.exe"
    if (Test-Path $muxServer) {
        Copy-Item $muxServer (Join-Path $InstallDir "hyperlattice-mux-server.exe") -Force
    }

    if (-not $NoPath) {
        $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
        $entries = @()
        if ($userPath) { $entries = $userPath -split ";" }
        if ($entries -notcontains $InstallDir) {
            $newPath = if ($userPath) { "$userPath;$InstallDir" } else { $InstallDir }
            [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        }
        if (($env:Path -split ";") -notcontains $InstallDir) {
            $env:Path = "$InstallDir;$env:Path"
        }
    }

    & (Join-Path $InstallDir 'hyperlattice.exe') --version | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "The installed Hyperlattice binary could not run on this machine."
    }

    Write-Host "Hyperlattice is installed at $(Join-Path $InstallDir 'hyperlattice.exe')"
    Write-Host "Open a new terminal, then run: hyperlattice --help"
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
