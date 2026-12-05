use crate::broker::fixed_drives;
use crate::pipe::wide;
use crate::settings::{self, HOTKEYS, Settings};
use std::cell::RefCell;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::BST_CHECKED;
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SystemParametersInfoForDpi,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const APPLY: u32 = WM_APP + 4;
const CLASS: &str = "GonavoSettingsWindow";
const ID_HOTKEY: i32 = 100;
const ID_STARTUP: i32 = 101;
const ID_DRIVE: i32 = 200;
const WIDTH: i32 = 440;

#[derive(Default)]
struct State {
    hwnd: HWND,
    owner: HWND,
    combo: HWND,
    startup: HWND,
    drives: Vec<(char, HWND)>,
    fonts: Vec<HFONT>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn current() -> HWND {
    STATE.with(|state| state.borrow().hwnd)
}

pub fn open(owner: HWND) {
    let existing = current();
    if !existing.is_null() {
        unsafe {
            ShowWindow(existing, SW_RESTORE);
            SetForegroundWindow(existing);
        }
        return;
    }
    let class = wide(CLASS);
    let instance = unsafe { GetModuleHandleW(null()) };
    let registration = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        hIcon: crate::logo::hicon(32),
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    unsafe { RegisterClassW(&registration) };
    STATE.with(|state| state.borrow_mut().owner = owner);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            class.as_ptr(),
            wide("Cài đặt Gonavo").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WIDTH,
            400,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

fn scale(hwnd: HWND, value: i32) -> i32 {
    value * unsafe { GetDpiForWindow(hwnd) } as i32 / 96
}

fn message_font(hwnd: HWND, weight: i32) -> HFONT {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
            0,
            GetDpiForWindow(hwnd),
        )
    };
    let mut font = metrics.lfMessageFont;
    font.lfHeight = font.lfHeight * 21 / 20;
    if weight != 0 {
        font.lfWeight = weight;
    }
    unsafe { CreateFontIndirectW(&font) }
}

fn drive_label(letter: char) -> String {
    let root = wide(&format!("{letter}:\\"));
    let mut name = [0u16; 128];
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        )
    };
    let end = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len());
    let label = String::from_utf16_lossy(&name[..end]);
    if ok == 0 || label.trim().is_empty() {
        format!("Ổ {letter}:")
    } else {
        format!("Ổ {letter}: ({label})")
    }
}

fn service_text() -> &'static str {
    match crate::service::running() {
        Some(true) => "Dịch vụ lập chỉ mục đang chạy.",
        Some(false) => "Dịch vụ lập chỉ mục đang dừng, nên chưa tìm được tệp.",
        None => {
            "Chưa cài dịch vụ lập chỉ mục. Mở PowerShell bằng quyền quản trị rồi chạy gonavo install."
        }
    }
}

fn create(hwnd: HWND) {
    let instance = unsafe { GetModuleHandleW(null()) };
    let body = message_font(hwnd, 0);
    let heading = message_font(hwnd, FW_SEMIBOLD as i32);
    let s = |value: i32| scale(hwnd, value);
    let control = |class: &str,
                   text: &str,
                   style: u32,
                   x: i32,
                   y: i32,
                   w: i32,
                   h: i32,
                   id: i32,
                   font: HFONT| {
        let handle = unsafe {
            CreateWindowExW(
                0,
                wide(class).as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                s(x),
                s(y),
                s(w),
                s(h),
                hwnd,
                id as isize as HMENU,
                instance,
                null(),
            )
        };
        unsafe { SendMessageW(handle, WM_SETFONT, font as WPARAM, 1) };
        handle
    };
    let settings = Settings::load();
    let inner = WIDTH - 48;
    let mut y = 20;
    control(
        "STATIC",
        "Phím tắt mở Gonavo",
        0,
        24,
        y,
        inner,
        22,
        -1,
        heading,
    );
    y += 28;
    let combo = control(
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_TABSTOP | WS_VSCROLL,
        24,
        y,
        220,
        220,
        ID_HOTKEY,
        body,
    );
    for (index, hotkey) in HOTKEYS.iter().enumerate() {
        let label = wide(hotkey);
        unsafe { SendMessageW(combo, CB_ADDSTRING, 0, label.as_ptr() as LPARAM) };
        if *hotkey == settings.hotkey {
            unsafe { SendMessageW(combo, CB_SETCURSEL, index, 0) };
        }
    }
    if !HOTKEYS.contains(&settings.hotkey.as_str()) {
        let label = wide(&settings.hotkey);
        let index = unsafe { SendMessageW(combo, CB_ADDSTRING, 0, label.as_ptr() as LPARAM) };
        unsafe { SendMessageW(combo, CB_SETCURSEL, index as usize, 0) };
    }
    y += 44;
    let startup = control(
        "BUTTON",
        "Mở Gonavo khi đăng nhập Windows",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
        24,
        y,
        inner,
        24,
        ID_STARTUP,
        body,
    );
    if settings::startup_enabled() {
        unsafe { SendMessageW(startup, BM_SETCHECK, BST_CHECKED as usize, 0) };
    }
    y += 44;
    control(
        "STATIC",
        "Tìm tệp trên các ổ",
        0,
        24,
        y,
        inner,
        22,
        -1,
        heading,
    );
    y += 28;
    let mask = fixed_drives();
    let mut drives = Vec::new();
    for index in 0..26u8 {
        if mask & (1 << index) == 0 {
            continue;
        }
        let letter = (b'A' + index) as char;
        let check = control(
            "BUTTON",
            &drive_label(letter),
            BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
            24,
            y,
            inner,
            24,
            ID_DRIVE + index as i32,
            body,
        );
        if !settings.excluded.contains(letter) {
            unsafe { SendMessageW(check, BM_SETCHECK, BST_CHECKED as usize, 0) };
        }
        drives.push((letter, check));
        y += 28;
    }
    y += 16;
    control("STATIC", service_text(), 0, 24, y, inner, 40, -1, body);
    y += 52;
    control(
        "BUTTON",
        "Hủy",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        WIDTH - 24 - 96,
        y,
        96,
        32,
        IDCANCEL,
        body,
    );
    control(
        "BUTTON",
        "Lưu",
        BS_DEFPUSHBUTTON as u32 | WS_TABSTOP,
        WIDTH - 24 - 96 - 8 - 96,
        y,
        96,
        32,
        IDOK,
        body,
    );
    y += 32 + 24;
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: s(WIDTH),
        bottom: s(y),
    };
    unsafe {
        AdjustWindowRectExForDpi(
            &mut frame,
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            0,
            WS_EX_DLGMODALFRAME,
            GetDpiForWindow(hwnd),
        );
        let width = frame.right - frame.left;
        let height = frame.bottom - frame.top;
        let x = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
        let top = (GetSystemMetrics(SM_CYSCREEN) - height) / 3;
        SetWindowPos(hwnd, null_mut(), x, top, width, height, SWP_NOZORDER);
        SetFocus(combo);
    }
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.hwnd = hwnd;
        state.combo = combo;
        state.startup = startup;
        state.drives = drives;
        state.fonts = vec![body, heading];
    });
}

fn save(hwnd: HWND) {
    let (owner, combo, startup, drives) = STATE.with(|state| {
        let state = state.borrow();
        (
            state.owner,
            state.combo,
            state.startup,
            state.drives.clone(),
        )
    });
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, 0, 0) };
    let mut buffer = [0u16; 64];
    let length = unsafe {
        SendMessageW(
            combo,
            CB_GETLBTEXT,
            index as usize,
            buffer.as_mut_ptr() as LPARAM,
        )
    };
    let hotkey = String::from_utf16_lossy(&buffer[..length.max(0) as usize]);
    let excluded: String = drives
        .iter()
        .filter(
            |(_, check)| unsafe { SendMessageW(*check, BM_GETCHECK, 0, 0) } != BST_CHECKED as isize,
        )
        .map(|(letter, _)| *letter)
        .collect();
    let mut settings = Settings::load();
    if crate::launcher::Hotkey::parse(&hotkey).is_some() {
        settings.hotkey = hotkey;
    }
    settings.excluded = excluded;
    let enabled = unsafe { SendMessageW(startup, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
    let result = settings
        .save()
        .and_then(|()| settings::set_startup(enabled));
    if let Err(error) = result {
        crate::launcher_window::alert(&format!("Không lưu được cài đặt. {error}"));
        return;
    }
    unsafe {
        PostMessageW(owner, APPLY, 0, 0);
        DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_CREATE => {
            create(hwnd);
            0
        }
        WM_CTLCOLORSTATIC => unsafe {
            SetBkMode(w as HDC, TRANSPARENT as i32);
            SetTextColor(w as HDC, GetSysColor(COLOR_WINDOWTEXT));
            GetSysColorBrush(COLOR_WINDOW) as LRESULT
        },
        WM_COMMAND => {
            match (w & 0xffff) as i32 {
                IDOK => save(hwnd),
                IDCANCEL => unsafe {
                    DestroyWindow(hwnd);
                },
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            STATE.with(|state| {
                let mut state = state.borrow_mut();
                for font in state.fonts.drain(..) {
                    unsafe { DeleteObject(font) };
                }
                *state = State::default();
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, message, w, l) },
    }
}
