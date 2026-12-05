use crate::catalog::{CHANGE_REASONS, Catalog, Record, invalid_data, is_indexable, validate_name};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::ptr::{null, null_mut};

const ENUM_USN_DATA: u32 = 0x900b3;
const READ_USN_JOURNAL: u32 = 0x900bb;
const QUERY_USN_JOURNAL: u32 = 0x900f4;
const ERROR_HANDLE_EOF: i32 = 38;
const ERROR_JOURNAL_ENTRY_DELETED: i32 = 1181;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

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

pub struct Volume {
    handle: File,
    pub key: String,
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
        Ok(Self { handle, key })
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
            walk_records(&batch[8..], |record| catalog.insert(record))?;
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
            walk_records(&batch[8..], |record| changed |= catalog.apply(record))?;
            catalog.cursor = next;
        }
        Ok((self.journal()?.id == journal.id).then_some(changed))
    }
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
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes(pair.try_into().unwrap()))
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
