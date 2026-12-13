# Builds dist\DPDFNet-Denoiser-Setup-<version>.exe: the tray app, apo-ctl, the APO DLL,
# ONNX Runtime and both models, packed into the setup (see crates/setup/build.rs).
#
#   powershell -File tools\build-installer.ps1 [-Ort path\to\onnxruntime.dll]
#
# onnxruntime.dll: -Ort, else $env:DPDF_ORT, else target\release\onnxruntime.dll.
param([string]$Ort = "")
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

cargo build --release -p dpdfnet-denoiser -p apo-ctl -p denoiser-apo
if ($LASTEXITCODE) { throw "cargo build failed" }

if (-not $Ort) { $Ort = $env:DPDF_ORT }
if (-not $Ort) { $Ort = "target\release\onnxruntime.dll" }
if (-not (Test-Path $Ort)) { throw "onnxruntime.dll not found ($Ort); pass -Ort" }
foreach ($m in "dpdfnet2_48khz_hr.onnx", "dpdfnet8_48khz_hr.onnx") {
  if (-not (Test-Path "models\$m")) { throw "models\$m missing" }
}

$stage = Join-Path $root "target\installer\payload"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force "$stage\models" | Out-Null
Copy-Item target\release\dpdfnet-denoiser.exe, target\release\apo-ctl.exe, target\release\denoiser_apo.dll $stage
Copy-Item $Ort "$stage\onnxruntime.dll"
Copy-Item models\dpdfnet2_48khz_hr.onnx, models\dpdfnet8_48khz_hr.onnx "$stage\models"
Copy-Item LICENSE, NOTICE $stage

$env:DPDF_PAYLOAD = $stage
cargo build --release -p dpdfnet-setup
if ($LASTEXITCODE) { throw "cargo build of the setup failed" }
Remove-Item Env:DPDF_PAYLOAD

$ver = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
New-Item -ItemType Directory -Force dist | Out-Null
$out = "dist\DPDFNet-Denoiser-Setup-$ver.exe"
Copy-Item target\release\dpdfnet-setup.exe $out -Force
"{0}  {1:N1} MB" -f $out, ((Get-Item $out).Length / 1MB)
