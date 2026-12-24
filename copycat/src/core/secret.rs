//! API Key 的本地保护：Windows DPAPI（CryptProtectData / CryptUnprotectData）。
//!
//! 密文只有当前 Windows 用户能解开；把 config.txt 拷给别人或换机器是解不开的
//! （这时 AI 视为未配置，重新填一次 Key 即可）。配置里存 base64 的密文字符串。

use base64::Engine as _;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
};

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

/// 明文 → base64(DPAPI 密文)。空字符串返回空字符串。
pub fn protect(plain: &str) -> Result<String, String> {
    if plain.is_empty() {
        return Ok(String::new());
    }
    unsafe {
        let input = blob(plain.as_bytes());
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .map_err(|e| format!("DPAPI 加密失败: {e}"))?;
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize);
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let _ = LocalFree(HLOCAL(out.pbData as *mut core::ffi::c_void));
        Ok(b64)
    }
}

/// base64(DPAPI 密文) → 明文。解不开（换用户/换机器/内容损坏）返回 Err。
pub fn unprotect(b64: &str) -> Result<String, String> {
    if b64.trim().is_empty() {
        return Ok(String::new());
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|_| "密文不是有效的 base64".to_string())?;
    unsafe {
        let input = blob(&raw);
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .map_err(|e| format!("DPAPI 解密失败（可能换了 Windows 用户或机器）: {e}"))?;
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize);
        let s = String::from_utf8(bytes.to_vec()).map_err(|_| "解密内容不是 UTF-8".to_string())?;
        let _ = LocalFree(HLOCAL(out.pbData as *mut core::ffi::c_void));
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip() {
        let secret = "sk-test-测试-1234567890";
        let enc = protect(secret).expect("protect");
        assert!(!enc.is_empty());
        assert_ne!(enc, secret);
        let back = unprotect(&enc).expect("unprotect");
        assert_eq!(back, secret);
    }

    #[test]
    fn dpapi_empty_and_garbage() {
        assert_eq!(protect("").unwrap(), "");
        assert_eq!(unprotect("").unwrap(), "");
        assert!(unprotect("not-base64!!!").is_err());
        assert!(unprotect("aGVsbG8gd29ybGQ=").is_err()); // 合法 base64 但不是 DPAPI 密文
    }
}
