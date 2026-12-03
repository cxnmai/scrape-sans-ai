import base64
import sys
import urllib.parse
import urllib.request
from pathlib import Path

USER_AGENT = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36"


def _is_url(location: str) -> bool:
    return urllib.parse.urlparse(location).scheme in ("http", "https")


def read(location: str, base: str | None = None) -> tuple[bytes, str | None]:
    """Fetch a path, URL, data: URI or "-" (stdin).

    Relative locations resolve against `base`, the URL or file path of the referring
    document. Returns the content and its own location, for resolving its references.
    """
    if location.startswith("data:"):
        header, _, payload = location.partition(",")
        if header.endswith(";base64"):
            return base64.b64decode(payload), base
        return urllib.parse.unquote_to_bytes(payload), base
    if location == "-":
        return sys.stdin.buffer.read(), None
    if base and not _is_url(location):
        location = urllib.parse.urljoin(base, location) if _is_url(base) else str(Path(base).parent / location)
    if _is_url(location):
        request = urllib.request.Request(location, headers={"User-Agent": USER_AGENT})
        with urllib.request.urlopen(request, timeout=60) as response:
            return response.read(), response.geturl()
    return Path(location).read_bytes(), location
