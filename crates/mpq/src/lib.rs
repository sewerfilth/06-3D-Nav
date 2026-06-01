//! `mpq` — standalone TBC MPQ archive reader.
//!
//! Read-only, no native StormLib dependency, no async runtime. Built
//! for tools that need to scan / extract TBC client data:
//! bot middleware, simulators, navmesh bakers, asset extractors.
//!
//! Supports MPQ v1 (classic + TBC). Decryption + sector-based
//! decompression (zlib, bzip2, pkware passthrough). Single-archive
//! lookup + multi-archive patch chains for the standard TBC
//! `common`/`expansion`/`patch` set.
//!
//! References:
//!   - <https://wowdev.wiki/MPQ>
//!   - <http://www.zezula.net/en/mpq/mpqformat.html>

use std::collections::HashMap;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("MPQ header not found in {0}")]
    NoHeader(PathBuf),
    #[error("file not found in archive: {0}")]
    NotFound(String),
    #[error("unsupported compression byte {0:#x}")]
    BadCompression(u8),
    #[error("decompression failure: {0}")]
    Decompress(String),
}

const MPQ_MAGIC: u32 = 0x1A51_504D; // "MPQ\x1A"
const HASH_TABLE_KEY: u32 = 0xC3AF_3770;
const BLOCK_TABLE_KEY: u32 = 0xEC83_B3A3;

const FLAG_FILE: u32 = 0x8000_0000;
const FLAG_SINGLE_UNIT: u32 = 0x0100_0000;
const FLAG_COMPRESSED: u32 = 0x0000_0200;
const FLAG_IMPLODED: u32 = 0x0000_0100;
const FLAG_ENCRYPTED: u32 = 0x0001_0000;
const FLAG_FIX_KEY: u32 = 0x0002_0000;

const COMP_ZLIB: u8 = 0x02;
const COMP_BZIP2: u8 = 0x10;
const COMP_PKWARE: u8 = 0x08;

// ── Crypto ──────────────────────────────────────────────────────────

static CRYPT_TABLE: std::sync::OnceLock<[u32; 0x500]> = std::sync::OnceLock::new();

fn crypt_table() -> &'static [u32; 0x500] {
    CRYPT_TABLE.get_or_init(|| {
        let mut table = [0u32; 0x500];
        let mut seed: u32 = 0x0010_0001;
        for i in 0..0x100usize {
            let mut index = i;
            for _ in 0..5 {
                seed = (seed.wrapping_mul(125).wrapping_add(3)) % 0x2A_AAAB;
                let t1 = (seed & 0xFFFF) << 0x10;
                seed = (seed.wrapping_mul(125).wrapping_add(3)) % 0x2A_AAAB;
                let t2 = seed & 0xFFFF;
                table[index] = t1 | t2;
                index += 0x100;
            }
        }
        table
    })
}

pub fn hash_string(s: &str, hash_type: u32) -> u32 {
    let table = crypt_table();
    let mut seed1: u32 = 0x7FED_7FED;
    let mut seed2: u32 = 0xEEEE_EEEE;
    for c in s.bytes() {
        let c = c.to_ascii_uppercase() as u32;
        let ch = if c == b'/' as u32 { b'\\' as u32 } else { c };
        let idx = (hash_type * 0x100 + ch) as usize;
        seed1 = table[idx] ^ seed1.wrapping_add(seed2);
        seed2 = ch
            .wrapping_add(seed1)
            .wrapping_add(seed2)
            .wrapping_add(seed2 << 5)
            .wrapping_add(3);
    }
    seed1
}

fn decrypt_block(data: &mut [u32], key: u32) {
    let table = crypt_table();
    let mut seed: u32 = 0xEEEE_EEEE;
    let mut k = key;
    for word in data.iter_mut() {
        seed = seed.wrapping_add(table[(0x400 + (k & 0xFF)) as usize]);
        *word ^= k.wrapping_add(seed);
        seed = word
            .wrapping_add(seed)
            .wrapping_add(seed << 5)
            .wrapping_add(3);
        k = ((!k).wrapping_shl(0x15)).wrapping_add(0x1111_1111) | (k >> 0x0B);
    }
}

fn file_key(filename: &str, fix: bool, offset: u64, size: u32) -> u32 {
    let base_name = Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(filename);
    let base = hash_string(base_name, 3);
    if fix {
        base.wrapping_add(offset as u32) ^ size
    } else {
        base
    }
}

// ── Structures ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct HashEntry {
    name1: u32,
    name2: u32,
    locale: u16,
    block_index: u32,
}

#[derive(Debug, Clone, Copy)]
struct BlockEntry {
    offset: u64,
    packed: u32,
    unpacked: u32,
    flags: u32,
}

const HASH_EMPTY: u32 = 0xFFFF_FFFF;
const HASH_DELETED: u32 = 0xFFFF_FFFE;

// ── Archive ─────────────────────────────────────────────────────────

pub struct Archive {
    path: PathBuf,
    file: Mutex<BufReader<std::fs::File>>,
    archive_offset: u64,
    sector_size: u32,
    hashes: Vec<HashEntry>,
    blocks: Vec<BlockEntry>,
}

impl Archive {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref().to_path_buf();
        let f = std::fs::File::open(&path)?;
        let mut r = BufReader::new(f);

        // Scan for MPQ header on a 512-byte boundary, skipping any
        // user-data block.
        let archive_offset = locate_header(&mut r, &path)?;
        r.seek(SeekFrom::Start(archive_offset + 4))?;

        let _header_size = read_u32(&mut r)?;
        let _archive_size = read_u32(&mut r)?;
        let _format_version = read_u16(&mut r)?;
        let sector_size_shift = read_u16(&mut r)?;
        let hash_table_offset = read_u32(&mut r)? as u64;
        let block_table_offset = read_u32(&mut r)? as u64;
        let hash_table_size = read_u32(&mut r)?;
        let block_table_size = read_u32(&mut r)?;

        let sector_size = 512u32 << sector_size_shift;

        // Hash table
        let ht_abs = archive_offset + hash_table_offset;
        r.seek(SeekFrom::Start(ht_abs))?;
        let ht_bytes = hash_table_size as usize * 16;
        let mut ht_raw = vec![0u8; ht_bytes];
        r.read_exact(&mut ht_raw)?;
        let mut ht_words: Vec<u32> = ht_raw
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        decrypt_block(&mut ht_words, HASH_TABLE_KEY);
        let mut hashes = Vec::with_capacity(hash_table_size as usize);
        for chunk in ht_words.chunks_exact(4) {
            hashes.push(HashEntry {
                name1: chunk[0],
                name2: chunk[1],
                locale: (chunk[2] & 0xFFFF) as u16,
                block_index: chunk[3],
            });
        }

        // Block table
        let bt_abs = archive_offset + block_table_offset;
        r.seek(SeekFrom::Start(bt_abs))?;
        let bt_bytes = block_table_size as usize * 16;
        let mut bt_raw = vec![0u8; bt_bytes];
        r.read_exact(&mut bt_raw)?;
        let mut bt_words: Vec<u32> = bt_raw
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        decrypt_block(&mut bt_words, BLOCK_TABLE_KEY);
        let mut blocks = Vec::with_capacity(block_table_size as usize);
        for chunk in bt_words.chunks_exact(4) {
            blocks.push(BlockEntry {
                offset: archive_offset + chunk[0] as u64,
                packed: chunk[1],
                unpacked: chunk[2],
                flags: chunk[3],
            });
        }

        Ok(Self {
            path,
            file: Mutex::new(r),
            archive_offset,
            sector_size,
            hashes,
            blocks,
        })
    }

    pub fn path(&self) -> &Path { &self.path }

    pub fn exists(&self, name: &str) -> bool {
        self.find_hash(name).is_some()
    }

    /// List every named file recorded in the `(listfile)`. Many TBC
    /// archives include a `(listfile)` index — when absent, only
    /// pre-known paths can be enumerated.
    pub fn listfile(&self) -> Result<Vec<String>, Error> {
        let bytes = self.read("(listfile)")?;
        Ok(String::from_utf8_lossy(&bytes)
            .lines()
            .map(|s| s.trim().replace('/', "\\"))
            .filter(|s| !s.is_empty())
            .collect())
    }

    /// Read the named file, returning the decompressed bytes.
    pub fn read(&self, name: &str) -> Result<Vec<u8>, Error> {
        let hi = self.find_hash(name).ok_or_else(|| Error::NotFound(name.into()))?;
        let block = &self.blocks[hi as usize];
        if block.flags & FLAG_FILE == 0 {
            return Err(Error::NotFound(name.into()));
        }
        self.read_block(name, block)
    }

    fn find_hash(&self, name: &str) -> Option<u32> {
        if self.hashes.is_empty() { return None; }
        let h_off = hash_string(name, 0);
        let h1 = hash_string(name, 1);
        let h2 = hash_string(name, 2);
        let mut idx = (h_off as usize) & (self.hashes.len() - 1);
        let start = idx;
        loop {
            let entry = &self.hashes[idx];
            if entry.block_index == HASH_EMPTY { return None; }
            if entry.block_index != HASH_DELETED
                && entry.name1 == h1
                && entry.name2 == h2
                // Accept neutral (0) and English (0=neutral, 0x409=enUS) locales
                && (entry.locale == 0 || entry.locale == 0x0409)
            {
                return Some(entry.block_index);
            }
            idx = (idx + 1) % self.hashes.len();
            if idx == start { return None; }
        }
    }

    fn read_block(&self, name: &str, block: &BlockEntry) -> Result<Vec<u8>, Error> {
        let mut file = self.file.lock().unwrap();
        file.seek(SeekFrom::Start(block.offset))?;

        let compressed = block.flags & FLAG_COMPRESSED != 0;
        let imploded = block.flags & FLAG_IMPLODED != 0;
        let single_unit = block.flags & FLAG_SINGLE_UNIT != 0;
        let encrypted = block.flags & FLAG_ENCRYPTED != 0;
        let fix_key = block.flags & FLAG_FIX_KEY != 0;

        let key = if encrypted {
            Some(file_key(name, fix_key, block.offset - self.archive_offset, block.unpacked))
        } else {
            None
        };

        if single_unit {
            let mut raw = vec![0u8; block.packed as usize];
            file.read_exact(&mut raw)?;
            if let Some(k) = key { decrypt_bytes(&mut raw, k); }
            return decompress_sector(&raw, block.unpacked as usize, compressed, imploded);
        }

        // Sectored read.
        let sector_count = ((block.unpacked as usize) + (self.sector_size as usize) - 1)
            / (self.sector_size as usize);
        let sector_offsets_size = (sector_count + 1) * 4;
        let mut so_raw = vec![0u8; sector_offsets_size];
        file.read_exact(&mut so_raw)?;
        let mut sector_offsets: Vec<u32> = so_raw
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        if let Some(k) = key {
            decrypt_block(&mut sector_offsets, k.wrapping_sub(1));
        }

        let mut out = Vec::with_capacity(block.unpacked as usize);
        for i in 0..sector_count {
            let start = sector_offsets[i] as u64;
            let end = sector_offsets[i + 1] as u64;
            let raw_len = (end - start) as usize;
            file.seek(SeekFrom::Start(block.offset + start))?;
            let mut raw = vec![0u8; raw_len];
            file.read_exact(&mut raw)?;
            if let Some(k) = key {
                decrypt_bytes(&mut raw, k.wrapping_add(i as u32));
            }
            let expected = if i + 1 == sector_count {
                let m = (block.unpacked as usize) % (self.sector_size as usize);
                if m == 0 { self.sector_size as usize } else { m }
            } else {
                self.sector_size as usize
            };
            let decompressed = decompress_sector(&raw, expected, compressed, imploded)?;
            out.extend_from_slice(&decompressed);
        }
        Ok(out)
    }
}

fn decrypt_bytes(bytes: &mut [u8], key: u32) {
    let mut words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    decrypt_block(&mut words, key);
    let mut i = 0;
    for w in &words {
        let le = w.to_le_bytes();
        bytes[i..i + 4].copy_from_slice(&le);
        i += 4;
    }
}

fn decompress_sector(raw: &[u8], expected: usize, compressed: bool, imploded: bool) -> Result<Vec<u8>, Error> {
    if !compressed && !imploded {
        return Ok(raw.to_vec());
    }
    if raw.len() == expected {
        return Ok(raw.to_vec());
    }
    if imploded {
        // PKware imploded — uncommon in TBC. Treat as opaque copy
        // for now; consumers that hit imploded data should add an
        // explode crate (`pklib`) and route through it.
        return Err(Error::BadCompression(0xFF));
    }
    let kind = raw[0];
    let body = &raw[1..];
    match kind {
        COMP_ZLIB => {
            use std::io::Read as _;
            let mut dec = flate2::read::ZlibDecoder::new(body);
            let mut out = Vec::with_capacity(expected);
            dec.read_to_end(&mut out).map_err(|e| Error::Decompress(e.to_string()))?;
            Ok(out)
        }
        COMP_BZIP2 => {
            use std::io::Read as _;
            let mut dec = bzip2::read::BzDecoder::new(body);
            let mut out = Vec::with_capacity(expected);
            dec.read_to_end(&mut out).map_err(|e| Error::Decompress(e.to_string()))?;
            Ok(out)
        }
        COMP_PKWARE => Err(Error::BadCompression(kind)),
        _ => Err(Error::BadCompression(kind)),
    }
}

fn locate_header(r: &mut BufReader<std::fs::File>, path: &Path) -> Result<u64, Error> {
    let mut buf = [0u8; 4];
    let mut pos = 0u64;
    loop {
        r.seek(SeekFrom::Start(pos))?;
        if r.read(&mut buf)? < 4 {
            return Err(Error::NoHeader(path.to_path_buf()));
        }
        if u32::from_le_bytes(buf) == MPQ_MAGIC { return Ok(pos); }
        pos = ((pos + 512) / 512) * 512;
        if pos == 0 { pos = 512; }
        if pos > 128 * 1024 * 1024 {
            return Err(Error::NoHeader(path.to_path_buf()));
        }
    }
}

fn read_u32<R: Read>(r: &mut R) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u16<R: Read>(r: &mut R) -> std::io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}

// ── ArchiveSet — patch chain ────────────────────────────────────────

/// Multi-archive view. Later archives override earlier ones — the
/// standard TBC chain is `common` → `common-2` → `expansion` →
/// `patch` → `patch-2` → `patch-3`. Locale archives go on top.
pub struct ArchiveSet {
    archives: Vec<Archive>,
}

impl ArchiveSet {
    pub fn new() -> Self { Self { archives: Vec::new() } }

    pub fn add_archive(&mut self, path: impl AsRef<Path>) -> Result<(), Error> {
        self.archives.push(Archive::open(path)?);
        Ok(())
    }

    /// Open every standard TBC archive under `data_dir`. Skips files
    /// that don't exist so a partial install still works.
    pub fn with_standard_tbc_chain(mut self, data_dir: impl AsRef<Path>) -> Result<Self, Error> {
        let root = data_dir.as_ref();
        let names = [
            "common.MPQ", "common-2.MPQ", "expansion.MPQ",
            "patch.MPQ", "patch-2.MPQ", "patch-3.MPQ",
        ];
        for name in names {
            let p = root.join(name);
            if p.exists() { self.add_archive(p)?; }
        }
        Ok(self)
    }

    /// Returns `true` if any archive in the chain knows the file.
    pub fn exists(&self, name: &str) -> bool {
        self.archives.iter().any(|a| a.exists(name))
    }

    /// Read with patch-priority — later archives win.
    pub fn read(&self, name: &str) -> Result<Vec<u8>, Error> {
        for arch in self.archives.iter().rev() {
            if arch.exists(name) { return arch.read(name); }
        }
        Err(Error::NotFound(name.into()))
    }

    /// Merged listfile across all archives, deduped + sorted.
    pub fn listfile(&self) -> Result<Vec<String>, Error> {
        let mut seen: HashMap<String, ()> = HashMap::new();
        for arch in &self.archives {
            if let Ok(list) = arch.listfile() {
                for line in list { seen.entry(line).or_insert(()); }
            }
        }
        let mut out: Vec<_> = seen.into_keys().collect();
        out.sort();
        Ok(out)
    }

    pub fn archive_paths(&self) -> Vec<&Path> {
        self.archives.iter().map(|a| a.path()).collect()
    }
}

impl Default for ArchiveSet {
    fn default() -> Self { Self::new() }
}
