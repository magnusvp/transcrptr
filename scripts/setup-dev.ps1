# Installerar byggverktygen för Transkribera på Windows med winget.
# Kör i PowerShell (vanlig användare räcker oftast; Build Tools kan be om admin via UAC).
#   powershell -ExecutionPolicy Bypass -File scripts\setup-dev.ps1
# Lägg till -SkipVulkan om du bara ska köra enhetstester (cargo test --no-default-features).
param([switch]$SkipVulkan)
$ErrorActionPreference = "Stop"

function Install($id, $extra = @()) {
    Write-Host "==> $id" -ForegroundColor Cyan
    winget install --id $id --exact --accept-source-agreements --accept-package-agreements @extra
    # -1978335189 = redan installerad
    if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne -1978335189) { Write-Warning "${id}: winget avslutade med $LASTEXITCODE" }
}

# MSVC-kompilator och länkare (krävs alltid: Rusts länkare på Windows + whisper.cpp är C++)
Install "Microsoft.VisualStudio.2022.BuildTools" @("--override", "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended")
Install "Kitware.CMake"
Install "Ninja-build.Ninja"
Install "OpenJS.NodeJS.LTS"
Install "Rustlang.Rustup"
# libclang behövs av bindgen (whisper-rs-sys genererar Rust-bindningar till whisper.cpp vid bygget).
Install "LLVM.LLVM"
$llvmBin = "C:\Program Files\LLVM\bin"
if (Test-Path "$llvmBin\libclang.dll") {
    [Environment]::SetEnvironmentVariable("LIBCLANG_PATH", $llvmBin, "User")
    $env:LIBCLANG_PATH = $llvmBin
    Write-Host "LIBCLANG_PATH = $llvmBin"
} else {
    Write-Warning "Hittade inte libclang.dll i $llvmBin. Sätt LIBCLANG_PATH till mappen där den finns."
}
if (-not $SkipVulkan) {
    # Exakt 1.4.309.0 (samma som CI). Nyare SDK (1.4.370) gav länkfel med saknade shaders.
    # Är en nyare version redan installerad vägrar winget nedgradera: avinstallera den först.
    Install "KhronosGroup.VulkanSDK" @("--version", "1.4.309.0")
}

# Långa sökvägar (krävs av bygget). Kräver admin; hoppar över annars.
try {
    Set-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem" -Name "LongPathsEnabled" -Value 1 -Force
    git config --global core.longpaths true
} catch { Write-Warning "Kunde inte slå på långa sökvägar (kör som administratör en gång)." }

Write-Host "`nKlart. Öppna en NY terminal (så PATH uppdateras) och kör:" -ForegroundColor Green
Write-Host "  rustup target add x86_64-pc-windows-msvc"
Write-Host "  . .\scripts\dev-env.ps1      # i varje ny terminal (punkt + mellanslag först)"
Write-Host "  .\scripts\fetch-onnxruntime.ps1"
Write-Host "  cd src-tauri; cargo test --lib --no-default-features --features embedded-ort"
