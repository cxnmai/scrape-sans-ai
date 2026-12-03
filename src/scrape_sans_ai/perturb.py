"""Undo Sans AI's text-level perturbation (social mode, and the text inside web embeds).

The extension:
  * inserts 1-3 zero-width characters between adjacent "simple" characters,
  * stores runs of 2-4 characters reversed inside LRI RLO … PDF PDI so they still display
    in order,
  * in social mode, swaps Latin letters for Cyrillic look-alikes.
"""

import re

# Look-alike code points the extension substitutes in social mode.
HOMOGLYPHS = str.maketrans({
    "\u0430": "a", "\u0441": "c", "\u0435": "e", "\u0456": "i", "\u0458": "j", "\u043e": "o",
    "\u0440": "p", "\u0455": "s", "\u0445": "x", "\u0443": "y", "\u0410": "A", "\u0412": "B",
    "\u0421": "C", "\u0415": "E", "\u041d": "H", "\u0406": "I", "\u0408": "J", "\u041c": "M",
    "\u041e": "O", "\u0420": "P", "\u0405": "S", "\u0422": "T", "\u0474": "V", "\u0425": "X",
})
ZERO_WIDTH = "\u200c\u200d\u2060\u2063\u034f"
# Characters the extension treats as "simple" (Latin/Cyrillic/Greek/Armenian/Cherokee letters,
# digits, ASCII punctuation); zero-width padding only ever sits between two of them, which
# keeps legitimate joiners such as those inside emoji sequences intact.
_SIMPLE = (
    r"0-9A-Za-z\u00c0-\u024f\u1e00-\u1eff\u0370-\u03ff\u1f00-\u1fff"
    r"\u0400-\u052f\u0531-\u058f\u13a0-\u13ff!-/:-@\[-`{-~"
)
_PADDING = re.compile(f"(?<=[{_SIMPLE}])[{ZERO_WIDTH}]+(?=[{_SIMPLE}])")
# Platforms sometimes drop the isolates but keep the override, so LRI and PDI are optional.
_REVERSED_RUN = re.compile("\u2066?\u202e([^\u202c]*)\u202c\u2069?")
_STRIP_ZERO_WIDTH = str.maketrans("", "", ZERO_WIDTH)
_WORD = re.compile(r"[^\W\d_]+")
_CYRILLIC = re.compile("[\u0400-\u052f]")


def _latinize(word: re.Match) -> str:
    text = word[0]
    latin = text.translate(HOMOGLYPHS)
    # Any Cyrillic letter outside the look-alike set means the word is genuinely Cyrillic.
    return text if _CYRILLIC.search(latin) else latin


def unperturb(text: str) -> str:
    text = _REVERSED_RUN.sub(lambda run: run[1].translate(_STRIP_ZERO_WIDTH)[::-1], text)
    text = _PADDING.sub("", text)
    return _WORD.sub(_latinize, text)
