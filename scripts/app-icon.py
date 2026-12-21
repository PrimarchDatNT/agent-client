"""Draws the agent-client icon: assets/app-icon.png (1024 px, the master the installers resize), assets/app-icon-512.png
(embedded: the macOS Dock icon) and assets/app-icon-128.png; and the macOS menu bar icon, assets/menubar-icon.png and
menubar-icon@2x.png (18 pt: the badge's speech bubble and spark alone, black on clear, a template image macOS colours).

Drawn here as SVG and rendered with rsvg-convert, in one style with the icons of tre-term and Claude Sessions: a blue
tile with rounded corners and a soft light from the top; on it a light card at the top right showing the app (the
conversation as a timeline of steps, the Trajectory tab, in green, yellow and blue bars) and a glossy badge at the
bottom left with a white speech bubble holding a spark (the agent), each with a soft shadow. The tile is 824 px on
the 1024 canvas with a shadow under it (the macOS icon grid).

    python3 scripts/app-icon.py      # needs rsvg-convert (librsvg)
"""
import math
import os
import subprocess
import tempfile

# tile, badge and card ink: blue; the timeline's bars: green, yellow, blue
TOP, BOTTOM, DEEP, INK = "#5AB0FF", "#1F6BF2", "#0B3C9E", "#2F7BF5"
BARS = ["#1BAF5A", "#EFA200", "#2F7BF5"]

W = 1024
TILE_RX = 236
CX0, CY0, CW, CH, CRX = 388, 150, 500, 580, 58  # card
BX, BY, BS, BRX = 112, 468, 440, 104  # badge
GX, GY = BX + BS / 2, BY + BS / 2  # glyph center
GRID, GRID_AT = 824, 100  # the tile's size and margin on the 1024 canvas


def line(x1, y1, x2, y2, color, op=1.0, w=24):
    return (f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{color}" stroke-opacity="{op}" '
            f'stroke-width="{w}" stroke-linecap="round"/>')


def rrect(x, y, w, h, rx, fill, op=1.0):
    return f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{rx}" fill="{fill}" fill-opacity="{op}"/>'


def circle(x, y, r, fill, op=1.0):
    return f'<circle cx="{x}" cy="{y}" r="{r}" fill="{fill}" fill-opacity="{op}"/>'


def card(ink):
    """The app: the agent and the session's title, then its steps as bars on a timeline."""
    s = [circle(456, 214, 26, ink, 0.85), line(502, 214, 720, 214, ink, 0.72, 22)]
    s += [line(456, 270, 456, 640, ink, 0.3, 8)]
    for (y, x2), c in zip(((302, 826), (382, 732), (462, 792)), BARS):
        s.append(circle(456, y, 14, c))
        s.append(rrect(490, y - 22, x2 - 490, 44, 22, c))
    for (y, x2), c in zip(((552, 826), (632, 742)), (BARS[2], BARS[1])):
        s.append(rrect(612, y - 22, x2 - 612, 44, 22, c))
    return "".join(s)


def glyph():
    """A speech bubble with a four-pointed spark cut in the badge's color."""
    x, y = GX - 128, GY - 112
    bubble = (rrect(x, y, 256, 188, 74, "#fff")
              + f'<path d="M {x + 40},{y + 150} L {x + 14},{y + 226} L {x + 112},{y + 176} Z" fill="#fff" stroke="#fff" '
              f'stroke-width="14" stroke-linejoin="round"/>')
    cx, cy, r = GX, y + 94, 62
    spark = (f'<path d="M {cx},{cy - r} Q {cx + 9},{cy - 9} {cx + r},{cy} Q {cx + 9},{cy + 9} {cx},{cy + r} '
             f'Q {cx - 9},{cy + 9} {cx - r},{cy} Q {cx - 9},{cy - 9} {cx},{cy - r} Z" fill="{BOTTOM}"/>')
    return bubble + spark


def tile():
    big = f"translate({GX},{GY}) scale(1.16) translate({-GX},{-GY})"
    return f"""
<defs>
  <clipPath id="clip"><rect width="{W}" height="{W}" rx="{TILE_RX}"/></clipPath>
  <linearGradient id="tg" x1="0.2" y1="0" x2="0.5" y2="1"><stop offset="0" stop-color="{TOP}"/><stop offset="1" stop-color="{BOTTOM}"/></linearGradient>
  <radialGradient id="th" cx="0.22" cy="0.06" r="0.85"><stop offset="0" stop-color="#fff" stop-opacity="0.30"/><stop offset="0.6" stop-color="#fff" stop-opacity="0"/></radialGradient>
  <linearGradient id="tb" x1="0" y1="0" x2="0" y2="1"><stop offset="0.80" stop-color="{DEEP}" stop-opacity="0"/><stop offset="1" stop-color="{DEEP}" stop-opacity="0.30"/></linearGradient>
  <linearGradient id="rim" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity="0.55"/><stop offset="0.22" stop-color="#fff" stop-opacity="0"/><stop offset="0.85" stop-color="#fff" stop-opacity="0"/><stop offset="1" stop-color="{DEEP}" stop-opacity="0.35"/></linearGradient>
  <linearGradient id="cg" x1="0" y1="0" x2="0.8" y2="1"><stop offset="0" stop-color="#fff" stop-opacity="0.96"/><stop offset="1" stop-color="#fff" stop-opacity="0.80"/></linearGradient>
  <radialGradient id="bh" cx="0.25" cy="0.05" r="0.9"><stop offset="0" stop-color="#fff" stop-opacity="0.28"/><stop offset="0.6" stop-color="#fff" stop-opacity="0"/></radialGradient>
  <filter id="blur24" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="24"/></filter>
  <filter id="blur14" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="14"/></filter>
  <filter id="blur6" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="6"/></filter>
</defs>
<g clip-path="url(#clip)">
  <rect width="{W}" height="{W}" fill="url(#tg)"/>
  <rect width="{W}" height="{W}" fill="url(#th)"/>
  <rect width="{W}" height="{W}" fill="url(#tb)"/>
  <rect x="{CX0}" y="{CY0 + 18}" width="{CW}" height="{CH}" rx="{CRX}" fill="{DEEP}" fill-opacity="0.22" filter="url(#blur14)"/>
  <rect x="{CX0}" y="{CY0}" width="{CW}" height="{CH}" rx="{CRX}" fill="url(#cg)"/>
  <rect x="{CX0 + 2}" y="{CY0 + 2}" width="{CW - 4}" height="{CH - 4}" rx="{CRX - 2}" fill="none" stroke="#fff" stroke-opacity="0.7" stroke-width="3"/>
  {card(INK)}
  <rect x="{BX}" y="{BY + 26}" width="{BS}" height="{BS}" rx="{BRX}" fill="{DEEP}" fill-opacity="0.50" filter="url(#blur24)"/>
  <rect x="{BX}" y="{BY}" width="{BS}" height="{BS}" rx="{BRX}" fill="url(#tg)"/>
  <rect x="{BX}" y="{BY}" width="{BS}" height="{BS}" rx="{BRX}" fill="url(#bh)"/>
  <rect x="{BX + 3}" y="{BY + 3}" width="{BS - 6}" height="{BS - 6}" rx="{BRX - 3}" fill="none" stroke="url(#rim)" stroke-width="6"/>
  <g transform="translate(0,9)" opacity="0.32" filter="url(#blur6)"><g transform="{big}">{glyph().replace('#fff', DEEP)}</g></g>
  <g transform="{big}">{glyph()}</g>
  <rect x="3" y="3" width="{W - 6}" height="{W - 6}" rx="{TILE_RX - 3}" fill="none" stroke="url(#rim)" stroke-width="6"/>
</g>"""


def menubar_svg():
    """The menu bar icon: the badge's speech bubble with its spark cut out, black on clear (a template image: macOS
    draws it in the menu bar's own colour). The bubble and its tail fill the square, a little room around."""
    side = 272
    x, y = GX - side / 2, GY + 4 - side / 2
    hole = glyph().replace(BOTTOM, "#000")
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="{side}" height="{side}" viewBox="{x} {y} {side} {side}">
<mask id="m" maskUnits="userSpaceOnUse" x="{x}" y="{y}" width="{side}" height="{side}">{hole}</mask>
<rect x="{x}" y="{y}" width="{side}" height="{side}" fill="#000" mask="url(#m)"/>
</svg>
"""


def svg():
    k = GRID / W
    r = TILE_RX * k
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{W}" viewBox="0 0 {W} {W}">
<defs>
  <filter id="sh1" x="-20%" y="-20%" width="140%" height="140%"><feGaussianBlur stdDeviation="28"/></filter>
  <filter id="sh2" x="-20%" y="-20%" width="140%" height="140%"><feGaussianBlur stdDeviation="10"/></filter>
</defs>
<rect x="{GRID_AT}" y="{GRID_AT + 20}" width="{GRID}" height="{GRID}" rx="{r}" fill="#000" fill-opacity="0.22" filter="url(#sh1)"/>
<rect x="{GRID_AT}" y="{GRID_AT + 8}" width="{GRID}" height="{GRID}" rx="{r}" fill="#000" fill-opacity="0.22" filter="url(#sh2)"/>
<g transform="translate({GRID_AT},{GRID_AT}) scale({k})">{tile()}</g>
</svg>
"""


def main():
    os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
    with tempfile.TemporaryDirectory() as t:
        src = os.path.join(t, "icon.svg")
        with open(src, "w") as f:
            f.write(svg())
        for name, n in (("app-icon.png", 1024), ("app-icon-512.png", 512), ("app-icon-128.png", 128)):
            subprocess.run(["rsvg-convert", "-w", str(n), "-h", str(n), src, "-o", os.path.join("assets", name)], check=True)
        bar = os.path.join(t, "menubar.svg")
        with open(bar, "w") as f:
            f.write(menubar_svg())
        for name, n in (("menubar-icon.png", 18), ("menubar-icon@2x.png", 36)):
            subprocess.run(["rsvg-convert", "-w", str(n), "-h", str(n), bar, "-o", os.path.join("assets", name)], check=True)
    print("assets/app-icon.png, assets/app-icon-512.png, assets/app-icon-128.png, assets/menubar-icon.png, assets/menubar-icon@2x.png")


if __name__ == "__main__":
    main()
