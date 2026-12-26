#!/usr/bin/env python3
"""Bake Nano Banana Dragon Quest pixel-art master sheets into Swarmoo's embedded BGRA8 zlib atlas.

Outputs:
  - assets/sprites/jrpg_atlas.bgra.zlib
  - assets/sprites/jrpg_atlas_layout.rs
  - optional QA contact sheet PNG (--contact-sheet <path>)
"""

from __future__ import annotations

import argparse
import collections
import pathlib
import zlib
from typing import Iterable

import numpy as np
from PIL import Image

THEME_BG_W = 480
THEME_BG_H = 200
HUMAN_W = 48
HUMAN_H = 48
BOT_W = 48
BOT_H = 48
EXPRESSION_W = 32
EXPRESSION_H = 32
BUBBLE_W = 28
BUBBLE_H = 28

NUM_THEMES = 3
NUM_STATES = 10
NUM_FRAMES = 2
NUM_BUBBLES = 4

DQ_OUTLINE = (20, 20, 40, 255)


def crop_cover_resize(img: Image.Image, target_w: int, target_h: int, y_bias: float = 0.54) -> np.ndarray:
    """Aspect-ratio preserving cover crop + crisp pixel-art resize -> RGBA uint8 array."""
    rgb = img.convert("RGB")
    src_w, src_h = rgb.size
    target_aspect = target_w / target_h
    src_aspect = src_w / src_h

    if src_aspect > target_aspect:
        new_w = int(round(src_h * target_aspect))
        x0 = (src_w - new_w) // 2
        box = (x0, 0, x0 + new_w, src_h)
    else:
        new_h = int(round(src_w / target_aspect))
        y0 = int(round((src_h - new_h) * y_bias))
        y0 = max(0, min(src_h - new_h, y0))
        box = (0, y0, src_w, y0 + new_h)

    cropped = rgb.crop(box).resize((target_w, target_h), Image.Resampling.LANCZOS)
    # Light adaptive palette quantization keeps pixel-art crispness and shrinks zlib size dramatically.
    quant = cropped.quantize(colors=192, method=Image.Quantize.MEDIANCUT, dither=Image.Dither.NONE).convert("RGBA")
    return np.array(quant, dtype=np.uint8)


def is_magenta_bg(r: np.ndarray, g: np.ndarray, b: np.ndarray, ref_rgb: np.ndarray, strict: bool = False) -> np.ndarray:
    """Detect #FF00FF magenta chroma-key background pixels (tolerant to JPEG compression)."""
    r_f = r.astype(np.float32)
    g_f = g.astype(np.float32)
    b_f = b.astype(np.float32)
    dist = np.sqrt((r_f - ref_rgb[0]) ** 2 + (g_f - ref_rgb[1]) ** 2 + (b_f - ref_rgb[2]) ** 2)
    rb_min = np.minimum(r_f, b_f)
    if strict:
        return (dist < 115.0) | ((rb_min - g_f > 62.0) & (r_f > 145.0) & (b_f > 145.0) & (g_f < 155.0))
    return (dist < 140.0) | ((rb_min - g_f > 42.0) & (r_f > 125.0) & (b_f > 125.0) & (g_f < 175.0))


def remove_magenta_floodfill(cell_rgb: np.ndarray) -> np.ndarray:
    """Flood-fill magenta background from cell borders + despill edge fringe."""
    h, w, _ = cell_rgb.shape
    r, g, b = cell_rgb[:, :, 0], cell_rgb[:, :, 1], cell_rgb[:, :, 2]

    # Sample border pixels to find exact magenta reference in this cell.
    border = np.concatenate([cell_rgb[0, :, :], cell_rgb[-1, :, :], cell_rgb[:, 0, :], cell_rgb[:, -1, :]], axis=0)
    ref_rgb = np.median(border.astype(np.float32), axis=0)
    # Fallback to canonical #FF00FF if border somehow isn't magenta-dominant.
    if ref_rgb[0] - ref_rgb[1] < 60 or ref_rgb[2] - ref_rgb[1] < 60:
        ref_rgb = np.array([255.0, 0.0, 255.0], dtype=np.float32)

    cand = is_magenta_bg(r, g, b, ref_rgb, strict=False)
    visited = np.zeros((h, w), dtype=bool)
    q: collections.deque[tuple[int, int]] = collections.deque()

    for x in range(w):
        for y in (0, h - 1):
            if cand[y, x] and not visited[y, x]:
                visited[y, x] = True
                q.append((y, x))
    for y in range(h):
        for x in (0, w - 1):
            if cand[y, x] and not visited[y, x]:
                visited[y, x] = True
                q.append((y, x))

    while q:
        cy, cx = q.popleft()
        for ny, nx in ((cy - 1, cx), (cy + 1, cx), (cy, cx - 1), (cy, cx + 1)):
            if 0 <= ny < h and 0 <= nx < w and not visited[ny, nx] and cand[ny, nx]:
                visited[ny, nx] = True
                q.append((ny, nx))

    # Also clear interior enclosed magenta holes that are strongly pure magenta (e.g. between arms/legs).
    strong_magenta = is_magenta_bg(r, g, b, ref_rgb, strict=True)
    bg = visited | strong_magenta

    # Dilate background mask by 2px to inspect JPEG fringe / soft-glow pixels.
    fg = ~bg
    for _ in range(2):
        up = np.pad(bg[1:, :], ((0, 1), (0, 0)), constant_values=True)
        dn = np.pad(bg[:-1, :], ((1, 0), (0, 0)), constant_values=True)
        lt = np.pad(bg[:, 1:], ((0, 0), (0, 1)), constant_values=True)
        rt = np.pad(bg[:, :-1], ((0, 0), (1, 0)), constant_values=True)
        near_bg = fg & (up | dn | lt | rt)
        magenta_tint = ((r.astype(np.int16) + b.astype(np.int16)) // 2 - g.astype(np.int16)) > 26
        remove_fringe = near_bg & magenta_tint & (r.astype(np.int16) > 85) & (b.astype(np.int16) > 85)
        bg = bg | remove_fringe
        fg = ~bg

    # Keep only significant connected foreground components (drops tiny JPEG stray dots).
    comp_id = np.zeros((h, w), dtype=np.int32)
    cid = 0
    areas: dict[int, int] = {}
    for y in range(h):
        for x in range(w):
            if fg[y, x] and comp_id[y, x] == 0:
                cid += 1
                stack = [(y, x)]
                comp_id[y, x] = cid
                cnt = 0
                while stack:
                    cy, cx = stack.pop()
                    cnt += 1
                    for ny, nx in ((cy - 1, cx), (cy + 1, cx), (cy, cx - 1), (cy, cx + 1)):
                        if 0 <= ny < h and 0 <= nx < w and fg[ny, nx] and comp_id[ny, nx] == 0:
                            comp_id[ny, nx] = cid
                            stack.append((ny, nx))
                areas[cid] = cnt

    if areas:
        max_area = max(areas.values())
        keep_thresh = max(16, int(max_area * 0.008))
        keep_ids = {k for k, v in areas.items() if v >= keep_thresh}
        fg = np.isin(comp_id, list(keep_ids))

    rgba = np.zeros((h, w, 4), dtype=np.uint8)
    rgba[:, :, :3] = cell_rgb
    rgba[:, :, 3] = np.where(fg, 255, 0).astype(np.uint8)

    # Despill any remaining slight magenta cast on outer boundary pixels.
    up = np.pad(~fg[1:, :], ((0, 1), (0, 0)), constant_values=True)
    dn = np.pad(~fg[:-1, :], ((1, 0), (0, 0)), constant_values=True)
    lt = np.pad(~fg[:, 1:], ((0, 0), (0, 1)), constant_values=True)
    rt = np.pad(~fg[:, :-1], ((0, 0), (1, 0)), constant_values=True)
    edge = fg & (up | dn | lt | rt)
    spill = edge & (((r.astype(np.int16) + b.astype(np.int16)) // 2 - g.astype(np.int16)) > 18)
    rgba[spill, 0] = np.minimum(rgba[spill, 0], rgba[spill, 1] + 10)
    rgba[spill, 2] = np.minimum(rgba[spill, 2], rgba[spill, 1] + 18)
    return rgba


def fit_and_outline_sprite(
    rgba: np.ndarray,
    out_w: int,
    out_h: int,
    pad: int = 2,
    bottom_align: bool = False,
) -> np.ndarray:
    """Crop tight bbox, scale cleanly into (out_w, out_h), crisp alpha + 1px DQ dark-navy outline."""
    ys, xs = np.where(rgba[:, :, 3] > 0)
    if len(xs) == 0:
        return np.zeros((out_h, out_w, 4), dtype=np.uint8)

    y0, y1 = int(ys.min()), int(ys.max()) + 1
    x0, x1 = int(xs.min()), int(xs.max()) + 1
    cropped = Image.fromarray(rgba[y0:y1, x0:x1], mode="RGBA")

    max_w = out_w - pad * 2
    max_h = out_h - pad * 2
    cw, ch = cropped.size
    scale = min(max_w / cw, max_h / ch)
    nw = max(1, int(round(cw * scale)))
    nh = max(1, int(round(ch * scale)))

    resized = cropped.resize((nw, nh), Image.Resampling.LANCZOS)
    arr = np.array(resized, dtype=np.uint8)
    # Crisp 16-bit binary alpha threshold (no blurry semi-transparent edges).
    mask = arr[:, :, 3] >= 128
    arr[:, :, 3] = np.where(mask, 255, 0).astype(np.uint8)
    arr[~mask, :3] = 0

    canvas = np.zeros((out_h, out_w, 4), dtype=np.uint8)
    ox = (out_w - nw) // 2
    oy = (out_h - pad - nh) if bottom_align else (out_h - nh) // 2
    canvas[oy : oy + nh, ox : ox + nw] = arr

    # Add 1px Dragon Quest dark-navy pixel contour around outer silhouette (4-connected).
    solid = canvas[:, :, 3] > 0
    up = np.pad(solid[1:, :], ((0, 1), (0, 0)), constant_values=False)
    dn = np.pad(solid[:-1, :], ((1, 0), (0, 0)), constant_values=False)
    lt = np.pad(solid[:, 1:], ((0, 0), (0, 1)), constant_values=False)
    rt = np.pad(solid[:, :-1], ((0, 0), (1, 0)), constant_values=False)
    contour = (~solid) & (up | dn | lt | rt)
    canvas[contour] = DQ_OUTLINE
    return canvas


def split_grid_cells(img: Image.Image, cols: int, rows: int, inset_frac: float = 0.015) -> list[np.ndarray]:
    """Split a uniform cols x rows sprite sheet into RGB cell arrays."""
    arr = np.array(img.convert("RGB"), dtype=np.uint8)
    h, w, _ = arr.shape
    cells: list[np.ndarray] = []
    for r in range(rows):
        y0 = int(round(r * h / rows))
        y1 = int(round((r + 1) * h / rows))
        dy = int(round((y1 - y0) * inset_frac))
        for c in range(cols):
            x0 = int(round(c * w / cols))
            x1 = int(round((c + 1) * w / cols))
            dx = int(round((x1 - x0) * inset_frac))
            cells.append(arr[y0 + dy : y1 - dy, x0 + dx : x1 - dx])
    return cells


def set_px(canvas: np.ndarray, x: int, y: int, rgba: tuple[int, int, int, int]) -> None:
    h, w, _ = canvas.shape
    if 0 <= x < w and 0 <= y < h:
        canvas[y, x] = rgba


def draw_sparkle(canvas: np.ndarray, cx: int, cy: int, core: tuple[int, int, int, int], halo: tuple[int, int, int, int]) -> None:
    set_px(canvas, cx, cy, core)
    for dx, dy in ((-1, 0), (1, 0), (0, -1), (0, 1)):
        set_px(canvas, cx + dx, cy + dy, halo)


def stylize_bot_state(base_sprite: np.ndarray, state_idx: int, frame_idx: int) -> np.ndarray:
    """Create crisp state-distinct Dragon Quest character animation variants for all 10 BotStates."""
    out = base_sprite.copy()
    solid = out[:, :, 3] > 0

    # Subtle per-state palette/pose refinement (keeps Nano Banana character artwork crisp & intact).
    if state_idx == 1:  # Thinking: golden inspiration sparkles
        pts = [(7, 7), (40, 11)] if frame_idx == 0 else [(9, 5), (38, 8)]
        for px, py in pts:
            draw_sparkle(out, px, py, (255, 248, 176, 255), (255, 196, 48, 255))
    elif state_idx == 2:  # Coding: vibrant cyan rune-sparks
        pts = [(6, 20), (41, 14), (39, 30)] if frame_idx == 0 else [(8, 16), (42, 22), (7, 30)]
        for px, py in pts:
            draw_sparkle(out, px, py, (220, 252, 255, 255), (56, 198, 255, 255))
    elif state_idx == 3:  # Running: fiery haste aura sparks + 1px forward shift on frame 1
        if frame_idx == 1:
            shifted = np.zeros_like(out)
            shifted[:, 1:] = out[:, :-1]
            out = shifted
        pts = [(5, 26), (7, 34), (42, 18)] if frame_idx == 0 else [(4, 22), (6, 31), (43, 14)]
        for px, py in pts:
            draw_sparkle(out, px, py, (255, 244, 150, 255), (255, 118, 36, 255))
    elif state_idx == 4:  # Communicating: bright emerald/sky signal sparkles
        pts = [(8, 10), (40, 10)] if frame_idx == 0 else [(6, 13), (42, 7)]
        for px, py in pts:
            draw_sparkle(out, px, py, (236, 255, 244, 255), (52, 224, 176, 255))
    elif state_idx == 5:  # Reviewing: royal-amethyst arcane glint
        pts = [(39, 9), (8, 18)] if frame_idx == 0 else [(41, 12), (7, 14)]
        for px, py in pts:
            draw_sparkle(out, px, py, (246, 234, 255, 255), (176, 128, 255, 255))
    elif state_idx == 6:  # WaitingHuman: urgent gold-scarlet alert glint + 1px hop on frame 1
        if frame_idx == 1:
            shifted = np.zeros_like(out)
            shifted[:-1, :] = out[1:, :]
            out = shifted
        pts = [(6, 8), (41, 8)] if frame_idx == 0 else [(8, 5), (39, 5)]
        for px, py in pts:
            draw_sparkle(out, px, py, (255, 244, 168, 255), (255, 76, 56, 255))
    elif state_idx == 7:  # Done: victory golden star shower
        pts = [(7, 6), (40, 6), (24, 3)] if frame_idx == 0 else [(10, 4), (37, 9), (42, 16)]
        for px, py in pts:
            draw_sparkle(out, px, py, (255, 252, 210, 255), (255, 206, 48, 255))
    elif state_idx == 8:  # Error: subtle crimson danger sparks & tint
        rgb = out[solid, :3].astype(np.float32)
        rgb[:, 0] = np.clip(rgb[:, 0] * 1.12 + 16.0, 0, 255)
        rgb[:, 1] = np.clip(rgb[:, 1] * 0.88, 0, 255)
        rgb[:, 2] = np.clip(rgb[:, 2] * 0.88, 0, 255)
        out[solid, :3] = rgb.astype(np.uint8)
        pts = [(7, 9), (41, 12)] if frame_idx == 0 else [(9, 13), (39, 8)]
        for px, py in pts:
            draw_sparkle(out, px, py, (255, 232, 224, 255), (244, 58, 58, 255))
    elif state_idx == 9:  # Sleeping: calm cool twilight tint + 1px rest dip on frame 1
        rgb = out[solid, :3].astype(np.float32)
        rgb[:, 0] = np.clip(rgb[:, 0] * 0.78, 0, 255)
        rgb[:, 1] = np.clip(rgb[:, 1] * 0.84, 0, 255)
        rgb[:, 2] = np.clip(rgb[:, 2] * 1.04 + 10.0, 0, 255)
        out[solid, :3] = rgb.astype(np.uint8)
        if frame_idx == 1:
            shifted = np.zeros_like(out)
            shifted[1:, :] = out[:-1, :]
            out = shifted
        pts = [(39, 7)] if frame_idx == 0 else [(41, 5)]
        for px, py in pts:
            draw_sparkle(out, px, py, (224, 240, 255, 255), (112, 148, 255, 255))

    return out


def rgba_to_bgra_bytes(rgba: np.ndarray) -> bytes:
    bgra = rgba[:, :, [2, 1, 0, 3]]
    return bgra.tobytes()


def push_region(raw: bytearray, rgba: np.ndarray) -> tuple[int, int, int, int]:
    h, w, _ = rgba.shape
    data = rgba_to_bgra_bytes(rgba)
    offset = len(raw)
    raw.extend(data)
    return (offset, len(data), w, h)


def fmt_region(r: tuple[int, int, int, int]) -> str:
    return f"AtlasRegion {{ offset: {r[0]}, len: {r[1]}, width: {r[2]}, height: {r[3]} }}"


def make_contact_sheet(
    backdrops: list[np.ndarray],
    human_frames: list[np.ndarray],
    theme_bases: list[list[np.ndarray]],
    expressions: list[np.ndarray],
    bubbles: list[np.ndarray],
    out_path: pathlib.Path,
) -> None:
    """Render a compact visual QA contact sheet showing every baked asset on dark & green mats."""
    sheet_w = 1480
    sheet_h = 540
    sheet = Image.new("RGB", (sheet_w, sheet_h), (18, 24, 42))

    # Row 1: 3 backdrops side-by-side
    for idx, bg in enumerate(backdrops):
        sheet.paste(Image.fromarray(bg, mode="RGBA").convert("RGB"), (12 + idx * 488, 12))

    # Row 2: 4 character pairs (2x upscaled to 96x96) on alternating navy/meadow tiles
    all_chars = [human_frames] + theme_bases
    x = 12
    y = 228
    for pair_idx, pair in enumerate(all_chars):
        mat_color = (44, 108, 62) if pair_idx in (0, 1) else (126, 98, 70)
        for frame in pair:
            tile = Image.new("RGBA", (104, 104), mat_color + (255,))
            up = Image.fromarray(frame, mode="RGBA").resize((96, 96), Image.Resampling.NEAREST)
            tile.alpha_composite(up, (4, 4))
            sheet.paste(tile.convert("RGB"), (x, y))
            x += 110
        x += 22

    # Row 3: 10 Expression icons (2x upscaled to 64x64) + 4 Bubble icons (2x upscaled to 56x56)
    x = 12
    y = 354
    for exp in expressions:
        tile = Image.new("RGBA", (72, 72), (24, 34, 68, 255))
        up = Image.fromarray(exp, mode="RGBA").resize((64, 64), Image.Resampling.NEAREST)
        tile.alpha_composite(up, (4, 4))
        sheet.paste(tile.convert("RGB"), (x, y))
        x += 78

    x = 12
    y = 444
    for bub in bubbles:
        tile = Image.new("RGBA", (68, 68), (44, 108, 62, 255))
        up = Image.fromarray(bub, mode="RGBA").resize((56, 56), Image.Resampling.NEAREST)
        tile.alpha_composite(up, (6, 6))
        sheet.paste(tile.convert("RGB"), (x, y))
        x += 76

    sheet.save(out_path)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--raw-dir", required=True, type=pathlib.Path)
    parser.add_argument("--out-dir", required=True, type=pathlib.Path)
    parser.add_argument("--contact-sheet", type=pathlib.Path)
    args = parser.parse_args()

    raw_dir: pathlib.Path = args.raw_dir
    out_dir: pathlib.Path = args.out_dir
    out_dir.mkdir(parents=True, exist_ok=True)

    def find_one(prefix: str) -> pathlib.Path:
        matches = sorted(raw_dir.glob(f"{prefix}*"))
        if not matches:
            raise FileNotFoundError(f"missing {prefix}* in {raw_dir}")
        return matches[-1]

    # 1. Backdrops (3 x 480x200)
    backdrops = [
        crop_cover_resize(Image.open(find_one("backdrop_heroes")), THEME_BG_W, THEME_BG_H, y_bias=0.56),
        crop_cover_resize(Image.open(find_one("backdrop_office")), THEME_BG_W, THEME_BG_H, y_bias=0.55),
        crop_cover_resize(Image.open(find_one("backdrop_classroom")), THEME_BG_W, THEME_BG_H, y_bias=0.55),
    ]

    # 2. Characters (2x2 sheets -> Human + 3 theme archetypes, 2 frames each, 48x48)
    royal_cells = split_grid_cells(Image.open(find_one("chars_royal_hero")), 2, 2, inset_frac=0.02)
    guild_cells = split_grid_cells(Image.open(find_one("chars_office_academy")), 2, 2, inset_frac=0.02)

    human_frames = [
        fit_and_outline_sprite(remove_magenta_floodfill(royal_cells[0]), HUMAN_W, HUMAN_H, pad=2, bottom_align=True),
        fit_and_outline_sprite(remove_magenta_floodfill(royal_cells[1]), HUMAN_W, HUMAN_H, pad=2, bottom_align=True),
    ]
    theme_bases = [
        [
            fit_and_outline_sprite(remove_magenta_floodfill(royal_cells[2]), BOT_W, BOT_H, pad=2, bottom_align=True),
            fit_and_outline_sprite(remove_magenta_floodfill(royal_cells[3]), BOT_W, BOT_H, pad=2, bottom_align=True),
        ],
        [
            fit_and_outline_sprite(remove_magenta_floodfill(guild_cells[0]), BOT_W, BOT_H, pad=2, bottom_align=True),
            fit_and_outline_sprite(remove_magenta_floodfill(guild_cells[1]), BOT_W, BOT_H, pad=2, bottom_align=True),
        ],
        [
            fit_and_outline_sprite(remove_magenta_floodfill(guild_cells[2]), BOT_W, BOT_H, pad=2, bottom_align=True),
            fit_and_outline_sprite(remove_magenta_floodfill(guild_cells[3]), BOT_W, BOT_H, pad=2, bottom_align=True),
        ],
    ]

    # 3. 10 Expression icons (5x2 sheet -> 32x32 each)
    exp_cells = split_grid_cells(Image.open(find_one("expressions_10")), 5, 2, inset_frac=0.02)
    expressions = [
        fit_and_outline_sprite(remove_magenta_floodfill(cell), EXPRESSION_W, EXPRESSION_H, pad=2, bottom_align=False)
        for cell in exp_cells
    ]

    # 4. 4 Flying message bubbles (4x1 sheet -> 28x28 each)
    bub_cells = split_grid_cells(Image.open(find_one("bubbles_4")), 4, 1, inset_frac=0.02)
    bubbles = [
        fit_and_outline_sprite(remove_magenta_floodfill(cell), BUBBLE_W, BUBBLE_H, pad=2, bottom_align=False)
        for cell in bub_cells
    ]

    # Ensure f0 != f1 for human and every bot state.
    if np.array_equal(human_frames[0], human_frames[1]):
        shifted = np.zeros_like(human_frames[1])
        shifted[:-1, :] = human_frames[1][1:, :]
        human_frames[1] = shifted

    raw = bytearray()
    theme_regions = [push_region(raw, bg) for bg in backdrops]
    human_regions = [push_region(raw, f) for f in human_frames]

    bot_regions: list[tuple[int, int, int, int]] = []
    for t in range(NUM_THEMES):
        for s in range(NUM_STATES):
            f0 = stylize_bot_state(theme_bases[t][0], s, 0)
            f1 = stylize_bot_state(theme_bases[t][1], s, 1)
            if np.array_equal(f0, f1):
                shifted = np.zeros_like(f1)
                shifted[:-1, :] = f1[1:, :]
                f1 = shifted
            bot_regions.append(push_region(raw, f0))
            bot_regions.append(push_region(raw, f1))

    expression_regions = [push_region(raw, e) for e in expressions]
    bubble_regions = [push_region(raw, b) for b in bubbles]

    compressed = zlib.compress(bytes(raw), level=9)
    (out_dir / "jrpg_atlas.bgra.zlib").write_bytes(compressed)

    lines: list[str] = [
        "// @generated by scripts/bake_jrpg_atlas.py from Nano Banana Dragon Quest pixel-art masters.",
        f"pub const TOTAL_RAW_BYTES: usize = {len(raw)};",
        f"pub const THEME_BG_W: u32 = {THEME_BG_W};",
        f"pub const THEME_BG_H: u32 = {THEME_BG_H};",
        f"pub const HUMAN_SPRITE_W: u32 = {HUMAN_W};",
        f"pub const HUMAN_SPRITE_H: u32 = {HUMAN_H};",
        f"pub const BOT_SPRITE_W: u32 = {BOT_W};",
        f"pub const BOT_SPRITE_H: u32 = {BOT_H};",
        f"pub const EXPRESSION_ICON_W: u32 = {EXPRESSION_W};",
        f"pub const EXPRESSION_ICON_H: u32 = {EXPRESSION_H};",
        f"pub const BUBBLE_W: u32 = {BUBBLE_W};",
        f"pub const BUBBLE_H: u32 = {BUBBLE_H};",
        "",
        f"pub const THEME_BACKDROPS: [AtlasRegion; {NUM_THEMES}] = [",
        *[f"    {fmt_region(r)}," for r in theme_regions],
        "];",
        "",
        f"pub const HUMAN_FRAMES: [AtlasRegion; {NUM_FRAMES}] = [",
        *[f"    {fmt_region(r)}," for r in human_regions],
        "];",
        "",
        f"pub const BOT_FRAMES: [AtlasRegion; {NUM_THEMES * NUM_STATES * NUM_FRAMES}] = [",
        *[f"    {fmt_region(r)}," for r in bot_regions],
        "];",
        "",
        f"pub const EXPRESSION_ICONS: [AtlasRegion; {NUM_STATES}] = [",
        *[f"    {fmt_region(r)}," for r in expression_regions],
        "];",
        "",
        f"pub const BUBBLE_SPRITES: [AtlasRegion; {NUM_BUBBLES}] = [",
        *[f"    {fmt_region(r)}," for r in bubble_regions],
        "];",
        "",
    ]
    (out_dir / "jrpg_atlas_layout.rs").write_text("\n".join(lines), encoding="utf-8")

    if args.contact_sheet:
        make_contact_sheet(backdrops, human_frames, theme_bases, expressions, bubbles, args.contact_sheet)

    print(
        f"BAKED_OK raw={len(raw)}B compressed={len(compressed)}B "
        f"ratio={len(compressed)/len(raw):.3f} "
        f"expr_nonzero={[int((e[:, :, 3] > 0).sum()) for e in expressions]} "
        f"bub_nonzero={[int((b[:, :, 3] > 0).sum()) for b in bubbles]}"
    )


if __name__ == "__main__":
    main()
