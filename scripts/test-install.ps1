# Test scripts/install.ps1 against a directory of Windows release files.
# Usage: pwsh -File scripts/test-install.ps1 -AssetsDir <dir>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$AssetsDir
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

$installer = Join-Path $PSScriptRoot 'install.ps1'
$AssetsDir = (Resolve-Path -LiteralPath $AssetsDir).Path
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("spacemux-test-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
$script:pass = 0

function Ok([string]$Name) {
    $script:pass++
    Write-Output "ok $script:pass - $Name"
}

function Assert([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw "not ok - $Message" }
}

function Invoke-Installer([string[]]$InstallerArgs) {
    $output = & pwsh -NoProfile -File $installer @InstallerArgs -NoPathUpdate 2>&1 | Out-String
    return @{ Code = $LASTEXITCODE; Output = $output }
}

function Copy-Asset([string]$Name) {
    $dir = Join-Path $work $Name
    New-Item -ItemType Directory -Path $dir | Out-Null
    Get-ChildItem -LiteralPath $AssetsDir -File | Copy-Item -Destination $dir
    return $dir
}

try {
    $zip = (Get-ChildItem -LiteralPath $AssetsDir -Filter 'spacemux-cli-*-windows-x86_64.zip' | Select-Object -First 1).Name
    Assert ($null -ne $zip) 'Windows CLI zip present in assets'

    # 1. Clean install.
    $bin = Join-Path $work 'bin'
    $r = Invoke-Installer @('-FromDir', $AssetsDir, '-InstallDir', $bin)
    Assert ($r.Code -eq 0) "install.ps1 succeeds with valid checksums: $($r.Output)"
    $exe = Join-Path $bin 'spacemux.exe'
    Assert (Test-Path -LiteralPath $exe) 'spacemux.exe installed'
    & $exe --version | Out-Null
    Assert ($LASTEXITCODE -eq 0) 'installed spacemux.exe runs --version'
    Assert ($r.Output -match 'verified spacemux-cli-') 'install output reports checksum verification'
    Ok 'installs the CLI into -InstallDir after verifying SHA256'

    # 2. Reinstall over an existing binary.
    $r = Invoke-Installer @('-FromDir', $AssetsDir, '-InstallDir', $bin)
    Assert ($r.Code -eq 0) "reinstall succeeds: $($r.Output)"
    Ok 'reinstall over an existing binary'

    # 3. Tampered zip is rejected.
    $bad = Copy-Asset 'bad'
    [System.IO.File]::AppendAllText((Join-Path $bad $zip), 'tampered')
    $badBin = Join-Path $work 'bad-bin'
    $r = Invoke-Installer @('-FromDir', $bad, '-InstallDir', $badBin)
    Assert ($r.Code -ne 0) 'install.ps1 must fail when the zip does not match SHA256SUMS'
    Assert ($r.Output -match 'SHA256 mismatch') "failure mentions SHA256 mismatch: $($r.Output)"
    Assert (-not (Test-Path -LiteralPath (Join-Path $badBin 'spacemux.exe'))) 'nothing installed after a checksum mismatch'
    Ok 'rejects a tampered archive (bad hash) and installs nothing'

    # 4. Wrong recorded hash is rejected.
    $wrong = Copy-Asset 'wrong'
    $lines = Get-Content -LiteralPath (Join-Path $wrong 'SHA256SUMS') | ForEach-Object {
        if ($_ -match [regex]::Escape($zip)) { ('0' * 64) + '  ' + $zip } else { $_ }
    }
    Set-Content -LiteralPath (Join-Path $wrong 'SHA256SUMS') -Value $lines
    $wrongBin = Join-Path $work 'wrong-bin'
    $r = Invoke-Installer @('-FromDir', $wrong, '-InstallDir', $wrongBin)
    Assert ($r.Code -ne 0) 'install.ps1 must fail when SHA256SUMS lists a different hash'
    Assert (-not (Test-Path -LiteralPath (Join-Path $wrongBin 'spacemux.exe'))) 'nothing installed after a wrong recorded hash'
    Ok 'rejects an archive whose recorded SHA256 differs'

    # 5. Missing SHA256SUMS is rejected.
    $nosums = Copy-Asset 'nosums'
    Remove-Item -LiteralPath (Join-Path $nosums 'SHA256SUMS')
    $r = Invoke-Installer @('-FromDir', $nosums, '-InstallDir', (Join-Path $work 'nosums-bin'))
    Assert ($r.Code -ne 0) 'install.ps1 must fail when SHA256SUMS is missing'
    Ok 'rejects a release without SHA256SUMS'

    Write-Output "all $script:pass install tests passed"
}
finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}

# Propagate success explicitly: the expected-failure cases leave a non-zero
# $LASTEXITCODE behind, which pwsh -File would otherwise return.
exit 0
