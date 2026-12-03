//! Recover text from PDFs produced by the Sans AI extension.
//!
//! Those PDFs draw every glyph with its own text matrix, in shuffled order, through a subset
//! cipher font whose ToUnicode map points at random private-use code points, and overlay
//! invisible (render mode 3) decoy glyphs. Text is rebuilt from the visible glyphs'
//! positions, and each glyph id is identified by its outline.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result};
use lopdf::{Dictionary, Document, Encoding, Object};
use ttf_parser::{Face, GlyphId};

use crate::glyphs::{CONFIDENT, Template, identify, is_private_use, outline_cloud};

type Matrix = [f64; 6];
const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `a × b` in PDF's row-vector convention.
fn mul(a: Matrix, b: Matrix) -> Matrix {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn translate(tx: f64, ty: f64) -> Matrix {
    [1.0, 0.0, 0.0, 1.0, tx, ty]
}

fn num(object: &Object) -> f64 {
    object.as_float().map_or(0.0, f64::from)
}

fn deref<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    doc.dereference(object).ok().map(|(_, object)| object)
}

fn get<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    dict.get_deref(key, doc).ok()
}

struct Font<'a> {
    name: String,
    /// Type0 fonts with Identity encodings use two-byte codes.
    two_byte: bool,
    widths: HashMap<u32, f64>,
    default_width: f64,
    encoding: Option<Encoding<'a>>,
    /// Embedded TrueType program (Type0/CIDFontType2 only).
    program: Option<Vec<u8>>,
    /// CIDToGIDMap stream bytes; `None` means identity.
    cid_to_gid: Option<Vec<u8>>,
}

impl<'a> Font<'a> {
    fn load(doc: &'a Document, dict: &'a Dictionary) -> Self {
        let name = get(doc, dict, b"BaseFont")
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .unwrap_or_default();
        let encoding = dict.get_font_encoding(doc).ok();
        let mut font = Font {
            name,
            two_byte: false,
            widths: HashMap::new(),
            default_width: 500.0,
            encoding,
            program: None,
            cid_to_gid: None,
        };
        if get(doc, dict, b"Subtype").and_then(|o| o.as_name().ok()) == Some(b"Type0") {
            font.two_byte = true;
            font.default_width = 1000.0;
            let descendant = get(doc, dict, b"DescendantFonts")
                .and_then(|o| o.as_array().ok())
                .and_then(|a| a.first())
                .and_then(|o| deref(doc, o))
                .and_then(|o| o.as_dict().ok());
            if let Some(descendant) = descendant {
                font.load_cid_font(doc, descendant);
            }
        } else {
            let first = get(doc, dict, b"FirstChar").map_or(0.0, num) as u32;
            if let Some(widths) = get(doc, dict, b"Widths").and_then(|o| o.as_array().ok()) {
                font.widths = widths.iter().enumerate().map(|(i, w)| (first + i as u32, num(w))).collect();
            } else if font.name.contains("Courier") {
                font.default_width = 600.0;
            }
        }
        font
    }

    fn load_cid_font(&mut self, doc: &Document, descendant: &Dictionary) {
        if let Some(dw) = get(doc, descendant, b"DW") {
            self.default_width = num(dw);
        }
        if let Some(w) = get(doc, descendant, b"W").and_then(|o| o.as_array().ok()) {
            let mut i = 0;
            while i + 1 < w.len() {
                let first = num(&w[i]) as u32;
                match deref(doc, &w[i + 1]) {
                    Some(Object::Array(list)) => {
                        self.widths.extend(list.iter().enumerate().map(|(k, v)| (first + k as u32, num(v))));
                        i += 2;
                    }
                    _ if i + 2 < w.len() => {
                        let (last, width) = (num(&w[i + 1]) as u32, num(&w[i + 2]));
                        self.widths.extend((first..=last).map(|cid| (cid, width)));
                        i += 3;
                    }
                    _ => break,
                }
            }
        }
        if let Some(Object::Stream(map)) = get(doc, descendant, b"CIDToGIDMap") {
            self.cid_to_gid = map.decompressed_content().ok();
        }
        let file = get(doc, descendant, b"FontDescriptor")
            .and_then(|o| o.as_dict().ok())
            .and_then(|d| get(doc, d, b"FontFile2"))
            .and_then(|o| o.as_stream().ok());
        self.program = file.and_then(|s| s.decompressed_content().ok());
    }

    fn width(&self, code: u32) -> f64 {
        *self.widths.get(&code).unwrap_or(&self.default_width)
    }

    fn gid(&self, code: u32) -> u16 {
        match &self.cid_to_gid {
            Some(map) => map
                .get(code as usize * 2..code as usize * 2 + 2)
                .map_or(0, |b| u16::from_be_bytes([b[0], b[1]])),
            None => code as u16,
        }
    }

    fn text(&self, bytes: &[u8]) -> String {
        match &self.encoding {
            Some(encoding) => encoding.bytes_to_string(bytes).unwrap_or_else(|_| "\u{FFFD}".into()),
            None => bytes.iter().map(|&b| b as char).collect(),
        }
    }
}

struct RawGlyph {
    font: usize,
    gid: u16,
    text: String,
    visible: bool,
    direction: (f64, f64),
    origin: (f64, f64),
    advance: f64,
    size: f64,
}

#[derive(Clone)]
struct TextState {
    ctm: Matrix,
    font: Option<usize>,
    size: f64,
    char_spacing: f64,
    word_spacing: f64,
    scale: f64,
    leading: f64,
    rise: f64,
    mode: i64,
}

struct Interpreter<'f, 'a> {
    fonts: &'f [Font<'a>],
    resources: HashMap<Vec<u8>, usize>,
    state: TextState,
    saved: Vec<TextState>,
    tm: Matrix,
    tlm: Matrix,
    glyphs: Vec<RawGlyph>,
}

impl Interpreter<'_, '_> {
    fn next_line(&mut self, tx: f64, ty: f64) {
        self.tlm = mul(translate(tx, ty), self.tlm);
        self.tm = self.tlm;
    }

    fn show(&mut self, bytes: &[u8]) {
        let Some(index) = self.state.font else { return };
        let font = &self.fonts[index];
        let s = &self.state;
        let step = if font.two_byte { 2 } else { 1 };
        for chunk in bytes.chunks(step) {
            let code = chunk.iter().fold(0u32, |acc, &b| acc << 8 | b as u32);
            let user = mul(self.tm, s.ctm);
            let trm = mul([s.size * s.scale, 0.0, 0.0, s.size, 0.0, s.rise], user);
            let along = trm[0].hypot(trm[1]);
            let word = if step == 1 && code == 32 { s.word_spacing } else { 0.0 };
            let tx = (font.width(code) / 1000.0 * s.size + s.char_spacing + word) * s.scale;
            if along > 0.0 {
                self.glyphs.push(RawGlyph {
                    font: index,
                    gid: font.gid(code),
                    text: font.text(chunk),
                    visible: !matches!(s.mode, 3 | 7),
                    direction: (trm[0] / along, trm[1] / along),
                    origin: (trm[4], trm[5]),
                    advance: tx * user[0].hypot(user[1]),
                    size: trm[2].hypot(trm[3]),
                });
            }
            self.tm = mul(translate(tx, 0.0), self.tm);
        }
    }

    fn run(&mut self, operations: &[lopdf::content::Operation]) {
        for op in operations {
            let args = &op.operands;
            let arg = |i: usize| args.get(i).map_or(0.0, num);
            match op.operator.as_str() {
                "q" => self.saved.push(self.state.clone()),
                "Q" => self.state = self.saved.pop().unwrap_or_else(|| self.state.clone()),
                "cm" if args.len() == 6 => {
                    let m = [arg(0), arg(1), arg(2), arg(3), arg(4), arg(5)];
                    self.state.ctm = mul(m, self.state.ctm);
                }
                "BT" => (self.tm, self.tlm) = (IDENTITY, IDENTITY),
                "Tf" => {
                    let name = args.first().and_then(|o| o.as_name().ok()).unwrap_or_default();
                    self.state.font = self.resources.get(name).copied();
                    self.state.size = arg(1);
                }
                "Tc" => self.state.char_spacing = arg(0),
                "Tw" => self.state.word_spacing = arg(0),
                "Tz" => self.state.scale = arg(0) / 100.0,
                "TL" => self.state.leading = arg(0),
                "Ts" => self.state.rise = arg(0),
                "Tr" => self.state.mode = arg(0) as i64,
                "Td" => self.next_line(arg(0), arg(1)),
                "TD" => {
                    self.state.leading = -arg(1);
                    self.next_line(arg(0), arg(1));
                }
                "Tm" if args.len() == 6 => {
                    self.tlm = [arg(0), arg(1), arg(2), arg(3), arg(4), arg(5)];
                    self.tm = self.tlm;
                }
                "T*" => self.next_line(0.0, -self.state.leading),
                "Tj" | "'" | "\"" => {
                    if op.operator == "\"" {
                        self.state.word_spacing = arg(0);
                        self.state.char_spacing = arg(1);
                    }
                    if op.operator != "Tj" {
                        self.next_line(0.0, -self.state.leading);
                    }
                    if let Some(bytes) = args.last().and_then(|o| o.as_str().ok()) {
                        self.show(bytes);
                    }
                }
                "TJ" => {
                    for item in args.first().and_then(|o| o.as_array().ok()).into_iter().flatten() {
                        match item.as_str() {
                            Ok(bytes) => self.show(bytes),
                            Err(_) => {
                                let s = &self.state;
                                let tx = -num(item) / 1000.0 * s.size * s.scale;
                                self.tm = mul(translate(tx, 0.0), self.tm);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

struct Glyph {
    u: f64,
    v: f64,
    advance: f64,
    size: f64,
    text: String,
}

fn layout(mut glyphs: Vec<Glyph>) -> String {
    glyphs.sort_by(|a, b| a.v.total_cmp(&b.v).then(a.u.total_cmp(&b.u)));
    let mut lines: Vec<Vec<Glyph>> = Vec::new();
    for glyph in glyphs {
        match lines.last_mut() {
            Some(line) if glyph.v - line[0].v < 0.4 * glyph.size => line.push(glyph),
            _ => lines.push(vec![glyph]),
        }
    }
    let baselines: Vec<f64> = lines.iter().map(|line| line[0].v).collect();
    let mut spacing: Vec<f64> = baselines.windows(2).map(|w| w[1] - w[0]).collect();
    spacing.sort_by(f64::total_cmp);
    let paragraph_gap = spacing.get(spacing.len() / 2).map_or(0.0, |median| 1.5 * median);
    let mut out = Vec::new();
    for (index, line) in lines.iter_mut().enumerate() {
        if index > 0 && baselines[index] - baselines[index - 1] > paragraph_gap {
            out.push(String::new());
        }
        line.sort_by(|a, b| a.u.total_cmp(&b.u));
        let mut text = line[0].text.clone();
        for pair in line.windows(2) {
            let (prev, glyph) = (&pair[0], &pair[1]);
            if glyph.u - (prev.u + prev.advance) > 0.25 * prev.advance {
                text.push(' ');
            }
            text.push_str(&glyph.text);
        }
        out.push(text);
    }
    out.join("\n")
}

pub fn decode_pdf(data: &[u8], templates: &[Template]) -> Result<String> {
    let doc = Document::load_mem(data).context("parsing PDF")?;
    let mut fonts: Vec<Font> = Vec::new();
    let mut font_ids: HashMap<*const Dictionary, usize> = HashMap::new();
    let mut pages = Vec::new();
    for page_id in doc.get_pages().into_values() {
        let mut resources = HashMap::new();
        for (name, dict) in doc.get_page_fonts(page_id).unwrap_or_default() {
            let index = *font_ids.entry(dict as *const Dictionary).or_insert_with(|| {
                fonts.push(Font::load(&doc, dict));
                fonts.len() - 1
            });
            resources.insert(name, index);
        }
        let content = doc.get_and_decode_page_content(page_id).context("decoding page content")?;
        let mut interpreter = Interpreter {
            fonts: &fonts,
            resources,
            state: TextState {
                ctm: IDENTITY,
                font: None,
                size: 0.0,
                char_spacing: 0.0,
                word_spacing: 0.0,
                scale: 1.0,
                leading: 0.0,
                rise: 0.0,
                mode: 0,
            },
            saved: Vec::new(),
            tm: IDENTITY,
            tlm: IDENTITY,
            glyphs: Vec::new(),
        };
        interpreter.run(&content.operations);
        pages.push(interpreter.glyphs);
    }

    // Candidate ciphers: Sans AI fonts, or fonts whose ToUnicode points into the private-use area.
    // A candidate is confirmed only if its glyphs really are template letters.
    let mut cipher_gids: HashMap<usize, BTreeSet<u16>> = HashMap::new();
    for glyph in pages.iter().flatten() {
        let font = &fonts[glyph.font];
        if font.program.is_some() && (font.name.contains("SansAI") || glyph.text.chars().any(is_private_use)) {
            cipher_gids.entry(glyph.font).or_default().insert(glyph.gid);
        }
    }
    let mut maps: HashMap<usize, HashMap<u16, char>> = HashMap::new();
    for (index, gids) in cipher_gids {
        let font = &fonts[index];
        let program = font.program.as_deref().unwrap_or_default();
        let face = match Face::parse(program, 0) {
            Ok(face) => face,
            Err(error) => {
                eprintln!("warning: {}: cannot parse embedded font: {error}", font.name);
                continue;
            }
        };
        let clouds = gids.into_iter().filter_map(|gid| Some((gid, outline_cloud(&face, GlyphId(gid))?))).collect();
        let matched = identify(clouds, templates);
        if !matched.is_cipher() {
            continue;
        }
        if matched.worst > CONFIDENT {
            eprintln!("warning: {}: weakest glyph match is {:.1} font units off", font.name, matched.worst);
        }
        maps.insert(index, matched.chars);
    }

    let mut out = Vec::new();
    for raw in pages {
        let mut by_direction: Vec<((i64, i64), Vec<Glyph>)> = Vec::new();
        for glyph in raw.into_iter().filter(|g| g.visible) {
            let text = match maps.get(&glyph.font) {
                Some(map) => match map.get(&glyph.gid) {
                    Some(c) => c.to_string(),
                    None => continue,
                },
                None => glyph.text,
            };
            if text.trim().is_empty() {
                continue;
            }
            let (cos, sin) = glyph.direction;
            let (x, y) = glyph.origin;
            let key = ((cos * 1000.0).round() as i64, (sin * 1000.0).round() as i64);
            let group = match by_direction.iter().position(|(k, _)| *k == key) {
                Some(i) => &mut by_direction[i].1,
                None => {
                    by_direction.push((key, Vec::new()));
                    &mut by_direction.last_mut().unwrap().1
                }
            };
            // `v` grows down the page across the writing direction (PDF y points up).
            group.push(Glyph { u: x * cos + y * sin, v: x * sin - y * cos, advance: glyph.advance, size: glyph.size, text });
        }
        let blocks: Vec<String> = by_direction.into_iter().map(|(_, glyphs)| layout(glyphs)).collect();
        out.push(blocks.join("\n\n"));
    }
    Ok(out.join("\n\n") + "\n")
}
