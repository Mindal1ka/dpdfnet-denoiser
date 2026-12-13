//! The program files embedded in the setup (see build.rs for the format).

static BLOB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.bin"));

pub struct Entry {
    pub name: &'static str,
    pub size: u64,
    packed: &'static [u8],
}

impl Entry {
    pub fn unpack(&self) -> Result<Vec<u8>, String> {
        let v = miniz_oxide::inflate::decompress_to_vec_with_limit(self.packed, self.size as usize)
            .map_err(|e| format!("{}: damaged payload ({e:?})", self.name))?;
        if v.len() as u64 != self.size {
            return Err(format!("{}: damaged payload", self.name));
        }
        Ok(v)
    }
}

pub fn entries() -> Vec<Entry> {
    let mut out = Vec::new();
    if BLOB.len() < 8 || &BLOB[..4] != b"DPAY" {
        return out;
    }
    let n = u32::from_le_bytes(BLOB[4..8].try_into().unwrap());
    let mut p = 8usize;
    let take = |p: &mut usize, n: usize| -> &'static [u8] {
        let s = &BLOB[*p..*p + n];
        *p += n;
        s
    };
    for _ in 0..n {
        let nl = u16::from_le_bytes(take(&mut p, 2).try_into().unwrap()) as usize;
        let name = std::str::from_utf8(take(&mut p, nl)).unwrap_or("?");
        let size = u64::from_le_bytes(take(&mut p, 8).try_into().unwrap());
        let plen = u64::from_le_bytes(take(&mut p, 8).try_into().unwrap()) as usize;
        let packed = take(&mut p, plen);
        out.push(Entry { name, size, packed });
    }
    out
}

pub fn total_size() -> u64 {
    entries().iter().map(|e| e.size).sum()
}
