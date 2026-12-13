//! The clipboard history on disk: one small index plus each entry's own files, newest first.
//!
//! ```text
//!   <dir>/index          one line per entry, newest first
//!   <dir>/<id>.txt       plain text            <dir>/<id>.png|jpg   picture
//!   <dir>/<id>.rtf       formatted text        <dir>/<id>.thumb.png picture shrunk for the list
//!   <dir>/<id>.html      formatted text        <dir>/<id>.files     file paths, one per line
//! ```
//!
//! Only a short head of each entry lives in memory; everything else is read when needed.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char};

use crate::os::*;
use crate::text::{decode, utf8_prefix};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    #[default]
    Text = 0,
    Image = 1,
    Files = 2,
}

impl Kind {
    fn from(value: u8) -> Option<Kind> {
        match value {
            0 => Some(Kind::Text),
            1 => Some(Kind::Image),
            2 => Some(Kind::Files),
            _ => None,
        }
    }
}

/// What an entry stores. A picture entry may also keep the text an app put next to it (such as
/// its URL).
pub mod flags {
    pub const TEXT: u8 = 1 << 0;
    pub const RTF: u8 = 1 << 1;
    pub const HTML: u8 = 1 << 2;
    pub const IMAGE: u8 = 1 << 3;
    pub const JPEG: u8 = 1 << 4;
}

#[derive(Clone, Default, Debug)]
pub struct Item {
    pub id: u64,
    pub kind: Kind,
    pub flags: u8,
    pub fingerprint: u64, // identifies repeated copies of the same content
    pub bytes: u64,       // size of the text or picture as copied
    pub width: u32,       // picture size in pixels
    pub height: u32,
    pub head: Vec<u8>, // start of the text, or the file paths
}

impl Item {
    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}

/// Where an entry's files live. Safe to use from any thread.
#[derive(Clone)]
pub struct Paths {
    pub directory: String,
}

impl Paths {
    pub fn file(&self, id: u64, ext: &str) -> String {
        let mut path = self.directory.clone();
        path.push('/');
        push_number(&mut path, id);
        path.push('.');
        path.push_str(ext);
        path
    }

    pub fn image_file(&self, item: &Item) -> String {
        self.file(item.id, if item.has(flags::JPEG) { "jpg" } else { "png" })
    }
}

fn push_number(out: &mut String, mut value: u64) {
    let mut digits = [0u8; 20];
    let mut n = 0;
    loop {
        digits[n] = b'0' + (value % 10) as u8;
        n += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    while n > 0 {
        n -= 1;
        out.push(digits[n] as char);
    }
}

const EXTENSIONS: [&str; 7] = ["txt", "rtf", "html", "png", "jpg", "thumb.png", "files"];
const HEADER: &[u8] = b"crumb 1\n";

pub struct Store {
    pub paths: Paths,
    pub items: Vec<Item>,
    limit: usize,
    next_id: u64,
}

impl Store {
    pub const HEAD_BYTES: usize = 4096;

    pub fn new(directory: &str) -> Store {
        let mut dir = String::from(directory);
        while dir.len() > 1 && dir.ends_with('/') {
            dir.pop();
        }
        // Every missing folder on the way, private to the user.
        let bytes = dir.as_bytes();
        for end in 1..bytes.len() {
            if bytes[end] == b'/' {
                let mut prefix = bytes[..end].to_vec();
                prefix.push(0);
                unsafe { mkdir(prefix.as_ptr().cast(), 0o700) };
            }
        }
        if !bytes.is_empty() {
            unsafe { mkdir(c_path(&dir).as_ptr().cast(), 0o700) };
        }
        Store { paths: Paths { directory: dir }, items: Vec::new(), limit: 100, next_id: 1 }
    }

    pub fn directory(&self) -> &str {
        &self.paths.directory
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    pub fn file(&self, id: u64, ext: &str) -> String {
        self.paths.file(id, ext)
    }

    pub fn image_file(&self, item: &Item) -> String {
        self.paths.image_file(item)
    }

    pub fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Reads the index, forgets entries whose files are gone and deletes files that no entry
    /// uses. Without a readable index the history is rebuilt from the files themselves, so
    /// nothing is ever thrown away.
    pub fn load(&mut self) {
        self.items.clear();
        self.next_id = 1;
        let index = read_file(&self.join("index"), usize::MAX);
        let indexed = index.starts_with(HEADER);
        if indexed {
            for line in index[HEADER.len()..].split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
                let fields: Vec<&[u8]> = line.split(|&b| b == b' ').filter(|f| !f.is_empty()).collect();
                if fields.len() < 7 {
                    continue;
                }
                let (Some(id), Some(kind), Some(flag_bits), Some(fingerprint), Some(bytes), Some(width), Some(height)) = (
                    number(fields[0], 10),
                    number(fields[1], 10).filter(|&v| v <= u8::MAX as u64).and_then(|v| Kind::from(v as u8)),
                    number(fields[2], 10).filter(|&v| v <= u8::MAX as u64),
                    number(fields[3], 16),
                    number(fields[4], 10),
                    number(fields[5], 10).filter(|&v| v <= u32::MAX as u64),
                    number(fields[6], 10).filter(|&v| v <= u32::MAX as u64),
                ) else {
                    continue;
                };
                if id == 0 {
                    continue;
                }
                let mut item = Item {
                    id,
                    kind,
                    flags: flag_bits as u8,
                    fingerprint,
                    bytes,
                    width: width as u32,
                    height: height as u32,
                    head: Vec::new(),
                };

                // Keep only entries whose main file is still there.
                let ok = match item.kind {
                    Kind::Files => {
                        item.head = self.read_head(id, "files");
                        !item.head.is_empty()
                    }
                    Kind::Image => exists(&self.image_file(&item)),
                    Kind::Text => item.has(flags::TEXT) && exists(&self.file(id, "txt")),
                };
                if !ok {
                    continue;
                }
                if item.kind != Kind::Files && item.has(flags::TEXT) {
                    item.head = self.read_head(id, "txt");
                }
                self.items.push(item);
            }
        }

        // Every entry that has files in the folder, with the kinds of files it has.
        let mut found: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        let dir = c_path(self.directory());
        let d = unsafe { opendir(dir.as_ptr().cast()) };
        if !d.is_null() {
            loop {
                let entry = unsafe { readdir(d) };
                if entry.is_null() {
                    break;
                }
                let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr() as *const c_char) }.to_bytes();
                if name.first().is_none_or(|c| !c.is_ascii_digit()) {
                    if name == b"index.tmp" {
                        unsafe { unlink(c_path(&self.join("index.tmp")).as_ptr().cast()) };
                    }
                    continue;
                }
                let digits = name.iter().take_while(|c| c.is_ascii_digit()).count();
                let rest = &name[digits..];
                let Some(id) = number(&name[..digits], 10) else { continue };
                if id == 0 || rest.first() != Some(&b'.') {
                    continue;
                }
                let ext = String::from_utf8_lossy(&rest[1..]).into_owned();
                let kinds = found.entry(id).or_default();
                if !kinds.contains(&ext) {
                    kinds.push(ext);
                }
            }
            unsafe { closedir(d) };
        }
        for &id in found.keys() {
            if id < u64::MAX {
                self.next_id = self.next_id.max(id + 1);
            }
        }

        if indexed {
            // Files that no entry uses are leftovers of a crash: delete them.
            let ids: Vec<u64> =
                found.keys().copied().filter(|id| !self.items.iter().any(|item| item.id == *id)).collect();
            for id in ids {
                self.delete_files(id);
            }
        } else {
            // The index is missing or damaged: rebuild the history from the files, newest first.
            for (&id, has) in found.iter().rev() {
                let has = |ext: &str| has.iter().any(|e| e == ext);
                let mut item = Item { id, ..Item::default() };
                if has("files") {
                    let list = read_file(&self.file(id, "files"), usize::MAX);
                    item.kind = Kind::Files;
                    item.bytes = list.len() as u64;
                    item.fingerprint = fingerprint(&list);
                    item.head = self.read_head(id, "files");
                } else if has("png") || has("jpg") {
                    item.kind = Kind::Image;
                    item.flags = if has("png") { flags::IMAGE } else { flags::IMAGE | flags::JPEG };
                    let picture = read_file(&self.image_file(&item), usize::MAX);
                    item.bytes = picture.len() as u64;
                    item.fingerprint = fingerprint(&picture);
                    if let Some((width, height)) = image_size(&picture) {
                        item.width = width;
                        item.height = height;
                    }
                    if has("txt") {
                        item.flags |= flags::TEXT;
                        item.head = self.read_head(id, "txt");
                    }
                } else if has("txt") {
                    let text = read_file(&self.file(id, "txt"), usize::MAX);
                    item.kind = Kind::Text;
                    item.flags = flags::TEXT;
                    if has("rtf") {
                        item.flags |= flags::RTF;
                    }
                    if has("html") {
                        item.flags |= flags::HTML;
                    }
                    item.bytes = text.len() as u64;
                    item.fingerprint = fingerprint(&text);
                    item.head = self.read_head(id, "txt");
                }
                if item.bytes == 0 || (item.kind == Kind::Image && item.width == 0) {
                    self.delete_files(id);
                    continue;
                }
                self.items.push(item);
            }
        }
        self.trim();
        self.save();
    }

    /// Puts an entry whose files are already written on top (or at `position`). An older copy of
    /// the same content is replaced, and entries beyond the limit are deleted.
    pub fn add(&mut self, item: Item, position: usize) {
        let mut position = position;
        if let Some(i) = self
            .items
            .iter()
            .position(|e| e.fingerprint == item.fingerprint && e.kind == item.kind && e.id != item.id)
        {
            self.delete_files(self.items[i].id);
            self.items.remove(i);
            if i < position {
                position -= 1;
            }
        }
        let at = position.min(self.items.len());
        self.items.insert(at, item);
        self.trim();
        self.save();
    }

    pub fn move_to_top(&mut self, index: usize) {
        if index == 0 || index >= self.items.len() {
            return;
        }
        let item = self.items.remove(index);
        self.items.insert(0, item);
        self.save();
    }

    pub fn remove(&mut self, index: usize) {
        if index >= self.items.len() {
            return;
        }
        self.delete_files(self.items[index].id);
        self.items.remove(index);
        self.save();
    }

    pub fn clear(&mut self) {
        let ids: Vec<u64> = self.items.iter().map(|item| item.id).collect();
        for id in ids {
            self.delete_files(id);
        }
        self.items.clear();
        self.save();
    }

    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        if self.items.len() > self.limit {
            self.trim();
            self.save();
        }
    }

    /// Deletes the files of an entry that never made it into the history.
    pub fn forget(&mut self, id: u64) {
        self.delete_files(id);
    }

    fn join(&self, name: &str) -> String {
        let mut path = self.paths.directory.clone();
        path.push('/');
        path.push_str(name);
        path
    }

    fn read_head(&self, id: u64, ext: &str) -> Vec<u8> {
        // A few spare bytes let the cut fall on a character boundary.
        let bytes = read_file(&self.file(id, ext), Store::HEAD_BYTES + 3);
        utf8_prefix(&bytes, Store::HEAD_BYTES).to_vec()
    }

    fn trim(&mut self) {
        while self.items.len() > self.limit {
            if let Some(item) = self.items.pop() {
                self.delete_files(item.id);
            }
        }
    }

    pub fn save(&self) {
        let mut out = HEADER.to_vec();
        let mut line = String::new();
        for item in &self.items {
            line.clear();
            push_number(&mut line, item.id);
            line.push(' ');
            push_number(&mut line, item.kind as u64);
            line.push(' ');
            push_number(&mut line, item.flags as u64);
            line.push(' ');
            push_hex16(&mut line, item.fingerprint);
            line.push(' ');
            push_number(&mut line, item.bytes);
            line.push(' ');
            push_number(&mut line, item.width as u64);
            line.push(' ');
            push_number(&mut line, item.height as u64);
            line.push('\n');
            out.extend_from_slice(line.as_bytes());
        }
        let tmp = self.join("index.tmp");
        // Written next to the old one and swapped in, so a crash never leaves a half-written index.
        if write_file(&tmp, &out, true) {
            unsafe { rename(c_path(&tmp).as_ptr().cast(), c_path(&self.join("index")).as_ptr().cast()) };
        }
    }

    fn delete_files(&self, id: u64) {
        for ext in EXTENSIONS {
            unsafe { unlink(c_path(&self.file(id, ext)).as_ptr().cast()) };
        }
    }
}

/// The text a row shows and searches: the start of a text, or the names of copied files.
pub fn display_text(item: &Item) -> Vec<u32> {
    if item.kind != Kind::Files {
        return decode(&item.head);
    }
    let mut out = Vec::new();
    let mut paths: Vec<&[u8]> = item.head.split(|&b| b == b'\n').collect();
    if paths.len() > 1 && paths.last().is_some_and(|p| p.is_empty()) {
        paths.pop();
    }
    for path in paths {
        let mut name = path;
        if let Some(slash) = path.iter().rposition(|&b| b == b'/') {
            if slash + 1 < path.len() {
                name = &path[slash + 1..];
            }
        }
        if !out.is_empty() {
            out.extend_from_slice(&[0x2C, 0x20]); // ", "
        }
        out.extend(decode(name));
    }
    out
}

/// An unsigned number in `field`: an optional "+" and at least one digit, nothing else, and no
/// overflow.
fn number(field: &[u8], radix: u32) -> Option<u64> {
    let digits = field.strip_prefix(b"+").unwrap_or(field);
    if digits.is_empty() {
        return None;
    }
    let mut value: u64 = 0;
    for &c in digits {
        let d = (c as char).to_digit(radix)?;
        value = value.checked_mul(radix as u64)?.checked_add(d as u64)?;
    }
    Some(value)
}

fn push_hex16(out: &mut String, value: u64) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for shift in (0..16).rev() {
        out.push(HEX[(value >> (shift * 4)) as usize & 15] as char);
    }
}

fn exists(path: &str) -> bool {
    unsafe { access(c_path(path).as_ptr().cast(), F_OK) == 0 }
}

/// A picture's pixel size from its PNG or JPEG header.
pub fn image_size(data: &[u8]) -> Option<(u32, u32)> {
    let big_endian = |at: usize, count: usize| -> u32 {
        let mut value: u32 = 0;
        for k in 0..count {
            value = value << 8 | data[at + k] as u32;
        }
        value
    };
    let n = data.len();
    if n >= 24 && data[0] == 0x89 && data[1] == 0x50 && data[2] == 0x4E && data[3] == 0x47 {
        let (width, height) = (big_endian(16, 4), big_endian(20, 4));
        return (width != 0 && height != 0).then_some((width, height));
    }
    if n < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 9 < n {
        if data[i] != 0xFF {
            return None;
        }
        let marker = data[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        let length = big_endian(i + 2, 2) as usize;
        if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
            let (height, width) = (big_endian(i + 5, 2), big_endian(i + 7, 2));
            return (width != 0 && height != 0).then_some((width, height));
        }
        i += 2 + length;
    }
    None
}

// File helpers, safe to call from any thread. Files are private to the user (mode 0600).

pub fn write_file(path: &str, bytes: &[u8], durable: bool) -> bool {
    let c = c_path(path);
    let fd = unsafe { open(c.as_ptr().cast(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o600 as u32) };
    if fd < 0 {
        return false;
    }
    let mut offset = 0;
    while offset < bytes.len() {
        let chunk = (bytes.len() - offset).min(1 << 30);
        let n = unsafe { write(fd, bytes.as_ptr().add(offset).cast(), chunk) };
        if n < 0 {
            if errno() == EINTR {
                continue;
            }
            unsafe {
                close(fd);
                unlink(c.as_ptr().cast());
            }
            return false;
        }
        offset += n as usize;
    }
    if durable {
        unsafe { fsync(fd) };
    }
    unsafe { close(fd) == 0 }
}

pub fn read_file(path: &str, max_bytes: usize) -> Vec<u8> {
    let fd = unsafe { open(c_path(path).as_ptr().cast(), O_RDONLY | O_CLOEXEC) };
    if fd < 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut info: Stat = zeroed();
    if unsafe { fstat(fd, &mut info) } == 0 && info.st_size > 0 {
        out.reserve((info.st_size as usize).min(max_bytes));
    }
    let mut buffer = [0u8; 16384];
    while out.len() < max_bytes {
        let want = buffer.len().min(max_bytes - out.len());
        let n = unsafe { read(fd, buffer.as_mut_ptr().cast(), want) };
        if n < 0 && errno() == EINTR {
            continue;
        }
        if n <= 0 {
            break;
        }
        out.extend_from_slice(&buffer[..n as usize]);
    }
    unsafe { close(fd) };
    out
}

/// The first 64 bits of the content's SHA-256.
pub fn fingerprint(bytes: &[u8]) -> u64 {
    let mut context: Sha256Context = zeroed();
    let mut digest = [0u8; 32];
    unsafe {
        CC_SHA256_Init(&mut context);
        for chunk in bytes.chunks(1 << 30) {
            CC_SHA256_Update(&mut context, chunk.as_ptr().cast(), chunk.len() as u32);
        }
        CC_SHA256_Final(digest.as_mut_ptr(), &mut context);
    }
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_ne_bytes(first)
}
