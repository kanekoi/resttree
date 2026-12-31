# Draws res/app.ico: a small treemap. Needs only Python's standard library: python res/make_icon.py
import struct, zlib, os
BLOCKS = [(0.06, 0.06, 0.56, 0.62, (91, 155, 245)), (0.60, 0.06, 0.94, 0.38, (242, 139, 56)), (0.60, 0.42, 0.94, 0.62, (86, 178, 104)),
          (0.06, 0.66, 0.34, 0.94, (226, 87, 92)), (0.38, 0.66, 0.70, 0.94, (150, 117, 214)), (0.74, 0.66, 0.94, 0.94, (217, 171, 43))]
def color(x, y, size):  # one sample, x and y in 0..1
    r = 0.045
    for a, b, c, d, rgb in BLOCKS:
        if a <= x < c and b <= y < d:
            dx, dy = max(a + r - x, x - (c - r), 0), max(b + r - y, y - (d - r), 0)
            if dx * dx + dy * dy > r * r: continue
            light = 1.16 - 0.34 * ((x - a) / (c - a) + (y - b) / (d - b)) / 2
            return tuple(min(255, int(v * light)) for v in rgb) + (255,)
    return (0, 0, 0, 0)
def png(n):
    s, rows = 4, b""
    for y in range(n):
        rows += b"\0"
        for x in range(n):
            p = [color((x + (i + .5) / s) / n, (y + (j + .5) / s) / n, n) for i in range(s) for j in range(s)]
            a = sum(q[3] for q in p)
            rows += bytes([sum(q[k] * q[3] for q in p) // a if a else 0 for k in range(3)] + [a // len(p)])
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b"")
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
images = [png(n) for n in sizes]
out, at = struct.pack("<HHH", 0, 1, len(sizes)), 6 + 16 * len(sizes)
for n, im in zip(sizes, images):
    out += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(im), at); at += len(im)
here = os.path.dirname(os.path.abspath(__file__))
open(os.path.join(here, "app.ico"), "wb").write(out + b"".join(images))
