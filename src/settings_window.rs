use crate::broker::fixed_drives;
use crate::pipe::wide;
use crate::settings::{self, HOTKEYS, Settings};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows::Win32::Foundation::HWND as WinHwnd;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{BOOL, PCWSTR};
use windows_numerics::Vector2;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, InvalidateRect, PAINTSTRUCT,
};
use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const APPLY: u32 = WM_APP + 4;
const CLASS: &str = "GonavoSettingsWindow";
const STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
const ANIMATION_TIMER: usize = 1;
const WIDTH: f32 = 700.0;
const HEIGHT: f32 = 450.0;
const SIDE_W: f32 = 231.0;
const SIDE_ROW: f32 = 32.0;
const SIDE_TOP: f32 = 74.0;
const TOOL_H: f32 = 52.0;
const ROW_H: f32 = 37.5;
const ICON_ROW_H: f32 = 44.0;
const GROUP_R: f32 = 11.0;
const CONTENT_TOP: f32 = 64.5;
const TOGGLE_MS: f32 = 180.0;
const PAGES: [(&str, u16, u32); 3] = [
    ("Chung", 0xE713, 0x8E8E93),
    ("Tìm kiếm", 0xE721, 0x0A84FF),
    ("Giới thiệu", 0xE946, 0x8E8E93),
];
const FAMILIES: [&str; 4] = ["SF Pro Text", "Inter", "Segoe UI Variable Text", "Segoe UI"];
const ICON_FAMILIES: [&str; 2] = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Switch {
    Startup,
    Drive(char),
    WebSuggestions,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Page(usize),
    Toggle(Switch),
    Hotkey,
}

#[derive(Clone, Copy)]
struct Palette {
    side: D2D1_COLOR_F,
    content: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    text2: D2D1_COLOR_F,
    line: D2D1_COLOR_F,
    group: D2D1_COLOR_F,
    divider: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    off: D2D1_COLOR_F,
    knob_shadow: D2D1_COLOR_F,
    control: D2D1_COLOR_F,
}

struct Fonts {
    factory: IDWriteFactory,
    body: IDWriteTextFormat,
    value: IDWriteTextFormat,
    bold: IDWriteTextFormat,
    small: IDWriteTextFormat,
    title: IDWriteTextFormat,
    hero: IDWriteTextFormat,
    centered: IDWriteTextFormat,
    centered_small: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
}

struct Surface {
    hwnd_target: ID2D1HwndRenderTarget,
    target: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    logo: Option<ID2D1Bitmap>,
}

struct Window {
    hwnd: HWND,
    owner: HWND,
    factory: ID2D1Factory,
    fonts: Fonts,
    surface: Option<Surface>,
    dark: bool,
    page: usize,
    settings: Settings,
    startup: bool,
    drives: Vec<(char, String)>,
    service: Option<bool>,
    hits: Vec<(Hit, D2D_RECT_F)>,
    toggles: HashMap<Switch, Instant>,
}

thread_local! {
    static STATE: RefCell<Option<Window>> = const { RefCell::new(None) };
}

pub fn current() -> HWND {
    STATE.with(|state| {
        state
            .try_borrow()
            .ok()
            .and_then(|state| state.as_ref().map(|window| window.hwnd))
            .unwrap_or(null_mut())
    })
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
    let Ok(window) = Window::new(owner) else {
        crate::launcher_window::alert("Không mở được cửa sổ Cài đặt.");
        return;
    };
    STATE.with(|state| *state.borrow_mut() = Some(window));
    let class = wide(CLASS);
    let instance = unsafe { GetModuleHandleW(null()) };
    let registration = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hIcon: crate::logo::hicon(32),
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    unsafe { RegisterClassW(&registration) };
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            wide("Cài đặt Gonavo").as_ptr(),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WIDTH as i32,
            HEIGHT as i32,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        STATE.with(|state| *state.borrow_mut() = None);
        return;
    }
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

fn with<R>(f: impl FnOnce(&mut Window) -> R) -> Option<R> {
    STATE.with(|state| state.try_borrow_mut().ok()?.as_mut().map(f))
}

fn color(hex: u32, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a: alpha,
    }
}

fn white(alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: alpha,
    }
}

fn black(alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: alpha,
    }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

fn inside(area: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= area.left && x < area.right && y >= area.top && y < area.bottom
}

fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            side: color(0x2B2928, 1.0),
            content: color(0x1D1C1D, 1.0),
            text: white(0.88),
            text2: white(0.55),
            line: white(0.08),
            group: white(0.088),
            divider: black(0.5),
            accent: color(0x0A84FF, 1.0),
            off: white(0.18),
            knob_shadow: black(0.16),
            control: white(0.1),
        }
    } else {
        Palette {
            side: color(0xECEBEC, 1.0),
            content: white(1.0),
            text: black(0.85),
            text2: black(0.5),
            line: black(0.08),
            group: black(0.031),
            divider: black(0.06),
            accent: color(0x007AFF, 1.0),
            off: black(0.1),
            knob_shadow: black(0.16),
            control: black(0.075),
        }
    }
}

fn system_dark() -> bool {
    let mut value = 1u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize").as_ptr(),
            wide("AppsUseLightTheme").as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    status == 0 && value == 0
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

fn pick(collection: &IDWriteFontCollection, names: &[&str]) -> String {
    names
        .iter()
        .find(|name| {
            let name = wide(name);
            let (mut index, mut exists) = (0, BOOL::default());
            unsafe { collection.FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut exists) }
                .is_ok()
                && exists.as_bool()
        })
        .unwrap_or(&names[names.len() - 1])
        .to_string()
}

impl Fonts {
    fn new() -> windows::core::Result<Self> {
        let factory: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
        let mut collection: Option<IDWriteFontCollection> = None;
        unsafe { factory.GetSystemFontCollection(&mut collection, false) }?;
        let collection = collection.ok_or_else(windows::core::Error::empty)?;
        let text = pick(&collection, &FAMILIES);
        let display = pick(
            &collection,
            &["SF Pro Display", "SF Pro Text", "Inter", "Segoe UI"],
        );
        let icons = pick(&collection, &ICON_FAMILIES);
        let regular = if text == "SF Pro Text" {
            DWRITE_FONT_WEIGHT_NORMAL
        } else {
            DWRITE_FONT_WEIGHT_MEDIUM
        };
        let make = |family: &str,
                    size: f32,
                    weight: DWRITE_FONT_WEIGHT,
                    align: DWRITE_TEXT_ALIGNMENT,
                    wrap: bool|
         -> windows::core::Result<IDWriteTextFormat> {
            let family = wide(family);
            let format = unsafe {
                factory.CreateTextFormat(
                    PCWSTR(family.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    windows::core::w!("vi-VN"),
                )
            }?;
            unsafe {
                format.SetTextAlignment(align)?;
                if wrap {
                    format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                    format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
                } else {
                    format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                }
            }
            Ok(format)
        };
        let lead = DWRITE_TEXT_ALIGNMENT_LEADING;
        let center = DWRITE_TEXT_ALIGNMENT_CENTER;
        Ok(Self {
            body: make(&text, 13.0, regular, lead, false)?,
            value: make(&text, 13.0, regular, DWRITE_TEXT_ALIGNMENT_TRAILING, false)?,
            bold: make(&text, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, false)?,
            small: make(&text, 11.0, regular, lead, true)?,
            title: make(&display, 15.0, DWRITE_FONT_WEIGHT_BOLD, lead, false)?,
            hero: make(&display, 22.0, DWRITE_FONT_WEIGHT_BOLD, center, false)?,
            centered: make(&text, 13.0, regular, center, false)?,
            centered_small: make(&text, 11.0, regular, center, true)?,
            glyph: make(&icons, 12.0, DWRITE_FONT_WEIGHT_NORMAL, center, false)?,
            factory,
        })
    }

    fn width(&self, text: &str, format: &IDWriteTextFormat) -> f32 {
        let text: Vec<u16> = text.encode_utf16().collect();
        unsafe { self.factory.CreateTextLayout(&text, format, 2000.0, 100.0) }
            .and_then(|layout| {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                unsafe { layout.GetMetrics(&mut metrics) }.map(|()| metrics)
            })
            .map_or(0.0, |metrics| metrics.widthIncludingTrailingWhitespace)
    }
}

impl Window {
    fn new(owner: HWND) -> windows::core::Result<Self> {
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?;
        let mask = fixed_drives();
        let drives = (0..26u8)
            .filter(|index| mask & (1 << index) != 0)
            .map(|index| {
                let letter = (b'A' + index) as char;
                (letter, drive_label(letter))
            })
            .collect();
        Ok(Self {
            hwnd: null_mut(),
            owner,
            factory,
            fonts: Fonts::new()?,
            surface: None,
            dark: system_dark(),
            page: 0,
            settings: Settings::load(),
            startup: settings::startup_enabled(),
            drives,
            service: crate::service::running(),
            hits: Vec::new(),
            toggles: HashMap::new(),
        })
    }

    fn create(&mut self, hwnd: HWND) {
        self.hwnd = hwnd;
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let scale = dpi as f32 / 96.0;
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: (WIDTH * scale).round() as i32,
            bottom: (HEIGHT * scale).round() as i32,
        };
        unsafe {
            AdjustWindowRectExForDpi(&mut frame, STYLE, 0, 0, dpi);
            let width = frame.right - frame.left;
            let height = frame.bottom - frame.top;
            let x = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
            let y = (GetSystemMetrics(SM_CYSCREEN) - height) / 3;
            SetWindowPos(hwnd, null_mut(), x, y, width, height, SWP_NOZORDER);
        }
        self.frame();
    }

    fn frame(&self) {
        let dark: i32 = self.dark.into();
        let round: u32 = 2;
        let caption = if self.dark { 0x001D1C1Du32 } else { 0x00FFFFFF };
        unsafe {
            DwmSetWindowAttribute(self.hwnd, 20, (&dark as *const i32).cast(), 4);
            DwmSetWindowAttribute(self.hwnd, 33, (&round as *const u32).cast(), 4);
            DwmSetWindowAttribute(self.hwnd, 35, (&caption as *const u32).cast(), 4);
        }
    }

    fn surface(&mut self) -> Option<&Surface> {
        if self.surface.is_none() {
            let mut client = RECT::default();
            unsafe { GetClientRect(self.hwnd, &mut client) };
            let hwnd_target = unsafe {
                self.factory.CreateHwndRenderTarget(
                    &D2D1_RENDER_TARGET_PROPERTIES::default(),
                    &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd: WinHwnd(self.hwnd as *mut c_void),
                        pixelSize: D2D_SIZE_U {
                            width: client.right as u32,
                            height: client.bottom as u32,
                        },
                        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                    },
                )
            }
            .ok()?;
            let dpi = unsafe { GetDpiForWindow(self.hwnd) } as f32;
            unsafe { hwnd_target.SetDpi(dpi, dpi) };
            let target: ID2D1RenderTarget = windows::core::Interface::cast(&hwnd_target).ok()?;
            let brush = unsafe { target.CreateSolidColorBrush(&white(1.0), None) }.ok()?;
            let size = (34.0 * dpi / 96.0).round() as u32;
            let pixels = premultiplied(crate::logo::pixels(size));
            let logo = unsafe {
                target.CreateBitmap(
                    D2D_SIZE_U {
                        width: size,
                        height: size,
                    },
                    Some(pixels.as_ptr().cast()),
                    size * 4,
                    &D2D1_BITMAP_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        dpiX: dpi,
                        dpiY: dpi,
                    },
                )
            }
            .ok();
            self.surface = Some(Surface {
                hwnd_target,
                target,
                brush,
                logo,
            });
        }
        self.surface.as_ref()
    }

    fn paint(&mut self) {
        let pal = palette(self.dark);
        let Some(surface) = self.surface() else {
            return;
        };
        let target = surface.target.clone();
        let brush = surface.brush.clone();
        let logo = surface.logo.clone();
        let painter = Painter {
            target: &target,
            brush: &brush,
            fonts: &self.fonts,
        };
        let mut hits = Vec::new();
        unsafe {
            target.BeginDraw();
            target.Clear(Some(&pal.content));
        }
        painter.fill(rect(0.0, 0.0, SIDE_W, HEIGHT), pal.side);
        painter.fill(rect(SIDE_W - 0.5, 0.0, SIDE_W, HEIGHT), pal.divider);
        self.sidebar(&painter, &pal, logo.as_ref(), &mut hits);
        let x0 = SIDE_W + 21.0;
        let x1 = WIDTH - 20.5;
        painter.text(
            PAGES[self.page].0,
            &self.fonts.title,
            rect(x0, 0.0, x1, TOOL_H),
            pal.text,
        );
        match self.page {
            0 => self.general(&painter, &pal, x0, x1, &mut hits),
            1 => self.search(&painter, &pal, x0, x1, &mut hits),
            _ => self.about(&painter, &pal, logo.as_ref(), x0, x1),
        }
        let result = unsafe { target.EndDraw(None, None) };
        if result.is_err() {
            self.surface = None;
        }
        self.hits = hits;
        let animating = self
            .toggles
            .values()
            .any(|start| start.elapsed().as_secs_f32() * 1000.0 < TOGGLE_MS);
        if !animating {
            self.toggles.clear();
            unsafe { KillTimer(self.hwnd, ANIMATION_TIMER) };
        }
    }

    fn sidebar(
        &self,
        painter: &Painter,
        pal: &Palette,
        logo: Option<&ID2D1Bitmap>,
        hits: &mut Vec<(Hit, D2D_RECT_F)>,
    ) {
        let top = 16.0;
        if let Some(logo) = logo {
            painter.bitmap(logo, rect(14.0, top, 48.0, top + 34.0));
        }
        painter.text(
            "Gonavo",
            &self.fonts.bold,
            rect(56.0, top, SIDE_W - 12.0, top + 18.0),
            pal.text,
        );
        painter.text(
            &format!("Phiên bản {}", env!("CARGO_PKG_VERSION")),
            &self.fonts.body,
            rect(56.0, top + 17.0, SIDE_W - 12.0, top + 34.0),
            pal.text2,
        );
        let mut y = SIDE_TOP;
        for (index, (name, glyph, tint)) in PAGES.iter().enumerate() {
            let area = rect(10.0, y, SIDE_W - 10.0, y + SIDE_ROW);
            let selected = index == self.page;
            if selected {
                painter.round(area, 8.0, pal.accent);
            }
            let tile_top = y + (SIDE_ROW - 20.0) / 2.0;
            painter.tile(rect(14.0, tile_top, 34.0, tile_top + 20.0), *glyph, *tint);
            painter.text(
                name,
                &self.fonts.body,
                rect(42.0, y, SIDE_W - 14.0, y + SIDE_ROW),
                if selected { white(1.0) } else { pal.text },
            );
            hits.push((Hit::Page(index), area));
            y += SIDE_ROW;
        }
    }

    fn group(
        &self,
        painter: &Painter,
        pal: &Palette,
        x0: f32,
        x1: f32,
        y: f32,
        heights: &[f32],
    ) -> f32 {
        let total: f32 = heights.iter().sum();
        painter.round(rect(x0, y, x1, y + total), GROUP_R, pal.group);
        let mut line = y;
        for height in &heights[..heights.len().saturating_sub(1)] {
            line += height;
            painter.fill(rect(x0 + 10.0, line - 0.5, x1 - 10.0, line + 0.5), pal.line);
        }
        y + total
    }

    fn heading(
        &self,
        painter: &Painter,
        pal: &Palette,
        title: &str,
        note: &str,
        x0: f32,
        x1: f32,
        y: f32,
    ) -> f32 {
        painter.text(
            title,
            &self.fonts.bold,
            rect(x0 + 10.0, y, x1 - 10.0, y + 18.0),
            pal.text,
        );
        let mut y = y + 20.0;
        if !note.is_empty() {
            painter.text(
                note,
                &self.fonts.small,
                rect(x0 + 10.0, y, x1 - 10.0, y + 30.0),
                pal.text2,
            );
            y += 18.0;
        }
        y + 6.0
    }

    fn general(
        &self,
        painter: &Painter,
        pal: &Palette,
        x0: f32,
        x1: f32,
        hits: &mut Vec<(Hit, D2D_RECT_F)>,
    ) {
        let mut y = CONTENT_TOP;
        let bottom = self.group(painter, pal, x0, x1, y, &[ROW_H, ROW_H]);
        let row = rect(x0, y, x1, y + ROW_H);
        painter.text(
            "Phím tắt mở Gonavo",
            &self.fonts.body,
            rect(x0 + 10.0, row.top, x1 - 160.0, row.bottom),
            pal.text,
        );
        let area = self.popup(painter, pal, row, &self.settings.hotkey);
        hits.push((Hit::Hotkey, area));
        y += ROW_H;
        let row = rect(x0, y, x1, y + ROW_H);
        painter.text(
            "Mở Gonavo khi đăng nhập Windows",
            &self.fonts.body,
            rect(x0 + 10.0, row.top, x1 - 60.0, row.bottom),
            pal.text,
        );
        let area = self.toggle(painter, pal, row, Switch::Startup, self.startup);
        hits.push((Hit::Toggle(Switch::Startup), area));
        painter.text(
            "Nhấn phím tắt ở bất kỳ đâu để mở ô tìm kiếm. Trong ô tìm, Ctrl+1 đến Ctrl+4 chuyển giữa Ứng dụng, Tệp, Thao tác và Bộ nhớ tạm.",
            &self.fonts.small,
            rect(x0 + 10.0, bottom + 8.0, x1 - 10.0, bottom + 40.0),
            pal.text2,
        );
    }

    fn search(
        &self,
        painter: &Painter,
        pal: &Palette,
        x0: f32,
        x1: f32,
        hits: &mut Vec<(Hit, D2D_RECT_F)>,
    ) {
        let mut y = self.heading(
            painter,
            pal,
            "Ổ đĩa",
            "Gonavo chỉ tìm tệp trên các ổ được bật.",
            x0,
            x1,
            CONTENT_TOP - 6.0,
        );
        if self.drives.is_empty() {
            let bottom = self.group(painter, pal, x0, x1, y, &[ROW_H]);
            painter.text(
                "Không tìm thấy ổ NTFS cố định nào.",
                &self.fonts.body,
                rect(x0 + 10.0, y, x1 - 10.0, bottom),
                pal.text2,
            );
            y = bottom;
        } else {
            let heights = vec![ICON_ROW_H; self.drives.len()];
            let bottom = self.group(painter, pal, x0, x1, y, &heights);
            for (letter, label) in &self.drives {
                let row = rect(x0, y, x1, y + ICON_ROW_H);
                let middle = (row.top + row.bottom) / 2.0;
                painter.tile(
                    rect(x0 + 10.0, middle - 11.0, x0 + 32.0, middle + 11.0),
                    0xEDA2,
                    0x8E8E93,
                );
                painter.text(
                    label,
                    &self.fonts.body,
                    rect(x0 + 42.0, row.top, x1 - 60.0, row.bottom),
                    pal.text,
                );
                let switch = Switch::Drive(*letter);
                let on = !self.settings.excluded.contains(*letter);
                let area = self.toggle(painter, pal, row, switch, on);
                hits.push((Hit::Toggle(switch), area));
                y += ICON_ROW_H;
            }
            y = bottom;
        }
        y = self.heading(
            painter,
            pal,
            "Tìm kiếm trên web",
            "Gợi ý cụm từ tìm kiếm từ Google khi gõ trong ô tìm.",
            x0,
            x1,
            y + 18.0,
        );
        let bottom = self.group(painter, pal, x0, x1, y, &[ICON_ROW_H]);
        let row = rect(x0, y, x1, bottom);
        let middle = (row.top + row.bottom) / 2.0;
        painter.tile(
            rect(x0 + 10.0, middle - 11.0, x0 + 32.0, middle + 11.0),
            0xE774,
            0x0A84FF,
        );
        painter.text(
            "Gợi ý tìm kiếm trên web",
            &self.fonts.body,
            rect(x0 + 42.0, row.top, x1 - 60.0, row.bottom),
            pal.text,
        );
        let area = self.toggle(
            painter,
            pal,
            row,
            Switch::WebSuggestions,
            self.settings.web_suggestions,
        );
        hits.push((Hit::Toggle(Switch::WebSuggestions), area));
        y = bottom;
        y = self.heading(painter, pal, "Dịch vụ lập chỉ mục", "", x0, x1, y + 18.0);
        let (status, dot, note) = match self.service {
            Some(true) => ("Đang chạy", 0x34C759, ""),
            Some(false) => (
                "Đang dừng",
                0xFF9500,
                "Dịch vụ đang dừng nên chưa tìm được tệp. Mở Services và khởi động dịch vụ Gonavo.",
            ),
            None => (
                "Chưa cài",
                0xFF3B30,
                "Mở PowerShell bằng quyền quản trị rồi chạy gonavo install để cài dịch vụ lập chỉ mục.",
            ),
        };
        let bottom = self.group(painter, pal, x0, x1, y, &[ROW_H]);
        painter.text(
            "Trạng thái",
            &self.fonts.body,
            rect(x0 + 10.0, y, x1 - 160.0, bottom),
            pal.text,
        );
        let width = self.fonts.width(status, &self.fonts.value);
        painter.text(
            status,
            &self.fonts.value,
            rect(x1 - 200.0, y, x1 - 12.0, bottom),
            pal.text2,
        );
        painter.circle(
            x1 - 12.0 - width - 10.0,
            (y + bottom) / 2.0,
            4.0,
            color(dot, 1.0),
        );
        if !note.is_empty() {
            painter.text(
                note,
                &self.fonts.small,
                rect(x0 + 10.0, bottom + 8.0, x1 - 10.0, bottom + 40.0),
                pal.text2,
            );
        }
    }

    fn about(
        &self,
        painter: &Painter,
        pal: &Palette,
        logo: Option<&ID2D1Bitmap>,
        x0: f32,
        x1: f32,
    ) {
        let middle = (x0 + x1) / 2.0;
        let top = 92.0;
        if let Some(logo) = logo {
            painter.bitmap(logo, rect(middle - 40.0, top, middle + 40.0, top + 80.0));
        }
        painter.text(
            "Gonavo",
            &self.fonts.hero,
            rect(x0, top + 92.0, x1, top + 122.0),
            pal.text,
        );
        painter.text(
            &format!("Phiên bản {}", env!("CARGO_PKG_VERSION")),
            &self.fonts.centered,
            rect(x0, top + 122.0, x1, top + 142.0),
            pal.text2,
        );
        painter.text(
            "Tìm ứng dụng, tệp và thao tác hệ thống ngay từ bàn phím. Kết quả hiện ngay khi gõ.",
            &self.fonts.centered_small,
            rect(middle - 170.0, top + 160.0, middle + 170.0, top + 200.0),
            pal.text2,
        );
    }

    fn toggle(
        &self,
        painter: &Painter,
        pal: &Palette,
        row: D2D_RECT_F,
        key: Switch,
        on: bool,
    ) -> D2D_RECT_F {
        let (width, height) = (36.0, 16.0);
        let x = row.right - 10.0 - width;
        let y = (row.top + row.bottom) / 2.0 - height / 2.0;
        let t = self.toggles.get(&key).map_or(1.0, |start| {
            (start.elapsed().as_secs_f32() * 1000.0 / TOGGLE_MS).min(1.0)
        });
        let t = 1.0 - (1.0 - t) * (1.0 - t);
        let position = if on { t } else { 1.0 - t };
        let mix = |a: f32, b: f32| a + (b - a) * position;
        let track = D2D1_COLOR_F {
            r: mix(pal.off.r, pal.accent.r),
            g: mix(pal.off.g, pal.accent.g),
            b: mix(pal.off.b, pal.accent.b),
            a: mix(pal.off.a, pal.accent.a),
        };
        painter.round(rect(x, y, x + width, y + height), height / 2.0, track);
        let knob = 20.0;
        let kx = x + 2.0 + position * (width - 4.0 - knob);
        let radius = (height - 4.0) / 2.0;
        painter.round(
            rect(kx, y + 2.6, kx + knob, y + height - 1.4),
            radius,
            pal.knob_shadow,
        );
        painter.round(
            rect(kx, y + 2.0, kx + knob, y + height - 2.0),
            radius,
            white(1.0),
        );
        rect(x - 6.0, row.top, row.right, row.bottom)
    }

    fn popup(&self, painter: &Painter, pal: &Palette, row: D2D_RECT_F, value: &str) -> D2D_RECT_F {
        let middle = (row.top + row.bottom) / 2.0;
        let cx = row.right - 13.5 - 9.75;
        painter.circle(cx, middle, 9.75, pal.control);
        painter.chevrons(cx, middle, pal.text);
        let width = self.fonts.width(value, &self.fonts.value);
        let right = cx - 9.75 - 13.0 + 2.0;
        painter.text(
            value,
            &self.fonts.value,
            rect(right - width - 4.0, row.top, right, row.bottom),
            pal.text,
        );
        rect(right - width - 10.0, row.top, row.right - 8.0, row.bottom)
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let scale = unsafe { GetDpiForWindow(self.hwnd) } as f32 / 96.0;
        let (x, y) = (x as f32 / scale, y as f32 / scale);
        self.hits
            .iter()
            .find(|(_, area)| inside(area, x, y))
            .map(|(hit, _)| *hit)
    }

    fn popup_anchor(&self) -> Option<D2D_RECT_F> {
        self.hits
            .iter()
            .find(|(hit, _)| *hit == Hit::Hotkey)
            .map(|(_, area)| *area)
    }

    fn invalidate(&self) {
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    fn animate(&mut self, key: Switch) {
        self.toggles.insert(key, Instant::now());
        unsafe { SetTimer(self.hwnd, ANIMATION_TIMER, 15, None) };
        self.invalidate();
    }
}

fn premultiplied(mut pixels: Vec<u8>) -> Vec<u8> {
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = pixel[3] as u32;
        for channel in &mut pixel[..3] {
            *channel = ((*channel as u32 * alpha + 127) / 255) as u8;
        }
    }
    pixels
}

struct Painter<'a> {
    target: &'a ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    fonts: &'a Fonts,
}

impl Painter<'_> {
    fn set(&self, color: D2D1_COLOR_F) {
        unsafe { self.brush.SetColor(&color) };
    }

    fn fill(&self, area: D2D_RECT_F, color: D2D1_COLOR_F) {
        self.set(color);
        unsafe { self.target.FillRectangle(&area, self.brush) };
    }

    fn round(&self, area: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        self.set(color);
        unsafe {
            self.target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: area,
                    radiusX: radius,
                    radiusY: radius,
                },
                self.brush,
            )
        };
    }

    fn circle(&self, x: f32, y: f32, radius: f32, color: D2D1_COLOR_F) {
        self.set(color);
        unsafe {
            self.target.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: x, Y: y },
                    radiusX: radius,
                    radiusY: radius,
                },
                self.brush,
            )
        };
    }

    fn line(&self, from: (f32, f32), to: (f32, f32), width: f32) {
        unsafe {
            self.target.DrawLine(
                Vector2 {
                    X: from.0,
                    Y: from.1,
                },
                Vector2 { X: to.0, Y: to.1 },
                self.brush,
                width,
                None,
            )
        };
    }

    fn chevrons(&self, x: f32, y: f32, color: D2D1_COLOR_F) {
        self.set(color);
        self.line((x - 3.0, y - 1.8), (x, y - 4.6), 1.25);
        self.line((x, y - 4.6), (x + 3.0, y - 1.8), 1.25);
        self.line((x - 3.0, y + 1.8), (x, y + 4.6), 1.25);
        self.line((x, y + 4.6), (x + 3.0, y + 1.8), 1.25);
    }

    fn text(&self, text: &str, format: &IDWriteTextFormat, area: D2D_RECT_F, color: D2D1_COLOR_F) {
        self.set(color);
        let text: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.target.DrawText(
                &text,
                format,
                &area,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        };
    }

    fn tile(&self, area: D2D_RECT_F, glyph: u16, tint: u32) {
        let width = area.right - area.left;
        let base = color(tint, 1.0);
        let top = D2D1_COLOR_F {
            r: (base.r * 1.08 + 0.05).min(1.0),
            g: (base.g * 1.08 + 0.05).min(1.0),
            b: (base.b * 1.08 + 0.05).min(1.0),
            a: 1.0,
        };
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: top,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: base,
            },
        ];
        let rounded = D2D1_ROUNDED_RECT {
            rect: area,
            radiusX: width * 0.24,
            radiusY: width * 0.24,
        };
        let gradient = unsafe {
            self.target
                .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
        }
        .and_then(|collection| unsafe {
            self.target.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 {
                        X: 0.0,
                        Y: area.top,
                    },
                    endPoint: Vector2 {
                        X: 0.0,
                        Y: area.bottom,
                    },
                },
                None,
                &collection,
            )
        });
        match gradient {
            Ok(gradient) => unsafe { self.target.FillRoundedRectangle(&rounded, &gradient) },
            Err(_) => self.round(area, width * 0.24, base),
        }
        let symbol = String::from_utf16_lossy(&[glyph]);
        self.text(&symbol, &self.fonts.glyph, area, white(1.0));
    }

    fn bitmap(&self, bitmap: &ID2D1Bitmap, area: D2D_RECT_F) {
        unsafe {
            self.target.DrawBitmap(
                bitmap,
                Some(&area),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            )
        };
    }
}

fn commit(settings: &Settings, owner: HWND) -> bool {
    match settings.save() {
        Ok(()) => {
            unsafe { PostMessageW(owner, APPLY, 0, 0) };
            true
        }
        Err(error) => {
            crate::launcher_window::alert(&format!("Không lưu được cài đặt. {error}"));
            false
        }
    }
}

fn click(hwnd: HWND, x: i32, y: i32) {
    let Some(hit) = with(|window| window.hit(x, y)).flatten() else {
        return;
    };
    match hit {
        Hit::Page(page) => {
            with(|window| {
                window.page = page;
                if page == 1 {
                    window.service = crate::service::running();
                }
                window.invalidate();
            });
        }
        Hit::Toggle(Switch::Startup) => {
            let Some(enabled) = with(|window| !window.startup) else {
                return;
            };
            match settings::set_startup(enabled) {
                Ok(()) => {
                    with(|window| {
                        window.startup = enabled;
                        window.animate(Switch::Startup);
                    });
                }
                Err(error) => crate::launcher_window::alert(&format!(
                    "Không đổi được chế độ mở khi đăng nhập. {error}"
                )),
            }
        }
        Hit::Toggle(Switch::Drive(letter)) => {
            let Some((mut settings, owner)) =
                with(|window| (window.settings.clone(), window.owner))
            else {
                return;
            };
            if settings.excluded.contains(letter) {
                settings.excluded.retain(|existing| existing != letter);
            } else {
                settings.excluded.push(letter);
            }
            if commit(&settings, owner) {
                with(|window| {
                    window.settings = settings;
                    window.animate(Switch::Drive(letter));
                });
            }
        }
        Hit::Toggle(Switch::WebSuggestions) => {
            let Some((mut settings, owner)) =
                with(|window| (window.settings.clone(), window.owner))
            else {
                return;
            };
            settings.web_suggestions = !settings.web_suggestions;
            if commit(&settings, owner) {
                with(|window| {
                    window.settings = settings;
                    window.animate(Switch::WebSuggestions);
                });
            }
        }
        Hit::Hotkey => choose_hotkey(hwnd),
    }
}

fn choose_hotkey(hwnd: HWND) {
    let Some((anchor, current, scale)) = with(|window| {
        (
            window.popup_anchor(),
            window.settings.hotkey.clone(),
            unsafe { GetDpiForWindow(window.hwnd) } as f32 / 96.0,
        )
    }) else {
        return;
    };
    let Some(anchor) = anchor else { return };
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return;
    }
    let mut options: Vec<String> = HOTKEYS.iter().map(|label| label.to_string()).collect();
    if !options.contains(&current) {
        options.push(current.clone());
    }
    for (index, label) in options.iter().enumerate() {
        let flags = if *label == current {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        unsafe { AppendMenuW(menu, MF_STRING | flags, index + 1, wide(label).as_ptr()) };
    }
    let mut point = POINT {
        x: (anchor.right * scale) as i32,
        y: (anchor.bottom * scale) as i32,
    };
    unsafe { ClientToScreen(hwnd, &mut point) };
    let chosen = unsafe {
        TrackPopupMenuEx(
            menu,
            TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_TOPALIGN | TPM_NONOTIFY,
            point.x,
            point.y,
            hwnd,
            null(),
        )
    };
    unsafe { DestroyMenu(menu) };
    let Some(label) = (chosen as usize)
        .checked_sub(1)
        .and_then(|index| options.get(index))
    else {
        return;
    };
    if *label == current || crate::launcher::Hotkey::parse(label).is_none() {
        return;
    }
    let Some((mut settings, owner)) = with(|window| (window.settings.clone(), window.owner)) else {
        return;
    };
    settings.hotkey = label.clone();
    if commit(&settings, owner) {
        with(|window| {
            window.settings = settings;
            window.invalidate();
        });
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_CREATE => {
            with(|window| window.create(hwnd));
            0
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            unsafe { BeginPaint(hwnd, &mut paint) };
            with(|window| window.paint());
            unsafe { EndPaint(hwnd, &paint) };
            0
        }
        WM_ERASEBKGND => 1,
        WM_TIMER if w == ANIMATION_TIMER => {
            with(|window| window.invalidate());
            0
        }
        WM_LBUTTONUP => {
            let x = (l & 0xffff) as i16 as i32;
            let y = ((l >> 16) & 0xffff) as i16 as i32;
            click(hwnd, x, y);
            0
        }
        WM_ACTIVATE => {
            with(|window| {
                window.service = crate::service::running();
                window.invalidate();
            });
            0
        }
        WM_DPICHANGED => {
            let suggested = unsafe { &*(l as *const RECT) };
            unsafe {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            with(|window| window.surface = None);
            0
        }
        WM_SIZE => {
            with(|window| {
                if let Some(surface) = &window.surface {
                    let width = (l & 0xffff) as u32;
                    let height = ((l >> 16) & 0xffff) as u32;
                    let _ = unsafe { surface.hwnd_target.Resize(&D2D_SIZE_U { width, height }) };
                }
            });
            0
        }
        WM_SETTINGCHANGE => {
            with(|window| {
                let dark = system_dark();
                if dark != window.dark {
                    window.dark = dark;
                    window.frame();
                    window.invalidate();
                }
            });
            0
        }
        WM_KEYDOWN if w == VK_ESCAPE as usize => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_COMMAND if (w & 0xffff) as i32 == IDCANCEL => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_CLOSE => {
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            STATE.with(|state| {
                if let Ok(mut state) = state.try_borrow_mut() {
                    *state = None;
                }
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, message, w, l) },
    }
}
