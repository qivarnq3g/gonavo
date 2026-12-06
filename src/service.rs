use crate::pipe::process_elevated;
use crate::settings::{self, LAUNCHER_EXE};
use std::env;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{Interface, PCWSTR};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS,
    ERROR_SERVICE_NOT_ACTIVE, ERROR_SUCCESS, HANDLE, NO_ERROR,
};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, ImpersonateLoggedOnUser, RevertToSelf,
    SecurityIdentification, TOKEN_ELEVATION_TYPE, TOKEN_LINKED_TOKEN, TokenElevationType,
    TokenElevationTypeFull, TokenLinkedToken, TokenPrimary,
};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::Registry::{
    HKEY, KEY_READ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW, RegOpenCurrentUser,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSGetActiveConsoleSessionId, WTSQueryUserToken, WTSSESSION_NOTIFICATION,
};
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::SystemServices::MAXIMUM_ALLOWED;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, GetCurrentProcessId, OpenProcess,
    PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::WTS_SESSION_LOGON;

pub const NAME: &str = "Gonavo";
const DESCRIPTION: &str = "Lập chỉ mục tên tệp trên các ổ NTFS cho trình khởi chạy Gonavo.";

static STATUS: AtomicUsize = AtomicUsize::new(0);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn report(state: u32, exit: u32) {
    let handle = STATUS.load(Ordering::SeqCst) as SERVICE_STATUS_HANDLE;
    if handle.is_null() {
        return;
    }
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
        } else {
            0
        },
        dwWin32ExitCode: exit,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_RUNNING { 0 } else { 10_000 },
    };
    unsafe { SetServiceStatus(handle, &status) };
}

unsafe extern "system" fn control(
    code: u32,
    kind: u32,
    data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING, NO_ERROR);
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(50));
                report(SERVICE_STOPPED, NO_ERROR);
                std::process::exit(0);
            });
            NO_ERROR
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            if kind == WTS_SESSION_LOGON && !data.is_null() {
                let session_id = unsafe { (*(data as *const WTSSESSION_NOTIFICATION)).dwSessionId };
                thread::spawn(move || launch_in_session(session_id));
            }
            NO_ERROR
        }
        _ => NO_ERROR,
    }
}

unsafe extern "system" fn service_main(_count: u32, _arguments: *mut *mut u16) {
    let name = wide(NAME);
    let handle = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control), null_mut()) };
    if handle.is_null() {
        return;
    }
    STATUS.store(handle as usize, Ordering::SeqCst);
    report(SERVICE_RUNNING, NO_ERROR);
    if unsafe { GetTickCount64() } < 90_000 {
        let active = unsafe { WTSGetActiveConsoleSessionId() };
        if active != 0 && active != u32::MAX {
            thread::spawn(move || launch_in_session(active));
        }
    }
    let code = match crate::broker::serve(false) {
        Ok(()) => NO_ERROR,
        Err(error) => error.raw_os_error().map_or(1, |code| code as u32),
    };
    report(SERVICE_STOPPED, code);
}

struct OwnedWinHandle(HANDLE);

impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn standard_primary_token(raw: HANDLE) -> Option<OwnedWinHandle> {
    let mut elev_type: TOKEN_ELEVATION_TYPE = 0;
    let mut len = size_of::<TOKEN_ELEVATION_TYPE>() as u32;
    let mut source = raw;
    let mut linked_holder: Option<OwnedWinHandle> = None;
    if unsafe {
        GetTokenInformation(
            raw,
            TokenElevationType,
            (&mut elev_type as *mut TOKEN_ELEVATION_TYPE).cast(),
            len,
            &mut len,
        )
    } != 0
        && elev_type == TokenElevationTypeFull
    {
        let mut linked = TOKEN_LINKED_TOKEN::default();
        let mut linked_len = size_of::<TOKEN_LINKED_TOKEN>() as u32;
        if unsafe {
            GetTokenInformation(
                raw,
                TokenLinkedToken,
                (&mut linked as *mut TOKEN_LINKED_TOKEN).cast(),
                linked_len,
                &mut linked_len,
            )
        } != 0
            && !linked.LinkedToken.is_null()
        {
            source = linked.LinkedToken;
            linked_holder = Some(OwnedWinHandle(linked.LinkedToken));
        } else {
            return None;
        }
    }
    let mut primary: HANDLE = null_mut();
    let ok = unsafe {
        DuplicateTokenEx(
            source,
            MAXIMUM_ALLOWED,
            null(),
            SecurityIdentification,
            TokenPrimary,
            &mut primary,
        )
    };
    drop(linked_holder);
    (ok != 0 && !primary.is_null()).then_some(OwnedWinHandle(primary))
}

fn user_wants_startup(primary: HANDLE) -> bool {
    if unsafe { ImpersonateLoggedOnUser(primary) } == 0 {
        return false;
    }
    let mut hkcu: HKEY = null_mut();
    let opened = unsafe { RegOpenCurrentUser(KEY_READ, &mut hkcu) };
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
    if opened != ERROR_SUCCESS || hkcu.is_null() {
        return false;
    }
    let run_key = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value = wide(NAME);
    let mut size = 0u32;
    let has_run = unsafe {
        RegGetValueW(
            hkcu,
            run_key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        ) == ERROR_SUCCESS
    };
    let mut approved = true;
    if has_run {
        let approved_key =
            wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
        let mut buf = [0u8; 16];
        let mut buf_len = buf.len() as u32;
        if unsafe {
            RegGetValueW(
                hkcu,
                approved_key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_BINARY,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut buf_len,
            ) == ERROR_SUCCESS
        } && buf_len > 0
            && (buf[0] & 1) != 0
        {
            approved = false;
        }
    }
    unsafe { RegCloseKey(hkcu) };
    has_run && approved
}

fn launch_in_session(session_id: u32) {
    if session_id == 0 || session_id == u32::MAX {
        return;
    }
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let launcher = dir.join(LAUNCHER_EXE);
    if !launcher.is_file() {
        return;
    }
    let mut raw_token: HANDLE = null_mut();
    for _ in 0..5 {
        if unsafe { WTSQueryUserToken(session_id, &mut raw_token) } != 0 && !raw_token.is_null() {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    if raw_token.is_null() {
        return;
    }
    let raw_token = OwnedWinHandle(raw_token);
    let Some(primary) = standard_primary_token(raw_token.0) else {
        return;
    };
    if !user_wants_startup(primary.0) {
        return;
    }
    let mut env_block: *mut c_void = null_mut();
    let has_env = unsafe { CreateEnvironmentBlock(&mut env_block, primary.0, 0) } != 0;
    let mut desktop = wide(r"winsta0\default");
    let exe_w = wide_path(&launcher);
    let mut cmd_w = wide(&format!("\"{}\" --background", launcher.display()));
    let dir_w = wide_path(dir);
    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: desktop.as_mut_ptr(),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let flags = if has_env {
        CREATE_UNICODE_ENVIRONMENT
    } else {
        0
    };
    let created = unsafe {
        CreateProcessAsUserW(
            primary.0,
            exe_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            null(),
            null(),
            0,
            flags,
            if has_env { env_block } else { null() },
            dir_w.as_ptr(),
            &si,
            &mut pi,
        )
    };
    if has_env && !env_block.is_null() {
        unsafe { DestroyEnvironmentBlock(env_block) };
    }
    if created != 0 {
        unsafe {
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
        }
    }
}

pub fn run() -> io::Result<()> {
    let mut name = wide(NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn manager(access: u32) -> io::Result<Handle> {
    let handle = unsafe { OpenSCManagerW(null(), null(), access) };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(Handle(handle))
    }
}

fn open(manager: &Handle, access: u32) -> io::Result<Option<Handle>> {
    let name = wide(NAME);
    let handle = unsafe { OpenServiceW(manager.0, name.as_ptr(), access) };
    if !handle.is_null() {
        return Ok(Some(Handle(handle)));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
        Ok(None)
    } else {
        Err(error)
    }
}

fn state(service: &Handle) -> io::Result<u32> {
    let mut status = SERVICE_STATUS::default();
    if unsafe { QueryServiceStatus(service.0, &mut status) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(status.dwCurrentState)
}

pub fn running() -> Option<bool> {
    let manager = manager(SC_MANAGER_CONNECT).ok()?;
    let service = open(&manager, SERVICE_QUERY_STATUS).ok()??;
    Some(state(&service).ok()? == SERVICE_RUNNING)
}

fn stop(service: &Handle) -> io::Result<()> {
    let mut status = SERVICE_STATUS::default();
    if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } == 0 {
        let error = io::Error::last_os_error();
        let code = error.raw_os_error();
        if code != Some(ERROR_SERVICE_NOT_ACTIVE as i32) && code != Some(ERROR_BROKEN_PIPE as i32) {
            return Err(error);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while state(service)? != SERVICE_STOPPED {
        if Instant::now() > deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Dịch vụ Gonavo không dừng",
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn install_dir() -> io::Result<PathBuf> {
    env::var_os("ProgramFiles")
        .filter(|value| !value.is_empty())
        .map(|root| PathBuf::from(root).join("Gonavo"))
        .ok_or_else(|| io::Error::other("Thiếu thư mục Program Files"))
}

fn start_menu_link() -> Option<PathBuf> {
    env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(|root| PathBuf::from(root).join(r"Microsoft\Windows\Start Menu\Programs\Gonavo.lnk"))
}

fn image_path(pid: u32) -> Option<PathBuf> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut size)
    };
    unsafe { CloseHandle(process) };
    (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..size as usize])))
}

fn copy_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match fs::copy(from, to) {
            Ok(_) => return Ok(()),
            Err(error) if error.raw_os_error() == Some(32) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(200));
            }
            Err(error) => return Err(error),
        }
    }
}

fn stop_processes_in(directory: &Path) {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return;
    }
    let me = unsafe { GetCurrentProcessId() };
    let folder = directory.to_string_lossy().to_lowercase();
    let launcher_name = LAUNCHER_EXE.to_ascii_lowercase();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let pid = entry.th32ProcessID;
        if pid != me
            && let Some(path) = image_path(pid)
        {
            let in_folder = path
                .parent()
                .is_some_and(|parent| parent.to_string_lossy().to_lowercase() == folder);
            let is_launcher = path.file_name().is_some_and(|name| {
                let lower = name.to_string_lossy().to_ascii_lowercase();
                lower == launcher_name || lower == "gonavo.exe" && in_folder
            });
            if in_folder || is_launcher {
                let process =
                    unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
                if !process.is_null() {
                    unsafe {
                        TerminateProcess(process, 0);
                        WaitForSingleObject(process, 5000);
                        CloseHandle(process);
                    }
                }
            }
        }
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
}

fn create_link(link: &Path, target: &Path, icon: &Path) -> windows::core::Result<()> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let result = (|| {
        let shell: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
        let target_w = wide_path(target);
        let icon_w = wide_path(icon);
        let folder = wide_path(target.parent().unwrap_or(target));
        let description = wide("Tìm và mở ứng dụng, tệp, thư mục");
        unsafe {
            shell.SetPath(PCWSTR(target_w.as_ptr()))?;
            shell.SetIconLocation(PCWSTR(icon_w.as_ptr()), 0)?;
            shell.SetWorkingDirectory(PCWSTR(folder.as_ptr()))?;
            shell.SetDescription(PCWSTR(description.as_ptr()))?;
        }
        let file: IPersistFile = shell.cast()?;
        let link_w = wide_path(link);
        unsafe { file.Save(PCWSTR(link_w.as_ptr()), true) }
    })();
    unsafe { CoUninitialize() };
    result
}

fn require_elevation() -> io::Result<()> {
    if process_elevated()? {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Hãy chạy lệnh này trong PowerShell có quyền quản trị.",
        ))
    }
}

fn configure_and_start_service(manager: &Handle, program: &Path) -> io::Result<()> {
    let name = wide(NAME);
    let command = wide(&format!("\"{}\" service", program.display()));
    let handle = unsafe {
        CreateServiceW(
            manager.0,
            name.as_ptr(),
            name.as_ptr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            command.as_ptr(),
            null(),
            null_mut(),
            null(),
            null(),
            null(),
        )
    };
    let service = if handle.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_SERVICE_EXISTS as i32) {
            return Err(error);
        }
        let service = open(manager, SERVICE_ALL_ACCESS)?
            .ok_or_else(|| io::Error::other("Không mở được dịch vụ Gonavo"))?;
        if unsafe {
            ChangeServiceConfigW(
                service.0,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                command.as_ptr(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
                name.as_ptr(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        service
    } else {
        Handle(handle)
    };
    let mut text = wide(DESCRIPTION);
    let description = SERVICE_DESCRIPTIONW {
        lpDescription: text.as_mut_ptr(),
    };
    unsafe {
        ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_DESCRIPTION,
            (&description as *const SERVICE_DESCRIPTIONW).cast(),
        )
    };
    let mut actions = [SC_ACTION {
        Type: SC_ACTION_RESTART,
        Delay: 5000,
    }; 3];
    let failure = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 86_400,
        lpRebootMsg: null_mut(),
        lpCommand: null_mut(),
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
    };
    unsafe {
        ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            (&failure as *const SERVICE_FAILURE_ACTIONSW).cast(),
        )
    };
    if unsafe { StartServiceW(service.0, 0, null()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn install_service_only() -> io::Result<()> {
    require_elevation()?;
    let program = env::current_exe()?;
    let manager = manager(SC_MANAGER_ALL_ACCESS)?;
    if let Some(service) = open(&manager, SERVICE_ALL_ACCESS)? {
        stop(&service)?;
    }
    configure_and_start_service(&manager, &program)
}

pub fn uninstall_service_only() -> io::Result<()> {
    require_elevation()?;
    let manager = manager(SC_MANAGER_ALL_ACCESS)?;
    if let Some(service) = open(&manager, SERVICE_ALL_ACCESS)? {
        stop(&service)?;
        if unsafe { DeleteService(service.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if let Ok(program) = env::current_exe()
        && let Some(dir) = program.parent()
    {
        stop_processes_in(dir);
    }
    let _ = settings::set_startup(false);
    Ok(())
}

pub fn install() -> io::Result<()> {
    require_elevation()?;
    let source = env::current_exe()?;
    let source_dir = source
        .parent()
        .ok_or_else(|| io::Error::other("Không xác định được thư mục chương trình"))?;
    let launcher_source = source_dir.join(LAUNCHER_EXE);
    if !launcher_source.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Thiếu {} cạnh gonavo.exe", LAUNCHER_EXE),
        ));
    }
    let target = install_dir()?;
    let manager = manager(SC_MANAGER_ALL_ACCESS)?;
    if let Some(service) = open(&manager, SERVICE_ALL_ACCESS)? {
        stop(&service)?;
    }
    stop_processes_in(&target);
    fs::create_dir_all(&target)?;
    let program = target.join("gonavo.exe");
    let launcher = target.join(LAUNCHER_EXE);
    let icon = target.join("gonavo.ico");
    if !same_file(&source, &program) {
        copy_with_retry(&source, &program)?;
        copy_with_retry(&launcher_source, &launcher)?;
    }
    fs::write(&icon, crate::logo::ico())?;
    configure_and_start_service(&manager, &program)?;
    println!("Đã cài dịch vụ Gonavo vào {}.", target.display());

    let command = format!("\"{}\" --background", launcher.display());
    set_run_value(&command)?;
    if let Some(link) = start_menu_link() {
        create_link(&link, &launcher, &icon).map_err(io::Error::other)?;
    }
    println!("Trình khởi chạy sẽ tự mở khi đăng nhập Windows.");
    let _ = Command::new("explorer.exe").arg(&launcher).spawn();
    println!("Đã mở Gonavo. Bấm Alt+Space để tìm.");
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn set_run_value(command: &str) -> io::Result<()> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value = wide(NAME);
    let data = wide(command);
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

pub fn uninstall() -> io::Result<()> {
    require_elevation()?;
    let manager = manager(SC_MANAGER_ALL_ACCESS)?;
    if let Some(service) = open(&manager, SERVICE_ALL_ACCESS)? {
        stop(&service)?;
        if unsafe { DeleteService(service.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        println!("Đã gỡ dịch vụ Gonavo.");
    }
    let target = install_dir()?;
    stop_processes_in(&target);
    settings::set_startup(false)?;
    if let Some(link) = start_menu_link() {
        let _ = fs::remove_file(link);
    }
    if let Some(root) = env::var_os("APPDATA") {
        let _ = fs::remove_dir_all(PathBuf::from(root).join("Gonavo"));
    }
    let mut pending = false;
    for file in ["gonavo.exe", LAUNCHER_EXE, "gonavo.ico"] {
        let path = target.join(file);
        if path.exists() && fs::remove_file(&path).is_err() {
            let name = wide_path(&path);
            unsafe { MoveFileExW(name.as_ptr(), null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
            pending = true;
        }
    }
    if fs::remove_dir(&target).is_err() && target.exists() {
        let name = wide_path(&target);
        unsafe { MoveFileExW(name.as_ptr(), null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
        pending = true;
    }
    if pending {
        println!("Một số tệp sẽ được xóa ở lần khởi động lại tới.");
    }
    println!("Đã gỡ Gonavo.");
    Ok(())
}
