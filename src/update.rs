use crate::pipe::wide;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO: &str = "qivarnq3g/gonavo";
pub const RELEASES_URL: &str = "https://github.com/qivarnq3g/gonavo/releases/latest";
const LATEST_API_URL: &str = "https://api.github.com/repos/qivarnq3g/gonavo/releases/latest";
const MAX_API_BYTES: usize = 512 * 1024;
const MAX_ASSET_BYTES: usize = 32 * 1024 * 1024;
const MAX_SUMS_BYTES: usize = 64 * 1024;
const CHECK_INTERVAL: u64 = 24 * 60 * 60;
const FIRST_RETRY: u64 = 2 * 60;
const POLL_INTERVAL: u64 = 10 * 60;
const START_DELAY: Duration = Duration::from_secs(15);
const STATUS_FILE: &str = "update.ini";
const DOWNLOAD_PREFIX: &str = "gonavo-update-";
const MAX_NOTES_BYTES: usize = 64 * 1024;

static STATUS: Mutex<Option<Status>> = Mutex::new(None);
static INSTALLING: AtomicBool = AtomicBool::new(false);
static JUST_UPDATED: AtomicBool = AtomicBool::new(false);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: String,
    pub html_url: String,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
    pub checksums_url: Option<String>,
    pub notes: String,
}

pub fn release_page(version: &str) -> String {
    format!("https://github.com/{REPO}/releases/tag/v{version}")
}

fn cap_notes(text: &str) -> String {
    let text = text.trim();
    if text.len() <= MAX_NOTES_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_NOTES_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn escape_value(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push(' '),
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    out
}

fn unescape_value(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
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

    let mut length = 0u64;
    let mut length_size = std::mem::size_of::<u64>() as u32;
    let expected = (unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
            null(),
            (&mut length as *mut u64).cast(),
            &mut length_size,
            null_mut(),
        )
    } != 0)
        .then_some(length);
    if expected.is_some_and(|length| length > max_bytes as u64) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Response exceeds size limit",
        ));
    }

    let mut body = Vec::new();
    loop {
        let mut available = 0u32;
        if unsafe { WinHttpQueryDataAvailable(request.0, &mut available) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if available == 0 {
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
        {
            return Err(io::Error::last_os_error());
        }
        body.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }
    if expected.is_some_and(|length| length != body.len() as u64) {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Download ended early",
        ));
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub checked: Option<u64>,
    pub release: Option<Release>,
    pub notified: Option<String>,
    pub installed: Option<String>,
}

impl Status {
    pub fn parse(text: &str, current: &str) -> Self {
        let mut checked = None;
        let mut notified = None;
        let mut installed = None;
        let mut tag = None;
        let mut version = None;
        let mut html_url = None;
        let mut asset_url = None;
        let mut asset_name = None;
        let mut checksums_url = None;
        let mut notes = String::new();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            let trusted = || is_trusted_github_url(value).then(|| value.to_owned());
            match key.trim() {
                "checked" => checked = value.parse().ok(),
                "notified" => notified = Some(value.to_owned()),
                "installed" => installed = Some(value.to_owned()),
                "tag" => tag = Some(value.to_owned()),
                "version" => version = Some(value.to_owned()),
                "html_url" => html_url = trusted(),
                "asset_url" => asset_url = trusted(),
                "asset_name" => asset_name = Some(value.to_owned()),
                "checksums_url" => checksums_url = trusted(),
                "notes" => notes = cap_notes(&unescape_value(value)),
                _ => {}
            }
        }
        let release = match (tag, version, html_url) {
            (Some(tag), Some(version), Some(html_url)) if is_newer(current, &version) => {
                Some(Release {
                    tag,
                    version,
                    html_url,
                    asset_url,
                    asset_name,
                    checksums_url,
                    notes,
                })
            }
            _ => None,
        };
        Self {
            checked,
            release,
            notified,
            installed,
        }
    }

    pub fn render(&self) -> String {
        let mut fields: Vec<(&str, Option<String>)> =
            vec![("checked", self.checked.map(|checked| checked.to_string()))];
        if let Some(release) = &self.release {
            fields.extend([
                ("tag", Some(release.tag.clone())),
                ("version", Some(release.version.clone())),
                ("html_url", Some(release.html_url.clone())),
                ("asset_url", release.asset_url.clone()),
                ("asset_name", release.asset_name.clone()),
                ("checksums_url", release.checksums_url.clone()),
                ("notes", Some(escape_value(&release.notes))),
            ]);
        }
        fields.push(("notified", self.notified.clone()));
        fields.push(("installed", self.installed.clone()));
        fields
            .into_iter()
            .filter_map(|(key, value)| {
                value
                    .filter(|value| {
                        !value.trim().is_empty() && !value.chars().any(char::is_control)
                    })
                    .map(|value| format!("{key}={value}\n"))
            })
            .collect()
    }

    pub fn record(&mut self, outcome: &CheckOutcome, now: u64, seen: bool) {
        self.checked = Some(now);
        self.release = match outcome {
            CheckOutcome::Available(release) => Some(release.clone()),
            CheckOutcome::UpToDate { .. } => None,
        };
        if seen && let Some(release) = &self.release {
            self.notified = Some(release.version.clone());
        }
    }

    pub fn pending_notice(&self) -> Option<&Release> {
        self.release
            .as_ref()
            .filter(|release| self.notified.as_deref() != Some(release.version.as_str()))
    }

    pub fn launched(&mut self, current: &str) -> bool {
        let upgraded = match self.installed.as_deref() {
            Some(previous) => is_newer(previous, current),
            None => self.checked.is_some(),
        };
        self.installed = Some(current.to_owned());
        upgraded
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn status_path() -> Option<PathBuf> {
    crate::settings::data_dir().map(|dir| dir.join(STATUS_FILE))
}

fn load_status() -> Status {
    status_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|text| Status::parse(&text, CURRENT_VERSION))
        .unwrap_or_default()
}

fn save_status(status: &Status) -> io::Result<()> {
    let path = status_path()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Missing data folder"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let staging = path.with_extension("ini.tmp");
    fs::write(&staging, status.render())?;
    fs::rename(&staging, &path)
}

fn change_status(change: impl FnOnce(&mut Status)) -> Status {
    let mut guard = STATUS.lock().unwrap_or_else(PoisonError::into_inner);
    let status = guard.get_or_insert_with(load_status);
    change(status);
    let _ = save_status(status);
    status.clone()
}

pub fn status() -> Status {
    STATUS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(load_status)
        .clone()
}

pub fn record(outcome: &CheckOutcome, seen: bool) -> Status {
    let now = now();
    change_status(|status| status.record(outcome, now, seen))
}

pub fn mark_notified(version: &str) {
    change_status(|status| status.notified = Some(version.to_owned()));
}

pub fn record_launch() -> bool {
    let mut guard = STATUS.lock().unwrap_or_else(PoisonError::into_inner);
    let status = guard.get_or_insert_with(load_status);
    if status.installed.as_deref() == Some(CURRENT_VERSION) {
        return false;
    }
    let upgraded = status.launched(CURRENT_VERSION);
    let _ = save_status(status);
    JUST_UPDATED.store(upgraded, Ordering::Release);
    upgraded
}

pub fn just_updated() -> bool {
    JUST_UPDATED.load(Ordering::Acquire)
}

pub fn clear_just_updated() {
    JUST_UPDATED.store(false, Ordering::Release);
}

pub fn due(checked: Option<u64>, now: u64) -> bool {
    checked.is_none_or(|checked| checked > now || now - checked >= CHECK_INTERVAL)
}

fn retry_delay(failures: u32) -> u64 {
    FIRST_RETRY
        .saturating_mul(1 << failures.min(5))
        .min(POLL_INTERVAL * 6)
}

fn next_wait(now: u64, retry_at: u64) -> u64 {
    if retry_at > now {
        (retry_at - now).min(POLL_INTERVAL)
    } else {
        POLL_INTERVAL
    }
}

fn remove_stale_downloads(temp: &Path, own_suffix: &str) -> usize {
    let Ok(entries) = fs::read_dir(temp) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(DOWNLOAD_PREFIX) && !name.ends_with(own_suffix)
        })
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| fs::remove_dir_all(entry.path()).is_ok())
        .count()
}

pub fn watch(changed: impl Fn() -> bool) {
    thread::sleep(START_DELAY);
    remove_stale_downloads(&std::env::temp_dir(), &format!("-{}", std::process::id()));
    let mut failures = 0u32;
    let mut retry_at = 0u64;
    loop {
        let started = now();
        if started >= retry_at
            && crate::settings::Settings::load().update_check
            && due(status().checked, started)
        {
            match check() {
                Ok(outcome) => {
                    record(&outcome, false);
                    failures = 0;
                    if !changed() {
                        return;
                    }
                }
                Err(_) => {
                    retry_at = started + retry_delay(failures);
                    failures = failures.saturating_add(1);
                }
            }
        }
        thread::sleep(Duration::from_secs(next_wait(now(), retry_at)));
    }
}

pub fn installing() -> bool {
    INSTALLING.load(Ordering::Acquire)
}

pub fn install_release(release: &Release) -> io::Result<()> {
    if INSTALLING.swap(true, Ordering::AcqRel) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Update already in progress",
        ));
    }
    let result = install(release);
    INSTALLING.store(false, Ordering::Release);
    result
}

fn sha256_hex(bytes: &[u8]) -> io::Result<String> {
    let length = u32::try_from(bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Input too large to hash"))?;
    let mut digest = [0u8; 32];
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            bytes.as_ptr(),
            length,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!("SHA-256 failed: {status:#x}")));
    }
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn expected_hash(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        (parts.next().is_none()
            && file.eq_ignore_ascii_case(name)
            && hash.len() == 64
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
    })
}

fn verify(release: &Release, asset_url: &str, bytes: &[u8]) -> io::Result<()> {
    let Some(sums_url) = release.checksums_url.as_deref() else {
        return Ok(());
    };
    let name = release
        .asset_name
        .as_deref()
        .or_else(|| asset_url.rsplit('/').next())
        .unwrap_or_default();
    let sums = fetch_bytes(sums_url, MAX_SUMS_BYTES, None)?;
    let expected = expected_hash(&String::from_utf8_lossy(&sums), name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Release checksum not found"))?;
    if sha256_hex(bytes)? != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Release checksum mismatch",
        ));
    }
    Ok(())
}

fn install(release: &Release) -> io::Result<()> {
    let Some(asset_url) = release.asset_url.as_deref() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Release archive not found",
        ));
    };
    let bytes = fetch_bytes(asset_url, MAX_ASSET_BYTES, None)?;
    verify(release, asset_url, &bytes)?;
    let safe_ver: String = release
        .version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect();
    let root = std::env::temp_dir().join(format!(
        "{DOWNLOAD_PREFIX}{safe_ver}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root)?;
    let is_setup_exe = release
        .asset_name
        .as_deref()
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".exe"));
    if is_setup_exe {
        let setup = root.join("Gonavo-Setup.exe");
        fs::write(&setup, &bytes)?;
        let setup_args = "/VERYSILENT /NORESTART /CLOSEAPPLICATIONS";
        if crate::pipe::process_elevated().unwrap_or(false)
            && crate::shell::execute_unelevated(
                setup.as_os_str(),
                std::ffi::OsStr::new(setup_args),
                Some(root.as_os_str()),
                "open",
                SW_HIDE,
            )
        {
            return Ok(());
        }
        let verb = wide("open");
        let exe = wide(&setup.to_string_lossy());
        let args = wide(setup_args);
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
            return Err(io::Error::other("Failed to launch installer"));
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
    let notes = fields
        .iter()
        .find_map(|(k, v)| match (k.as_str(), v) {
            ("body", Value::String(s)) => Some(cap_notes(s)),
            _ => None,
        })
        .unwrap_or_default();
    let mut best_asset: Option<(u8, String, String)> = None;
    let mut checksums_url = None;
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
                if lower == "sha256sums.txt" {
                    checksums_url = Some(url);
                    continue;
                }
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
        checksums_url,
        notes,
    })
}

enum Value {
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
    Other,
}

struct Json<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Json<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            text: input,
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
                    let ch = self.text.get(start..)?.chars().next()?;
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
    fn removes_old_update_downloads_but_keeps_this_process_and_other_entries() {
        let temp = std::env::temp_dir().join(format!("gonavo-cleanup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(temp.join("gonavo-update-0.2.11-19268").join("extract")).unwrap();
        fs::write(
            temp.join("gonavo-update-0.2.11-19268").join("gonavo.zip"),
            b"zip",
        )
        .unwrap();
        fs::create_dir_all(temp.join("gonavo-update-0.2.14-1242")).unwrap();
        fs::create_dir_all(temp.join("gonavo-update-0.2.19-42")).unwrap();
        fs::create_dir_all(temp.join("other-app")).unwrap();
        fs::write(temp.join("gonavo-update-notes.txt"), b"file").unwrap();
        assert_eq!(remove_stale_downloads(&temp, "-42"), 2);
        assert!(!temp.join("gonavo-update-0.2.11-19268").exists());
        assert!(!temp.join("gonavo-update-0.2.14-1242").exists());
        assert!(temp.join("gonavo-update-0.2.19-42").is_dir());
        assert!(temp.join("other-app").is_dir());
        assert!(temp.join("gonavo-update-notes.txt").is_file());
        assert_eq!(remove_stale_downloads(&temp.join("missing"), "-42"), 0);
        fs::remove_dir_all(&temp).unwrap();
    }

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

    fn sample_release(version: &str) -> Release {
        Release {
            tag: format!("v{version}"),
            version: version.to_owned(),
            html_url: format!("https://github.com/qivarnq3g/gonavo/releases/tag/v{version}"),
            asset_url: Some(format!(
                "https://github.com/qivarnq3g/gonavo/releases/download/v{version}/Gonavo-Setup-v{version}-x64.exe"
            )),
            asset_name: Some(format!("Gonavo-Setup-v{version}-x64.exe")),
            checksums_url: Some(format!(
                "https://github.com/qivarnq3g/gonavo/releases/download/v{version}/SHA256SUMS.txt"
            )),
            notes: String::new(),
        }
    }

    #[test]
    fn reads_the_release_body_as_notes() {
        let sample = r####"{
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/qivarnq3g/gonavo/releases/tag/v0.3.0",
            "body": "### Ti\u1ebfng Vi\u1ec7t\r\n\r\nT\u00f3m t\u1eaft \"m\u1edbi\".\r\n\r\n- \u0110\u1ea7u ti\u00ean \ud83d\ude80\n\n### English\n\nSummary.\n\n- First",
            "assets": []
        }"####;
        let release = parse_release_for(sample, false).unwrap();
        assert!(release.notes.starts_with("### Tiếng Việt\r\n"));
        assert!(release.notes.contains("Đầu tiên 🚀"));
        let notes = crate::notes::for_language(&release.notes, crate::i18n::Language::Vi);
        assert_eq!(notes.summary, "Tóm tắt \"mới\".");
        assert_eq!(notes.details, vec!["Đầu tiên 🚀".to_owned()]);
        let without_body = r#"{"tag_name": "v0.3.0", "body": null, "assets": []}"#;
        assert_eq!(parse_release_for(without_body, false).unwrap().notes, "");
        let long = format!(
            r#"{{"tag_name": "v0.3.0", "body": "{}", "assets": []}}"#,
            "ệ".repeat(MAX_NOTES_BYTES)
        );
        let capped = parse_release_for(&long, false).unwrap().notes;
        assert!(capped.len() <= MAX_NOTES_BYTES && capped.len() > MAX_NOTES_BYTES - 4);
    }

    #[test]
    fn status_round_trips_release_notes_and_the_installed_version() {
        let mut release = sample_release("0.3.0");
        release.notes =
            "### Tiếng Việt\n\nTóm tắt.\n\n- Đường dẫn C:\\new\\n\t- Mục \\\\ hai\r\n".to_owned();
        let status = Status {
            checked: Some(7),
            release: Some(release),
            notified: None,
            installed: Some("0.2.21".to_owned()),
        };
        let rendered = status.render();
        assert_eq!(rendered.lines().count(), 9);
        let parsed = Status::parse(&rendered, "0.2.21");
        assert_eq!(parsed.installed.as_deref(), Some("0.2.21"));
        assert_eq!(
            parsed.release.unwrap().notes,
            "### Tiếng Việt\n\nTóm tắt.\n\n- Đường dẫn C:\\new\\n - Mục \\\\ hai"
        );
        assert_eq!(unescape_value("a\\qb\\"), "a\\qb\\");
    }

    #[test]
    fn keeps_every_language_of_the_current_changelog_section() {
        let section =
            crate::notes::version_section(crate::notes::CHANGELOG, CURRENT_VERSION).unwrap();
        assert!(section.trim().len() <= MAX_NOTES_BYTES);
        assert_eq!(cap_notes(section), section.trim());
    }

    #[test]
    fn detects_the_first_launch_after_an_upgrade() {
        let mut fresh = Status::default();
        assert!(!fresh.launched("0.2.21"));
        assert_eq!(fresh.installed.as_deref(), Some("0.2.21"));
        assert!(!fresh.launched("0.2.21"));
        let mut legacy = Status {
            checked: Some(1),
            ..Status::default()
        };
        assert!(legacy.launched("0.2.21"));
        let mut upgraded = Status {
            installed: Some("0.2.21".to_owned()),
            ..Status::default()
        };
        assert!(upgraded.launched("0.2.22"));
        let mut downgraded = Status {
            installed: Some("0.2.22".to_owned()),
            ..Status::default()
        };
        assert!(!downgraded.launched("0.2.21"));
        assert_eq!(
            release_page("0.2.21"),
            "https://github.com/qivarnq3g/gonavo/releases/tag/v0.2.21"
        );
    }

    #[test]
    fn parse_release_keeps_the_checksum_file_out_of_asset_choice() {
        let sample = r#"{
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/qivarnq3g/gonavo/releases/tag/v0.3.0",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/qivarnq3g/gonavo/releases/download/v0.3.0/SHA256SUMS.txt"
                },
                {
                    "name": "Gonavo-Setup-v0.3.0-x64.exe",
                    "browser_download_url": "https://github.com/qivarnq3g/gonavo/releases/download/v0.3.0/Gonavo-Setup-v0.3.0-x64.exe"
                }
            ]
        }"#;
        let release = parse_release_for(sample, false).unwrap();
        assert_eq!(release, sample_release("0.3.0"));
        let without_sums = r#"{"tag_name": "v0.3.0", "assets": []}"#;
        assert!(
            parse_release_for(without_sums, false)
                .unwrap()
                .checksums_url
                .is_none()
        );
    }

    #[test]
    fn status_round_trips_a_newer_release() {
        let status = Status {
            checked: Some(1_765_000_000),
            release: Some(sample_release("0.3.0")),
            notified: Some("0.3.0".to_owned()),
            installed: None,
        };
        assert_eq!(Status::parse(&status.render(), "0.2.18"), status);
        let empty = Status::default();
        assert_eq!(empty.render(), "");
        assert_eq!(Status::parse("", "0.2.18"), empty);
    }

    #[test]
    fn status_drops_a_release_that_is_not_newer_than_the_running_build() {
        let status = Status {
            checked: Some(42),
            release: Some(sample_release("0.3.0")),
            notified: None,
            installed: None,
        };
        let text = status.render();
        assert_eq!(Status::parse(&text, "0.3.0").release, None);
        assert_eq!(Status::parse(&text, "0.4.0").release, None);
        assert_eq!(Status::parse(&text, "0.3.0").checked, Some(42));
    }

    #[test]
    fn status_rejects_untrusted_links_and_broken_lines() {
        let text = "checked=abc\ntag=v0.3.0\nversion=0.3.0\nhtml_url=https://evil.example/r\nasset_url=file:///C:/x.exe\n";
        let status = Status::parse(text, "0.2.18");
        assert_eq!(status.checked, None);
        assert_eq!(status.release, None);
        let text = "tag=v0.3.0\nversion=0.3.0\nhtml_url=https://github.com/qivarnq3g/gonavo/releases/tag/v0.3.0\nasset_url=https://evil.example/x.exe\n";
        let release = Status::parse(text, "0.2.18").release.unwrap();
        assert_eq!(release.asset_url, None);
        let mut broken = sample_release("0.3.0");
        broken.asset_name = Some("a\nchecked=1".to_owned());
        let rendered = Status {
            checked: None,
            release: Some(broken),
            notified: None,
            installed: None,
        }
        .render();
        assert!(!rendered.contains("checked="));
    }

    #[test]
    fn records_outcomes_and_announces_each_version_once() {
        let mut status = Status::default();
        status.record(
            &CheckOutcome::Available(sample_release("0.3.0")),
            100,
            false,
        );
        assert_eq!(status.checked, Some(100));
        assert_eq!(
            status
                .pending_notice()
                .map(|release| release.version.as_str()),
            Some("0.3.0")
        );
        status.notified = Some("0.3.0".to_owned());
        assert!(status.pending_notice().is_none());
        status.record(
            &CheckOutcome::Available(sample_release("0.3.1")),
            200,
            false,
        );
        assert!(status.pending_notice().is_some());
        status.record(&CheckOutcome::Available(sample_release("0.3.1")), 300, true);
        assert!(status.pending_notice().is_none());
        status.record(
            &CheckOutcome::UpToDate {
                latest: "0.3.1".to_owned(),
            },
            400,
            false,
        );
        assert_eq!(status.release, None);
        assert_eq!(status.checked, Some(400));
    }

    #[test]
    fn checks_once_a_day_and_after_the_clock_moves_back() {
        assert!(due(None, 1_000));
        assert!(!due(Some(1_000), 1_000 + CHECK_INTERVAL - 1));
        assert!(due(Some(1_000), 1_000 + CHECK_INTERVAL));
        assert!(due(Some(5_000), 1_000));
    }

    #[test]
    fn backs_off_after_failures_without_busy_waiting() {
        assert_eq!(retry_delay(0), FIRST_RETRY);
        assert_eq!(retry_delay(1), FIRST_RETRY * 2);
        assert_eq!(retry_delay(30), 60 * 60);
        assert_eq!(next_wait(1_000, 0), POLL_INTERVAL);
        assert_eq!(next_wait(1_000, 1_000), POLL_INTERVAL);
        assert_eq!(next_wait(1_000, 1_120), 120);
        assert_eq!(next_wait(1_000, 1_000 + 2 * POLL_INTERVAL), POLL_INTERVAL);
    }

    #[test]
    fn hashes_with_sha256_and_reads_checksum_lists() {
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!(
            "{}  Gonavo-Setup-v0.3.0-x64.exe\r\n{hash}  Gonavo-Portable-v0.3.0-x64.zip\r\n",
            hash.to_ascii_uppercase()
        );
        assert_eq!(
            expected_hash(&sums, "Gonavo-Setup-v0.3.0-x64.exe").as_deref(),
            Some(hash)
        );
        assert_eq!(
            expected_hash(&format!("{hash} *Gonavo.zip"), "gonavo.zip").as_deref(),
            Some(hash)
        );
        assert_eq!(expected_hash(&sums, "missing.exe"), None);
        assert_eq!(expected_hash("abc  Gonavo.zip", "Gonavo.zip"), None);
    }
}
