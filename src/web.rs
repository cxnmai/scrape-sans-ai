//! Recover text from Sans AI web embeds.
//!
//! An embed is `<style>@font-face{font-family:SansAI…;src:url(data:font/ttf;base64,…)}</style>`
//! plus an element in that family whose text is private-use code points (and perturbation
//! characters). The font's cmap maps each code point to a glyph, and the glyph's outline says
//! which character it really is.
//!
//! Nothing relies on the family name or on which elements use it: when a page has private-use
//! text, every @font-face font is tested against the templates, and each text node is decoded
//! with the confirmed cipher font that covers most of its private-use characters.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use anyhow::{Context, Result};
use ego_tree::NodeRef;
use regex::Regex;
use scraper::{Html, Node};
use ttf_parser::Face;

use crate::glyphs::{CONFIDENT, Template, identify, is_private_use, outline_cloud, unicode_cmap};
use crate::perturb::unperturb;
use crate::sources;

pub type Table = HashMap<char, char>;

static FONT_FACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)@font-face\s*\{([^}]*)\}").unwrap());
static FAMILY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)font-family\s*:\s*['"]?([^;,'"}]+)"#).unwrap());
static SRC_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)url\(\s*['"]?([^)'"]+)['"]?\s*\)"#).unwrap());
static STYLESHEET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)<link\b[^>]*\brel=['"]?stylesheet\b[^>]*>"#).unwrap());
static HREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\bhref=['"]?([^'" >]+)"#).unwrap());
static TRAILING_SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+\n").unwrap());
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

const BLOCK: &[&str] = &[
    "address", "article", "aside", "blockquote", "br", "dd", "div", "dl", "dt", "figcaption", "figure",
    "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "li", "main", "nav", "ol", "p", "pre",
    "section", "table", "tr", "ul",
];
const SKIP: &[&str] = &["head", "noscript", "script", "style", "template", "title"];

/// Map a cipher font's private-use code points to the characters their glyphs depict.
/// `None` if the font is not a Sans AI cipher (no private-use glyphs, or not template letters).
pub fn cipher_table(font: &[u8], templates: &[Template], label: &str) -> Result<Option<Table>> {
    let face = Face::parse(font, 0).with_context(|| format!("parsing {label}"))?;
    let clouds = unicode_cmap(&face)
        .into_iter()
        .filter_map(|(cp, glyph)| char::from_u32(cp).filter(|&c| is_private_use(c)).zip(outline_cloud(&face, glyph)))
        .collect::<Vec<_>>();
    let matched = identify(clouds, templates);
    if !matched.is_cipher() {
        return Ok(None);
    }
    if matched.worst > CONFIDENT {
        eprintln!("warning: {label}: weakest glyph match is {:.1} font units off", matched.worst);
    }
    Ok(Some(matched.chars))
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
fn load_face(face: &FontFace, templates: &[Template]) -> Result<Option<Table>, String> {
    let mut reasons = Vec::new();
    for src in &face.sources {
        let shown: String = src.chars().take(60).collect();
        match sources::read(src, face.referrer.as_deref()) {
            Ok((bytes, _)) => match cipher_table(&bytes, templates, &face.family) {
                Ok(table) => return Ok(table),
                Err(error) => reasons.push(format!("{shown}: {error:#}")),
            },
            Err(error) => reasons.push(format!("{shown}: {error:#}")),
        }
    }
    Err(reasons.join("; "))
}

struct Ciphers {
    families: Vec<String>,
    tables: Vec<Table>,
}

impl Ciphers {
    /// The cipher covering most of the text's private-use characters; ties go to the font the
    /// element tree applies (`scoped`).
    fn pick(&self, text: &str, scoped: Option<usize>) -> Option<usize> {
        let coverage = |i: usize| text.chars().filter(|c| is_private_use(*c) && self.tables[i].contains_key(c)).count();
        let best = (0..self.tables.len()).max_by_key(|&i| (coverage(i), Some(i) == scoped))?;
        (coverage(best) > 0).then_some(best)
    }
}

fn walk(node: NodeRef<'_, Node>, ciphers: &Ciphers, scoped: Option<usize>, out: &mut String) {
    match node.value() {
        Node::Text(text) => match ciphers.pick(text, scoped) {
            Some(i) => out.extend(text.chars().map(|c| *ciphers.tables[i].get(&c).unwrap_or(&c))),
            None => out.push_str(text),
        },
        Node::Element(element) => {
            let name = element.name();
            if SKIP.contains(&name) {
                return;
            }
            let block = BLOCK.contains(&name);
            if block {
                out.push('\n');
            }
            let style = element.attr("style").unwrap_or("");
            let families = element.classes().chain(FAMILY.captures_iter(style).map(|c| c.get(1).unwrap().as_str()));
            let scoped = families.fold(scoped, |current, family| {
                ciphers.families.iter().position(|f| f == family.trim()).or(current)
            });
            for child in node.children() {
                walk(child, ciphers, scoped, out);
            }
            if block {
                out.push('\n');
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
    let mut ciphers = Ciphers { families: Vec::new(), tables: Vec::new() };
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
                Ok(Some(table)) => {
                    ciphers.families.push(face.family);
                    ciphers.tables.push(table);
                }
                Ok(None) => {}
                Err(reason) => unreadable.push(format!("{} ({reason})", face.family)),
            }
        }
    }
    let mut text = String::new();
    walk(document.tree.root(), &ciphers, None, &mut text);
    let text = unperturb(&text);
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
