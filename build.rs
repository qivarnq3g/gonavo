use std::env;
use std::fs;
use std::path::PathBuf;

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn pad4(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn push_wide(out: &mut Vec<u8>, text: &str) {
    for unit in text.encode_utf16() {
        push_u16(out, unit);
    }
    push_u16(out, 0);
}

fn node(key: &str, value_len: u16, kind: u16, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    push_u16(&mut out, 0);
    push_u16(&mut out, value_len);
    push_u16(&mut out, kind);
    push_wide(&mut out, key);
    if !value.is_empty() {
        pad4(&mut out);
        out.extend_from_slice(value);
    }
    for child in children {
        pad4(&mut out);
        out.extend_from_slice(child);
    }
    let length = u16::try_from(out.len()).expect("version info node exceeds u16");
    out[0..2].copy_from_slice(&length.to_le_bytes());
    out
}

fn string_entry(key: &str, value: &str) -> Vec<u8> {
    let mut encoded = Vec::new();
    push_wide(&mut encoded, value);
    let words = u16::try_from(encoded.len() / 2).expect("version string exceeds u16");
    node(key, words, 1, &encoded, &[])
}

fn build_version_info(version: &str) -> Vec<u8> {
    let mut nums = version.split('.').map(|part| {
        part.split(['-', '+'])
            .next()
            .and_then(|digits| digits.parse::<u16>().ok())
            .unwrap_or(0)
    });
    let major = nums.next().unwrap_or(0);
    let minor = nums.next().unwrap_or(0);
    let patch = nums.next().unwrap_or(0);
    let dotted = format!("{major}.{minor}.{patch}.0");

    let mut fixed = Vec::with_capacity(52);
    push_u32(&mut fixed, 0xFEEF_04BD);
    push_u32(&mut fixed, 0x0001_0000);
    push_u32(&mut fixed, (u32::from(major) << 16) | u32::from(minor));
    push_u32(&mut fixed, u32::from(patch) << 16);
    push_u32(&mut fixed, (u32::from(major) << 16) | u32::from(minor));
    push_u32(&mut fixed, u32::from(patch) << 16);
    push_u32(&mut fixed, 0x0000_003F);
    push_u32(&mut fixed, 0);
    push_u32(&mut fixed, 0x0004_0004);
    push_u32(&mut fixed, 0x0000_0001);
    push_u32(&mut fixed, 0);
    push_u32(&mut fixed, 0);
    push_u32(&mut fixed, 0);

    let entries = vec![
        string_entry("CompanyName", "qivarnq3g"),
        string_entry(
            "FileDescription",
            "Gonavo NTFS File Indexer and Keyboard Launcher",
        ),
        string_entry("FileVersion", &dotted),
        string_entry("InternalName", "gonavo"),
        string_entry("LegalCopyright", "Copyright (c) 2026 qivarnq3g"),
        string_entry("ProductName", "Gonavo"),
        string_entry("ProductVersion", version),
    ];
    let table = node("040904b0", 0, 1, &[], &entries);
    let string_file_info = node("StringFileInfo", 0, 1, &[], &[table]);

    let mut translation = Vec::with_capacity(4);
    push_u16(&mut translation, 0x0409);
    push_u16(&mut translation, 0x04B0);
    let var = node("Translation", 4, 0, &translation, &[]);
    let var_file_info = node("VarFileInfo", 0, 1, &[], &[var]);

    node(
        "VS_VERSION_INFO",
        fixed.len() as u16,
        0,
        &fixed,
        &[string_file_info, var_file_info],
    )
}

fn build_res(version: &str) -> Vec<u8> {
    let mut out = Vec::new();
    push_u32(&mut out, 0);
    push_u32(&mut out, 32);
    push_u16(&mut out, 0xFFFF);
    push_u16(&mut out, 0x0000);
    push_u16(&mut out, 0xFFFF);
    push_u16(&mut out, 0x0000);
    push_u32(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u32(&mut out, 0);
    push_u32(&mut out, 0);

    let data = build_version_info(version);
    push_u32(&mut out, data.len() as u32);
    push_u32(&mut out, 32);
    push_u16(&mut out, 0xFFFF);
    push_u16(&mut out, 16);
    push_u16(&mut out, 0xFFFF);
    push_u16(&mut out, 1);
    push_u32(&mut out, 0);
    push_u16(&mut out, 0x0030);
    push_u16(&mut out, 0x0409);
    push_u32(&mut out, 0);
    push_u32(&mut out, 0);
    out.extend_from_slice(&data);
    pad4(&mut out);
    out
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
        let res_path = out_dir.join("gonavo-version.res");
        fs::write(&res_path, build_res(&version)).expect("write version resource");
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
