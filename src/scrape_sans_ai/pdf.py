"""Recover text from PDFs produced by the Sans AI extension.

Those PDFs draw every glyph with its own text matrix, in shuffled order, through a subset
cipher font whose ToUnicode map points at random private-use code points, and overlay
invisible (render mode 3) decoy glyphs. Text is rebuilt from the visible glyphs' positions
and each glyph id is identified by its outline.
"""

import io
import re
import statistics
import sys
from dataclasses import dataclass

import pymupdf
from fontTools.ttLib import TTFont

from .glyphs import CONFIDENT, Template, identify_font, is_private_use

INVISIBLE = 3  # texttrace span type for text render mode 3
_SUBSET_PREFIX = re.compile(r"^[A-Z]{6}\+")


def _font_key(name: str) -> str:
    return _SUBSET_PREFIX.sub("", name)


@dataclass
class _Glyph:
    u: float  # position along the writing direction
    v: float  # position across it (baseline)
    advance: float
    size: float
    char: str


def _cipher_maps(doc, traces, templates: list[Template]) -> dict[str, dict[int, str]]:
    """Map each cipher font (by name) to {glyph id: character}."""
    gids: dict[str, set[int]] = {}
    for trace in traces:
        for span in trace:
            key = _font_key(span["font"])
            for ucs, gid, _, _ in span["chars"]:
                if key.startswith("SansAI") or is_private_use(ucs):
                    gids.setdefault(key, set()).add(gid)
    maps: dict[str, dict[int, str]] = {}
    for page in doc:
        for xref, _, _, basefont, *_ in page.get_fonts(full=True):
            key = _font_key(basefont)
            if key not in gids or key in maps:
                continue
            _, ext, _, buffer = doc.extract_font(xref)
            if ext != "ttf" or not buffer:
                print(f"warning: cipher font {key} is not an embedded TrueType font", file=sys.stderr)
                continue
            font = TTFont(io.BytesIO(buffer))
            order = font.getGlyphOrder()
            match = identify_font(font, {gid: order[gid] for gid in gids[key] if gid < len(order)}, templates)
            if match.worst > CONFIDENT:
                print(f"warning: {key}: weakest glyph match is {match.worst:.1f} font units off", file=sys.stderr)
            maps[key] = match.chars
    return maps


def _page_glyphs(trace, maps) -> dict[tuple[float, float], list[_Glyph]]:
    by_direction: dict[tuple[float, float], list[_Glyph]] = {}
    for span in trace:
        if span["type"] == INVISIBLE:
            continue
        cipher = maps.get(_font_key(span["font"]))
        cos, sin = span["dir"]
        line = by_direction.setdefault((round(cos, 3), round(sin, 3)), [])
        for ucs, gid, (x, y), (x0, y0, x1, y1) in span["chars"]:
            char = cipher.get(gid) if cipher is not None else chr(ucs)
            if not char or char.isspace():
                continue
            line.append(_Glyph(
                u=x * cos + y * sin,
                v=y * cos - x * sin,
                advance=abs(cos) * (x1 - x0) + abs(sin) * (y1 - y0),
                size=span["size"],
                char=char,
            ))
    return by_direction


def _layout(glyphs: list[_Glyph]) -> str:
    lines: list[list[_Glyph]] = []
    for glyph in sorted(glyphs, key=lambda g: (g.v, g.u)):
        if lines and glyph.v - lines[-1][0].v < 0.4 * glyph.size:
            lines[-1].append(glyph)
        else:
            lines.append([glyph])
    spacing = [b[0].v - a[0].v for a, b in zip(lines, lines[1:])]
    paragraph_gap = 1.5 * statistics.median(spacing) if spacing else 0
    out = []
    for index, line in enumerate(lines):
        if index and lines[index][0].v - lines[index - 1][0].v > paragraph_gap:
            out.append("")
        line.sort(key=lambda g: g.u)
        text = line[0].char
        for prev, glyph in zip(line, line[1:]):
            if glyph.u - (prev.u + prev.advance) > 0.25 * prev.advance:
                text += " "
            text += glyph.char
        out.append(text)
    return "\n".join(out)


def decode_pdf(data: bytes, templates: list[Template]) -> str:
    doc = pymupdf.open(stream=data, filetype="pdf")
    traces = [page.get_texttrace() for page in doc]
    maps = _cipher_maps(doc, traces, templates)
    pages = []
    for trace in traces:
        blocks = [_layout(glyphs) for glyphs in _page_glyphs(trace, maps).values() if glyphs]
        pages.append("\n\n".join(blocks))
    return "\n\n".join(pages)
