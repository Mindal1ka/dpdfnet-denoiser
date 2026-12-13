# dpdfnet-denoiser

Real-time microphone noise suppression for Windows, built on
[DPDFNet](https://huggingface.co/Ceva-IP/DPDFNet), written in Rust.
It plugs into your existing microphone as an Audio Processing Object (APO), the way Soundpad
and Equalizer APO do: no virtual audio cable, every app gets the clean signal.

> Status: **M1**.
> - M0: a passthrough APO is loaded by the Windows audio engine on a real microphone
>   (unsigned, Windows 11 26300); EFX also sees RAW streams.
> - M1: the Rust streaming engine matches Ceva's `dpdfnet.StreamEnhancer` to 1.5e-7
>   (-134 dB) on both 48 kHz models; one thread, RTF 0.12 (dpdfnet2) / 0.32 (dpdfnet8).
>   Not wired into the APO yet.

## Layout

| crate | what |
|---|---|
| `crates/dsp-core` | streaming STFT/ISTFT (Vorbis window, 50 % overlap) around a `SpectralModel`; no allocation per hop |
| `crates/engine` | DPDFNet via ONNX Runtime (`ort`, loaded dynamically), `denoise-wav` CLI |
| `crates/apo` | `denoiser_apo.dll`, the COM APO loaded by `audiodg.exe` (hand-written vtables, aggregation-safe, no allocation on the real-time path) |
| `crates/apo-ctl` | CLI: self-test, install on an endpoint with backup, uninstall/rollback, diagnostics |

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
