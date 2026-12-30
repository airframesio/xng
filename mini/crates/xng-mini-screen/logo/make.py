#!/usr/bin/env python3
"""Draws logo.rgb565 and name.grey4 for the screen at startup.

    make.py airwaves-logo.png Inter-SemiBold.otf Inter-Regular.otf

The logo is client/src/assets/airwaves-logo.png of airframesio/airwaves-os-control;
the name is set as it is there, in Inter. Needs Pillow.
"""
import pathlib
import sys

from PIL import Image, ImageDraw, ImageFont

SIDE = 148  # as in ../src/logo.rs
WIDTH, HEIGHT = 368, 64
here = pathlib.Path(__file__).parent

logo = Image.open(sys.argv[1]).convert("RGBA")
# Only what is solid: the file has a soft shadow, which black would swallow.
logo = logo.crop(logo.getchannel("A").point(lambda a: 255 * (a > 128)).getbbox())
black = Image.new("RGBA", logo.size, (0, 0, 0, 255))
black.alpha_composite(logo)
small = black.convert("RGB").resize((SIDE, SIDE), Image.LANCZOS)
out = bytearray()
for r, g, b in small.getdata():
    out += ((r >> 3) << 11 | (g >> 2) << 5 | b >> 3).to_bytes(2, "big")
(here / "logo.rgb565").write_bytes(out)

name = Image.new("L", (WIDTH, HEIGHT))
draw = ImageDraw.Draw(name)
x = 0
for text, font, grey in [("Airwaves ", sys.argv[2], 255), ("OS", sys.argv[3], 150)]:
    font = ImageFont.truetype(font, 60)
    draw.text((x, 53), text, fill=grey, font=font, anchor="ls")
    x += draw.textlength(text, font)
print("ink", name.getbbox())
p = [round(v / 17) for v in name.getdata()]
(here / "name.grey4").write_bytes(bytes(a << 4 | b for a, b in zip(p[::2], p[1::2])))
