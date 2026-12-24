//! 共享负载读取、纯 Rust SHA-256（FIPS 180-4）校验与安全解压。
//!
//! 布局（自后向前）：
//!   CCPAYL2（推荐）：[payload (tar.gz)][plen u64 LE][raw_size u64 LE][sha256 32B]["CCPAYL2\0"] (footer 56B)
//!   CCPAYL1（兼容）：[payload (tar.gz)][plen u64 LE][raw_size u64 LE]["CCPAYL1\0"]             (footer 24B)

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path};

use flate2::read::GzDecoder;
use tar::Archive;

const MAGIC_V1: &[u8; 8] = b"CCPAYL1\0";
const MAGIC_V2: &[u8; 8] = b"CCPAYL2\0";
const FOOTER_V1_LEN: u64 = 24;
const FOOTER_V2_LEN: u64 = 56;

#[derive(Clone, Debug)]
pub struct PayloadInfo {
    pub offset: u64,
    pub plen: u64,
    pub raw_size: u64,
    pub sha256: Option<[u8; 32]>,
}

impl PayloadInfo {
    #[allow(dead_code)]
    pub fn marker_value(&self) -> String {
        match &self.sha256 {
            Some(h) => format!("{}:{}", self.plen, to_hex(h)),
            None => self.plen.to_string(),
        }
    }
}

pub fn payload_info(exe: &Path) -> Option<PayloadInfo> {
    let mut f = File::open(exe).ok()?;
    let len = f.metadata().ok()?.len();
    if len >= FOOTER_V2_LEN {
        f.seek(SeekFrom::End(-(FOOTER_V2_LEN as i64))).ok()?;
        let mut foot = [0u8; 56];
        f.read_exact(&mut foot).ok()?;
        if &foot[48..56] == MAGIC_V2 {
            let plen = u64::from_le_bytes(foot[0..8].try_into().ok()?);
            let raw_size = u64::from_le_bytes(foot[8..16].try_into().ok()?);
            let mut sha = [0u8; 32];
            sha.copy_from_slice(&foot[16..48]);
            if plen > 0 && plen + FOOTER_V2_LEN <= len {
                return Some(PayloadInfo {
                    offset: len - FOOTER_V2_LEN - plen,
                    plen,
                    raw_size,
                    sha256: Some(sha),
                });
            }
            return None;
        }
    }
    if len >= FOOTER_V1_LEN {
        f.seek(SeekFrom::End(-(FOOTER_V1_LEN as i64))).ok()?;
        let mut foot = [0u8; 24];
        f.read_exact(&mut foot).ok()?;
        if &foot[16..24] == MAGIC_V1 {
            let plen = u64::from_le_bytes(foot[0..8].try_into().ok()?);
            let raw_size = u64::from_le_bytes(foot[8..16].try_into().ok()?);
            if plen > 0 && plen + FOOTER_V1_LEN <= len {
                return Some(PayloadInfo {
                    offset: len - FOOTER_V1_LEN - plen,
                    plen,
                    raw_size,
                    sha256: None,
                });
            }
        }
    }
    None
}

/// 校验 SHA-256（若有）并安全解压到 target；解压前会清理旧版 engine 目录残留（保留日志）。
/// 进度通过 `on_progress(0..=100)` 回调通知调用方，不再直接耦合 UI 窗口类型。
pub fn extract(
    exe: &Path,
    info: &PayloadInfo,
    target: &Path,
    on_progress: impl Fn(u32),
) -> io::Result<()> {
    let mut f = File::open(exe)?;
    f.seek(SeekFrom::Start(info.offset))?;

    // 解压前先独立做一次快速 SHA-256 校验（60MB 内存流式只需 ~50ms，杜绝先写半截坏文件）
    if let Some(expected) = info.sha256 {
        let mut hasher = Sha256::new();
        let mut limited = (&mut f).take(info.plen);
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = limited.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let actual = hasher.finalize();
        if actual != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "安装包完整性校验失败（SHA-256 不匹配），文件可能已损坏或被篡改",
            ));
        }
        f.seek(SeekFrom::Start(info.offset))?;
    }

    // 清理旧版残留（例如从 Python 版升级到原生 ONNX 版时释放 ~70MB 旧 engine/python）
    let old_engine = target.join("engine");
    if old_engine.is_dir() {
        let _ = fs::remove_dir_all(&old_engine);
    }
    fs::create_dir_all(target)?;

    let limited = f.take(info.plen);
    let gz = GzDecoder::new(limited);
    let mut ar = Archive::new(gz);

    let total = info.raw_size.max(1);
    let mut written: u64 = 0;
    for entry in ar.entries()? {
        let mut e = entry?;
        let p = e.path()?.to_path_buf();
        if p.components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            continue;
        }
        let out = target.join(&p);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        if e.header().entry_type().is_dir() {
            fs::create_dir_all(&out)?;
        } else {
            let mut w = File::create(&out)?;
            written += io::copy(&mut e, &mut w)?;
            let pct = ((written as f64 / total as f64) * 100.0).min(99.0) as u32;
            on_progress(pct);
        }
    }
    on_progress(100);
    Ok(())
}

#[allow(dead_code)]
pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

// ---------------------------------------------------------------------------
// 极简纯 Rust SHA-256（FIPS 180-4，零外部依赖）
// ---------------------------------------------------------------------------

pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len += data.len() as u64;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len * 8;
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let zeros = [0u8; 64];
            let pad = 64 - self.buf_len;
            self.update(&zeros[..pad]);
        }
        let zeros = [0u8; 64];
        let pad = 56 - self.buf_len;
        if pad > 0 {
            self.update(&zeros[..pad]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, &w) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        let mut h = Sha256::new();
        h.update(b"");
        assert_eq!(
            to_hex(&h.finalize()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h2 = Sha256::new();
        h2.update(b"abc");
        assert_eq!(
            to_hex(&h2.finalize()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn extract_rejects_tampered_sha256() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("cc_payload_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let fake_exe = dir.join("fake.exe");
        let target = dir.join("out");
        let payload = b"corrupted-payload-bytes";
        let bad_sha = [0xAAu8; 32];
        let mut f = File::create(&fake_exe).unwrap();
        f.write_all(b"MZ").unwrap();
        f.write_all(payload).unwrap();
        f.write_all(&(payload.len() as u64).to_le_bytes()).unwrap();
        f.write_all(&(payload.len() as u64).to_le_bytes()).unwrap();
        f.write_all(&bad_sha).unwrap();
        f.write_all(MAGIC_V2).unwrap();
        drop(f);

        let info = payload_info(&fake_exe).expect("footer parsed");
        assert_eq!(info.sha256, Some(bad_sha));
        let err = extract(&fake_exe, &info, &target, |_| {}).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(!target.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
