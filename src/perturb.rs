//! Undo Sans AI's text-level perturbation (social mode, and the text inside web embeds).
//!
//! The extension:
//! * inserts 1-3 zero-width characters between adjacent "simple" characters,
//! * stores runs of 2-4 characters reversed inside LRI RLO … PDF PDI so they still display
//!   in order,
//! * in social mode, swaps Latin letters for Cyrillic look-alikes.

const LRI: char = '\u{2066}';
const RLO: char = '\u{202E}';
const PDF: char = '\u{202C}';
const PDI: char = '\u{2069}';

fn is_zero_width(c: char) -> bool {
    matches!(c, '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{2063}' | '\u{034F}')
}

/// Characters the extension treats as "simple" (Latin/Cyrillic/Greek/Armenian/Cherokee
/// letters, digits, ASCII punctuation). Zero-width padding only ever sits between two of
/// them, which keeps legitimate joiners such as those inside emoji sequences intact.
fn is_simple(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c.is_ascii_punctuation()
        || matches!(c,
            '\u{00C0}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}' | '\u{0370}'..='\u{03FF}'
            | '\u{1F00}'..='\u{1FFF}' | '\u{0400}'..='\u{052F}' | '\u{0531}'..='\u{058F}'
            | '\u{13A0}'..='\u{13FF}')
}

fn is_cyrillic(c: char) -> bool {
    ('\u{0400}'..='\u{052F}').contains(&c)
}

/// Latin letter for a Cyrillic look-alike the extension substitutes in social mode.
fn homoglyph(c: char) -> Option<char> {
    Some(match c {
        'а' => 'a', 'с' => 'c', 'е' => 'e', 'і' => 'i', 'ј' => 'j', 'о' => 'o', 'р' => 'p',
        'ѕ' => 's', 'х' => 'x', 'у' => 'y', 'А' => 'A', 'В' => 'B', 'С' => 'C', 'Е' => 'E',
        'Н' => 'H', 'І' => 'I', 'Ј' => 'J', 'М' => 'M', 'О' => 'O', 'Р' => 'P', 'Ѕ' => 'S',
        'Т' => 'T', 'Ѵ' => 'V', 'Х' => 'X',
        _ => return None,
    })
}

/// Re-reverse RLO … PDF runs. Platforms sometimes drop the isolates but keep the override,
/// so LRI and PDI are optional.
fn unwind_reversed_runs(text: &str) -> Vec<char> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let end = (chars[i] == RLO).then(|| chars[i + 1..].iter().position(|&c| c == PDF)).flatten();
        let Some(length) = end else {
            out.push(chars[i]);
            i += 1;
            continue;
        };
        if out.last() == Some(&LRI) {
            out.pop();
        }
        out.extend(chars[i + 1..i + 1 + length].iter().rev().filter(|&&c| !is_zero_width(c)));
        i += length + 2;
        if chars.get(i) == Some(&PDI) {
            i += 1;
        }
    }
    out
}

fn strip_padding(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if !is_zero_width(chars[i]) {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let end = i + chars[i..].iter().take_while(|&&c| is_zero_width(c)).count();
        let padded = out.last().is_some_and(|&c| is_simple(c)) && chars.get(end).is_some_and(|&c| is_simple(c));
        if !padded {
            out.extend_from_slice(&chars[i..end]);
        }
        i = end;
    }
    out
}

fn latinize(chars: Vec<char>) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut word: Vec<char> = Vec::new();
    let flush = |word: &mut Vec<char>, out: &mut String| {
        let latin: Vec<char> = word.iter().map(|&c| homoglyph(c).unwrap_or(c)).collect();
        // Any Cyrillic letter outside the look-alike set means the word is genuinely Cyrillic.
        let source = if latin.iter().any(|&c| is_cyrillic(c)) { &*word } else { &latin };
        out.extend(source);
        word.clear();
    };
    for c in chars {
        if c.is_alphabetic() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

pub fn unperturb(text: &str) -> String {
    latinize(strip_padding(&unwind_reversed_runs(text)))
}
