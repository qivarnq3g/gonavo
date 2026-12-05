use crate::catalog::{Catalog, SearchIndex};
use crate::ntfs::Volume;
use crate::pipe::{Endpoint, IO_TIMEOUT, REQUEST_LIMIT, RESPONSE_LIMIT, read_frame, write_frame};
use crate::visibility::Root;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Instant;

const RESULT_LIMIT: usize = 20;

pub fn serve(drive: &str) -> io::Result<()> {
    let endpoint = Endpoint::current(drive)?;
    let mut server = endpoint.listen()?;
    let volume = Volume::open(drive)?;
    let mut state = Some(build(&volume)?);
    let mut trace = std::env::var_os("GONAVO_BROKER_TIMING_FILE")
        .map(|path| OpenOptions::new().append(true).create(true).open(path))
        .transpose()?;
    let prefix = format!("{drive}\\");
    println!("Bộ lập chỉ mục cho ổ {drive} đã sẵn sàng.");
    loop {
        server.accept(|pipe| {
            let request = read_frame(pipe, REQUEST_LIMIT)?;
            let query = std::str::from_utf8(&request).map_err(io::Error::other)?;
            if !valid_query(query) {
                return Err(invalid_request());
            }
            drop(endpoint.impersonate(pipe)?);

            let start = Instant::now();
            let mut current = match state.take() {
                Some(previous) => previous,
                None => build(&volume)?,
            };
            let changes = volume.refresh(&mut current.0, volume.journal()?)?;
            let journal = start.elapsed();
            match changes {
                Some(true) => current.1.update(&mut current.0),
                Some(false) => {}
                None => current = build(&volume)?,
            }
            let refreshed = start.elapsed();
            let mut access_time = std::time::Duration::ZERO;
            let response = {
                let _identity = endpoint.impersonate(pipe)?;
                match Root::open(&volume.key) {
                    Ok(mut root) => visible_response(
                        &mut root,
                        &current.0,
                        &current.1,
                        &prefix,
                        query,
                        trace.is_some(),
                        &mut access_time,
                    ),
                    Err(_) => Vec::new(),
                }
            };
            let searched = start.elapsed();
            state = Some(current);
            write_frame(pipe, &response)?;
            read_frame(pipe, 0)?;
            if let Some(trace) = trace.as_mut() {
                let _ = writeln!(
                    trace,
                    "{},{},{},{}",
                    journal.as_micros(),
                    (refreshed - journal).as_micros(),
                    access_time.as_micros(),
                    (searched - refreshed)
                        .saturating_sub(access_time)
                        .as_micros()
                );
            }
            Ok(())
        })?;
    }
}

fn build(volume: &Volume) -> io::Result<(Catalog, SearchIndex)> {
    for _ in 0..3 {
        let mut catalog = volume.build(volume.journal()?)?;
        if volume.refresh(&mut catalog, volume.journal()?)?.is_some() {
            catalog.remove_unreachable();
            let index = catalog.search_index();
            return Ok((catalog, index));
        }
    }
    Err(io::Error::other(
        "Không dựng được chỉ mục do nhật ký NTFS thay đổi",
    ))
}

fn visible_response(
    root: &mut Root,
    catalog: &Catalog,
    index: &SearchIndex,
    prefix: &str,
    query: &str,
    measure_access: bool,
    access_time: &mut std::time::Duration,
) -> Vec<u8> {
    let mut response = Vec::new();
    let deadline = Instant::now() + IO_TIMEOUT / 2;
    let mut returned = 0;
    for slot in index.matching_ids(catalog, query) {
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
        if response.len() + 4 + path.len() * 2 > RESPONSE_LIMIT {
            break;
        }
        response.extend_from_slice(&(path.len() as u32).to_le_bytes());
        for unit in path {
            response.extend_from_slice(&unit.to_le_bytes());
        }
        returned += 1;
        if returned == RESULT_LIMIT {
            break;
        }
    }
    response
}

pub fn query(drive: &str, query: &str) -> io::Result<Vec<PathBuf>> {
    if !valid_query(query) {
        return Err(invalid_request());
    }
    let mut pipe = Endpoint::current(drive)?.connect()?;
    write_frame(&mut pipe, query.as_bytes())?;
    let response = read_frame(&mut pipe, RESPONSE_LIMIT)?;
    write_frame(&mut pipe, &[])?;
    decode_paths(&response)
}

fn decode_paths(mut response: &[u8]) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    while !response.is_empty() {
        let (header, rest) = response.split_at_checked(4).ok_or_else(invalid_request)?;
        let length = u32::from_le_bytes(header.try_into().unwrap()) as usize;
        if length == 0 || length > RESPONSE_LIMIT / 2 || paths.len() == RESULT_LIMIT {
            return Err(invalid_request());
        }
        let (raw, rest) = rest
            .split_at_checked(length * 2)
            .ok_or_else(invalid_request)?;
        let name = raw
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes(unit.try_into().unwrap()))
            .collect::<Vec<_>>();
        if name.contains(&0) {
            return Err(invalid_request());
        }
        paths.push(PathBuf::from(OsString::from_wide(&name)));
        response = rest;
    }
    Ok(paths)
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
}
