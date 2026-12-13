//! Unit tests for the core: `make test`. They run in order, like a script, because one of them
//! changes the working directory.

use std::cell::Cell;
use std::ffi::CString;

use crate::fuzzy::{Query, prepare};
use crate::store::{Item, Kind, Store, display_text, fingerprint, flags, read_file, write_file};
use crate::text::{append_utf8, decode, decode_utf8, fold, make_line, utf8_prefix};
use crate::version::is_newer_version;

thread_local! {
    static CHECKS: Cell<usize> = const { Cell::new(0) };
    static FAILURES: Cell<usize> = const { Cell::new(0) };
}

macro_rules! check {
    ($condition:expr) => {
        check!($condition, "")
    };
    ($condition:expr, $what:expr) => {{
        CHECKS.with(|c| c.set(c.get() + 1));
        if !$condition {
            FAILURES.with(|f| f.set(f.get() + 1));
            eprintln!("{}:{}: FAILED {} {}", file!(), line!(), stringify!($condition), $what);
        }
    }};
}

fn scalars(s: &str) -> Vec<u32> {
    s.chars().map(|c| c as u32).collect()
}

fn bytes(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

fn list_dir(dir: &str) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                names.insert(name);
            }
        }
    }
    names
}

fn temp_dir() -> String {
    let template = CString::new("/tmp/crumb-tests-XXXXXX").unwrap();
    let raw = template.into_raw();
    let dir = unsafe { crate::os::mkdtemp(raw) };
    let template = unsafe { CString::from_raw(raw) };
    if dir.is_null() {
        return String::new();
    }
    template.into_string().unwrap() + "/history"
}

fn remove_dir(dir: &str) {
    for name in list_dir(dir) {
        let _ = std::fs::remove_file(format!("{dir}/{name}"));
    }
    let _ = std::fs::remove_dir(dir);
    let _ = std::fs::remove_dir(&dir[..dir.rfind('/').unwrap()]);
}

/// Writes a text entry the way the app does: files first, then the index.
fn add_text(store: &mut Store, text: &str) -> Item {
    let data = bytes(text);
    let item = Item {
        id: store.new_id(),
        kind: Kind::Text,
        flags: flags::TEXT,
        bytes: data.len() as u64,
        fingerprint: fingerprint(&data),
        head: utf8_prefix(&data, Store::HEAD_BYTES).to_vec(),
        ..Item::default()
    };
    write_file(&store.file(item.id, "txt"), &data, false);
    store.add(item.clone(), 0);
    item
}

fn head(item: &Item) -> String {
    String::from_utf8_lossy(&item.head).into_owned()
}

fn test_utf8() {
    check!(decode(&bytes("abc")) == scalars("abc"));
    check!(decode(&bytes("héllo")) == scalars("héllo"));
    check!(decode(&[0xF0, 0x9F, 0x8D, 0x9E]) == scalars("🍞"));
    check!(decode(&[0x61, 0xFF, 0x7A]) == [0x61, 0xFFFD, 0x7A], "invalid byte");
    check!(decode(&[0x61, 0xE2, 0x82]) == [0x61, 0xFFFD, 0xFFFD], "truncated sequence");
    check!(decode(&[0xC0, 0xAF]) == [0xFFFD, 0xFFFD], "overlong");
    check!(decode(&[0xED, 0xA0, 0x80]) == [0xFFFD, 0xFFFD, 0xFFFD], "UTF-16 surrogate");
    check!(decode_utf8(&bytes("abcdef"), 3) == scalars("abc"));
    let mut out = Vec::new();
    for c in scalars("Crumb 🍞 é ж") {
        append_utf8(&mut out, c);
    }
    check!(out == bytes("Crumb 🍞 é ж"));
    check!(utf8_prefix(&bytes("héllo"), 2) == bytes("h"), "never splits é");
    check!(utf8_prefix(&bytes("héllo"), 3) == bytes("hé"));
    check!(utf8_prefix(&bytes("abc"), 10) == bytes("abc"));
    check!(fold(0x41) == 0x61);
    check!(fold(scalars("É")[0]) == 0x65);
    check!(fold(scalars("ß")[0]) == 0x73);
    check!(fold(scalars("Ж")[0]) == scalars("ж")[0]);
    check!(fold(scalars("Ω")[0]) == scalars("ω")[0]);
    check!(fold(scalars("×")[0]) == scalars("×")[0]);
    check!(fold(0x37) == 0x37);
}

fn test_line() {
    let plain = |s: &str| make_line(&scalars(s), &[], 400).text;
    check!(plain("one\ntwo") == "one⏎two");
    check!(plain("one\r\ntwo") == "one⏎two");
    check!(plain("a\tb") == "a⇥b");
    check!(plain("  padded  ") == "··padded··");
    check!(plain("in side") == "in side");
    check!(plain("   ") == "···");
    check!(plain("bell\u{07}") == "bell");
    check!(make_line(&scalars("abcdef"), &[], 3).text == "abc");

    // Bold ranges are UTF-16 offsets: the emoji takes two units.
    let line = make_line(&scalars("🍞 bread"), &[2, 3], 400);
    check!(line.text == "🍞 bread");
    check!(line.bold.len() == 1);
    check!(line.bold.first() == Some(&(3, 2)));

    // A match on \r\n lands on its ⏎.
    let crlf = make_line(&scalars("a\r\nb"), &[1], 400);
    check!(crlf.text == "a⏎b");
    check!(crlf.bold.len() == 1 && crlf.bold[0].0 == 1);

    // A far-away match is brought into view after an ellipsis.
    let far = make_line(&scalars(&("x".repeat(100) + "needle")), &[100, 101], 400);
    check!(far.text.starts_with('…'));
    check!(far.text.contains("needle"));
    check!(far.bold.len() == 1 && far.bold[0].0 == 13);
}

fn matches_with(query: &str, text: &str, score: &mut i64, positions: &mut Vec<u32>) -> bool {
    Query::new(query.as_bytes()).matches(&prepare(&scalars(text)), score, positions)
}

fn matches(query: &str, text: &str) -> bool {
    matches_with(query, text, &mut 0, &mut Vec::new())
}

fn score_of(query: &str, text: &str) -> i64 {
    let mut score = 0;
    matches_with(query, text, &mut score, &mut Vec::new());
    score
}

fn test_fuzzy() {
    check!(Query::new(b"").is_empty());
    check!(Query::new(b"   ").is_empty());
    check!(matches("gp", "git push"));
    check!(matches("GITPUSH", "git push origin"));
    check!(matches("cafe", "Café au lait"));
    check!(!matches("xyz", "git push"));
    check!(!matches("pg", "git push"), "order matters");
    check!(matches("push git", "git push"), "terms can come in any order");
    check!(!matches("push zzz", "git push"));

    let mut positions = Vec::new();
    check!(matches_with("gp", "git push", &mut 0, &mut positions));
    check!(positions == [0, 4]);

    // Letters scattered across a long text are not a match.
    check!(!matches("ab", &("a".to_string() + &"-".repeat(100) + "b")));

    // Consecutive and word-start matches beat scattered ones; earlier beats later.
    check!(score_of("crumb", "crumb.txt") > score_of("crumb", "cream rumba b"));
    check!(score_of("main", "main.cpp and more") > score_of("main", "some text before the main.cpp"));
    check!(score_of("rd", "read data") > score_of("rd", "herdsman"));
}

fn test_store() {
    let dir = temp_dir();
    check!(!dir.is_empty());
    {
        let mut store = Store::new(&dir);
        store.load();
        check!(store.items.is_empty());
        add_text(&mut store, "first");
        add_text(&mut store, "second");
        add_text(&mut store, "third");
        check!(store.items.len() == 3);
        check!(head(&store.items[0]) == "third");

        // Copying something again moves it to the top instead of duplicating it.
        let again = add_text(&mut store, "first");
        check!(store.items.len() == 3);
        check!(head(&store.items[0]) == "first");
        check!(store.items[0].id == again.id);

        store.move_to_top(2);
        check!(head(&store.items[0]) == "second");
        store.remove(0);
        check!(store.items.len() == 2);
        check!(head(&store.items[0]) == "first");
    }
    {
        // Everything survives a restart, in order.
        let mut store = Store::new(&dir);
        store.load();
        check!(store.items.len() == 2);
        check!(head(&store.items[0]) == "first");
        check!(head(&store.items[1]) == "third");
        check!(store.items[0].flags == flags::TEXT);
        check!(read_file(&store.file(store.items[0].id, "txt"), usize::MAX) == bytes("first"));

        // New ids never reuse old ones.
        let item = add_text(&mut store, "fourth");
        check!(item.id > store.items[1].id && item.id > store.items[2].id);

        // The limit trims the oldest entries and their files.
        store.set_limit(2);
        check!(store.items.len() == 2);
        check!(head(&store.items[1]) == "first");
        check!(list_dir(&dir).contains(&format!("{}.txt", store.items[0].id)));
        check!(list_dir(&dir).len() == 3, "index + two texts");

        // Big texts are stored in full; only the head stays in memory.
        let big = "z".repeat(3 << 20);
        add_text(&mut store, &big);
        check!(store.items[0].head.len() == Store::HEAD_BYTES);
        check!(store.items[0].bytes == big.len() as u64);
        check!(read_file(&store.file(store.items[0].id, "txt"), usize::MAX) == bytes(&big));
    }
    {
        // Entries whose files vanished are dropped; stray files are deleted.
        let mut store = Store::new(&dir);
        store.load();
        let victim = store.items[1].id;
        let _ = std::fs::remove_file(store.file(victim, "txt"));
        write_file(&format!("{dir}/999.txt"), &bytes("stray"), false);
        write_file(&format!("{dir}/index.tmp"), &bytes("x"), false);
        store.load();
        check!(store.items.len() == 1);
        check!(!list_dir(&dir).contains("999.txt"));
        check!(!list_dir(&dir).contains("index.tmp"));
        check!(store.new_id() > 999);

        store.clear();
        check!(store.items.is_empty());
        check!(list_dir(&dir).into_iter().collect::<Vec<_>>() == ["index"]);
    }
    {
        let mut store = Store::new(&dir);
        store.load();
        check!(store.items.is_empty());
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &str| std::fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0);
        check!(mode(&dir) == 0o700);
        check!(mode(&format!("{dir}/index")) == 0o600);
    }
    remove_dir(&dir);
}

fn test_store_recovery() {
    let dir = temp_dir();
    {
        // A history larger than the default limit survives a restart when the limit is set first.
        let mut store = Store::new(&dir);
        store.set_limit(500);
        store.load();
        for i in 0..150 {
            add_text(&mut store, &format!("entry {i}"));
        }
        let mut again = Store::new(&dir);
        again.set_limit(500);
        again.load();
        check!(again.items.len() == 150);
        again.clear();
    }
    {
        let mut store = Store::new(&dir);
        store.load();
        add_text(&mut store, "oldest");
        // A picture: just enough of a PNG header for its size to be read back.
        let mut png: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, 0x49, 0x48, 0x44, 0x52, 0, 0, 0x07, 0x80, 0,
            0, 0x04, 0x38,
        ];
        png.extend(std::iter::repeat_n(0u8, 100));
        let picture = Item {
            id: store.new_id(),
            kind: Kind::Image,
            flags: flags::IMAGE,
            bytes: png.len() as u64,
            width: 1920,
            height: 1080,
            fingerprint: fingerprint(&png),
            ..Item::default()
        };
        write_file(&store.file(picture.id, "png"), &png, false);
        store.add(picture, 0);
        let paths = bytes("/tmp/a.txt\n/tmp/b.txt");
        let files = Item {
            id: store.new_id(),
            kind: Kind::Files,
            bytes: paths.len() as u64,
            fingerprint: fingerprint(&paths),
            head: paths.clone(),
            ..Item::default()
        };
        write_file(&store.file(files.id, "files"), &paths, false);
        store.add(files, 0);
        add_text(&mut store, "newest");
        check!(store.items.len() == 4);
    }
    for damage in ["missing", "empty", "garbage"] {
        // Without a readable index nothing is lost: the history comes back from the files, newest first.
        match damage {
            "missing" => {
                let _ = std::fs::remove_file(format!("{dir}/index"));
            }
            "empty" => {
                write_file(&format!("{dir}/index"), &[], false);
            }
            _ => {
                write_file(&format!("{dir}/index"), &bytes("nonsense\n1 2 3"), false);
            }
        }
        let mut store = Store::new(&dir);
        store.load();
        check!(store.items.len() == 4, damage);
        if store.items.len() != 4 {
            continue;
        }
        check!(head(&store.items[0]) == "newest");
        check!(store.items[1].kind == Kind::Files && head(&store.items[1]) == "/tmp/a.txt\n/tmp/b.txt");
        check!(store.items[2].kind == Kind::Image && store.items[2].width == 1920 && store.items[2].height == 1080);
        check!(head(&store.items[3]) == "oldest" && store.items[3].kind == Kind::Text);
        // Fingerprints are rebuilt, so copying the same text again still folds into one entry.
        check!(store.items[3].fingerprint == fingerprint(&bytes("oldest")));
    }
    {
        // Heads end on a character boundary even when the cut falls inside one.
        let mut store = Store::new(&dir);
        store.load();
        let text = "a".repeat(Store::HEAD_BYTES - 1) + "é and more";
        add_text(&mut store, &text);
        let mut again = Store::new(&dir);
        again.load();
        check!(head(&again.items[0]) == "a".repeat(Store::HEAD_BYTES - 1));
        check!(read_file(&again.file(again.items[0].id, "txt"), usize::MAX) == bytes(&text));

        // An entry can go below the top (a copy that finished saving after a newer one).
        let late = Item {
            id: again.new_id(),
            kind: Kind::Text,
            flags: flags::TEXT,
            head: bytes("late"),
            bytes: 4,
            fingerprint: fingerprint(&bytes("late")),
            ..Item::default()
        };
        write_file(&again.file(late.id, "txt"), &bytes("late"), false);
        again.add(late, 1);
        check!(head(&again.items[1]) == "late");
        again.clear();
    }
    remove_dir(&dir);
}

fn shown(item: &Item) -> String {
    display_text(item).into_iter().filter_map(char::from_u32).collect()
}

fn test_fixes() {
    // A version number longer than Int saturates instead of crashing.
    check!(is_newer_version("v2.0.0-build.202610161234567890123", "2.0.0"));
    check!(!is_newer_version("1.99999999999999999999999", "2.0"));

    // Files entries: names only, and a trailing line break adds no empty name.
    let mut files = Item { kind: Kind::Files, head: bytes("/a/x.txt\n/b/y.txt\n"), ..Item::default() };
    check!(shown(&files) == "x.txt, y.txt");
    files.head = bytes("/a/x.txt\n");
    check!(shown(&files) == "x.txt");

    let dir = temp_dir();
    {
        // The largest possible id in the folder doesn't overflow the next id.
        let mut store = Store::new(&dir);
        write_file(&format!("{dir}/18446744073709551615.txt"), &bytes("edge"), false);
        store.load();
        check!(store.items.len() == 1);
        add_text(&mut store, "after the edge");
        check!(store.items.len() == 2);
        store.clear();
    }
    remove_dir(&dir);

    // A relative folder is created where it is named.
    let base = temp_dir();
    let parent = base[..base.rfind('/').unwrap()].to_string();
    std::env::set_current_dir(&parent).unwrap();
    let mut relative = Store::new("nested/history");
    relative.load();
    check!(std::fs::metadata(format!("{parent}/nested/history/index")).is_ok());
    let _ = std::fs::remove_file(format!("{parent}/nested/history/index"));
    let _ = std::fs::remove_dir(format!("{parent}/nested/history"));
    let _ = std::fs::remove_dir(format!("{parent}/nested"));
    let _ = std::fs::remove_dir(&parent);
}

fn test_version() {
    check!(is_newer_version("1.0.1", "1.0.0"));
    check!(is_newer_version("v1.10.0", "1.9.9"));
    check!(is_newer_version("2", "1.9"));
    check!(!is_newer_version("1.0.0", "1.0.0"));
    check!(!is_newer_version("v1.0", "1.0.0"));
    check!(!is_newer_version("0.9.9", "1.0.0"));
    check!(!is_newer_version("", "1.0.0"));
}

#[test]
fn core() {
    test_utf8();
    test_line();
    test_fuzzy();
    test_store();
    test_store_recovery();
    test_version();
    test_fixes();
    let (checks, failures) = (CHECKS.with(Cell::get), FAILURES.with(Cell::get));
    println!("{checks} checks, {failures} failed");
    assert_eq!(failures, 0);
}
