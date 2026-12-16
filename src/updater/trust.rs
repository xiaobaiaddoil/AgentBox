use super::*;
use std::{
    fs::File,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    ptr,
};
use windows_sys::Win32::Security::{Cryptography::*, WinTrust::*};

pub(super) struct Hash(BCRYPT_HASH_HANDLE, usize);
impl Hash {
    pub fn new(large: bool) -> Result<Self> {
        let mut h = ptr::null_mut();
        let alg = if large {
            BCRYPT_SHA512_ALG_HANDLE
        } else {
            BCRYPT_SHA256_ALG_HANDLE
        };
        if unsafe { BCryptCreateHash(alg, &mut h, ptr::null_mut(), 0, ptr::null(), 0, 0) } != 0 {
            return Err("BCryptCreateHash".into());
        }
        Ok(Self(h, if large { 64 } else { 32 }))
    }
    pub fn add(&mut self, bytes: &[u8]) -> Result<()> {
        if unsafe {
            BCryptHashData(
                self.0,
                bytes.as_ptr(),
                bytes.len().try_into().map_err(|_| "数据过长")?,
                0,
            )
        } != 0
        {
            return Err("BCryptHashData".into());
        }
        Ok(())
    }
    pub fn finish(self) -> Result<Vec<u8>> {
        let mut bytes = vec![0; self.1];
        if unsafe { BCryptFinishHash(self.0, bytes.as_mut_ptr(), self.1 as u32, 0) } != 0 {
            return Err("BCryptFinishHash".into());
        }
        Ok(bytes)
    }
}
impl Drop for Hash {
    fn drop(&mut self) {
        unsafe {
            BCryptDestroyHash(self.0);
        }
    }
}

pub fn hex(text: &str, len: usize) -> Result<Vec<u8>> {
    if text.len() != len * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("摘要长度或格式错误".into());
    }
    (0..len)
        .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string()))
        .collect()
}
pub fn sha512_base64(s: &str) -> Result<Vec<u8>> {
    if s.len() != 88 || !s.ends_with("==") {
        return Err("无效的 SHA-512".into());
    }
    let mut out = vec![];
    let (mut buf, mut bits) = (0u32, 0);
    for b in s.bytes().take(86) {
        let n = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("无效 Base64".into()),
        };
        buf = (buf << 6) | n as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8)
        }
    }
    if buf & 15 != 0 {
        return Err("非规范 Base64".into());
    }
    Ok(out)
}

// Read the leaf of the chain WinVerifyTrust actually accepted, never a timestamp or
// an unrelated certificate embedded alongside the signed message.
unsafe fn signer(data: &WINTRUST_DATA) -> Option<String> {
    unsafe {
        if data.hWVTStateData.is_null() {
            return None;
        }
        let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
        if provider.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() {
            return None;
        }
        let cert = WTHelperGetProvCertFromChain(signer, 0).as_ref()?.pCert;
        if cert.is_null() {
            return None;
        }
        let oid = szOID_COMMON_NAME.cast();
        let n = CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, oid, ptr::null_mut(), 0);
        if !(2..=1024).contains(&n) {
            return None;
        }
        let mut name = vec![0; n as usize];
        if CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, oid, name.as_mut_ptr(), n) != n {
            return None;
        }
        String::from_utf16(&name[..name.len() - 1]).ok()
    }
}
pub fn publisher(path: &Path, file: &File) -> Option<String> {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let mut info = WINTRUST_FILE_INFO {
            cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: wide.as_ptr(),
            hFile: file.as_raw_handle(),
            pgKnownSubject: ptr::null_mut(),
        };
        let mut data: WINTRUST_DATA = std::mem::zeroed();
        data.cbStruct = size_of::<WINTRUST_DATA>() as u32;
        data.dwUIChoice = WTD_UI_NONE;
        data.fdwRevocationChecks = WTD_REVOKE_WHOLECHAIN;
        data.dwProvFlags = WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_DISABLE_MD2_MD4;
        data.dwUnionChoice = WTD_CHOICE_FILE;
        data.Anonymous.pFile = &mut info;
        data.dwStateAction = WTD_STATEACTION_VERIFY;
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let status = WinVerifyTrust(-1isize as _, &mut action, (&raw mut data).cast());
        let subject = if status == 0 { signer(&data) } else { None };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(-1isize as _, &mut action, (&raw mut data).cast());
        subject
    }
}

pub fn verdict(
    expected: Option<&[u8]>,
    actual: &[u8],
    publisher: Option<&str>,
    subject: Option<&str>,
    identity: bool,
    npm: bool,
) -> Verification {
    use Verification::*;
    if !identity {
        return ProductIdentityMismatch;
    }
    if expected.is_some_and(|h| h != actual) {
        return HashMismatch;
    }
    if npm {
        return if expected.is_some_and(|h| h.len() == 64) {
            Verified
        } else {
            Unverifiable
        };
    }
    let Some(p) = publisher else {
        return Unverifiable;
    };
    match subject {
        None => SignatureInvalid,
        Some(s) if !p.eq_ignore_ascii_case(s) => PublisherMismatch,
        _ => Verified,
    }
}
