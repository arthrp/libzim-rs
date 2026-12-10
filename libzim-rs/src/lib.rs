use std::fs::File;
use std::io::BufReader;
use std::path::Path;

mod cache;
mod cluster;
mod dirent;
mod integrity_check;
mod zimfile;
mod zimheader;

pub use cluster::{Cluster, Compression};
pub use dirent::{Dirent, DirentData};
pub use integrity_check::IntegrityCheck;
pub use zimfile::*;
pub use zimheader::ZimHeader;

pub fn parse_zim(file_path: &str) -> Result<ZimFile, String> {
    let p = Path::new(file_path);
    if !p.exists() {
        return Err("File doesn't exist!".to_string());
    }

    let fr = File::open(p).map_err(|e| e.to_string())?;
    // Dirent strings are read byte by byte, so an unbuffered file would cost
    // one syscall per byte.
    let z = ZimFile::parse_bytes(BufReader::new(fr))?;
    Ok(z)
}

/// Open a ZIM archive and run the requested integrity checks.
///
/// Returns `false` if opening fails or any selected check fails.
pub fn validate(path: &str, checks: &[IntegrityCheck]) -> bool {
    let Ok(zim) = parse_zim(path) else {
        return false;
    };

    checks.iter().all(|check| zim.check_integrity(*check))
}
