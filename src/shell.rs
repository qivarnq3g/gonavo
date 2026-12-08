use std::ffi::{OsStr, OsString};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IDispatch, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellView, IShellWindows,
    SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::core::{BSTR, Interface};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetShellWindow, GetWindowThreadProcessId, SW_SHOWNORMAL,
};

pub const NO_DEELEVATE_FLAG: &str = "--no-deelevate";

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn wide_no_nul(value: &OsStr) -> Vec<u16> {
    value.encode_wide().collect()
}

fn bstr_variant(value: &OsStr) -> VARIANT {
    if value.is_empty() {
        VARIANT::default()
    } else {
        VARIANT::from(BSTR::from_wide(&wide_no_nul(value)))
    }
}

fn hwnd_is_unelevated(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<bool> {
    if hwnd.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 {
        return None;
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) } == 0
        || token.is_null()
    {
        return None;
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevated = 0u32;
    let mut size = size_of::<u32>() as u32;
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevated as *mut u32).cast(),
            size,
            &mut size,
        )
    };
    (ok != 0).then_some(elevated == 0)
}

pub fn desktop_is_unelevated() -> bool {
    hwnd_is_unelevated(unsafe { GetShellWindow() }).unwrap_or(false)
}

pub fn execute_unelevated(
    file: &OsStr,
    args: &OsStr,
    dir: Option<&OsStr>,
    verb: &str,
    show: i32,
) -> bool {
    if file.is_empty() {
        return false;
    }
    let _com = ComGuard::init();
    let result: windows::core::Result<()> = (|| {
        let shell_windows: IShellWindows =
            unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)? };
        let empty = VARIANT::default();
        let mut hwnd = 0i32;
        let desktop = unsafe {
            shell_windows.FindWindowSW(&empty, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?
        };
        let desktop_hwnd = hwnd as isize as windows_sys::Win32::Foundation::HWND;
        if hwnd_is_unelevated(desktop_hwnd) == Some(false) {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                -2147024891,
            )));
        }
        let provider: IServiceProvider = desktop.cast()?;
        let browser: IShellBrowser = unsafe { provider.QueryService(&SID_STopLevelBrowser)? };
        let view: IShellView = unsafe { browser.QueryActiveShellView()? };
        let view_disp: IDispatch = unsafe { view.GetItemObject(SVGIO_BACKGROUND)? };
        let folder_view: IShellFolderViewDual = view_disp.cast()?;
        let app_disp: IDispatch = unsafe { folder_view.Application()? };
        let shell: IShellDispatch2 = app_disp.cast()?;

        let file_bstr = BSTR::from_wide(&wide_no_nul(file));
        let args_var = bstr_variant(args);
        let dir_var = dir.map(bstr_variant).unwrap_or_default();
        let verb_var = if verb.is_empty() {
            VARIANT::default()
        } else {
            VARIANT::from(BSTR::from(verb))
        };
        let show_var = VARIANT::from(show);
        unsafe { shell.ShellExecute(&file_bstr, &args_var, &dir_var, &verb_var, &show_var) }
    })();
    result.is_ok()
}

pub fn open_unelevated(target: &OsStr) -> bool {
    execute_unelevated(target, OsStr::new(""), None, "open", SW_SHOWNORMAL)
}

pub fn apps_folder_target(parsing_name: &OsStr) -> OsString {
    let mut out = OsString::from(r"shell:AppsFolder\");
    out.push(parsing_name);
    out
}

pub fn open_apps_folder_unelevated(parsing_name: &OsStr) -> bool {
    if parsing_name.is_empty() {
        return false;
    }
    let target = apps_folder_target(parsing_name);
    open_unelevated(&target)
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '"'))
    {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes * 2 + 1 {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

pub fn relaunch_arguments(args: &[String]) -> String {
    let mut filtered = Vec::with_capacity(args.len() + 1);
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--wait-pid" {
            let _ = iter.next();
            continue;
        }
        if arg == NO_DEELEVATE_FLAG {
            continue;
        }
        filtered.push(quote_windows_arg(arg));
    }
    filtered.push(NO_DEELEVATE_FLAG.to_owned());
    filtered.join(" ")
}

pub fn relaunch_unelevated(args: &[String]) -> bool {
    if args.iter().any(|arg| arg == NO_DEELEVATE_FLAG) {
        return false;
    }
    if !crate::pipe::process_elevated().unwrap_or(false) {
        return false;
    }
    if hwnd_is_unelevated(unsafe { GetShellWindow() }) == Some(false) {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let params = relaunch_arguments(args);
    execute_unelevated(
        exe.as_os_str(),
        OsStr::new(&params),
        exe.parent().map(Path::as_os_str),
        "open",
        SW_SHOWNORMAL,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relaunch_arguments_strips_wait_pid_and_adds_guard() {
        let args = vec![
            "--wait-pid".to_owned(),
            "12345".to_owned(),
            "--background".to_owned(),
        ];
        assert_eq!(relaunch_arguments(&args), "--background --no-deelevate");
    }

    #[test]
    fn relaunch_arguments_deduplicates_guard_and_quotes_spaces() {
        let args = vec![
            "--settings".to_owned(),
            r#"C:\Program Files\My App\"#.to_owned(),
            NO_DEELEVATE_FLAG.to_owned(),
        ];
        assert_eq!(
            relaunch_arguments(&args),
            r#"--settings "C:\Program Files\My App\\" --no-deelevate"#
        );
    }

    #[test]
    fn relaunch_arguments_handles_empty_list() {
        assert_eq!(relaunch_arguments(&[]), "--no-deelevate");
    }

    #[test]
    fn apps_folder_target_prefixes_shell_namespace() {
        let target = apps_folder_target(OsStr::new("com.squirrel.Claude.Claude"));
        assert_eq!(
            target,
            OsStr::new(r"shell:AppsFolder\com.squirrel.Claude.Claude")
        );
    }

    #[test]
    fn quote_windows_arg_escapes_embedded_quotes() {
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_windows_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote_windows_arg(""), r#""""#);
    }

    #[test]
    fn execute_unelevated_spawns_medium_integrity_process_when_desktop_is_available() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let out = std::env::temp_dir().join(format!(
            "gonavo-unelevated-check-{}-{stamp}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&out);
        let args = format!("/c whoami /groups > \"{}\"", out.display());
        let launched = execute_unelevated(
            OsStr::new("cmd.exe"),
            OsStr::new(&args),
            None,
            "open",
            windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE,
        );
        if !launched {
            return;
        }
        let labels = ["S-1-16-4096", "S-1-16-8192", "S-1-16-12288", "S-1-16-16384"];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut content = String::new();
        while std::time::Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&out) {
                let labelled = labels.iter().any(|label| text.contains(label));
                content = text;
                if labelled {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = std::fs::remove_file(&out);
        assert!(
            content.contains("S-1-16-8192"),
            "expected Medium Mandatory Level (S-1-16-8192), got: {content}"
        );
        assert!(
            !content.contains("S-1-16-12288"),
            "spawned process stayed elevated (S-1-16-12288): {content}"
        );
    }
}
