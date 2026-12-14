//! Content revisions: `blake3:<hex>` of the exact bytes (D4). A revision says
//! *which version* of a file this is; identity is the path (C3).

use std::io::Read;
use std::path::Path;

pub fn revision(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

/// Revision of a file, streamed (attachments can be large).
pub fn file_revision(path: &Path) -> crate::Result<String> {
    let mut f = std::fs::File::open(path).map_err(|e| crate::io_err(path, e))?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| crate::io_err(path, e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("blake3:{}", h.finalize().to_hex()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_bytes_same_revision() {
        let dir = std::env::temp_dir().join(format!("vaultdb-rev-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.md");
        std::fs::write(&p, b"hello\n").unwrap();
        assert_eq!(
            super::file_revision(&p).unwrap(),
            super::revision(b"hello\n")
        );
        assert!(super::revision(b"x").starts_with("blake3:"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
