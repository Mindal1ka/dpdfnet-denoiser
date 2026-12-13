//! Packs the files to install (DPDF_PAYLOAD=dir, staged by tools/build-installer.ps1) into
//! OUT_DIR/payload.bin: "DPAY", u32 count, then per file: u16 name len, name (relative, '\'),
//! u64 size, u64 deflated size, deflated bytes. Without DPDF_PAYLOAD the payload is empty and the
//! setup says so instead of installing.

use std::path::{Path, PathBuf};

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else {
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('/', "\\");
            out.push((rel, p));
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=DPDF_PAYLOAD");
    let mut files = Vec::new();
    if let Ok(dir) = std::env::var("DPDF_PAYLOAD") {
        let root = PathBuf::from(dir);
        println!("cargo:rerun-if-changed={}", root.display());
        walk(&root, &root, &mut files);
        files.sort();
    }
    let mut blob = b"DPAY".to_vec();
    blob.extend((files.len() as u32).to_le_bytes());
    for (name, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        let data = std::fs::read(path).expect("payload file");
        let packed = miniz_oxide::deflate::compress_to_vec(&data, 6);
        blob.extend((name.len() as u16).to_le_bytes());
        blob.extend(name.as_bytes());
        blob.extend((data.len() as u64).to_le_bytes());
        blob.extend((packed.len() as u64).to_le_bytes());
        blob.extend(packed);
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("payload.bin");
    std::fs::write(out, blob).unwrap();
    tauri_build::build()
}
