use crate::catalog::{Catalog, EntryKind, Filter, Scope, SearchIndex};
use crate::ntfs::Volume;
use crate::pipe::{Endpoint, IO_TIMEOUT, REQUEST_LIMIT, RESPONSE_LIMIT, read_frame, write_frame};
use crate::visibility::Root;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact, SetProcessWorkingSetSizeEx};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    ProcessPowerThrottling, SetProcessInformation,
};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

const RESULT_LIMIT: usize = 20;
pub const CLI_MAX_LIMIT: usize = 1000;
const DRIVE_LIMIT: usize = 26;
const CONTENT_PREFIX: &str = "\x01content\t";
const CLI_PREFIX: &str = "\0query\t";
const CONTENT_LIMIT: usize = 320;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliQuery<'a> {
    pub query: &'a str,
    pub limit: usize,
    pub kind: EntryKind,
    pub scope: Option<&'a Path>,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedCli<'a> {
    limit: usize,
    kind: EntryKind,
    scope: Option<(u8, Vec<&'a str>)>,
    query: &'a str,
}

pub fn compact_heap() {
    unsafe {
        let heap = GetProcessHeap();
        if !heap.is_null() {
            HeapCompact(heap, 0);
        }
        SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
    }
}

fn prefer_performance() {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            std::ptr::from_ref(&state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
}

struct Drive {
    letter: u8,
    volume: Volume,
    state: Option<(Catalog, SearchIndex)>,
}

struct Found {
    response: Vec<u8>,
    journal: Duration,
    access: Duration,
    root: Option<Root>,
}

impl Found {
    fn new(journal: Duration) -> Self {
        Self {
            response: Vec::new(),
            journal,
            access: Duration::ZERO,
            root: None,
        }
    }

    fn collect(
        self,
        response: &mut Vec<u8>,
        journal: &mut Duration,
        access: &mut Duration,
        roots: &mut Vec<Root>,
    ) {
        response.extend_from_slice(&self.response);
        *journal += self.journal;
        *access += self.access;
        roots.extend(self.root);
    }
}

fn each_drive<T: Send>(drives: &mut [Drive], work: impl Fn(&mut Drive) -> T + Sync) -> Vec<T> {
    let Some((first, rest)) = drives.split_first_mut() else {
        return Vec::new();
    };
    if rest.is_empty() {
        return vec![work(first)];
    }
    let work = &work;
    std::thread::scope(|scope| {
        let others: Vec<_> = rest
            .iter_mut()
            .map(|drive| scope.spawn(move || work(drive)))
            .collect();
        let mut out = vec![work(first)];
        for other in others {
            out.push(
                other
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        out
    })
}

impl Drive {
    fn name(&self) -> String {
        format!("{}:", self.letter as char)
    }
}

pub fn fixed_drives() -> u32 {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|index| mask & (1 << index) != 0)
        .filter(|index| {
            let root: Vec<u16> = format!("{}:\\\0", (b'A' + index) as char)
                .encode_utf16()
                .collect();
            (unsafe { GetDriveTypeW(root.as_ptr()) }) == DRIVE_FIXED
        })
        .fold(0, |mask, index| mask | (1 << index))
}

fn sync_drives(drives: &mut Vec<Drive>, mask: u32, log: bool) {
    drives.retain(|drive| mask & (1 << (drive.letter - b'A')) != 0);
    for index in 0..26u8 {
        let letter = b'A' + index;
        if mask & (1 << index) == 0 || drives.iter().any(|drive| drive.letter == letter) {
            continue;
        }
        let name = format!("{}:", letter as char);
        let opened = Volume::open(&name).and_then(|volume| {
            let state = build(&volume)?;
            Ok(Drive {
                letter,
                volume,
                state: Some(state),
            })
        });
        match opened {
            Ok(drive) => {
                if log {
                    let (files, folders) = drive.state.as_ref().unwrap().0.counts();
                    println!("Đã lập chỉ mục ổ {name}: {files} tệp, {folders} thư mục.");
                }
                drives.push(drive);
            }
            Err(error) => {
                if log {
                    eprintln!("Bỏ qua ổ {name}: {error}");
                }
            }
        }
    }
    drives.sort_by_key(|drive| drive.letter);
    compact_heap();
}

pub fn serve(log: bool) -> io::Result<()> {
    prefer_performance();
    let endpoint = Endpoint::new();
    let mut server = endpoint.listen()?;
    let mut mask = fixed_drives();
    let mut drives = Vec::new();
    sync_drives(&mut drives, mask, log);
    let mut trace = std::env::var_os("GONAVO_BROKER_TIMING_FILE")
        .map(|path| OpenOptions::new().append(true).create(true).open(path))
        .transpose()?;
    if log {
        println!("Bộ lập chỉ mục đã sẵn sàng.");
    }
    loop {
        server.accept(|pipe| {
            let request = read_frame(pipe, REQUEST_LIMIT)?;
            let query = std::str::from_utf8(&request).map_err(io::Error::other)?;
            if !valid_request(query) {
                return Err(invalid_request());
            }
            drop(endpoint.impersonate(pipe)?);
            let current = fixed_drives();
            if current != mask {
                mask = current;
                sync_drives(&mut drives, mask, log);
            }
            let start = Instant::now();
            let deadline = start + IO_TIMEOUT / 2;
            let mut response = Vec::new();
            let mut journal = Duration::ZERO;
            let mut access_time = Duration::ZERO;
            if let Some(ext_spec) = query.strip_prefix(CONTENT_PREFIX) {
                let extensions: Vec<String> = ext_spec
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_ascii_lowercase())
                    .collect();
                let per_drive = (CONTENT_LIMIT / drives.len().max(1)).max(80);
                for drive in drives.iter_mut() {
                    if Instant::now() >= deadline {
                        break;
                    }
                    if refresh(drive).is_err() {
                        continue;
                    }
                    let Some((catalog, _)) = drive.state.as_ref() else {
                        continue;
                    };
                    let slots = catalog.content_slots(&extensions, per_drive);
                    if slots.is_empty() {
                        continue;
                    }
                    let _identity = endpoint.impersonate(pipe)?;
                    if let Ok(mut root) = Root::open(&drive.volume.key) {
                        visible_response_limit(
                            &mut root,
                            catalog,
                            &slots,
                            &format!("{}\\", drive.name()),
                            deadline,
                            per_drive,
                            RESPONSE_LIMIT,
                            false,
                            &mut access_time,
                            &mut response,
                        );
                    }
                }
                write_frame(pipe, &response)?;
                read_frame(pipe, 0)?;
                return Ok(());
            }
            let measure = trace.is_some();
            let client = &*pipe;
            if let Some(rest) = query.strip_prefix(CLI_PREFIX) {
                let parsed = decode_cli_request(rest).ok_or_else(invalid_request)?;
                let target_letter = parsed.scope.as_ref().map(|(letter, _)| *letter);
                let active_drives = drives
                    .iter()
                    .filter(|drive| target_letter.is_none_or(|letter| drive.letter == letter))
                    .count();
                let drive_budget = RESPONSE_LIMIT / active_drives.max(1);
                let ranked = each_drive(&mut drives, |drive| -> io::Result<Found> {
                    if target_letter.is_some_and(|letter| drive.letter != letter) {
                        return Ok(Found::new(Duration::ZERO));
                    }
                    let began = Instant::now();
                    let refreshed = refresh(drive);
                    let mut found = Found::new(began.elapsed());
                    if refreshed.is_err() {
                        return Ok(found);
                    }
                    let Some((catalog, index)) = drive.state.as_ref() else {
                        return Ok(found);
                    };
                    let slots = cli_slots(index, catalog, &parsed, false);
                    if slots.is_empty() {
                        return Ok(found);
                    }
                    let _identity = endpoint.impersonate(client)?;
                    if let Ok(mut root) = Root::open(&drive.volume.key) {
                        visible_response_limit(
                            &mut root,
                            catalog,
                            &slots,
                            &format!("{}\\", drive.name()),
                            deadline,
                            parsed.limit,
                            drive_budget,
                            measure,
                            &mut found.access,
                            &mut found.response,
                        );
                        found.root = Some(root);
                    }
                    Ok(found)
                });
                let mut roots = Vec::new();
                for found in ranked {
                    found?.collect(&mut response, &mut journal, &mut access_time, &mut roots);
                }
                if response.is_empty() && Instant::now() < deadline {
                    let fuzzy = each_drive(&mut drives, |drive| -> io::Result<Found> {
                        if target_letter.is_some_and(|letter| drive.letter != letter) {
                            return Ok(Found::new(Duration::ZERO));
                        }
                        let mut found = Found::new(Duration::ZERO);
                        if Instant::now() >= deadline {
                            return Ok(found);
                        }
                        let Some((catalog, index)) = drive.state.as_ref() else {
                            return Ok(found);
                        };
                        let slots = cli_slots(index, catalog, &parsed, true);
                        if slots.is_empty() {
                            return Ok(found);
                        }
                        let _identity = endpoint.impersonate(client)?;
                        if let Ok(mut root) = Root::open(&drive.volume.key) {
                            visible_response_limit(
                                &mut root,
                                catalog,
                                &slots,
                                &format!("{}\\", drive.name()),
                                deadline,
                                parsed.limit,
                                drive_budget,
                                measure,
                                &mut found.access,
                                &mut found.response,
                            );
                            found.root = Some(root);
                        }
                        Ok(found)
                    });
                    for found in fuzzy {
                        found?.collect(&mut response, &mut journal, &mut access_time, &mut roots);
                    }
                }
                let searched = start.elapsed();
                write_frame(pipe, &response)?;
                drop(roots);
                read_frame(pipe, 0)?;
                if let Some(trace) = trace.as_mut() {
                    let _ = writeln!(
                        trace,
                        "{},{},{},{}",
                        journal.as_micros(),
                        0,
                        access_time.as_micros(),
                        searched
                            .saturating_sub(journal)
                            .saturating_sub(access_time)
                            .as_micros()
                    );
                }
                return Ok(());
            }
            let drive_budget = RESPONSE_LIMIT / drives.len().max(1);
            let ranked = each_drive(&mut drives, |drive| -> io::Result<Found> {
                let began = Instant::now();
                let refreshed = refresh(drive);
                let mut found = Found::new(began.elapsed());
                if refreshed.is_err() {
                    return Ok(found);
                }
                let Some((catalog, index)) = drive.state.as_ref() else {
                    return Ok(found);
                };
                let _identity = endpoint.impersonate(client)?;
                if let Ok(mut root) = Root::open(&drive.volume.key) {
                    visible_response(
                        &mut root,
                        catalog,
                        &index.ranked_ids(catalog, query, RESULT_LIMIT * 6),
                        &format!("{}\\", drive.name()),
                        deadline,
                        drive_budget,
                        measure,
                        &mut found.access,
                        &mut found.response,
                    );
                    found.root = Some(root);
                }
                Ok(found)
            });
            let mut roots = Vec::new();
            for found in ranked {
                found?.collect(&mut response, &mut journal, &mut access_time, &mut roots);
            }
            if response.is_empty() && Instant::now() < deadline {
                let fuzzy = each_drive(&mut drives, |drive| -> io::Result<Found> {
                    let mut found = Found::new(Duration::ZERO);
                    if Instant::now() >= deadline {
                        return Ok(found);
                    }
                    let Some((catalog, index)) = drive.state.as_ref() else {
                        return Ok(found);
                    };
                    let slots = index.fuzzy_ids(catalog, query, RESULT_LIMIT * 4);
                    if slots.is_empty() {
                        return Ok(found);
                    }
                    let _identity = endpoint.impersonate(client)?;
                    if let Ok(mut root) = Root::open(&drive.volume.key) {
                        visible_response(
                            &mut root,
                            catalog,
                            &slots,
                            &format!("{}\\", drive.name()),
                            deadline,
                            drive_budget,
                            measure,
                            &mut found.access,
                            &mut found.response,
                        );
                        found.root = Some(root);
                    }
                    Ok(found)
                });
                for found in fuzzy {
                    found?.collect(&mut response, &mut journal, &mut access_time, &mut roots);
                }
            }
            let searched = start.elapsed();
            write_frame(pipe, &response)?;
            drop(roots);
            read_frame(pipe, 0)?;
            if let Some(trace) = trace.as_mut() {
                let _ = writeln!(
                    trace,
                    "{},{},{},{}",
                    journal.as_micros(),
                    0,
                    access_time.as_micros(),
                    searched
                        .saturating_sub(journal)
                        .saturating_sub(access_time)
                        .as_micros()
                );
            }
            Ok(())
        })?;
    }
}

fn refresh(drive: &mut Drive) -> io::Result<()> {
    let mut current = match drive.state.take() {
        Some(previous) => previous,
        None => build(&drive.volume)?,
    };
    let changes = drive
        .volume
        .refresh(&mut current.0, drive.volume.journal()?);
    match changes {
        Ok(Some(true)) => current.1.update(&mut current.0),
        Ok(Some(false)) => {}
        Ok(None) => {
            current = build(&drive.volume)?;
            compact_heap();
        }
        Err(error) => return Err(error),
    }
    drive.state = Some(current);
    Ok(())
}

fn build(volume: &Volume) -> io::Result<(Catalog, SearchIndex)> {
    for _ in 0..3 {
        let mut catalog = volume.build(volume.journal()?)?;
        if volume.refresh(&mut catalog, volume.journal()?)?.is_some() {
            catalog.remove_unreachable();
            let index = catalog.search_index();
            compact_heap();
            return Ok((catalog, index));
        }
    }
    Err(io::Error::other(
        "Không dựng được chỉ mục do nhật ký NTFS thay đổi",
    ))
}

#[allow(clippy::too_many_arguments)]
fn visible_response(
    root: &mut Root,
    catalog: &Catalog,
    slots: &[crate::catalog::Slot],
    prefix: &str,
    deadline: Instant,
    byte_limit: usize,
    measure_access: bool,
    access_time: &mut Duration,
    response: &mut Vec<u8>,
) {
    visible_response_limit(
        root,
        catalog,
        slots,
        prefix,
        deadline,
        RESULT_LIMIT,
        byte_limit,
        measure_access,
        access_time,
        response,
    );
}

#[allow(clippy::too_many_arguments)]
fn visible_response_limit(
    root: &mut Root,
    catalog: &Catalog,
    slots: &[crate::catalog::Slot],
    prefix: &str,
    deadline: Instant,
    limit: usize,
    byte_limit: usize,
    measure_access: bool,
    access_time: &mut Duration,
    response: &mut Vec<u8>,
) {
    let mut returned = 0;
    for &slot in slots {
        if Instant::now() >= deadline {
            break;
        }
        let Some(components) = catalog.path_components(slot) else {
            continue;
        };
        let start = measure_access.then(Instant::now);
        let visible = root.visible(&components);
        if let Some(start) = start {
            *access_time += start.elapsed();
        }
        if !visible {
            continue;
        }
        let mut path: Vec<u16> = prefix.encode_utf16().collect();
        for (position, component) in components.iter().enumerate() {
            if position > 0 {
                path.push(u16::from(b'\\'));
            }
            path.extend_from_slice(&component.name);
        }
        if response.len() + 4 + path.len() * 2 > byte_limit {
            break;
        }
        response.extend_from_slice(&(path.len() as u32).to_le_bytes());
        for unit in path {
            response.extend_from_slice(&unit.to_le_bytes());
        }
        returned += 1;
        if returned == limit {
            break;
        }
    }
}

pub fn content_candidates(extensions: &[String]) -> io::Result<Vec<PathBuf>> {
    let request = format!("{CONTENT_PREFIX}{}", extensions.join(","));
    if request.len() > REQUEST_LIMIT {
        return Err(invalid_request());
    }
    let mut pipe = Endpoint::new().connect()?;
    write_frame(&mut pipe, request.as_bytes())?;
    let response = read_frame(&mut pipe, RESPONSE_LIMIT)?;
    write_frame(&mut pipe, &[])?;
    let mut paths = decode_paths(&response)?;
    prioritize_content_paths(&mut paths);
    Ok(paths)
}

fn prioritize_content_paths(paths: &mut Vec<PathBuf>) {
    paths.retain(|p| !crate::content::is_ignored_path(&p.to_string_lossy().to_ascii_lowercase()));
    paths.sort_by_key(|p| {
        let lower = p.to_string_lossy().to_ascii_lowercase();
        (crate::content::path_priority(&lower), lower.len())
    });
}

pub fn query(query: &str) -> io::Result<Vec<PathBuf>> {
    if !valid_query(query) {
        return Err(invalid_request());
    }
    let mut pipe = Endpoint::new().connect()?;
    write_frame(&mut pipe, query.as_bytes())?;
    let response = read_frame(&mut pipe, RESPONSE_LIMIT)?;
    write_frame(&mut pipe, &[])?;
    decode_paths(&response)
}

pub fn query_cli(req: &CliQuery<'_>) -> io::Result<Vec<PathBuf>> {
    let encoded = encode_cli_request(req)?;
    let mut pipe = Endpoint::new().connect()?;
    write_frame(&mut pipe, encoded.as_bytes())?;
    let response = match read_frame(&mut pipe, RESPONSE_LIMIT) {
        Ok(response) => response,
        Err(error) if is_legacy_disconnect(&error) => {
            if req.scope.is_some() {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "legacy service"));
            }
            return query(req.query);
        }
        Err(error) => return Err(error),
    };
    write_frame(&mut pipe, &[])?;
    decode_paths_limit(&response, CLI_MAX_LIMIT * DRIVE_LIMIT)
}

fn is_legacy_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
    ) || matches!(error.raw_os_error(), Some(109 | 232 | 233))
}

fn candidate_budget(limit: usize) -> usize {
    limit
        .saturating_mul(6)
        .min(limit.saturating_mul(2).saturating_add(120))
        .min(4096)
}

fn fuzzy_budget(limit: usize) -> usize {
    limit
        .saturating_mul(4)
        .min(limit.saturating_mul(2).saturating_add(80))
        .min(2048)
}

fn cli_slots(
    index: &SearchIndex,
    catalog: &Catalog,
    parsed: &ParsedCli<'_>,
    fuzzy: bool,
) -> Vec<crate::catalog::Slot> {
    let under = match &parsed.scope {
        None => None,
        Some((_, parts)) => match index.directory_scope(catalog, parts) {
            Scope::All => None,
            Scope::Under(id) => Some(id),
            Scope::Missing => return Vec::new(),
        },
    };
    let filter = Filter {
        kind: parsed.kind,
        under,
    };
    if fuzzy {
        index.fuzzy_ids_filtered(catalog, parsed.query, fuzzy_budget(parsed.limit), filter)
    } else {
        index.ranked_ids_filtered(
            catalog,
            parsed.query,
            candidate_budget(parsed.limit),
            filter,
        )
    }
}

fn encode_cli_request(req: &CliQuery<'_>) -> io::Result<String> {
    if req.limit == 0 || !valid_query(req.query) {
        return Err(invalid_request());
    }
    let limit = req.limit.min(CLI_MAX_LIMIT);
    let kind = match req.kind {
        EntryKind::Any => 'a',
        EntryKind::Files => 'f',
        EntryKind::Folders => 'd',
    };
    let scope = match req.scope {
        None => "",
        Some(path) => {
            let text = path.to_str().ok_or_else(invalid_request)?;
            if text.bytes().any(|byte| byte < 0x20) || parse_scope(text).is_none() {
                return Err(invalid_request());
            }
            text
        }
    };
    let encoded = format!("{CLI_PREFIX}{limit}\t{kind}\t{scope}\t{}", req.query);
    if encoded.len() > REQUEST_LIMIT {
        return Err(invalid_request());
    }
    Ok(encoded)
}

fn decode_cli_request(rest: &str) -> Option<ParsedCli<'_>> {
    if rest.contains('\0') {
        return None;
    }
    let mut fields = rest.splitn(4, '\t');
    let limit = fields.next()?.parse::<usize>().ok()?;
    if limit == 0 || limit > CLI_MAX_LIMIT {
        return None;
    }
    let kind = match fields.next()? {
        "a" => EntryKind::Any,
        "f" => EntryKind::Files,
        "d" => EntryKind::Folders,
        _ => return None,
    };
    let scope_text = fields.next()?;
    if scope_text.bytes().any(|byte| byte < 0x20) {
        return None;
    }
    let scope = if scope_text.is_empty() {
        None
    } else {
        Some(parse_scope(scope_text)?)
    };
    let query = fields.next()?;
    if !valid_query(query) {
        return None;
    }
    Some(ParsedCli {
        limit,
        kind,
        scope,
        query,
    })
}

fn parse_scope(text: &str) -> Option<(u8, Vec<&str>)> {
    let bytes = text.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    let letter = bytes[0].to_ascii_uppercase();
    let tail = &text[2..];
    if !tail.is_empty() && !tail.starts_with('\\') && !tail.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = tail
        .split(['\\', '/'])
        .filter(|part| !part.is_empty())
        .collect();
    Some((letter, parts))
}

#[derive(Default)]
pub struct LocalIndex {
    mask: u32,
    drives: Vec<Drive>,
}

impl LocalIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn query(&mut self, query: &str) -> io::Result<Vec<PathBuf>> {
        if !valid_query(query) {
            return Err(invalid_request());
        }
        let current = fixed_drives();
        if current != self.mask || self.drives.is_empty() {
            self.mask = current;
            sync_drives(&mut self.drives, self.mask, false);
        }
        if self.drives.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "No accessible NTFS drives",
            ));
        }
        let mut paths = Vec::new();
        for drive in self.drives.iter_mut() {
            if refresh(drive).is_err() {
                continue;
            }
            let Some((catalog, index)) = drive.state.as_ref() else {
                continue;
            };
            let prefix = format!("{}\\", drive.name());
            append_local_paths(
                catalog,
                &index.ranked_ids(catalog, query, RESULT_LIMIT * 2),
                &prefix,
                &mut paths,
            );
        }
        if paths.is_empty() {
            for drive in self.drives.iter() {
                let Some((catalog, index)) = drive.state.as_ref() else {
                    continue;
                };
                let prefix = format!("{}\\", drive.name());
                append_local_paths(
                    catalog,
                    &index.fuzzy_ids(catalog, query, RESULT_LIMIT * 2),
                    &prefix,
                    &mut paths,
                );
            }
        }
        Ok(paths)
    }

    pub fn content_candidates(&mut self, extensions: &[String]) -> io::Result<Vec<PathBuf>> {
        let current = fixed_drives();
        if current != self.mask || self.drives.is_empty() {
            self.mask = current;
            sync_drives(&mut self.drives, self.mask, false);
        }
        if self.drives.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "No accessible NTFS drives",
            ));
        }
        let per_drive = (CONTENT_LIMIT / self.drives.len().max(1)).max(80);
        let mut paths = Vec::new();
        for drive in self.drives.iter_mut() {
            if refresh(drive).is_err() {
                continue;
            }
            let Some((catalog, _)) = drive.state.as_ref() else {
                continue;
            };
            let prefix = format!("{}\\", drive.name());
            let slots = catalog.content_slots(extensions, per_drive);
            append_local_paths_limit(catalog, &slots, &prefix, per_drive, &mut paths);
        }
        prioritize_content_paths(&mut paths);
        Ok(paths)
    }
}

fn append_local_paths(
    catalog: &Catalog,
    slots: &[crate::catalog::Slot],
    prefix: &str,
    out: &mut Vec<PathBuf>,
) {
    append_local_paths_limit(catalog, slots, prefix, RESULT_LIMIT, out);
}

fn append_local_paths_limit(
    catalog: &Catalog,
    slots: &[crate::catalog::Slot],
    prefix: &str,
    limit: usize,
    out: &mut Vec<PathBuf>,
) {
    let mut returned = 0;
    for &slot in slots {
        let Some(components) = catalog.path_components(slot) else {
            continue;
        };
        let mut path: Vec<u16> = prefix.encode_utf16().collect();
        for (position, component) in components.iter().enumerate() {
            if position > 0 {
                path.push(u16::from(b'\\'));
            }
            path.extend_from_slice(&component.name);
        }
        out.push(PathBuf::from(OsString::from_wide(&path)));
        returned += 1;
        if returned == limit {
            break;
        }
    }
}

fn decode_paths(response: &[u8]) -> io::Result<Vec<PathBuf>> {
    decode_paths_limit(response, RESULT_LIMIT * DRIVE_LIMIT)
}

fn decode_paths_limit(mut response: &[u8], max_paths: usize) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    while !response.is_empty() {
        let (header, rest) = response.split_at_checked(4).ok_or_else(invalid_request)?;
        let length = u32::from_le_bytes(header.try_into().unwrap()) as usize;
        if length == 0 || length > RESPONSE_LIMIT / 2 || paths.len() == max_paths {
            return Err(invalid_request());
        }
        let (raw, rest) = rest
            .split_at_checked(length * 2)
            .ok_or_else(invalid_request)?;
        let name = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&unit| u16::from_le_bytes(unit))
            .collect::<Vec<_>>();
        if name.contains(&0) {
            return Err(invalid_request());
        }
        paths.push(PathBuf::from(OsString::from_wide(&name)));
        response = rest;
    }
    Ok(paths)
}

fn valid_request(query: &str) -> bool {
    if query.len() > REQUEST_LIMIT {
        return false;
    }
    if let Some(rest) = query.strip_prefix(CLI_PREFIX) {
        return decode_cli_request(rest).is_some();
    }
    if let Some(rest) = query.strip_prefix(CONTENT_PREFIX) {
        return !rest.contains('\0');
    }
    valid_query(query)
}

fn valid_query(query: &str) -> bool {
    query.len() <= REQUEST_LIMIT && !query.contains('\0') && !query.trim().is_empty()
}

fn invalid_request() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Thông điệp tìm kiếm không hợp lệ",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_truncated_path_instead_of_returning_a_partial_response() {
        let mut reply = Vec::new();
        reply.extend_from_slice(&4u32.to_le_bytes());
        reply.extend_from_slice(&65u16.to_le_bytes());
        assert_eq!(
            decode_paths(&reply).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn decodes_empty_reply_as_no_visible_paths() {
        assert!(decode_paths(&[]).unwrap().is_empty());
    }

    #[test]
    fn encodes_and_decodes_cli_requests_with_scope_kind_and_limit() {
        let scope = PathBuf::from(r"D:\Projects\gonavo");
        let encoded = encode_cli_request(&CliQuery {
            query: "main.rs",
            limit: 500,
            kind: EntryKind::Files,
            scope: Some(&scope),
        })
        .unwrap();
        assert!(valid_request(&encoded));
        let rest = encoded.strip_prefix(CLI_PREFIX).unwrap();
        let decoded = decode_cli_request(rest).unwrap();
        assert_eq!(decoded.limit, 500);
        assert_eq!(decoded.kind, EntryKind::Files);
        assert_eq!(decoded.scope, Some((b'D', vec!["Projects", "gonavo"])));
        assert_eq!(decoded.query, "main.rs");

        let root_scope = PathBuf::from(r"c:\");
        let encoded_root = encode_cli_request(&CliQuery {
            query: "foo\tbar",
            limit: 5000,
            kind: EntryKind::Folders,
            scope: Some(&root_scope),
        })
        .unwrap();
        let decoded_root =
            decode_cli_request(encoded_root.strip_prefix(CLI_PREFIX).unwrap()).unwrap();
        assert_eq!(decoded_root.limit, CLI_MAX_LIMIT);
        assert_eq!(decoded_root.kind, EntryKind::Folders);
        assert_eq!(decoded_root.scope, Some((b'C', Vec::new())));
        assert_eq!(decoded_root.query, "foo\tbar");

        let encoded_all = encode_cli_request(&CliQuery {
            query: ".mp4",
            limit: 1000,
            kind: EntryKind::Any,
            scope: None,
        })
        .unwrap();
        let decoded_all =
            decode_cli_request(encoded_all.strip_prefix(CLI_PREFIX).unwrap()).unwrap();
        assert_eq!(decoded_all.scope, None);
        assert_eq!(decoded_all.query, ".mp4");
    }

    #[test]
    fn rejects_invalid_cli_requests_and_allows_more_than_520_decoded_paths() {
        assert!(!valid_request("\0query\t0\ta\t\tfoo"));
        assert!(!valid_request("\0query\t10\tx\t\tfoo"));
        assert!(!valid_request("\0query\t10\ta\trelative\\dir\tfoo"));
        assert!(!valid_request("\0query\t10\ta\t\t   "));
        assert!(!valid_request("\0query\t10\ta\t\tfoo\0bar"));

        let mut reply = Vec::new();
        for index in 0..700usize {
            let path: Vec<u16> = format!("D:\\v\\f{index:04}.mp4").encode_utf16().collect();
            reply.extend_from_slice(&(path.len() as u32).to_le_bytes());
            for unit in path {
                reply.extend_from_slice(&unit.to_le_bytes());
            }
        }
        let decoded = decode_paths_limit(&reply, CLI_MAX_LIMIT * DRIVE_LIMIT).unwrap();
        assert_eq!(decoded.len(), 700);
        assert_eq!(decoded[699], PathBuf::from(r"D:\v\f0699.mp4"));
    }

    #[test]
    fn cli_slots_applies_scope_kind_high_limit_and_fuzzy_fallback() {
        let mut catalog = Catalog::new(1, 0);
        let rec = |id, parent, directory, name: &str| crate::catalog::Record {
            id,
            parent,
            reason: 0,
            directory,
            name: name.encode_utf16().collect(),
        };
        catalog.insert(rec(20, 5, true, "Projects"));
        catalog.insert(rec(21, 20, true, "gonavo"));
        catalog.insert(rec(22, 21, true, "src"));
        catalog.insert(rec(23, 22, false, "launcher_window.rs"));
        catalog.insert(rec(24, 20, true, "other"));
        for i in 0..35u64 {
            catalog.insert(rec(100 + i, 24, false, &format!("clip_{i:02}.mp4")));
        }
        let index = catalog.search_index();

        let all_mp4 = decode_cli_request("100\tf\t\t.mp4").unwrap();
        assert_eq!(cli_slots(&index, &catalog, &all_mp4, false).len(), 35);

        let scoped_fuzzy = decode_cli_request("10\tf\tD:\\Projects\\gonavo\tlwin").unwrap();
        assert!(cli_slots(&index, &catalog, &scoped_fuzzy, false).is_empty());
        let fuzzy_paths: Vec<PathBuf> = cli_slots(&index, &catalog, &scoped_fuzzy, true)
            .into_iter()
            .filter_map(|slot| catalog.path("D:\\", slot))
            .collect();
        assert_eq!(
            fuzzy_paths,
            [PathBuf::from(r"D:\Projects\gonavo\src\launcher_window.rs")]
        );

        let missing_scope = decode_cli_request("10\ta\tD:\\Nope\tlwin").unwrap();
        assert!(cli_slots(&index, &catalog, &missing_scope, true).is_empty());
    }
}
