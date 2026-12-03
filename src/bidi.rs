//! Put styled text in the order a reader sees it.
//!
//! Text is laid out like a browser would: the Unicode Bidirectional Algorithm orders it
//! (whatever mix of embeddings, overrides, isolates or marks it uses), and runs in a cipher
//! font are shaped with that font.
//!
//! Genuinely right-to-left text (Hebrew, Arabic, … drawn by ordinary fonts) is already stored
//! in reading order, so for ordering purposes its letters count as left-to-right: only the
//! reordering the text's controls ask for takes effect.

use std::borrow::Cow;
use std::ops::Range;

use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};
use unicode_segmentation::UnicodeSegmentation;

use crate::perturb;
use crate::shaping::CipherFont;

/// A character and the cipher font (index into the font list) drawing it, if any.
pub type Styled = (char, Option<usize>);

/// Append `text` drawn in `font` where the font covers it. As in a browser, fonts are chosen
/// per grapheme cluster by its base character, so e.g. a joiner inside an emoji sequence
/// stays with the emoji even if the cipher font maps joiners.
pub fn style(text: &str, font: Option<(usize, &CipherFont)>, out: &mut Vec<Styled>) {
    for grapheme in text.graphemes(true) {
        let base = grapheme.chars().next().expect("graphemes are non-empty");
        let drawn = font.filter(|(_, f)| f.covers(base)).map(|(index, _)| index);
        out.extend(grapheme.chars().map(|c| (c, drawn)));
    }
}

fn is_bidi_control(c: char) -> bool {
    use BidiClass::*;
    matches!(bidi_class(c), LRE | RLE | LRO | RLO | PDF | LRI | RLI | FSI | PDI)
        || matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}')
}

/// Brackets swap shape when drawn right to left.
fn mirrored(grapheme: &str) -> Cow<'_, str> {
    let swapped = match grapheme {
        "(" => ")", ")" => "(", "[" => "]", "]" => "[", "{" => "}", "}" => "{", "<" => ">", ">" => "<",
        "«" => "»", "»" => "«", "‹" => "›", "›" => "‹",
        _ => return Cow::Borrowed(grapheme),
    };
    Cow::Borrowed(swapped)
}

/// A stand-in of the same UTF-8 length for ordering: letters of right-to-left scripts become
/// a left-to-right letter, Arabic numbers become European ones. Marks (RLM, ALM) are controls
/// and keep their effect.
fn ordering_stand_in(c: char) -> char {
    if is_bidi_control(c) {
        return c;
    }
    match (bidi_class(c), c.len_utf8()) {
        (BidiClass::R | BidiClass::AL, 2) => 'é',
        (BidiClass::R | BidiClass::AL, 3) => 'ḁ',
        (BidiClass::R | BidiClass::AL, 4) => '\u{10400}',
        (BidiClass::AN, 2) => '²',
        (BidiClass::AN, 3) => '⁰',
        _ => c,
    }
}

/// Lay out styled text and return what a reader reads, with perturbation residue removed.
pub fn render(styled: &[Styled], fonts: &[CipherFont]) -> String {
    let text: String = styled.iter().map(|&(c, _)| c).collect();
    let ordering: String =
        styled.iter().map(|&(c, font)| if font.is_some() { c } else { ordering_stand_in(c) }).collect();
    let font_at: Vec<Option<usize>> =
        styled.iter().flat_map(|&(c, font)| std::iter::repeat_n(font, c.len_utf8())).collect();
    let info = BidiInfo::new(&ordering, Some(Level::ltr()));
    let mut out = String::with_capacity(text.len());
    for paragraph in &info.paragraphs {
        let (levels, runs) = info.visual_runs(paragraph, paragraph.range.clone());
        for run in runs {
            let rtl = levels[run.start].is_rtl();
            // Split the run where the drawing font changes.
            let mut pieces: Vec<(Option<usize>, Range<usize>)> = Vec::new();
            for (offset, c) in text[run.clone()].char_indices() {
                let (at, font) = (run.start + offset, font_at[run.start + offset]);
                match pieces.last_mut() {
                    Some((current, range)) if *current == font => range.end = at + c.len_utf8(),
                    _ => pieces.push((font, at..at + c.len_utf8())),
                }
            }
            if rtl {
                pieces.reverse();
            }
            for (font, range) in pieces {
                let piece = &text[range];
                match font {
                    Some(index) => fonts[index].shape(piece, rtl, &mut out),
                    None if rtl => piece.graphemes(true).rev().for_each(|g| out.push_str(&mirrored(g))),
                    None => out.push_str(piece),
                }
            }
        }
    }
    out.retain(|c| !is_bidi_control(c));
    perturb::clean(&out)
}
