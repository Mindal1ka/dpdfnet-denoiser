"""Checks an `apo-ctl linktest` output against the input and the offline engine output.

usage: check.py NOISY.wav OFFLINE.wav LINK.wav DELAY [MODEL_LAG]
Per 10 ms block, the output must be wet (W: == offline[p - DELAY]), delayed dry
(D: == noisy[p - DELAY - MODEL_LAG]) or passthrough (P: == noisy[p]). Anything else (?) is a
crossfade between those, or a timing bug if it persists.
"""
import sys
import numpy as np
import soundfile as sf

x, _ = sf.read(sys.argv[1], dtype="float32")
off, _ = sf.read(sys.argv[2], dtype="float32")
z, _ = sf.read(sys.argv[3], dtype="float32")
d = int(sys.argv[4]); lag = int(sys.argv[5]) if len(sys.argv) > 5 else 1920

def at(a, i):
    out = np.zeros(len(i), np.float32)
    ok = (i >= 0) & (i < len(a))
    out[ok] = a[i[ok]]
    return out

p = np.arange(len(z))
wet_ref = at(off, p - d)
dry_ref = at(x, p - d - lag)
B = 480
kinds = []
for b in range(len(z) // B):
    s = slice(b * B, (b + 1) * B)
    ew = np.max(np.abs(z[s] - wet_ref[s])); ed = np.max(np.abs(z[s] - dry_ref[s]))
    ep = np.max(np.abs(z[s] - at(x, p[s])))
    kinds.append("W" if ew < 1e-6 else "D" if ed < 1e-6 else "P" if ep < 1e-6 else "?")
k = "".join(kinds)
n = len(off) // B
print(f"blocks: {k.count('W')} wet, {k.count('D')} dry, {k.count('P')} passthrough, {k.count('?')} mixed/other of {len(k)}")
# compress runs for display
runs, prev, cnt = [], None, 0
for c in k:
    if c == prev: cnt += 1
    else:
        if prev: runs.append(f"{prev}x{cnt}")
        prev, cnt = c, 1
runs.append(f"{prev}x{cnt}")
print("runs:", " ".join(runs[:20]), "..." if len(runs) > 20 else "")
# long engine-path runs that cannot match the offline run (engine joined mid-stream, so its
# model state differs): check their timing by cross-correlation instead
import re
for m_ in re.finditer(r"\?{20,}", k):
    a0, a1 = m_.start() * B, m_.end() * B
    seg = z[a0:a1]
    best = max(range(0, 4000, 2), key=lambda L: float(np.dot(seg, at(x, np.arange(a0, a1) - L))))
    print(f"engine-path run of {m_.end() - m_.start()} blocks at {a0 / 48000:.2f}s: lag vs input {best} samples (expected {d + lag})")
wet = np.array([c == "W" for c in k]).repeat(B)
if wet.any() and k.count("W") > 30:
    m = wet[: len(z)] & (p[: len(wet)] - d < len(off))
    print(f"max |link - offline| over wet blocks: {np.max(np.abs(z[:len(m)][m] - wet_ref[:len(m)][m])):.3g}")
# in-signal alignment: cross-correlate output with input around the expected lag
def xcorr_lag(a, b, lo, hi):
    best = max(range(lo, hi), key=lambda L: float(np.dot(a[L:L + 200000], b[:200000])))
    return best
print("in-signal lag of output vs input (samples):", xcorr_lag(z, x, d + lag - 600, d + lag + 600), "expected", d + lag)
