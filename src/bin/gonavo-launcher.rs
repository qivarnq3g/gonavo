#![windows_subsystem = "windows"]

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

fn wait_for_parent(args: &[String]) {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--wait-pid"
            && let Some(raw) = iter.next()
            && let Ok(pid) = raw.parse::<u32>()
        {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if !handle.is_null() {
                unsafe {
                    WaitForSingleObject(handle, 10_000);
                    CloseHandle(handle);
                }
            }
            break;
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    wait_for_parent(&args);
    if let Ok(exe) = std::env::current_exe() {
        let stale = exe.with_extension("exe.old");
        if stale.is_file() {
            let _ = std::fs::remove_file(stale);
        }
    }
    let has = |flag: &str| args.iter().any(|argument| argument == flag);
    if !gonavo::settings::is_portable() && gonavo::shell::relaunch_unelevated(&args) {
        return;
    }
    if let Err(error) = gonavo::launcher_window::start(has("--background"), has("--settings")) {
        gonavo::launcher_window::alert(&error.to_string());
    }
}
