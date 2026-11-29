//! DARAJA02 bundle header validator (AFR-0001 7.7, 7.8) for `daraja-win`.
//! Written from Microsoft Learn PE/COFF & AfriSovera DARAJA02 layout specification (clean-room).

pub const HEADER: usize = 48;
pub const MAGIC: &[u8; 8] = b"DARAJA02";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    BadMagic,
    ReservedNotZero,
    LengthPastMapping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub archive_len: usize,
    pub random: [u8; 16],
    pub pages: u64,
}

fn u64_at(h: &[u8; HEADER], at: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&h[at..at + 8]);
    u64::from_le_bytes(b)
}

pub fn check(h: &[u8; HEADER]) -> Result<Header, Refused> {
    if &h[0..8] != MAGIC {
        return Err(Refused::BadMagic);
    }
    if h[40..48].iter().any(|&b| b != 0) {
        return Err(Refused::ReservedNotZero);
    }
    let len = u64_at(h, 8);
    let pages = u64_at(h, 32);
    let mapped = pages.checked_mul(4096).ok_or(Refused::LengthPastMapping)?;
    let need = len.checked_add(HEADER as u64).ok_or(Refused::LengthPastMapping)?;
    if pages == 0 || need > mapped {
        return Err(Refused::LengthPastMapping);
    }
    let archive_len = usize::try_from(len).map_err(|_| Refused::LengthPastMapping)?;
    let mut random = [0u8; 16];
    random.copy_from_slice(&h[16..32]);
    Ok(Header { archive_len, random, pages })
}
