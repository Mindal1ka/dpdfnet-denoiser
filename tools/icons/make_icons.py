"""Draws the app and tray icons with plain Python (no Pillow): supersampled shapes -> PNG/ICO.

usage: python make_icons.py OUT_DIR
"""
import math, os, struct, sys, zlib

def png(w, h, rgba):
    raw = b"".join(b"\0" + bytes(rgba[y * w * 4:(y + 1) * w * 4]) for y in range(h))
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")

def rrect(px, py, x0, y0, x1, y1, r):
    cx = min(max(px, x0 + r), x1 - r); cy = min(max(py, y0 + r), y1 - r)
    return (px - cx) ** 2 + (py - cy) ** 2 <= r * r and x0 <= px <= x1 and y0 <= py <= y1

# bars: noisy (jagged) on the left, calm on the right — "noise in, voice out"
BARS = [0.30, 0.62, 0.42, 0.86, 0.58, 0.30]

def draw(size, style):
    ss = 4 if size >= 32 else 6
    N = size * ss
    out = bytearray(size * size * 4)
    pad = 0.06 if style != "tray" else 0.0
    rad = 0.24
    acc = {}
    for y in range(N):
        fy = (y + 0.5) / N
        for x in range(N):
            fx = (x + 0.5) / N
            inside_bg = style != "tray" and rrect(fx, fy, pad, pad, 1 - pad, 1 - pad, rad)
            # bars
            n = len(BARS)
            x0, x1 = (0.22, 0.78) if style != "tray" else (0.06, 0.94)
            bw = (x1 - x0) / (n * 1.6 - 0.6)
            bar = False
            for i, hgt in enumerate(BARS):
                bx = x0 + i * bw * 1.6
                hh = hgt * (0.56 if style != "tray" else 0.88) / 2
                if rrect(fx, fy, bx, 0.5 - hh, bx + bw, 0.5 + hh, bw / 2):
                    bar = True
                    break
            if style == "tray":
                col = (255, 255, 255, 255) if bar else None
            elif style == "tray-off":
                col = None
            else:
                if bar and inside_bg:
                    col = (255, 255, 255, 255)
                elif inside_bg:
                    t = (fx + fy) / 2  # diagonal gradient
                    c0, c1 = (79, 70, 229), (14, 165, 233)
                    col = tuple(int(c0[k] + (c1[k] - c0[k]) * t) for k in range(3)) + (255,)
                else:
                    col = None
            key = (x // ss, y // ss)
            a = acc.setdefault(key, [0, 0, 0, 0])
            if col:
                a[0] += col[0] * col[3]; a[1] += col[1] * col[3]; a[2] += col[2] * col[3]; a[3] += col[3]
    for (x, y), (r, g, b, a) in acc.items():
        i = (y * size + x) * 4
        if a:
            out[i:i + 4] = bytes((r // a, g // a, b // a, a // (ss * ss)))
    return png(size, size, out)

def ico(pngs):
    hdr = struct.pack("<HHH", 0, 1, len(pngs))
    off = 6 + 16 * len(pngs)
    ents = b""; data = b""
    for s, p in pngs:
        ents += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(p), off + len(data))
        data += p
    return hdr + ents + data

out = sys.argv[1]
sizes = [16, 20, 24, 32, 40, 48, 64, 256]
app = [(s, draw(s, "app")) for s in sizes]
open(os.path.join(out, "icon.ico"), "wb").write(ico(app))
open(os.path.join(out, "icon.png"), "wb").write(dict(app)[256])
open(os.path.join(out, "32x32.png"), "wb").write(dict(app)[32])
open(os.path.join(out, "128x128.png"), "wb").write(draw(128, "app"))
# tray: white glyph (Windows taskbar is dark by default); the "off" variant is drawn at runtime by dimming
open(os.path.join(out, "tray.png"), "wb").write(draw(32, "tray"))
print("ok")
