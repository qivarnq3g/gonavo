use std::ptr::null_mut;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

pub use crate::icon_art::{ico, pixels};

pub fn hicon(size: u32) -> HICON {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = null_mut();
    let color =
        unsafe { CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    if color.is_null() || bits.is_null() {
        return null_mut();
    }
    let pixels = pixels(size);
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len()) };
    let mask = unsafe { CreateBitmap(size as i32, size as i32, 1, 1, null_mut()) };
    let icon = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    let handle = unsafe { CreateIconIndirect(&icon) };
    unsafe {
        DeleteObject(color);
        DeleteObject(mask);
    }
    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ico_lists_every_size_with_consistent_offsets() {
        let data = ico();
        assert_eq!(&data[..4], &[0, 0, 1, 0]);
        let count = u16::from_le_bytes([data[4], data[5]]) as usize;
        assert_eq!(count, crate::icon_art::ICO_SIZES.len());
        let last = 6 + 16 * (count - 1);
        let length = u32::from_le_bytes(data[last + 8..last + 12].try_into().unwrap());
        let offset = u32::from_le_bytes(data[last + 12..last + 16].try_into().unwrap());
        assert_eq!((offset + length) as usize, data.len());
    }

    #[test]
    fn corners_are_transparent_and_center_is_opaque() {
        for size in crate::icon_art::ICO_SIZES {
            let image = pixels(size);
            let middle = (size / 2 * size + size / 2) as usize * 4;
            assert_eq!(image[3], 0, "corner of {size}px");
            assert_eq!(image[middle + 3], 255, "center of {size}px");
        }
    }

    #[test]
    fn installer_icon_matches_the_generated_artwork() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("installer")
            .join("gonavo.ico");
        if std::env::var_os("GONAVO_WRITE_INSTALLER_ICON").is_some() {
            std::fs::write(&path, ico()).unwrap();
        }
        let stored = std::fs::read(&path).unwrap();
        assert!(
            stored == ico(),
            "installer/gonavo.ico is stale; rerun this test with GONAVO_WRITE_INSTALLER_ICON=1"
        );
    }
}
