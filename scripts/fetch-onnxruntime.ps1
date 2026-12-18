# Hämtar Microsofts onnxruntime.dll 1.24.2 till src-tauri\embedded\ (samma fil och kontrollsummor
# som i .github/workflows/build-windows.yml). Krävs för bygge med --features embedded-ort.
$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)
$ver = "1.24.2"
$pkgSha = "782564d3d68e87269ea1812cc94710ad06fe014faf093f01a6f89d0bd58719d3"
$dllSha = "114947d633e6844ce3c4b51ef6678f776628571d08a5763859c61642c8dcca9c"
$dst = "src-tauri/embedded/onnxruntime.dll"
if ((Test-Path $dst) -and ((Get-FileHash $dst -Algorithm SHA256).Hash.ToLower() -eq $dllSha)) { Write-Host "Finns redan: $dst"; exit 0 }
$tmp = Join-Path $env:TEMP "ort-$ver"
New-Item -ItemType Directory -Force $tmp | Out-Null
Invoke-WebRequest "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/$ver/microsoft.ml.onnxruntime.$ver.nupkg" -OutFile "$tmp/ort.zip"
if ((Get-FileHash "$tmp/ort.zip" -Algorithm SHA256).Hash.ToLower() -ne $pkgSha) { throw "Fel kontrollsumma för onnxruntime-paketet" }
Expand-Archive "$tmp/ort.zip" -DestinationPath "$tmp/x" -Force
New-Item -ItemType Directory -Force src-tauri/embedded | Out-Null
Copy-Item "$tmp/x/runtimes/win-x64/native/onnxruntime.dll" $dst -Force
if ((Get-FileHash $dst -Algorithm SHA256).Hash.ToLower() -ne $dllSha) { throw "Fel kontrollsumma för onnxruntime.dll" }
Write-Host "OK: $dst"
