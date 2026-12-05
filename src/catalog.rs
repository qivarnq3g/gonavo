use memchr::memmem::Finder;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ffi::OsString;
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

#[derive(Default)]
struct U32Hasher(u64);

impl Hasher for U32Hasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(b);
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.0 = u64::from(value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

type FastU32Map = HashMap<u32, u8, BuildHasherDefault<U32Hasher>>;

const MAGIC: &[u8; 8] = b"GONAVO02";
const MFT_RECORD_MASK: u64 = (1 << 48) - 1;
const MAX_RECORDS: usize = 1 << 32;
pub const FILE_CREATE: u32 = 0x100;
pub const FILE_DELETE: u32 = 0x200;
pub const RENAME_OLD_NAME: u32 = 0x1000;
pub const RENAME_NEW_NAME: u32 = 0x2000;
pub const HARD_LINK_CHANGE: u32 = 0x10000;
pub const CHANGE_REASONS: u32 =
    FILE_CREATE | FILE_DELETE | RENAME_OLD_NAME | RENAME_NEW_NAME | HARD_LINK_CHANGE;

pub struct Record {
    pub id: u64,
    pub parent: u64,
    pub reason: u32,
    pub directory: bool,
    pub name: Vec<u16>,
}

struct Entry {
    id: u64,
    parent: u64,
    start: u32,
    length: u16,
    directory: bool,
}

const FREE: u64 = 0;
const DELTA_LIMIT: usize = 32_768;

pub struct Catalog {
    pub journal_id: u64,
    pub cursor: i64,
    entries: Vec<Entry>,
    slots: Vec<u32>,
    extra: HashMap<u32, Vec<u32>>,
    names: Vec<u8>,
    free: Vec<u32>,
    dirty: Vec<u64>,
    changed: Vec<u32>,
}

pub struct Matches {
    pub total: usize,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Slot(u32);

pub struct SearchIndex {
    names: Vec<u8>,
    ends: Vec<u32>,
    slots: Vec<u32>,
    delta_names: Vec<u8>,
    delta: Vec<(u32, u32, u32)>,
}

pub struct Component {
    pub id: u64,
    pub name: Vec<u16>,
    pub directory: bool,
}

pub fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.nfd()
        .filter(|ch| !is_combining_mark(*ch))
        .flat_map(char::to_lowercase)
        .map(|ch| if ch == 'đ' { 'd' } else { ch })
        .collect()
}

pub fn name_stem(folded: &str) -> &str {
    match folded.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 10 => stem,
        _ => folded,
    }
}

pub fn has_hash_suffix(folded: &str) -> bool {
    let stem = name_stem(folded);
    let Some((_, tail)) = stem.rsplit_once('-') else {
        return false;
    };
    tail.len() >= 12
        && tail.len() <= 32
        && tail.bytes().all(|b| b.is_ascii_hexdigit())
        && tail.bytes().any(|b| b.is_ascii_digit())
        && tail.bytes().any(|b| matches!(b, b'a'..=b'f'))
}

pub fn segment_noise(folded: &str) -> u8 {
    match folded {
        "winsxs"
        | "reportarchive"
        | "reportqueue"
        | "crashdumps"
        | "prefetch"
        | "softwaredistribution"
        | "servicing"
        | "catroot"
        | "catroot2"
        | "driverstore"
        | "cryptneturlcache"
        | "inetcache"
        | "webcache"
        | "package cache"
        | "$recycle.bin"
        | "system volume information"
        | "temp"
        | "tmp"
        | ".fingerprint"
        | "incremental"
        | "windows-resources"
        | "node_modules"
        | ".git"
        | ".cargo"
        | ".rustup"
        | ".npm"
        | ".pnpm-store"
        | ".gradle"
        | ".m2"
        | ".nuget"
        | ".venv"
        | "site-packages"
        | "__pycache__"
        | ".mypy_cache"
        | ".pytest_cache"
        | ".ruff_cache"
        | ".next"
        | ".nuxt"
        | ".cache"
        | "code cache"
        | "gpucache"
        | "dawngpucache"
        | "dawngraphitecache"
        | "shadercache"
        | "obj" => 2,
        "deps"
        | "debug"
        | "build"
        | "programdata"
        | "appdata"
        | "wer"
        | "program files"
        | "program files (x86)"
        | "windows" => 1,
        other if other.starts_with('.') && other.len() > 1 => 1,
        _ => 0,
    }
}

pub fn file_noise(folded: &str) -> u8 {
    if folded.starts_with("appcrash_") || has_hash_suffix(folded) {
        return 2;
    }
    if let Some((_, ext)) = folded.rsplit_once('.') {
        match ext {
            "dmp" | "tmp" | "rlib" | "rmeta" | "o" | "obj" | "pdb" | "ilk" | "exp" | "d"
            | "rcgu" | "pf" | "etl" | "mui" | "cat" => return 1,
            _ => {}
        }
    }
    0
}

pub fn path_noise(path: &Path) -> u8 {
    let mut level = 0u8;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        let Some(text) = part.as_os_str().to_str() else {
            continue;
        };
        let folded = fold(text);
        if parts.peek().is_none() {
            level = level.max(file_noise(&folded)).max(segment_noise(&folded));
        } else {
            level = level.max(segment_noise(&folded));
        }
        if level == 2 {
            break;
        }
    }
    level
}

pub fn components_noise(components: &[Component]) -> u8 {
    let mut level = 0u8;
    for (index, component) in components.iter().enumerate() {
        let folded = fold(&String::from_utf16_lossy(&component.name));
        if index + 1 == components.len() {
            level = level.max(file_noise(&folded)).max(segment_noise(&folded));
        } else {
            level = level.max(segment_noise(&folded));
        }
        if level == 2 {
            break;
        }
    }
    level
}

fn match_tier(folded: &str, needle: &str, directory: bool) -> u8 {
    if needle.is_empty() {
        return if directory { 2 } else { 1 };
    }
    if folded == needle {
        return 0;
    }
    if !directory && name_stem(folded) == needle {
        return 0;
    }
    if let Some(rest) = folded.strip_prefix(needle) {
        if rest.starts_with(['.', ' ', '-', '_']) {
            return 1;
        }
        return 2;
    }
    3
}

#[derive(Debug, PartialEq)]
pub struct Query {
    pub text: String,
    pub extensions: Vec<String>,
}

impl Query {
    pub fn parse(query: &str) -> Self {
        let mut extensions = Vec::new();
        let mut words = Vec::new();
        for word in query.split_whitespace() {
            let folded = fold(word);
            let rest = folded
                .strip_prefix("*.")
                .or_else(|| folded.strip_prefix('.'))
                .filter(|rest| {
                    !rest.is_empty()
                        && rest.len() <= 16
                        && rest.chars().all(|letter| letter.is_alphanumeric())
                });
            match rest {
                Some(rest) => {
                    let extension = format!(".{rest}");
                    if !extensions.contains(&extension) {
                        extensions.push(extension);
                    }
                }
                None => words.push(folded),
            }
        }
        let text = if extensions.is_empty() {
            fold(query)
        } else {
            words.join(" ")
        };
        Self { text, extensions }
    }

    pub fn accepts(&self, folded_name: &[u8]) -> bool {
        self.extensions.is_empty()
            || self
                .extensions
                .iter()
                .any(|extension| folded_name.ends_with(extension.as_bytes()))
    }

    fn pattern(&self) -> &str {
        match self.extensions.as_slice() {
            _ if !self.text.is_empty() => &self.text,
            [only] => only,
            _ => ".",
        }
    }
}

fn fold_into(name: &[u8], output: &mut Vec<u8>) {
    if name.is_ascii() {
        output.extend(name.iter().map(u8::to_ascii_lowercase));
    } else if let Ok(text) = std::str::from_utf8(name) {
        output.extend_from_slice(fold(text).as_bytes());
    } else {
        output.extend_from_slice(fold(&String::from_utf16_lossy(&decode(name))).as_bytes());
    }
}

fn encode(units: &[u16], output: &mut Vec<u8>) {
    for unit in char::decode_utf16(units.iter().copied()) {
        let point = match unit {
            Ok(ch) => u32::from(ch),
            Err(error) => u32::from(error.unpaired_surrogate()),
        };
        if point < 0x80 {
            output.push(point as u8);
        } else if point < 0x800 {
            output.extend_from_slice(&[0xC0 | (point >> 6) as u8, 0x80 | (point & 0x3F) as u8]);
        } else if point < 0x10000 {
            output.extend_from_slice(&[
                0xE0 | (point >> 12) as u8,
                0x80 | ((point >> 6) & 0x3F) as u8,
                0x80 | (point & 0x3F) as u8,
            ]);
        } else {
            output.extend_from_slice(&[
                0xF0 | (point >> 18) as u8,
                0x80 | ((point >> 12) & 0x3F) as u8,
                0x80 | ((point >> 6) & 0x3F) as u8,
                0x80 | (point & 0x3F) as u8,
            ]);
        }
    }
}

fn decode(bytes: &[u8]) -> Vec<u16> {
    let mut units = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let lead = bytes[index];
        let (length, initial) = match lead {
            0x00..=0x7F => (1, u32::from(lead)),
            0xC0..=0xDF => (2, u32::from(lead & 0x1F)),
            0xE0..=0xEF => (3, u32::from(lead & 0x0F)),
            _ => (4, u32::from(lead & 0x07)),
        };
        let point = bytes[index + 1..index + length]
            .iter()
            .fold(initial, |point, byte| point << 6 | u32::from(byte & 0x3F));
        if point >= 0x10000 {
            let offset = point - 0x10000;
            units.push(0xD800 | (offset >> 10) as u16);
            units.push(0xDC00 | (offset & 0x3FF) as u16);
        } else {
            units.push(point as u16);
        }
        index += length;
    }
    units
}

fn is_root(id: u64) -> bool {
    id & MFT_RECORD_MASK == 5
}

pub fn is_indexable(id: u64) -> bool {
    id & MFT_RECORD_MASK >= 16
}

fn record_number(id: u64) -> Option<usize> {
    usize::try_from(id & MFT_RECORD_MASK)
        .ok()
        .filter(|&record| record < MAX_RECORDS)
}

impl Catalog {
    pub fn new(journal_id: u64, cursor: i64) -> Self {
        Self {
            journal_id,
            cursor,
            entries: Vec::new(),
            slots: Vec::new(),
            extra: HashMap::new(),
            names: Vec::new(),
            free: Vec::new(),
            dirty: Vec::new(),
            changed: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.entries.len() - self.free.len()
    }

    fn position(&self, id: u64) -> Option<usize> {
        let slot = *self.slots.get(record_number(id)?)?;
        let position = slot.checked_sub(1)? as usize;
        (self.entries[position].id == id).then_some(position)
    }

    pub fn is_directory(&self, id: u64) -> Option<bool> {
        self.position(id)
            .map(|position| self.entries[position].directory)
    }

    pub fn is_multi_link(&self, id: u64) -> bool {
        let Some(number) = record_number(id) else {
            return false;
        };
        self.position(id).is_some() && self.extra.contains_key(&(number as u32))
    }

    fn name(&self, entry: &Entry) -> &[u8] {
        &self.names[entry.start as usize..entry.start as usize + usize::from(entry.length)]
    }

    pub fn content_slots(&self, extensions: &[String], limit: usize) -> Vec<Slot> {
        let mut out = Vec::with_capacity(limit.min(256));
        let mut noise_cache = FastU32Map::default();
        let mut ext_buf = [0u8; 10];
        for (position, entry) in self.entries.iter().enumerate() {
            if entry.id == FREE || entry.directory {
                continue;
            }
            let raw = self.name(entry);
            let Some(dot) = raw.iter().rposition(|&b| b == b'.') else {
                continue;
            };
            let ext_raw = &raw[dot + 1..];
            if ext_raw.is_empty()
                || ext_raw.len() > ext_buf.len()
                || !ext_raw.iter().all(u8::is_ascii_alphanumeric)
            {
                continue;
            }
            for (dst, &src) in ext_buf.iter_mut().zip(ext_raw.iter()) {
                *dst = src.to_ascii_lowercase();
            }
            let Ok(ext) = std::str::from_utf8(&ext_buf[..ext_raw.len()]) else {
                continue;
            };
            let matched = if extensions.is_empty() {
                crate::content::is_supported_extension(ext)
            } else {
                extensions.iter().any(|wanted| wanted == ext)
            };
            if !matched {
                continue;
            }
            if self.dir_noise(entry.parent, &mut noise_cache) != 0 {
                continue;
            }
            out.push(Slot(position as u32));
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    fn dir_noise(&self, mut parent: u64, cache: &mut FastU32Map) -> u8 {
        let mut chain = [(0u32, 0u8); 16];
        let mut depth = 0usize;
        let mut inherited = 0u8;
        let mut buf = [0u8; 32];
        while depth < chain.len() {
            if is_root(parent) {
                break;
            }
            let Some(next) = self.position(parent) else {
                break;
            };
            let key = next as u32;
            if let Some(&cached) = cache.get(&key) {
                inherited = cached;
                break;
            }
            let dir = &self.entries[next];
            if !dir.directory {
                break;
            }
            let raw = self.name(dir);
            let mut own = 0u8;
            if raw.len() <= buf.len() && raw.is_ascii() {
                for (dst, &src) in buf.iter_mut().zip(raw.iter()) {
                    *dst = src.to_ascii_lowercase();
                }
                if let Ok(text) = std::str::from_utf8(&buf[..raw.len()]) {
                    own = segment_noise(text);
                }
            }
            chain[depth] = (key, own);
            depth += 1;
            if own == 2 {
                inherited = 2;
                break;
            }
            parent = dir.parent;
        }
        let mut acc = inherited;
        for &(key, own) in chain[..depth].iter().rev() {
            acc = acc.max(own);
            cache.insert(key, acc);
        }
        acc
    }

    fn quick_noise(&self, position: usize, folded_leaf: &str, cache: &mut FastU32Map) -> u8 {
        let leaf = file_noise(folded_leaf).max(segment_noise(folded_leaf));
        if leaf == 2 {
            return 2;
        }
        let Some(entry) = self.entries.get(position).filter(|entry| entry.id != FREE) else {
            return leaf;
        };
        leaf.max(self.dir_noise(entry.parent, cache))
    }

    fn is_dirty(&self, position: usize) -> bool {
        self.dirty
            .get(position / 64)
            .is_some_and(|word| word >> (position % 64) & 1 != 0)
    }

    fn mark(&mut self, position: usize) {
        if self.dirty.len() <= position / 64 {
            self.dirty.resize(position / 64 + 1, 0);
        }
        let word = &mut self.dirty[position / 64];
        if *word >> (position % 64) & 1 == 0 {
            *word |= 1 << (position % 64);
            self.changed.push(position as u32);
        }
    }

    fn allocate(&mut self, entry: Entry) -> usize {
        let position = match self.free.pop() {
            Some(position) => {
                self.entries[position as usize] = entry;
                position as usize
            }
            None => {
                self.entries.push(entry);
                self.entries.len() - 1
            }
        };
        self.mark(position);
        position
    }

    fn free_position(&mut self, position: usize) {
        let entry = &mut self.entries[position];
        entry.id = FREE;
        entry.length = 0;
        self.free.push(position as u32);
        self.mark(position);
    }

    fn clear_number(&mut self, number: usize) {
        if let Some(slot) = self.slots.get_mut(number) {
            let head = *slot;
            *slot = 0;
            if let Some(position) = head.checked_sub(1) {
                self.free_position(position as usize);
            }
        }
        if let Some(positions) = self.extra.remove(&(number as u32)) {
            for position in positions {
                self.free_position(position as usize);
            }
        }
    }

    fn has_link(&self, number: usize, id: u64, parent: u64, encoded: &[u8]) -> bool {
        let Some(head) = self
            .slots
            .get(number)
            .and_then(|slot| slot.checked_sub(1))
            .map(|position| position as usize)
        else {
            return false;
        };
        let matches = |position: usize| {
            let entry = &self.entries[position];
            entry.id == id && entry.parent == parent && self.name(entry) == encoded
        };
        if matches(head) {
            return true;
        }
        self.extra
            .get(&(number as u32))
            .is_some_and(|positions| positions.iter().any(|&position| matches(position as usize)))
    }

    pub fn insert_link(&mut self, record: Record) {
        if !is_indexable(record.id) {
            return;
        }
        let Some(number) = record_number(record.id) else {
            return;
        };
        if number >= self.slots.len() {
            self.slots.resize(number + 1, 0);
        }
        let mut encoded = Vec::with_capacity(record.name.len());
        encode(&record.name, &mut encoded);
        if let Some(head) = self.slots[number].checked_sub(1) {
            let head = head as usize;
            if self.entries[head].id != record.id {
                self.clear_number(number);
            } else if record.directory || self.entries[head].directory {
                let start = self.names.len();
                self.names.extend_from_slice(&encoded);
                self.entries[head] = Entry {
                    id: record.id,
                    parent: record.parent,
                    start: start as u32,
                    length: encoded.len() as u16,
                    directory: record.directory,
                };
                self.mark(head);
                return;
            } else if self.has_link(number, record.id, record.parent, &encoded) {
                return;
            } else {
                let start = self.names.len();
                self.names.extend_from_slice(&encoded);
                let position = self.allocate(Entry {
                    id: record.id,
                    parent: record.parent,
                    start: start as u32,
                    length: encoded.len() as u16,
                    directory: false,
                });
                self.extra
                    .entry(number as u32)
                    .or_default()
                    .push(position as u32);
                return;
            }
        }
        let start = self.names.len();
        self.names.extend_from_slice(&encoded);
        let position = self.allocate(Entry {
            id: record.id,
            parent: record.parent,
            start: start as u32,
            length: encoded.len() as u16,
            directory: record.directory,
        });
        self.slots[number] = position as u32 + 1;
    }

    pub fn insert(&mut self, record: Record) {
        if !is_indexable(record.id) {
            return;
        }
        let Some(number) = record_number(record.id) else {
            return;
        };
        if number < self.slots.len() && self.slots[number] != 0 {
            self.clear_number(number);
        }
        self.insert_link(record);
    }

    pub fn replace_links(&mut self, id: u64, records: Vec<Record>) -> bool {
        if !is_indexable(id) {
            return false;
        }
        let Some(number) = record_number(id) else {
            return false;
        };
        if records.is_empty() {
            return self.remove(id);
        }
        let mut desired: Vec<(u64, bool, Vec<u8>)> = Vec::with_capacity(records.len());
        for record in &records {
            let mut encoded = Vec::with_capacity(record.name.len());
            encode(&record.name, &mut encoded);
            let key = (record.parent, record.directory, encoded);
            if !desired.contains(&key) {
                desired.push(key);
            }
        }
        let mut current = Vec::new();
        if let Some(head) = self.position(id) {
            let entry = &self.entries[head];
            current.push((entry.parent, entry.directory, self.name(entry).to_vec()));
            if let Some(extra) = self.extra.get(&(number as u32)) {
                for &position in extra {
                    let entry = &self.entries[position as usize];
                    if entry.id == id {
                        current.push((entry.parent, entry.directory, self.name(entry).to_vec()));
                    }
                }
            }
        }
        if current.len() == desired.len() && current.iter().all(|item| desired.contains(item)) {
            return false;
        }
        if number < self.slots.len() && self.slots[number] != 0 {
            self.clear_number(number);
        }
        for record in records {
            self.insert_link(record);
        }
        true
    }

    pub fn remove(&mut self, id: u64) -> bool {
        if self.position(id).is_none() {
            return false;
        }
        self.clear_number(record_number(id).unwrap());
        true
    }

    pub fn apply(&mut self, record: Record) -> bool {
        if record.reason & FILE_DELETE != 0 {
            self.remove(record.id)
        } else if record.reason & RENAME_NEW_NAME != 0
            || record.reason & (FILE_CREATE | RENAME_OLD_NAME) == FILE_CREATE
        {
            if self.position(record.id).is_some_and(|position| {
                let entry = &self.entries[position];
                let mut name = Vec::with_capacity(record.name.len());
                encode(&record.name, &mut name);
                entry.parent == record.parent
                    && entry.directory == record.directory
                    && self.name(entry) == name.as_slice()
            }) {
                return false;
            }
            self.insert(record);
            true
        } else {
            false
        }
    }

    pub fn remove_unreachable(&mut self) {
        const UNKNOWN: u8 = 0;
        const REACHABLE: u8 = 1;
        const UNREACHABLE: u8 = 2;
        const VISITING: u8 = 3;
        let mut state = vec![UNKNOWN; self.entries.len()];
        let mut chain = Vec::new();
        for position in 0..self.entries.len() {
            if !self.entries[position].directory
                || self.entries[position].id == FREE
                || state[position] != UNKNOWN
            {
                continue;
            }
            let mut current = position;
            let valid = loop {
                match state[current] {
                    REACHABLE => break true,
                    UNREACHABLE | VISITING => break false,
                    _ => {}
                }
                state[current] = VISITING;
                chain.push(current);
                let parent = self.entries[current].parent;
                if is_root(parent) {
                    break true;
                }
                match self.position(parent) {
                    Some(next) if self.entries[next].directory => current = next,
                    _ => break false,
                }
            };
            let mark = if valid { REACHABLE } else { UNREACHABLE };
            for visited in chain.drain(..) {
                state[visited] = mark;
            }
        }
        let keep: Vec<bool> = self
            .entries
            .iter()
            .map(|entry| {
                entry.id != FREE
                    && (is_root(entry.parent)
                        || self
                            .position(entry.parent)
                            .is_some_and(|parent| state[parent] == REACHABLE))
            })
            .collect();
        drop(state);
        self.compact(&keep);
    }

    fn compact(&mut self, keep: &[bool]) {
        let count = keep.iter().filter(|&&kept| kept).count();
        let bytes = self
            .entries
            .iter()
            .zip(keep)
            .filter(|(_, kept)| **kept)
            .map(|(entry, _)| usize::from(entry.length))
            .sum();
        let mut entries = Vec::with_capacity(count);
        let mut names = Vec::with_capacity(bytes);
        let mut highest = 0;
        for (entry, _) in self.entries.iter().zip(keep).filter(|(_, kept)| **kept) {
            let start = names.len() as u32;
            names.extend_from_slice(self.name(entry));
            highest = highest.max(record_number(entry.id).unwrap() + 1);
            entries.push(Entry { start, ..*entry });
        }
        let mut slots = vec![0; highest];
        let mut extra: HashMap<u32, Vec<u32>> = HashMap::new();
        for (position, entry) in entries.iter().enumerate() {
            let number = record_number(entry.id).unwrap();
            if slots[number] == 0 {
                slots[number] = position as u32 + 1;
            } else {
                extra
                    .entry(number as u32)
                    .or_default()
                    .push(position as u32);
            }
        }
        extra.shrink_to_fit();
        for list in extra.values_mut() {
            list.shrink_to_fit();
        }
        self.entries = entries;
        self.names = names;
        self.slots = slots;
        self.extra = extra;
        self.free = Vec::new();
        self.dirty = Vec::new();
        self.changed = Vec::new();
    }

    pub fn path_components(&self, slot: Slot) -> Option<Vec<Component>> {
        let mut parts = Vec::new();
        let mut position = slot.0 as usize;
        loop {
            let entry = self
                .entries
                .get(position)
                .filter(|entry| entry.id != FREE)?;
            if parts.len() > 4096 {
                return None;
            }
            parts.push(Component {
                id: entry.id,
                name: decode(self.name(entry)),
                directory: entry.directory,
            });
            if is_root(entry.parent) {
                break;
            }
            position = self
                .position(entry.parent)
                .filter(|&parent| self.entries[parent].directory)?;
        }
        parts.reverse();
        Some(parts)
    }

    fn resolves(&self, slot: Slot) -> bool {
        let mut position = slot.0 as usize;
        for _ in 0..4096 {
            let Some(entry) = self.entries.get(position).filter(|entry| entry.id != FREE) else {
                return false;
            };
            if is_root(entry.parent) {
                return true;
            }
            match self.position(entry.parent) {
                Some(parent) if self.entries[parent].directory => position = parent,
                _ => return false,
            }
        }
        false
    }

    pub fn path(&self, root: &str, slot: Slot) -> Option<PathBuf> {
        let mut path = PathBuf::from(root);
        for part in self.path_components(slot)? {
            path.push(OsString::from_wide(&part.name));
        }
        Some(path)
    }

    pub fn counts(&self) -> (usize, usize) {
        let directories = self
            .entries
            .iter()
            .filter(|entry| entry.directory && entry.id != FREE)
            .count();
        (self.len() - directories, directories)
    }

    pub fn shrink_to_fit(&mut self) {
        self.entries.shrink_to_fit();
        self.slots.shrink_to_fit();
        self.extra.shrink_to_fit();
        for list in self.extra.values_mut() {
            list.shrink_to_fit();
        }
        self.names.shrink_to_fit();
        self.free.shrink_to_fit();
        if self.dirty.is_empty() {
            self.dirty = Vec::new();
        } else {
            self.dirty.shrink_to_fit();
        }
        if self.changed.is_empty() {
            self.changed = Vec::new();
        } else {
            self.changed.shrink_to_fit();
        }
    }

    fn order(&self, left: (&[u8], u32), right: (&[u8], u32)) -> std::cmp::Ordering {
        left.0.cmp(right.0).then_with(|| {
            let (left, right) = (
                &self.entries[left.1 as usize],
                &self.entries[right.1 as usize],
            );
            let left_raw = self.name(left);
            let right_raw = self.name(right);
            let name_cmp = if left_raw.is_ascii() && right_raw.is_ascii() {
                left_raw.cmp(right_raw)
            } else {
                decode(left_raw).cmp(&decode(right_raw))
            };
            name_cmp
                .then(left.id.cmp(&right.id))
                .then(left.parent.cmp(&right.parent))
        })
    }

    fn folded(&self, positions: impl Iterator<Item = u32>) -> (Vec<u8>, Vec<(u32, u32, u32)>) {
        let hint = positions.size_hint().0;
        let mut folded = Vec::with_capacity(if hint == self.entries.len() {
            self.names.len()
        } else {
            hint.saturating_mul(24)
        });
        let mut rows = Vec::with_capacity(hint.min(self.entries.len()));
        for position in positions {
            let entry = &self.entries[position as usize];
            if entry.id == FREE {
                continue;
            }
            let start = folded.len() as u32;
            fold_into(self.name(entry), &mut folded);
            rows.push((position, start, folded.len() as u32));
        }
        let text = |&(_, start, end): &(u32, u32, u32)| &folded[start as usize..end as usize];
        rows.sort_unstable_by(|left, right| {
            self.order((text(left), left.0), (text(right), right.0))
        });
        (folded, rows)
    }

    pub fn search_index(&mut self) -> SearchIndex {
        self.dirty = Vec::new();
        self.changed = Vec::new();
        self.shrink_to_fit();
        let (folded, rows) = self.folded(0..self.entries.len() as u32);
        let mut names = Vec::with_capacity(folded.len() + rows.len());
        let mut ends = Vec::with_capacity(rows.len());
        let mut slots = Vec::with_capacity(rows.len());
        for &(position, start, end) in &rows {
            names.extend_from_slice(&folded[start as usize..end as usize]);
            ends.push(names.len() as u32);
            names.push(0);
            slots.push(position);
        }
        drop(rows);
        drop(folded);
        names.shrink_to_fit();
        ends.shrink_to_fit();
        slots.shrink_to_fit();
        SearchIndex {
            names,
            ends,
            slots,
            delta_names: Vec::new(),
            delta: Vec::new(),
        }
    }

    pub fn read(file: std::fs::File) -> io::Result<Self> {
        let length = file.metadata()?.len();
        let mut reader = BufReader::new(file);
        let header = read_array::<32>(&mut reader)?;
        let count = u64::from_le_bytes(header[24..32].try_into().unwrap());
        if &header[..8] != MAGIC || count > length.saturating_sub(32) / 21 {
            return Err(invalid_data());
        }
        let record_limit = (count as usize).saturating_mul(16).max(1 << 22);
        let journal_id = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let cursor = i64::from_le_bytes(header[16..24].try_into().unwrap());
        let mut catalog = Self::new(journal_id, cursor);
        catalog
            .entries
            .try_reserve(count as usize)
            .map_err(io::Error::other)?;
        for _ in 0..count {
            let record = read_array::<19>(&mut reader)?;
            let name_length = u16::from_le_bytes(record[17..19].try_into().unwrap());
            if name_length == 0 || name_length > 255 || record[16] > 1 {
                return Err(invalid_data());
            }
            let mut bytes = [0; 510];
            reader.read_exact(&mut bytes[..usize::from(name_length) * 2])?;
            let name = bytes[..usize::from(name_length) * 2]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes(pair.try_into().unwrap()))
                .collect::<Vec<_>>();
            validate_name(&name)?;
            let id = u64::from_le_bytes(record[..8].try_into().unwrap());
            let number = record_number(id)
                .filter(|&number| number < record_limit)
                .ok_or_else(invalid_data)?;
            let directory = record[16] != 0;
            if !is_indexable(id) {
                return Err(invalid_data());
            }
            if let Some(&slot) = catalog.slots.get(number)
                && let Some(position) = slot.checked_sub(1)
            {
                let existing = &catalog.entries[position as usize];
                if existing.id != id || directory || existing.directory {
                    return Err(invalid_data());
                }
            }
            catalog.insert_link(Record {
                id,
                parent: u64::from_le_bytes(record[8..16].try_into().unwrap()),
                reason: 0,
                directory,
                name,
            });
        }
        if reader.read(&mut [0; 1])? != 0 {
            return Err(invalid_data());
        }
        Ok(catalog)
    }

    pub fn write(&self, file: &std::fs::File) -> io::Result<()> {
        let mut writer = BufWriter::new(file);
        writer.write_all(MAGIC)?;
        writer.write_all(&self.journal_id.to_le_bytes())?;
        writer.write_all(&self.cursor.to_le_bytes())?;
        writer.write_all(&(self.len() as u64).to_le_bytes())?;
        for entry in self.entries.iter().filter(|entry| entry.id != FREE) {
            let name = decode(self.name(entry));
            writer.write_all(&entry.id.to_le_bytes())?;
            writer.write_all(&entry.parent.to_le_bytes())?;
            writer.write_all(&[u8::from(entry.directory)])?;
            writer.write_all(&(name.len() as u16).to_le_bytes())?;
            for unit in &name {
                writer.write_all(&unit.to_le_bytes())?;
            }
        }
        writer.flush()?;
        file.sync_all()
    }
}

impl SearchIndex {
    pub fn update(&mut self, catalog: &mut Catalog) {
        if catalog.changed.len() > DELTA_LIMIT.max(self.slots.len() / 32) {
            catalog.remove_unreachable();
            *self = catalog.search_index();
        } else {
            (self.delta_names, self.delta) = catalog.folded(catalog.changed.iter().copied());
        }
    }

    pub fn matching_ids<'a>(
        &'a self,
        catalog: &'a Catalog,
        query: &str,
    ) -> impl Iterator<Item = Slot> + 'a {
        let query = Query::parse(query);
        let pattern = query.pattern().to_owned();
        let finder = Finder::new(pattern.as_bytes()).into_owned();
        let blocked = pattern.as_bytes().contains(&0);
        let delta: Vec<(&[u8], u32)> = self
            .delta
            .iter()
            .map(|&(slot, start, end)| (&self.delta_names[start as usize..end as usize], slot))
            .filter(|(name, _)| !blocked && finder.find(name).is_some() && query.accepts(name))
            .collect();
        let main = Scan {
            index: self,
            finder,
            position: if blocked { self.names.len() } else { 0 },
            row: 0,
        }
        .filter(move |&(name, slot)| query.accepts(name) && !catalog.is_dirty(slot as usize));
        Merge {
            catalog,
            main: main.peekable(),
            delta: delta.into_iter().peekable(),
        }
    }

    pub fn search(&self, catalog: &Catalog, root: &str, query: &str, limit: usize) -> Matches {
        let mut matches = Matches {
            total: 0,
            paths: Vec::new(),
        };
        for slot in self.matching_ids(catalog, query) {
            if matches.paths.len() < limit {
                let Some(path) = catalog.path(root, slot) else {
                    continue;
                };
                matches.paths.push(path);
            } else if !catalog.resolves(slot) {
                continue;
            }
            matches.total += 1;
        }
        matches
    }

    pub fn ranked_ids(&self, catalog: &Catalog, query: &str, limit: usize) -> Vec<Slot> {
        if limit == 0 {
            return Vec::new();
        }
        let parsed = Query::parse(query);
        let pattern = parsed.pattern().to_owned();
        if pattern.as_bytes().contains(&0) {
            return Vec::new();
        }
        let finder = Finder::new(pattern.as_bytes()).into_owned();
        let needle = parsed.text.as_str();
        let mut heap: BinaryHeap<(u8, u8, u16, u32)> = BinaryHeap::with_capacity(limit + 1);
        let mut dir_cache = FastU32Map::default();
        let mut consider = |name_bytes: &[u8], slot: u32| {
            if !parsed.accepts(name_bytes) {
                return;
            }
            let Ok(folded) = std::str::from_utf8(name_bytes) else {
                return;
            };
            let entry = &catalog.entries[slot as usize];
            if entry.id == FREE {
                return;
            }
            let tier = match_tier(folded, needle, entry.directory);
            let len = name_bytes.len().min(usize::from(u16::MAX)) as u16;
            if heap.len() == limit
                && let Some(&(worst_noise, worst_tier, worst_len, _)) = heap.peek()
            {
                if worst_noise == 0 && (tier, len) >= (worst_tier, worst_len) {
                    return;
                }
                let leaf_noise = file_noise(folded).max(segment_noise(folded));
                if (leaf_noise, tier, len) >= (worst_noise, worst_tier, worst_len) {
                    return;
                }
            }
            let noise = catalog.quick_noise(slot as usize, folded, &mut dir_cache);
            let key = (noise, tier, len, slot);
            if heap.len() < limit {
                heap.push(key);
            } else if let Some(&worst) = heap.peek()
                && key < worst
            {
                heap.pop();
                heap.push(key);
            }
        };

        if pattern.len() == 1 && parsed.extensions.is_empty() {
            let lead = pattern.as_bytes()[0];
            let start_row = self.first_row_ge(lead);
            for row in start_row..self.ends.len() {
                let start = if row == 0 {
                    0
                } else {
                    self.ends[row - 1] as usize + 1
                };
                let end = self.ends[row] as usize;
                let name_bytes = &self.names[start..end];
                if name_bytes.first().copied() != Some(lead) {
                    break;
                }
                let slot = self.slots[row];
                if !catalog.is_dirty(slot as usize) {
                    consider(name_bytes, slot);
                }
            }
        } else {
            let mut scan = Scan {
                index: self,
                finder,
                position: 0,
                row: 0,
            };
            for (name_bytes, slot) in &mut scan {
                if !catalog.is_dirty(slot as usize) {
                    consider(name_bytes, slot);
                }
            }
        }
        let delta_finder = Finder::new(pattern.as_bytes());
        for &(slot, start, end) in &self.delta {
            let name_bytes = &self.delta_names[start as usize..end as usize];
            if delta_finder.find(name_bytes).is_some() {
                consider(name_bytes, slot);
            }
        }

        let mut ranked: Vec<_> = heap.into_vec();
        ranked.sort_unstable_by(|a, b| {
            (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)).then_with(|| {
                let left = &catalog.entries[a.3 as usize];
                let right = &catalog.entries[b.3 as usize];
                catalog
                    .name(left)
                    .cmp(catalog.name(right))
                    .then(left.id.cmp(&right.id))
            })
        });
        ranked
            .into_iter()
            .map(|(_, _, _, slot)| Slot(slot))
            .collect()
    }

    fn first_row_ge(&self, lead: u8) -> usize {
        let mut lo = 0usize;
        let mut hi = self.ends.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let start = if mid == 0 {
                0
            } else {
                self.ends[mid - 1] as usize + 1
            };
            let end = self.ends[mid] as usize;
            let first = self.names[start..end].first().copied().unwrap_or(0);
            if first < lead {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    pub fn fuzzy_ids(&self, catalog: &Catalog, query: &str, limit: usize) -> Vec<Slot> {
        let query = Query::parse(query);
        let tokens: Vec<&[u8]> = query
            .text
            .split_whitespace()
            .filter(|token| !token.is_empty())
            .map(str::as_bytes)
            .collect();
        if tokens.len() != 1 || limit == 0 || tokens[0].len() < 2 {
            return Vec::new();
        }
        let token = tokens[0];
        let first = token[0];
        let rest = &token[1..];
        let mut best: BinaryHeap<Reverse<(i32, u32)>> = BinaryHeap::with_capacity(limit + 1);
        let mut dir_cache = FastU32Map::default();
        let mut push = |name: &[u8], slot: u32, first_pos: Option<usize>| {
            if !query.accepts(name) {
                return;
            }
            let matched = match first_pos {
                Some(pos) => crate::fuzzy::is_subsequence(rest, &name[pos + 1..]),
                None => crate::fuzzy::is_subsequence(token, name),
            };
            if !matched {
                return;
            }
            let Some(raw_score) = crate::fuzzy::score_subsequence(token, name) else {
                return;
            };
            if best.len() == limit
                && let Some(&Reverse((min_score, _))) = best.peek()
                && raw_score <= min_score
            {
                return;
            }
            let noise = std::str::from_utf8(name).map_or(0, |folded| {
                catalog.quick_noise(slot as usize, folded, &mut dir_cache)
            });
            let score = raw_score - i32::from(noise) * 45;
            if best.len() < limit {
                best.push(Reverse((score, slot)));
            } else if let Some(&Reverse((min_score, _))) = best.peek()
                && score > min_score
            {
                best.pop();
                best.push(Reverse((score, slot)));
            }
        };

        let names = &self.names;
        let ends = &self.ends;
        let mut position = 0usize;
        let mut row = 0usize;
        while position < names.len() {
            let Some(offset) = memchr::memchr(first, &names[position..]) else {
                break;
            };
            let found = position + offset;
            let mut step = 0;
            while ends[row] as usize <= found {
                row += 1;
                step += 1;
                if step == 8 {
                    row += ends[row..].partition_point(|&end| end as usize <= found);
                    break;
                }
            }
            let start = if row == 0 {
                0
            } else {
                ends[row - 1] as usize + 1
            };
            let end = ends[row] as usize;
            let slot = self.slots[row];
            if !catalog.is_dirty(slot as usize) {
                push(&names[start..end], slot, Some(found - start));
            }
            row += 1;
            position = end + 1;
        }

        for &(slot, start, end) in &self.delta {
            push(&self.delta_names[start as usize..end as usize], slot, None);
        }

        let mut ranked: Vec<(i32, u32)> = best.into_iter().map(|Reverse(pair)| pair).collect();
        ranked.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| {
                let left = &catalog.entries[a.1 as usize];
                let right = &catalog.entries[b.1 as usize];
                catalog
                    .name(left)
                    .cmp(catalog.name(right))
                    .then(left.id.cmp(&right.id))
            })
        });
        ranked.into_iter().map(|(_, slot)| Slot(slot)).collect()
    }
}

struct Scan<'a> {
    index: &'a SearchIndex,
    finder: Finder<'static>,
    position: usize,
    row: usize,
}

impl<'a> Iterator for Scan<'a> {
    type Item = (&'a [u8], u32);

    fn next(&mut self) -> Option<Self::Item> {
        let names = &self.index.names;
        let ends = &self.index.ends;
        if self.position >= names.len() {
            return None;
        }
        let found = self.position + self.finder.find(&names[self.position..])?;
        let mut row = self.row;
        let mut step = 0;
        while ends[row] as usize <= found {
            row += 1;
            step += 1;
            if step == 8 {
                row += ends[row..].partition_point(|&end| end as usize <= found);
                break;
            }
        }
        let start = if row == 0 {
            0
        } else {
            ends[row - 1] as usize + 1
        };
        let end = ends[row] as usize;
        self.row = row + 1;
        self.position = end + 1;
        Some((&names[start..end], self.index.slots[row]))
    }
}

struct Merge<'a, M: Iterator<Item = (&'a [u8], u32)>> {
    catalog: &'a Catalog,
    main: std::iter::Peekable<M>,
    delta: std::iter::Peekable<std::vec::IntoIter<(&'a [u8], u32)>>,
}

impl<'a, M: Iterator<Item = (&'a [u8], u32)>> Iterator for Merge<'a, M> {
    type Item = Slot;

    fn next(&mut self) -> Option<Slot> {
        let take_delta = match (self.main.peek(), self.delta.peek()) {
            (None, None) => return None,
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (Some(&main), Some(&delta)) => self.catalog.order(delta, main).is_lt(),
        };
        let next = if take_delta {
            self.delta.next()
        } else {
            self.main.next()
        };
        next.map(|(_, slot)| Slot(slot))
    }
}

fn read_array<const SIZE: usize>(reader: &mut impl Read) -> io::Result<[u8; SIZE]> {
    let mut bytes = [0; SIZE];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub fn invalid_data() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Dữ liệu chỉ mục hoặc nhật ký không hợp lệ",
    )
}

pub fn validate_name(name: &[u16]) -> io::Result<()> {
    if name.is_empty()
        || name.len() > 255
        || name == [46]
        || name == [46, 46]
        || name.iter().any(|unit| matches!(unit, 0 | 47 | 58 | 92))
    {
        return Err(invalid_data());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: u64, parent: u64, directory: bool, name: &str, reason: u32) -> Record {
        Record {
            id,
            parent,
            reason,
            directory,
            name: name.encode_utf16().collect(),
        }
    }

    #[test]
    fn limits_returned_paths_but_counts_all_accent_insensitive_matches() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(21, 5, false, "Đồ đạc.txt", 0));
        catalog.insert(record(22, 5, false, "a-do.txt", 0));
        catalog.insert(record(23, 5, false, "z-do.txt", 0));
        catalog.insert(record(24, 5, true, "elsewhere", 0));

        let matches = full(&mut catalog, "D:\\", "ĐỒ", 2);

        assert_eq!(matches.total, 3);
        assert_eq!(
            matches.paths,
            [
                PathBuf::from(r"D:\a-do.txt"),
                PathBuf::from(r"D:\Đồ đạc.txt")
            ]
        );
    }

    #[test]
    fn parses_extensions_out_of_the_query() {
        let query = Query::parse("Báo cáo .PDF *.docx .pdf");
        assert_eq!(query.text, "bao cao");
        assert_eq!(query.extensions, [".pdf", ".docx"]);
        assert_eq!(Query::parse("a  b").text, "a  b");
        assert!(Query::parse("v1.2 ...").extensions.is_empty());
    }

    #[test]
    fn filters_matches_by_extension_with_or_without_name_text() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(21, 5, false, "Báo cáo.pdf", 0));
        catalog.insert(record(22, 5, false, "Báo cáo.docx", 0));
        catalog.insert(record(23, 5, false, "notes.pdf", 0));
        catalog.insert(record(24, 5, true, "báo cáo.pdf.d", 0));

        let named = full(&mut catalog, "D:\\", "báo cáo .pdf", 20);
        assert_eq!(named.paths, [PathBuf::from(r"D:\Báo cáo.pdf")]);
        let only = full(&mut catalog, "D:\\", ".pdf", 20);
        assert_eq!(only.total, 2);
        let several = full(&mut catalog, "D:\\", "cáo .pdf .docx", 20);
        assert_eq!(several.total, 2);
    }

    #[test]
    fn resolves_children_after_renaming_a_parent_and_removing_a_file() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(21, 5, true, "first", 0));
        catalog.insert(record(22, 21, false, "file.txt", 0));
        catalog.apply(record(21, 5, true, "first", RENAME_OLD_NAME));
        catalog.apply(record(21, 5, true, "second", RENAME_NEW_NAME));
        let renamed = full(&mut catalog, "D:\\", "file", 20);
        assert_eq!(renamed.paths, [PathBuf::from(r"D:\second\file.txt")]);

        catalog.apply(record(22, 5, false, "file.txt", RENAME_NEW_NAME));
        let moved = full(&mut catalog, "D:\\", "file", 20);
        assert_eq!(moved.paths, [PathBuf::from(r"D:\file.txt")]);

        catalog.apply(record(22, 5, false, "file.txt", FILE_DELETE));
        assert_eq!(full(&mut catalog, "D:\\", "file", 20).total, 0);
    }

    #[test]
    fn keeps_names_with_unpaired_surrogates_and_supplementary_characters() {
        let names: [&[u16]; 3] = [&[0xD800, 0x61], &[0x61, 0xDC00], &[0xD83D, 0xDE00, 0xE9]];
        for name in names {
            let mut bytes = Vec::new();
            encode(name, &mut bytes);
            assert_eq!(decode(&bytes), name);
        }
    }

    #[test]
    fn orders_equal_folded_names_by_original_utf16_units() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(21, 5, false, "x\u{FF21}", 0));
        catalog.insert(record(22, 5, false, "x\u{1F600}", 0));
        catalog.insert(record(23, 5, false, "X\u{FF21}", 0));
        let index = catalog.search_index();
        let ids: Vec<u64> = index
            .matching_ids(&catalog, "x")
            .map(|slot| catalog.path_components(slot).unwrap()[0].id)
            .collect();
        assert_eq!(ids, [23, 21, 22]);
    }

    #[test]
    fn replaces_a_reused_record_and_drops_orphans() {
        let mut catalog = Catalog::new(1, 0);
        let reused = (1 << 48) | 22;
        catalog.insert(record(21, 5, true, "folder", 0));
        catalog.insert(record(22, 21, false, "old.txt", 0));
        catalog.insert(record(23, 99, false, "orphan.txt", 0));
        catalog.insert(record(24, 23, true, "loop", 0));
        catalog.insert(record(reused, 21, false, "new.txt", 0));
        assert!(!catalog.apply(record(22, 21, false, "old.txt", FILE_DELETE)));
        catalog.remove_unreachable();
        assert_eq!(catalog.counts(), (1, 1));
        let found = full(&mut catalog, "D:\\", "txt", 20);
        assert_eq!(found.paths, [PathBuf::from(r"D:\folder\new.txt")]);
    }

    #[test]
    fn writes_and_reads_the_same_catalog() {
        let mut catalog = Catalog::new(7, 42);
        catalog.insert(record(21, 5, true, "Thư mục", 0));
        catalog.insert(record(22, 21, false, "Đồ án.docx", 0));
        let path = std::env::temp_dir().join(format!("gonavo-catalog-{}.bin", std::process::id()));
        catalog
            .write(&std::fs::File::create(&path).unwrap())
            .unwrap();
        let mut loaded = Catalog::read(std::fs::File::open(&path).unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            (loaded.journal_id, loaded.cursor, loaded.counts()),
            (7, 42, (1, 1))
        );
        let index = loaded.search_index();
        let found = index.search(&loaded, "D:\\", "do an", 20);
        assert_eq!(found.paths, [PathBuf::from(r"D:\Thư mục\Đồ án.docx")]);
    }

    fn full(catalog: &mut Catalog, root: &str, query: &str, limit: usize) -> Matches {
        let index = catalog.search_index();
        index.search(catalog, root, query, limit)
    }

    #[test]
    fn incremental_updates_match_a_full_rebuild() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(21, 5, true, "Dự án", 0));
        for id in 22..60 {
            catalog.insert(record(id, 21, false, &format!("tệp {id}.txt"), 0));
        }
        let mut index = catalog.search_index();
        catalog.apply(record(22, 21, false, "tệp 22.txt", FILE_DELETE));
        catalog.apply(record(23, 5, false, "Ảnh tệp.png", RENAME_NEW_NAME));
        catalog.apply(record(70, 21, false, "aa tệp mới.txt", FILE_CREATE));
        catalog.apply(record(71, 21, false, "zz tệp mới.txt", FILE_CREATE));
        catalog.apply(record(21, 5, true, "Đổi tên", RENAME_NEW_NAME));
        index.update(&mut catalog);
        let incremental = index.search(&catalog, "D:\\", "tep", 100);
        let rebuilt = full(&mut catalog, "D:\\", "tep", 100);
        assert_eq!(incremental.total, 39);
        assert_eq!(incremental.paths, rebuilt.paths);
        assert_eq!(
            incremental.paths[0],
            PathBuf::from(r"D:\Đổi tên\aa tệp mới.txt")
        );
        assert!(
            !incremental
                .paths
                .contains(&PathBuf::from(r"D:\Dự án\tệp 22.txt"))
        );
    }

    #[test]
    fn skips_entries_whose_parent_was_removed_before_a_rebuild() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(21, 5, true, "folder", 0));
        catalog.insert(record(22, 21, false, "inside.txt", 0));
        let mut index = catalog.search_index();
        catalog.apply(record(21, 5, true, "folder", FILE_DELETE));
        index.update(&mut catalog);
        assert_eq!(index.search(&catalog, "D:\\", "inside", 20).total, 0);
    }

    #[test]
    fn finds_names_at_row_boundaries_without_crossing_them() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(21, 5, false, "ab", 0));
        catalog.insert(record(22, 5, false, "cd", 0));
        catalog.insert(record(23, 5, false, "abcd", 0));
        assert_eq!(
            full(&mut catalog, "D:\\", "bc", 20).paths,
            [PathBuf::from(r"D:\abcd")]
        );
        assert_eq!(full(&mut catalog, "D:\\", "d", 20).total, 2);
        assert_eq!(full(&mut catalog, "D:\\", "a", 20).total, 2);
    }

    #[test]
    fn indexes_searches_updates_and_persists_hard_links() {
        let mut catalog = Catalog::new(3, 99);
        catalog.insert_link(record(20, 5, true, "release", 0));
        catalog.insert_link(record(21, 20, true, "deps", 0));
        catalog.insert_link(record(30, 21, false, "my_tool.exe", 0));
        catalog.insert_link(record(30, 20, false, "my-tool.exe", 0));
        catalog.insert_link(record(30, 20, false, "my-tool.exe", 0));
        catalog.remove_unreachable();
        assert_eq!(catalog.counts(), (2, 2));
        assert!(catalog.is_multi_link(30));

        let mut index = catalog.search_index();
        assert_eq!(
            index.search(&catalog, "D:\\", "my-tool.exe", 20).paths,
            [PathBuf::from(r"D:\release\my-tool.exe")]
        );
        assert_eq!(
            index.search(&catalog, "D:\\", "my_tool.exe", 20).paths,
            [PathBuf::from(r"D:\release\deps\my_tool.exe")]
        );

        let path = std::env::temp_dir().join(format!("gonavo-hardlink-{}.bin", std::process::id()));
        catalog
            .write(&std::fs::File::create(&path).unwrap())
            .unwrap();
        let mut loaded = Catalog::read(std::fs::File::open(&path).unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(loaded.counts(), (2, 2));
        assert_eq!(
            full(&mut loaded, "D:\\", "my-tool.exe", 20).paths,
            [PathBuf::from(r"D:\release\my-tool.exe")]
        );

        assert!(!catalog.replace_links(
            30,
            vec![
                record(30, 20, false, "my-tool.exe", 0),
                record(30, 21, false, "my_tool.exe", 0),
            ],
        ));
        assert!(catalog.replace_links(30, vec![record(30, 20, false, "my-tool.exe", 0)]));
        assert!(!catalog.is_multi_link(30));
        index.update(&mut catalog);
        assert_eq!(index.search(&catalog, "D:\\", "my_tool.exe", 20).total, 0);
        assert_eq!(
            index.search(&catalog, "D:\\", "my-tool.exe", 20).paths,
            [PathBuf::from(r"D:\release\my-tool.exe")]
        );
    }

    #[test]
    fn fuzzy_ids_ranks_boundary_abbreviations_and_respects_extensions() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(20, 5, false, "my-tool.exe", 0));
        catalog.insert(record(21, 5, false, "memory_total_extra_data.txt", 0));
        catalog.insert(record(22, 5, false, "my-tool.pdf", 0));
        let index = catalog.search_index();
        let fuzzy: Vec<PathBuf> = index
            .fuzzy_ids(&catalog, "mtexe", 10)
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(fuzzy[0], PathBuf::from(r"D:\my-tool.exe"));

        let filtered: Vec<PathBuf> = index
            .fuzzy_ids(&catalog, "mtl .pdf", 10)
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(filtered, [PathBuf::from(r"D:\my-tool.pdf")]);
    }

    #[test]
    fn ranked_ids_puts_clean_stem_match_ahead_of_fingerprint_and_crash_noise() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(20, 5, true, "release", 0));
        catalog.insert(record(21, 5, true, ".fingerprint", 0));
        catalog.insert(record(22, 5, true, "ReportArchive", 0));
        for index in 0..25u64 {
            catalog.insert(record(
                30 + index,
                21,
                true,
                &format!("my-tool-350c12714ec5bb{:02x}", index),
                0,
            ));
        }
        catalog.insert(record(90, 22, true, "AppCrash_my-tool.e_abcd", 0));
        catalog.insert(record(91, 20, false, "my-tool.exe", 0));
        let index = catalog.search_index();
        let top: Vec<PathBuf> = index
            .ranked_ids(&catalog, "my-tool", 5)
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(top[0], PathBuf::from(r"D:\release\my-tool.exe"));
    }

    #[test]
    fn single_char_ranked_ids_uses_prefix_and_multiword_skips_fuzzy() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(20, 5, false, "alpha.txt", 0));
        catalog.insert(record(21, 5, false, "beta.txt", 0));
        catalog.insert(record(22, 5, false, "catalog.txt", 0));
        let index = catalog.search_index();
        let single: Vec<PathBuf> = index
            .ranked_ids(&catalog, "a", 5)
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(single, [PathBuf::from(r"D:\alpha.txt")]);
        assert!(index.fuzzy_ids(&catalog, "bao cao", 5).is_empty());
    }
}
