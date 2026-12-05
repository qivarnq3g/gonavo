use std::ptr::null_mut;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

fn coverage(size: u32, x: u32, y: u32) -> [f32; 4] {
    let samples = 4;
    let mut sum = [0.0f32; 4];
    for sy in 0..samples {
        for sx in 0..samples {
            let u = (x as f32 + (sx as f32 + 0.5) / samples as f32) / size as f32;
            let v = (y as f32 + (sy as f32 + 0.5) / samples as f32) / size as f32;
            let [r, g, b, a] = shade(u, v);
            sum[0] += r * a;
            sum[1] += g * a;
            sum[2] += b * a;
            sum[3] += a;
        }
    }
    let count = (samples * samples) as f32;
    sum.map(|value| value / count)
}

fn shade(u: f32, v: f32) -> [f32; 4] {
    let inset = 0.06;
    let radius = 0.22;
    let half = 0.5 - inset;
    let dx = ((u - 0.5).abs() - (half - radius)).max(0.0);
    let dy = ((v - 0.5).abs() - (half - radius)).max(0.0);
    if (dx * dx + dy * dy).sqrt() > radius {
        return [0.0; 4];
    }
    let t = ((v - inset) / (1.0 - 2.0 * inset)).clamp(0.0, 1.0);
    let top = [0.28, 0.29, 0.33];
    let bottom = [0.10, 0.10, 0.12];
    let mut color = [0.0; 3];
    for channel in 0..3 {
        color[channel] = top[channel] + (bottom[channel] - top[channel]) * t;
    }
    let (cx, cy, ring, stroke) = (0.45, 0.45, 0.17, 0.07);
    let distance = ((u - cx).powi(2) + (v - cy).powi(2)).sqrt();
    let on_ring = (distance - ring).abs() < stroke / 2.0;
    let diagonal = std::f32::consts::FRAC_1_SQRT_2;
    let (sx, sy) = (cx + ring * diagonal + 0.02, cy + ring * diagonal + 0.02);
    let (ex, ey) = (0.72, 0.72);
    let (lx, ly) = (ex - sx, ey - sy);
    let along = (((u - sx) * lx + (v - sy) * ly) / (lx * lx + ly * ly)).clamp(0.0, 1.0);
    let (px, py) = (sx + lx * along - u, sy + ly * along - v);
    let on_handle = (px * px + py * py).sqrt() < 0.05;
    if on_ring || on_handle {
        color = [0.97, 0.97, 0.98];
    }
    [color[0], color[1], color[2], 1.0]
}

pub fn pixels(size: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let [r, g, b, a] = coverage(size, x, y);
            let unpremultiply = |value: f32| {
                if a > 0.0 {
                    (value / a * 255.0).round().clamp(0.0, 255.0) as u8
                } else {
                    0
                }
            };
            out.extend_from_slice(&[
                unpremultiply(b),
                unpremultiply(g),
                unpremultiply(r),
                (a * 255.0).round() as u8,
            ]);
        }
    }
    out
}

pub fn ico() -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = ICO_SIZES
        .iter()
        .map(|&size| {
            let pixels = pixels(size);
            let mut image = Vec::new();
            image.extend_from_slice(&40u32.to_le_bytes());
            image.extend_from_slice(&(size as i32).to_le_bytes());
            image.extend_from_slice(&(size as i32 * 2).to_le_bytes());
            image.extend_from_slice(&1u16.to_le_bytes());
            image.extend_from_slice(&32u16.to_le_bytes());
            image.extend_from_slice(&[0; 24]);
            for row in (0..size).rev() {
                let start = (row * size * 4) as usize;
                image.extend_from_slice(&pixels[start..start + (size * 4) as usize]);
            }
            let mask_row = size.div_ceil(32) * 4;
            image.extend(std::iter::repeat_n(0u8, (mask_row * size) as usize));
            (size, image)
        })
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, image) in &images {
        let dimension = if *size >= 256 { 0 } else { *size as u8 };
        out.extend_from_slice(&[dimension, dimension, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(image.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += image.len() as u32;
    }
    for (_, image) in images {
        out.extend_from_slice(&image);
    }
    out
}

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
        assert_eq!(count, ICO_SIZES.len());
        let last = 6 + 16 * (count - 1);
        let length = u32::from_le_bytes(data[last + 8..last + 12].try_into().unwrap());
        let offset = u32::from_le_bytes(data[last + 12..last + 16].try_into().unwrap());
        assert_eq!((offset + length) as usize, data.len());
    }

    #[test]
    fn corners_are_transparent_and_center_is_opaque() {
        let image = pixels(32);
        assert_eq!(image[3], 0);
        assert_eq!(image[(16 * 32 + 16) * 4 + 3], 255);
    }
}
