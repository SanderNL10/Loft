//! SHA-256 through the Windows BCrypt API.

use std::fs;
use std::io::Read;
use std::path::Path;
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
    BCryptHashData, BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALGORITHM,
};

/// Lowercase hex SHA-256 of a file, read in small pieces.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    sha256_stream(fs::File::open(path).map_err(|e| format!("Could not open file: {e}"))?)
}

fn sha256_stream(mut source: impl Read) -> Result<String, String> {
    let mut alg = BCRYPT_ALG_HANDLE::default();
    if unsafe { BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, None, Default::default()) }.is_err() {
        return Err("Could not open SHA-256 provider".to_string());
    }
    let mut hash = BCRYPT_HASH_HANDLE::default();
    let mut digest = [0u8; 32];
    let created = unsafe { BCryptCreateHash(alg, &mut hash, None, None, 0) }.is_ok();
    let result = if created {
        let mut feed = || -> Result<(), String> {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = source.read(&mut buf).map_err(|e| format!("Read error during SHA-256: {e}"))?;
                if n == 0 {
                    break;
                }
                if unsafe { BCryptHashData(hash, &buf[..n], 0) }.is_err() {
                    return Err("SHA-256 update failed".to_string());
                }
            }
            if unsafe { BCryptFinishHash(hash, &mut digest, 0) }.is_err() {
                return Err("SHA-256 calculation failed".to_string());
            }
            Ok(())
        };
        let fed = feed();
        let _ = unsafe { BCryptDestroyHash(hash) };
        fed
    } else {
        Err("Could not create SHA-256 hash".to_string())
    };
    let _ = unsafe { BCryptCloseAlgorithmProvider(alg, 0) };
    result?;
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Accepts a 64-digit hex checksum, with or without a `sha256:` prefix, and lowercases it.
pub(crate) fn normalize_sha256(raw: &str) -> Option<String> {
    let hex = raw.trim().strip_prefix("sha256:").unwrap_or(raw.trim());
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bcrypt_sha256_matches_standard_vector() {
        let h = sha256_stream(&b"abc"[..]).expect("BCrypt SHA-256 should succeed");
        assert_eq!(
            h,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
