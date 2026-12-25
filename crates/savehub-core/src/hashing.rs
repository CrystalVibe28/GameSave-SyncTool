use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::SystemTime;

use jiff::Timestamp;
use sha2::{Digest, Sha256};

use crate::{Error, Result};

/// 複製並同時計算 SHA-256，回傳小寫 hex。
pub fn copy_hash(reader: &mut impl Read, writer: &mut impl Write) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                writer.write_all(&buf[..n])?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(hex(&hasher.finalize()))
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(Error::io(path))?;
    copy_hash(&mut file, &mut io::sink()).map_err(Error::io(path))
}

/// 檔案修改時間。伺服器不接受 1900 年以前的時間，過舊或無法表示的一律當成 1980 年。
pub fn modified(meta: &fs::Metadata) -> Timestamp {
    let floor = Timestamp::constant(315_532_800, 0);
    meta.modified()
        .ok()
        .and_then(|t| Timestamp::try_from(t).ok())
        .unwrap_or(floor)
        .max(floor)
}

pub fn set_modified(file: &File, at: Timestamp) -> io::Result<()> {
    file.set_modified(SystemTime::try_from(at).map_err(io::Error::other)?)
}
