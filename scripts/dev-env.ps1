# Sätter upp byggmiljön i den AKTUELLA PowerShell-sessionen. Dot-sourca den (punkt + mellanslag):
#   . .\scripts\dev-env.ps1
# Behövs för att bindgen (whisper-rs-sys) ska hitta C-headers:
#  - MSVC/Windows SDK-headers (stdio.h m.fl.) via INCLUDE, som Visual Studios utvecklarmiljö sätter.
#  - clangs egna headers (stdbool.h m.fl.) via BINDGEN_EXTRA_CLANG_ARGS.

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not $env:INCLUDE) {
    if (-not (Test-Path $vswhere)) { throw "Hittar inte vswhere.exe. Är Visual Studio Build Tools installerat?" }
    $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $vs) { throw "Hittar ingen Visual Studio-installation med C++-verktyg (VCTools)." }
    $here = Get-Location
    & "$vs\Common7\Tools\Launch-VsDevShell.ps1" -Arch amd64 -HostArch amd64 -SkipAutomaticLocation | Out-Null
    Set-Location $here
}
if (-not $env:INCLUDE) { Write-Warning "INCLUDE är fortfarande tomt - MSVC-headers kommer inte att hittas." }

$llvm = "C:\Program Files\LLVM"
if (-not $env:LIBCLANG_PATH -and (Test-Path "$llvm\bin\libclang.dll")) { $env:LIBCLANG_PATH = "$llvm\bin" }
$inc = (Get-ChildItem "$llvm\lib\clang\*\include" -Directory -ErrorAction SilentlyContinue | Select-Object -First 1).FullName
if ($inc) { $env:BINDGEN_EXTRA_CLANG_ARGS = "-I`"$inc`"" } else { Write-Warning "Hittade inte clangs headers under $llvm\lib\clang." }

Write-Host "Byggmiljö klar:" -ForegroundColor Green
Write-Host "  INCLUDE                  = $(if ($env:INCLUDE) { 'satt' } else { 'SAKNAS' })"
Write-Host "  LIBCLANG_PATH            = $env:LIBCLANG_PATH"
Write-Host "  BINDGEN_EXTRA_CLANG_ARGS = $env:BINDGEN_EXTRA_CLANG_ARGS"
