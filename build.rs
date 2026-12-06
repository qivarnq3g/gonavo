use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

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

fn pixels(size: u32) -> Vec<u8> {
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

fn build_ico() -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = ICO_SIZES
        .iter()
        .map(|&size| {
            let px = pixels(size);
            let mut image = Vec::new();
            image.extend_from_slice(&40u32.to_le_bytes());
            image.extend_from_slice(&(size as i32).to_le_bytes());
            image.extend_from_slice(&(size as i32 * 2).to_le_bytes());
            image.extend_from_slice(&1u16.to_le_bytes());
            image.extend_from_slice(&32u16.to_le_bytes());
            image.extend_from_slice(&[0; 24]);
            for row in (0..size).rev() {
                let start = (row * size * 4) as usize;
                image.extend_from_slice(&px[start..start + (size * 4) as usize]);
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

fn find_rc() -> Option<PathBuf> {
    if let Ok(path) = env::var("RC") {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits = [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ];
    let mut found = Vec::new();
    for root in kits {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join("x64").join("rc.exe");
            if candidate.is_file() {
                found.push(candidate);
            }
        }
    }
    found.sort();
    found.pop()
}

fn rc_text(version: &str, version_csv: &str, description: &str, original: &str) -> String {
    format!(
        "1 ICON \"gonavo.ico\"\n\
         1 VERSIONINFO\n\
         FILEVERSION {version_csv}\n\
         PRODUCTVERSION {version_csv}\n\
         FILEFLAGSMASK 0x3fL\n\
         FILEFLAGS 0x0L\n\
         FILEOS 0x40004L\n\
         FILETYPE 0x1L\n\
         FILESUBTYPE 0x0L\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"040904B0\"\n\
             BEGIN\n\
               VALUE \"CompanyName\", \"Hoàng Việt Quang (qivarnq3g)\"\n\
               VALUE \"FileDescription\", \"{description}\"\n\
               VALUE \"FileVersion\", \"{version}\"\n\
               VALUE \"InternalName\", \"gonavo\"\n\
               VALUE \"LegalCopyright\", \"Copyright (c) 2026 Hoàng Việt Quang (qivarnq3g)\"\n\
               VALUE \"OriginalFilename\", \"{original}\"\n\
               VALUE \"ProductName\", \"Gonavo\"\n\
               VALUE \"ProductVersion\", \"{version}\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x0409, 1200\n\
           END\n\
         END\n"
    )
}

fn compile_resource(rc_exe: &Path, out_dir: &Path, bin: &str, content: &str) {
    let rc_path = out_dir.join(format!("{bin}.rc"));
    let res_path = out_dir.join(format!("{bin}.res"));
    let mut utf16 = Vec::with_capacity(2 + content.len() * 2);
    utf16.extend_from_slice(&[0xFF, 0xFE]);
    for unit in content.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(&rc_path, utf16).expect("write rc file");
    let status = Command::new(rc_exe)
        .current_dir(out_dir)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .expect("run rc.exe");
    assert!(status.success(), "rc.exe failed for {bin}");
    println!("cargo:rustc-link-arg-bin={bin}={}", res_path.display());
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = out_dir.join("gonavo.ico");
    fs::write(&ico_path, build_ico()).expect("write gonavo.ico");
    let Some(rc_exe) = find_rc() else {
        println!("cargo:warning=rc.exe not found; skipping Windows icon and version resource");
        return;
    };
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let mut parts = version
        .split(['.', '-'])
        .filter_map(|p| p.parse::<u16>().ok());
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let version_csv = format!("{major},{minor},{patch},0");
    compile_resource(
        &rc_exe,
        &out_dir,
        "gonavo-launcher",
        &rc_text(
            &version,
            &version_csv,
            "Gonavo Instant Launcher",
            "Gonavo.exe",
        ),
    );
    compile_resource(
        &rc_exe,
        &out_dir,
        "gonavo",
        &rc_text(
            &version,
            &version_csv,
            "Gonavo NTFS Indexing Service & CLI",
            "gonavo.exe",
        ),
    );
}
