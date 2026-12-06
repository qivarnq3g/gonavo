use crate::json::{self, Value};
use crate::launcher::{Candidate, Kind};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

const BROWSER_PROFILES: [&str; 5] = [
    r"Microsoft\Edge\User Data",
    r"Google\Chrome\User Data",
    r"CocCoc\Browser\User Data",
    r"BraveSoftware\Brave-Browser\User Data",
    r"Vivaldi\User Data",
];
const MAX_BOOKMARKS: usize = 20_000;
const MAX_FILE_BYTES: u64 = 64 << 20;
const MAX_ADDRESS_CHARS: usize = 80;

#[derive(Debug, PartialEq, Eq)]
pub struct Bookmark {
    pub name: String,
    pub url: String,
}

pub fn load() -> Vec<Candidate> {
    std::env::var_os("LOCALAPPDATA")
        .map(|local| load_from(Path::new(&local)))
        .unwrap_or_default()
}

pub fn load_from(local_app_data: &Path) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for file in bookmark_files(local_app_data) {
        let Ok(metadata) = fs::metadata(&file) else {
            continue;
        };
        if metadata.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        for bookmark in parse(&String::from_utf8_lossy(&bytes)) {
            if out.len() >= MAX_BOOKMARKS {
                return out;
            }
            if seen.insert(bookmark.url.clone()) {
                out.push(candidate(bookmark));
            }
        }
    }
    out
}

fn bookmark_files(local_app_data: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for browser in BROWSER_PROFILES {
        let Ok(entries) = fs::read_dir(local_app_data.join(browser)) else {
            continue;
        };
        let mut profiles: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name == "Default" || name.starts_with("Profile ")
            })
            .map(|entry| entry.path().join("Bookmarks"))
            .filter(|file| file.is_file())
            .collect();
        profiles.sort();
        files.extend(profiles);
    }
    files
}

pub fn parse(text: &str) -> Vec<Bookmark> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = Vec::new();
    if let Some(Value::Object(root)) = json::parse(text)
        && let Some(Value::Object(roots)) = field(&root, "roots")
    {
        for (_, folder) in roots {
            collect(folder, &mut out);
        }
    }
    out
}

fn collect(node: &Value, out: &mut Vec<Bookmark>) {
    let Value::Object(fields) = node else {
        return;
    };
    match text_field(fields, "type") {
        Some("url") => {
            if let Some(url) = text_field(fields, "url").map(str::trim)
                && is_web_address(url)
            {
                out.push(Bookmark {
                    name: text_field(fields, "name")
                        .map(str::trim)
                        .unwrap_or_default()
                        .to_owned(),
                    url: url.to_owned(),
                });
            }
        }
        Some("folder") | None => {
            if let Some(Value::Array(children)) = field(fields, "children") {
                for child in children {
                    collect(child, out);
                }
            }
        }
        Some(_) => {}
    }
}

fn field<'a>(fields: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    fields
        .iter()
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn text_field<'a>(fields: &'a [(String, Value)], name: &str) -> Option<&'a str> {
    match field(fields, name)? {
        Value::String(text) => Some(text),
        _ => None,
    }
}

fn is_web_address(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

pub fn display_address(url: &str) -> String {
    let without_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let without_query = without_scheme.split(['?', '#']).next().unwrap_or_default();
    let (authority, path) =
        without_query.split_at(without_query.find('/').unwrap_or(without_query.len()));
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.strip_prefix("www.").unwrap_or(host);
    let address = format!("{host}{}", path.trim_end_matches('/'));
    if address.chars().count() <= MAX_ADDRESS_CHARS {
        return address;
    }
    let mut short: String = address.chars().take(MAX_ADDRESS_CHARS - 1).collect();
    short.push('\u{2026}');
    short
}

fn candidate(bookmark: Bookmark) -> Candidate {
    let address = display_address(&bookmark.url);
    let name = if bookmark.name.is_empty() {
        address.clone()
    } else {
        bookmark.name
    };
    Candidate {
        name,
        detail: address,
        kind: Kind::Bookmark,
        target: OsString::from(bookmark.url),
        shell_item: None,
        keywords: "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
   "checksum": "0f",
   "roots": {
      "bookmark_bar": {
         "children": [ {
            "name": "Cổng thông tin sinh viên",
            "type": "url",
            "url": "https://portal.example.edu.vn/login"
         }, {
            "children": [ {
               "name": "Kênh \"Học\" lập trình",
               "type": "url",
               "url": "https://www.youtube.com/@hoc"
            }, {
               "name": "Bookmarklet",
               "type": "url",
               "url": "javascript:alert(1)"
            } ],
            "name": "Học tập",
            "type": "folder"
         } ],
         "name": "Bookmarks bar",
         "type": "folder"
      },
      "other": {
         "children": [ { "name": "", "type": "url", "url": "HTTP://Example.com/" } ],
         "name": "Other bookmarks",
         "type": "folder"
      },
      "synced": { "children": [], "name": "Mobile bookmarks", "type": "folder" }
   },
   "sync_metadata": "abc",
   "version": 1
}"#;

    #[test]
    fn reads_web_bookmarks_from_every_folder_and_skips_scripts() {
        let found = parse(&format!("\u{feff}{SAMPLE}"));
        let pairs: Vec<(&str, &str)> = found
            .iter()
            .map(|bookmark| (bookmark.name.as_str(), bookmark.url.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                (
                    "Cổng thông tin sinh viên",
                    "https://portal.example.edu.vn/login"
                ),
                ("Kênh \"Học\" lập trình", "https://www.youtube.com/@hoc"),
                ("", "HTTP://Example.com/"),
            ]
        );
        assert!(parse("not json").is_empty());
        assert!(parse(r#"{"roots": 3}"#).is_empty());
    }

    #[test]
    fn shows_a_short_address_and_names_untitled_bookmarks_after_it() {
        assert_eq!(
            display_address("https://www.youtube.com/@hoc/"),
            "youtube.com/@hoc"
        );
        assert_eq!(display_address("HTTP://Example.com/"), "Example.com");
        assert_eq!(
            display_address("https://user:secret@www.site.vn/a/b/?token=1#top"),
            "site.vn/a/b"
        );
        let long = format!("https://example.com/{}", "a".repeat(200));
        let short = display_address(&long);
        assert_eq!(short.chars().count(), MAX_ADDRESS_CHARS);
        assert!(short.ends_with('\u{2026}'));
        let untitled = candidate(Bookmark {
            name: String::new(),
            url: "https://example.com/".to_owned(),
        });
        assert_eq!(untitled.name, "example.com");
        assert!(untitled.kind == Kind::Bookmark);
    }

    #[test]
    fn loads_every_profile_of_each_browser_once_per_address() {
        let root = std::env::temp_dir().join(format!("gonavo-bookmarks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let edge = root.join(r"Microsoft\Edge\User Data");
        let chrome = root.join(r"Google\Chrome\User Data");
        for profile in [
            edge.join("Default"),
            chrome.join("Profile 2"),
            chrome.join("Guest Profile"),
        ] {
            fs::create_dir_all(&profile).unwrap();
            fs::write(profile.join("Bookmarks"), SAMPLE).unwrap();
        }
        fs::write(
            chrome.join("Profile 2").join("Bookmarks"),
            SAMPLE.replace("portal.example.edu.vn/login", "chrome.example.com"),
        )
        .unwrap();
        let loaded = load_from(&root);
        let addresses: Vec<String> = loaded
            .iter()
            .map(|item| item.target.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            addresses,
            [
                "https://portal.example.edu.vn/login",
                "https://www.youtube.com/@hoc",
                "HTTP://Example.com/",
                "https://chrome.example.com",
            ]
        );
        assert!(load_from(&root.join("missing")).is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
