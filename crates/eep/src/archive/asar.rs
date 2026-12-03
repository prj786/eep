//! Electron's `app.asar`: one file holding the app's own files, behind a
//! JSON table of contents. eep reads two things out of it — the app's
//! `package.json` (its name, version, window name) and its icon — as data.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

/// The largest table of contents read (a big app's is a few MB).
const MAX_HEADER: u32 = 64 * 1024 * 1024;
/// The largest file taken out of it.
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// An opened `app.asar`.
pub struct Asar {
    file: std::fs::File,
    header: Value,
    /// Where the files' bytes begin.
    base: u64,
}

impl Asar {
    pub fn open(path: &Path) -> Option<Self> {
        let mut file = std::fs::File::open(path).ok()?;
        let mut head = [0u8; 16];
        file.read_exact(&mut head).ok()?;
        let u32_at =
            |o: usize| u32::from_le_bytes([head[o], head[o + 1], head[o + 2], head[o + 3]]);
        // a pickle: [4][header size] then [payload size][json length][json]
        let header_size = u32_at(4);
        let json_len = u32_at(12);
        if u32_at(0) != 4 || json_len == 0 || json_len > MAX_HEADER || json_len > header_size {
            return None;
        }
        let mut json = vec![0u8; usize::try_from(json_len).ok()?];
        file.read_exact(&mut json).ok()?;
        let header: Value = serde_json::from_slice(&json).ok()?;
        Some(Self {
            file,
            header,
            base: 8 + u64::from(header_size),
        })
    }

    /// The bytes of the file at `path` inside (`icon.png`, `dist/x.json`);
    /// `None` for a folder, a file kept outside (`unpacked`), or one too big.
    pub fn read(&mut self, path: &str) -> Option<Vec<u8>> {
        let mut node = &self.header;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            node = node.get("files")?.get(part)?;
        }
        if node.get("files").is_some()
            || node.get("unpacked").and_then(Value::as_bool) == Some(true)
        {
            return None;
        }
        let size = node.get("size")?.as_u64()?;
        if size > MAX_FILE {
            return None;
        }
        let offset: u64 = match node.get("offset")? {
            Value::String(s) => s.parse().ok()?,
            Value::Number(n) => n.as_u64()?,
            _ => return None,
        };
        self.file
            .seek(SeekFrom::Start(self.base.checked_add(offset)?))
            .ok()?;
        let mut bytes = vec![0u8; usize::try_from(size).ok()?];
        self.file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }
}
