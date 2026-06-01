//! Common IFF-style chunk header used by every WoW format.
use byteorder::{LittleEndian, ReadBytesExt};

#[derive(Debug, Clone, Copy)]
pub struct Chunk<'a> {
    pub magic: [u8; 4],
    pub size: u32,
    pub data: &'a [u8],
}

pub struct ChunkIter<'a> {
    buf: &'a [u8],
}

impl<'a> ChunkIter<'a> {
    pub fn new(buf: &'a [u8]) -> Self { Self { buf } }
}

impl<'a> Iterator for ChunkIter<'a> {
    type Item = Chunk<'a>;
    fn next(&mut self) -> Option<Chunk<'a>> {
        if self.buf.len() < 8 { return None; }
        let mut magic = [0u8; 4];
        magic.copy_from_slice(&self.buf[0..4]);
        // WoW writes magics reversed on disk — flip to readable form.
        magic.reverse();
        let size = (&self.buf[4..8]).read_u32::<LittleEndian>().ok()?;
        let total = 8 + size as usize;
        if self.buf.len() < total { return None; }
        let data = &self.buf[8..total];
        self.buf = &self.buf[total..];
        Some(Chunk { magic, size, data })
    }
}
