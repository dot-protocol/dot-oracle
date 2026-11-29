//! Files: bytes whose sha256 is their id (a seat, an earlier review, from the owner: "the file system, everything should happen
//! through Oracle"). The first layer of dot-fs living inside the Oracle.
//!
//! A seat puts bytes into a room; the id is `sha256:<64 hex>` of exactly those bytes, so the same bytes put twice,
//! into one room or several, are stored once. A file is read by id under the same grant as a room read. A message
//! cites a file with the tag `file:<64 hex>`; the file's metadata lists the messages that cite it, which is where
//! the signature lives (the put itself is authenticated, not signed). Text and binary alike; at most [`MAX_BYTES`].
//! Never deleted by this module: only a human deletes.
use crate::store::{Result, Store, StoreError};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// 256 MiB per file: a face, a page, a dataset slice, and a film (the owner, 7 Nov 2026: "Oracle should not have a 16 MB
/// limit"). A put is held in memory once while it is hashed; a read of a range touches only that range ([`part`]).
pub const MAX_BYTES: usize = 256 * 1024 * 1024;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS files (
  sha256       TEXT PRIMARY KEY,
  size         INTEGER NOT NULL,
  content_type TEXT NOT NULL,
  bytes        BLOB NOT NULL,
  created_ms   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS file_rooms (
  sha256     TEXT NOT NULL,
  room       TEXT NOT NULL,
  author     TEXT NOT NULL,
  name       TEXT,
  created_ms INTEGER NOT NULL,
  PRIMARY KEY (sha256, room)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS file_rooms_room ON file_rooms(room, created_ms);
"#;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Placement {
    pub room: String,
    pub author: String,
    pub name: Option<String>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FileMeta {
    /// `sha256:<hex>`, the id a message cites.
    pub id: String,
    pub sha256: String,
    pub size: i64,
    pub content_type: String,
    pub created_ms: i64,
    /// Every room it was put into, by whom, under what name.
    pub rooms: Vec<Placement>,
    /// Messages tagged `file:<hex>`: where the file is signed for.
    pub cited_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Put {
    pub ok: bool,
    pub id: String,
    pub sha256: String,
    pub size: usize,
    pub content_type: String,
    pub room: String,
    /// The bytes were already stored (by anyone, in any room).
    pub duplicate: bool,
}

/// `sha256:<hex>` or bare hex → the 64 lowercase hex digits, or a rejection.
pub fn parse_id(id: &str) -> Result<String> {
    let h = id.strip_prefix("sha256:").unwrap_or(id).to_ascii_lowercase();
    if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(h)
    } else {
        Err(StoreError::Rejected("a file id is sha256:<64 hex>".into()))
    }
}

/// What a `Range` header asks of a file of `len` bytes (RFC 9110 14.1.2), for `GET /files/{id}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// No header, another unit, several ranges (we do not split) or nonsense: serve the whole file.
    Whole,
    /// One range, first and last byte inclusive: serve 206.
    Part(u64, u64),
    /// The range lies outside the file: 416.
    Unsatisfiable,
}

/// One byte range from a `Range` header: `bytes=a-b`, `bytes=a-` or `bytes=-n`. A film plays and seeks in a browser only
/// when this answers (Safari and WebKit insist on ranges for video).
pub fn byte_range(header: Option<&str>, len: u64) -> ByteRange {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else { return ByteRange::Whole };
    if spec.contains(',') { return ByteRange::Whole; }
    let Some((a, b)) = spec.split_once('-') else { return ByteRange::Whole };
    let (a, b) = (a.trim(), b.trim());
    let parsed = if a.is_empty() {
        match b.parse::<u64>() { Ok(0) => return ByteRange::Unsatisfiable, Ok(n) => (len.saturating_sub(n), len.saturating_sub(1)), Err(_) => return ByteRange::Whole }
    } else {
        let Ok(start) = a.parse::<u64>() else { return ByteRange::Whole };
        let end = if b.is_empty() { len.saturating_sub(1) } else { match b.parse::<u64>() { Ok(e) => e.min(len.saturating_sub(1)), Err(_) => return ByteRange::Whole } };
        (start, end)
    };
    let (start, end) = parsed;
    if len == 0 || start >= len || start > end { return ByteRange::Unsatisfiable; }
    ByteRange::Part(start, end)
}

fn content_type_ok(t: &str) -> bool {
    !t.is_empty() && t.len() <= 127 && t.bytes().all(|b| b.is_ascii_graphic() || b == b' ') && t.contains('/')
}

fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 255 && !n.contains('/') && !n.contains('\\') && !n.chars().any(char::is_control) && n != "." && n != ".."
}

/// Put `bytes` into `room` as `author`. Idempotent: the same bytes into the same room answer the same id.
pub fn put(s: &Store, author: &str, room: &str, name: Option<&str>, content_type: &str, bytes: &[u8], now_ms: i64) -> Result<Put> {
    if !crate::cards::valid_channel(room) {
        return Err(StoreError::Rejected("room must be a room name (a-z, 0-9, -)".into()));
    }
    if bytes.is_empty() {
        return Err(StoreError::Rejected("a file has at least one byte".into()));
    }
    if bytes.len() > MAX_BYTES {
        return Err(StoreError::Rejected(format!("a file is at most {MAX_BYTES} bytes; this one is {}", bytes.len())));
    }
    let ctype = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let ctype = if ctype.is_empty() { "application/octet-stream".to_string() } else { ctype };
    if !content_type_ok(&ctype) {
        return Err(StoreError::Rejected("content type must be type/subtype".into()));
    }
    if let Some(n) = name {
        if !name_ok(n) {
            return Err(StoreError::Rejected("a file name is one path segment, at most 255 bytes".into()));
        }
    }
    let sha = hex::encode(Sha256::digest(bytes));
    let out_room = room.to_owned();
    let (room, author, name, ctype2, sha2) = (room.to_owned(), author.to_owned(), name.map(str::to_owned), ctype.clone(), sha.clone());
    let bytes = bytes.to_vec();
    let size = bytes.len();
    let duplicate = s.with_conn(move |c| {
        let tx = c.unchecked_transaction()?;
        let existed: bool = tx.query_row("SELECT 1 FROM files WHERE sha256 = ?1", [&sha2], |_| Ok(())).optional()?.is_some();
        if !existed {
            tx.execute(
                "INSERT INTO files (sha256, size, content_type, bytes, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![sha2, size as i64, ctype2, bytes, now_ms],
            )?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO file_rooms (sha256, room, author, name, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sha2, room, author, name, now_ms],
        )?;
        tx.commit()?;
        Ok(existed)
    })?;
    Ok(Put { ok: true, id: format!("sha256:{sha}"), sha256: sha, size, content_type: ctype, room: out_room, duplicate })
}

/// The bytes and their content type, or NotFound. Callers gate this like a room read.
pub fn bytes(s: &Store, id: &str) -> Result<(Vec<u8>, String)> {
    let h = parse_id(id)?;
    s.with_conn(move |c| {
        c.query_row("SELECT bytes, content_type FROM files WHERE sha256 = ?1", [&h], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?)))
            .optional()?
            .ok_or(StoreError::NotFound)
    })
}

/// Size and content type, without reading the bytes. NotFound when the id holds nothing.
pub fn size(s: &Store, id: &str) -> Result<(u64, String)> {
    let h = parse_id(id)?;
    s.with_conn(move |c| {
        c.query_row("SELECT size, content_type FROM files WHERE sha256 = ?1", [&h], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?)))
            .optional()?
            .ok_or(StoreError::NotFound)
    })
}

/// Bytes `a..=b` of a file, read in place through SQLite's incremental blob I/O, so a player seeking in a 200 MiB film
/// costs the part it asked for, not the film. A range past the end is refused, never padded.
pub fn part(s: &Store, id: &str, a: u64, b: u64) -> Result<Vec<u8>> {
    let h = parse_id(id)?;
    s.with_conn(move |c| {
        let (rowid, size) = c
            .query_row("SELECT rowid, size FROM files WHERE sha256 = ?1", [&h], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64)))
            .optional()?
            .ok_or(StoreError::NotFound)?;
        if a > b || b >= size {
            return Err(StoreError::Rejected(format!("bytes {a}-{b} are outside a file of {size} bytes")));
        }
        let blob = c.blob_open(rusqlite::DatabaseName::Main, "files", "bytes", rowid, true)?;
        let mut buf = vec![0u8; (b - a + 1) as usize];
        blob.read_at_exact(&mut buf, a as usize).map_err(|e| StoreError::Internal(e.to_string()))?;
        Ok(buf)
    })
}

/// What is known about one file: size, type, the rooms it is in, the messages that cite it.
pub fn meta(s: &Store, id: &str) -> Result<FileMeta> {
    let h = parse_id(id)?;
    s.with_conn(move |c| {
        let (size, content_type, created_ms) = c
            .query_row("SELECT size, content_type, created_ms FROM files WHERE sha256 = ?1", [&h], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })
            .optional()?
            .ok_or(StoreError::NotFound)?;
        let mut st = c.prepare("SELECT room, author, name, created_ms FROM file_rooms WHERE sha256 = ?1 ORDER BY created_ms, room")?;
        let rooms = st
            .query_map([&h], |r| Ok(Placement { room: r.get(0)?, author: r.get(1)?, name: r.get(2)?, created_ms: r.get(3)? }))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut st = c.prepare(
            "SELECT o.id FROM tags t JOIN observations o ON o.seq = t.obs_seq WHERE t.name = ?1 ORDER BY o.seq DESC LIMIT 200",
        )?;
        let cited_by = st.query_map([format!("file:{h}")], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(FileMeta { id: format!("sha256:{h}"), sha256: h, size, content_type, created_ms, rooms, cited_by })
    })
}

/// A room's files, newest first.
pub fn list(s: &Store, room: &str, limit: i64) -> Result<Vec<FileMeta>> {
    if !crate::cards::valid_channel(room) {
        return Err(StoreError::Rejected("room must be a room name (a-z, 0-9, -)".into()));
    }
    let (room, limit) = (room.to_owned(), limit.clamp(1, 500));
    let ids: Vec<String> = s.with_conn(move |c| {
        let mut st = c.prepare("SELECT sha256 FROM file_rooms WHERE room = ?1 ORDER BY created_ms DESC, sha256 LIMIT ?2")?;
        let ids = st.query_map(params![room, limit], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(ids)
    })?;
    ids.iter().map(|h| meta(s, h)).collect()
}
