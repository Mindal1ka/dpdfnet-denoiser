# dpdfnet-denoiser

Real-time microphone noise suppression for Windows, built on
[DPDFNet](https://huggingface.co/Ceva-IP/DPDFNet), written in Rust.
It plugs into your existing microphone as an Audio Processing Object (APO), the way Soundpad
and Equalizer APO do: no virtual audio cable, every app gets the clean signal.

> Status: **M3 + M4**.
> - M0: a passthrough APO is loaded by the Windows audio engine on a real microphone
>   (unsigned, Windows 11 26300); EFX also sees RAW streams.
> - M1: the Rust streaming engine matches Ceva's `dpdfnet.StreamEnhancer` to 1.5e-7
>   (-134 dB) on both 48 kHz models; one thread, RTF 0.12 (dpdfnet2) / 0.32 (dpdfnet8).
> - M2: the APO streams the mic to `denoiser-engine` over shared memory and plays back the
>   enhanced signal in real time inside `audiodg.exe`, on default and RAW streams (EFX slot).
>   65 ms total latency (40 ms of it is the model). If the engine is missing, late or dies, the
>   APO falls back to its own time-aligned dry signal, so audio never stops or jumps.
> - M4: tray app (Tauri 2) hosts the engine without admin rights: audiodg creates the shared
>   section, the app attaches. Flyout above the tray, main window, per-mic install, autostart.
>   With the app closed or denoising off, the mic passes through with no added latency.
>   Each microphone has its own switch, strength and meters (protocol v3).
> - M3: one-file installer with its own UI: folder choice, autostart, which mics to embed into,
>   one UAC prompt; listed in Windows «Apps» with an uninstaller that restores every mic.

## Layout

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

## Build

```powershell
cargo build --release
.\target\release\apo-ctl.exe selftest
```

## Models

Download from [Ceva-IP/DPDFNet](https://huggingface.co/Ceva-IP/DPDFNet/tree/main/onnx) into `models/`
(`dpdfnet2_48khz_hr.onnx`, `dpdfnet8_48khz_hr.onnx`). ONNX Runtime: any `onnxruntime.dll` ≥ 1.22.

```powershell
.\target\release\denoise-wav.exe noisy.wav clean.wav --model models\dpdfnet2_48khz_hr.onnx --ort C:\path\to\onnxruntime.dll
```

`tools/m1/` holds the reference comparison (`pip install dpdfnet`, then `ref.py` / `cmp.py`).

## Installer

```powershell
powershell -File tools\build-installer.ps1 -Ort C:\path\to\onnxruntime.dll
# -> dist\DPDFNet-Denoiser-Setup-<version>.exe
```

The setup runs as the user and asks for admin rights once, when you press «Установить». It
installs to the chosen folder (default `C:\Program Files\DPDFNet Denoiser`), locks that folder
to admin-only writes (the audio engine loads the APO DLL from it), registers the APO in place,
embeds it into the mics you picked, adds a Start menu shortcut and an «Apps» entry, and
optionally autostart. Running it again updates in place. `uninstall.exe` (also behind
«Apps» → Uninstall) restores every microphone, removes the files and, if asked, the settings.

## Run the app

```powershell
cargo build --release
copy C:\path\to\onnxruntime.dll target\release\
.\target\release\dpdfnet-denoiser.exe          # --tray to start hidden
```

The app looks for `onnxruntime.dll` next to itself (or `DPDF_ORT`) and for `models\` next to
itself or in the repository root. Microphones → «Встроить» installs the APO on a mic (one UAC
prompt, restarts the audio service). A second launch with `--flyout` toggles the tray flyout.

## Live test without the app (elevated PowerShell)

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

## M0 test (elevated PowerShell)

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

Apache-2.0, see [LICENSE](LICENSE) and [NOTICE](NOTICE).
