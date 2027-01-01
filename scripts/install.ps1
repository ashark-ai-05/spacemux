<#
.SYNOPSIS
  spacemux installer for Windows.

.DESCRIPTION
  Downloads the spacemux CLI zip for this CPU from GitHub Releases, checks its
  SHA256 against the release's SHA256SUMS file, and installs spacemux.exe into
  %LOCALAPPDATA%\Programs\spacemux\bin (or -InstallDir). Never needs admin rights.

  One-liner:
    irm https://raw.githubusercontent.com/ashark-ai-05/spacemux/main/scripts/install.ps1 | iex

  With options, download first and run the file:
    irm https://raw.githubusercontent.com/ashark-ai-05/spacemux/main/scripts/install.ps1 -OutFile install.ps1
    .\install.ps1 -Desktop -InstallDir C:\tools\spacemux

.PARAMETER Version
  Release tag to install, e.g. v0.1.0. Default: the latest published release. Env: SPACEMUX_VERSION.
.PARAMETER InstallDir
  Install directory. Default: %LOCALAPPDATA%\Programs\spacemux\bin. Env: SPACEMUX_INSTALL_DIR.
.PARAMETER Desktop
  Also install the desktop app for this user with the NSIS installer in silent mode.
.PARAMETER FromDir
  Read release files from a local directory instead of GitHub. Env: SPACEMUX_FROM_DIR.
.PARAMETER Repo
  GitHub repository. Default: ashark-ai-05/spacemux. Env: SPACEMUX_REPO.
.PARAMETER NoPathUpdate
  Do not add the install directory to the user PATH.
#>
[CmdletBinding()]
param(
    [string]$Version = $env:SPACEMUX_VERSION,
    [string]$InstallDir = $env:SPACEMUX_INSTALL_DIR,
    [switch]$Desktop,
    [string]$FromDir = $env:SPACEMUX_FROM_DIR,
    [string]$Repo = $(if ($env:SPACEMUX_REPO) { $env:SPACEMUX_REPO } else { 'ashark-ai-05/spacemux' }),
    [switch]$NoPathUpdate
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

function Assert-InstallRequirement([string]$Message) {
    throw "install.ps1: error: $Message"
}

if ($Version) {
    if ($Version -notmatch '^v') { $Version = "v$Version" }
    if ($Version -notmatch '^v[A-Za-z0-9._+-]+$') { Assert-InstallRequirement "invalid version: $Version" }
}
if ($Repo -notmatch '^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$') { Assert-InstallRequirement "invalid repo: $Repo" }
if (-not $InstallDir) {
    $InstallDir = Join-Path (Join-Path $env:LOCALAPPDATA 'Programs\spacemux') 'bin'
}

$archName = switch ($env:PROCESSOR_ARCHITECTURE) {
    'AMD64' { 'x86_64' }
    'ARM64' { 'arm64' }
    default { $env:PROCESSOR_ARCHITECTURE }
}
if ($archName -ne 'x86_64') {
    Assert-InstallRequirement "no prebuilt Windows $archName binaries yet; build from source: cargo install --git https://github.com/$Repo spacemux"
}

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("spacemux-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null

function Get-ReleaseFile([string]$Name) {
    $dest = Join-Path $tmp $Name
    if ($FromDir) {
        $src = Join-Path $FromDir $Name
        if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { Assert-InstallRequirement "$Name not found in $FromDir" }
        Copy-Item -LiteralPath $src -Destination $dest
    }
    else {
        if ($Version) {
            $url = "https://github.com/$Repo/releases/download/$Version/$Name"
        }
        else {
            $url = "https://github.com/$Repo/releases/latest/download/$Name"
        }
        try {
            [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
            Invoke-WebRequest -Uri $url -OutFile $dest -UseBasicParsing
        }
        catch {
            Assert-InstallRequirement "download failed: $url (is there a published release?) $($_.Exception.Message)"
        }
    }
    return $dest
}

function Read-Checksum([string]$Path) {
    $table = @{}
    foreach ($line in Get-Content -LiteralPath $Path) {
        if ($line -match '^([0-9A-Fa-f]{64})\s+\*?(.+?)\s*$') {
            $table[$Matches[2]] = $Matches[1].ToLowerInvariant()
        }
    }
    return $table
}

function Find-Asset([hashtable]$Table, [string]$Pattern) {
    $found = @($Table.Keys | Where-Object { $_ -match $Pattern })
    if ($found.Count -ne 1) {
        Assert-InstallRequirement "expected one release file matching $Pattern, found $($found.Count)"
    }
    return $found[0]
}

function Assert-Checksum([hashtable]$Table, [string]$Name, [string]$Path) {
    if (-not $Table.ContainsKey($Name)) { Assert-InstallRequirement "no SHA256 entry for $Name in SHA256SUMS" }
    $expected = $Table[$Name]
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        Assert-InstallRequirement "SHA256 mismatch for $($Name): expected $expected, got $actual. Refusing to install."
    }
    Write-Output "verified $Name (sha256 $actual)"
}

try {
    if ($FromDir -and -not (Test-Path -LiteralPath $FromDir -PathType Container)) {
        Assert-InstallRequirement "-FromDir $FromDir is not a directory"
    }
    $sums = Read-Checksum (Get-ReleaseFile 'SHA256SUMS')

    $cliName = Find-Asset $sums "^spacemux-cli-[A-Za-z0-9._+-]+-windows-$archName\.zip$"
    $cliZip = Get-ReleaseFile $cliName
    Assert-Checksum $sums $cliName $cliZip

    $extract = Join-Path $tmp 'cli'
    Expand-Archive -LiteralPath $cliZip -DestinationPath $extract -Force
    $cliExe = Get-ChildItem -LiteralPath $extract -Recurse -Filter 'spacemux.exe' | Select-Object -First 1
    if (-not $cliExe) { Assert-InstallRequirement "spacemux.exe not found inside $cliName" }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $target = Join-Path $InstallDir 'spacemux.exe'
    Copy-Item -LiteralPath $cliExe.FullName -Destination $target -Force
    Write-Output "installed $target"
    & $target --version

    if ($Desktop) {
        $setupName = Find-Asset $sums "^spacemux-desktop-[A-Za-z0-9._+-]+-windows-$archName\.exe$"
        $setup = Get-ReleaseFile $setupName
        Assert-Checksum $sums $setupName $setup
        $proc = Start-Process -FilePath $setup -ArgumentList '/S' -Wait -PassThru
        if ($proc.ExitCode -ne 0) { Assert-InstallRequirement "desktop installer exited with code $($proc.ExitCode)" }
        Write-Output "installed the spacemux desktop app for this user"
    }

    if (-not $NoPathUpdate) {
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $parts = @()
        if ($userPath) { $parts = @($userPath -split ';' | Where-Object { $_ }) }
        $normalized = $InstallDir.TrimEnd('\')
        $present = @($parts | Where-Object { $_.TrimEnd('\') -ieq $normalized }).Count -gt 0
        if (-not $present) {
            $newPath = (@($parts) + $InstallDir) -join ';'
            [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
            Write-Output "added $InstallDir to your user PATH; open a new terminal to use it"
        }
    }
    if (-not (($env:Path -split ';') | Where-Object { $_.TrimEnd('\') -ieq $InstallDir.TrimEnd('\') })) {
        $env:Path = "$InstallDir;$env:Path"
    }
}
finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
