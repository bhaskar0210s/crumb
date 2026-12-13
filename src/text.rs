//! Small UTF-8 helpers and the one-line rendering of a history entry. Text is kept as UTF-8 bytes
//! on disk and in memory, and as Unicode scalar values (UTF-32) while it is searched or laid out
//! in a row.

use alloc::string::String;
use alloc::vec::Vec;

/// Decodes UTF-8 without ever failing: each malformed byte becomes U+FFFD.
pub fn decode_utf8(s: &[u8], max_chars: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(s.len().min(max_chars));
    let n = s.len();
    let mut i = 0;
    while i < n && out.len() < max_chars {
        let c = s[i];
        if c < 0x80 {
            out.push(c as u32);
            i += 1;
            continue;
        }
        let (mut cp, length) = if c & 0xE0 == 0xC0 {
            ((c & 0x1F) as u32, 2)
        } else if c & 0xF0 == 0xE0 {
            ((c & 0x0F) as u32, 3)
        } else if c & 0xF8 == 0xF0 {
            ((c & 0x07) as u32, 4)
        } else {
            out.push(0xFFFD);
            i += 1;
            continue;
        };
        let mut ok = n - i >= length;
        let mut k = 1;
        while ok && k < length {
            ok = s[i + k] & 0xC0 == 0x80;
            cp = cp << 6 | (s[i + k] & 0x3F) as u32;
            k += 1;
        }
        let overlong = (length == 2 && cp < 0x80) || (length == 3 && cp < 0x800) || (length == 4 && cp < 0x10000);
        if !ok || overlong || cp > 0x10FFFF || (0xD800..=0xDFFF).contains(&cp) {
            out.push(0xFFFD);
            i += 1;
            continue;
        }
        out.push(cp);
        i += length;
    }
    out
}

/// Decodes all of `s`.
pub fn decode(s: &[u8]) -> Vec<u32> {
    decode_utf8(s, usize::MAX)
}

pub fn append_utf8(out: &mut Vec<u8>, c: u32) {
    if c < 0x80 {
        out.push(c as u8);
    } else if c < 0x800 {
        out.push((0xC0 | c >> 6) as u8);
        out.push((0x80 | c & 0x3F) as u8);
    } else if c < 0x10000 {
        out.push((0xE0 | c >> 12) as u8);
        out.push((0x80 | c >> 6 & 0x3F) as u8);
        out.push((0x80 | c & 0x3F) as u8);
    } else {
        out.push((0xF0 | c >> 18) as u8);
        out.push((0x80 | c >> 12 & 0x3F) as u8);
        out.push((0x80 | c >> 6 & 0x3F) as u8);
        out.push((0x80 | c & 0x3F) as u8);
    }
}

/// The length of the longest prefix of `s` that fits in `max_bytes` without splitting a character.
pub fn utf8_prefix_len(s: &[u8], max_bytes: usize) -> usize {
    if s.len() <= max_bytes {
        return s.len();
    }
    let mut n = max_bytes;
    while n > 0 && s[n] & 0xC0 == 0x80 {
        n -= 1;
    }
    n
}

pub fn utf8_prefix(s: &[u8], max_bytes: usize) -> &[u8] {
    &s[..utf8_prefix_len(s, max_bytes)]
}

/// Base letters for U+00C0…U+00FF; "*" keeps × and ÷ as they are.
const LATIN_BASE: &[u8; 64] = b"aaaaaaaceeeeiiiidnooooo*ouuuuytsaaaaaaaceeeeiiiidnooooo*ouuuuyty";

/// Folds case (Latin, Greek, Cyrillic) and Latin-1 accents, so a search for "e" finds "É".
pub fn fold(c: u32) -> u32 {
    if c < 0x80 {
        return if (0x41..=0x5A).contains(&c) { c + 32 } else { c };
    }
    if (0xC0..=0xFF).contains(&c) {
        let base = LATIN_BASE[(c - 0xC0) as usize];
        return if base == b'*' { c } else { base as u32 };
    }
    if (0x391..=0x3A9).contains(&c) {
        return c + 32; // Greek capitals
    }
    if (0x410..=0x42F).contains(&c) {
        return c + 32; // Cyrillic capitals
    }
    if (0x400..=0x40F).contains(&c) {
        return c + 80; // Cyrillic Ѐ…Џ
    }
    c
}

/// A list row: the text with line breaks, tabs and spaces at either end made visible, plus the
/// UTF-16 ranges (offset, length) of the characters a search matched.
#[derive(Default)]
pub struct Line {
    pub text: String,
    pub bold: Vec<(usize, usize)>,
}

/// `matches` are ascending indices into `text`. When the first match lies far from the start, the
/// line starts just before it (after an ellipsis) so it stays visible.
pub fn make_line(text: &[u32], matches: &[u32], max_chars: usize) -> Line {
    let mut line = Line::default();
    let mut start = 0usize;
    if let Some(&first) = matches.first() {
        if first > 40 {
            start = first as usize - 12;
        }
    }

    // Spaces at either end would be invisible, so they are drawn as dots.
    let mut lead = 0;
    if start == 0 {
        while lead < text.len() && text[lead] == 0x20 {
            lead += 1;
        }
    }
    let mut trail = text.len();
    while trail > lead && text[trail - 1] == 0x20 {
        trail -= 1;
    }

    let mut utf16 = 0usize;
    let mut emit = |line: &mut Line, c: u32, bold: bool| {
        line.text.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
        let units = if c > 0xFFFF { 2 } else { 1 };
        if bold {
            match line.bold.last_mut() {
                Some(last) if last.0 + last.1 == utf16 => last.1 += units,
                _ => line.bold.push((utf16, units)),
            }
        }
        utf16 += units;
    };

    if start > 0 {
        emit(&mut line, 0x2026, false); // …
    }
    let mut m = 0;
    while m < matches.len() && (matches[m] as usize) < start {
        m += 1;
    }
    let mut shown = 0;
    let mut carry = false; // a match on the \r of \r\n lands on the ⏎ drawn for the pair
    let mut i = start;
    while i < text.len() && shown < max_chars {
        let index = i;
        i += 1;
        let mut hit = carry;
        carry = false;
        if m < matches.len() && matches[m] as usize == index {
            hit = true;
            m += 1;
        }
        let mut c = text[index];
        if c == 0x0D && index + 1 < text.len() && text[index + 1] == 0x0A {
            carry = hit;
            continue;
        }
        if c == 0x0A || c == 0x0D || c == 0x2028 || c == 0x2029 {
            c = 0x23CE; // ⏎
        } else if c == 0x09 {
            c = 0x21E5; // ⇥
        } else if c == 0x20 && (index < lead || index >= trail) {
            c = 0xB7; // ·
        } else if c < 0x20 || c == 0x7F {
            continue;
        }
        emit(&mut line, c, hit);
        shown += 1;
    }
    line
}
