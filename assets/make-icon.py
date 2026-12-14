#!/usr/bin/env python3
"""Draw kvmdeck's icon and write the three files the program and the README use.

    python3 assets/make-icon.py

Needs python3-cairo and python3-pil. It writes, beside itself:

    icon.svg        the drawing, for people and for anything that wants a sharp copy
    icon-256.png    what a desktop shows (the program writes this one where the desktop looks for it)
    icon-256.rgba   the same picture as plain bytes, four a dot (red, green, blue, see-through), which the
                    program hands to the window itself: no picture-reading code is needed to use it

The picture: two screens on a dark tile, one in front of the other: the one on your desk, and the far one
behind it. It is this project's own drawing and uses nobody else's mark. Change the numbers below and run it
again; `cargo test` checks the files still fit.
"""

import os

import cairo
from PIL import Image

SIZE = 256
HERE = os.path.dirname(os.path.abspath(__file__))

TILE_TOP, TILE_BOTTOM = (0.29, 0.24, 0.66), (0.10, 0.12, 0.32)      # violet into deep navy
GLASS_TOP, GLASS_BOTTOM = (0.20, 0.86, 0.78), (0.05, 0.52, 0.72)    # teal into blue
FRAME = (0.97, 0.98, 1.00)
FAR_FRAME = (0.60, 0.63, 0.93)                                      # the far screen: lavender, quieter
FAR_TOP, FAR_BOTTOM = (0.27, 0.33, 0.70), (0.17, 0.21, 0.50)        # and its glass, a dim blue
GAP = (0.15, 0.16, 0.42)                                            # the dark line between the two screens


def rounded(c, x, y, w, h, r):
    c.new_sub_path()
    c.arc(x + w - r, y + r, r, -1.5708, 0)
    c.arc(x + w - r, y + h - r, r, 0, 1.5708)
    c.arc(x + r, y + h - r, r, 1.5708, 3.1416)
    c.arc(x + r, y + r, r, 3.1416, 4.7124)
    c.close_path()


def fade(top, bottom, y0, y1):
    g = cairo.LinearGradient(0, y0, 0, y1)
    g.add_color_stop_rgb(0, *top)
    g.add_color_stop_rgb(1, *bottom)
    return g


def draw(c):
    # The tile.
    rounded(c, 12, 12, 232, 232, 54)
    c.set_source(fade(TILE_TOP, TILE_BOTTOM, 12, 244))
    c.fill()

    # The far screen, behind and up to the right: its frame, then its glass.
    rounded(c, 92, 46, 128, 88, 15)
    c.set_source_rgb(*FAR_FRAME)
    c.fill()
    rounded(c, 103, 57, 106, 66, 6)
    c.set_source(fade(FAR_TOP, FAR_BOTTOM, 57, 123))
    c.fill()

    # The near screen, in front: a dark line round it first, so the two read as two at any size.
    rounded(c, 36, 86, 152, 104, 17)
    c.set_line_width(14)
    c.set_source_rgb(*GAP)
    c.stroke_preserve()
    c.set_source_rgb(*FRAME)
    c.fill()
    rounded(c, 49, 99, 126, 78, 6)
    c.set_source(fade(GLASS_TOP, GLASS_BOTTOM, 99, 177))
    c.fill()

    # Its neck and foot.
    c.rectangle(100, 188, 24, 16)
    c.set_source_rgb(*FRAME)
    c.fill()
    rounded(c, 72, 202, 80, 14, 7)
    c.fill()


def main():
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, SIZE, SIZE)
    draw(cairo.Context(surface))
    surface.flush()
    # Cairo keeps blue first and colour already multiplied by see-through-ness; a window wants neither.
    picture = Image.frombuffer("RGBA", (SIZE, SIZE), bytes(surface.get_data()), "raw", "BGRa", surface.get_stride(), 1)
    picture.save(os.path.join(HERE, "icon-256.png"), optimize=True)
    with open(os.path.join(HERE, "icon-256.rgba"), "wb") as out:
        out.write(picture.tobytes())

    drawing = cairo.SVGSurface(os.path.join(HERE, "icon.svg"), SIZE, SIZE)
    draw(cairo.Context(drawing))
    drawing.finish()


if __name__ == "__main__":
    main()
