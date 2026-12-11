//! Checksums (SHA-256, CRC32, RFC 1321 MD5) and local cache verification helpers.

use anyhow::{Result, bail};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 2 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

#[cfg(test)]
pub fn md5_hex(bytes: &[u8]) -> String {
    let mut h = Md5::new();
    h.update(bytes);
    hex(&h.finalize())
}

pub fn md5_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Md5::new();
    let mut buf = vec![0u8; 2 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

pub fn sidecar_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(".sha256");
    PathBuf::from(name)
}

pub fn write_sidecar(file: &Path, sha256: &str, len: u64) -> Result<()> {
    std::fs::write(sidecar_path(file), format!("{sha256} {len}\n"))?;
    Ok(())
}

pub fn read_sidecar(file: &Path) -> Option<(String, u64)> {
    let text = std::fs::read_to_string(sidecar_path(file)).ok()?;
    let mut parts = text.split_whitespace();
    let sha = parts.next()?.to_lowercase();
    let len: u64 = parts.next()?.parse().ok()?;
    Some((sha, len))
}

/// Verifies a cached file against expected length, optional MD5, and its SHA-256 sidecar.
/// Returns the verified SHA-256 hex string if intact.
pub fn verify_cached(
    file: &Path,
    expected_len: u64,
    expected_md5: Option<&str>,
) -> Result<Option<String>> {
    let Ok(md) = std::fs::metadata(file) else {
        return Ok(None);
    };
    if md.len() != expected_len {
        return Ok(None);
    }
    let actual_sha = sha256_file(file)?;
    if let Some((saved_sha, saved_len)) = read_sidecar(file)
        && (saved_len != expected_len || saved_sha != actual_sha)
    {
        return Ok(None);
    }
    if let Some(md5) = expected_md5.map(str::trim).filter(|s| s.len() == 32) {
        let actual_md5 = md5_file(file)?;
        if !actual_md5.eq_ignore_ascii_case(md5) {
            return Ok(None);
        }
    }
    let _ = write_sidecar(file, &actual_sha, expected_len);
    Ok(Some(actual_sha))
}

/// Verifies a newly downloaded file against length and optional MD5, recording its SHA-256 sidecar.
pub fn verify_and_record(
    file: &Path,
    expected_len: u64,
    expected_md5: Option<&str>,
) -> Result<String> {
    let actual_len = std::fs::metadata(file)?.len();
    if actual_len != expected_len {
        bail!("size mismatch: expected {expected_len} bytes, got {actual_len}");
    }
    if let Some(md5) = expected_md5.map(str::trim).filter(|s| s.len() == 32) {
        let actual_md5 = md5_file(file)?;
        if !actual_md5.eq_ignore_ascii_case(md5) {
            bail!("MD5 mismatch: expected {md5}, got {actual_md5}");
        }
    }
    let sha = sha256_file(file)?;
    let _ = write_sidecar(file, &sha, expected_len);
    Ok(sha)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// Pure-Rust RFC 1321 MD5 for Tessloff API fileMD5/thumbMD5 verification.
struct Md5 {
    state: [u32; 4],
    len_bits: u64,
    buf: Vec<u8>,
}

impl Md5 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476],
            len_bits: 0,
            buf: Vec::with_capacity(64),
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.len_bits = self.len_bits.wrapping_add((data.len() as u64) * 8);
        let mut i = 0;
        if !self.buf.is_empty() {
            let need = (64 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..need]);
            i += need;
            if self.buf.len() == 64 {
                let block: [u8; 64] = self.buf[..64].try_into().unwrap();
                self.compress(&block);
                self.buf.clear();
            }
        }
        while i + 64 <= data.len() {
            let block: [u8; 64] = data[i..i + 64].try_into().unwrap();
            self.compress(&block);
            i += 64;
        }
        if i < data.len() {
            self.buf.extend_from_slice(&data[i..]);
        }
    }

    fn finalize(mut self) -> [u8; 16] {
        let bits = self.len_bits;
        self.update(&[0x80]);
        let pad_len = if self.buf.len() <= 56 {
            56 - self.buf.len()
        } else {
            120 - self.buf.len()
        };
        self.update(&vec![0u8; pad_len]);
        self.update(&bits.to_le_bytes());
        let mut out = [0u8; 16];
        for (i, w) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const S: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
            5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
            0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
            0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
            0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
            0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
            0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
            0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
            0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
            0xeb86d391,
        ];
        let mut m = [0u32; 16];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            m[i] = u32::from_le_bytes(*chunk);
        }
        let [mut a, mut b, mut c, mut d] = self.state;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        let mut h = Md5::new();
        h.update(b"");
        assert_eq!(hex(&h.finalize()), "d41d8cd98f00b204e9800998ecf8427e");

        let mut h = Md5::new();
        h.update(b"abc");
        assert_eq!(hex(&h.finalize()), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn cache_sidecar_detects_corruption() {
        let dir = std::env::temp_dir().join(format!("otter_chk_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("sample.bin");
        std::fs::write(&f, b"hello otter!").unwrap();
        let sha = verify_and_record(&f, 12, None).unwrap();
        assert_eq!(
            verify_cached(&f, 12, None).unwrap().as_deref(),
            Some(sha.as_str())
        );
        // Corrupt one byte (same size!) -> sidecar catches it immediately.
        std::fs::write(&f, b"hello otterX").unwrap();
        assert_eq!(verify_cached(&f, 12, None).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
