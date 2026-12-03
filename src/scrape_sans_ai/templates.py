"""Reference glyph shapes: the cipher templates shipped inside the Sans AI Chrome extension.

Every obscured document carries a per-document font whose glyphs are lightly perturbed copies of
one of these templates, so the templates are the ground truth for recognising each glyph.
They are downloaded on demand rather than vendored.
"""

import io
import os
import sys
import urllib.request
import zipfile
from pathlib import Path

from .glyphs import Template, load_template

EXTENSION_ID = "deppnpihfgjhhfenghjjnjojemlhlnaj"
CRX_URL = (
    "https://clients2.google.com/service/update2/crx?response=redirect&prodversion=140.0"
    f"&acceptformat=crx2,crx3&x=id%3D{EXTENSION_ID}%26uc"
)
# style name -> member path inside the extension package
MEMBERS = {
    "regular": "fonts/cipher-template.ttf",
    "italic": "fonts/cipher-template-italic.ttf",
    "sans": "fonts/cipher-template-sans.ttf",
}


def default_dir() -> Path:
    cache = os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache"
    return Path(cache) / "scrape-sans-ai" / "templates"


def fetch(dest: Path) -> list[Path]:
    """Download the extension package and extract the cipher templates into `dest`."""
    request = urllib.request.Request(CRX_URL, headers={"User-Agent": "Mozilla/5.0"})
    with urllib.request.urlopen(request, timeout=60) as response:
        package = response.read()
    dest.mkdir(parents=True, exist_ok=True)
    written = []
    # A CRX is a zip archive behind a signed header; zipfile tolerates the leading bytes.
    with zipfile.ZipFile(io.BytesIO(package)) as archive:
        for style, member in MEMBERS.items():
            path = dest / f"{style}.ttf"
            path.write_bytes(archive.read(member))
            written.append(path)
    return written


def load(directory: Path | None = None) -> list[Template]:
    directory = directory or default_dir()
    paths = {style: directory / f"{style}.ttf" for style in MEMBERS}
    if not all(path.exists() for path in paths.values()):
        print(f"fetching Sans AI templates into {directory}", file=sys.stderr)
        fetch(directory)
    return [load_template(path, style) for style, path in paths.items()]
