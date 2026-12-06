use crate::catalog::{
    CHANGE_REASONS, Catalog, HARD_LINK_CHANGE, Record, invalid_data, is_indexable, validate_name,
};
use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::ptr::{null, null_mut};

const GET_NTFS_VOLUME_DATA: u32 = 0x90064;
const GET_NTFS_FILE_RECORD: u32 = 0x90068;
const ENUM_USN_DATA: u32 = 0x900b3;
const READ_USN_JOURNAL: u32 = 0x900bb;
const QUERY_USN_JOURNAL: u32 = 0x900f4;
const ERROR_HANDLE_EOF: i32 = 38;
const ERROR_JOURNAL_ENTRY_DELETED: i32 = 1181;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const MFT_RECORD_MASK: u64 = (1 << 48) - 1;
const MFT_FLAG_IN_USE: u16 = 0x0001;
const MFT_FLAG_DIRECTORY: u16 = 0x0002;
const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;
const NAMESPACE_DOS: u8 = 2;
const USA_STRIDE: usize = 512;
const READ_CHUNK: usize = 4 * 1024 * 1024;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(
        device: RawHandle,
        control: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;

    fn GetVolumeInformationW(
        root: *const u16,
        volume_name: *mut u16,
        volume_size: u32,
        serial: *mut u32,
        component_size: *mut u32,
        flags: *mut u32,
        fs_name: *mut u16,
        fs_size: u32,
    ) -> i32;

    fn GetVolumeNameForVolumeMountPointW(root: *const u16, name: *mut u16, size: u32) -> i32;
}

#[derive(Clone, Copy)]
pub struct Journal {
    id: u64,
    first: i64,
    next: i64,
}

impl Journal {
    pub fn covers(self, catalog: &Catalog) -> bool {
        self.id == catalog.journal_id && (self.first..=self.next).contains(&catalog.cursor)
    }
}

#[derive(Clone, Copy)]
struct VolumeData {
    bytes_per_cluster: u64,
    bytes_per_record: usize,
    mft_valid_length: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DataRun {
    lcn: Option<u64>,
    clusters: u64,
}

struct ParsedRecord {
    in_use: bool,
    directory: bool,
    sequence: u16,
    base_record: u64,
    names: Vec<(u64, Vec<u16>)>,
}

pub struct Volume {
    handle: File,
    pub key: String,
    record_size: usize,
    cluster_size: u64,
}

impl Volume {
    pub fn open(drive: &str) -> io::Result<Self> {
        let root: Vec<u16> = format!("{drive}\\\0").encode_utf16().collect();
        let mut fs = [0u16; 32];
        let success = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            )
        };
        if success == 0 {
            return Err(io::Error::last_os_error());
        }
        if !fs
            .into_iter()
            .take_while(|&unit| unit != 0)
            .eq("NTFS".encode_utf16())
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Bản thử chỉ hỗ trợ ổ NTFS",
            ));
        }
        let mut name = [0u16; 64];
        if unsafe {
            GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let name = String::from_utf16_lossy(&name);
        let key = name
            .split_once('{')
            .and_then(|(_, rest)| rest.split_once('}'))
            .map(|(key, _)| key)
            .filter(|key| {
                key.len() == 36 && key.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            })
            .ok_or_else(invalid_data)?
            .to_ascii_lowercase();
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(0x7)
            .open(format!(r"\\.\{drive}"))?;
        let mut volume = Self {
            handle,
            key,
            record_size: 1024,
            cluster_size: 4096,
        };
        if let Ok(data) = volume.volume_data() {
            volume.record_size = data.bytes_per_record;
            volume.cluster_size = data.bytes_per_cluster;
        }
        Ok(volume)
    }

    fn control(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        let mut written = 0;
        let input_ptr = if input.is_empty() {
            null()
        } else {
            input.as_ptr().cast()
        };
        let success = unsafe {
            DeviceIoControl(
                self.handle.as_raw_handle(),
                code,
                input_ptr,
                input.len() as u32,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut written,
                null_mut(),
            )
        };
        if success == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(written as usize)
    }

    fn volume_data(&self) -> io::Result<VolumeData> {
        let mut output = [0u8; 96];
        if self.control(GET_NTFS_VOLUME_DATA, &[], &mut output)? < 96 {
            return Err(invalid_data());
        }
        let bytes_per_cluster = u64::from(u32_at(&output, 44));
        let bytes_per_record = u32_at(&output, 48) as usize;
        let mft_valid_length = i64_at(&output, 56);
        if bytes_per_cluster == 0
            || bytes_per_record < 512
            || !bytes_per_record.is_multiple_of(USA_STRIDE)
            || !bytes_per_cluster.is_multiple_of(bytes_per_record as u64)
                && !(bytes_per_record as u64).is_multiple_of(bytes_per_cluster)
            || mft_valid_length <= 0
        {
            return Err(invalid_data());
        }
        Ok(VolumeData {
            bytes_per_cluster,
            bytes_per_record,
            mft_valid_length: mft_valid_length as u64,
        })
    }

    fn read_mft_record(&self, record_number: u64) -> io::Result<Option<Vec<u8>>> {
        let input = record_number.to_le_bytes();
        let mut output = vec![0u8; 12 + self.record_size.max(1024)];
        let length = self.control(GET_NTFS_FILE_RECORD, &input, &mut output)?;
        if length < 12 {
            return Err(invalid_data());
        }
        let returned = u64_at(&output, 0) & MFT_RECORD_MASK;
        let record_len = u32_at(&output, 8) as usize;
        if returned != record_number || record_len == 0 || 12 + record_len > length {
            return Ok(None);
        }
        Ok(Some(output[12..12 + record_len].to_vec()))
    }

    fn read_attr_list_bytes(&self, record: &[u8]) -> Option<Vec<u8>> {
        let mut offset = first_attr_offset(record)?;
        let used = used_size(record);
        while offset + 16 <= used {
            let kind = u32_at(record, offset);
            if kind == ATTR_END {
                break;
            }
            let len = u32_at(record, offset + 4) as usize;
            if len < 16 || offset + len > used {
                break;
            }
            if kind == ATTR_ATTRIBUTE_LIST {
                let non_resident = record[offset + 8];
                if non_resident == 0 {
                    let content_len = u32_at(record, offset + 16) as usize;
                    let content_off = usize::from(u16_at(record, offset + 20));
                    if content_off + content_len <= len {
                        return Some(
                            record[offset + content_off..offset + content_off + content_len]
                                .to_vec(),
                        );
                    }
                } else if len >= 64 {
                    let runs_off = usize::from(u16_at(record, offset + 32));
                    let data_size = u64_at(record, offset + 48) as usize;
                    if runs_off < len && data_size > 0 && data_size <= 4 * 1024 * 1024 {
                        let runs = decode_data_runs(&record[offset + runs_off..offset + len]);
                        return self.read_runs_bytes(&runs, data_size).ok();
                    }
                }
            }
            offset += len;
        }
        None
    }

    fn read_runs_bytes(&self, runs: &[DataRun], limit: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(limit);
        let cluster = self.cluster_size as usize;
        for &run in runs {
            if out.len() >= limit {
                break;
            }
            let total = (run.clusters as usize).saturating_mul(cluster);
            let need = (limit - out.len()).min(total);
            match run.lcn {
                None => out.resize(out.len() + need, 0),
                Some(lcn) => {
                    let aligned = need.div_ceil(cluster) * cluster;
                    let mut buf = vec![0u8; aligned];
                    self.read_exact_at(lcn * self.cluster_size, &mut buf)?;
                    out.extend_from_slice(&buf[..need]);
                }
            }
        }
        Ok(out)
    }

    fn read_exact_at(&self, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let read = self.handle.seek_read(buf, offset)?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Không đọc đủ dữ liệu MFT",
                ));
            }
            offset += read as u64;
            buf = &mut buf[read..];
        }
        Ok(())
    }

    fn mft_runs(&self) -> io::Result<Vec<DataRun>> {
        let mft0 = self.read_mft_record(0)?.ok_or_else(invalid_data)?;
        let mut segments: Vec<(i64, Vec<DataRun>)> = Vec::new();
        collect_unnamed_data_runs(&mft0, &mut segments);
        if let Some(list) = self.read_attr_list_bytes(&mft0) {
            let mut seen = HashSet::new();
            seen.insert(0u64);
            for ext_num in attribute_list_records(&list, ATTR_DATA) {
                if seen.insert(ext_num)
                    && let Ok(Some(ext)) = self.read_mft_record(ext_num)
                {
                    collect_unnamed_data_runs(&ext, &mut segments);
                }
            }
        }
        if segments.is_empty() {
            return Err(invalid_data());
        }
        segments.sort_by_key(|(vcn, _)| *vcn);
        Ok(segments.into_iter().flat_map(|(_, runs)| runs).collect())
    }

    fn read_file_links(&self, id: u64) -> io::Result<Vec<Record>> {
        let number = id & MFT_RECORD_MASK;
        let expected_seq = (id >> 48) as u16;
        let Some(raw) = self.read_mft_record(number)? else {
            return Ok(Vec::new());
        };
        let Some(parsed) = parse_mft_record(&raw) else {
            return Ok(Vec::new());
        };
        if !parsed.in_use || parsed.base_record != 0 || parsed.sequence != expected_seq {
            return Ok(Vec::new());
        }
        let mut names = parsed.names;
        if let Some(list) = self.read_attr_list_bytes(&raw) {
            let mut seen = HashSet::new();
            seen.insert(number);
            for ext_num in attribute_list_records(&list, ATTR_FILE_NAME) {
                if seen.insert(ext_num)
                    && let Ok(Some(ext)) = self.read_mft_record(ext_num)
                    && let Some(ext_parsed) = parse_mft_record(&ext)
                    && ext_parsed.in_use
                    && ext_parsed.base_record == id
                {
                    names.extend(ext_parsed.names);
                }
            }
        }
        Ok(names
            .into_iter()
            .map(|(parent, name)| Record {
                id,
                parent,
                reason: 0,
                directory: parsed.directory,
                name,
            })
            .collect())
    }

    pub fn journal(&self) -> io::Result<Journal> {
        let mut output = [0u8; 80];
        if self.control(QUERY_USN_JOURNAL, &[], &mut output)? < 56 {
            return Err(invalid_data());
        }
        let journal = Journal {
            id: u64_at(&output, 0),
            first: i64_at(&output, 8).max(i64_at(&output, 24)),
            next: i64_at(&output, 16),
        };
        if journal.first < 0 || journal.next < journal.first {
            return Err(invalid_data());
        }
        Ok(journal)
    }

    pub fn build(&self, journal: Journal) -> io::Result<Catalog> {
        let mut catalog = match self.build_mft(journal) {
            Ok(catalog) => catalog,
            Err(_) => self.build_enum_usn(journal)?,
        };
        catalog.shrink_to_fit();
        Ok(catalog)
    }

    fn build_mft(&self, journal: Journal) -> io::Result<Catalog> {
        let data = self.volume_data()?;
        let runs = self.mft_runs()?;
        let mut catalog = Catalog::new(journal.id, journal.next);
        let record_size = data.bytes_per_record;
        let cluster_size = data.bytes_per_cluster;
        let chunk_clusters = (READ_CHUNK as u64 / cluster_size).max(1);
        let mut buffer = vec![0u8; (chunk_clusters * cluster_size) as usize];
        let mut mft_offset: u64 = 0;
        let mut carry = Vec::new();
        let mut extensions: Vec<(u64, u64, Vec<u16>)> = Vec::new();

        for run in runs {
            if mft_offset >= data.mft_valid_length {
                break;
            }
            let run_bytes = run.clusters.saturating_mul(cluster_size);
            let Some(start_lcn) = run.lcn else {
                carry.clear();
                mft_offset = mft_offset.saturating_add(run_bytes);
                continue;
            };
            let mut remaining = run.clusters;
            let mut lcn = start_lcn;
            while remaining > 0 && mft_offset < data.mft_valid_length {
                let take_clusters = remaining.min(chunk_clusters);
                let read_bytes = (take_clusters * cluster_size) as usize;
                let slice = &mut buffer[..read_bytes];
                self.read_exact_at(lcn * cluster_size, slice)?;
                let valid = (data.mft_valid_length - mft_offset).min(read_bytes as u64) as usize;
                let mut cursor = 0;
                if !carry.is_empty() {
                    let need = record_size - carry.len();
                    let take = need.min(valid);
                    carry.extend_from_slice(&slice[..take]);
                    cursor += take;
                    if carry.len() == record_size {
                        let rec_num =
                            (mft_offset + cursor as u64 - record_size as u64) / record_size as u64;
                        process_raw_record(rec_num, &mut carry, &mut catalog, &mut extensions);
                        carry.clear();
                    }
                }
                while cursor + record_size <= valid {
                    let rec_num = (mft_offset + cursor as u64) / record_size as u64;
                    process_raw_record(
                        rec_num,
                        &mut slice[cursor..cursor + record_size],
                        &mut catalog,
                        &mut extensions,
                    );
                    cursor += record_size;
                }
                if cursor < valid {
                    carry.extend_from_slice(&slice[cursor..valid]);
                }
                mft_offset += valid as u64;
                lcn += take_clusters;
                remaining -= take_clusters;
            }
        }

        for (base_id, parent, name) in extensions {
            if let Some(directory) = catalog.is_directory(base_id) {
                catalog.insert_link(Record {
                    id: base_id,
                    parent,
                    reason: 0,
                    directory,
                    name,
                });
            }
        }
        Ok(catalog)
    }

    fn build_enum_usn(&self, journal: Journal) -> io::Result<Catalog> {
        let mut catalog = Catalog::new(journal.id, journal.next);
        let mut input = [0u8; 24];
        input[16..24].copy_from_slice(&i64::MAX.to_le_bytes());
        let mut output = vec![0; 1024 * 1024];
        let mut position = 0;
        loop {
            let length = match self.control(ENUM_USN_DATA, &input, &mut output) {
                Ok(length) => length,
                Err(error) if error.raw_os_error() == Some(ERROR_HANDLE_EOF) => break,
                Err(error) => return Err(error),
            };
            let batch = output.get(..length).ok_or_else(invalid_data)?;
            if batch.len() < 8 {
                return Err(invalid_data());
            }
            let next = u64_at(batch, 0);
            if next <= position {
                return Err(invalid_data());
            }
            walk_records(&batch[8..], |record| catalog.insert_link(record))?;
            input[..8].copy_from_slice(&next.to_le_bytes());
            position = next;
        }
        Ok(catalog)
    }

    pub fn refresh(&self, catalog: &mut Catalog, journal: Journal) -> io::Result<Option<bool>> {
        if !journal.covers(catalog) {
            return Ok(None);
        }
        if catalog.cursor == journal.next {
            return Ok(Some(false));
        }
        let mut input = [0u8; 48];
        input[8..12].copy_from_slice(&CHANGE_REASONS.to_le_bytes());
        input[32..40].copy_from_slice(&journal.id.to_le_bytes());
        input[40..42].copy_from_slice(&2u16.to_le_bytes());
        input[42..44].copy_from_slice(&2u16.to_le_bytes());
        let mut output = vec![0; 1024 * 1024];
        let mut changed = false;
        let mut resync = Vec::new();
        let mut resync_seen = HashSet::new();
        while catalog.cursor < journal.next {
            input[..8].copy_from_slice(&catalog.cursor.to_le_bytes());
            let length = match self.control(READ_USN_JOURNAL, &input, &mut output) {
                Ok(length) => length,
                Err(error) => {
                    if error.raw_os_error() == Some(ERROR_JOURNAL_ENTRY_DELETED)
                        || !self.journal()?.covers(catalog)
                    {
                        return Ok(None);
                    }
                    return Err(error);
                }
            };
            let batch = output.get(..length).ok_or_else(invalid_data)?;
            if batch.len() < 8 {
                return Err(invalid_data());
            }
            let next = i64_at(batch, 0);
            if next <= catalog.cursor {
                return Err(invalid_data());
            }
            walk_records(&batch[8..], |record| {
                if record.reason & HARD_LINK_CHANGE != 0 || catalog.is_multi_link(record.id) {
                    if resync_seen.insert(record.id) {
                        resync.push(record.id);
                    }
                } else {
                    changed |= catalog.apply(record);
                }
            })?;
            catalog.cursor = next;
        }
        for id in resync {
            if let Ok(links) = self.read_file_links(id) {
                changed |= catalog.replace_links(id, links);
            }
        }
        Ok((self.journal()?.id == journal.id).then_some(changed))
    }
}

fn process_raw_record(
    rec_num: u64,
    raw: &mut [u8],
    catalog: &mut Catalog,
    extensions: &mut Vec<(u64, u64, Vec<u16>)>,
) {
    if !apply_usa_fixup(raw) {
        return;
    }
    let Some(parsed) = parse_mft_record(raw) else {
        return;
    };
    if !parsed.in_use {
        return;
    }
    if parsed.base_record == 0 {
        let id = (u64::from(parsed.sequence) << 48) | rec_num;
        if !is_indexable(id) {
            return;
        }
        for (parent, name) in parsed.names {
            catalog.insert_link(Record {
                id,
                parent,
                reason: 0,
                directory: parsed.directory,
                name,
            });
        }
    } else if is_indexable(parsed.base_record) {
        for (parent, name) in parsed.names {
            extensions.push((parsed.base_record, parent, name));
        }
    }
}

fn apply_usa_fixup(record: &mut [u8]) -> bool {
    if record.len() < 48 || &record[..4] != b"FILE" {
        return false;
    }
    let usa_offset = usize::from(u16_at(record, 4));
    let usa_count = usize::from(u16_at(record, 6));
    if usa_count < 2 || usa_offset + usa_count * 2 > record.len() {
        return false;
    }
    let check = [record[usa_offset], record[usa_offset + 1]];
    for sector in 1..usa_count {
        let end = sector * USA_STRIDE;
        if end > record.len() {
            return false;
        }
        if record[end - 2] != check[0] || record[end - 1] != check[1] {
            return false;
        }
        let replacement_offset = usa_offset + sector * 2;
        record[end - 2] = record[replacement_offset];
        record[end - 1] = record[replacement_offset + 1];
    }
    true
}

fn first_attr_offset(record: &[u8]) -> Option<usize> {
    if record.len() < 48 || &record[..4] != b"FILE" {
        return None;
    }
    let offset = usize::from(u16_at(record, 20));
    (offset >= 42 && offset < record.len()).then_some(offset)
}

fn used_size(record: &[u8]) -> usize {
    (u32_at(record, 24) as usize).min(record.len())
}

fn parse_mft_record(record: &[u8]) -> Option<ParsedRecord> {
    let mut offset = first_attr_offset(record)?;
    let sequence = u16_at(record, 16);
    let flags = u16_at(record, 22);
    let in_use = flags & MFT_FLAG_IN_USE != 0;
    let directory = flags & MFT_FLAG_DIRECTORY != 0;
    let base_record = u64_at(record, 32);
    let used = used_size(record);
    let mut names = Vec::new();
    if in_use {
        while offset + 16 <= used {
            let kind = u32_at(record, offset);
            if kind == ATTR_END {
                break;
            }
            let len = u32_at(record, offset + 4) as usize;
            if len < 16 || offset + len > used {
                break;
            }
            if kind == ATTR_FILE_NAME && record[offset + 8] == 0 {
                let content_len = u32_at(record, offset + 16) as usize;
                let content_off = usize::from(u16_at(record, offset + 20));
                if content_len >= 66 && content_off + content_len <= len {
                    let data = &record[offset + content_off..offset + content_off + content_len];
                    let parent = u64_at(data, 0);
                    let name_len = usize::from(data[64]);
                    let namespace = data[65];
                    if namespace != NAMESPACE_DOS && 66 + name_len * 2 <= data.len() {
                        let name: Vec<u16> = data[66..66 + name_len * 2]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|&pair| u16::from_le_bytes(pair))
                            .collect();
                        if validate_name(&name).is_ok() {
                            names.push((parent, name));
                        }
                    }
                }
            }
            offset += len;
        }
    }
    Some(ParsedRecord {
        in_use,
        directory,
        sequence,
        base_record,
        names,
    })
}

fn collect_unnamed_data_runs(record: &[u8], out: &mut Vec<(i64, Vec<DataRun>)>) {
    let Some(mut offset) = first_attr_offset(record) else {
        return;
    };
    let used = used_size(record);
    while offset + 16 <= used {
        let kind = u32_at(record, offset);
        if kind == ATTR_END {
            break;
        }
        let len = u32_at(record, offset + 4) as usize;
        if len < 16 || offset + len > used {
            break;
        }
        if kind == ATTR_DATA && record[offset + 8] == 1 && record[offset + 9] == 0 && len >= 40 {
            let lowest_vcn = i64_at(record, offset + 16);
            let runs_off = usize::from(u16_at(record, offset + 32));
            if runs_off < len {
                let runs = decode_data_runs(&record[offset + runs_off..offset + len]);
                if !runs.is_empty() {
                    out.push((lowest_vcn, runs));
                }
            }
        }
        offset += len;
    }
}

fn attribute_list_records(list: &[u8], wanted_type: u32) -> Vec<u64> {
    let mut out = Vec::new();
    let mut offset = 0;
    while offset + 26 <= list.len() {
        let kind = u32_at(list, offset);
        let len = usize::from(u16_at(list, offset + 4));
        if len < 26 || offset + len > list.len() {
            break;
        }
        if kind == wanted_type {
            out.push(u64_at(list, offset + 16) & MFT_RECORD_MASK);
        }
        offset += len;
    }
    out
}

fn decode_data_runs(bytes: &[u8]) -> Vec<DataRun> {
    let mut runs = Vec::new();
    let mut pos = 0;
    let mut current_lcn: i64 = 0;
    while pos < bytes.len() {
        let header = bytes[pos];
        pos += 1;
        if header == 0 {
            break;
        }
        let len_size = usize::from(header & 0x0F);
        let off_size = usize::from(header >> 4);
        if len_size == 0 || len_size > 8 || off_size > 8 || pos + len_size + off_size > bytes.len()
        {
            break;
        }
        let mut clusters = 0u64;
        for index in 0..len_size {
            clusters |= u64::from(bytes[pos + index]) << (index * 8);
        }
        pos += len_size;
        let lcn = if off_size == 0 {
            None
        } else {
            let mut delta = 0i64;
            for index in 0..off_size {
                delta |= i64::from(bytes[pos + index]) << (index * 8);
            }
            if bytes[pos + off_size - 1] & 0x80 != 0 && off_size < 8 {
                delta |= !0i64 << (off_size * 8);
            }
            pos += off_size;
            current_lcn = current_lcn.saturating_add(delta);
            (current_lcn >= 0).then_some(current_lcn as u64)
        };
        if clusters > 0 {
            runs.push(DataRun { lcn, clusters });
        }
    }
    runs
}

fn walk_records(mut batch: &[u8], mut visit: impl FnMut(Record)) -> io::Result<()> {
    while !batch.is_empty() {
        if batch.len() < 60 {
            return Err(invalid_data());
        }
        let length = u32_at(batch, 0) as usize;
        let major = u16_at(batch, 4);
        if length < 60 || length > batch.len() || !length.is_multiple_of(8) || major != 2 {
            return Err(invalid_data());
        }
        let record = &batch[..length];
        batch = &batch[length..];
        let id = u64_at(record, 8);
        if !is_indexable(id) {
            continue;
        }
        let name_length = usize::from(u16_at(record, 56));
        let name_offset = usize::from(u16_at(record, 58));
        if name_offset < 60 || !name_offset.is_multiple_of(2) || !name_length.is_multiple_of(2) {
            return Err(invalid_data());
        }
        let name = record
            .get(name_offset..name_offset + name_length)
            .ok_or_else(invalid_data)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect::<Vec<_>>();
        validate_name(&name)?;
        visit(Record {
            id,
            parent: u64_at(record, 16),
            reason: u32_at(record, 40),
            directory: u32_at(record, 52) & FILE_ATTRIBUTE_DIRECTORY != 0,
            name,
        });
    }
    Ok(())
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn i64_at(bytes: &[u8], offset: usize) -> i64 {
    i64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_name_attr(parent: u64, namespace: u8, name: &str) -> Vec<u8> {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let content_len = 66 + utf16.len() * 2;
        let attr_len = (24 + content_len).div_ceil(8) * 8;
        let mut out = vec![0u8; attr_len];
        out[0..4].copy_from_slice(&ATTR_FILE_NAME.to_le_bytes());
        out[4..8].copy_from_slice(&(attr_len as u32).to_le_bytes());
        out[8] = 0;
        out[16..20].copy_from_slice(&(content_len as u32).to_le_bytes());
        out[20..22].copy_from_slice(&24u16.to_le_bytes());
        out[24..32].copy_from_slice(&parent.to_le_bytes());
        out[24 + 64] = utf16.len() as u8;
        out[24 + 65] = namespace;
        for (index, unit) in utf16.iter().enumerate() {
            let at = 24 + 66 + index * 2;
            out[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        out
    }

    fn build_record(
        sequence: u16,
        flags: u16,
        base: u64,
        attrs: &[Vec<u8>],
        with_usa: bool,
    ) -> Vec<u8> {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(b"FILE");
        rec[4..6].copy_from_slice(&48u16.to_le_bytes());
        rec[6..8].copy_from_slice(&3u16.to_le_bytes());
        rec[16..18].copy_from_slice(&sequence.to_le_bytes());
        let first_attr = 56usize;
        rec[20..22].copy_from_slice(&(first_attr as u16).to_le_bytes());
        rec[22..24].copy_from_slice(&flags.to_le_bytes());
        rec[32..40].copy_from_slice(&base.to_le_bytes());
        let mut cursor = first_attr;
        for attr in attrs {
            rec[cursor..cursor + attr.len()].copy_from_slice(attr);
            cursor += attr.len();
        }
        rec[cursor..cursor + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        cursor += 4;
        rec[24..28].copy_from_slice(&(cursor as u32).to_le_bytes());
        if with_usa {
            let check = 0x1234u16.to_le_bytes();
            rec[48..50].copy_from_slice(&check);
            let s1 = [rec[510], rec[511]];
            let s2 = [rec[1022], rec[1023]];
            rec[50..52].copy_from_slice(&s1);
            rec[52..54].copy_from_slice(&s2);
            rec[510..512].copy_from_slice(&check);
            rec[1022..1024].copy_from_slice(&check);
        }
        rec
    }

    #[test]
    fn decodes_signed_and_sparse_ntfs_data_runs() {
        let runs = decode_data_runs(&[0x21, 0x10, 0x00, 0x04, 0x11, 0x08, 0xF0, 0x01, 0x05, 0x00]);
        assert_eq!(
            runs,
            vec![
                DataRun {
                    lcn: Some(0x0400),
                    clusters: 16,
                },
                DataRun {
                    lcn: Some(0x0400 - 16),
                    clusters: 8,
                },
                DataRun {
                    lcn: None,
                    clusters: 5,
                },
            ]
        );
    }

    #[test]
    fn parses_multiple_hard_links_skips_dos_and_applies_usa_fixup() {
        let mut raw = build_record(
            7,
            MFT_FLAG_IN_USE,
            0,
            &[
                file_name_attr(20, 1, "my-tool.exe"),
                file_name_attr(20, NAMESPACE_DOS, "MYTOOL~1.EXE"),
                file_name_attr(21, 3, "my_tool.exe"),
            ],
            true,
        );
        let mut catalog = Catalog::new(1, 0);
        let mut extensions = Vec::new();
        catalog.insert_link(Record {
            id: 20,
            parent: 5,
            reason: 0,
            directory: true,
            name: "release".encode_utf16().collect(),
        });
        catalog.insert_link(Record {
            id: 21,
            parent: 20,
            reason: 0,
            directory: true,
            name: "deps".encode_utf16().collect(),
        });
        process_raw_record(30, &mut raw, &mut catalog, &mut extensions);
        assert!(extensions.is_empty());
        assert_eq!(catalog.counts(), (2, 2));
        let index = catalog.search_index();
        assert_eq!(
            index.search(&catalog, "D:\\", "my-tool.exe", 20).paths,
            [std::path::PathBuf::from(r"D:\release\my-tool.exe")]
        );
        assert_eq!(
            index.search(&catalog, "D:\\", "my_tool.exe", 20).paths,
            [std::path::PathBuf::from(r"D:\release\deps\my_tool.exe")]
        );
        assert_eq!(index.search(&catalog, "D:\\", "MYTOOL~1", 20).total, 0);
    }
}
