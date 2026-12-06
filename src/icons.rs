use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromIDList, SHCreateItemFromParsingName,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::core::{Interface, PCWSTR};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

pub enum Source {
    Item(Arc<[u8]>),
    Path(OsString),
}

pub struct Request {
    pub key: String,
    pub source: Source,
    pub size: i32,
}

pub struct Image {
    pub key: String,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub fn spawn(hwnd: HWND, message: u32) -> (Sender<Request>, Receiver<Image>) {
    let (requests, incoming) = mpsc::channel::<Request>();
    let (outgoing, images) = mpsc::channel();
    let handle = hwnd as usize;
    thread::spawn(move || {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        for request in incoming {
            let (width, height, pixels) =
                load(&request.source, request.size).unwrap_or((0, 0, Vec::new()));
            let image = Image {
                key: request.key,
                width,
                height,
                pixels,
            };
            if outgoing.send(image).is_err() {
                break;
            }
            unsafe { PostMessageW(handle as HWND, message, 0, 0) };
        }
        if initialized {
            unsafe { CoUninitialize() };
        }
    });
    (requests, images)
}

fn load(source: &Source, size: i32) -> Option<(u32, u32, Vec<u8>)> {
    let item: IShellItem = match source {
        Source::Item(list) => {
            unsafe { SHCreateItemFromIDList(list.as_ptr().cast::<ITEMIDLIST>()) }.ok()?
        }
        Source::Path(path) => {
            let path: Vec<u16> = path.encode_wide().chain([0]).collect();
            unsafe { SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None) }.ok()?
        }
    };
    let factory: IShellItemImageFactory = item.cast().ok()?;
    let bitmap = unsafe {
        factory.GetImage(
            SIZE { cx: size, cy: size },
            SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
        )
    }
    .ok()?;
    let pixels = read(bitmap);
    unsafe {
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
    }
    pixels
}

fn read(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = BITMAP::default();
    let read = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            size_of::<BITMAP>() as i32,
            Some((&mut info as *mut BITMAP).cast()),
        )
    };
    if read == 0 || info.bmWidth <= 0 || info.bmHeight <= 0 {
        return None;
    }
    let (width, height) = (info.bmWidth as u32, info.bmHeight as u32);
    let mut header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let screen = unsafe { GetDC(None) };
    let lines = unsafe {
        GetDIBits(
            screen,
            bitmap,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut header,
            DIB_RGB_COLORS,
        )
    };
    unsafe { ReleaseDC(None, screen) };
    if lines == 0 {
        return None;
    }
    let transparent = pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0);
    let straight = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[0].max(pixel[1]).max(pixel[2]) > pixel[3]);
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if transparent {
            pixel[3] = 255;
        } else if straight {
            let alpha = u32::from(pixel[3]);
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
    }
    Some((width, height, pixels))
}
