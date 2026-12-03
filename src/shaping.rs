//! Cipher fonts read the way a browser draws them: text is shaped with the font itself, so
//! substitutions, ligatures or reordering in its GSUB/GPOS tables take effect, and each glyph
//! that comes out is recognised by its outline rather than looked up by code point.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use rustybuzz::{Direction, UnicodeBuffer};
use ttf_parser::{Face, GlyphId};

use crate::glyphs::{Template, identify, identify_in, is_private_use, outline_cloud, unicode_cmap};

pub struct CipherFont {
    data: Vec<u8>,
    covered: HashSet<char>,
    /// Recognised glyphs.
    glyphs: HashMap<u16, char>,
    /// Glyphs with an outline, recognised or not.
    inked: HashSet<u16>,
}

impl CipherFont {
    /// `None` if the font is not a Sans AI cipher: it must map private-use code points, and
    /// nearly all of those glyphs must be template letters.
    pub fn load(data: Vec<u8>, templates: &[Template], label: &str) -> Result<Option<Self>> {
        let face = Face::parse(&data, 0).with_context(|| format!("parsing {label}"))?;
        let cmap = unicode_cmap(&face);
        let reachable: HashSet<u16> =
            cmap.iter().filter(|(cp, _)| char::from_u32(**cp).is_some_and(is_private_use)).map(|(_, g)| g.0).collect();
        if reachable.is_empty() {
            return Ok(None);
        }
        // .notdef (glyph 0) is never drawn on purpose.
        let (direct, indirect): (Vec<_>, Vec<_>) = (1..face.number_of_glyphs())
            .filter_map(|gid| Some((gid, outline_cloud(&face, GlyphId(gid))?)))
            .partition(|(gid, _)| reachable.contains(gid));
        let inked = direct.iter().chain(&indirect).map(|(gid, _)| *gid).collect();
        let matched = identify(direct, templates);
        if !matched.is_cipher() {
            return Ok(None);
        }
        if matched.unmatched > 0 {
            eprintln!("warning: {label}: {} glyphs match no template letter", matched.unmatched);
        }
        // Glyphs reachable only through substitutions are recognised against the same template.
        let mut glyphs = matched.chars;
        glyphs.extend(identify_in(indirect, &templates[matched.template]));
        let covered = cmap.keys().filter_map(|&cp| char::from_u32(cp)).collect();
        Ok(Some(CipherFont { data, covered, glyphs, inked }))
    }

    /// Whether the font draws `c` (otherwise a browser falls back to another font).
    pub fn covers(&self, c: char) -> bool {
        self.covered.contains(&c)
    }

    /// Append what shaping `text` draws, left to right by where each glyph lands (pen
    /// position plus GPOS offset). Inked glyphs become their template letter (U+FFFD if
    /// unrecognised); blank glyphs that advance become spaces, and zero-width ones vanish.
    pub fn shape(&self, text: &str, rtl: bool, out: &mut String) {
        let face = rustybuzz::Face::from_slice(&self.data, 0).expect("font parsed when loaded");
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.set_direction(if rtl { Direction::RightToLeft } else { Direction::LeftToRight });
        let shaped = rustybuzz::shape(&face, &[], buffer);
        let mut pen = 0;
        let mut drawn = Vec::with_capacity(shaped.len());
        for (info, position) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            let gid = info.glyph_id as u16;
            let x = pen + position.x_offset;
            pen += position.x_advance;
            match self.glyphs.get(&gid) {
                Some(&c) => drawn.push((x, c)),
                None if self.inked.contains(&gid) => drawn.push((x, '\u{FFFD}')),
                None if position.x_advance > 0 => drawn.push((x, ' ')),
                None => {}
            }
        }
        drawn.sort_by_key(|&(x, _)| x);
        out.extend(drawn.into_iter().map(|(_, c)| c));
    }
}
