<p align="center"><img src="crates/app/ui/app-icon.png" width="84" alt=""></p>

<h1 align="center">DPDFNet Denoiser</h1>

<p align="center">
Real-time neural noise suppression for your microphone on Windows.<br>
No virtual audio cable: it plugs into the microphone itself, so every app gets the clean signal.
</p>

<p align="center">
<a href="https://github.com/Mindal1ka/dpdfnet-denoiser/releases/latest"><img src="https://img.shields.io/github/v/release/Mindal1ka/dpdfnet-denoiser?label=download&color=4f46e5" alt="Download"></a>
<img src="https://img.shields.io/badge/Windows-11%20%7C%2010-0ea5e9" alt="Windows 11 | 10">
<img src="https://img.shields.io/badge/arch-x64-555" alt="x64">
<a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-555" alt="Apache-2.0"></a>
</p>

<p align="center"><img src="docs/img/flyout.png" height="380" alt="Tray flyout"> &nbsp; <img src="docs/img/window.png" height="380" alt="Main window"></p>

> **По-русски:** шумодав для микрофона на нейросети DPDFNet. Встраивается прямо в микрофон как
> эффект Windows (как Soundpad или Equalizer APO), поэтому чистый звук сразу получают Discord,
> Zoom, OBS, Telegram и браузер, без виртуальных кабелей. Интерфейс на русском.
> [Скачать установщик →](https://github.com/Mindal1ka/dpdfnet-denoiser/releases/latest)

## Features

- **Built into the microphone.** An Audio Processing Object (APO) inside the Windows audio engine;
  apps keep using the mic they already use, no device to switch to.
- **DPDFNet** neural network (Ceva), streaming at 48 kHz. Two models: *Light* (dpdfnet2, ~1.2 ms
  per 10 ms of audio) and *Quality* (dpdfnet8, ~3 ms). Runs on the CPU, about 1 % of a modern CPU.
- **65 ms added latency**, 40 ms of it is the model's look-ahead.
- **Per microphone**: its own switch, strength and before/after meter; several mics at once.
- **Never breaks your mic.** If the app is closed or denoising is off, audio passes through
  untouched with no delay. If the engine is late or crashes, the APO plays its own time-aligned
  signal, so sound never stops or jumps.
- **Tray flyout + main window**, light and dark, autostart.
- **Clean uninstall**: every microphone gets its original effect settings back.

## Install

1. Download `DPDFNet-Denoiser-Setup-<version>.exe` from
   [Releases](https://github.com/Mindal1ka/dpdfnet-denoiser/releases/latest).
2. Run it, pick the folder, autostart and which microphones to embed into, press «Установить».
   Windows asks for admin rights once; sound drops for a second while the audio service restarts.
3. The app lives in the tray. Click the icon for the flyout.

The installer and the driver are **not code-signed yet**, so SmartScreen may say *"Windows
protected your PC"*: click **More info → Run anyway**. Everything is built from this repository.

<p align="center"><img src="docs/img/setup.png" width="560" alt="Installer"></p>

**Uninstall:** Settings → Apps → DPDFNet Denoiser → Uninstall (or `uninstall.exe` in the program
folder). It restores the microphones, removes the files and, if you tick it, your settings.

## Requirements

| | |
|---|---|
| Windows 11, x64 | ✅ tested |
| Windows 10 22H2, x64 | should work, not tested on real hardware yet ([report](https://github.com/Mindal1ka/dpdfnet-denoiser/issues)) |
| Windows on ARM, 32-bit Windows, Windows 8.1 and older | ❌ not supported |
| Microsoft Edge WebView2 Runtime | part of Windows 11; on Windows 10 it comes with Edge. If it is missing, the app says so and links to the download |

## Troubleshooting

- **The installer says Windows did not load the denoiser.** Some systems only let *signed* effects
  into the audio engine. The installer offers to allow unsigned ones (`DisableProtectedAudioDG`,
  this slightly weakens the audio service's protection) and tests again.
- **Double processing.** Turn off the app's own noise suppression (Discord Krisp, Zoom, Teams)
  or set it to low, the mic already arrives clean.
- **A mic with vendor effects** (Realtek, Intel SST on laptops) is marked *experimental*: the
  denoiser is inserted in front of the vendor's own Windows 11 effects.
- **Logs:** the app → Настройки → Журнал драйвера (`C:\ProgramData\Denoiser\apo.log`).

## How it works

```
 microphone ─► Windows audio engine (audiodg.exe)
                 └─ denoiser_apo.dll ──► shared memory ──► tray app: DPDFNet engine (ONNX Runtime)
                        ▲                                              │
                        └──────────── enhanced audio ◄────────────────┘
               ─► every app that records from the microphone
```

The APO must not block or allocate on the real-time path, so it only copies samples into a
lock-free ring in shared memory and reads the enhanced samples back, delayed by a fixed amount.
The engine runs in the unelevated tray app on an MMCSS "Pro Audio" thread, one model instance per
stream. Protocol details: [`crates/ipc`](crates/ipc/src/lib.rs).

## Status

- M0 passthrough APO loads unsigned on Windows 11 · M1 Rust streaming engine matches Ceva's
  reference to −134 dB · M2 APO ⇄ engine over shared memory, 65 ms · M3 installer ·
  M4 tray app, per-microphone control
- Next: M5 code signing and CI builds; Windows 10 and ARM64 testing.

## Build from source

```powershell
cargo build --release
powershell -File tools\build-installer.ps1 -Ort C:\path\to\onnxruntime.dll
# -> dist\DPDFNet-Denoiser-Setup-<version>.exe
```

The installer packs the app, `apo-ctl`, the APO DLL, `onnxruntime.dll` and both models
(see below) into one exe. It runs as the user and elevates once for the machine-wide part: it
locks the install folder to admin-only writes (the audio engine loads the DLL from it),
registers the APO in place, embeds it into the chosen mics, adds a Start menu shortcut and an
Apps entry. Running it again updates in place.

### Layout

| crate | what |
|---|---|
| `crates/dsp-core` | streaming STFT/ISTFT (Vorbis window, 50 % overlap) around a `SpectralModel`; no allocation per hop |
| `crates/engine` | DPDFNet via ONNX Runtime (`ort`, loaded dynamically), `denoise-wav` CLI |
| `crates/apo` | `denoiser_apo.dll`, the COM APO loaded by `audiodg.exe` (hand-written vtables, aggregation-safe, no allocation on the real-time path) |
| `crates/ipc` | shared-memory layout between APO and engine: 8 slots, lock-free rings, session handshake, heartbeats |
| `crates/engine` → `denoiser-engine` | serves every APO instance with its own denoiser, MMCSS "Pro Audio" thread |
| `crates/app` → `dpdfnet-denoiser.exe` | tray app: flyout + window (plain HTML/CSS/JS in `ui/`), engine thread, settings |
| `crates/apo-ctl` | CLI: self-test, link test, install on an endpoint with backup, uninstall/rollback, diagnostics |
| `crates/setup` → `dpdfnet-setup.exe` | installer/uninstaller (Tauri); the program files are packed into it at build time |

### Build

```powershell
cargo build --release
.\target\release\apo-ctl.exe selftest
```

### Models

Download from [Ceva-IP/DPDFNet](https://huggingface.co/Ceva-IP/DPDFNet/tree/main/onnx) into `models/`
(`dpdfnet2_48khz_hr.onnx`, `dpdfnet8_48khz_hr.onnx`). ONNX Runtime: any `onnxruntime.dll` ≥ 1.22.

```powershell
.\target\release\denoise-wav.exe noisy.wav clean.wav --model models\dpdfnet2_48khz_hr.onnx --ort C:\path\to\onnxruntime.dll
```

`tools/m1/` holds the reference comparison (`pip install dpdfnet`, then `ref.py` / `cmp.py`).

### Run the app from source

```powershell
cargo build --release
copy C:\path\to\onnxruntime.dll target\release\
.\target\release\dpdfnet-denoiser.exe          # --tray to start hidden
```

The app looks for `onnxruntime.dll` next to itself (or `DPDF_ORT`) and for `models\` next to
itself or in the repository root. Microphones → «Встроить» installs the APO on a mic (one UAC
prompt, restarts the audio service). A second launch with `--flyout` toggles the tray flyout.

### Live test without the app (elevated PowerShell)

The APO creates the `Global\` section when a stream starts; `denoiser-engine` attaches to it unelevated.

```powershell
cd target\release
.\apo-ctl.exe install --endpoint <id> --slot efx --modes default,communications,speech,raw
.\denoiser-engine.exe --model ..\..\models\dpdfnet2_48khz_hr.onnx --ort C:\path\to\onnxruntime.dll
.\apo-ctl.exe restart-audio      # streams connect to the engine when they start
.\apo-ctl.exe mix 0              # 0..1, live A/B between dry and denoised
.\apo-ctl.exe capture --endpoint <id> --raw --secs 5 --out raw.wav
```

Without elevation, `DPDF_IPC_NAMESPACE=Local` runs both ends in one session:
`apo-ctl linktest noisy.wav out.wav` loads the APO DLL in-process and plays a file through a
running engine at real-time pace; `tools/m2/check.py` verifies every 10 ms block is either
bit-exact engine output or the aligned dry fallback.

### APO by hand (elevated PowerShell)

```powershell
cd target\release
.\apo-ctl.exe list                                        # capture endpoints and their effect slots
.\apo-ctl.exe install --endpoint <id> --slot sfx          # or cmfx on Windows 11 composite drivers
.\apo-ctl.exe log                                         # did audiodg load us?
.\apo-ctl.exe gain -20                                    # audible marker, then restart-audio
.\apo-ctl.exe uninstall --all                             # restore everything
```

`install` saves the original effect values under `HKLM\SOFTWARE\Denoiser\Backup` and a full
`reg export` of the endpoint under `C:\ProgramData\Denoiser\backup`. The APO logs to
`C:\ProgramData\Denoiser\apo.log`.

## License

Code: Apache-2.0, see [LICENSE](LICENSE) and [NOTICE](NOTICE). DPDFNet models © Ceva, Apache-2.0. ONNX Runtime © Microsoft, MIT.

