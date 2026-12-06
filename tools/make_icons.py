#!/usr/bin/env python3
"""KenuCord uygulama ikonlarini uretir (harici bagimlilik yok).

Kullanim:  python tools/make_icons.py
Cikti:     renderer/public/icon.png  (512x512)
           renderer/public/icon.ico  (16, 32, 64, 128, 256)
           renderer/public/icon.icns (128, 256, 512, 1024)
"""
import math
import os
import struct
import zlib

BASE = 1024
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PUBLIC = os.path.join(ROOT, 'renderer', 'public')

BG_TOP = (0x0A, 0x84, 0xFF)
BG_BOTTOM = (0x00, 0x46, 0x8F)
BUBBLE = (0xFF, 0xFF, 0xFF)
DOT = (0x00, 0x78, 0xD7)


def _clamp01(v):
    return 0.0 if v < 0.0 else (1.0 if v > 1.0 else v)


def _sd_round_rect(px, py, cx, cy, hw, hh, r):
    """Isaretli mesafe: yuvarlatilmis dikdortgen (negatif = icinde)."""
    qx = abs(px - cx) - (hw - r)
    qy = abs(py - cy) - (hh - r)
    ax = qx if qx > 0.0 else 0.0
    ay = qy if qy > 0.0 else 0.0
    return math.hypot(ax, ay) + min(max(qx, qy), 0.0) - r


def _sd_rot_square(px, py, cx, cy, half, r, deg):
    a = math.radians(deg)
    ca, sa = math.cos(a), math.sin(a)
    dx, dy = px - cx, py - cy
    return _sd_round_rect(dx * ca + dy * sa, -dx * sa + dy * ca, 0.0, 0.0, half, half, r)


def _cov(d):
    # 1px genisliginde kenar yumusatma
    return _clamp01(0.5 - d)


def _blend(rgb, alpha, color, a):
    if a <= 0.0:
        return rgb, alpha
    out_a = a + alpha * (1.0 - a)
    if out_a <= 0.0:
        return (0.0, 0.0, 0.0), 0.0
    keep = alpha * (1.0 - a) / out_a
    return tuple(color[i] * a / out_a + rgb[i] * keep for i in range(3)), out_a


def render_base():
    """1024x1024 RGBA tamponu: mavi yuvarlak kare + beyaz konusma balonu + 3 nokta."""
    size = BASE
    buf = bytearray(size * size * 4)
    for y in range(size):
        t = y / (size - 1)
        bg = tuple(BG_TOP[i] + (BG_BOTTOM[i] - BG_TOP[i]) * t for i in range(3))
        py = y + 0.5
        for x in range(size):
            px = x + 0.5
            rgb, alpha = (0.0, 0.0, 0.0), 0.0
            rgb, alpha = _blend(
                rgb, alpha, bg, _cov(_sd_round_rect(px, py, 512.0, 512.0, 480.0, 480.0, 200.0))
            )
            if alpha > 0.0:
                bubble = min(
                    _sd_round_rect(px, py, 512.0, 470.0, 300.0, 210.0, 100.0),
                    _sd_rot_square(px, py, 370.0, 690.0, 62.0, 8.0, 45.0),
                )
                b = _cov(bubble)
                if b > 0.0:
                    rgb, alpha = _blend(rgb, alpha, BUBBLE, b)
                    for cx in (404.0, 512.0, 620.0):
                        d = math.hypot(px - cx, py - 470.0) - 40.0
                        rgb, alpha = _blend(rgb, alpha, DOT, _cov(d))
            o = (y * size + x) * 4
            buf[o] = int(rgb[0] + 0.5)
            buf[o + 1] = int(rgb[1] + 0.5)
            buf[o + 2] = int(rgb[2] + 0.5)
            buf[o + 3] = int(alpha * 255.0 + 0.5)
    return buf


def halve(buf, sw):
    """2x2 kutu filtresiyle yariya indirir (tam sayi olcekleme, kutu ortalama)."""
    dw = sw // 2
    out = bytearray(dw * dw * 4)
    for y in range(dw):
        r0 = (2 * y) * sw * 4
        r1 = (2 * y + 1) * sw * 4
        for x in range(dw):
            s = 2 * x * 4
            d = (y * dw + x) * 4
            for c in range(4):
                total = (
                    buf[r0 + s + c]
                    + buf[r0 + s + 4 + c]
                    + buf[r1 + s + c]
                    + buf[r1 + s + 4 + c]
                )
                out[d + c] = (total + 2) >> 2
    return out


def png_bytes(w, buf):
    raw = b''.join(b'\x00' + bytes(buf[y * w * 4:(y + 1) * w * 4]) for y in range(w))

    def chunk(kind, data):
        return (
            struct.pack('>I', len(data))
            + kind
            + data
            + struct.pack('>I', zlib.crc32(kind + data) & 0xFFFFFFFF)
        )

    png = b'\x89PNG\r\n\x1a\n'
    png += chunk(b'IHDR', struct.pack('>IIBBBBB', w, w, 8, 6, 0, 0, 0))
    png += chunk(b'IDAT', zlib.compress(raw, 9))
    png += chunk(b'IEND', b'')
    return png


def build_ico(entries):
    """entries: [(boyut, png_bytes)] -> ICO ikili verisi (PNG sikistirmali)."""
    header = struct.pack('<HHH', 0, 1, len(entries))
    table = b''
    payload = b''
    offset = 6 + 16 * len(entries)
    for size, png in entries:
        dim = 0 if size >= 256 else size
        table += struct.pack(
            '<BBBBHHII', dim, dim, 0, 0, 1, 32, len(png), offset + len(payload)
        )
        payload += png
    return header + table + payload


def build_icns(entries):
    """entries: [(tip, png_bytes)] -> ICNS ikili verisi."""
    body = b''
    for kind, png in entries:
        body += kind + struct.pack('>I', len(png) + 8) + png
    return b'icns' + struct.pack('>I', len(body) + 8) + body


def main():
    os.makedirs(PUBLIC, exist_ok=True)
    print('1024x1024 taban render ediliyor...')
    buf = render_base()

    sizes = {}
    size = BASE
    while size >= 16:
        sizes[size] = buf
        if size == 16:
            break
        buf = halve(buf, size)
        size //= 2

    pngs = {s: png_bytes(s, sizes[s]) for s in (1024, 512, 256, 128, 64, 32, 16)}

    outputs = {}
    outputs['icon.png'] = pngs[512]
    outputs['icon.ico'] = build_ico([(s, pngs[s]) for s in (16, 32, 64, 128, 256)])
    outputs['icon.icns'] = build_icns(
        [
            (b'ic07', pngs[128]),
            (b'ic08', pngs[256]),
            (b'ic09', pngs[512]),
            (b'ic10', pngs[1024]),
        ]
    )

    for name, data in outputs.items():
        path = os.path.join(PUBLIC, name)
        with open(path, 'wb') as f:
            f.write(data)
        print('  %-10s %8d bayt' % (name, len(data)))


if __name__ == '__main__':
    main()
