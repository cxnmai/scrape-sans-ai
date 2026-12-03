"""Recover text from Sans AI web embeds.

An embed is `<style>@font-face{font-family:SansAI…;src:url(data:font/ttf;base64,…)}</style>`
plus an element in that family whose text is private-use code points (and perturbation
characters). The font's cmap maps each code point to a glyph, and the glyph's outline says
which character it really is.
"""

import io
import re
import sys
from html.parser import HTMLParser

from fontTools.ttLib import TTFont

from . import sources
from .glyphs import CONFIDENT, Template, identify_font, is_private_use
from .perturb import unperturb

_FONT_FACE = re.compile(r"@font-face\s*\{([^}]*)\}", re.I)
_FAMILY = re.compile(r"font-family\s*:\s*['\"]?([^;,'\"}]+)", re.I)
_SRC_URL = re.compile(r"url\(\s*['\"]?([^)'\"]+)['\"]?\s*\)", re.I)
_STYLESHEET = re.compile(r"<link\b[^>]*\brel=['\"]?stylesheet\b[^>]*>", re.I)
_HREF = re.compile(r"\bhref=['\"]?([^'\" >]+)", re.I)
_CIPHER_FAMILY = re.compile(r"^SansAI[a-zA-Z0-9]+$")

_BLOCK = {
    "address", "article", "aside", "blockquote", "br", "dd", "div", "dl", "dt", "figcaption",
    "figure", "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "li", "main", "nav",
    "ol", "p", "pre", "section", "table", "tr", "ul",
}
_VOID = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"}
_SKIP = {"head", "noscript", "script", "style", "template", "title"}


def cipher_table(font_bytes: bytes, templates: list[Template], label: str = "font") -> dict[int, str]:
    """Return a str.translate table from the font's private-use code points to real characters."""
    font = TTFont(io.BytesIO(font_bytes))
    glyphs = {cp: name for cp, name in (font.getBestCmap() or {}).items() if is_private_use(cp)}
    if not glyphs:
        return {}
    match = identify_font(font, glyphs, templates)
    if match.worst > CONFIDENT:
        print(f"warning: {label}: weakest glyph match is {match.worst:.1f} font units off", file=sys.stderr)
    return match.chars


def _font_faces(html: str, base: str | None):
    """Yield (family, font location, referring document) for Sans AI @font-face rules."""
    sheets = [(html, base)]
    for link in _STYLESHEET.findall(html):
        if href := _HREF.search(link):
            try:
                css, location = sources.read(href[1], base)
            except OSError as error:
                print(f"warning: stylesheet {href[1]}: {error}", file=sys.stderr)
                continue
            sheets.append((css.decode("utf-8", "replace"), location))
    for css, location in sheets:
        for body in _FONT_FACE.findall(css):
            family, src = _FAMILY.search(body), _SRC_URL.search(body)
            if family and src and _CIPHER_FAMILY.match(family[1].strip()):
                yield family[1].strip(), src[1], location


class _Extractor(HTMLParser):
    def __init__(self, tables: dict[str, dict[int, str]]):
        super().__init__(convert_charrefs=True)
        self.tables = tables
        # With a single cipher font its code points are unambiguous, so apply it everywhere.
        self.root = (None, next(iter(tables.values())) if len(tables) == 1 else None, False)
        self.stack: list[tuple[str | None, dict | None, bool]] = []
        self.parts: list[str] = []

    def _top(self):
        return self.stack[-1] if self.stack else self.root

    def handle_starttag(self, tag, attrs):
        if tag in _BLOCK:
            self.parts.append("\n")
        if tag in _VOID:
            return
        _, table, skip = self._top()
        attrs = dict(attrs)
        names = (attrs.get("class") or "").split() + _FAMILY.findall(attrs.get("style") or "")
        for name in names:
            table = self.tables.get(name.strip(), table)
        self.stack.append((tag, table, skip or tag in _SKIP))

    def handle_startendtag(self, tag, attrs):
        if tag in _BLOCK:
            self.parts.append("\n")

    def handle_endtag(self, tag):
        for index in range(len(self.stack) - 1, -1, -1):
            if self.stack[index][0] == tag:
                del self.stack[index:]
                break
        if tag in _BLOCK:
            self.parts.append("\n")

    def handle_data(self, data):
        _, table, skip = self._top()
        if not skip:
            self.parts.append(data.translate(table) if table else data)


def decode_html(html: str, base: str | None, templates: list[Template]) -> str:
    tables: dict[str, dict[int, str]] = {}
    for family, src, referrer in _font_faces(html, base):
        if family in tables:
            continue
        try:
            font_bytes, _ = sources.read(src, referrer)
        except OSError as error:
            print(f"warning: {family}: cannot load font {src[:80]}: {error}", file=sys.stderr)
            continue
        tables[family] = cipher_table(font_bytes, templates, family)
    if not tables:
        print("warning: no Sans AI fonts found; only undoing text perturbation", file=sys.stderr)
    parser = _Extractor(tables)
    parser.feed(html)
    parser.close()
    text = unperturb("".join(parser.parts))
    text = re.sub(r"[ \t]+\n", "\n", text)
    return re.sub(r"\n{3,}", "\n\n", text).strip() + "\n"
