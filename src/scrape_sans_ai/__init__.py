"""Recover plain text from Sans AI-obscured PDFs, web embeds and social posts."""

import argparse
import re
import sys
from pathlib import Path

from . import sources, templates
from .pdf import decode_pdf
from .perturb import unperturb
from .web import cipher_table, decode_html

_HTML = re.compile(r"@font-face|<(?:!doctype|html|body|div|style|p|span)\b", re.I)


def decode(data: bytes, location: str | None, font: str | None, template_dir: Path | None) -> str:
    if data.startswith(b"%PDF"):
        return decode_pdf(data, templates.load(template_dir))
    text = data.decode("utf-8", "replace")
    if font:
        font_bytes, _ = sources.read(font)
        text = text.translate(cipher_table(font_bytes, templates.load(template_dir), font))
    elif _HTML.search(text):
        return decode_html(text, location, templates.load(template_dir))
    return unperturb(text)


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(prog="scrape-sans-ai", description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    decode_cmd = commands.add_parser(
        "decode",
        help="decode a PDF, HTML page/embed, or obscured text",
        description="Input type is detected: PDF, HTML (with @font-face cipher fonts), or plain "
        "text (social-mode perturbation, or private-use text when --font is given).",
    )
    decode_cmd.add_argument("source", nargs="?", default="-", help="file path, URL, or - for stdin (default)")
    decode_cmd.add_argument("--font", help="cipher .ttf (path or URL) for private-use text copied without its page")
    decode_cmd.add_argument("--templates", type=Path, help="template font directory (default: user cache)")
    fetch_cmd = commands.add_parser("fetch-templates", help="download the extension's template fonts")
    fetch_cmd.add_argument("--dest", type=Path, help="target directory (default: user cache)")
    args = parser.parse_args(argv)

    if args.command == "fetch-templates":
        for path in templates.fetch(args.dest or templates.default_dir()):
            print(path)
        return
    data, location = sources.read(args.source)
    sys.stdout.write(decode(data, location, args.font, args.templates))
