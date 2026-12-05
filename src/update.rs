use crate::pipe::wide;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO: &str = "qivarnq3g/gonavo";
pub const RELEASES_URL: &str = "https://github.com/qivarnq3g/gonavo/releases/latest";
const LATEST_API_URL: &str = "https://api.github.com/repos/qivarnq3g/gonavo/releases/latest";
const MAX_API_BYTES: usize = 512 * 1024;
const MAX_ASSET_BYTES: usize = 32 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: String,
    pub html_url: String,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate { latest: String },
    Available(Release),
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Option<Self> {
        (!raw.is_null()).then_some(Self(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw
        .trim()
        .strip_prefix('v')
        .or_else(|| raw.trim().strip_prefix('V'))
        .unwrap_or(raw.trim());
    let (core, pre) = match trimmed.split_once('-') {
        Some((core, _)) => (core, true),
        None => (trimmed.split('+').next().unwrap_or(trimmed), false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, pre))
}

pub fn is_newer(current: &str, latest: &str) -> bool {
    let (Some(cur), Some(lat)) = (parse_semver(current), parse_semver(latest)) else {
        return false;
    };
    let cur_key = (cur.0, cur.1, cur.2, !cur.3);
    let lat_key = (lat.0, lat.1, lat.2, !lat.3);
    lat_key > cur_key
}

fn is_trusted_github_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
    host == "github.com"
        || host == "api.github.com"
        || host == "objects.githubusercontent.com"
        || host == "release-assets.githubusercontent.com"
        || host.ends_with(".githubusercontent.com")
}

fn split_https_url(url: &str) -> io::Result<(&str, &str)> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Expected HTTPS URL"))?;
    let (host, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if host.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Missing host"));
    }
    Ok((host, path))
}

fn fetch_bytes(url: &str, max_bytes: usize, accept: Option<&str>) -> io::Result<Vec<u8>> {
    if !is_trusted_github_url(url) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Untrusted download URL",
        ));
    }
    let (host_str, path_str) = split_https_url(url)?;
    let agent = wide(&format!("Gonavo/{CURRENT_VERSION}"));
    let session = Handle::new(unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })
    .ok_or_else(io::Error::last_os_error)?;
    unsafe { WinHttpSetTimeouts(session.0, 5000, 8000, 10000, 30000) };

    let host = wide(host_str);
    let connection = Handle::new(unsafe {
        WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0)
    })
    .ok_or_else(io::Error::last_os_error)?;

    let verb = wide("GET");
    let path = wide(path_str);
    let request = Handle::new(unsafe {
        WinHttpOpenRequest(
            connection.0,
            verb.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        )
    })
    .ok_or_else(io::Error::last_os_error)?;

    if let Some(accept) = accept {
        let header = wide(&format!("Accept: {accept}\r\n"));
        unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                header.as_ptr(),
                u32::MAX,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            );
        }
    }

    if unsafe { WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { WinHttpReceiveResponse(request.0, null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }

    let mut status = 0u32;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut status_len,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if status != 200 {
        return Err(io::Error::other(format!("HTTP {status}")));
    }

    let mut body = Vec::new();
    loop {
        let mut available = 0u32;
        if unsafe { WinHttpQueryDataAvailable(request.0, &mut available) } == 0 || available == 0 {
            break;
        }
        let remaining = max_bytes.saturating_sub(body.len());
        if remaining == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Response exceeds size limit",
            ));
        }
        let chunk = (available as usize).min(remaining);
        let start = body.len();
        body.resize(start + chunk, 0);
        let mut read = 0u32;
        if unsafe {
            WinHttpReadData(
                request.0,
                body[start..].as_mut_ptr().cast(),
                chunk as u32,
                &mut read,
            )
        } == 0
            || read == 0
        {
            body.truncate(start);
            break;
        }
        body.truncate(start + read as usize);
    }

    Ok(body)
}

pub fn check() -> io::Result<CheckOutcome> {
    let raw = fetch_bytes(
        LATEST_API_URL,
        MAX_API_BYTES,
        Some("application/vnd.github+json"),
    )?;
    let text = String::from_utf8(raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid UTF-8 response"))?;
    let release = parse_release(&text)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid release metadata"))?;
    if is_newer(CURRENT_VERSION, &release.version) {
        Ok(CheckOutcome::Available(release))
    } else {
        Ok(CheckOutcome::UpToDate {
            latest: release.version,
        })
    }
}

pub fn install_release(release: &Release) -> io::Result<()> {
    let Some(asset_url) = release.asset_url.as_deref() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Release archive not found",
        ));
    };
    let bytes = fetch_bytes(asset_url, MAX_ASSET_BYTES, None)?;
    let safe_ver: String = release
        .version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect();
    let root =
        std::env::temp_dir().join(format!("gonavo-update-{}-{}", safe_ver, std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root)?;
    let is_setup_exe = release
        .asset_name
        .as_deref()
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".exe"));
    if is_setup_exe {
        let setup = root.join("Gonavo-Setup.exe");
        fs::write(&setup, &bytes)?;
        let verb = wide("runas");
        let exe = wide(&setup.to_string_lossy());
        let args = wide("/VERYSILENT /NORESTART /CLOSEAPPLICATIONS");
        let dir = wide(&root.to_string_lossy());
        let launched = unsafe {
            ShellExecuteW(
                null_mut(),
                verb.as_ptr(),
                exe.as_ptr(),
                args.as_ptr(),
                dir.as_ptr(),
                SW_HIDE,
            ) as isize
        };
        if launched <= 32 {
            return Err(io::Error::other("Failed to launch installer with UAC"));
        }
        return Ok(());
    }
    let extract = root.join("extract");
    fs::create_dir_all(&extract)?;
    let archive = root.join("gonavo.zip");
    fs::write(&archive, &bytes)?;
    extract_zip(&archive, &extract)?;
    if crate::settings::is_portable() {
        let candidate = [
            extract.join("Gonavo.exe"),
            extract.join("gonavo-launcher.exe"),
        ]
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Archive is missing Gonavo executable",
            )
        })?;
        let current = std::env::current_exe()?;
        let backup = current.with_extension("exe.old");
        let _ = fs::remove_file(&backup);
        fs::rename(&current, &backup)?;
        if let Err(error) = fs::copy(&candidate, &current) {
            let _ = fs::rename(&backup, &current);
            return Err(error);
        }
        Command::new(&current)
            .args(["--wait-pid", &std::process::id().to_string()])
            .spawn()?;
        std::process::exit(0);
    }
    let cli = extract.join("gonavo.exe");
    let launcher = extract.join("gonavo-launcher.exe");
    if !cli.is_file() || !launcher.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Archive is missing Gonavo executables",
        ));
    }
    let verb = wide("runas");
    let exe = wide(&cli.to_string_lossy());
    let args = wide("install");
    let dir = wide(&extract.to_string_lossy());
    let launched = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            exe.as_ptr(),
            args.as_ptr(),
            dir.as_ptr(),
            SW_HIDE,
        ) as isize
    };
    if launched <= 32 {
        return Err(io::Error::other("Failed to launch installer with UAC"));
    }
    Ok(())
}

fn extract_zip(archive: &Path, destination: &Path) -> io::Result<()> {
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let tar = PathBuf::from(&system_root).join("System32").join("tar.exe");
    if tar.is_file() {
        let status = Command::new(&tar)
            .args(["-xf"])
            .arg(archive)
            .arg("-C")
            .arg(destination)
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;
        if status.success() {
            return Ok(());
        }
    }
    let script = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        archive.to_string_lossy().replace('\'', "''"),
        destination.to_string_lossy().replace('\'', "''")
    );
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("Failed to extract update archive"))
    }
}

pub fn parse_release(body: &str) -> Option<Release> {
    parse_release_for(body, crate::settings::is_portable())
}

pub fn parse_release_for(body: &str, portable: bool) -> Option<Release> {
    let mut parser = Json::new(body);
    let root = parser.value()?;
    let Value::Object(fields) = root else {
        return None;
    };
    let tag = fields.iter().find_map(|(k, v)| match (k.as_str(), v) {
        ("tag_name", Value::String(s)) => Some(s.clone()),
        _ => None,
    })?;
    let version = tag
        .strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(&tag)
        .to_owned();
    let html_url = fields
        .iter()
        .find_map(|(k, v)| match (k.as_str(), v) {
            ("html_url", Value::String(s)) if is_trusted_github_url(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| RELEASES_URL.to_owned());
    let mut best_asset: Option<(u8, String, String)> = None;
    if let Some(Value::Array(assets)) = fields
        .iter()
        .find_map(|(k, v)| (k == "assets").then_some(v))
    {
        for asset in assets {
            let Value::Object(entries) = asset else {
                continue;
            };
            let name = entries.iter().find_map(|(k, v)| match (k.as_str(), v) {
                ("name", Value::String(s)) => Some(s.clone()),
                _ => None,
            });
            let url = entries.iter().find_map(|(k, v)| match (k.as_str(), v) {
                ("browser_download_url", Value::String(s)) if is_trusted_github_url(s) => {
                    Some(s.clone())
                }
                _ => None,
            });
            if let (Some(name), Some(url)) = (name, url) {
                let lower = name.to_ascii_lowercase();
                let rank = if portable {
                    if lower.ends_with(".zip") && lower.contains("portable") {
                        Some(0)
                    } else if lower.ends_with(".zip") && lower.contains("windows") {
                        Some(1)
                    } else {
                        None
                    }
                } else if lower.ends_with(".exe") && lower.contains("setup") {
                    Some(0)
                } else if lower.ends_with(".zip")
                    && !lower.contains("portable")
                    && lower.contains("x86_64")
                    && lower.contains("windows")
                {
                    Some(1)
                } else if lower.ends_with(".zip") && !lower.contains("portable") {
                    Some(2)
                } else {
                    None
                };
                if let Some(rank) = rank
                    && best_asset.as_ref().is_none_or(|(best, _, _)| rank < *best)
                {
                    best_asset = Some((rank, name, url));
                }
            }
        }
    }
    let (asset_name, asset_url) = match best_asset {
        Some((_, name, url)) => (Some(name), Some(url)),
        None => (None, None),
    };
    Some(Release {
        tag,
        version,
        html_url,
        asset_url,
        asset_name,
    })
}

enum Value {
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
    Other,
}

struct Json<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Json<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn take(&mut self, byte: u8) -> bool {
        if self.bytes.get(self.pos) == Some(&byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<Value> {
        self.skip_ws();
        match *self.bytes.get(self.pos)? {
            b'"' => self.string().map(Value::String),
            b'{' => self.object(),
            b'[' => self.array(),
            _ => {
                self.primitive()?;
                Some(Value::Other)
            }
        }
    }

    fn object(&mut self) -> Option<Value> {
        if !self.take(b'{') {
            return None;
        }
        let mut out = Vec::new();
        self.skip_ws();
        if self.take(b'}') {
            return Some(Value::Object(out));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            if !self.take(b':') {
                return None;
            }
            let val = self.value()?;
            out.push((key, val));
            self.skip_ws();
            if self.take(b',') {
                continue;
            }
            if self.take(b'}') {
                return Some(Value::Object(out));
            }
            return None;
        }
    }

    fn array(&mut self) -> Option<Value> {
        if !self.take(b'[') {
            return None;
        }
        let mut out = Vec::new();
        self.skip_ws();
        if self.take(b']') {
            return Some(Value::Array(out));
        }
        loop {
            out.push(self.value()?);
            self.skip_ws();
            if self.take(b',') {
                continue;
            }
            if self.take(b']') {
                return Some(Value::Array(out));
            }
            return None;
        }
    }

    fn string(&mut self) -> Option<String> {
        if !self.take(b'"') {
            return None;
        }
        let mut out = String::new();
        while let Some(&byte) = self.bytes.get(self.pos) {
            self.pos += 1;
            match byte {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            if (0xD800..=0xDBFF).contains(&code)
                                && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                            {
                                self.pos += 2;
                                let low = self.hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + ((u32::from(code) - 0xD800) << 10)
                                        + (u32::from(low) - 0xDC00);
                                    if let Some(ch) = char::from_u32(combined) {
                                        out.push(ch);
                                    }
                                    continue;
                                }
                            }
                            if let Some(ch) = char::from_u32(u32::from(code)) {
                                out.push(ch);
                            }
                        }
                        _ => return None,
                    }
                }
                _ => {
                    let start = self.pos - 1;
                    let ch = std::str::from_utf8(&self.bytes[start..])
                        .ok()?
                        .chars()
                        .next()?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        None
    }

    fn hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let text = std::str::from_utf8(slice).ok()?;
        let value = u16::from_str_radix(text, 16).ok()?;
        self.pos += 4;
        Some(value)
    }

    fn primitive(&mut self) -> Option<()> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                break;
            }
            self.pos += 1;
        }
        (self.pos > start).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semantic_versions_correctly() {
        assert!(is_newer("0.1.0", "0.2.0"));
        assert!(is_newer("0.1.0", "v0.1.1"));
        assert!(is_newer("0.2.0-rc1", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.1.9"));
        assert!(!is_newer("0.2.0", "0.2.0-rc1"));
        assert!(!is_newer("0.1.0", "invalid"));
    }

    #[test]
    fn parses_github_release_json_and_picks_windows_zip_asset() {
        let sample = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/qivarnq3g/gonavo/releases/tag/v0.2.0",
            "draft": false,
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/qivarnq3g/gonavo/releases/download/v0.2.0/SHA256SUMS.txt"
                },
                {
                    "name": "gonavo-v0.2.0-x86_64-pc-windows-msvc.zip",
                    "browser_download_url": "https://github.com/qivarnq3g/gonavo/releases/download/v0.2.0/gonavo-v0.2.0-x86_64-pc-windows-msvc.zip"
                }
            ]
        }"#;
        let release = parse_release(sample).unwrap();
        assert_eq!(release.tag, "v0.2.0");
        assert_eq!(release.version, "0.2.0");
        assert_eq!(
            release.asset_name.as_deref(),
            Some("gonavo-v0.2.0-x86_64-pc-windows-msvc.zip")
        );
        assert!(
            release
                .asset_url
                .as_deref()
                .unwrap()
                .ends_with("gonavo-v0.2.0-x86_64-pc-windows-msvc.zip")
        );
    }

    #[test]
    fn picks_setup_exe_for_installed_and_portable_zip_for_portable() {
        let sample = r#"{
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/qivarnq3g/gonavo/releases/tag/v0.3.0",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/qivarnq3g/gonavo/releases/download/v0.3.0/SHA256SUMS.txt"
                },
                {
                    "name": "Gonavo-Portable-v0.3.0-x64.zip",
                    "browser_download_url": "https://github.com/qivarnq3g/gonavo/releases/download/v0.3.0/Gonavo-Portable-v0.3.0-x64.zip"
                },
                {
                    "name": "Gonavo-Setup-v0.3.0-x64.exe",
                    "browser_download_url": "https://github.com/qivarnq3g/gonavo/releases/download/v0.3.0/Gonavo-Setup-v0.3.0-x64.exe"
                }
            ]
        }"#;
        let installed = parse_release_for(sample, false).unwrap();
        assert_eq!(
            installed.asset_name.as_deref(),
            Some("Gonavo-Setup-v0.3.0-x64.exe")
        );
        let portable = parse_release_for(sample, true).unwrap();
        assert_eq!(
            portable.asset_name.as_deref(),
            Some("Gonavo-Portable-v0.3.0-x64.zip")
        );
    }

    #[test]
    fn rejects_untrusted_asset_hosts() {
        let sample = r#"{
            "tag_name": "v9.9.9",
            "html_url": "https://evil.example/release",
            "assets": [
                {
                    "name": "gonavo-v9.9.9-x86_64-pc-windows-msvc.zip",
                    "browser_download_url": "https://evil.example/payload.zip"
                }
            ]
        }"#;
        let release = parse_release(sample).unwrap();
        assert_eq!(release.html_url, RELEASES_URL);
        assert!(release.asset_url.is_none());
    }
}
