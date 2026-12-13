import sys, time, numpy as np, soundfile as sf, dpdfnet
x, sr = sf.read(sys.argv[1], dtype="float32")
enh = dpdfnet.StreamEnhancer(model=sys.argv[2])
out = []; t0 = time.perf_counter()
for i in range(0, len(x), 480):
    out.append(enh.process(x[i:i + 480], sample_rate=sr))
out.append(enh.flush())
dt = time.perf_counter() - t0
y = np.concatenate(out)[: len(x)]
sf.write(sys.argv[3], y, sr, subtype="FLOAT")
print(f"python ref: {len(y)} samples, RTF {dt / (len(x) / sr):.3f}")

