import sys, numpy as np, soundfile as sf
c, sr = sf.read(sys.argv[1], dtype="float64"); noisy, _ = sf.read(sys.argv[2], dtype="float64")
def db(v): return 20 * np.log10(max(v, 1e-30))
def rms(v): return np.sqrt(np.mean(v ** 2))
for p in sys.argv[3:]:
    y, _ = sf.read(p, dtype="float64")
    best = max(range(0, 4000, 10), key=lambda L: np.dot(c[:len(c) - L], y[L:]) / (np.linalg.norm(c[:len(c)-L]) * np.linalg.norm(y[L:]) + 1e-12))
    L = best; cc = c[:len(c) - L]; yy = y[L:]
    g = np.dot(cc, yy) / np.dot(yy, yy)   # best gain
    snr = db(rms(cc) / rms(cc - g * yy))
    head = slice(int(0.05 * sr), int(0.45 * sr))   # leading noise-only part
    print(f"{p.rsplit(chr(92),1)[1]}: lag {L} samples ({L/sr*1e3:.0f} ms), SNR {snr:.1f} dB (gain {g:.2f}); noise-only rms {db(rms(noisy[head])):.1f} -> {db(rms(y[head])):.1f} dBFS")
