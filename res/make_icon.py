"""resttree icon: a folder whose front panel is a glossy enamel treemap.

python make_icon.py [scale]   scale 1 = quick preview, 2 = final (default)
Needs numpy and Pillow. Writes app.ico (the exe's icon) and icon.png (for the README) next to itself.
Every shape is a signed distance field, so bevels, shadows and edges need no blur.
"""
import io
import struct
import sys
from pathlib import Path

import numpy as np
from PIL import Image

OUT = Path(__file__).resolve().parent
S = int(sys.argv[1]) if len(sys.argv) > 1 else 2
N = 1024
LIGHT = np.array([-0.48, -0.66, 0.58], np.float32)
LIGHT /= np.linalg.norm(LIGHT)
HALF = LIGHT + np.array([0, 0, 1], np.float32)
HALF /= np.linalg.norm(HALF)


# ---------- small maths ----------
def ss(a, b, x):
    t = np.clip((x - a) / (b - a), 0, 1)
    return t * t * (3 - 2 * t)


def rgb(h):
    return np.array([int(h[i:i + 2], 16) / 255 for i in (1, 3, 5)], np.float32)


def lin(h):
    c = rgb(h)
    return np.where(c <= 0.04045, c / 12.92, ((c + 0.055) / 1.055) ** 2.4).astype(np.float32)


def srgb(c):
    c = np.clip(c, 0, 1)
    return np.where(c <= 0.0031308, c * 12.92, 1.055 * c ** (1 / 2.4) - 0.055).astype(np.float32)


# ---------- signed distances (negative inside) ----------
def rbox(x, y, x0, y0, x1, y1, r):
    qx = np.abs(x - (x0 + x1) / 2) - (x1 - x0) / 2 + r
    qy = np.abs(y - (y0 + y1) / 2) - (y1 - y0) / 2 + r
    return np.hypot(np.maximum(qx, 0), np.maximum(qy, 0)) + np.minimum(np.maximum(qx, qy), 0) - r


def smin(a, b, k):
    k = np.maximum(k, 1e-3)
    h = np.maximum(k - np.abs(a - b), 0) / k
    return np.minimum(a, b) - h * h * k / 4


FRONT, ROUND, RIM, SEAM = (31, 340, 993, 897), 62, 13, 8


def front_d(x, y):
    return rbox(x, y, *FRONT, ROUND)


def back_d(x, y):
    slant = (x - 405) * 0.783 - (y - 127) * 0.623
    tab = -smin(-rbox(x, y, 52, 127, 700, 600, 50), -slant, 50)
    # the fillet is only wanted at the shoulder, not along the shared left edge
    return smin(tab, rbox(x, y, 52, 205, 972, 870, 52), 46 * ss(300, 420, x))


# ---------- canvas (premultiplied sRGB float) ----------
A = np.zeros((N * S, N * S, 4), np.float32)


def window(x0, y0, x1, y1):
    f = lambda v: int(min(max(v, 0), N) * S)
    win = slice(f(y0), f(y1)), slice(f(x0), f(x1))
    ax = [(np.arange(s.start, s.stop, dtype=np.float32) + 0.5) / S for s in win]
    return win, *np.meshgrid(ax[1], ax[0])


def cov(d):
    return np.clip(0.5 - d * S, 0, 1)


def over(c, a, win):
    d, a = A[win], a[..., None]
    d[..., :3] = c * a + d[..., :3] * (1 - a)
    d[..., 3:] = a + d[..., 3:] * (1 - a)


def tint(c, a, win):
    """Paint only on what is already there (shadows)."""
    d, a = A[win], a[..., None]
    d[..., :3] = rgb(c) * a * d[..., 3:] + d[..., :3] * (1 - a)


# ---------- materials ----------
def slopes(d, bevel, k=1.0):
    gy, gx = np.gradient(d, 1 / S)
    s = -2 * k * (1 - np.clip(-d / bevel, 0, 1)) ** 1.4
    return s * gx, s * gy


def normal(gx, gy):
    nz = 1 / np.sqrt(gx * gx + gy * gy + 1)
    return -gx * nz, -gy * nz, nz


def glass(base, n, u, v, d, edge=9.0, gloss=1.0, inner=0.55):
    """Translucent enamel: wrapped diffuse, light pooling on the far side, bright and warm bevels."""
    nx, ny, nz = n
    dif = np.clip(nx * LIGHT[0] + ny * LIGHT[1] + nz * LIGHT[2], -0.3, 1)
    pool = ss(-0.5, 1.25, 0.55 * u + 0.8 * v)
    ao = 0.45 + 0.55 * ss(0, edge, -d)
    c = base * ((0.24 + 0.92 * dif) * ao)[..., None]
    c += np.sqrt(base) * base * (inner * pool * ao)[..., None]
    spec = np.clip(nx * HALF[0] + ny * HALF[1] + nz * HALF[2], 0, 1)
    c += (gloss * (0.45 * spec ** 140 + 0.035 * spec ** 18))[..., None]
    c += (gloss * 0.30 * (1 - nz) ** 2.2 * ss(-0.2, 0.9, -ny))[..., None] * np.array([1.0, 0.95, 0.9], np.float32)
    c += (gloss * 0.22 * (1 - nz) ** 2.0 * ss(0.1, 0.9, 0.5 * nx + 0.8 * ny))[..., None] * np.array([1.0, 0.7, 0.45], np.float32)
    return c


def glint(px, py, length):
    """The same light on every glossy part: a pill that fades to the right, then a dot."""
    pill = ss(1.2, -1.2, np.hypot(px - np.clip(px, 5, np.maximum(length - 5, 5)), py) - 5)
    dot = ss(1.2, -1.2, np.hypot(px - length - 15, py) - 5) * (length > 50)
    return np.maximum(pill * np.clip(1 - 0.55 * px / length, 0, 1), 0.5 * dot)[..., None]


def metal(tone, n):
    """Polished metal: a sky, a dark horizon and a warm floor mirrored in the bevel."""
    nx, ny, nz = n
    e = -(0.55 * nx + 0.83 * ny) * 2 * nz
    env = 0.30 + 0.95 * ss(-0.05, 0.75, e) + 0.42 * ss(-0.25, -0.95, e) - 0.10 * ss(0.25, 0.0, np.abs(e + 0.12))
    spec = np.clip(nx * HALF[0] + ny * HALF[1] + nz * HALF[2], 0, 1) ** 60
    return tone * env[..., None] + 0.6 * spec[..., None]


# ---------- treemap ----------
def squarify(w, x, y, W, H):
    w = np.array(w, float) * W * H / sum(w)
    total, out, i = W * H, [], 0
    while i < len(w):
        short = min(W, H)
        worst = lambda r: max(short ** 2 * r.max() / r.sum() ** 2, r.sum() ** 2 / (short ** 2 * r.min()))
        j = i + 1
        while j < len(w) and worst(w[i:j + 1]) <= worst(w[i:j]):
            j += 1
        t, at = w[i:j].sum() / short, 0
        for a in w[i:j]:
            out.append((x, y + at, t, a / t) if W >= H else (x + at, y, a / t, t))
            at += a / t
        if W >= H:
            x, W = x + t, W - t
        else:
            y, H = y + t, H - t
        i = j
    assert abs(sum(r[2] * r[3] for r in out) - total) < 1e-6 * total
    return out


# (weight, colour): two thirds of the area stays amber and rust, so the panel is a folder first
FILES = [(27, "#ff9f0f"), (20, "#e04a12"), (13, "#0b8a84"), (10, "#ee7415"), (8, "#2360d2"), (7, "#5a34be"),
         (5, "#ffc02e"), (4, "#c22420"), (2.4, "#2f9248"), (2, "#e8631a"), (1.6, "#1f9fb0")]


# ---------- the picture ----------
def draw_back():
    win, x, y = window(20, 100, 1004, 420)
    d = back_d(x, y)
    t = ss(0, 1, 0.45 * (x - 52) / 920 + 0.55 * (y - 127) / 190)[..., None]
    base = lin("#ffb81c") * (1 - t) + lin("#f06a10") * t
    gx, gy = slopes(d, 15)
    u, v = (x - 512) / 460, (y - 230) / 110
    c = glass(base, normal(gx - 0.10 * u, gy - 0.12 * v), u, v, d, 12, gloss=0.8, inner=0.35) * 1.22
    c += 0.55 * glint(x - 92, y - 157, 210)
    over(srgb(c), cov(d), win)


def draw_peeking():
    """Small blocks standing in the opening like papers."""
    for x0, x1, top, turn, col in [(540, 676, 224, -3, "#2f7cf0"), (702, 786, 256, 2, "#dc2f28"), (810, 930, 228, 3, "#25a860")]:
        win, x, y = window(x0 - 40, top - 40, x1 + 40, 420)
        a, cx, cy = np.radians(turn), (x0 + x1) / 2, 350
        p, q = (x - cx) * np.cos(a) + (y - cy) * np.sin(a) + cx, (y - cy) * np.cos(a) - (x - cx) * np.sin(a) + cy
        box = lambda p, q: rbox(p, q, x0, top, x1, 2 * cy - top, 16)
        tint("#4a1404", 0.55 * ss(18, -8, box(p - 7, q - 5)), win)
        d = box(p, q)
        gx, gy = slopes(d, 14)
        u, v = (p - cx) / (x1 - x0) * 2, (q - top) / 60 - 1
        c = glass(lin(col), normal(gx - 0.10 * u, gy - 0.10 * v), u, v, d, 9, inner=0.7) * 1.15
        over(srgb(c + 0.6 * glint(p - x0 - 22, q - top - 24, 0.45 * (x1 - x0))), cov(d), win)


def shade_opening():
    win, x, y = window(0, 200, N, 420)
    tint("#6a1a03", 0.80 * ss(58, 0, front_d(x, y)) ** 1.6, win)


def draw_front():
    win, x, y = window(0, 200, N, 940)
    d = front_d(x, y)
    plate = metal(lin("#ffa336"), normal(*slopes(d, RIM, 1.1)))
    floor = ss(-RIM + 3, -RIM - 1, d)[..., None]
    over(srgb(plate * (1 - floor) + lin("#5a1c08") * floor), cov(d), win)

    X0, Y0, X1, Y1 = FRONT[0] + RIM, FRONT[1] + RIM, FRONT[2] - RIM, FRONT[3] - RIM
    best, lab, info, h = np.full(d.shape, 1e3, np.float32), np.zeros(d.shape, np.int32), [], SEAM / 2
    for i, (a, b, w, t) in enumerate(squarify([f[0] for f in FILES], X0, Y0, X1 - X0, Y1 - Y0)):
        r = a + h * (a > X0 + 1), b + h * (b > Y0 + 1), a + w - h * (a + w < X1 - 1), b + t - h * (b + t < Y1 - 1)
        t = np.maximum(rbox(x, y, *r, 15), d + RIM)  # corner blocks follow the folder's round corner
        lab[t < best] = i
        best = np.minimum(best, t)
        info.append(((r[0] + r[2]) / 2, (r[1] + r[3]) / 2, (r[2] - r[0]) / 2, (r[3] - r[1]) / 2))
    info = np.array(info, np.float32)[lab]
    u, v = (x - info[..., 0]) / info[..., 2], (y - info[..., 1]) / info[..., 3]
    gu, gv = (x - 512) / 481, (y - 618) / 278
    gx, gy = slopes(best, 15)
    n = normal(gx - 0.10 * u - 0.06 * gu, gy - 0.12 * v - 0.08 * gv)
    c = glass(np.stack([lin(f[1]) for f in FILES])[lab], n, u, v, best, 10, inner=0.7)
    c *= (1.30 - 0.40 * ss(0.0, 1.6, 0.55 * gu + 0.75 * gv + 0.45))[..., None]
    k = x + 0.62 * (y - 340)  # one reflection runs across all blocks, so they stay one panel
    sheen = sum(ss(p - 4, p + 4, k) * ss(q + 4, q - 4, k) for p, q in [(545, 745), (775, 812)])[..., None]
    c = c * (1 + 0.18 * sheen) + 0.022 * sheen
    wide, tall = 2 * info[..., 2], 2 * info[..., 3]
    c += 0.6 * glint(x - info[..., 0] + wide / 2 - np.minimum(30, 0.27 * wide), y - info[..., 1] + tall / 2 - 25, np.minimum(0.42 * wide, 130))
    over(srgb(c), cov(best), win)


def oval(x, y, cx, cy, rx, ry):
    px, py = (x - cx) / rx, (y - cy) / ry
    k = np.hypot(px, py)
    return k * (k - 1) / (np.hypot(px / rx, py / ry) + 1e-6)


CRAB = 352  # x of the sleeping crab


def shell(d, x, y, cx, cy, r, win, bevel):
    over(rgb("#7a1d08"), cov(d - 4), win)
    gx, gy = slopes(d, bevel, 0.8)
    u, v = (x - cx) / r, (y - cy) / r
    over(srgb(glass(lin("#ff5a18"), normal(gx - 0.3 * u, gy - 0.3 * v), u, v, d, 8, inner=0.7) * 1.35), cov(d), win)


def draw_crab():
    """Asleep in the opening, the front panel is its blanket."""
    win, x, y = window(CRAB - 130, 230, CRAB + 130, 400)
    tint("#6a1a03", 0.5 * ss(16, -8, oval(x, y, CRAB + 6, 344, 80, 70)), win)
    for e in (-1, 1):
        shell(rbox(x, y, CRAB + e * 25 - 6, 266, CRAB + e * 25 + 6, 310, 6), x, y, CRAB + e * 25, 290, 20, win, 6)
        shell(np.hypot(x - CRAB - e * 28, y - 263) - 21, x, y, CRAB + e * 28, 263, 21, win, 13)
        arc = np.maximum(np.abs(np.hypot(x - CRAB - e * 28, y - 261) - 11) - 2.8, 262 - y)
        over(rgb("#3a0a04"), cov(arc), win)
    shell(oval(x, y, CRAB, 342, 76, 62), x, y, CRAB, 320, 66, win, 26)
    smile = np.maximum(np.abs(np.hypot(x - CRAB, y - 306) - 11) - 2.6, 309 - y)
    over(rgb("#3a0a04"), cov(smile), win)


def draw_claws():
    win, x, y = window(CRAB - 150, 290, CRAB + 150, 420)
    for e in (-1, 1):
        px, py = e * (x - CRAB) - 92, y - 348
        notch = np.maximum(np.abs(py + 0.35 * px + 4) - 0.30 * (px - 2), -px + 2)
        d = np.maximum(oval(px, py, 0, 0, 29, 21), -notch)
        tint("#3a0d02", 0.45 * ss(14, -6, oval(px, py - 7, 0, 0, 29, 21)), win)
        shell(d, x, y, CRAB + e * 92, 348, 26, win, 12)


def main_icon():
    draw_back()
    draw_peeking()
    shade_opening()
    draw_crab()
    draw_front()
    draw_claws()
    _, x, y = window(0, 0, N, N)
    halo = (0.27 * ss(24, 0, np.minimum(back_d(x, y - 8), front_d(x, y - 8))) ** 2)[..., None]  # for light backgrounds
    a = A[..., 3:]
    out = np.concatenate([A[..., :3] + rgb("#5c2206") * halo * (1 - a), a + halo * (1 - a)], 2)
    return image(out.reshape(N, S, N, S, 4).mean((1, 3)))


def image(p):
    p[..., :3] /= np.maximum(p[..., 3:], 1e-4)
    return Image.fromarray((np.clip(p, 0, 1) * 255 + 0.5).astype(np.uint8), "RGBA")


# ---------- 16 to 32 px version: even 16ths only, so 16, 24 and 32 px all land on whole pixels ----------
SMALL = [((0, 6, 6, 14), "#ec5517"), ((6, 6, 12, 10), "#0fa896"), ((12, 6, 16, 10), "#2f7ff2"),
         ((6, 10, 10, 14), "#7a48e4"), ((10, 10, 16, 14), "#ffb81f")]


def small_icon():
    k = 64
    ax = (np.arange(16 * k, dtype=np.float32) + 0.5) / k
    x, y = np.meshgrid(ax, ax)
    img = np.zeros((16 * k, 16 * k, 4), np.float32)

    def put(col, d, y0, y1):
        a = np.clip(0.5 - d * k, 0, 1)[..., None]
        c = np.clip(rgb(col) * (1.10 - 0.22 * np.clip((y - y0) / (y1 - y0), 0, 1))[..., None], 0, 1)
        c = c + (1 - c) * (0.30 * (y < y0 + 0.5) * (y0 != 5))[..., None]
        img[..., :3] = c * a + img[..., :3] * (1 - a)
        img[..., 3:] = a + img[..., 3:] * (1 - a)

    front = rbox(x, y, 0, 6, 16, 14, 1.1)
    put("#ffb21e", np.minimum(rbox(x, y, 0, 2, 6, 9, 0.9), rbox(x, y, 0, 4, 16, 12, 0.9)), 2, 7)
    put("#6a2208", np.maximum(rbox(x, y, 0, 5.35, 16, 14, 1.1), -1e3), 5, 14)
    for (x0, y0, x1, y1), col in SMALL:
        put(col, np.maximum(front, rbox(x, y, x0, y0, x1 - 0.45 * (x1 < 16), y1 - 0.45 * (y1 < 14), 0)), y0, y1)
    return image(img.reshape(256, 4, 256, 4, 4).mean((1, 3)))


def scaled(im, n):
    """One size as PNG bytes. Scaled premultiplied, so that the transparent edge does not darken."""
    f = io.BytesIO()
    im.convert("RGBa").resize((n, n), Image.LANCZOS).convert("RGBA").save(f, "PNG", optimize=True)
    return f.getvalue()


def ico(big, small):
    """16 to 32 px come from the simplified drawing, the rest from the detailed one."""
    pics = [(n, scaled(small, n)) for n in (16, 20, 24, 32)] + [(n, scaled(big, n)) for n in (40, 48, 64, 96, 128, 256)]
    out, at = struct.pack("<HHH", 0, 1, len(pics)), 6 + 16 * len(pics)
    for n, d in pics:
        out += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(d), at)
        at += len(d)
    return out + b"".join(d for _, d in pics)


if __name__ == "__main__":
    big, small = main_icon(), small_icon()
    (OUT / "app.ico").write_bytes(ico(big, small))
    (OUT / "icon.png").write_bytes(scaled(big, 512))
    al = np.asarray(big)[..., 3]
    ys, xs = np.where(al > 128)
    width = (np.ptp(xs) + 1) / N
    print("width %.3f, x %d-%d, y %d-%d" % (width, xs.min(), xs.max(), ys.min(), ys.max()))
    assert big.size == (1024, 1024) and small.size == (256, 256)
    assert max(al[0].max(), al[-1].max(), al[:, 0].max(), al[:, -1].max()) <= 1, "cut off at the canvas edge"
    assert 0.92 < width < 0.96, width
