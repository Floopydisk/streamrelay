use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;

use flate2::Compression;
use flate2::write::DeflateEncoder;

fn main() {
    println!("cargo:rerun-if-env-changed=STREAM_BOND_AGENT_EXE");
    println!("cargo:rerun-if-changed=ui/installer.slint");
    println!("cargo:rerun-if-changed=../../config/win-agent.toml");
    println!("cargo:rerun-if-changed=../../deploy/windows/streambond.ico");

    slint_build::compile("ui/installer.slint").expect("failed to compile installer Slint UI");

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
