use crate::i18n::{Language, LanguageSetting};
use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};

pub const DEFAULT_HOTKEY: &str = "Alt+Space";
pub const HOTKEYS: [&str; 5] = [
    "Alt+Space",
    "Ctrl+Space",
    "Alt+Shift+Space",
    "Ctrl+Alt+Space",
    "Ctrl+Shift+Space",
];
pub const LAUNCHER_EXE: &str = "gonavo-launcher.exe";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Gonavo";

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub hotkey: String,
    pub excluded: String,
    pub web_suggestions: bool,
    pub language: LanguageSetting,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: DEFAULT_HOTKEY.to_owned(),
            excluded: String::new(),
            web_suggestions: true,
            language: LanguageSetting::Auto,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        path()
            .and_then(|path| fs::read_to_string(path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "hotkey" if crate::launcher::Hotkey::parse(value).is_some() => {
                    settings.hotkey = value.to_owned()
                }
                "excluded" => {
                    settings.excluded = value
                        .chars()
                        .filter(char::is_ascii_alphabetic)
                        .map(|letter| letter.to_ascii_uppercase())
                        .collect()
                }
                "web_suggestions" => {
                    settings.web_suggestions = value != "0" && !value.eq_ignore_ascii_case("false");
                }
                "language" => {
                    settings.language = LanguageSetting::parse(value);
                }
                _ => {}
            }
        }
        settings
    }

    pub fn resolved_language(&self) -> Language {
        self.language.resolve()
    }

    pub fn render(&self) -> String {
        format!(
            "hotkey={}\nexcluded={}\nweb_suggestions={}\nlanguage={}\n",
            self.hotkey,
            self.excluded,
            if self.web_suggestions { 1 } else { 0 },
            self.language.code()
        )
    }

    pub fn save(&self) -> io::Result<()> {
        let path = path().ok_or_else(|| io::Error::other("Thiếu thư mục APPDATA"))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, self.render())
    }

    pub fn searches(&self, path: &std::path::Path) -> bool {
        let letter = path
            .to_string_lossy()
            .chars()
            .next()
            .map(|letter| letter.to_ascii_uppercase());
        letter.is_none_or(|letter| !self.excluded.contains(letter))
    }
}

fn path() -> Option<PathBuf> {
    env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(|root| PathBuf::from(root).join("Gonavo").join("settings.ini"))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn startup_command() -> io::Result<String> {
    let launcher = env::current_exe()?.with_file_name(LAUNCHER_EXE);
    Ok(format!("\"{}\" --background", launcher.display()))
}

pub fn startup_enabled() -> bool {
    let mut size = 0u32;
    let key = wide(RUN_KEY);
    let value = wide(RUN_VALUE);
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        ) == ERROR_SUCCESS
    }
}

pub fn set_startup(enabled: bool) -> io::Result<()> {
    let key = wide(RUN_KEY);
    let value = wide(RUN_VALUE);
    let status = if enabled {
        let command = wide(&startup_command()?);
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * 2) as u32,
            )
        }
    } else {
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) } {
            2 => ERROR_SUCCESS,
            status => status,
        }
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_alt_space_and_all_drives() {
        let settings = Settings::parse("");
        assert_eq!(settings.hotkey, "Alt+Space");
        assert!(settings.searches(std::path::Path::new(r"C:\Windows")));
        assert!(settings.web_suggestions);
    }

    #[test]
    fn round_trips_and_ignores_invalid_hotkeys() {
        let settings = Settings {
            hotkey: "Ctrl+Space".to_owned(),
            excluded: "EF".to_owned(),
            web_suggestions: false,
            language: LanguageSetting::Fixed(Language::Ja),
        };
        assert_eq!(Settings::parse(&settings.render()), settings);
        assert_eq!(Settings::parse("hotkey=Space\n").hotkey, "Alt+Space");
        let parsed = Settings::parse("excluded=e, f\nweb_suggestions=0\nlanguage=ru\n");
        assert!(!parsed.searches(std::path::Path::new(r"e:\data")));
        assert!(parsed.searches(std::path::Path::new(r"D:\data")));
        assert!(!parsed.web_suggestions);
        assert_eq!(parsed.language, LanguageSetting::Fixed(Language::Ru));
    }
}
