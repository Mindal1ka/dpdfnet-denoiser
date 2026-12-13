import sys, numpy as np, soundfile as sf
x, sr = sf.read(sys.argv[1], dtype="float32"); assert sr == 48000
x = np.concatenate([np.zeros(sr // 2, np.float32), x, np.zeros(sr // 2, np.float32)])
rng = np.random.default_rng(1234)
n = len(x); t = np.arange(n) / sr
white = rng.standard_normal(n).astype(np.float32)
# fan-like noise: low-passed white noise, plus 50 Hz hum with harmonics, plus clicks
fan = np.convolve(white, np.ones(24, np.float32) / 24, mode="same")
hum = 0.5 * np.sin(2 * np.pi * 50 * t) + 0.25 * np.sin(2 * np.pi * 150 * t) + 0.1 * np.sin(2 * np.pi * 250 * t)
clicks = np.zeros(n, np.float32); clicks[rng.integers(0, n, 40)] = rng.uniform(-1, 1, 40)
noise = (fan + 0.3 * hum + 0.05 * white + clicks).astype(np.float32)
def rms(v): return float(np.sqrt(np.mean(v ** 2)))
noise *= rms(x) / rms(noise) / (10 ** (5 / 20))   # 5 dB SNR
y = (x + noise) * 0.5
sf.write(sys.argv[2], y.astype(np.float32), sr, subtype="FLOAT")
sf.write(sys.argv[3], (x * 0.5).astype(np.float32), sr, subtype="FLOAT")
print(f"noisy.wav {n / sr:.2f}s, SNR 5 dB, peak {np.abs(y).max():.3f}")
