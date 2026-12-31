#!/usr/bin/env python3
"""Draw the letters of the strip under the picture, and write them as plain bytes the program carries.

    python3 assets/make-letters.py

Needs python3-pil and the DejaVu Sans font (free to use and pass on, pictures of its letters included). It
writes letters.bin beside itself: how many sizes there are, then for each size, smallest first, one byte each for
its size and how tall a line is; how wide each of the 95 letters is, from
the space to the tilde; and then the letters side by side, a row at a time, one byte a dot (0 is nothing, 255 all
ink). `cargo test` checks that the file fits what the program expects.
"""

import os

from PIL import Image, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
FONT = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"
SIZES = (13, 16, 20, 26)  # a desktop's scale of 100, 125, 150 and 200 percent
LETTERS = "".join(map(chr, range(32, 127)))

out = bytearray([len(SIZES)])
for size in SIZES:
    font = ImageFont.truetype(FONT, size)
    ascent, descent = font.getmetrics()
    wide = [round(font.getlength(c)) for c in LETTERS]
    sheet = Image.new("L", (sum(wide), ascent + descent), 0)
    x = 0
    for letter, width in zip(LETTERS, wide):
        cell = Image.new("L", (width, ascent + descent), 0)
        ImageDraw.Draw(cell).text((0, 0), letter, fill=255, font=font)
        sheet.paste(cell, (x, 0))
        x += width
    out += bytes([size, ascent + descent]) + bytes(wide) + sheet.tobytes()
with open(os.path.join(HERE, "letters.bin"), "wb") as f:
    f.write(out)
print(len(out), "bytes")
