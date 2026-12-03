# scrape-sans-ai

Recovers plain text from documents obscured with [Sans AI](https://www.rmit.edu.au/about/schools-colleges/media-and-communication/industry/sans-ai), RMIT's "machine resistant font" Chrome extension. It handles the extension's three outputs: PDFs, web embeds, and social-media text.

Sans AI is a substitution cipher whose key ships with every document. Each character is swapped for a random private-use code point, and a per-document font draws that code point as the original letter. Readers see normal text. Copying or scraping the text yields nonsense. Because the font has to draw the real letters, the font itself is the key.

## How it works

- **Glyph recognition.** Every per-document font is derived from one of three template fonts inside the extension. The derived glyphs have their contours shuffled, extra midpoints inserted, and every point jittered by ±2 font units. None of that moves the drawn outline by more than the jitter. Each glyph's outline is sampled and matched to the nearest template letter (symmetric chamfer distance). A correct match is 1–3 font units away; any other letter is tens of units away.
- **PDFs.** Every glyph is placed with its own text matrix, in shuffled order, with invisible decoy glyphs on top. A small content-stream interpreter collects the visible glyphs and rebuilds lines from their positions. Cipher fonts are confirmed by their glyph shapes, so other fonts (including icon fonts) pass through as normal text.
- **Web pages.** If a page contains private-use text, every `@font-face` font (inline or from linked stylesheets, trying each `src`) is tested against the templates, whatever its family name. The page is then read the way a browser draws it:
  - the Unicode Bidirectional Algorithm orders the text, including HTML `dir`, `<bdo>`, and inline `direction` / `unicode-bidi` styles;
  - text in a cipher font is shaped through that font with [rustybuzz](https://github.com/harfbuzz/rustybuzz), so its substitution and positioning rules take effect;
  - each drawn glyph is recognised by its outline, in the order it is drawn.
- **Social text.** The text is ordered with the bidi algorithm, zero-width padding is removed, and Cyrillic look-alike letters are mapped back to Latin. Words that are genuinely Cyrillic, and genuine right-to-left text, are left as they are.

The template fonts are not included in this repository. On first use they are downloaded from the Chrome Web Store copy of the extension and cached in `~/.cache/scrape-sans-ai/templates`.
The template fonts are not included in this repository. On first use they are downloaded from the Chrome Web Store copy of the extension and cached in the user cache directory (`~/.cache/scrape-sans-ai/templates` on Linux).
## Install

```sh
cargo install --git https://github.com/cxnmai/scrape-sans-ai
```

Or build from a checkout with `cargo build --release`.

## Usage

```sh
scrape-sans-ai decode article.pdf                 # PDF
scrape-sans-ai decode https://example.com/post    # web page with an embedded cipher font
pbpaste | scrape-sans-ai decode                   # social-mode text from stdin
scrape-sans-ai decode text.txt --font font.ttf    # private-use text plus its font file
scrape-sans-ai fetch-templates                    # download the templates ahead of time
```

`decode` detects the input type: PDF, HTML, or plain text. A source can be a file path, a URL, or `-` for stdin (the default). Warnings, such as characters left undecoded or fonts that could not be read, go to stderr.

## Limitations

- WOFF and WOFF2 fonts are not parsed. Sans AI itself emits TTF.
- CSS direction settings are applied only from inline styles and HTML attributes, not from stylesheet rules. Layout tricks such as flexbox `order`, absolute positioning or scripts would need a real browser.
- A glyph that draws several letters at once (e.g. a made-up ligature) matches no template letter and comes out as `�`.
- Web detection only triggers when a page contains private-use characters.
- PDF text inside Form XObjects is not read.

## Note

This tool deliberately undoes protection that authors chose to opt out of AI scraping.
