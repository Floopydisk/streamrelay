use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::Compression;
use flate2::write::DeflateEncoder;

fn main() {
    println!("cargo:rerun-if-env-changed=STREAM_BOND_AGENT_EXE");
    println!("cargo:rerun-if-changed=ui/installer.slint");
    println!("cargo:rerun-if-changed=../../config/win-agent.toml");
    println!("cargo:rerun-if-changed=../../deploy/windows/streambond.ico");

    slint_build::compile("ui/installer.slint").expect("failed to compile installer Slint UI");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let ico_path = manifest_dir
            .join("../../deploy/windows/streambond.ico")
            .canonicalize()
            .unwrap_or_else(|_| manifest_dir.join("../../deploy/windows/streambond.ico"));
        embed_windows_icon_and_version(
            &ico_path,
            "Stream.Bond",
            "Stream.Bond Installer & Uninstaller",
            "StreamBond-Setup.exe",
            "stream-bond-setup",
        );
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set"));
    let payload_out = out_dir.join("agent_payload.bin");
    let meta_out = out_dir.join("payload_meta.rs");

    if let Ok(agent_exe_path) = std::env::var("STREAM_BOND_AGENT_EXE") {
        let src_path = PathBuf::from(&agent_exe_path);
        println!("cargo:rerun-if-changed={}", src_path.display());

        let mut raw = Vec::new();
        File::open(&src_path)
            .unwrap_or_else(|e| panic!("failed to open STREAM_BOND_AGENT_EXE '{}': {e}", src_path.display()))
            .read_to_end(&mut raw)
            .expect("failed to read release stream-bond-agent.exe");

        let raw_len = raw.len();
        let crc = crc32fast::hash(&raw);

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&raw).expect("failed to compress payload");
        let compressed = encoder.finish().expect("failed to finalize deflate stream");

        fs::write(&payload_out, &compressed).expect("failed to write compressed payload");
        let meta = format!(
            "pub const PAYLOAD_PRESENT: bool = true;\n\
             pub const PAYLOAD_RAW_SIZE: usize = {raw_len};\n\
             pub const PAYLOAD_CRC32: u32 = 0x{crc:08X};\n"
        );
        fs::write(&meta_out, meta).expect("failed to write payload_meta.rs");
    } else {
        fs::write(&payload_out, &[]).expect("failed to write placeholder payload");
        let meta = "pub const PAYLOAD_PRESENT: bool = false;\n\
                    pub const PAYLOAD_RAW_SIZE: usize = 0;\n\
                    pub const PAYLOAD_CRC32: u32 = 0;\n";
        fs::write(&meta_out, meta).expect("failed to write placeholder payload_meta.rs");
    }
}

fn embed_windows_icon_and_version(
    ico_path: &Path,
    product_name: &str,
    file_description: &str,
    original_filename: &str,
    internal_name: &str,
) {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set"));
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".into());
    let ver_parts: Vec<u16> = version
        .split('.')
        .map(|s| s.parse::<u16>().unwrap_or(0))
        .collect();
    let v_maj = ver_parts.first().copied().unwrap_or(0);
    let v_min = ver_parts.get(1).copied().unwrap_or(1);
    let v_pat = ver_parts.get(2).copied().unwrap_or(0);

    let ico_str = ico_path
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "\\\\");

    let rc_content = format!(
        r#"1 ICON "{ico_str}"

1 VERSIONINFO
FILEVERSION {v_maj},{v_min},{v_pat},0
PRODUCTVERSION {v_maj},{v_min},{v_pat},0
FILEOS 0x00040004
FILETYPE 0x00000001
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "{product_name}"
            VALUE "FileDescription", "{file_description}"
            VALUE "FileVersion", "{version}.0"
            VALUE "InternalName", "{internal_name}"
            VALUE "OriginalFilename", "{original_filename}"
            VALUE "ProductName", "{product_name}"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );

    let rc_path = out_dir.join("installer_resource.rc");
    fs::write(&rc_path, rc_content).expect("failed to write installer .rc resource script");

    if target_env == "gnu" {
        let obj_path = out_dir.join("installer_resource.o");
        for tool in ["windres", "x86_64-w64-mingw32-windres"] {
            if let Ok(st) = Command::new(tool)
                .args(["-O", "coff", "-i"])
                .arg(&rc_path)
                .arg("-o")
                .arg(&obj_path)
                .status()
            {
                if st.success() {
                    println!("cargo:rustc-link-arg-bins={}", obj_path.display());
                    return;
                }
            }
        }
    }

    let res_path = out_dir.join("installer_resource.res");

    if let Some(rc_exe) = find_windows_rc_exe() {
        if let Ok(st) = Command::new(&rc_exe)
            .arg("/nologo")
            .arg("/fo")
            .arg(&res_path)
            .arg(&rc_path)
            .status()
        {
            if st.success() && res_path.exists() {
                println!("cargo:rustc-link-arg-bins={}", res_path.display());
                return;
            }
        }
    }

    if let Ok(st) = Command::new("llvm-rc")
        .arg("/FO")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
    {
        if st.success() && res_path.exists() {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
            return;
        }
    }

    write_ico_res_file(ico_path, &res_path)
        .expect("failed to build Win32 .res icon resource from streambond.ico");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn find_windows_rc_exe() -> Option<PathBuf> {
    if let Ok(st) = Command::new("rc.exe").arg("/?").output() {
        if st.status.success() || !st.stdout.is_empty() || !st.stderr.is_empty() {
            return Some(PathBuf::from("rc.exe"));
        }
    }
    let kits_root = PathBuf::from(
        std::env::var_os("ProgramFiles(x86)")
            .unwrap_or_else(|| r"C:\Program Files (x86)".into()),
    )
    .join(r"Windows Kits\10\bin");

    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };

    let mut versions: Vec<PathBuf> = fs::read_dir(&kits_root)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions.reverse();

    for ver_dir in versions {
        let candidate = ver_dir.join(arch).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let direct = kits_root.join(arch).join("rc.exe");
    if direct.is_file() {
        return Some(direct);
    }
    None
}

fn write_ico_res_file(ico_path: &Path, res_path: &Path) -> std::io::Result<()> {
    let ico = fs::read(ico_path)?;
    if ico.len() < 6 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "streambond.ico too small",
        ));
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if count == 0 || ico.len() < 6 + count * 16 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid ICO directory",
        ));
    }

    let mut out = Vec::with_capacity(ico.len() + 512);
    append_res_record(&mut out, 0, 0, &[]);

    let mut grp = Vec::with_capacity(6 + count * 14);
    grp.extend_from_slice(&0u16.to_le_bytes());
    grp.extend_from_slice(&1u16.to_le_bytes());
    grp.extend_from_slice(&(count as u16).to_le_bytes());

    for idx in 0..count {
        let base = 6 + idx * 16;
        let width = ico[base];
        let height = ico[base + 1];
        let color_count = ico[base + 2];
        let reserved = ico[base + 3];
        let planes = u16::from_le_bytes([ico[base + 4], ico[base + 5]]);
        let bit_count = u16::from_le_bytes([ico[base + 6], ico[base + 7]]);
        let bytes_in_res = u32::from_le_bytes([
            ico[base + 8],
            ico[base + 9],
            ico[base + 10],
            ico[base + 11],
        ]);
        let image_offset = u32::from_le_bytes([
            ico[base + 12],
            ico[base + 13],
            ico[base + 14],
            ico[base + 15],
        ]) as usize;
        let end = image_offset + (bytes_in_res as usize);
        if end > ico.len() {
            continue;
        }
        let icon_id = (idx + 1) as u16;
        append_res_record(&mut out, 3, icon_id, &ico[image_offset..end]);

        grp.push(width);
        grp.push(height);
        grp.push(color_count);
        grp.push(reserved);
        grp.extend_from_slice(&planes.to_le_bytes());
        grp.extend_from_slice(&bit_count.to_le_bytes());
        grp.extend_from_slice(&bytes_in_res.to_le_bytes());
        grp.extend_from_slice(&icon_id.to_le_bytes());
    }

    append_res_record(&mut out, 14, 1, &grp);
    fs::write(res_path, out)
}

fn append_res_record(out: &mut Vec<u8>, res_type: u16, res_id: u16, data: &[u8]) {
    let header_size: u32 = 32;
    let is_empty_header = res_type == 0 && res_id == 0 && data.is_empty();
    let mem_flags: u16 = if is_empty_header { 0x0000 } else { 0x1030 };
    let lang_id: u16 = if is_empty_header { 0x0000 } else { 0x0409 };
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&header_size.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&mem_flags.to_le_bytes());
    out.extend_from_slice(&lang_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}
