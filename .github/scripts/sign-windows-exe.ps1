# Sign a Windows executable with Certum SimplySign via ssign.
#
# Used as the Tauri `bundle.windows.signCommand` for the CI release build. Tauri
# invokes it once per file it bundles, right after patching the app binary with
# the bundle-type marker — and that patch invalidates any Authenticode signature
# applied before bundling, so signing has to happen here instead.
#
# Only .exe files are signed. Alongside the app binary and the NSIS installer,
# Tauri also hands over the stock NSIS plugin DLLs, whose signatures never make
# it into the installer (tauri-apps/tauri#16208); skipping them avoids pointless
# cloud signing calls.
#
# SSIGN_PATH points at the ssign.exe downloaded by the workflow, and the Certum
# credentials come from CERTUM_EMAIL / CERTUM_OTP in the environment.

param(
  [Parameter(Mandatory = $true, Position = 0)]
  [string]$Path
)

$ErrorActionPreference = 'Stop'

if ([System.IO.Path]::GetExtension($Path) -ne '.exe') {
  Write-Host "signCommand: skipping non-executable $Path"
  exit 0
}

if ([string]::IsNullOrWhiteSpace($env:SSIGN_PATH) -or -not (Test-Path $env:SSIGN_PATH)) {
  throw "SSIGN_PATH is not set or does not point to ssign.exe"
}

Write-Host "Signing $Path with ssign"
& $env:SSIGN_PATH $Path
if ($LASTEXITCODE -ne 0) { throw "ssign failed for $Path (exit code $LASTEXITCODE)" }
