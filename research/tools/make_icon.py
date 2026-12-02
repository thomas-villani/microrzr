"""Draw microrzr's icon: a happy little keycap with a rainbow underglow.

    uv run --with pillow python research/tools/make_icon.py

Writes res/microrzr.ico (16-256 px) and res/microrzr.png (256 px preview).
Small sizes use a simplified drawing (bigger eyes, no blush) so they stay legible.
"""
import colorsys
import math
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

S = 1024  # drawing scale; downsampled for every size
OUT = Path(__file__).resolve().parents[2] / "res"


def rainbow(t: float) -> tuple[int, int, int]:
    r, g, b = colorsys.hsv_to_rgb(t % 1.0, 0.85, 1.0)
    return int(r * 255), int(g * 255), int(b * 255)


def rounded(draw, box, radius, fill):
    draw.rounded_rectangle([int(v) for v in box], radius=int(radius), fill=fill)


def draw_icon(simple: bool) -> Image.Image:
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    u = S / 256  # design units: 256 grid

    # Rainbow underglow: a horizontal gradient under the keycap, blurred.
    glow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    x0, x1 = 30 * u, 226 * u
    top, bottom = (150 if simple else 160) * u, 240 * u
    steps = 64
    for i in range(steps):
        a = x0 + (x1 - x0) * i / steps
        b = x0 + (x1 - x0) * (i + 1) / steps + 1
        gd.rectangle([a, top, b, bottom], fill=rainbow(i / steps * 0.85) + (255,))
    mask = Image.new("L", (S, S), 0)
    rounded(ImageDraw.Draw(mask), (x0, top, x1, bottom), 40 * u, 255)
    glow.putalpha(mask)
    blur = glow.filter(ImageFilter.GaussianBlur((10 if simple else 18) * u))
    img.alpha_composite(blur)
    img.alpha_composite(blur)

    d = ImageDraw.Draw(img)
    # Keycap: skirt (sides) and the dished top face.
    rounded(d, (26 * u, 24 * u, 230 * u, 228 * u), 46 * u, (24, 26, 33, 255))
    # Rainbow rim along the bottom edge of the skirt.
    rim = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    rd = ImageDraw.Draw(rim)
    for i in range(steps):
        a = 26 * u + (204 * u) * i / steps
        b = 26 * u + (204 * u) * (i + 1) / steps + 1
        rd.rectangle([a, 196 * u, b, 228 * u], fill=rainbow(i / steps * 0.85) + (255,))
    rim_mask = Image.new("L", (S, S), 0)
    md = ImageDraw.Draw(rim_mask)
    rounded(md, (26 * u, 24 * u, 230 * u, 228 * u), 46 * u, 255)
    rounded(md, (26 * u, 24 * u, 230 * u, 214 * u), 46 * u, 0)
    rim.putalpha(rim_mask)
    img.alpha_composite(rim)

    d = ImageDraw.Draw(img)
    face = (46 * u, 36 * u, 210 * u, 190 * u)
    rounded(d, face, 34 * u, (58, 63, 76, 255))
    # Soft highlight on the top face.
    rounded(d, (58 * u, 44 * u, 198 * u, 80 * u), 20 * u, (70, 76, 92, 255))

    mint = (94, 255, 176, 255)
    if simple:
        ew, eh, ey = 34, 52, 112
        for cx in (94, 162):
            d.ellipse([(cx - ew / 2) * u, (ey - eh / 2) * u, (cx + ew / 2) * u, (ey + eh / 2) * u], fill=mint)
    else:
        ew, eh, ey = 26, 38, 104
        for cx in (98, 158):
            d.ellipse([(cx - ew / 2) * u, (ey - eh / 2) * u, (cx + ew / 2) * u, (ey + eh / 2) * u], fill=mint)
            # sparkle
            d.ellipse([(cx - 1) * u, (ey - 14) * u, (cx + 9) * u, (ey - 4) * u], fill=(255, 255, 255, 255))
        # blush
        for cx in (74, 182):
            d.ellipse([(cx - 14) * u, (134 - 7) * u, (cx + 14) * u, (134 + 7) * u], fill=(255, 111, 168, 170))
        # smile
        w = 7 * u
        d.arc([112 * u, 118 * u, 144 * u, 146 * u], start=20, end=160, fill=mint, width=int(w))
    return img


def main():
    OUT.mkdir(exist_ok=True)
    full = draw_icon(simple=False)
    simple = draw_icon(simple=True)
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    images = [(simple if s <= 32 else full).resize((s, s), Image.LANCZOS) for s in sizes]
    images[-1].save(OUT / "microrzr.ico", sizes=[(s, s) for s in sizes], append_images=images[:-1])
    full.resize((256, 256), Image.LANCZOS).save(OUT / "microrzr.png")
    # Preview strip for eyeballing the small sizes.
    strip = Image.new("RGBA", (sum(s for s in sizes) + 10 * len(sizes), 256), (40, 40, 40, 255))
    x = 0
    for im in images:
        strip.alpha_composite(im, (x, 0))
        x += im.width + 10
    strip.save(OUT.parent / "target" / "icon-preview.png")
    print("wrote", OUT / "microrzr.ico")


if __name__ == "__main__":
    main()
