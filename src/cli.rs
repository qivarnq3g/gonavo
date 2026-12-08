use crate::i18n::Language;
use crate::launcher::{self, Kind};
use crate::settings::Settings;
use crate::{broker, content};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_LIMIT: usize = 20;
const QUERY_LIMIT: usize = 4096;
const NOTHING_FOUND: u8 = 1;
const FAILED: u8 = 2;

const HELP_EN: &str = "Finds apps, files and folders from the keyboard.

Search (no administrator needed):
  gonavo query <words>...   Find files and folders by name. Short form: gonavo q
    .pdf .docx              Keep only files with these extensions
    in: <text> [.docx]      Look inside documents (Office, text, code). Best effort: scans a
                            limited set, Desktop, Documents and Downloads first
    -n, --limit <N>         Print at most N results (default 20)
    --files, --folders      Print only files, or only folders
    --json                  Print a JSON array of path, name, type, size, modified
                            (plus snippet for in:), with non-ASCII written as \\uXXXX
    --                      Treat everything after it as search words

  Results come from the running Gonavo service, best match first, at most 20 per drive,
  and only include items the calling account can open. Drives excluded in Gonavo settings
  are skipped. Exit status: 0 found, 1 nothing found, 2 error.

Examples:
  gonavo q report .pdf
  gonavo q -n 1 settings.json
  gonavo q in: invoice 2026 .docx --json

Other commands:
  gonavo launch [Alt+Space]       Open the search window, optionally with a shortcut for this run
  gonavo update                   Install a newer version from GitHub Releases
  gonavo enable <feature>...      Turn on web-suggestions or update-check for this account
  gonavo disable <feature>...     Turn them off
  gonavo install                  Install the service and the search window (administrator)
  gonavo uninstall                Remove the service and the search window (administrator)
  gonavo --version                Print the version

Diagnostics (administrator):
  gonavo index D:                 Build or refresh the index of one drive
  gonavo search D: <name>         Search one drive directly and print up to 20 paths
  gonavo measure D:               Print READY, then time each query read from standard input
  gonavo broker                   Run the indexer in this window";

const HELP_VI: &str = "Tìm và mở ứng dụng, tệp và thư mục bằng bàn phím.

Tìm kiếm (không cần quyền quản trị):
  gonavo query <từ khóa>...   Tìm tệp và thư mục theo tên. Gõ tắt: gonavo q
    .pdf .docx                Chỉ giữ tệp có các phần mở rộng này
    in: <nội dung> [.docx]    Tìm chữ bên trong tài liệu (Office, văn bản, mã nguồn). Chỉ quét
                              một phần, ưu tiên Desktop, Documents và Downloads
    -n, --limit <N>           In tối đa N kết quả (mặc định 20)
    --files, --folders        Chỉ in tệp, hoặc chỉ in thư mục
    --json                    In mảng JSON gồm path, name, type, size, modified
                              (thêm snippet khi dùng in:), ký tự ngoài ASCII viết dạng \\uXXXX
    --                        Coi mọi thứ phía sau là từ khóa

  Kết quả lấy từ dịch vụ Gonavo đang chạy, khớp nhất đứng trước, tối đa 20 mục mỗi ổ,
  và chỉ gồm mục mà tài khoản chạy lệnh mở được. Các ổ đã loại trừ trong cài đặt Gonavo
  được bỏ qua. Mã thoát: 0 có kết quả, 1 không có kết quả, 2 lỗi.

Ví dụ:
  gonavo q báo cáo .pdf
  gonavo q -n 1 settings.json
  gonavo q in: hóa đơn 2026 .docx --json

Lệnh khác:
  gonavo launch [Alt+Space]       Mở cửa sổ tìm, có thể kèm phím tắt cho lượt chạy đó
  gonavo update                   Cài bản mới hơn từ GitHub Releases
  gonavo enable <tính năng>...    Bật web-suggestions hoặc update-check cho tài khoản này
  gonavo disable <tính năng>...   Tắt các tính năng đó
  gonavo install                  Cài dịch vụ và cửa sổ tìm (cần quyền quản trị)
  gonavo uninstall                Gỡ dịch vụ và cửa sổ tìm (cần quyền quản trị)
  gonavo --version                In phiên bản

Chẩn đoán (cần quyền quản trị):
  gonavo index D:                 Tạo hoặc cập nhật chỉ mục một ổ
  gonavo search D: <tên>          Tìm trực tiếp trên một ổ và in tối đa 20 đường dẫn
  gonavo measure D:               In READY, rồi đo thời gian từng truy vấn đọc từ đầu vào chuẩn
  gonavo broker                   Chạy bộ lập chỉ mục trong cửa sổ này";

pub fn vietnamese() -> bool {
    static VIETNAMESE: OnceLock<bool> = OnceLock::new();
    *VIETNAMESE.get_or_init(|| Settings::load().resolved_language() == Language::Vi)
}

pub fn say<'a>(vi: &'a str, en: &'a str) -> &'a str {
    if vietnamese() { vi } else { en }
}

pub fn help() -> String {
    format!(
        "Gonavo {}\n{}",
        env!("CARGO_PKG_VERSION"),
        say(HELP_VI, HELP_EN)
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Only {
    Files,
    Folders,
}

#[derive(PartialEq, Eq, Debug)]
pub struct Search {
    pub query: String,
    pub limit: usize,
    pub only: Option<Only>,
    pub json: bool,
}

#[derive(PartialEq, Eq, Debug)]
pub enum Request {
    Search(Search),
    Help,
}

#[derive(PartialEq, Eq, Debug)]
pub enum ArgError {
    Empty,
    MissingLimit,
    BadLimit(String),
    Unknown(String),
    Conflict,
    NotUnicode,
}

impl ArgError {
    fn message(&self) -> String {
        match self {
            Self::Empty => say(
                "Nhập tên tệp hoặc thư mục cần tìm, ví dụ: gonavo q báo cáo .pdf",
                "Type a file or folder name to find, for example: gonavo q report .pdf",
            )
            .to_owned(),
            Self::MissingLimit => say(
                "Sau -n hoặc --limit cần một số nguyên dương.",
                "-n and --limit need a positive whole number.",
            )
            .to_owned(),
            Self::BadLimit(value) => format!(
                "{} {value}",
                say(
                    "Số kết quả phải là số nguyên dương, không phải",
                    "The result limit must be a positive whole number, not"
                )
            ),
            Self::Unknown(option) => format!(
                "{} {option}. {}",
                say("Không có tùy chọn", "Unknown option"),
                say(
                    "Đặt -- trước từ khóa bắt đầu bằng dấu gạch ngang. Xem gonavo --help.",
                    "Put -- before search words that start with a dash. See gonavo --help."
                )
            ),
            Self::Conflict => say(
                "Chỉ chọn một trong --files hoặc --folders.",
                "Choose either --files or --folders, not both.",
            )
            .to_owned(),
            Self::NotUnicode => say(
                "Đối số chứa ký tự không hợp lệ.",
                "An argument is not valid Unicode text.",
            )
            .to_owned(),
        }
    }
}

pub fn parse(args: &[OsString]) -> Result<Request, ArgError> {
    let mut words = Vec::new();
    let mut limit = DEFAULT_LIMIT;
    let mut only = None;
    let mut json = false;
    let mut literal = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let arg = arg.to_str().ok_or(ArgError::NotUnicode)?;
        if literal || arg == "-" || !arg.starts_with('-') {
            words.push(arg);
            continue;
        }
        match arg {
            "--" => literal = true,
            "-h" | "--help" => return Ok(Request::Help),
            "--json" => json = true,
            "--files" | "--folders" => {
                let wanted = if arg == "--files" {
                    Only::Files
                } else {
                    Only::Folders
                };
                if only.is_some_and(|current| current != wanted) {
                    return Err(ArgError::Conflict);
                }
                only = Some(wanted);
            }
            "-n" | "--limit" => {
                let value = args.next().ok_or(ArgError::MissingLimit)?;
                limit = parse_limit(value.to_str().ok_or(ArgError::NotUnicode)?)?;
            }
            _ => {
                let joined = arg.strip_prefix("--limit=").or_else(|| {
                    arg.strip_prefix("-n").filter(|digits| {
                        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
                    })
                });
                match joined {
                    Some(value) => limit = parse_limit(value)?,
                    None => return Err(ArgError::Unknown(arg.to_owned())),
                }
            }
        }
    }
    let query = words.join(" ");
    if query.trim().is_empty() {
        return Err(ArgError::Empty);
    }
    Ok(Request::Search(Search {
        query,
        limit,
        only,
        json,
    }))
}

fn parse_limit(value: &str) -> Result<usize, ArgError> {
    match value.parse::<usize>() {
        Ok(limit) if limit > 0 => Ok(limit),
        _ => Err(ArgError::BadLimit(value.to_owned())),
    }
}

pub fn query(args: &[OsString]) -> ExitCode {
    match parse(args) {
        Ok(Request::Help) => {
            println!("{}", help());
            ExitCode::SUCCESS
        }
        Ok(Request::Search(search)) => run(&search),
        Err(error) => {
            eprintln!("{}", error.message());
            ExitCode::from(FAILED)
        }
    }
}

struct Hit {
    path: PathBuf,
    folder: bool,
    snippet: Option<String>,
}

fn run(search: &Search) -> ExitCode {
    if search.query.len() > QUERY_LIMIT {
        eprintln!(
            "{}",
            say("Nội dung tìm quá dài.", "The search text is too long.")
        );
        return ExitCode::from(FAILED);
    }
    let settings = Settings::load();
    let found = if content::is_content_query(&search.query) {
        documents(&search.query, &settings)
    } else {
        names(&search.query, &settings)
    };
    let hits: Vec<Hit> = match found {
        Ok(hits) => hits
            .into_iter()
            .filter(|hit| {
                search
                    .only
                    .is_none_or(|only| (only == Only::Folders) == hit.folder)
            })
            .take(search.limit)
            .collect(),
        Err(error) => {
            eprintln!("{}", describe(&error));
            return ExitCode::from(FAILED);
        }
    };
    let written = if search.json {
        write_json(&hits)
    } else {
        write_lines(&hits)
    };
    match written {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            eprintln!("{error}");
            ExitCode::from(FAILED)
        }
        _ if hits.is_empty() => ExitCode::from(NOTHING_FOUND),
        _ => ExitCode::SUCCESS,
    }
}

fn names(query: &str, settings: &Settings) -> io::Result<Vec<Hit>> {
    let files: Vec<_> = broker::query(query)?
        .into_iter()
        .filter(|path| settings.searches(path))
        .filter_map(launcher::from_path)
        .collect();
    Ok(launcher::ranked(query, &files)
        .into_iter()
        .map(|item| Hit {
            folder: item.kind == Kind::Directory,
            path: PathBuf::from(item.target),
            snippet: None,
        })
        .collect())
}

fn documents(query: &str, settings: &Settings) -> io::Result<Vec<Hit>> {
    let Some(parsed) = content::ContentQuery::parse(query) else {
        return Ok(Vec::new());
    };
    if !parsed.ready() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            say(
                "Gõ ít nhất 2 ký tự sau in:, ví dụ: gonavo q in: báo cáo .docx",
                "Type at least 2 characters after in:, for example: gonavo q in: report .docx",
            ),
        ));
    }
    let candidates: Vec<PathBuf> = match broker::content_candidates(&parsed.extensions) {
        Ok(paths) if !paths.is_empty() => paths,
        _ => content::fallback_user_files(&parsed.extensions),
    }
    .into_iter()
    .filter(|path| settings.searches(path))
    .collect();
    Ok(content::matching_files(&candidates, &parsed, || true)
        .into_iter()
        .map(|(path, snippet)| Hit {
            path,
            folder: false,
            snippet: Some(snippet),
        })
        .collect())
}

fn describe(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => say(
            "Dịch vụ Gonavo chưa chạy. Mở PowerShell bằng quyền quản trị rồi chạy Start-Service Gonavo, hoặc cài lại Gonavo.",
            "The Gonavo service is not running. Run Start-Service Gonavo in an administrator PowerShell, or reinstall Gonavo.",
        )
        .to_owned(),
        io::ErrorKind::TimedOut => {
            say("Dịch vụ Gonavo đang bận. Hãy thử lại.", "The Gonavo service is busy. Try again.").to_owned()
        }
        io::ErrorKind::InvalidInput => error.to_string(),
        _ => format!(
            "{} {error}",
            say("Không tìm được qua dịch vụ Gonavo.", "Searching through the Gonavo service failed.")
        ),
    }
}

fn write_lines(hits: &[Hit]) -> io::Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    for hit in hits {
        writeln!(out, "{}", hit.path.display())?;
    }
    out.flush()
}

fn write_json(hits: &[Hit]) -> io::Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    if hits.is_empty() {
        writeln!(out, "[]")?;
        return out.flush();
    }
    writeln!(out, "[")?;
    for (index, hit) in hits.iter().enumerate() {
        let separator = if index + 1 < hits.len() { "," } else { "" };
        writeln!(out, "{}{separator}", entry(hit))?;
    }
    writeln!(out, "]")?;
    out.flush()
}

fn entry(hit: &Hit) -> String {
    let metadata = fs::metadata(&hit.path).ok();
    let mut line = String::from("{\"path\":");
    quote(&mut line, hit.path.as_os_str());
    line.push_str(",\"name\":");
    quote(&mut line, hit.path.file_name().unwrap_or_default());
    line.push_str(if hit.folder {
        ",\"type\":\"folder\""
    } else {
        ",\"type\":\"file\""
    });
    line.push_str(",\"size\":");
    match metadata.as_ref().filter(|data| data.is_file()) {
        Some(data) => {
            let _ = write!(line, "{}", data.len());
        }
        None => line.push_str("null"),
    }
    line.push_str(",\"modified\":");
    match metadata.and_then(|data| data.modified().ok()).and_then(utc) {
        Some(time) => {
            let _ = write!(line, "\"{time}\"");
        }
        None => line.push_str("null"),
    }
    if let Some(snippet) = &hit.snippet {
        line.push_str(",\"snippet\":");
        quote(&mut line, OsStr::new(snippet));
    }
    line.push('}');
    line
}

pub fn quote(out: &mut String, text: &OsStr) {
    out.push('"');
    for unit in text.encode_wide() {
        match unit {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x20..=0x7E => out.push(char::from(unit as u8)),
            _ => {
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }
    out.push('"');
}

pub fn utc(time: SystemTime) -> Option<String> {
    let seconds = i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    let (year, month, day) = civil(seconds.div_euclid(86_400));
    let clock = seconds.rem_euclid(86_400);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        clock / 3600,
        clock % 3600 / 60,
        clock % 60
    ))
}

fn civil(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn search(list: &[&str]) -> Search {
        match parse(&args(list)) {
            Ok(Request::Search(search)) => search,
            other => panic!("expected a search, got {other:?}"),
        }
    }

    #[test]
    fn joins_words_without_quotes() {
        let parsed = search(&["đồ", "án", ".docx"]);
        assert_eq!(parsed.query, "đồ án .docx");
        assert_eq!(parsed.limit, DEFAULT_LIMIT);
        assert_eq!(parsed.only, None);
        assert!(!parsed.json);
    }

    #[test]
    fn reads_options_anywhere() {
        let parsed = search(&["-n", "3", "report", "--json", "--folders"]);
        assert_eq!(parsed.query, "report");
        assert_eq!(parsed.limit, 3);
        assert_eq!(parsed.only, Some(Only::Folders));
        assert!(parsed.json);
        assert_eq!(search(&["--limit=5", "x"]).limit, 5);
        assert_eq!(search(&["-n7", "x"]).limit, 7);
    }

    #[test]
    fn treats_words_after_double_dash_literally() {
        assert_eq!(search(&["--", "-draft", "--json"]).query, "-draft --json");
        assert_eq!(search(&["-", "x"]).query, "- x");
    }

    #[test]
    fn rejects_bad_arguments() {
        assert_eq!(parse(&args(&[])), Err(ArgError::Empty));
        assert_eq!(parse(&args(&["  "])), Err(ArgError::Empty));
        assert_eq!(parse(&args(&["-n"])), Err(ArgError::MissingLimit));
        assert_eq!(
            parse(&args(&["-n", "0", "x"])),
            Err(ArgError::BadLimit("0".into()))
        );
        assert_eq!(
            parse(&args(&["-note"])),
            Err(ArgError::Unknown("-note".into()))
        );
        assert_eq!(
            parse(&args(&["--files", "--folders", "x"])),
            Err(ArgError::Conflict)
        );
        assert_eq!(parse(&args(&["x", "--help"])), Ok(Request::Help));
    }

    #[test]
    fn quotes_json_as_ascii() {
        let mut out = String::new();
        quote(&mut out, OsStr::new("C:\\a \"b\"\tđồ 😀"));
        assert_eq!(
            out,
            "\"C:\\\\a \\\"b\\\"\\u0009\\u0111\\u1ed3 \\ud83d\\ude00\""
        );
    }

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(utc(UNIX_EPOCH).as_deref(), Some("1970-01-01T00:00:00Z"));
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(951_782_400)).as_deref(),
            Some("2000-02-29T00:00:00Z")
        );
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(1_796_688_000 + 3661)).as_deref(),
            Some("2026-12-08T01:01:01Z")
        );
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(1_798_761_599)).as_deref(),
            Some("2026-12-31T23:59:59Z")
        );
    }
}
