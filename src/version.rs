//! Compares dotted version numbers such as "1.2.10" (an optional leading "v" is ignored).

use alloc::vec::Vec;

fn numbers(version: &str) -> Vec<i64> {
    let mut bytes = version.as_bytes();
    if let Some(&first) = bytes.first() {
        if first == b'v' || first == b'V' {
            bytes = &bytes[1..];
        }
    }
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let mut value: i64 = 0;
        while let Some(&c) = bytes.first() {
            if !c.is_ascii_digit() {
                break;
            }
            // Absurdly long numbers saturate.
            value = value.checked_mul(10).and_then(|v| v.checked_add((c - b'0') as i64)).unwrap_or(i64::MAX);
            bytes = &bytes[1..];
        }
        while let Some(&c) = bytes.first() {
            if c.is_ascii_digit() {
                break;
            }
            bytes = &bytes[1..];
        }
        out.push(value);
    }
    out
}

pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    let (a, b) = (numbers(candidate), numbers(current));
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}
