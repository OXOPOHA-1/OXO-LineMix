# Builds what a release offers for download, into dist\:
#   OXO-LineMix-Setup-<version>.exe   the installer, carrying the program and the cable driver
#   OXO-LineMix-<version>-portable.zip  the program alone, for those who install the driver themselves
#
# Run from anywhere:  powershell -ExecutionPolicy Bypass -File tools\package.ps1
#
# The cable driver's installer is the official usbip-win2 release, checked by its hash. Put it in
# redist\ or let the script download it.

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$driverName = 'USBip-0.9.8.1-x64.exe'
$driverUrl = "https://github.com/vadimgrn/usbip-win2/releases/download/v.0.9.8.1/$driverName"
$driverHash = '38CAD6D4432B52D5BB9409D9AD03B72FDFFC4ADA4CD3A48FBECA1A2752A8518A'

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
Write-Host "OXO LineMix $version"

# A build of its own, apart from target\release, so a copy of LineMix running from there is
# left alone. The folders it was built in are not written into the program: they say nothing
# about it and are nobody's business.
$build = Join-Path $root 'target\dist-build'
$prefixes = @("$root=linemix")
if ($env:CARGO_HOME) { $prefixes += "$($env:CARGO_HOME)=cargo" } else { $prefixes += "$(Join-Path $HOME '.cargo')=cargo" }
if ($env:RUSTUP_HOME) { $prefixes += "$($env:RUSTUP_HOME)=rustup" } else { $prefixes += "$(Join-Path $HOME '.rustup')=rustup" }
# The C runtime goes into both programs (crt-static). Linked the usual way they need
# VCRUNTIME140.dll, which is not part of Windows: on a computer where nothing else has
# brought it, neither the installer nor the program started.
$flags = @('-Ctarget-feature=+crt-static') + ($prefixes | ForEach-Object { "--remap-path-prefix=$_" })
# Separated by 0x1F, so folders with spaces in their names stay whole.
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1F

cargo build --release --locked -p linemix -p linemix-setup --target-dir $build
if ($LASTEXITCODE -ne 0) { throw 'The build failed.' }
Remove-Item Env:CARGO_ENCODED_RUSTFLAGS

$program = Join-Path $build 'release\linemix.exe'
$setup = Join-Path $build 'release\oxo-linemix-setup.exe'

# The driver, as its author released it.
$driver = Join-Path $root "redist\$driverName"
if (-not (Test-Path $driver)) {
    New-Item -ItemType Directory -Force (Split-Path $driver) | Out-Null
    Write-Host "Downloading $driverUrl"
    Invoke-WebRequest -Uri $driverUrl -OutFile $driver -UseBasicParsing
}
$hash = (Get-FileHash $driver -Algorithm SHA256).Hash
if ($hash -ne $driverHash) { throw "$driver is not the expected file (SHA256 $hash)." }
$signature = Get-AuthenticodeSignature $driver
if ($signature.Status -ne 'Valid') { throw "$driver is not validly signed ($($signature.Status))." }

$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null

# The installer: the setup program with the files appended to it, as
# crates\setup\src\payload.rs reads them: per file its name's length (u16), the name
# (UTF-8), its length (u64), its bytes; then how many (u32), where they start (u64),
# and LMXSETUP.
$installer = Join-Path $dist "OXO-LineMix-Setup-$version.exe"
$carried = [ordered]@{
    'linemix.exe'            = $program
    'usbip-win2-setup.exe'   = $driver
    'usbip-win2-LICENSE.txt' = (Join-Path $root 'packaging\usbip-win2-LICENSE.txt')
}
$out = [System.IO.File]::Create($installer)
try {
    $writer = New-Object System.IO.BinaryWriter($out)
    $writer.Write([System.IO.File]::ReadAllBytes($setup))
    $start = [uint64]$out.Position
    foreach ($name in $carried.Keys) {
        $nameBytes = [System.Text.Encoding]::UTF8.GetBytes($name)
        $bytes = [System.IO.File]::ReadAllBytes($carried[$name])
        $writer.Write([uint16]$nameBytes.Length)
        $writer.Write($nameBytes)
        $writer.Write([uint64]$bytes.Length)
        $writer.Write($bytes)
    }
    $writer.Write([uint32]$carried.Count)
    $writer.Write($start)
    $writer.Write([System.Text.Encoding]::ASCII.GetBytes('LMXSETUP'))
    $writer.Flush()
} finally {
    $out.Dispose()
}

# The portable copy: the program and its papers.
$portable = Join-Path $dist "OXO-LineMix-$version-portable.zip"
$staging = Join-Path $build 'portable'
Remove-Item -Recurse -Force $staging -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $staging | Out-Null
Copy-Item $program $staging
Copy-Item (Join-Path $root 'LICENSE') (Join-Path $staging 'LICENSE.txt')
Copy-Item (Join-Path $root 'NOTICE') (Join-Path $staging 'NOTICE.txt')
Copy-Item (Join-Path $root 'THIRD-PARTY.md') (Join-Path $staging 'THIRD-PARTY.txt')
Compress-Archive -Path (Join-Path $staging '*') -DestinationPath $portable -Force

Write-Host ''
foreach ($file in @($installer, $portable)) {
    $item = Get-Item $file
    '{0,-40} {1,8:N1} MB  SHA256 {2}' -f $item.Name, ($item.Length / 1MB), (Get-FileHash $file -Algorithm SHA256).Hash
}
