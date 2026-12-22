# Startar appen i utvecklingsläge med rätt byggmiljö, i ett steg.
#   .\scripts\dev.ps1            # med GPU (Vulkan)
#   .\scripts\dev.ps1 -Cpu       # utan Vulkan (snabbare bygge, ingen Vulkan SDK behövs)
#   .\scripts\dev.ps1 -Test      # kör enhetstesterna i stället för att starta appen
param([switch]$Cpu, [switch]$Test)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
. "$PSScriptRoot\dev-env.ps1"
if (-not (Test-Path "src-tauri\embedded\onnxruntime.dll")) { & "$PSScriptRoot\fetch-onnxruntime.ps1" }

if ($Test) {
    cargo test --lib --no-default-features --features embedded-ort --manifest-path src-tauri\Cargo.toml
    exit $LASTEXITCODE
}
if (-not (Test-Path "node_modules")) { npm install }
if (-not (Test-Path "src\app.css")) { npm run build:css }
if ($Cpu) {
    npm run tauri dev -- --features embedded-ort -- --no-default-features
} else {
    npm run tauri dev -- --features embedded-ort
}
