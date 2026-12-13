import sys, numpy as np, soundfile as sf
a, _ = sf.read(sys.argv[1], dtype="float64"); b, _ = sf.read(sys.argv[2], dtype="float64"); c, _ = sf.read(sys.argv[3], dtype="float64"); noisy, _ = sf.read(sys.argv[4], dtype="float64")
n = min(len(a), len(b)); a, b = a[:n], b[:n]
d = a - b
def db(v): return 20 * np.log10(max(v, 1e-30))
def rms(v): return np.sqrt(np.mean(v ** 2))
def snr(ref, est): return db(rms(ref) / rms(ref - est))
print(f"  len ref/rust {len(a)}/{len(b)}  max|diff| {np.abs(d).max():.2e}  diff/ref {db(rms(d) / rms(a)):.1f} dB  corr {np.corrcoef(a, b)[0,1]:.8f}")
print(f"  SNR vs clean: noisy {snr(c[:n], noisy[:n]):.1f} dB -> ref {snr(c[:n], a):.1f} dB, rust {snr(c[:n], b):.1f} dB")
