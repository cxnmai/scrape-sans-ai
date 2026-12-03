//! Recover text from Sans AI web embeds.
//!
//! An embed is `<style>@font-face{font-family:SansAI…;src:url(data:font/ttf;base64,…)}</style>`
//! plus an element in that family whose text is private-use code points (and perturbation
//! characters). The page is read the way a browser draws it: HTML/CSS direction settings and
//! Unicode bidi controls order the text, runs in a cipher font are shaped with that font, and
//! each drawn glyph is recognised by its outline.
//!
//! Nothing relies on the family name or on which elements use it: when a page has private-use
//! text, every @font-face font is tested against the templates, and each text node is drawn
//! with the confirmed cipher font that covers most of its private-use characters.

use std::collections::HashSet;
use std::sync::LazyLock;

use anyhow::Result;
use ego_tree::NodeRef;
use regex::Regex;
use scraper::node::Element;
use scraper::{Html, Node};

use crate::bidi::{Styled, render, style};
use crate::glyphs::{Template, is_private_use};
use crate::shaping::CipherFont;
use crate::sources;

static FONT_FACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)@font-face\s*\{([^}]*)\}").unwrap());
static FAMILY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)font-family\s*:\s*['"]?([^;,'"}]+)"#).unwrap());
static SRC_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)url\(\s*['"]?([^)'"]+)['"]?\s*\)"#).unwrap());
static STYLESHEET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)<link\b[^>]*\brel=['"]?stylesheet\b[^>]*>"#).unwrap());
static HREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\bhref=['"]?([^'" >]+)"#).unwrap());
static DIRECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|;)\s*direction\s*:\s*(ltr|rtl)").unwrap());
static UNICODE_BIDI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^|;)\s*unicode-bidi\s*:\s*([a-z-]+)").unwrap());
static TRAILING_SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+\n").unwrap());
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

const BLOCK: &[&str] = &[
    "address", "article", "aside", "blockquote", "br", "dd", "div", "dl", "dt", "figcaption", "figure",
    "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "li", "main", "nav", "ol", "p", "pre",
    "section", "table", "tr", "ul",
];
const SKIP: &[&str] = &["head", "noscript", "script", "style", "template", "title"];

/// The Unicode bidi controls equivalent to an element's `dir`, `<bdo>`, and inline
/// `direction` / `unicode-bidi` settings, as (opening, closing) strings.
fn bidi_controls(element: &Element, block: bool) -> (&'static str, &'static str) {
    let style = element.attr("style").unwrap_or("");
    let dir = element.attr("dir").map(str::to_ascii_lowercase);
    let direction = DIRECTION.captures(style).map(|c| c[1].to_ascii_lowercase()).or(dir.clone());
    let mode = UNICODE_BIDI
        .captures(style)
        .map(|c| c[1].to_ascii_lowercase())
        .or_else(|| (element.name() == "bdo").then(|| "isolate-override".into()))
        .or_else(|| dir.is_some().then(|| "isolate".into()))
        .or_else(|| (block && direction.is_some()).then(|| "isolate".into()));
    let rtl = direction.as_deref() == Some("rtl");
    match mode.as_deref() {
        Some("embed") => (if rtl { "\u{202B}" } else { "\u{202A}" }, "\u{202C}"),
        Some("isolate") if direction.as_deref() == Some("auto") => ("\u{2068}", "\u{2069}"),
        Some("isolate") => (if rtl { "\u{2067}" } else { "\u{2066}" }, "\u{2069}"),
        Some("bidi-override") => (if rtl { "\u{202E}" } else { "\u{202D}" }, "\u{202C}"),
        Some("isolate-override") => (if rtl { "\u{2067}\u{202E}" } else { "\u{2066}\u{202D}" }, "\u{202C}\u{2069}"),
        Some("plaintext") => ("\u{2068}", "\u{2069}"),
        _ => ("", ""),
    }
}

struct FontFace {
    family: String,
    /// `src` URLs in declared order (e.g. a WOFF2 then a TTF fallback).
    sources: Vec<String>,
    referrer: Option<String>,
}

/// Every @font-face rule in the page's inline styles and linked stylesheets.
fn font_faces(html: &str, base: Option<&str>) -> Vec<FontFace> {
    let mut sheets = vec![(html.to_owned(), base.map(str::to_owned))];
    for link in STYLESHEET.find_iter(html) {
        let Some(href) = HREF.captures(link.as_str()) else { continue };
        match sources::read(&href[1], base) {
            Ok((css, location)) => sheets.push((String::from_utf8_lossy(&css).into_owned(), location)),
            Err(error) => eprintln!("warning: stylesheet {}: {error:#}", &href[1]),
        }
    }
    let mut faces = Vec::new();
    for (css, location) in &sheets {
        for rule in FONT_FACE.captures_iter(css) {
            let Some(family) = FAMILY.captures(&rule[1]) else { continue };
            let sources: Vec<String> = SRC_URL.captures_iter(&rule[1]).map(|src| src[1].to_owned()).collect();
            if !sources.is_empty() {
                faces.push(FontFace { family: family[1].trim().to_owned(), sources, referrer: location.clone() });
            }
        }
    }
    faces
}

/// Load the first readable source of a face. `Err` carries a reason when none is readable.
fn load_face(face: &FontFace, templates: &[Template]) -> Result<Option<CipherFont>, String> {
    let mut reasons = Vec::new();
    for src in &face.sources {
        let shown: String = src.chars().take(60).collect();
        match sources::read(src, face.referrer.as_deref()) {
            Ok((bytes, _)) => match CipherFont::load(bytes, templates, &face.family) {
                Ok(font) => return Ok(font),
                Err(error) => reasons.push(format!("{shown}: {error:#}")),
            },
            Err(error) => reasons.push(format!("{shown}: {error:#}")),
        }
    }
    Err(reasons.join("; "))
}

struct Ciphers {
    families: Vec<String>,
    fonts: Vec<CipherFont>,
}

impl Ciphers {
    /// The cipher covering most of the text's private-use characters; ties go to the font the
    /// element tree applies (`scoped`).
    fn pick(&self, text: &str, scoped: Option<usize>) -> Option<usize> {
        let coverage = |i: usize| text.chars().filter(|&c| is_private_use(c) && self.fonts[i].covers(c)).count();
        let best = (0..self.fonts.len()).max_by_key(|&i| (coverage(i), Some(i) == scoped))?;
        (coverage(best) > 0).then_some(best)
    }
}

fn walk(node: NodeRef<'_, Node>, ciphers: &Ciphers, scoped: Option<usize>, out: &mut Vec<Styled>) {
    match node.value() {
        Node::Text(text) => {
            let font = ciphers.pick(text, scoped);
            style(text, font.map(|i| (i, &ciphers.fonts[i])), out);
        }
        Node::Element(element) => {
            let name = element.name();
            if SKIP.contains(&name) {
                return;
            }
            let block = BLOCK.contains(&name);
            let (open, close) = bidi_controls(element, block);
            if block {
                out.push(('\n', None));
            }
            out.extend(open.chars().map(|c| (c, None)));
            let style = element.attr("style").unwrap_or("");
            let families = element.classes().chain(FAMILY.captures_iter(style).map(|c| c.get(1).unwrap().as_str()));
            let scoped = families.fold(scoped, |current, family| {
                ciphers.families.iter().position(|f| f == family.trim()).or(current)
            });
            for child in node.children() {
                walk(child, ciphers, scoped, out);
            }
            out.extend(close.chars().map(|c| (c, None)));
            if block {
                out.push(('\n', None));
            }
        }
        Node::Document | Node::Fragment => {
            for child in node.children() {
                walk(child, ciphers, scoped, out);
            }
        }
        _ => {}
    }
}

pub fn decode_html(html: &str, base: Option<&str>, templates: &[Template]) -> Result<String> {
    let document = Html::parse_document(html);
    let mut ciphers = Ciphers { families: Vec::new(), fonts: Vec::new() };
    let mut unreadable = Vec::new();
    // Fonts (and linked stylesheets) are only fetched when there is something to decode.
    let has_private_use = document.tree.root().descendants().any(|node| match node.value() {
        Node::Text(text) => text.chars().any(is_private_use),
        _ => false,
    });
    if has_private_use {
        let mut seen = HashSet::new();
        for face in font_faces(html, base) {
            if !seen.insert(face.sources.clone()) {
                continue;
            }
            match load_face(&face, templates) {
                Ok(Some(font)) => {
                    ciphers.families.push(face.family);
                    ciphers.fonts.push(font);
                }
                Ok(None) => {}
                Err(reason) => unreadable.push(format!("{} ({reason})", face.family)),
            }
        }
    }
    let mut styled = Vec::new();
    walk(document.tree.root(), &ciphers, None, &mut styled);
    let text = render(&styled, &ciphers.fonts);
    let left = text.chars().filter(|&c| is_private_use(c)).count();
    if left > 0 {
        eprintln!("warning: {left} private-use characters left undecoded");
        for font in &unreadable {
            eprintln!("  unreadable font: {font}");
        }
    }
    let text = TRAILING_SPACE.replace_all(&text, "\n");
    Ok(format!("{}\n", BLANK_LINES.replace_all(&text, "\n\n").trim()))
}
