use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Networking::WinHttp::*;

use super::{QuotaError, QuotaErrorKind};

const MAX_BODY: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct HttpResponse {
    pub status: u16,
    pub body: String,
}

impl HttpResponse {
    pub(super) fn usage_json(&self, expired: &str) -> Result<serde_json::Value, QuotaError> {
        match self.status {
            200 => {
                let value = serde_json::from_str::<serde_json::Value>(&self.body)
                    .ok()
                    .filter(|v| v.is_object())
                    .ok_or_else(|| network("额度响应格式无效"))?;
                if value.get("error").is_some_and(|e| !e.is_null()) {
                    return Err(network("额度接口返回错误载荷"));
                }
                Ok(value)
            }
            401 | 403 => Err(QuotaError::new(QuotaErrorKind::TokenExpired, expired)),
            429 => Err(QuotaError::new(
                QuotaErrorKind::RateLimited,
                "请求过于频繁，请稍后重试",
            )),
            status => Err(network(format!("HTTP {status}"))),
        }
    }
}

fn network(message: impl Into<String>) -> QuotaError {
    QuotaError::new(QuotaErrorKind::Network, message)
}

fn winhttp_error() -> QuotaError {
    network(format!(
        "WinHTTP 错误 {}",
        std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or_default()
    ))
}

fn parse_url(url: &str, allowed_host: &str) -> Result<String, QuotaError> {
    if url.len() > 8192
        || !url.bytes().all(|b| b.is_ascii_graphic())
        || url.contains(['@', '\\', '#', '"', '<', '>'])
    {
        return Err(network("非法 URL"));
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| network("仅支持 HTTPS"))?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let host = rest[..end].strip_suffix(":443").unwrap_or(&rest[..end]);
    let tld = host.rsplit('.').next().unwrap_or_default();
    if !host.eq_ignore_ascii_case(allowed_host)
        || host.len() > 253
        || !host.contains('.')
        || tld.len() < 2
        || !tld.bytes().all(|b| b.is_ascii_alphabetic())
        || host.split('.').any(|part| {
            part.is_empty()
                || part.len() > 63
                || part.starts_with('-')
                || part.ends_with('-')
                || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(network("拒绝非指定域名或端口"));
    }
    let path = &rest[end..];
    let lower = path
        .split('?')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if lower.split('/').any(|s| matches!(s, "." | ".."))
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
    {
        return Err(network("非法 URL 路径"));
    }
    Ok(if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    })
}

fn validate_headers(headers: &[(&str, &str)]) -> Result<(), QuotaError> {
    for &(name, value) in headers {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(&b))
            || value.contains(['\r', '\n', '\0'])
        {
            return Err(network("非法请求头"));
        }
    }
    Ok(())
}

fn check(cancel: &AtomicBool) -> Result<(), QuotaError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(network("查询已取消"));
    }
    Ok(())
}

fn read_body(
    cancel: &AtomicBool,
    mut read: impl FnMut(&mut [u8]) -> Result<usize, QuotaError>,
) -> Result<Vec<u8>, QuotaError> {
    let mut body = Vec::new();
    let mut buf = [0; 8192];
    loop {
        check(cancel)?;
        let n = read(&mut buf)?;
        check(cancel)?;
        if n == 0 {
            return Ok(body);
        }
        if n > MAX_BODY - body.len() {
            return Err(network("额度响应超长"));
        }
        body.extend_from_slice(&buf[..n]);
    }
}

struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void) -> Result<Self, QuotaError> {
        if h.is_null() {
            return Err(winhttp_error());
        }
        Ok(Self(h))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub(crate) fn get_json(
    url: &str,
    allowed_host: &str,
    headers: &[(&str, &str)],
    cancel: &AtomicBool,
) -> Result<HttpResponse, QuotaError> {
    check(cancel)?;
    let path = parse_url(url, allowed_host)?;
    validate_headers(headers)?;
    // Synchronous handles stay on this worker and are dropped in reverse order.
    unsafe {
        let session = Handle::new(WinHttpOpen(
            windows_sys::core::w!("AgentBox/2"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        if WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 15_000) == 0 {
            return Err(winhttp_error());
        }
        let conn = Handle::new(WinHttpConnect(
            session.0,
            wide(allowed_host).as_ptr(),
            443,
            0,
        ))?;
        let req = Handle::new(WinHttpOpenRequest(
            conn.0,
            windows_sys::core::w!("GET"),
            wide(&path).as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let flags =
            WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
        if WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_DISABLE_FEATURE,
            (&raw const flags).cast(),
            size_of_val(&flags) as u32,
        ) == 0
        {
            return Err(winhttp_error());
        }
        for (name, value) in headers {
            let header = wide(&format!("{name}: {value}"));
            if WinHttpAddRequestHeaders(
                req.0,
                header.as_ptr(),
                (header.len() - 1) as u32,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            ) == 0
            {
                return Err(winhttp_error());
            }
        }
        check(cancel)?;
        if WinHttpSendRequest(req.0, null(), 0, null(), 0, 0, 0) == 0 {
            return Err(winhttp_error());
        }
        check(cancel)?;
        let mut code = 0u32;
        let mut len = size_of_val(&code) as u32;
        if WinHttpReceiveResponse(req.0, null_mut()) == 0
            || WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut code).cast(),
                &mut len,
                null_mut(),
            ) == 0
        {
            return Err(winhttp_error());
        }
        if !(100..=599).contains(&code) {
            return Err(network("非法 HTTP 状态码"));
        }
        let bytes = read_body(cancel, |buf| {
            let mut n = 0;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                return Err(winhttp_error());
            }
            Ok(n as usize)
        })?;
        let body = match String::from_utf8(bytes) {
            Ok(body) => body,
            Err(_) if code != 200 => String::new(),
            Err(_) => return Err(network("额度响应不是 UTF-8")),
        };
        Ok(HttpResponse {
            status: code as u16,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_null_errors_even_with_usage_fields() {
        let mut response = HttpResponse {
            status: 200,
            body: r#"{"error":"unauthorized","plan_type":"pro"}"#.into(),
        };
        assert_eq!(response.usage_json("").unwrap_err(), network("额度接口返回错误载荷"));
        response.body = r#"{"error":null,"plan_type":"pro"}"#.into();
        assert!(response.usage_json("").is_ok());
    }

    #[test]
    fn restricts_authority_and_path() {
        let host = "chatgpt.com";
        assert_eq!(
            parse_url("https://CHATGPT.com:443/x?q=1", host).unwrap(),
            "/x?q=1"
        );
        assert_eq!(parse_url("https://chatgpt.com", host).unwrap(), "/");
        for bad in [
            "127.1",
            "127.0.0.1",
            "[::1]",
            "0x7f000001",
            "evil@chatgpt.com",
            "chatgpt.com:444",
            ".bad.com",
        ] {
            assert!(parse_url(&format!("https://{bad}"), bad).is_err());
        }
        for url in [
            "http://chatgpt.com",
            "https://chatgpt.com.evil.com",
            "https://sub.chatgpt.com",
            "https://a@chatgpt.com",
            "https://chatgpt.com:8443",
        ] {
            assert!(parse_url(url, host).is_err());
        }
        for path in [
            "./x", "a/..", "..?x", "%2E.", "a%2Fb", "%5c", "\\", "#", "\"", "<", ">", "\n", "\0",
        ] {
            assert!(parse_url(&format!("https://chatgpt.com/{path}"), host).is_err());
        }
    }

    #[test]
    fn rejects_injected_headers_without_echoing_secrets() {
        assert!(validate_headers(&[("Authorization", "Bearer test")]).is_ok());
        for name in ["", " ", "X:", "X\r", "X\n", "X\0"] {
            assert!(validate_headers(&[(name, "test")]).is_err());
        }
        for value in ["secret\r", "secret\nX: new", "secret\0"] {
            let e = validate_headers(&[("Authorization", value)]).unwrap_err();
            assert!(!e.message.contains("secret"));
        }
    }

    #[test]
    fn bounds_body_and_checks_cancellation_between_reads() {
        let cancel = AtomicBool::new(false);
        for size in [0, MAX_BODY, MAX_BODY + 1] {
            let mut left = size;
            let result = read_body(&cancel, |buf| {
                let n = left.min(buf.len());
                left -= n;
                Ok(n)
            });
            if size <= MAX_BODY {
                assert_eq!(result.unwrap().len(), size);
            } else {
                assert!(result.is_err());
            }
        }
        let mut calls = 0;
        assert!(
            read_body(&cancel, |_| {
                calls += 1;
                cancel.store(true, Ordering::Relaxed);
                Ok(1)
            })
            .is_err()
        );
        assert_eq!(calls, 1);
        assert!(read_body(&cancel, |_| panic!()).is_err());
    }
}
