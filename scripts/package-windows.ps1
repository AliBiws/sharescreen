# Builds a standalone ShareScreen.exe (static C runtime, icon embedded) and
# packages it as dist\ShareScreen-<version>-windows-<arch>.zip
#
#   pwsh scripts/package-windows.ps1                       # x86_64
#   pwsh scripts/package-windows.ps1 -Target aarch64-pc-windows-msvc
param(
    [string]$Target = "x86_64-pc-windows-msvc"
)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$arch = if ($Target -like "aarch64*") { "arm64" } else { "x64" }
$name = "ShareScreen-$version-windows-$arch"

rustup target add $Target | Out-Null
cargo build --release --locked --target $Target
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

$exe = "target\$Target\release\sharescreen.exe"

# Standalone check: the C runtime must be linked in, not loaded from a DLL.
foreach ($dll in @("VCRUNTIME140.dll", "MSVCP140.dll", "api-ms-win-crt-runtime")) {
    if (Select-String -Path $exe -Pattern $dll -SimpleMatch -Quiet) {
        throw "$exe depends on $dll; the static CRT setting in .cargo/config.toml was not applied"
    }
}

if (Test-Path dist) { Remove-Item dist -Recurse -Force }
$stage = "dist\$name"
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item $exe "$stage\ShareScreen.exe"
Copy-Item README.md "$stage\README.md"
Copy-Item LICENSE "$stage\LICENSE.txt"
Compress-Archive -Path "$stage\*" -DestinationPath "dist\$name.zip"
# The bare .exe as well, for people who just want to download and run it.
Copy-Item $exe "dist\$name.exe"
Remove-Item $stage -Recurse -Force

Get-ChildItem dist | Format-Table Name, Length
