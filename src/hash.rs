use sha2::{Digest, Sha512};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

const MURMUR2_M: u32 = 0x5bd1e995;
const MURMUR2_R: u32 = 24;

#[inline]
pub(crate) fn is_ignored_byte(b: u8) -> bool {
    matches!(b, 9 | 10 | 13 | 32)
}

pub(crate) struct Murmur2CurseForge {
    h: u32,
    rem: [u8; 4],
    rem_len: usize,
}

impl Murmur2CurseForge {
    pub(crate) fn new(normalized_len: u32) -> Self {
        Self {
            h: 1u32 ^ normalized_len,
            rem: [0; 4],
            rem_len: 0,
        }
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        for &b in data {
            if is_ignored_byte(b) {
                continue;
            }
            self.rem[self.rem_len] = b;
            self.rem_len += 1;
            if self.rem_len == 4 {
                let mut k = u32::from_le_bytes(self.rem);
                k = k.wrapping_mul(MURMUR2_M);
                k ^= k >> MURMUR2_R;
                k = k.wrapping_mul(MURMUR2_M);
                self.h = self.h.wrapping_mul(MURMUR2_M);
                self.h ^= k;
                self.rem_len = 0;
            }
        }
    }

    pub(crate) fn finish(mut self) -> u32 {
        match self.rem_len {
            3 => {
                self.h ^= (self.rem[2] as u32) << 16;
                self.h ^= (self.rem[1] as u32) << 8;
                self.h ^= self.rem[0] as u32;
                self.h = self.h.wrapping_mul(MURMUR2_M);
            }
            2 => {
                self.h ^= (self.rem[1] as u32) << 8;
                self.h ^= self.rem[0] as u32;
                self.h = self.h.wrapping_mul(MURMUR2_M);
            }
            1 => {
                self.h ^= self.rem[0] as u32;
                self.h = self.h.wrapping_mul(MURMUR2_M);
            }
            _ => {}
        }

        self.h ^= self.h >> 13;
        self.h = self.h.wrapping_mul(MURMUR2_M);
        self.h ^= self.h >> 15;
        self.h
    }
}

pub(crate) fn murmur2_curseforge(data: &[u8]) -> u32 {
    let normalized_len = data.iter().filter(|&&b| !is_ignored_byte(b)).count() as u32;
    let mut hasher = Murmur2CurseForge::new(normalized_len);
    hasher.update(data);
    hasher.finish()
}

pub(crate) fn hash_file(file: &mut File, buf: &mut [u8]) -> io::Result<(String, u32)> {
    debug_assert!(!buf.is_empty());

    let mut filled = 0usize;
    let mut eof = false;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            eof = true;
            break;
        }
        filled += n;
    }

    let mut sha = Sha512::new();
    sha.update(&buf[..filled]);

    if eof {
        let digest = sha.finalize();
        let mm2 = murmur2_curseforge(&buf[..filled]);
        return Ok((hex_lower(&digest), mm2));
    }

    let mut normalized_len: u64 = buf[..filled]
        .iter()
        .filter(|&&b| !is_ignored_byte(b))
        .count() as u64;
    loop {
        let n = file.read(buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        sha.update(chunk);
        normalized_len += chunk.iter().filter(|&&b| !is_ignored_byte(b)).count() as u64;
    }
    let digest = sha.finalize();

    file.seek(SeekFrom::Start(0))?;
    let mut mm2_hasher = Murmur2CurseForge::new(normalized_len as u32);
    loop {
        let n = file.read(buf)?;
        if n == 0 {
            break;
        }
        mm2_hasher.update(&buf[..n]);
    }

    Ok((hex_lower(&digest), mm2_hasher.finish()))
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
