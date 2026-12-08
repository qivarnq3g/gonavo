use memchr::memmem::Finder;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ffi::OsString;
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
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
type FastDepthMap = HashMap<u32, u32, BuildHasherDefault<U32Hasher>>;

const MAGIC: &[u8; 8] = b"GONAVO03";
const MFT_RECORD_MASK: u64 = (1 << 48) - 1;
const MAX_RECORDS: usize = 1 << 32;
pub const DATA_OVERWRITE: u32 = 0x1;
pub const DATA_EXTEND: u32 = 0x2;
pub const DATA_TRUNCATION: u32 = 0x4;
pub const FILE_CREATE: u32 = 0x100;
pub const FILE_DELETE: u32 = 0x200;
pub const RENAME_OLD_NAME: u32 = 0x1000;
pub const RENAME_NEW_NAME: u32 = 0x2000;
pub const BASIC_INFO_CHANGE: u32 = 0x8000;
pub const HARD_LINK_CHANGE: u32 = 0x10000;
pub const META_CHANGE_REASONS: u32 =
    DATA_OVERWRITE | DATA_EXTEND | DATA_TRUNCATION | BASIC_INFO_CHANGE;
pub const CHANGE_REASONS: u32 =
    FILE_CREATE | FILE_DELETE | RENAME_OLD_NAME | RENAME_NEW_NAME | HARD_LINK_CHANGE;

pub struct Record {
    pub id: u64,
    pub parent: u64,
    pub reason: u32,
    pub directory: bool,
    pub name: Vec<u16>,
    pub size: u64,
    pub modified: u32,
}

struct Entry {
    id: u64,
    parent: u64,
    start: u32,
    length: u16,
    directory: bool,
    noise: u8,
}

const FREE: u64 = 0;
const DELTA_LIMIT: usize = 32_768;
const MARK: usize = 64;
const JUMP_BYTES: usize = 2048;
const PARALLEL_BYTES: usize = 4 << 20;
const MAX_WORKERS: usize = 4;
const GRAM_BITS: usize = 1024;
const GRAM_WORDS: usize = GRAM_BITS / 64;

pub struct Catalog {
    pub journal_id: u64,
    pub cursor: i64,
    entries: Vec<Entry>,
    sizes: Vec<u64>,
    modified: Vec<u32>,
    slots: Vec<u32>,
    extra: HashMap<u32, Vec<u32>>,
    names: Vec<u8>,
    free: Vec<u32>,
    dirty: Vec<u64>,
    changed: Vec<u32>,
    stale_meta: Vec<u64>,
    stale_meta_count: usize,
    has_mft_meta: bool,
    rows: usize,
    text: usize,
    marks: Vec<u32>,
    grams: Vec<u64>,
    lengths: Vec<u8>,
    settled: bool,
    stale: bool,
}

fn reserve_room<T>(items: &mut Vec<T>, additional: usize, steady: bool) {
    if items.capacity() - items.len() >= additional {
        return;
    }
    if steady {
        items.reserve_exact(additional.max(items.len() / 16));
    } else {
        items.reserve(additional);
    }
}

fn prefix_key(folded: &[u8]) -> u64 {
    let mut bytes = [0u8; 8];
    let take = folded.len().min(8);
    bytes[..take].copy_from_slice(&folded[..take]);
    u64::from_be_bytes(bytes)
}

fn gram_bit(first: u8, second: u8) -> usize {
    ((u32::from(first) << 8 | u32::from(second)).wrapping_mul(0x9E37_79B1)
        >> (32 - GRAM_BITS.trailing_zeros())) as usize
}

fn block_grams(text: &[u8], marks: &[u32]) -> Vec<u64> {
    let blocks = marks.len();
    let mut grams = vec![0u64; blocks * GRAM_WORDS];
    for (block, &mark) in marks.iter().enumerate() {
        let start = mark as usize;
        let end = marks
            .get(block + 1)
            .map_or(text.len(), |&next| next as usize);
        let mut words = [0u64; GRAM_WORDS];
        for pair in text[start..end].windows(2) {
            if pair[0] != 0 && pair[1] != 0 {
                let bit = gram_bit(pair[0], pair[1]);
                words[bit / 64] |= 1 << (bit % 64);
            }
        }
        for (word, bits) in words.into_iter().enumerate() {
            grams[word * blocks + block] = bits;
        }
    }
    grams
}

fn block_lengths(text: &[u8], marks: &[u32]) -> Vec<u8> {
    marks
        .iter()
        .enumerate()
        .map(|(block, &mark)| {
            let end = marks
                .get(block + 1)
                .map_or(text.len(), |&next| next as usize);
            let mut least = usize::from(u8::MAX);
            let mut start = mark as usize;
            while start < end {
                let stop = start + memchr::memchr(0, &text[start..end]).unwrap_or(end - start);
                least = least.min(stop - start);
                start = stop + 1;
            }
            least as u8
        })
        .collect()
}

fn by_length(pieces: Vec<(u8, Segment)>) -> Vec<(u8, Segment)> {
    let mut counts = [0usize; 257];
    for &(length, _) in &pieces {
        counts[usize::from(length) + 1] += 1;
    }
    for index in 1..counts.len() {
        counts[index] += counts[index - 1];
    }
    let mut ordered = vec![(0, (0, 0, 0)); pieces.len()];
    for piece in pieces {
        let slot = &mut counts[usize::from(piece.0)];
        ordered[*slot] = piece;
        *slot += 1;
    }
    ordered
}

fn gram_mask(parts: &[&[u8]]) -> Vec<(usize, u64)> {
    let mut words = [0u64; GRAM_WORDS];
    for part in parts {
        for pair in part.windows(2) {
            let bit = gram_bit(pair[0], pair[1]);
            words[bit / 64] |= 1 << (bit % 64);
        }
    }
    words
        .into_iter()
        .enumerate()
        .filter(|&(_, bits)| bits != 0)
        .collect()
}

fn successor(pattern: &[u8]) -> Option<Vec<u8>> {
    let mut next = pattern.to_vec();
    while let Some(last) = next.pop() {
        if last < u8::MAX {
            next.push(last + 1);
            return Some(next);
        }
    }
    None
}

fn tier_of(folded: &[u8], needle: &[u8], directory: bool) -> u8 {
    if needle.is_empty() {
        return if directory { 2 } else { 1 };
    }
    if folded == needle {
        return 0;
    }
    if !directory
        && let Some(dot) = folded.iter().rposition(|&byte| byte == b'.')
        && dot > 0
        && folded.len() - dot - 1 <= 10
        && &folded[..dot] == needle
    {
        return 0;
    }
    if let Some(rest) = folded.strip_prefix(needle) {
        if matches!(rest.first(), Some(b'.' | b' ' | b'-' | b'_')) {
            return 1;
        }
        return 2;
    }
    3
}

pub struct Matches {
    pub total: usize,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Slot(u32);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum EntryKind {
    #[default]
    Any,
    Files,
    Folders,
}

impl EntryKind {
    pub fn accepts(self, directory: bool) -> bool {
        match self {
            Self::Any => true,
            Self::Files => !directory,
            Self::Folders => directory,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SortBy {
    #[default]
    Name,
    Size,
    Modified,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Filter {
    pub kind: EntryKind,
    pub under: Option<u64>,
}

impl Filter {
    fn accepts_kind(self, directory: bool) -> bool {
        self.kind.accepts(directory)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryFilter {
    pub kind: EntryKind,
    pub under: Option<u64>,
    pub exclude: Vec<u64>,
    pub exact: bool,
    pub no_nested: bool,
    pub max_depth: Option<u32>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub modified_after: Option<u32>,
    pub modified_before: Option<u32>,
    pub sort: SortBy,
    pub reverse: bool,
}

impl QueryFilter {
    pub fn is_plain_name(&self) -> bool {
        self.exclude.is_empty()
            && !self.exact
            && !self.no_nested
            && self.max_depth.is_none()
            && self.min_size.is_none()
            && self.max_size.is_none()
            && self.modified_after.is_none()
            && self.modified_before.is_none()
            && self.sort == SortBy::Name
            && !self.reverse
    }

    pub fn needs_size(&self) -> bool {
        self.sort == SortBy::Size || self.min_size.is_some() || self.max_size.is_some()
    }

    pub fn needs_meta(&self) -> bool {
        self.needs_size()
            || self.sort == SortBy::Modified
            || self.modified_after.is_some()
            || self.modified_before.is_some()
    }
}

pub struct FolderSizes {
    dir_idx: Vec<u32>,
    dir_bytes: Vec<u64>,
}

impl FolderSizes {
    pub fn get(&self, slot: Slot) -> u64 {
        let idx = self
            .dir_idx
            .get(slot.0 as usize)
            .copied()
            .unwrap_or(u32::MAX);
        if idx == u32::MAX {
            0
        } else {
            self.dir_bytes[idx as usize]
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    All,
    Under(u64),
    Missing,
}

#[derive(Default)]
pub struct SearchIndex {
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
    if let Some((
        _,
        "dmp" | "tmp" | "rlib" | "rmeta" | "o" | "obj" | "pdb" | "ilk" | "exp" | "d" | "rcgu"
        | "pf" | "etl" | "mui" | "cat",
    )) = folded.rsplit_once('.')
    {
        return 1;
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

fn compare_rows(left: (&[u8], &[u8], &Entry), right: (&[u8], &[u8], &Entry)) -> std::cmp::Ordering {
    left.0.cmp(right.0).then_with(|| {
        let names = if left.1.is_ascii() && right.1.is_ascii() {
            left.1.cmp(right.1)
        } else {
            decode(left.1).cmp(&decode(right.1))
        };
        names
            .then(left.2.id.cmp(&right.2.id))
            .then(left.2.parent.cmp(&right.2.parent))
    })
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
            sizes: Vec::new(),
            modified: Vec::new(),
            slots: Vec::new(),
            extra: HashMap::new(),
            names: Vec::new(),
            free: Vec::new(),
            dirty: Vec::new(),
            changed: Vec::new(),
            stale_meta: Vec::new(),
            stale_meta_count: 0,
            has_mft_meta: true,
            rows: 0,
            text: 0,
            marks: Vec::new(),
            grams: Vec::new(),
            lengths: Vec::new(),
            settled: false,
            stale: true,
        }
    }

    pub fn has_mft_meta(&self) -> bool {
        self.has_mft_meta
    }

    pub fn set_has_mft_meta(&mut self, value: bool) {
        self.has_mft_meta = value;
    }

    pub fn entry_meta(&self, slot: Slot) -> Option<(bool, u64, u32)> {
        let pos = slot.0 as usize;
        let entry = self.entries.get(pos).filter(|entry| entry.id != FREE)?;
        Some((entry.directory, self.sizes[pos], self.modified[pos]))
    }

    pub fn set_size(&mut self, id: u64, size: u64) {
        self.set_meta(id, Some(size), None);
    }

    pub fn set_meta(&mut self, id: u64, size: Option<u64>, modified: Option<u32>) {
        let Some(number) = record_number(id) else {
            return;
        };
        let Some(head) = self.position(id) else {
            return;
        };
        let is_dir = self.entries[head].directory;
        if let Some(size) = size.filter(|_| !is_dir) {
            self.sizes[head] = size;
        }
        if let Some(modified) = modified {
            self.modified[head] = modified;
        }
        if let Some(extra) = self.extra.get(&(number as u32)) {
            for &pos in extra {
                let pos = pos as usize;
                if self.entries[pos].id == id {
                    if let Some(size) = size.filter(|_| !is_dir) {
                        self.sizes[pos] = size;
                    }
                    if let Some(modified) = modified {
                        self.modified[pos] = modified;
                    }
                }
            }
        }
    }

    pub fn mark_meta_stale(&mut self, id: u64) {
        let Some(number) = record_number(id) else {
            return;
        };
        if self.position(id).is_none() {
            return;
        }
        let word_idx = number / 64;
        if self.stale_meta.len() <= word_idx {
            self.stale_meta.resize(word_idx + 1, 0);
        }
        let mask = 1u64 << (number % 64);
        if self.stale_meta[word_idx] & mask == 0 {
            self.stale_meta[word_idx] |= mask;
            self.stale_meta_count += 1;
        }
    }

    pub fn clear_meta_stale(&mut self, id: u64) {
        let Some(number) = record_number(id) else {
            return;
        };
        let word_idx = number / 64;
        if let Some(word) = self.stale_meta.get_mut(word_idx) {
            let mask = 1u64 << (number % 64);
            if *word & mask != 0 {
                *word &= !mask;
                self.stale_meta_count = self.stale_meta_count.saturating_sub(1);
            }
        }
    }

    pub fn stale_meta_count(&self) -> usize {
        self.stale_meta_count
    }

    pub fn clear_all_stale_meta(&mut self) {
        self.stale_meta = Vec::new();
        self.stale_meta_count = 0;
    }

    pub fn take_stale_meta_ids(&mut self) -> Vec<u64> {
        if self.stale_meta_count == 0 {
            return Vec::new();
        }
        let mut ids = Vec::with_capacity(self.stale_meta_count);
        for (word_idx, &word) in self.stale_meta.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let number = word_idx * 64 + tz;
                if let Some(slot) = self.slots.get(number).and_then(|s| s.checked_sub(1)) {
                    let entry = &self.entries[slot as usize];
                    if entry.id != FREE {
                        ids.push(entry.id);
                    }
                }
            }
        }
        self.clear_all_stale_meta();
        ids
    }

    pub fn slot_of_id(&self, id: u64) -> Option<Slot> {
        self.position(id).map(|pos| Slot(pos as u32))
    }

    fn steady(&self) -> bool {
        self.settled
    }

    fn push_name(&mut self, encoded: &[u8]) -> u32 {
        let steady = self.steady();
        reserve_room(&mut self.names, encoded.len(), steady);
        let start = self.names.len();
        self.names.extend_from_slice(encoded);
        start as u32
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

    fn record_order(&self) -> impl Iterator<Item = usize> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(number, &slot)| slot.checked_sub(1).map(|head| (number, head)))
            .flat_map(move |(number, head)| {
                std::iter::once(head).chain(
                    self.extra
                        .get(&(number as u32))
                        .into_iter()
                        .flatten()
                        .copied(),
                )
            })
            .map(|position| position as usize)
    }

    pub fn content_slots(&self, extensions: &[String], limit: usize) -> Vec<Slot> {
        let mut out = Vec::with_capacity(limit.min(256));
        let mut noise_cache = FastU32Map::default();
        let mut ext_buf = [0u8; 10];
        for position in self.record_order() {
            let entry = &self.entries[position];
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
        let mut chain = [(0u32, 0u8); 64];
        let mut depth = 0usize;
        let mut inherited = 0u8;
        for _ in 0..4096 {
            if is_root(parent) {
                break;
            }
            let Some(next) = self.position(parent) else {
                break;
            };
            let key = next as u32;
            if let Some(&cached) = cache.get(&key) {
                inherited = inherited.max(cached);
                break;
            }
            let dir = &self.entries[next];
            if !dir.directory {
                break;
            }
            let own = self.own_noise(dir);
            if depth < chain.len() {
                chain[depth] = (key, own);
                depth += 1;
            } else {
                inherited = inherited.max(own);
            }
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

    fn matches_directory(&self, position: usize, parts: &[&str]) -> bool {
        let mut current = position;
        for (step, part) in parts.iter().rev().enumerate() {
            let Some(entry) = self
                .entries
                .get(current)
                .filter(|entry| entry.id != FREE && entry.directory)
            else {
                return false;
            };
            let actual = String::from_utf16_lossy(&decode(self.name(entry)));
            if actual.to_lowercase() != part.to_lowercase() {
                return false;
            }
            let at_top = step + 1 == parts.len();
            if is_root(entry.parent) {
                return at_top;
            }
            if at_top {
                return false;
            }
            let Some(parent) = self.position(entry.parent) else {
                return false;
            };
            current = parent;
        }
        false
    }

    fn is_under(&self, mut parent: u64, ancestor: u64, cache: &mut FastU32Map) -> bool {
        let mut chain = [0u32; 64];
        let mut depth = 0usize;
        let mut found = false;
        for _ in 0..4096 {
            if parent == ancestor {
                found = true;
                break;
            }
            if parent == FREE || is_root(parent) {
                break;
            }
            let Some(next) = self.position(parent) else {
                break;
            };
            let key = next as u32;
            if let Some(&cached) = cache.get(&key) {
                found = cached != 0;
                break;
            }
            let dir = &self.entries[next];
            if !dir.directory {
                break;
            }
            if depth < chain.len() {
                chain[depth] = key;
                depth += 1;
            }
            parent = dir.parent;
        }
        let flag = u8::from(found);
        for &key in &chain[..depth] {
            cache.insert(key, flag);
        }
        found
    }

    fn depth_under(
        &self,
        mut parent: u64,
        ancestor: Option<u64>,
        cache: &mut FastDepthMap,
    ) -> Option<u32> {
        match ancestor {
            Some(target) => {
                if parent == target {
                    return Some(1);
                }
                if parent == FREE || is_root(parent) {
                    return None;
                }
            }
            None => {
                if is_root(parent) {
                    return Some(1);
                }
                if parent == FREE {
                    return None;
                }
            }
        }
        let mut chain = [0u32; 64];
        let mut depth = 0usize;
        let mut extra_depth = 0u32;
        let mut base = u32::MAX;
        for _ in 0..4096 {
            let Some(next) = self.position(parent) else {
                break;
            };
            let key = next as u32;
            if let Some(&cached) = cache.get(&key) {
                base = cached;
                break;
            }
            let dir = &self.entries[next];
            if !dir.directory {
                break;
            }
            if depth < chain.len() {
                chain[depth] = key;
                depth += 1;
            } else {
                extra_depth += 1;
            }
            parent = dir.parent;
            match ancestor {
                Some(target) => {
                    if parent == target {
                        base = 0;
                        break;
                    }
                    if parent == FREE || is_root(parent) {
                        break;
                    }
                }
                None => {
                    if is_root(parent) {
                        base = 0;
                        break;
                    }
                    if parent == FREE {
                        break;
                    }
                }
            }
        }
        if base == u32::MAX {
            for &key in &chain[..depth] {
                cache.insert(key, u32::MAX);
            }
            return None;
        }
        let mut acc = base.saturating_add(extra_depth);
        for &key in chain[..depth].iter().rev() {
            acc = acc.saturating_add(1);
            cache.insert(key, acc);
        }
        Some(acc.saturating_add(1))
    }

    fn is_excluded_id(
        &self,
        id: u64,
        mut parent: u64,
        excluded: &[u64],
        cache: &mut FastU32Map,
    ) -> bool {
        if excluded.contains(&id) {
            return true;
        }
        let mut chain = [0u32; 64];
        let mut depth = 0usize;
        let mut found = false;
        for _ in 0..4096 {
            if excluded.contains(&parent) {
                found = true;
                break;
            }
            if parent == FREE || is_root(parent) {
                break;
            }
            let Some(next) = self.position(parent) else {
                break;
            };
            let key = next as u32;
            if let Some(&cached) = cache.get(&key) {
                found = cached != 0;
                break;
            }
            let dir = &self.entries[next];
            if !dir.directory {
                break;
            }
            if depth < chain.len() {
                chain[depth] = key;
                depth += 1;
            }
            parent = dir.parent;
        }
        let flag = u8::from(found);
        for &key in &chain[..depth] {
            cache.insert(key, flag);
        }
        found
    }

    pub fn folder_sizes(&self, under: Option<u64>, excluded: &[u64]) -> FolderSizes {
        let mut dir_idx = vec![u32::MAX; self.entries.len()];
        let mut dir_pos: Vec<u32> = Vec::new();
        for (pos, entry) in self.entries.iter().enumerate() {
            if entry.id != FREE && entry.directory {
                dir_idx[pos] = dir_pos.len() as u32;
                dir_pos.push(pos as u32);
            }
        }
        let num_dirs = dir_pos.len();
        let dir_excluded = if excluded.is_empty() {
            Vec::new()
        } else {
            let mut cache = FastU32Map::default();
            dir_pos
                .iter()
                .map(|&pos| {
                    let entry = &self.entries[pos as usize];
                    self.is_excluded_id(entry.id, entry.parent, excluded, &mut cache)
                })
                .collect()
        };
        let dir_in_scope = match under {
            None => Vec::new(),
            Some(scope_id) => {
                let mut cache = FastU32Map::default();
                dir_pos
                    .iter()
                    .map(|&pos| {
                        let entry = &self.entries[pos as usize];
                        entry.id == scope_id || self.is_under(entry.parent, scope_id, &mut cache)
                    })
                    .collect()
            }
        };
        let mut dir_parent = vec![u32::MAX; num_dirs];
        let mut dir_in_deg = vec![0u32; num_dirs];
        for (d, &pos) in dir_pos.iter().enumerate() {
            if !dir_excluded.is_empty() && dir_excluded[d] {
                continue;
            }
            let entry = &self.entries[pos as usize];
            if is_root(entry.parent) {
                continue;
            }
            if let Some(p_pos) = self.position(entry.parent) {
                let p_d = dir_idx[p_pos];
                if p_d != u32::MAX && (dir_excluded.is_empty() || !dir_excluded[p_d as usize]) {
                    dir_parent[d] = p_d;
                    dir_in_deg[p_d as usize] += 1;
                }
            }
        }
        let mut dir_bytes = vec![0u64; num_dirs];
        let mut seen_records = vec![0u64; self.slots.len().div_ceil(64)];
        for (pos, entry) in self.entries.iter().enumerate() {
            if entry.id == FREE || entry.directory {
                continue;
            }
            let size = self.sizes[pos];
            if size == 0 || is_root(entry.parent) {
                continue;
            }
            let Some(p_pos) = self.position(entry.parent) else {
                continue;
            };
            let p_d = dir_idx[p_pos];
            if p_d == u32::MAX {
                continue;
            }
            if !dir_excluded.is_empty() && dir_excluded[p_d as usize] {
                continue;
            }
            if !dir_in_scope.is_empty() && !dir_in_scope[p_d as usize] {
                continue;
            }
            if let Some(number) = record_number(entry.id) {
                let word = number / 64;
                if word < seen_records.len() {
                    let mask = 1u64 << (number % 64);
                    if seen_records[word] & mask != 0 {
                        continue;
                    }
                    seen_records[word] |= mask;
                }
            }
            dir_bytes[p_d as usize] = dir_bytes[p_d as usize].saturating_add(size);
        }
        let mut queue: Vec<u32> = (0..num_dirs as u32)
            .filter(|&d| dir_in_deg[d as usize] == 0)
            .collect();
        let mut head = 0;
        while head < queue.len() {
            let d = queue[head] as usize;
            head += 1;
            let parent = dir_parent[d];
            if parent != u32::MAX {
                dir_bytes[parent as usize] =
                    dir_bytes[parent as usize].saturating_add(dir_bytes[d]);
                dir_in_deg[parent as usize] -= 1;
                if dir_in_deg[parent as usize] == 0 {
                    queue.push(parent);
                }
            }
        }
        FolderSizes { dir_idx, dir_bytes }
    }

    fn quick_noise(&self, position: usize, folded_leaf: &str, cache: &mut FastU32Map) -> u8 {
        let leaf = file_noise(folded_leaf).max(segment_noise(folded_leaf));
        if leaf == 2 {
            return 2;
        }
        let Some(entry) = self.entries.get(position).filter(|entry| entry.id != FREE) else {
            return leaf;
        };
        if !self.stale {
            return leaf.max(entry.noise);
        }
        leaf.max(self.dir_noise(entry.parent, cache))
    }

    fn own_noise(&self, entry: &Entry) -> u8 {
        let raw = self.name(entry);
        let mut buf = [0u8; 32];
        if raw.len() > buf.len() || !raw.is_ascii() {
            return 0;
        }
        for (dst, &src) in buf.iter_mut().zip(raw) {
            *dst = src.to_ascii_lowercase();
        }
        std::str::from_utf8(&buf[..raw.len()]).map_or(0, segment_noise)
    }

    fn inherited(&self, parent: u64) -> u8 {
        if self.stale || is_root(parent) {
            return 0;
        }
        match self.position(parent) {
            Some(position) if self.entries[position].directory => {
                let entry = &self.entries[position];
                entry.noise.max(self.own_noise(entry))
            }
            _ => 0,
        }
    }

    fn full_noise(&self, id: u64) -> Option<u8> {
        if self.stale {
            return None;
        }
        let position = self.position(id)?;
        let entry = &self.entries[position];
        entry
            .directory
            .then(|| entry.noise.max(self.own_noise(entry)))
    }

    fn assign_noise(&mut self) {
        const UNKNOWN: u8 = u8::MAX;
        const PENDING: u8 = u8::MAX - 1;
        for entry in &mut self.entries {
            entry.noise = UNKNOWN;
        }
        let mut full = vec![UNKNOWN; self.entries.len()];
        let mut chain = Vec::new();
        for position in 0..self.entries.len() {
            if self.entries[position].id == FREE || self.entries[position].noise != UNKNOWN {
                continue;
            }
            let mut current = position;
            let mut noise = loop {
                self.entries[current].noise = PENDING;
                chain.push(current);
                let parent = self.entries[current].parent;
                if is_root(parent) {
                    break 0;
                }
                match self.position(parent) {
                    Some(next) if self.entries[next].directory => match self.entries[next].noise {
                        UNKNOWN => current = next,
                        PENDING => break 0,
                        noise => {
                            if full[next] == UNKNOWN {
                                full[next] = noise.max(self.own_noise(&self.entries[next]));
                            }
                            break full[next];
                        }
                    },
                    _ => break 0,
                }
            };
            while let Some(at) = chain.pop() {
                self.entries[at].noise = noise;
                if !chain.is_empty() {
                    noise = noise.max(self.own_noise(&self.entries[at]));
                    full[at] = noise;
                }
            }
        }
        self.stale = false;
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

    fn existing_meta(&self, id: u64) -> Option<(u64, u32)> {
        self.position(id)
            .map(|pos| (self.sizes[pos], self.modified[pos]))
    }

    fn allocate(&mut self, entry: Entry, size: u64, modified: u32) -> usize {
        let position = match self.free.pop() {
            Some(position) => {
                let pos = position as usize;
                self.entries[pos] = entry;
                self.sizes[pos] = size;
                self.modified[pos] = modified;
                pos
            }
            None => {
                let steady = self.steady();
                reserve_room(&mut self.entries, 1, steady);
                reserve_room(&mut self.sizes, 1, steady);
                reserve_room(&mut self.modified, 1, steady);
                self.entries.push(entry);
                self.sizes.push(size);
                self.modified.push(modified);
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
        self.sizes[position] = 0;
        self.modified[position] = 0;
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
            let missing = number + 1 - self.slots.len();
            let steady = self.steady();
            reserve_room(&mut self.slots, missing, steady);
            self.slots.resize(number + 1, 0);
        }
        let mut encoded = Vec::with_capacity(record.name.len());
        encode(&record.name, &mut encoded);
        if let Some(head) = self.slots[number].checked_sub(1) {
            let head = head as usize;
            if self.entries[head].id != record.id {
                self.clear_number(number);
            } else if record.directory || self.entries[head].directory {
                let before = self.full_noise(record.id);
                let noise = self.inherited(record.parent);
                let start = self.push_name(&encoded);
                let (size, modified) = if record.size == 0 && record.modified == 0 {
                    (self.sizes[head], self.modified[head])
                } else {
                    (
                        if record.directory { 0 } else { record.size },
                        record.modified,
                    )
                };
                self.entries[head] = Entry {
                    id: record.id,
                    parent: record.parent,
                    start,
                    length: encoded.len() as u16,
                    directory: record.directory,
                    noise,
                };
                self.sizes[head] = size;
                self.modified[head] = modified;
                self.mark(head);
                if before.is_some() && before != self.full_noise(record.id) {
                    self.stale = true;
                }
                return;
            } else if self.has_link(number, record.id, record.parent, &encoded) {
                if record.size != 0 || record.modified != 0 {
                    self.set_meta(
                        record.id,
                        Some(record.size),
                        (record.modified != 0).then_some(record.modified),
                    );
                }
                return;
            } else {
                let noise = self.inherited(record.parent);
                let start = self.push_name(&encoded);
                let (size, modified) = if record.size == 0 && record.modified == 0 {
                    (self.sizes[head], self.modified[head])
                } else {
                    (record.size, record.modified)
                };
                let position = self.allocate(
                    Entry {
                        id: record.id,
                        parent: record.parent,
                        start,
                        length: encoded.len() as u16,
                        directory: false,
                        noise,
                    },
                    size,
                    modified,
                );
                self.extra
                    .entry(number as u32)
                    .or_default()
                    .push(position as u32);
                return;
            }
        }
        let noise = self.inherited(record.parent);
        let start = self.push_name(&encoded);
        let size = if record.directory { 0 } else { record.size };
        let position = self.allocate(
            Entry {
                id: record.id,
                parent: record.parent,
                start,
                length: encoded.len() as u16,
                directory: record.directory,
                noise,
            },
            size,
            record.modified,
        );
        self.slots[number] = position as u32 + 1;
    }

    pub fn insert(&mut self, mut record: Record) {
        if !is_indexable(record.id) {
            return;
        }
        let Some(number) = record_number(record.id) else {
            return;
        };
        let id = record.id;
        let before = self.full_noise(id);
        if record.size == 0
            && record.modified == 0
            && let Some((old_size, old_modified)) = self.existing_meta(id)
        {
            record.size = old_size;
            record.modified = old_modified;
        }
        if number < self.slots.len() && self.slots[number] != 0 {
            self.clear_number(number);
        }
        self.insert_link(record);
        if before.is_some() && before != self.full_noise(id) {
            self.stale = true;
        }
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
            if let Some(first) = records.first() {
                self.set_meta(
                    id,
                    Some(first.size),
                    (first.modified != 0).then_some(first.modified),
                );
            }
            return false;
        }
        let before = self.full_noise(id);
        if number < self.slots.len() && self.slots[number] != 0 {
            self.clear_number(number);
        }
        for record in records {
            self.insert_link(record);
        }
        if before.is_some() && before != self.full_noise(id) {
            self.stale = true;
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
        self.relayout(Some(&keep));
    }

    fn relayout(&mut self, keep: Option<&[bool]>) {
        struct Row {
            prefix: u64,
            start: u32,
            position: u32,
        }
        const DIFFERS: u32 = 1 << 31;
        fn split(folded: &[u8], start: u32, differs: bool, length: u16) -> (&[u8], &[u8]) {
            let start = start as usize;
            let end = start + memchr::memchr(0, &folded[start..]).unwrap();
            let key = &folded[start..end];
            if differs {
                (key, &folded[end + 1..end + 1 + usize::from(length)])
            } else {
                (key, key)
            }
        }
        self.free = Vec::new();
        self.dirty = Vec::new();
        self.changed = Vec::new();
        let kept = |position: usize| keep.is_none_or(|keep| keep[position]);
        let mut count = 0usize;
        let mut size = 0usize;
        let mut scratch = Vec::new();
        for (position, entry) in self.entries.iter().enumerate() {
            if entry.id == FREE || !kept(position) {
                continue;
            }
            count += 1;
            let original = self.name(entry);
            size += 1 + if original.is_ascii() {
                if original.iter().any(u8::is_ascii_uppercase) {
                    2 * original.len()
                } else {
                    original.len()
                }
            } else {
                scratch.clear();
                fold_into(original, &mut scratch);
                scratch.len()
                    + if scratch.as_slice() == original {
                        0
                    } else {
                        original.len()
                    }
            };
        }
        drop(scratch);
        let mut folded = Vec::with_capacity(size);
        let mut rows = Vec::with_capacity(count);
        let mut text = 0usize;
        for (position, entry) in self.entries.iter().enumerate() {
            if entry.id == FREE || !kept(position) {
                continue;
            }
            let start = folded.len();
            let original = self.name(entry);
            fold_into(original, &mut folded);
            let differs = &folded[start..] != original;
            let prefix = prefix_key(&folded[start..]);
            folded.push(0);
            text += folded.len() - start;
            if differs {
                folded.extend_from_slice(original);
            }
            rows.push(Row {
                prefix,
                start: start as u32,
                position: position as u32 | if differs { DIFFERS } else { 0 },
            });
        }
        debug_assert_eq!(folded.len(), size);
        self.names = Vec::new();
        let entries = &self.entries;
        rows.sort_unstable_by(|left, right| {
            left.prefix.cmp(&right.prefix).then_with(|| {
                let left_entry = &entries[(left.position & !DIFFERS) as usize];
                let right_entry = &entries[(right.position & !DIFFERS) as usize];
                let (left_key, left_raw) = split(
                    &folded,
                    left.start,
                    left.position & DIFFERS != 0,
                    left_entry.length,
                );
                let (right_key, right_raw) = split(
                    &folded,
                    right.start,
                    right.position & DIFFERS != 0,
                    right_entry.length,
                );
                compare_rows(
                    (left_key, left_raw, left_entry),
                    (right_key, right_raw, right_entry),
                )
            })
        });
        let headroom = (count / 64).max(1024);
        let mut names = Vec::with_capacity(size + headroom * 16);
        let mut marks = Vec::with_capacity(count / MARK + 1);
        for (row, item) in rows.iter().enumerate() {
            if row % MARK == 0 {
                marks.push(names.len() as u32);
            }
            let start = item.start as usize;
            let end = start + memchr::memchr(0, &folded[start..]).unwrap();
            names.extend_from_slice(&folded[start..=end]);
        }
        debug_assert_eq!(names.len(), text);
        let grams = block_grams(&names, &marks);
        let lengths = block_lengths(&names, &marks);
        let mut scan = 0usize;
        for item in rows.iter_mut() {
            let (key, raw) = split(
                &folded,
                item.start,
                item.position & DIFFERS != 0,
                entries[(item.position & !DIFFERS) as usize].length,
            );
            item.start = if item.position & DIFFERS == 0 {
                scan as u32
            } else {
                let offset = names.len() as u32;
                names.extend_from_slice(raw);
                offset
            };
            scan += key.len() + 1;
        }
        drop(folded);
        let mut sorted = Vec::with_capacity(count + headroom);
        let mut sorted_sizes = Vec::with_capacity(count + headroom);
        let mut sorted_modified = Vec::with_capacity(count + headroom);
        for item in &rows {
            let old = (item.position & !DIFFERS) as usize;
            sorted.push(Entry {
                start: item.start,
                ..entries[old]
            });
            sorted_sizes.push(self.sizes[old]);
            sorted_modified.push(self.modified[old]);
        }
        drop(rows);
        let mut highest = 0;
        for entry in &sorted {
            highest = highest.max(record_number(entry.id).unwrap() + 1);
        }
        self.names = names;
        self.entries = sorted;
        self.sizes = sorted_sizes;
        self.modified = sorted_modified;
        let mut slots = Vec::new();
        self.slots = Vec::new();
        slots.reserve_exact(highest + headroom);
        slots.resize(highest, 0);
        let mut extra: HashMap<u32, Vec<u32>> = HashMap::new();
        for (position, entry) in self.entries.iter().enumerate() {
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
        self.slots = slots;
        self.extra = extra;
        self.rows = self.entries.len();
        self.text = text;
        self.marks = marks;
        self.grams = grams;
        self.lengths = lengths;
        self.settled = true;
        if self.stale {
            self.assign_noise();
        }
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
        self.settled = true;
        self.entries.shrink_to_fit();
        self.sizes.shrink_to_fit();
        self.modified.shrink_to_fit();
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
        let (left_entry, right_entry) = (
            &self.entries[left.1 as usize],
            &self.entries[right.1 as usize],
        );
        compare_rows(
            (left.0, self.name(left_entry), left_entry),
            (right.0, self.name(right_entry), right_entry),
        )
    }

    fn folded(&self, positions: impl Iterator<Item = u32>) -> (Vec<u8>, Vec<(u32, u32, u32)>) {
        let hint = positions.size_hint().0.min(self.entries.len());
        let mut folded = Vec::with_capacity(hint.saturating_mul(24));
        let mut rows = Vec::with_capacity(hint);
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
        if !self.changed.is_empty() || !self.free.is_empty() || self.rows != self.entries.len() {
            self.relayout(None);
        }
        SearchIndex::default()
    }

    fn text(&self) -> &[u8] {
        &self.names[..self.text]
    }

    fn row_end(&self, start: usize) -> usize {
        start + memchr::memchr(0, &self.names[start..self.text]).unwrap_or(self.text - start)
    }

    fn locate(&self, at: usize, mut row: usize, mut start: usize) -> (usize, usize) {
        if at - start > JUMP_BYTES {
            let mark = self.marks.partition_point(|&offset| offset as usize <= at) - 1;
            if self.marks[mark] as usize > start {
                row = mark * MARK;
                start = self.marks[mark] as usize;
            }
        }
        let gap = &self.names[start..at];
        let count = gap.iter().filter(|&&byte| byte == 0).count();
        if count > 0 {
            row += count;
            start += memchr::memrchr(0, gap).unwrap() + 1;
        }
        (row, start)
    }

    fn first_row_at_least(&self, pattern: &[u8]) -> (usize, usize) {
        let text = self.text();
        let mark = self.marks.partition_point(|&offset| {
            let start = offset as usize;
            &text[start..self.row_end(start)] < pattern
        });
        let (mut row, mut start) = match mark.checked_sub(1) {
            Some(previous) => (previous * MARK, self.marks[previous] as usize),
            None => (0, 0),
        };
        while row < self.rows {
            let end = self.row_end(start);
            if &text[start..end] >= pattern {
                break;
            }
            row += 1;
            start = end + 1;
        }
        (row, start)
    }

    fn pieces(&self, ranges: &[Segment], mask: &[(usize, u64)]) -> Vec<(u8, Segment)> {
        let blocks = self.marks.len();
        let filtered = !mask.is_empty() && self.grams.len() == blocks * GRAM_WORDS;
        let mut out = Vec::new();
        for &(from, first, to) in ranges {
            if from >= to {
                continue;
            }
            let mut block = self
                .marks
                .partition_point(|&offset| offset as usize <= from)
                .saturating_sub(1);
            while block < blocks {
                let begin = (self.marks[block] as usize).max(from);
                if begin >= to {
                    break;
                }
                let end = self
                    .marks
                    .get(block + 1)
                    .map_or(self.text, |&next| next as usize)
                    .min(to);
                if !filtered
                    || mask
                        .iter()
                        .all(|&(word, bits)| self.grams[word * blocks + block] & bits == bits)
                {
                    let row = if begin == from { first } else { block * MARK };
                    let length = self.lengths.get(block).copied().unwrap_or(0);
                    out.push((length, (begin, row, end)));
                }
                block += 1;
            }
        }
        by_length(out)
    }

    fn shares(&self, ranges: &[Segment], solo: bool, threshold: usize) -> Vec<Vec<Segment>> {
        let bytes: usize = ranges.iter().map(|&(from, _, to)| to - from).sum();
        let workers = if !solo || bytes < threshold {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(1, |count| count.get())
                .clamp(1, MAX_WORKERS)
        };
        let share = bytes.div_ceil(workers).max(1);
        let mut groups = vec![Vec::new()];
        let mut room = share;
        for &(mut from, mut row, to) in ranges {
            while from < to {
                if groups.len() == workers || to - from <= room {
                    groups.last_mut().unwrap().push((from, row, to));
                    room = room.saturating_sub(to - from);
                    break;
                }
                let target = from + room;
                let mark = self
                    .marks
                    .partition_point(|&offset| (offset as usize) < target);
                match self.marks.get(mark) {
                    Some(&offset) if (offset as usize) > from && (offset as usize) < to => {
                        groups
                            .last_mut()
                            .unwrap()
                            .push((from, row, offset as usize));
                        from = offset as usize;
                        row = mark * MARK;
                    }
                    _ => {
                        groups.last_mut().unwrap().push((from, row, to));
                        from = to;
                    }
                }
                groups.push(Vec::new());
                room = share;
            }
            if room == 0 && groups.len() < workers {
                groups.push(Vec::new());
                room = share;
            }
        }
        groups.retain(|group| !group.is_empty());
        groups
    }

    pub fn read(file: std::fs::File) -> io::Result<Self> {
        let length = file.metadata()?.len();
        let mut reader = BufReader::new(file);
        let header = read_array::<32>(&mut reader)?;
        let count = u64::from_le_bytes(header[24..32].try_into().unwrap());
        if &header[..8] != MAGIC || count > length.saturating_sub(32) / 33 {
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
        catalog
            .sizes
            .try_reserve(count as usize)
            .map_err(io::Error::other)?;
        catalog
            .modified
            .try_reserve(count as usize)
            .map_err(io::Error::other)?;
        for _ in 0..count {
            let record = read_array::<31>(&mut reader)?;
            let name_length = u16::from_le_bytes(record[29..31].try_into().unwrap());
            if name_length == 0 || name_length > 255 || record[28] > 1 {
                return Err(invalid_data());
            }
            let mut bytes = [0; 510];
            reader.read_exact(&mut bytes[..usize::from(name_length) * 2])?;
            let name = bytes[..usize::from(name_length) * 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_le_bytes(pair))
                .collect::<Vec<_>>();
            validate_name(&name)?;
            let id = u64::from_le_bytes(record[..8].try_into().unwrap());
            let number = record_number(id)
                .filter(|&number| number < record_limit)
                .ok_or_else(invalid_data)?;
            let size = u64::from_le_bytes(record[16..24].try_into().unwrap());
            let modified = u32::from_le_bytes(record[24..28].try_into().unwrap());
            let directory = record[28] != 0;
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
                size,
                modified,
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
        for (pos, entry) in self.entries.iter().enumerate() {
            if entry.id == FREE {
                continue;
            }
            let name = decode(self.name(entry));
            writer.write_all(&entry.id.to_le_bytes())?;
            writer.write_all(&entry.parent.to_le_bytes())?;
            writer.write_all(&self.sizes[pos].to_le_bytes())?;
            writer.write_all(&self.modified[pos].to_le_bytes())?;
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

static ACTIVE_SCANS: AtomicUsize = AtomicUsize::new(0);

struct Solo(bool);

impl Solo {
    fn enter() -> Self {
        Self(ACTIVE_SCANS.fetch_add(1, Ordering::Relaxed) == 0)
    }
}

impl Drop for Solo {
    fn drop(&mut self) {
        ACTIVE_SCANS.fetch_sub(1, Ordering::Relaxed);
    }
}

type RankKey = (u8, u8, u16, u32);
type FuzzyKey = (Reverse<i32>, u32);
type Segment = (usize, usize, usize);

struct Ranker<'a> {
    catalog: &'a Catalog,
    query: &'a Query,
    needle: &'a [u8],
    limit: usize,
    filter: Filter,
    heap: BinaryHeap<RankKey>,
    cache: FastU32Map,
    scope_cache: FastU32Map,
}

impl<'a> Ranker<'a> {
    fn new(catalog: &'a Catalog, query: &'a Query, limit: usize, filter: Filter) -> Self {
        Self {
            catalog,
            query,
            needle: query.text.as_bytes(),
            limit,
            filter,
            heap: BinaryHeap::with_capacity(limit + 1),
            cache: FastU32Map::default(),
            scope_cache: FastU32Map::default(),
        }
    }

    fn consider(&mut self, name: &[u8], slot: u32) {
        if !self.query.accepts(name) {
            return;
        }
        let catalog = self.catalog;
        let entry = &catalog.entries[slot as usize];
        if entry.id == FREE || !self.filter.accepts_kind(entry.directory) {
            return;
        }
        if let Some(ancestor) = self.filter.under
            && !catalog.is_under(entry.parent, ancestor, &mut self.scope_cache)
        {
            return;
        }
        let tier = tier_of(name, self.needle, entry.directory);
        let len = name.len().min(usize::from(u16::MAX)) as u16;
        let floor = if catalog.stale { 0 } else { entry.noise };
        let worst = (self.heap.len() == self.limit)
            .then(|| self.heap.peek().copied())
            .flatten();
        if worst.is_some_and(|worst| (floor, tier, len, slot) > worst) {
            return;
        }
        let Ok(folded) = std::str::from_utf8(name) else {
            return;
        };
        let leaf = file_noise(folded).max(segment_noise(folded));
        let noise = if leaf == 2 || !catalog.stale {
            leaf.max(floor)
        } else {
            if worst.is_some_and(|worst| (leaf, tier, len, slot) > worst) {
                return;
            }
            leaf.max(catalog.dir_noise(entry.parent, &mut self.cache))
        };
        self.offer((noise, tier, len, slot));
    }

    fn offer(&mut self, key: RankKey) {
        if self.heap.len() < self.limit {
            self.heap.push(key);
        } else if let Some(&worst) = self.heap.peek()
            && key < worst
        {
            self.heap.pop();
            self.heap.push(key);
        }
    }

    fn settled(&self) -> bool {
        self.heap.len() == self.limit
            && self
                .heap
                .peek()
                .is_some_and(|&(noise, tier, _, _)| noise == 0 && tier < 3)
    }

    fn scan(&mut self, finder: &Finder<'_>, (from, first, to): Segment) {
        let catalog = self.catalog;
        let names = &catalog.names;
        let (mut position, mut row, mut start) = (from, first, from);
        while position < to {
            let Some(offset) = finder.find(&names[position..to]) else {
                break;
            };
            let found = position + offset;
            (row, start) = catalog.locate(found, row, start);
            let end = catalog.row_end(found);
            if !catalog.is_dirty(row) {
                self.consider(&names[start..end], row as u32);
            }
            row += 1;
            start = end + 1;
            position = start;
        }
    }

    fn walk(&mut self, (from, first, to): Segment) {
        let catalog = self.catalog;
        let names = &catalog.names;
        let (mut row, mut start) = (first, from);
        while start < to {
            let end = catalog.row_end(start);
            if !catalog.is_dirty(row) {
                self.consider(&names[start..end], row as u32);
            }
            row += 1;
            start = end + 1;
        }
    }

    fn sweep(&mut self, pieces: &[(u8, Segment)], tier: u8, finder: Option<&Finder<'_>>) {
        for &(length, segment) in pieces {
            if self.heap.len() == self.limit
                && let Some(&(noise, worst, longest, _)) = self.heap.peek()
                && (0, tier, u16::from(length)) > (noise, worst, longest)
            {
                break;
            }
            match finder {
                Some(finder) => self.scan(finder, segment),
                None => self.walk(segment),
            }
        }
    }

    fn finish(self) -> Vec<Slot> {
        let catalog = self.catalog;
        let mut ranked = self.heap.into_vec();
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
}

struct Fuzzer<'a> {
    catalog: &'a Catalog,
    query: &'a Query,
    token: &'a [u8],
    limit: usize,
    filter: Filter,
    heap: BinaryHeap<FuzzyKey>,
    cache: FastU32Map,
    scope_cache: FastU32Map,
}

impl<'a> Fuzzer<'a> {
    fn new(
        catalog: &'a Catalog,
        query: &'a Query,
        token: &'a [u8],
        limit: usize,
        filter: Filter,
    ) -> Self {
        Self {
            catalog,
            query,
            token,
            limit,
            filter,
            heap: BinaryHeap::with_capacity(limit + 1),
            cache: FastU32Map::default(),
            scope_cache: FastU32Map::default(),
        }
    }

    fn push(&mut self, name: &[u8], slot: u32, first: Option<usize>) {
        if !self.query.accepts(name) {
            return;
        }
        let entry = &self.catalog.entries[slot as usize];
        if entry.id == FREE || !self.filter.accepts_kind(entry.directory) {
            return;
        }
        if let Some(ancestor) = self.filter.under
            && !self
                .catalog
                .is_under(entry.parent, ancestor, &mut self.scope_cache)
        {
            return;
        }
        let matched = match first {
            Some(position) => crate::fuzzy::is_subsequence(&self.token[1..], &name[position + 1..]),
            None => crate::fuzzy::is_subsequence(self.token, name),
        };
        if !matched {
            return;
        }
        let Some(raw) = crate::fuzzy::score_subsequence(self.token, name) else {
            return;
        };
        if self.heap.len() == self.limit
            && let Some(&worst) = self.heap.peek()
            && (Reverse(raw), slot) > worst
        {
            return;
        }
        let noise = std::str::from_utf8(name).map_or(0, |folded| {
            self.catalog
                .quick_noise(slot as usize, folded, &mut self.cache)
        });
        self.offer((Reverse(raw - i32::from(noise) * 45), slot));
    }

    fn offer(&mut self, key: FuzzyKey) {
        if self.heap.len() < self.limit {
            self.heap.push(key);
        } else if let Some(&worst) = self.heap.peek()
            && key < worst
        {
            self.heap.pop();
            self.heap.push(key);
        }
    }

    fn scan(&mut self, (from, first, to): Segment) {
        let catalog = self.catalog;
        let names = &catalog.names;
        let lead = self.token[0];
        let (mut position, mut row, mut start) = (from, first, from);
        while position < to {
            let Some(offset) = memchr::memchr(lead, &names[position..to]) else {
                break;
            };
            let found = position + offset;
            (row, start) = catalog.locate(found, row, start);
            let end = catalog.row_end(found);
            if !catalog.is_dirty(row) {
                self.push(&names[start..end], row as u32, Some(found - start));
            }
            row += 1;
            start = end + 1;
            position = start;
        }
    }

    fn finish(self) -> Vec<Slot> {
        let catalog = self.catalog;
        let mut ranked = self.heap.into_vec();
        ranked.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0).then_with(|| {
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

impl SearchIndex {
    pub fn update(&mut self, catalog: &mut Catalog) {
        if catalog.changed.len() > DELTA_LIMIT.max(catalog.rows / 32) {
            catalog.remove_unreachable();
            *self = catalog.search_index();
        } else {
            if catalog.stale {
                catalog.assign_noise();
            }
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
            catalog,
            finder,
            position: if blocked { catalog.text } else { 0 },
            row: 0,
            start: 0,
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

    pub fn directory_scope(&self, catalog: &Catalog, parts: &[&str]) -> Scope {
        let Some(&leaf) = parts.last() else {
            return Scope::All;
        };
        if leaf.is_empty() {
            return Scope::Missing;
        }
        let folded = fold(leaf);
        let needle = folded.as_bytes();
        for &(slot, start, end) in &self.delta {
            if &self.delta_names[start as usize..end as usize] == needle
                && catalog.matches_directory(slot as usize, parts)
            {
                return Scope::Under(catalog.entries[slot as usize].id);
            }
        }
        let (mut row, mut start) = catalog.first_row_at_least(needle);
        while row < catalog.rows {
            let end = catalog.row_end(start);
            if &catalog.names[start..end] != needle {
                break;
            }
            if !catalog.is_dirty(row) && catalog.matches_directory(row, parts) {
                return Scope::Under(catalog.entries[row].id);
            }
            row += 1;
            start = end + 1;
        }
        Scope::Missing
    }

    pub fn ranked_ids(&self, catalog: &Catalog, query: &str, limit: usize) -> Vec<Slot> {
        self.ranked_ids_filtered(catalog, query, limit, Filter::default())
    }

    pub fn ranked_ids_filtered(
        &self,
        catalog: &Catalog,
        query: &str,
        limit: usize,
        filter: Filter,
    ) -> Vec<Slot> {
        if limit == 0 {
            return Vec::new();
        }
        let parsed = Query::parse(query);
        let pattern = parsed.pattern().as_bytes().to_vec();
        if pattern.contains(&0) {
            return Vec::new();
        }
        let single = pattern.len() == 1 && parsed.extensions.is_empty();
        let mut ranker = Ranker::new(catalog, &parsed, limit, filter);
        let finder = Finder::new(&pattern);
        for &(slot, start, end) in &self.delta {
            let name = &self.delta_names[start as usize..end as usize];
            if finder.find(name).is_some() {
                ranker.consider(name, slot);
            }
        }
        let mut ranges = vec![(0, 0, catalog.text)];
        if single || !parsed.text.is_empty() {
            let (low, low_start) = catalog.first_row_at_least(&pattern);
            let (high, high_start) = match successor(&pattern) {
                Some(next) => catalog.first_row_at_least(&next),
                None => (catalog.rows, catalog.text),
            };
            if parsed.text.as_bytes() == pattern.as_slice() {
                let bound = |byte: u8| {
                    let mut probe = pattern.clone();
                    probe.push(byte);
                    catalog.first_row_at_least(&probe)
                };
                let (near, near_start) = bound(b'/');
                let (under, under_start) = bound(b'_');
                let (past, past_start) = bound(b'`');
                ranker.walk((low_start, low, near_start));
                ranker.walk((under_start, under, past_start));
                let rest = catalog.pieces(
                    &[
                        (near_start, near, under_start),
                        (past_start, past, high_start),
                    ],
                    &[],
                );
                ranker.sweep(&rest, 2, None);
            } else {
                ranker.walk((low_start, low, high_start));
            }
            ranges = vec![(0, 0, low_start), (high_start, high, catalog.text)];
        }
        if single || ranker.settled() {
            return ranker.finish();
        }
        let mut parts = vec![pattern.as_slice()];
        if let [extension] = parsed.extensions.as_slice() {
            parts.push(extension.as_bytes());
        }
        let pieces = catalog.pieces(&ranges, &gram_mask(&parts));
        let tier = if parsed.text.is_empty() { 1 } else { 3 };
        ranker.sweep(&pieces, tier, Some(&finder));
        ranker.finish()
    }

    pub fn fuzzy_ids(&self, catalog: &Catalog, query: &str, limit: usize) -> Vec<Slot> {
        self.fuzzy_ids_filtered(catalog, query, limit, Filter::default())
    }

    pub fn query_filtered(
        &self,
        catalog: &Catalog,
        query: &str,
        limit: usize,
        filter: &QueryFilter,
        folder_sizes: Option<&FolderSizes>,
    ) -> Vec<Slot> {
        if limit == 0 {
            return Vec::new();
        }
        let trimmed = query.trim();
        if !trimmed.is_empty() && filter.is_plain_name() {
            return self.ranked_ids_filtered(
                catalog,
                query,
                limit,
                Filter {
                    kind: filter.kind,
                    under: filter.under,
                },
            );
        }
        let Some(matcher) = NameMatcher::new(query, filter.exact) else {
            return Vec::new();
        };
        let mut runner = QueryRunner::new(catalog, &matcher, limit, filter, folder_sizes);
        runner.run(self);
        runner.finish()
    }

    pub fn fuzzy_ids_query_filtered(
        &self,
        catalog: &Catalog,
        query: &str,
        limit: usize,
        filter: &QueryFilter,
    ) -> Vec<Slot> {
        if filter.exact
            || filter.sort != SortBy::Name
            || filter.reverse
            || filter.needs_meta()
            || query.trim().is_empty()
        {
            return Vec::new();
        }
        let raw = self.fuzzy_ids_filtered(
            catalog,
            query,
            if filter.exclude.is_empty() && filter.max_depth.is_none() && !filter.no_nested {
                limit
            } else {
                limit.saturating_mul(4).min(4096)
            },
            Filter {
                kind: filter.kind,
                under: filter.under,
            },
        );
        if filter.exclude.is_empty() && filter.max_depth.is_none() && !filter.no_nested {
            return raw;
        }
        let mut depth_cache = FastDepthMap::default();
        let mut exclude_cache = FastU32Map::default();
        let mut out = Vec::with_capacity(limit.min(raw.len()));
        for slot in raw {
            let entry = &catalog.entries[slot.0 as usize];
            if entry.id == FREE {
                continue;
            }
            if let Some(max_depth) = filter.max_depth {
                let Some(depth) = catalog.depth_under(entry.parent, filter.under, &mut depth_cache)
                else {
                    continue;
                };
                if depth > max_depth {
                    continue;
                }
            }
            if !filter.exclude.is_empty()
                && catalog.is_excluded_id(
                    entry.id,
                    entry.parent,
                    &filter.exclude,
                    &mut exclude_cache,
                )
            {
                continue;
            }
            out.push(slot);
            if out.len() == limit {
                break;
            }
        }
        out
    }

    pub fn fuzzy_ids_filtered(
        &self,
        catalog: &Catalog,
        query: &str,
        limit: usize,
        filter: Filter,
    ) -> Vec<Slot> {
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
        let mut fuzzer = Fuzzer::new(catalog, &query, token, limit, filter);
        let solo = Solo::enter();
        let groups = catalog.shares(&[(0, 0, catalog.text)], solo.0, PARALLEL_BYTES);
        if groups.len() <= 1 {
            for &segment in groups.iter().flatten() {
                fuzzer.scan(segment);
            }
        } else {
            let query = &query;
            let found: Vec<Vec<FuzzyKey>> = std::thread::scope(|scope| {
                let workers: Vec<_> = groups[1..]
                    .iter()
                    .map(|group| {
                        scope.spawn(move || {
                            let mut local = Fuzzer::new(catalog, query, token, limit, filter);
                            for &segment in group {
                                local.scan(segment);
                            }
                            local.heap.into_vec()
                        })
                    })
                    .collect();
                for &segment in &groups[0] {
                    fuzzer.scan(segment);
                }
                workers
                    .into_iter()
                    .map(|worker| worker.join().unwrap_or_default())
                    .collect()
            });
            for key in found.into_iter().flatten() {
                fuzzer.offer(key);
            }
        }
        for &(slot, start, end) in &self.delta {
            fuzzer.push(&self.delta_names[start as usize..end as usize], slot, None);
        }
        fuzzer.finish()
    }
}

enum NameMatcher {
    Any,
    Exact(Vec<u8>),
    Pattern {
        parsed: Query,
        pattern: Vec<u8>,
        finder: Box<Finder<'static>>,
    },
}

impl NameMatcher {
    fn new(query: &str, exact: bool) -> Option<Self> {
        let trimmed = query.trim();
        if exact {
            if trimmed.is_empty() {
                return None;
            }
            let needle = fold(trimmed).into_bytes();
            if needle.is_empty() || needle.contains(&0) {
                return None;
            }
            return Some(Self::Exact(needle));
        }
        if trimmed.is_empty() {
            return Some(Self::Any);
        }
        let parsed = Query::parse(query);
        if parsed.text.is_empty() && parsed.extensions.is_empty() {
            return Some(Self::Any);
        }
        let pattern = parsed.pattern().as_bytes().to_vec();
        if pattern.contains(&0) {
            return None;
        }
        let finder = Box::new(Finder::new(&pattern).into_owned());
        Some(Self::Pattern {
            parsed,
            pattern,
            finder,
        })
    }

    fn matches(&self, folded: &[u8]) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(needle) => folded == needle.as_slice(),
            Self::Pattern { parsed, finder, .. } => {
                parsed.accepts(folded) && finder.find(folded).is_some()
            }
        }
    }

    fn needle(&self) -> &[u8] {
        match self {
            Self::Any => b"",
            Self::Exact(needle) => needle,
            Self::Pattern { parsed, .. } => parsed.text.as_bytes(),
        }
    }
}

type MetaKey = (u64, u8, u32);
type RevNameKey = (Reverse<Box<[u8]>>, u32);

struct QueryRunner<'a> {
    catalog: &'a Catalog,
    matcher: &'a NameMatcher,
    limit: usize,
    filter: &'a QueryFilter,
    folder_sizes: Option<&'a FolderSizes>,
    name_heap: BinaryHeap<RankKey>,
    rev_name_heap: BinaryHeap<RevNameKey>,
    meta_heap: BinaryHeap<MetaKey>,
    noise_cache: FastU32Map,
    depth_cache: FastDepthMap,
    exclude_cache: FastU32Map,
    nested_cache: FastU32Map,
    nested_chain: Vec<u32>,
    scratch: Vec<u8>,
}

impl<'a> QueryRunner<'a> {
    fn new(
        catalog: &'a Catalog,
        matcher: &'a NameMatcher,
        limit: usize,
        filter: &'a QueryFilter,
        folder_sizes: Option<&'a FolderSizes>,
    ) -> Self {
        Self {
            catalog,
            matcher,
            limit,
            filter,
            folder_sizes,
            name_heap: if filter.sort == SortBy::Name && !filter.reverse {
                BinaryHeap::with_capacity(limit + 1)
            } else {
                BinaryHeap::new()
            },
            rev_name_heap: if filter.sort == SortBy::Name && filter.reverse {
                BinaryHeap::with_capacity(limit + 1)
            } else {
                BinaryHeap::new()
            },
            meta_heap: if filter.sort != SortBy::Name {
                BinaryHeap::with_capacity(limit + 1)
            } else {
                BinaryHeap::new()
            },
            noise_cache: FastU32Map::default(),
            depth_cache: FastDepthMap::default(),
            exclude_cache: FastU32Map::default(),
            nested_cache: FastU32Map::default(),
            nested_chain: Vec::new(),
            scratch: Vec::new(),
        }
    }

    fn entry_size(&self, pos: usize, directory: bool) -> u64 {
        if directory {
            self.folder_sizes.map_or(0, |fs| fs.get(Slot(pos as u32)))
        } else {
            self.catalog.sizes[pos]
        }
    }

    fn meta_primary(&self, pos: usize, directory: bool) -> u64 {
        match self.filter.sort {
            SortBy::Size => {
                let size = self.entry_size(pos, directory);
                if self.filter.reverse {
                    size
                } else {
                    u64::MAX - size
                }
            }
            SortBy::Modified => {
                let mtime = self.catalog.modified[pos];
                if mtime == 0 {
                    u64::MAX
                } else if self.filter.reverse {
                    u64::from(mtime)
                } else {
                    u64::from(u32::MAX - mtime)
                }
            }
            SortBy::Name => 0,
        }
    }

    fn passes_meta_bounds(&self, pos: usize, directory: bool) -> bool {
        if self.filter.modified_after.is_some() || self.filter.modified_before.is_some() {
            let mtime = self.catalog.modified[pos];
            if mtime == 0 {
                return false;
            }
            if self
                .filter
                .modified_after
                .is_some_and(|after| mtime < after)
            {
                return false;
            }
            if self
                .filter
                .modified_before
                .is_some_and(|before| mtime > before)
            {
                return false;
            }
        }
        if self.filter.min_size.is_some() || self.filter.max_size.is_some() {
            let size = self.entry_size(pos, directory);
            if self.filter.min_size.is_some_and(|min| size < min) {
                return false;
            }
            if self.filter.max_size.is_some_and(|max| size > max) {
                return false;
            }
        }
        true
    }

    fn passes_scope_and_exclude(&mut self, pos: usize) -> bool {
        let entry = &self.catalog.entries[pos];
        if self.filter.under.is_some() || self.filter.max_depth.is_some() {
            let Some(depth) =
                self.catalog
                    .depth_under(entry.parent, self.filter.under, &mut self.depth_cache)
            else {
                return false;
            };
            if self.filter.max_depth.is_some_and(|max| depth > max) {
                return false;
            }
        }
        if !self.filter.exclude.is_empty()
            && self.catalog.is_excluded_id(
                entry.id,
                entry.parent,
                &self.filter.exclude,
                &mut self.exclude_cache,
            )
        {
            return false;
        }
        true
    }

    fn dir_matches_self(&mut self, dir_pos: usize) -> bool {
        let entry = &self.catalog.entries[dir_pos];
        if entry.id == FREE || !entry.directory || !self.filter.kind.accepts(true) {
            return false;
        }
        if !matches!(self.matcher, NameMatcher::Any) {
            self.scratch.clear();
            fold_into(self.catalog.name(entry), &mut self.scratch);
            if !self.matcher.matches(&self.scratch) {
                return false;
            }
        }
        if !self.passes_meta_bounds(dir_pos, true) {
            return false;
        }
        self.passes_scope_and_exclude(dir_pos)
    }

    fn has_matching_ancestor(&mut self, mut parent: u64) -> bool {
        if !self.filter.no_nested || !self.filter.kind.accepts(true) {
            return false;
        }
        self.nested_chain.clear();
        let mut found = false;
        for _ in 0..4096 {
            if self.filter.under == Some(parent) || parent == FREE || is_root(parent) {
                break;
            }
            let Some(next) = self.catalog.position(parent) else {
                break;
            };
            let key = next as u32;
            if let Some(&cached) = self.nested_cache.get(&key) {
                found = cached != 0;
                break;
            }
            let dir = &self.catalog.entries[next];
            if !dir.directory {
                break;
            }
            let next_parent = dir.parent;
            self.nested_chain.push(key);
            if self.dir_matches_self(next) {
                found = true;
                break;
            }
            parent = next_parent;
        }
        let flag = u8::from(found);
        for &key in &self.nested_chain {
            self.nested_cache.insert(key, flag);
        }
        found
    }

    fn entry_noise(&mut self, pos: usize, name_opt: Option<&[u8]>) -> u8 {
        let catalog = self.catalog;
        let entry = &catalog.entries[pos];
        let leaf = match name_opt {
            Some(name) => std::str::from_utf8(name)
                .map_or(0, |folded| file_noise(folded).max(segment_noise(folded))),
            None => {
                self.scratch.clear();
                fold_into(catalog.name(entry), &mut self.scratch);
                std::str::from_utf8(&self.scratch)
                    .map_or(0, |folded| file_noise(folded).max(segment_noise(folded)))
            }
        };
        if leaf == 2 {
            return 2;
        }
        if !catalog.stale {
            return leaf.max(entry.noise);
        }
        leaf.max(catalog.dir_noise(entry.parent, &mut self.noise_cache))
    }

    fn consider(&mut self, name_opt: Option<&[u8]>, slot: u32) {
        let pos = slot as usize;
        let entry = &self.catalog.entries[pos];
        if entry.id == FREE || !self.filter.kind.accepts(entry.directory) {
            return;
        }
        let directory = entry.directory;
        let parent = entry.parent;
        if let Some(name) = name_opt
            && let NameMatcher::Pattern { parsed, .. } = self.matcher
            && !parsed.accepts(name)
        {
            return;
        }
        if !self.passes_meta_bounds(pos, directory) {
            return;
        }
        if self.filter.sort != SortBy::Name {
            let primary = self.meta_primary(pos, directory);
            if self.meta_heap.len() == self.limit
                && let Some(&worst) = self.meta_heap.peek()
                && (primary, 0, 0) > worst
            {
                return;
            }
            if !self.passes_scope_and_exclude(pos) || self.has_matching_ancestor(parent) {
                return;
            }
            let noise = self.entry_noise(pos, name_opt);
            let key = (primary, noise, slot);
            if self.meta_heap.len() < self.limit {
                self.meta_heap.push(key);
            } else if let Some(&worst) = self.meta_heap.peek()
                && key < worst
            {
                self.meta_heap.pop();
                self.meta_heap.push(key);
            }
            return;
        }
        if self.filter.reverse {
            if !self.passes_scope_and_exclude(pos) || self.has_matching_ancestor(parent) {
                return;
            }
            let mut owned_buf = Vec::new();
            let folded: &[u8] = match name_opt {
                Some(name) => name,
                None => {
                    fold_into(
                        self.catalog.name(&self.catalog.entries[pos]),
                        &mut owned_buf,
                    );
                    &owned_buf
                }
            };
            if self.rev_name_heap.len() == self.limit
                && let Some((Reverse(worst_name), worst_slot)) = self.rev_name_heap.peek()
                && (folded < worst_name.as_ref()
                    || (folded == worst_name.as_ref() && slot > *worst_slot))
            {
                return;
            }
            let key = (Reverse(folded.to_vec().into_boxed_slice()), slot);
            if self.rev_name_heap.len() < self.limit {
                self.rev_name_heap.push(key);
            } else {
                self.rev_name_heap.pop();
                self.rev_name_heap.push(key);
            }
            return;
        }
        let mut owned_buf = Vec::new();
        let folded: &[u8] = match name_opt {
            Some(name) => name,
            None => {
                fold_into(
                    self.catalog.name(&self.catalog.entries[pos]),
                    &mut owned_buf,
                );
                &owned_buf
            }
        };
        let tier = tier_of(folded, self.matcher.needle(), directory);
        let len = folded.len().min(usize::from(u16::MAX)) as u16;
        let floor = if self.catalog.stale { 0 } else { entry.noise };
        let worst = (self.name_heap.len() == self.limit)
            .then(|| self.name_heap.peek().copied())
            .flatten();
        if worst.is_some_and(|worst| (floor, tier, len, slot) > worst) {
            return;
        }
        if !self.passes_scope_and_exclude(pos) || self.has_matching_ancestor(parent) {
            return;
        }
        let Ok(folded_str) = std::str::from_utf8(folded) else {
            return;
        };
        let leaf = file_noise(folded_str).max(segment_noise(folded_str));
        let noise = if leaf == 2 || !self.catalog.stale {
            leaf.max(floor)
        } else {
            if worst.is_some_and(|worst| (leaf, tier, len, slot) > worst) {
                return;
            }
            leaf.max(self.catalog.dir_noise(parent, &mut self.noise_cache))
        };
        let key = (noise, tier, len, slot);
        if self.name_heap.len() < self.limit {
            self.name_heap.push(key);
        } else if let Some(&worst) = self.name_heap.peek()
            && key < worst
        {
            self.name_heap.pop();
            self.name_heap.push(key);
        }
    }

    fn scan_segment(&mut self, finder: &Finder<'_>, (from, first, to): Segment) {
        let catalog = self.catalog;
        let names = &catalog.names;
        let (mut position, mut row, mut start) = (from, first, from);
        while position < to {
            let Some(offset) = finder.find(&names[position..to]) else {
                break;
            };
            let found = position + offset;
            (row, start) = catalog.locate(found, row, start);
            let end = catalog.row_end(found);
            if !catalog.is_dirty(row) {
                self.consider(Some(&names[start..end]), row as u32);
            }
            row += 1;
            start = end + 1;
            position = start;
        }
    }

    fn walk_segment(&mut self, (from, first, to): Segment) {
        let catalog = self.catalog;
        let names = &catalog.names;
        let (mut row, mut start) = (first, from);
        while start < to {
            let end = catalog.row_end(start);
            if !catalog.is_dirty(row) {
                self.consider(Some(&names[start..end]), row as u32);
            }
            row += 1;
            start = end + 1;
        }
    }

    fn run(&mut self, index: &SearchIndex) {
        let catalog = self.catalog;
        match self.matcher {
            NameMatcher::Any => {
                for pos in 0..catalog.entries.len() {
                    self.consider(None, pos as u32);
                }
            }
            NameMatcher::Exact(needle) => {
                for &(slot, start, end) in &index.delta {
                    let name = &index.delta_names[start as usize..end as usize];
                    if name == needle.as_slice() {
                        self.consider(Some(name), slot);
                    }
                }
                let (mut row, mut start) = catalog.first_row_at_least(needle);
                while row < catalog.rows {
                    let end = catalog.row_end(start);
                    let name = &catalog.names[start..end];
                    if name != needle.as_slice() {
                        break;
                    }
                    if !catalog.is_dirty(row) {
                        self.consider(Some(name), row as u32);
                    }
                    row += 1;
                    start = end + 1;
                }
            }
            NameMatcher::Pattern {
                parsed,
                pattern,
                finder,
            } => {
                let single = pattern.len() == 1 && parsed.extensions.is_empty();
                for &(slot, start, end) in &index.delta {
                    let name = &index.delta_names[start as usize..end as usize];
                    if finder.find(name).is_some() {
                        self.consider(Some(name), slot);
                    }
                }
                if single {
                    let (low, low_start) = catalog.first_row_at_least(pattern);
                    let (high, high_start) = match successor(pattern) {
                        Some(next) => catalog.first_row_at_least(&next),
                        None => (catalog.rows, catalog.text),
                    };
                    let _ = high;
                    self.walk_segment((low_start, low, high_start));
                    return;
                }
                let mut parts = vec![pattern.as_slice()];
                if let [extension] = parsed.extensions.as_slice() {
                    parts.push(extension.as_bytes());
                }
                let pieces = catalog.pieces(&[(0, 0, catalog.text)], &gram_mask(&parts));
                for &(_, segment) in &pieces {
                    self.scan_segment(finder, segment);
                }
            }
        }
    }

    fn finish(self) -> Vec<Slot> {
        let catalog = self.catalog;
        if self.filter.sort != SortBy::Name {
            let mut ranked = self.meta_heap.into_vec();
            ranked.sort_unstable_by(|a, b| {
                (a.0, a.1).cmp(&(b.0, b.1)).then_with(|| {
                    let left = &catalog.entries[a.2 as usize];
                    let right = &catalog.entries[b.2 as usize];
                    catalog
                        .name(left)
                        .cmp(catalog.name(right))
                        .then(left.id.cmp(&right.id))
                })
            });
            return ranked.into_iter().map(|(_, _, slot)| Slot(slot)).collect();
        }
        if self.filter.reverse {
            let mut ranked = self.rev_name_heap.into_vec();
            ranked.sort_unstable_by(|a, b| {
                b.0.0.cmp(&a.0.0).then_with(|| {
                    let left = &catalog.entries[a.1 as usize];
                    let right = &catalog.entries[b.1 as usize];
                    catalog
                        .name(right)
                        .cmp(catalog.name(left))
                        .then(left.id.cmp(&right.id))
                })
            });
            return ranked.into_iter().map(|(_, slot)| Slot(slot)).collect();
        }
        let mut ranked = self.name_heap.into_vec();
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
}

struct Scan<'a> {
    catalog: &'a Catalog,
    finder: Finder<'static>,
    position: usize,
    row: usize,
    start: usize,
}

impl<'a> Iterator for Scan<'a> {
    type Item = (&'a [u8], u32);

    fn next(&mut self) -> Option<Self::Item> {
        let catalog: &'a Catalog = self.catalog;
        let names = &catalog.names;
        if self.position >= catalog.text {
            return None;
        }
        let found = self.position + self.finder.find(&names[self.position..catalog.text])?;
        let (row, start) = catalog.locate(found, self.row, self.start);
        let end = catalog.row_end(found);
        self.row = row + 1;
        self.start = end + 1;
        self.position = end + 1;
        Some((&names[start..end], row as u32))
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
            size: 0,
            modified: 0,
        }
    }

    fn record_meta(
        id: u64,
        parent: u64,
        directory: bool,
        name: &str,
        size: u64,
        modified: u32,
    ) -> Record {
        Record {
            id,
            parent,
            reason: 0,
            directory,
            name: name.encode_utf16().collect(),
            size,
            modified,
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
        catalog.insert(record_meta(21, 5, true, "Thư mục", 0, 1_790_000_000));
        catalog.insert(record_meta(
            22,
            21,
            false,
            "Đồ án.docx",
            4_294_967_500,
            1_796_688_000,
        ));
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
        let file_slot = loaded.slot_of_id(22).unwrap();
        assert_eq!(
            loaded.entry_meta(file_slot),
            Some((false, 4_294_967_500, 1_796_688_000))
        );
        let dir_slot = loaded.slot_of_id(21).unwrap();
        assert_eq!(loaded.entry_meta(dir_slot), Some((true, 0, 1_790_000_000)));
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

    #[test]
    fn stored_noise_follows_directory_renames_moves_and_new_files() {
        fn ranked(catalog: &Catalog, index: &SearchIndex) -> Vec<PathBuf> {
            index
                .ranked_ids(catalog, "notes", 5)
                .into_iter()
                .filter_map(|slot| catalog.path("D:\\", slot))
                .collect()
        }
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(20, 5, true, "projects", 0));
        catalog.insert(record(21, 5, true, "temp", 0));
        catalog.insert(record(22, 20, true, "draft", 0));
        catalog.insert(record(23, 22, false, "notes.txt", 0));
        catalog.insert(record(24, 21, false, "notes.md", 0));
        let mut index = catalog.search_index();
        assert_eq!(
            ranked(&catalog, &index),
            [
                PathBuf::from(r"D:\projects\draft\notes.txt"),
                PathBuf::from(r"D:\temp\notes.md"),
            ]
        );
        assert!(catalog.apply(record(20, 5, true, "tmp", RENAME_NEW_NAME)));
        index.update(&mut catalog);
        assert_eq!(
            ranked(&catalog, &index),
            [
                PathBuf::from(r"D:\temp\notes.md"),
                PathBuf::from(r"D:\tmp\draft\notes.txt"),
            ]
        );
        assert!(catalog.apply(record(22, 5, true, "draft", RENAME_NEW_NAME)));
        assert!(catalog.apply(record(25, 20, false, "notes", FILE_CREATE)));
        index.update(&mut catalog);
        assert_eq!(
            ranked(&catalog, &index),
            [
                PathBuf::from(r"D:\draft\notes.txt"),
                PathBuf::from(r"D:\tmp\notes"),
                PathBuf::from(r"D:\temp\notes.md"),
            ]
        );
    }

    #[test]
    fn shrunk_catalog_grows_in_small_steps() {
        let mut catalog = Catalog::new(1, 0);
        for index in 0..4096u64 {
            catalog.insert(record(
                20 + index,
                5,
                false,
                &format!("file {index}.txt"),
                0,
            ));
        }
        catalog.shrink_to_fit();
        catalog.insert(record(9000, 5, false, "late.txt", FILE_CREATE));
        assert!(catalog.entries.capacity() < catalog.entries.len() * 5 / 4);
        assert!(catalog.names.capacity() < catalog.names.len() * 5 / 4);
        let index = catalog.search_index();
        assert!(catalog.entries.capacity() <= catalog.entries.len() + 1024);
        assert_eq!(index.ranked_ids(&catalog, "late", 5).len(), 1);
    }

    #[test]
    fn directory_scope_resolves_nested_renamed_and_accented_folders() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(20, 5, true, "Projects", 0));
        catalog.insert(record(21, 20, true, "gonavo", 0));
        catalog.insert(record(22, 5, true, "backup", 0));
        catalog.insert(record(23, 22, true, "Projects", 0));
        catalog.insert(record(24, 23, true, "gonavo", 0));
        catalog.insert(record(25, 5, true, "Báo", 0));
        catalog.insert(record(26, 5, true, "Bao", 0));
        catalog.insert(record(27, 21, false, "gonavo", 0));
        let mut index = catalog.search_index();

        assert_eq!(index.directory_scope(&catalog, &[]), Scope::All);
        assert_eq!(
            index.directory_scope(&catalog, &["projects", "GONAVO"]),
            Scope::Under(21)
        );
        assert_eq!(
            index.directory_scope(&catalog, &["backup", "Projects", "gonavo"]),
            Scope::Under(24)
        );
        assert_eq!(index.directory_scope(&catalog, &["gonavo"]), Scope::Missing);
        assert_eq!(index.directory_scope(&catalog, &["Báo"]), Scope::Under(25));
        assert_eq!(index.directory_scope(&catalog, &["Bao"]), Scope::Under(26));
        assert_eq!(
            index.directory_scope(&catalog, &["Projects", "gonavo", "gonavo"]),
            Scope::Missing
        );

        assert!(catalog.apply(record(28, 21, true, "src", FILE_CREATE)));
        index.update(&mut catalog);
        assert_eq!(
            index.directory_scope(&catalog, &["Projects", "gonavo", "src"]),
            Scope::Under(28)
        );
    }

    #[test]
    fn ranked_ids_filtered_scopes_by_directory_and_entry_kind() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(20, 5, true, "Projects", 0));
        catalog.insert(record(21, 20, true, "gonavo", 0));
        catalog.insert(record(22, 21, true, "src", 0));
        catalog.insert(record(23, 22, false, "main.rs", 0));
        catalog.insert(record(24, 21, true, "main", 0));
        catalog.insert(record(25, 20, true, "other", 0));
        for i in 0..30u64 {
            catalog.insert(record(100 + i, 25, false, &format!("a{i:02}.rs"), 0));
        }
        catalog.insert(record(26, 25, false, "main.rs", 0));
        let index = catalog.search_index();

        let gonavo_scope = match index.directory_scope(&catalog, &["Projects", "gonavo"]) {
            Scope::Under(id) => Some(id),
            other => panic!("expected Scope::Under, got {other:?}"),
        };
        let scoped_files: Vec<PathBuf> = index
            .ranked_ids_filtered(
                &catalog,
                "main",
                10,
                Filter {
                    kind: EntryKind::Files,
                    under: gonavo_scope,
                },
            )
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(
            scoped_files,
            [PathBuf::from(r"D:\Projects\gonavo\src\main.rs")]
        );

        let scoped_folders: Vec<PathBuf> = index
            .ranked_ids_filtered(
                &catalog,
                "main",
                10,
                Filter {
                    kind: EntryKind::Folders,
                    under: gonavo_scope,
                },
            )
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(scoped_folders, [PathBuf::from(r"D:\Projects\gonavo\main")]);

        let scoped_ext: Vec<PathBuf> = index
            .ranked_ids_filtered(
                &catalog,
                ".rs",
                5,
                Filter {
                    kind: EntryKind::Files,
                    under: gonavo_scope,
                },
            )
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(
            scoped_ext,
            [PathBuf::from(r"D:\Projects\gonavo\src\main.rs")]
        );
    }

    #[test]
    fn fuzzy_ids_filtered_respects_directory_scope_and_entry_kind() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record(20, 5, true, "alpha", 0));
        catalog.insert(record(21, 20, false, "launcher_window.rs", 0));
        catalog.insert(record(22, 20, true, "launcher_widgets", 0));
        catalog.insert(record(23, 5, true, "beta", 0));
        catalog.insert(record(24, 23, false, "launcher_window.rs", 0));
        let index = catalog.search_index();

        let files: Vec<PathBuf> = index
            .fuzzy_ids_filtered(
                &catalog,
                "lwin",
                10,
                Filter {
                    kind: EntryKind::Files,
                    under: Some(20),
                },
            )
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(files, [PathBuf::from(r"D:\alpha\launcher_window.rs")]);

        let folders: Vec<PathBuf> = index
            .fuzzy_ids_filtered(
                &catalog,
                "lw",
                10,
                Filter {
                    kind: EntryKind::Folders,
                    under: Some(20),
                },
            )
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(folders, [PathBuf::from(r"D:\alpha\launcher_widgets")]);
    }

    #[test]
    fn sorts_by_size_and_modified_without_query_and_computes_folder_sizes_with_hardlinks() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert_link(record_meta(20, 5, true, "Games", 0, 1_700_000_000));
        catalog.insert_link(record_meta(
            21,
            20,
            true,
            "Genshin Impact",
            0,
            1_700_000_000,
        ));
        catalog.insert_link(record_meta(
            22,
            21,
            false,
            "audio.pck",
            5_000,
            1_710_000_000,
        ));
        catalog.insert_link(record_meta(23, 5, true, "Projects", 0, 1_750_000_000));
        catalog.insert_link(record_meta(24, 23, true, "gonavo", 0, 1_760_000_000));
        catalog.insert_link(record_meta(25, 24, true, "target", 0, 1_790_000_000));
        catalog.insert_link(record_meta(26, 25, true, "release", 0, 1_790_000_000));
        catalog.insert_link(record_meta(27, 25, true, "deps", 0, 1_790_000_000));
        // Hard-linked binary inside target\release and target\deps (1,000 bytes physical!)
        catalog.insert_link(record_meta(
            28,
            26,
            false,
            "gonavo.exe",
            1_000,
            1_795_000_000,
        ));
        catalog.insert_link(record_meta(28, 27, false, "gonavo-abc.exe", 0, 0));
        // Extensionless big file (3,000 bytes)
        catalog.insert_link(record_meta(29, 24, false, "BIGBLOB", 3_000, 1_720_000_000));
        // Old temp file (2,000 bytes)
        catalog.insert_link(record_meta(30, 5, true, "Temp", 0, 1_600_000_000));
        catalog.insert_link(record_meta(31, 30, false, "old.vmrs", 2_000, 1_650_000_000));
        let index = catalog.search_index();

        // 1. Top files by size with empty query (includes extensionless BIGBLOB!)
        let top_files: Vec<PathBuf> = index
            .query_filtered(
                &catalog,
                "",
                10,
                &QueryFilter {
                    kind: EntryKind::Files,
                    sort: SortBy::Size,
                    ..Default::default()
                },
                None,
            )
            .into_iter()
            .filter_map(|s| catalog.path("D:\\", s))
            .collect();
        assert_eq!(
            top_files,
            [
                PathBuf::from(r"D:\Games\Genshin Impact\audio.pck"),
                PathBuf::from(r"D:\Projects\gonavo\BIGBLOB"),
                PathBuf::from(r"D:\Temp\old.vmrs"),
                PathBuf::from(r"D:\Projects\gonavo\target\release\gonavo.exe"),
                PathBuf::from(r"D:\Projects\gonavo\target\deps\gonavo-abc.exe"),
            ]
        );

        // 2. Exclude Genshin Impact -> BIGBLOB becomes #1!
        let excluded_files: Vec<PathBuf> = index
            .query_filtered(
                &catalog,
                "",
                3,
                &QueryFilter {
                    kind: EntryKind::Files,
                    exclude: vec![21],
                    sort: SortBy::Size,
                    ..Default::default()
                },
                None,
            )
            .into_iter()
            .filter_map(|s| catalog.path("D:\\", s))
            .collect();
        assert_eq!(
            excluded_files,
            [
                PathBuf::from(r"D:\Projects\gonavo\BIGBLOB"),
                PathBuf::from(r"D:\Temp\old.vmrs"),
                PathBuf::from(r"D:\Projects\gonavo\target\release\gonavo.exe"),
            ]
        );

        // 3. Folder sizes deduplicate hard links (target = 1000, Projects = 4000, Games = 5000, Temp = 2000)
        let fsizes = catalog.folder_sizes(None, &[]);
        assert_eq!(fsizes.get(catalog.slot_of_id(25).unwrap()), 1_000);
        assert_eq!(fsizes.get(catalog.slot_of_id(23).unwrap()), 4_000);
        assert_eq!(fsizes.get(catalog.slot_of_id(20).unwrap()), 5_000);
        assert_eq!(fsizes.get(catalog.slot_of_id(30).unwrap()), 2_000);

        // Folder sizes with Genshin excluded: Games becomes 0!
        let fsizes_ex = catalog.folder_sizes(None, &[21]);
        assert_eq!(fsizes_ex.get(catalog.slot_of_id(20).unwrap()), 0);
        assert_eq!(fsizes_ex.get(catalog.slot_of_id(23).unwrap()), 4_000);

        // 4. Top-level folders (--max-depth 1 --folders --sort size)
        let top_dirs: Vec<PathBuf> = index
            .query_filtered(
                &catalog,
                "",
                10,
                &QueryFilter {
                    kind: EntryKind::Folders,
                    max_depth: Some(1),
                    sort: SortBy::Size,
                    ..Default::default()
                },
                Some(&fsizes),
            )
            .into_iter()
            .filter_map(|s| catalog.path("D:\\", s))
            .collect();
        assert_eq!(
            top_dirs,
            [
                PathBuf::from(r"D:\Games"),
                PathBuf::from(r"D:\Projects"),
                PathBuf::from(r"D:\Temp"),
            ]
        );

        // 5. Filter by modified date (--older-than 1_715_000_000 --files --sort modified --reverse)
        let old_files: Vec<PathBuf> = index
            .query_filtered(
                &catalog,
                "",
                10,
                &QueryFilter {
                    kind: EntryKind::Files,
                    modified_before: Some(1_715_000_000),
                    sort: SortBy::Modified,
                    reverse: true,
                    ..Default::default()
                },
                None,
            )
            .into_iter()
            .filter_map(|s| catalog.path("D:\\", s))
            .collect();
        assert_eq!(
            old_files,
            [
                PathBuf::from(r"D:\Temp\old.vmrs"),
                PathBuf::from(r"D:\Games\Genshin Impact\audio.pck"),
            ]
        );
    }

    #[test]
    fn exact_match_and_no_nested_suppress_substrings_and_nested_node_modules() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert_link(record_meta(20, 5, true, "app", 0, 1_700_000_000));
        catalog.insert_link(record_meta(21, 20, true, "node_modules", 0, 1_700_000_000));
        catalog.insert_link(record_meta(22, 21, true, "pkg", 0, 1_700_000_000));
        catalog.insert_link(record_meta(23, 22, true, "node_modules", 0, 1_700_000_000));
        catalog.insert_link(record_meta(24, 23, false, "a.js", 500, 1_700_000_000));
        catalog.insert_link(record_meta(25, 21, false, "b.js", 1_500, 1_700_000_000));
        catalog.insert_link(record_meta(
            26,
            20,
            true,
            "my_node_modules_backup",
            0,
            1_700_000_000,
        ));
        catalog.insert_link(record_meta(27, 5, true, "web", 0, 1_700_000_000));
        catalog.insert_link(record_meta(28, 27, true, "node_modules", 0, 1_700_000_000));
        catalog.insert_link(record_meta(29, 28, false, "c.js", 5_000, 1_700_000_000));
        // Dotfile exact match (must NOT treat .gitignore as extension filter!)
        catalog.insert_link(record_meta(30, 20, false, ".gitignore", 100, 1_700_000_000));
        catalog.insert_link(record_meta(
            31,
            20,
            false,
            "foo.gitignore",
            200,
            1_700_000_000,
        ));
        let index = catalog.search_index();
        let fsizes = catalog.folder_sizes(None, &[]);

        let nm: Vec<PathBuf> = index
            .query_filtered(
                &catalog,
                "node_modules",
                20,
                &QueryFilter {
                    kind: EntryKind::Folders,
                    exact: true,
                    no_nested: true,
                    sort: SortBy::Size,
                    ..Default::default()
                },
                Some(&fsizes),
            )
            .into_iter()
            .filter_map(|s| catalog.path("D:\\", s))
            .collect();
        assert_eq!(
            nm,
            [
                PathBuf::from(r"D:\web\node_modules"),
                PathBuf::from(r"D:\app\node_modules"),
            ]
        );
        assert_eq!(fsizes.get(catalog.slot_of_id(21).unwrap()), 2_000);
        assert_eq!(fsizes.get(catalog.slot_of_id(28).unwrap()), 5_000);

        let exact_dotfile: Vec<PathBuf> = index
            .query_filtered(
                &catalog,
                ".gitignore",
                10,
                &QueryFilter {
                    exact: true,
                    ..Default::default()
                },
                None,
            )
            .into_iter()
            .filter_map(|s| catalog.path("D:\\", s))
            .collect();
        assert_eq!(exact_dotfile, [PathBuf::from(r"D:\app\.gitignore")]);
    }

    #[test]
    fn rename_preserves_metadata_and_stale_meta_bitset_survives_relayout() {
        let mut catalog = Catalog::new(1, 0);
        catalog.insert(record_meta(
            20,
            5,
            false,
            "movie.mkv",
            4_000_000_000,
            1_790_000_000,
        ));
        let mut index = catalog.search_index();

        // Rename via USN (size=0, modified=0) must preserve size and modified!
        assert!(catalog.apply(record(20, 5, false, "film.mkv", RENAME_NEW_NAME)));
        index.update(&mut catalog);
        let slot = catalog.slot_of_id(20).unwrap();
        assert_eq!(
            catalog.entry_meta(slot),
            Some((false, 4_000_000_000, 1_790_000_000))
        );

        // Mark stale, force relayout, then drain stale IDs -> still resolves to 20!
        catalog.mark_meta_stale(20);
        assert_eq!(catalog.stale_meta_count(), 1);
        catalog.remove_unreachable();
        assert_eq!(catalog.take_stale_meta_ids(), vec![20]);
        assert_eq!(catalog.stale_meta_count(), 0);
    }
}
