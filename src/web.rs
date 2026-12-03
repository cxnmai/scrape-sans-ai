//! Recover text from Sans AI web embeds.
//!
//! An embed is `<style>@font-face{font-family:SansAI…;src:url(data:font/ttf;base64,…)}</style>`
//! plus an element in that family whose text is private-use code points (and perturbation
//! characters). The font's cmap maps each code point to a glyph, and the glyph's outline says
//! which character it really is.

use std::collections::HashMap;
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
static CIPHER_FAMILY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^SansAI[a-zA-Z0-9]+$").unwrap());
static TRAILING_SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+\n").unwrap());
static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

const BLOCK: &[&str] = &[
    "address", "article", "aside", "blockquote", "br", "dd", "div", "dl", "dt", "figcaption", "figure",
    "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "li", "main", "nav", "ol", "p", "pre",
    "section", "table", "tr", "ul",
];
const SKIP: &[&str] = &["head", "noscript", "script", "style", "template", "title"];

/// Map the font's private-use code points to the characters their glyphs depict.
pub fn cipher_table(font: &[u8], templates: &[Template], label: &str) -> Result<Table> {
    let face = Face::parse(font, 0).with_context(|| format!("parsing {label}"))?;
    let clouds = unicode_cmap(&face)
        .into_iter()
        .filter_map(|(cp, glyph)| char::from_u32(cp).filter(|&c| is_private_use(c)).zip(outline_cloud(&face, glyph)))
        .collect::<Vec<_>>();
    if clouds.is_empty() {
        return Ok(Table::new());
    }
    let matched = identify(clouds, templates);
    if matched.worst > CONFIDENT {
        eprintln!("warning: {label}: weakest glyph match is {:.1} font units off", matched.worst);
    }
    Ok(matched.chars)
}

/// (family, font location, referring document) for each Sans AI @font-face rule.
fn font_faces(html: &str, base: Option<&str>) -> Vec<(String, String, Option<String>)> {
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
            let (Some(family), Some(src)) = (FAMILY.captures(&rule[1]), SRC_URL.captures(&rule[1])) else {
                continue;
            };
            let family = family[1].trim();
            if CIPHER_FAMILY.is_match(family) {
                faces.push((family.to_owned(), src[1].to_owned(), location.clone()));
            }
        }
    }
    faces
}

fn translate(text: &str, table: Option<&Table>) -> String {
    match table {
        Some(table) => text.chars().map(|c| *table.get(&c).unwrap_or(&c)).collect(),
        None => text.to_owned(),
    }
}

fn walk<'a>(node: NodeRef<'_, Node>, tables: &'a HashMap<String, Table>, table: Option<&'a Table>, out: &mut String) {
    match node.value() {
        Node::Text(text) => out.push_str(&translate(text, table)),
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
            let table = families.fold(table, |current, family| tables.get(family.trim()).or(current));
            for child in node.children() {
                walk(child, tables, table, out);
            }
            if block {
                out.push('\n');
            }
        }
        Node::Document | Node::Fragment => {
            for child in node.children() {
                walk(child, tables, table, out);
            }
        }
        _ => {}
    }
}

pub fn decode_html(html: &str, base: Option<&str>, templates: &[Template]) -> Result<String> {
    let mut tables: HashMap<String, Table> = HashMap::new();
    for (family, src, referrer) in font_faces(html, base) {
        if tables.contains_key(&family) {
            continue;
        }
        match sources::read(&src, referrer.as_deref()) {
            Ok((font, _)) => {
                let table = cipher_table(&font, templates, &family)?;
                tables.insert(family, table);
            }
            Err(error) => {
                let shown: String = src.chars().take(80).collect();
                eprintln!("warning: {family}: cannot load font {shown}: {error:#}");
            }
        }
    }
    if tables.is_empty() {
        eprintln!("warning: no Sans AI fonts found; only undoing text perturbation");
    }
    // With a single cipher font its code points are unambiguous, so apply it everywhere.
    let root = if tables.len() == 1 { tables.values().next() } else { None };
    let mut text = String::new();
    walk(Html::parse_document(html).tree.root(), &tables, root, &mut text);
    let text = unperturb(&text);
    let text = TRAILING_SPACE.replace_all(&text, "\n");
    Ok(format!("{}\n", BLANK_LINES.replace_all(&text, "\n\n").trim()))
}
