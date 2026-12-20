//! Embeds `assets/icon/live-earth-signals.ico` into the Windows executable so
//! Explorer, the taskbar, and shortcuts show the app icon.
//!
//! No resource compiler is needed: this writes the compiled `.res` container
//! directly (one RT_ICON per image plus one RT_GROUP_ICON directory) and hands
//! it to the MSVC linker, which accepts `.res` inputs natively. Other targets
//! skip it; the window icon is set at runtime in `main.rs` on every platform.

use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const LANG_NEUTRAL: u16 = 0;

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let ico_path = manifest.join("../../assets/icon/live-earth-signals.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }

    let ico =
        std::fs::read(&ico_path).unwrap_or_else(|e| panic!("read {}: {e}", ico_path.display()));
    let res = ico_to_res(&ico).unwrap_or_else(|e| panic!("{}: {e}", ico_path.display()));

    let out =
        PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets it")).join("app-icon.res");
    std::fs::write(&out, res).unwrap_or_else(|e| panic!("write {}: {e}", out.display()));
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| "truncated icon".to_string())
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "truncated icon".to_string())
}

/// Converts an `.ico` file into a `.res` file holding icon resources 1..=n and
/// group icon 1.
fn ico_to_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    if u16_at(ico, 0)? != 0 || u16_at(ico, 2)? != 1 {
        return Err("not an .ico file".into());
    }
    let count = u16_at(ico, 4)?;
    if count == 0 {
        return Err("icon has no images".into());
    }

    let mut res = Vec::new();
    // A .res file opens with an empty 32-byte entry that marks the format.
    push_entry(&mut res, 0, 0, 0, &[]);

    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes()); // reserved
    group.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    group.extend_from_slice(&count.to_le_bytes());

    for i in 0..count {
        let e = 6 + 16 * usize::from(i);
        let header = ico.get(e..e + 8).ok_or("truncated icon directory")?;
        let size = u32_at(ico, e + 8)? as usize;
        let offset = u32_at(ico, e + 12)? as usize;
        let image = ico
            .get(offset..offset + size)
            .ok_or("icon image outside file")?;
        let id = i + 1;
        push_entry(&mut res, RT_ICON, id, 0x1010, image);

        // GRPICONDIRENTRY: the ICONDIRENTRY's first 12 bytes, then the
        // resource id in place of the file offset.
        group.extend_from_slice(header);
        group.extend_from_slice(&(size as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    push_entry(&mut res, RT_GROUP_ICON, 1, 0x1030, &group);
    Ok(res)
}

/// Appends one RESOURCEHEADER (numeric type and name) plus its data, padded to
/// a DWORD boundary.
fn push_entry(res: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
    res.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    res.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&kind.to_le_bytes());
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&name.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    res.extend_from_slice(&flags.to_le_bytes()); // MemoryFlags
    res.extend_from_slice(&LANG_NEUTRAL.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // Version
    res.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    res.extend_from_slice(data);
    while !res.len().is_multiple_of(4) {
        res.push(0);
    }
}
