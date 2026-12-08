"""Makes the agent-client icon: assets/app-icon.png (1024 px, the master the installers resize), assets/app-icon-512.png
(embedded: the macOS Dock icon) and assets/app-icon-128.png.

The icon is a square ceramic tile, drawn here and not by the model (the model rounds every tile it draws): flat faces,
sharp edges, a narrow mitered chamfer, the front and right sides of a thin slab, a glazed top and a soft shadow, in
the macOS icon grid (824 px of content on 1024). On it lies a speech bubble with three bars like a timeline (the
chat, and its Trajectory tab), cut with the shadow it casts from a Z-Image Turbo render (q8, 9 steps, run with
mflux on a Mac; the render's own tile is thrown away):

  1. 768 x 768, seed 23, PROMPT;
  2. that image Lanczos-scaled to 1280 x 1280, then image-to-image at 1280 with strength 0.5 (same prompt and seed):
     mflux-generate-z-image-turbo --model z-image-turbo-q8 --prompt "$PROMPT" --width 1280 --height 1280 \\
         --steps 9 --seed 23 --image-path up1280.png --image-strength 0.5 --vae-tiling --output render.png
  3. python3 scripts/app-icon.py render.png      # writes the three PNGs; needs opencv-python and numpy

THICK and CHAMFER (env, px at 1024) set the slab's sides and bevel: 10 and 4.
"""
import os
import sys

import cv2
import numpy as np

PROMPT = (
    "A single 3D app icon on a plain seamless light gray background, seen straight from the front. On the plain "
    "background lies a thick square glossy ceramic tile in vivid deep cobalt blue, like a glazed floor tile: perfectly "
    "flat top face, straight vertical sides, a crisp narrow beveled edge and only slightly rounded corners, centered "
    "and filling most of the frame. On the tile sits a big glossy white speech bubble lying flat on the tile, seen "
    "straight from the front, a plain rounded rectangle with evenly rounded corners and a small tail at its lower "
    "left, with nothing attached to its sides; on the bubble's face three short horizontal rounded bars stacked like a "
    "timeline, the top one bright green and longest, the middle one amber yellow, the bottom one sky blue and "
    "shortest, all starting at the same left edge. Clean 3D render, glossy glazed ceramic and plastic materials, "
    "crisp straight edges, soft studio lighting, smooth specular highlights, vibrant saturated colors, high detail, "
    "no text, no letters."
)

THICK = int(os.environ.get("THICK", "10"))
CHAMFER = int(os.environ.get("CHAMFER", "4"))
SS = 2  # drawn at 2x, then scaled down: antialiased edges


def find_tile(src):
    """the render's blue tile: its box (x0, y0, x1, y1) and the mask of its pixels"""
    hsv = cv2.cvtColor(src, cv2.COLOR_BGR2HSV)
    blue = (hsv[..., 0] > 100) & (hsv[..., 0] < 130) & (hsv[..., 1] > 120)
    ys, xs = np.where(blue)
    return (np.percentile(xs, 1), np.percentile(ys, 1), np.percentile(xs, 99), np.percentile(ys, 99)), blue, hsv


def bubble_mask(src):
    """255 over the bubble, its wings and the shadow it casts; the tile's box and color"""
    H, W = src.shape[:2]
    box, blue, hsv = find_tile(src)
    m = int(0.03 * W)
    inner = np.zeros((H, W), np.uint8)
    inner[int(box[1]) + m:int(box[3]) - m, int(box[0]) + m:int(box[2]) - m] = 1
    light = ((hsv[..., 1] < 50) & (hsv[..., 2] > 170) & (inner > 0)).astype(np.uint8)
    light = cv2.morphologyEx(light, cv2.MORPH_OPEN, np.ones((3, 3), np.uint8))
    n, lab, stats, _ = cv2.connectedComponentsWithStats(light, 8)
    keep = [i for i in range(1, n) if stats[i, cv2.CC_STAT_AREA] > W * W * 0.0005]
    pts = np.vstack([np.column_stack(np.where(lab == i)[::-1]) for i in keep]).astype(np.int32)
    mask = np.zeros((H, W), np.uint8)
    cv2.drawContours(mask, [cv2.convexHull(pts)], -1, 255, cv2.FILLED)
    k = int(0.02 * W)
    mask = cv2.dilate(mask, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (2 * k + 1, 2 * k + 1)))
    # the shadow it casts falls down and to the right: take it along
    mask |= cv2.warpAffine(mask, np.float32([[1, 0, k * 0.4], [0, 1, k * 0.8]]), (W, H))
    tile = np.median(src[blue & (mask == 0)], axis=0)
    return mask, box, tile, k


def fill(img, pts, color):
    """a polygon in a color over img (BGRA float), antialiased; returns its coverage"""
    layer = np.zeros(img.shape[:2], np.uint8)
    cv2.fillPoly(layer, [np.int32(np.round(pts))], 255, cv2.LINE_AA)
    a = layer.astype(np.float32)[..., None] / 255
    img[..., :3] = img[..., :3] * (1 - a) + np.array(color, np.float32) * a
    img[..., 3:] = np.maximum(img[..., 3:], a * 255)
    return a


def icon(render):
    """the 1024 px RGBA icon (straight alpha) from the final render"""
    src = cv2.imread(render)
    mask, tbox, tile, k = bubble_mask(src)
    alpha = cv2.GaussianBlur(mask, (0, 0), k * 0.35).astype(np.float32) / 255
    bx, by, bw, bh = cv2.boundingRect((alpha > 0.01).astype(np.uint8))
    bub, bub_a = src[by:by + bh, bx:bx + bw].astype(np.float32), alpha[by:by + bh, bx:bx + bw]

    S, N = SS, 1024 * SS
    T = tile.astype(np.float32)
    img = np.zeros((N, N, 4), np.float32)
    d = THICK * S
    dx, dy = d * 0.32, d  # seen from above and a little left: the front and right sides show
    s = 824 * S - d
    x0, y0 = 100 * S + (824 * S - (s + dx)) / 2, 100 * S + (824 * S - (s + dy)) / 2
    x1, y1 = x0 + s, y0 + s
    c = CHAMFER * S
    outline = [[x0, y0], [x1, y0], [x1 + dx, y0 + dy], [x1 + dx, y1 + dy], [x0 + dx, y1 + dy], [x0, y1]]
    sil = np.zeros((N, N), np.uint8)
    cv2.fillPoly(sil, [np.int32(outline)], 255)
    shadow = cv2.GaussianBlur(cv2.warpAffine(sil, np.float32([[1, 0, 6 * S], [0, 1, 16 * S]]), (N, N)), (0, 0), 20 * S)
    img[..., 3] = shadow.astype(np.float32) * 0.34
    # the sides, flat and darker; the chamfer as four mitered bands; then the flat glazed face
    fill(img, [[x0, y1], [x1, y1], [x1 + dx, y1 + dy], [x0 + dx, y1 + dy]], T * 0.50)
    fill(img, [[x1, y0], [x1 + dx, y0 + dy], [x1 + dx, y1 + dy], [x1, y1]], T * 0.64)
    fill(img, [[x0, y0], [x1, y0], [x1 - c, y0 + c], [x0 + c, y0 + c]], np.clip(T * 1.45 + 18, 0, 255))
    fill(img, [[x0, y0], [x0 + c, y0 + c], [x0 + c, y1 - c], [x0, y1]], np.clip(T * 1.22 + 8, 0, 255))
    fill(img, [[x1, y0], [x1, y1], [x1 - c, y1 - c], [x1 - c, y0 + c]], T * 0.82)
    fill(img, [[x0, y1], [x0 + c, y1 - c], [x1 - c, y1 - c], [x1, y1]], T * 0.72)
    fx0, fy0, fx1, fy1 = x0 + c, y0 + c, x1 - c, y1 - c
    face = fill(img, [[fx0, fy0], [fx1, fy0], [fx1, fy1], [fx0, fy1]], T)
    # the glaze: lighter toward the top left, a broad soft reflection
    yy, xx = np.mgrid[0:N, 0:N].astype(np.float32)
    shade = (1.10 - 0.18 * ((xx - fx0) + (yy - fy0)) / (2 * (fx1 - fx0)))[..., None]
    gloss = np.exp(-(((xx - fx0) * 0.55 + (yy - fy0) - 0.10 * s) / (0.16 * s)) ** 2)[..., None] * 0.10
    img[..., :3] = img[..., :3] * (1 - face) + np.clip(T * shade + 255 * gloss, 0, 255) * face
    cv2.line(img, (int(x0), int(y0)), (int(x1), int(y0)), (255, 255, 255, 255), max(1, S), cv2.LINE_AA)
    # the bubble, as large and where it sat on the render's tile
    scale = (fx1 - fx0) / ((tbox[2] - tbox[0]) * 0.94)
    w, h = int(bw * scale), int(bh * scale)
    b = cv2.resize(bub, (w, h), interpolation=cv2.INTER_LANCZOS4)
    a = cv2.resize(bub_a, (w, h), interpolation=cv2.INTER_LINEAR)[..., None]
    cx = fx0 + ((bx + bw / 2) - tbox[0]) / (tbox[2] - tbox[0]) * (fx1 - fx0)
    cy = fy0 + ((by + bh / 2) - tbox[1]) / (tbox[3] - tbox[1]) * (fy1 - fy0)
    px0, py0 = int(cx - w / 2), int(cy - h / 2)
    region = img[py0:py0 + h, px0:px0 + w]
    region[..., :3] = region[..., :3] * (1 - a) + np.clip(b, 0, 255) * a
    img = cv2.resize(img, (1024, 1024), interpolation=cv2.INTER_AREA)
    return np.clip(img, 0, 255).round().astype(np.uint8)


def small(big, n):
    """assets/app-icon-N.png from the master"""
    # premultiplied for the downscale, so the transparent edge doesn't pull in black
    f = big.astype(np.float32)
    f[..., :3] *= f[..., 3:] / 255
    f = cv2.resize(f, (n, n), interpolation=cv2.INTER_AREA)
    f[..., :3] /= np.maximum(f[..., 3:], 1e-3) / 255
    cv2.imwrite(f"assets/app-icon-{n}.png", np.clip(f, 0, 255).round().astype(np.uint8), [cv2.IMWRITE_PNG_COMPRESSION, 9])


def main(render):
    big = icon(render)
    cv2.imwrite("assets/app-icon.png", big, [cv2.IMWRITE_PNG_COMPRESSION, 9])
    small(big, 512)
    small(big, 128)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
