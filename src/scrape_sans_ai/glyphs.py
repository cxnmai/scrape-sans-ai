"""Recognise cipher-font glyphs by comparing their outlines with the template glyphs.

Sans AI derives each per-document glyph from a template glyph by shuffling contour order,
rotating contour start points, splitting segments at their midpoints, and jittering every
point by up to 2 font units. None of that changes the drawn curve by more than the jitter,
so sampling the outlines densely and comparing point clouds identifies each glyph exactly.
"""

import math
from dataclasses import dataclass
from pathlib import Path
from typing import Hashable, Mapping

import numpy as np
from fontTools.pens.basePen import BasePen
from fontTools.ttLib import TTFont
from scipy.optimize import linear_sum_assignment
from scipy.spatial import cKDTree

SAMPLE_STEP = 6.0  # font units between outline samples
BBOX_TOLERANCE = 15.0  # font units; jitter moves curve extremes by ~2
CONFIDENT = 12.0  # largest symmetric chamfer distance (font units) accepted as a match
UNRELATED = 1e6  # cost for pairs ruled out by the bounding-box prefilter

PUA_START, PUA_END = 0xE000, 0xF900


def is_private_use(code_point: int) -> bool:
    return PUA_START <= code_point < PUA_END


class _OutlineSampler(BasePen):
    def __init__(self, glyph_set):
        super().__init__(glyph_set)
        self.chunks: list[np.ndarray] = []
        self._start = None

    def _segment(self, *control):
        points = np.array((self._getCurrentPoint(), *control), dtype=float)
        # The control polygon bounds the arc length, so this never undersamples.
        length = np.linalg.norm(np.diff(points, axis=0), axis=1).sum()
        count = max(1, math.ceil(length / SAMPLE_STEP))
        t = np.arange(count)[:, None] / count
        degree = len(points) - 1
        self.chunks.append(
            sum(math.comb(degree, k) * t**k * (1 - t) ** (degree - k) * points[k] for k in range(degree + 1))
        )

    def _moveTo(self, pt):
        self._start = pt

    def _lineTo(self, pt):
        self._segment(pt)

    def _qCurveToOne(self, pt1, pt2):
        self._segment(pt1, pt2)

    def _curveToOne(self, pt1, pt2, pt3):
        self._segment(pt1, pt2, pt3)

    def _closePath(self):
        if self._getCurrentPoint() != self._start:
            self._segment(self._start)


def outline_cloud(glyph_set, name: str) -> np.ndarray:
    pen = _OutlineSampler(glyph_set)
    glyph_set[name].draw(pen)
    return np.concatenate(pen.chunks) if pen.chunks else np.empty((0, 2))


@dataclass(frozen=True)
class Template:
    style: str
    chars: tuple[str, ...]
    clouds: tuple[np.ndarray, ...]
    trees: tuple[cKDTree, ...]
    boxes: np.ndarray  # (len(chars), 4) sampled-outline bounding boxes


def _box(cloud: np.ndarray) -> np.ndarray:
    return np.concatenate([cloud.min(axis=0), cloud.max(axis=0)])


def load_template(path: Path, style: str) -> Template:
    font = TTFont(path)
    glyph_set = font.getGlyphSet()
    chars, clouds = [], []
    for code_point, name in sorted(font.getBestCmap().items()):
        cloud = outline_cloud(glyph_set, name)
        if len(cloud):  # space carries no shape and is never ciphered
            chars.append(chr(code_point))
            clouds.append(cloud)
    return Template(
        style=style,
        chars=tuple(chars),
        clouds=tuple(clouds),
        trees=tuple(cKDTree(cloud) for cloud in clouds),
        boxes=np.array([_box(cloud) for cloud in clouds]),
    )


@dataclass(frozen=True)
class Match:
    style: str
    chars: dict  # caller key -> recovered character
    worst: float  # largest per-glyph distance among the assignments, in font units


def identify(clouds: Mapping[Hashable, np.ndarray], templates: list[Template]) -> Match:
    """Assign each glyph outline a template character, choosing the template that fits best.

    The cipher is a bijection, so the assignment is solved jointly (Hungarian algorithm)
    instead of taking each glyph's nearest template independently.
    """
    keys = [key for key, cloud in clouds.items() if len(cloud)]
    if not keys:
        return Match(style="", chars={}, worst=0.0)
    trees = [cKDTree(clouds[key]) for key in keys]
    boxes = np.array([_box(clouds[key]) for key in keys])
    best = None
    for template in templates:
        near = np.abs(boxes[:, None, :] - template.boxes[None, :, :]).max(axis=2) < BBOX_TOLERANCE
        cost = np.full(near.shape, UNRELATED)
        for i, j in zip(*np.nonzero(near)):
            forward = template.trees[j].query(clouds[keys[i]])[0].mean()
            backward = trees[i].query(template.clouds[j])[0].mean()
            cost[i, j] = forward + backward
        rows, cols = linear_sum_assignment(cost)
        total = cost[rows, cols].sum() + UNRELATED * (len(keys) - len(rows))
        if best is None or total < best[0]:
            best = (total, template, rows, cols, cost)
    _, template, rows, cols, cost = best
    unassigned = len(keys) - len(rows)
    return Match(
        style=template.style,
        chars={keys[i]: template.chars[j] for i, j in zip(rows, cols) if cost[i, j] < UNRELATED},
        worst=UNRELATED if unassigned else float(cost[rows, cols].max()),
    )


def identify_font(font: TTFont, glyphs: Mapping[Hashable, str], templates: list[Template]) -> Match:
    """`glyphs` maps caller keys (code points, glyph ids) to glyph names in `font`."""
    glyph_set = font.getGlyphSet()
    return identify({key: outline_cloud(glyph_set, name) for key, name in glyphs.items()}, templates)
