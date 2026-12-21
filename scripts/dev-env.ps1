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
if (-not $inc) { Write-Warning "Hittade inte clangs headers under $llvm\lib\clang." }
# libclang plockar inte alltid upp INCLUDE själv, så skicka med katalogerna explicit.
# Avslutande \ tas bort, annars tolkas \" som ett escapat citattecken när bindgen delar strängen.
$sysDirs = @($env:INCLUDE -split ';' | Where-Object { $_ -and (Test-Path $_) } | ForEach-Object { $_.TrimEnd('\') })
$clangArgs = @()
if ($inc) { $clangArgs += "-I`"$inc`"" }
$clangArgs += $sysDirs | ForEach-Object { "-isystem`"$_`"" }
$env:BINDGEN_EXTRA_CLANG_ARGS = $clangArgs -join ' '

# Samma CRT-inställningar som CI (build-windows.yml): appen länkar C-runtime statiskt (+crt-static,
# se src-tauri/.cargo/config.toml), så whisper.cpp måste också byggas med /MT. Annars blir det
# länkfel med __imp_-symboler (fgetc, fwrite, getenv ...). whisper-rs-sys skickar CMAKE_*-variabler
# vidare till CMake.
$env:CMAKE_GENERATOR = "Ninja"
$env:CFLAGS = "/MT"
$env:CXXFLAGS = "/MT"
$env:CMAKE_POLICY_DEFAULT_CMP0091 = "NEW"
$env:CMAKE_MSVC_RUNTIME_LIBRARY = "MultiThreaded"

# Kort byggkatalog: Vulkan-bygget av whisper.cpp skapar sökvägar som annars passerar 260 tecken,
# och cl.exe klarar inte långa sökvägar till .pdb-filer (fel C1041). CI gör samma sak (D:\t).
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $env:USERPROFILE "tt" }

# Vulkan SDK: whisper.cpp i whisper-rs-sys 0.15 fungerar med 1.4.309.0 (samma som CI). Med 1.4.370
# saknades 32 shaders vid länkningen (set_rows_*_rte). Varna om en annan version används.
if ($env:VULKAN_SDK -and ($env:VULKAN_SDK -notmatch '1\.4\.309\.0')) {
    Write-Warning "VULKAN_SDK = $env:VULKAN_SDK. GPU-bygget är testat med 1.4.309.0; andra versioner kan ge länkfel."
}

Write-Host "Byggmiljö klar:" -ForegroundColor Green
Write-Host "  INCLUDE                  = $(if ($env:INCLUDE) { 'satt' } else { 'SAKNAS' })"
Write-Host "  LIBCLANG_PATH            = $env:LIBCLANG_PATH"
Write-Host "  BINDGEN_EXTRA_CLANG_ARGS = $($clangArgs.Count) kataloger ($($sysDirs.Count) från INCLUDE)"
Write-Host "  CRT                      = statisk (/MT), CMake-generator Ninja"
Write-Host "  CARGO_TARGET_DIR         = $env:CARGO_TARGET_DIR"
