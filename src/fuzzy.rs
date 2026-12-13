//! Fuzzy search: every space-separated term must appear in order (not necessarily adjacent) within
//! a short stretch of the text. Matches score higher when they are consecutive, start words, or
//! come early.

use alloc::vec;
use alloc::vec::Vec;

use crate::text::{decode, fold};

/// Text prepared once and searched on every keystroke.
pub struct Haystack {
    folded: Vec<u32>, // fold() of each character
    kind: Vec<u8>,    // character class of each original character
}

const SPACE: u8 = 0;
const DELIMITER: u8 = 1;
const LOWER: u8 = 2;
const UPPER: u8 = 3;
const DIGIT: u8 = 4;
const OTHER: u8 = 5;

fn classify(c: u32) -> u8 {
    match c {
        0x20 | 0x09 | 0x0A | 0x0D | 0xA0 | 0x3000 | 0x2028 | 0x2029 => SPACE,
        0x61..=0x7A => LOWER,
        0x41..=0x5A => UPPER,
        0x30..=0x39 => DIGIT,
        0..=0x7F => DELIMITER,
        0xC0..=0xDE if c != 0xD7 => UPPER,
        0xDF..=0xFF if c != 0xF7 => LOWER,
        _ => OTHER,
    }
}

// Scores follow the spirit of fzf: a point value per matched character, bonuses where a match
// starts a word, and penalties for gaps.
const MATCH_POINTS: i64 = 16;
const GAP_START: i64 = -3;
const GAP_EXTENSION: i64 = -1;
const BOUNDARY_WHITE: i64 = 10;
const BOUNDARY: i64 = 8;
const CAMEL: i64 = 7;
const CONSECUTIVE: i64 = 4;
const MAX_STARTS: usize = 512;

fn bonus(kind: &[u8], i: usize) -> i64 {
    if i == 0 {
        return BOUNDARY_WHITE;
    }
    let (previous, current) = (kind[i - 1], kind[i]);
    if current == SPACE {
        return 0;
    }
    if previous == SPACE {
        return BOUNDARY_WHITE;
    }
    if previous == DELIMITER && current != DELIMITER {
        return BOUNDARY;
    }
    if previous == LOWER && current == UPPER {
        return CAMEL;
    }
    if previous != DIGIT && current == DIGIT {
        return CAMEL;
    }
    0
}

fn score(kind: &[u8], positions: &[usize]) -> i64 {
    let mut total = 0;
    let mut chunk = 0; // bonus of the character that opened the current run of consecutive matches
    for k in 0..positions.len() {
        let mut b = bonus(kind, positions[k]);
        if k == 0 {
            b *= 2;
            chunk = b;
        } else if positions[k] == positions[k - 1] + 1 {
            chunk = chunk.max(b).max(CONSECUTIVE);
            b = chunk;
        } else {
            total += GAP_START + GAP_EXTENSION * (positions[k] as i64 - positions[k - 1] as i64 - 2);
            chunk = b;
        }
        total += MATCH_POINTS + b;
    }
    total - (positions[0] as i64 / 16).min(10)
}

/// The best placement of one term, trying each occurrence of its first character as the start.
fn match_term(h: &Haystack, term: &[u32], best: &mut i64, best_positions: &mut Vec<usize>) -> bool {
    let (n, m) = (h.folded.len(), term.len());
    if m > n {
        return false;
    }
    let max_span = (m * 6).max(32);
    let mut positions = vec![0usize; m];
    let mut found = false;
    let mut starts = 0;
    let folded = &h.folded[..];
    let mut s = 0;
    while s + m <= n {
        let start = s;
        s += 1;
        if folded[start] != term[0] {
            continue;
        }
        starts += 1;
        if starts > MAX_STARTS {
            break;
        }
        positions[0] = start;
        let mut j = 1;
        let limit = n.min(start + max_span);
        let mut i = start + 1;
        while j < m && i < limit {
            if folded[i] == term[j] {
                positions[j] = i;
                j += 1;
            }
            i += 1;
        }
        if j < m {
            if limit == n {
                break; // the rest of the text is too short for the term
            }
            continue;
        }
        let value = score(&h.kind, &positions);
        if !found || value > *best {
            *best = value;
            best_positions.clear();
            best_positions.extend_from_slice(&positions);
            found = true;
        }
    }
    found
}

pub fn prepare(text: &[u32]) -> Haystack {
    Haystack { folded: text.iter().map(|&c| fold(c)).collect(), kind: text.iter().map(|&c| classify(c)).collect() }
}

pub struct Query {
    terms: Vec<Vec<u32>>,
}

impl Query {
    pub fn new(utf8: &[u8]) -> Query {
        let mut terms = Vec::new();
        let mut term = Vec::new();
        for c in decode(utf8) {
            if c == 0x20 || c == 0x09 || c == 0x0A || c == 0xA0 || c == 0x3000 {
                if !term.is_empty() {
                    terms.push(core::mem::take(&mut term));
                }
            } else {
                term.push(fold(c));
            }
        }
        if !term.is_empty() {
            terms.push(term);
        }
        Query { terms }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// True when every term matches. `positions` receives the matched character indices in
    /// ascending order.
    pub fn matches(&self, text: &Haystack, score: &mut i64, positions: &mut Vec<u32>) -> bool {
        *score = 0;
        positions.clear();
        let mut best = Vec::new();
        for term in &self.terms {
            let mut term_score = 0;
            if !match_term(text, term, &mut term_score, &mut best) {
                return false;
            }
            *score += term_score;
            positions.extend(best.iter().map(|&p| p as u32));
        }
        positions.sort_unstable();
        positions.dedup();
        true
    }
}
