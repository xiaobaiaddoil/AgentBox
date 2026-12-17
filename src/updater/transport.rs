use super::*;
use std::{
    ffi::c_void,
    net::{IpAddr, ToSocketAddrs},
    ptr::{null, null_mut},
    time::Instant,
};
use windows_sys::Win32::Networking::WinHttp::*;

pub fn parse(url: &str) -> Result<(String, String)> {
    if url.len() > 8192
        || !url.bytes().all(|b| b.is_ascii_graphic())
        || url.contains(['\\', '#', '"', '<', '>'])
    {
        return Err("非法 URL".into());
    }
    let s = url.strip_prefix("https://").ok_or("仅支持 HTTPS")?;
    let end = s.find(['/', '?']).unwrap_or(s.len());
    let host = s[..end].to_ascii_lowercase();
    let tld = host.rsplit('.').next().unwrap_or("");
    if host.len() > 253
        || !host.contains('.')
        || tld.len() < 2
        || !tld.bytes().all(|b| b.is_ascii_alphabetic())
        || matches!(
            tld,
            "localhost" | "local" | "lan" | "internal" | "home" | "intranet" | "arpa"
        )
        || host.split('.').any(|p| {
            p.is_empty()
                || p.len() > 63
                || p.starts_with('-')
                || p.ends_with('-')
                || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err("拒绝凭据、IP、内部域名或非标准端口".into());
    }
    let path = &s[end..];
    let normalized_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let path_only = normalized_path.split('?').next().unwrap_or("");
    let path_lower = path_only.to_ascii_lowercase();
    if path_only
        .split('/')
        .any(|seg| seg == "." || seg == "..")
        || path_lower.contains("%2e")
        || path_lower.contains("%2f")
        || path_lower.contains("%5c")
    {
        return Err("URL 路径含非法目录穿越或编码分隔符".into());
    }
    Ok((host, normalized_path))
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !matches!(
                (a, b, c),
                (0 | 10 | 127, _, _)
                    | (100, 64..=127, _)
                    | (169, 254, _)
                    | (172, 16..=31, _)
                    | (192, 0, 0)
                    | (192, 88, 99)
                    | (192, 168, _)
                    | (198, 18 | 19, _)
                    | (224.., _, _)
            ) && !v.is_documentation()
        }
        IpAddr::V6(v) => {
            let [a, b, ..] = v.segments();
            (0x2000..0x4000).contains(&a)
                && a != 0x2002
                && !(a == 0x2001 && (b <= 0x1ff || b == 0xdb8))
                && !(a == 0x3fff && b <= 0x0fff)
        }
    }
}

const CLAUDE_CODE_GCS_BUCKET_PREFIX: &str =
    "/claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/";

pub fn allowed(url: &str, hosts: &[&str]) -> Result<(String, String)> {
    let (host, path) = parse(url)?;
    if !hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
        return Err("域名不在允许列表".into());
    }
    if host == "storage.googleapis.com"
        && !(path.starts_with("/antigravity-public/")
            || path.starts_with(CLAUDE_CODE_GCS_BUCKET_PREFIX))
    {
        return Err("非官方存储桶".into());
    }
    Ok((host, path))
}
fn redirect(host: &str, location: &str, hop: usize, hosts: &[&str]) -> Result<String> {
    if hop >= 5 || location.starts_with("//") {
        return Err("拒绝重定向".into());
    }
    let url = if location.starts_with('/') {
        format!("https://{host}{location}")
    } else {
        location.into()
    };
    allowed(&url, hosts)?;
    Ok(url)
}

struct Handle(*mut c_void);
impl Handle {
    fn new(h: *mut c_void) -> Result<Self> {
        if h.is_null() {
            Err(error())
        } else {
            Ok(Self(h))
        }
    }
    fn header(&self, id: u32) -> Option<String> {
        let mut buf = [0u16; 8193];
        let mut len = size_of_val(&buf) as u32;
        if unsafe {
            WinHttpQueryHeaders(
                self.0,
                id,
                null(),
                buf.as_mut_ptr().cast(),
                &mut len,
                null_mut(),
            )
        } == 0
        {
            return None;
        }
        String::from_utf16(&buf[..len as usize / 2]).ok()
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn error() -> String {
    std::io::Error::last_os_error().to_string()
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消".into());
    }
    Ok(())
}
const MAX_DOWNLOAD_DURATION: std::time::Duration = std::time::Duration::from_secs(600);

pub fn stream(
    mut read: impl FnMut(&mut [u8]) -> Result<usize>,
    total: Option<u64>,
    limit: u64,
    cancel: &AtomicBool,
    mut write: impl FnMut(&[u8], Progress) -> Result<()>,
) -> Result<()> {
    if total.is_some_and(|n| n > limit) {
        return Err("响应超长".into());
    }
    let mut buf = vec![0; BUFFER];
    let start = Instant::now();
    let mut downloaded = 0;
    loop {
        check(cancel)?;
        if start.elapsed() > MAX_DOWNLOAD_DURATION {
            return Err("下载总耗时超时".into());
        }
        let n = read(&mut buf)?;
        check(cancel)?;
        if n == 0 {
            break;
        }
        downloaded += n as u64;
        if downloaded > limit || total.is_some_and(|t| downloaded > t) {
            return Err("响应超长".into());
        }
        write(
            &buf[..n],
            Progress {
                downloaded,
                total,
                bytes_per_second: (downloaded as f64 / start.elapsed().as_secs_f64().max(0.001))
                    as u64,
            },
        )?;
    }
    if downloaded == 0 || total.is_some_and(|n| n != downloaded) {
        return Err("响应不完整".into());
    }
    Ok(())
}

fn public_address(host: &str) -> Result<Vec<u16>> {
    let addresses: Vec<_> = (host, 443)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|addr| !public(addr.ip())) {
        return Err("非公网地址".into());
    }
    let address = addresses
        .iter()
        .find(|a| a.is_ipv4())
        .unwrap_or(&addresses[0]);
    Ok(wide(&address.ip().to_string()))
}

pub fn pin_public_dns(t: &Target) -> bool {
    t.custom.as_ref().is_some_and(|spec| spec.url.is_some())
}

// Handles live on this worker only. Cancellation is sampled between synchronous reads.
pub fn get(
    url: &str,
    hosts: &[&str],
    pin_public_dns: bool,
    limit: u64,
    cancel: &AtomicBool,
    write: impl FnMut(&[u8], Progress) -> Result<()>,
) -> Result<String> {
    let mut url = url.to_string();
    check(cancel)?;
    unsafe {
        let access_type = if pin_public_dns {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        };
        let session = Handle::new(WinHttpOpen(
            windows_sys::core::w!("AgentBox/2"),
            access_type,
            null(),
            null(),
            0,
        ))?;
        if WinHttpSetTimeouts(session.0, 15000, 15000, 30000, 30000) == 0 {
            return Err(error());
        }
        for hop in 0..=5 {
            check(cancel)?;
            let (host, path) = allowed(&url, hosts)?;
            let conn = Handle::new(WinHttpConnect(session.0, wide(&host).as_ptr(), 443, 0))?;
            let req = Handle::new(WinHttpOpenRequest(
                conn.0,
                windows_sys::core::w!("GET"),
                wide(&path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            let flags = WINHTTP_DISABLE_REDIRECTS
                | WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_AUTHENTICATION;
            if pin_public_dns {
                let resolved = public_address(&host)?;
                if WinHttpSetOption(
                    req.0,
                    WINHTTP_OPTION_RESOLUTION_HOSTNAME,
                    resolved.as_ptr().cast(),
                    ((resolved.len() - 1) * 2) as u32,
                ) == 0
                {
                    return Err(error());
                }
            }
            if WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&raw const flags).cast(),
                4,
            ) == 0
                || WinHttpSendRequest(req.0, null(), 0, null(), 0, 0, 0) == 0
                || WinHttpReceiveResponse(req.0, null_mut()) == 0
            {
                return Err(error());
            }
            match req.header(WINHTTP_QUERY_STATUS_CODE).as_deref() {
                Some("301" | "302" | "303" | "307" | "308") => {
                    url = redirect(
                        &host,
                        &req.header(WINHTTP_QUERY_LOCATION).ok_or("缺少重定向地址")?,
                        hop,
                        hosts,
                    )?;
                    continue;
                }
                Some("200") => {}
                code => return Err(format!("HTTP {code:?}")),
            }
            let total = req
                .header(WINHTTP_QUERY_CONTENT_LENGTH)
                .map(|s| s.parse::<u64>().map_err(|_| "非法长度"))
                .transpose()?;
            stream(
                |buf| {
                    let mut n = 0;
                    if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n)
                        == 0
                    {
                        return Err(error());
                    }
                    Ok(n as usize)
                },
                total,
                limit,
                cancel,
                write,
            )?;
            return Ok(url);
        }
    }
    Err("重定向过多".into())
}

pub fn metadata(url: &str, cancel: &AtomicBool) -> Result<String> {
    let (host, _) = parse(url)?;
    let mut data = Vec::new();
    get(url, &[&host], false, LIMIT as u64, cancel, |b, _| {
        data.extend_from_slice(b);
        Ok(())
    })?;
    String::from_utf8(data).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_custom_direct_links_pin_public_addresses() {
        let cfg: AppConfig = serde_json::from_value(serde_json::json!({
            "customUpdaterItems": [
                {"id":"direct","url":"https://downloads.cursor.com/a.exe",
                    "installer":"inno","exePath":r"D:\Tools\App.exe"},
                {"id":"git","repo":"a/b","assetPattern":"a.exe",
                    "installer":"inno","exePath":r"D:\Tools\App.exe"},
                {"id":"npm","package":"pkg"}
            ]
        }))
        .unwrap();
        let catalog = UpdateCatalog::new(&cfg);
        assert!(catalog.disabled.is_empty());
        for t in catalog.targets {
            assert_eq!(pin_public_dns(&t), t.id() == "direct");
        }
        for ip in ["198.18.0.0", "198.19.255.255"] {
            assert!(!public(ip.parse().unwrap()));
        }
    }
    #[test]
    fn denies_credentials_ambiguous_hosts_and_private_addresses() {
        for url in [
            "http://test.com",
            "https://a@evil.com",
            "https://user:x@test.com",
            "https://localhost/a",
            "https://a.local",
            "https://[::1]",
            "https://169.254.169.254",
            "https://127.1",
            "https://0x7f000001",
            "https://test.com\\@evil.com",
            "https://site.com:443/x",
            "https://site.com/\nx",
        ] {
            assert!(parse(url).is_err(), "{url}");
        }
        for ip in [
            "127.0.0.1",
            "0.0.0.0",
            "10.1.1.1",
            "100.64.1.1",
            "172.31.1.1",
            "192.0.0.1",
            "192.88.99.1",
            "192.168.1.1",
            "::1",
            "fe80::1",
            "fc00::1",
            "3fff::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        assert!(public("8.8.8.8".parse().unwrap()));
        assert!(public("192.0.1.1".parse().unwrap()));

        // Path traversal & encoded separators blocked in URL path, but signed query strings preserved
        for bad_path in [
            "https://storage.googleapis.com/antigravity-public/../evil/a.exe",
            "https://storage.googleapis.com/antigravity-public/./a.exe",
            "https://storage.googleapis.com/antigravity-public/%2e%2e/evil/a.exe",
            "https://storage.googleapis.com/antigravity-public/foo%2fbar.exe",
            "https://storage.googleapis.com/antigravity-public/foo%5cbar.exe",
        ] {
            assert!(parse(bad_path).is_err(), "{bad_path}");
        }
        assert!(
            parse("https://storage.googleapis.com/antigravity-public/a.exe?sig=abc%2fdef%2e123")
                .is_ok()
        );
        // GCS bucket allowlist must pin exact Anthropic bucket prefix
        assert!(
            allowed(
                "https://storage.googleapis.com/claude-code-dist-evil/claude.exe",
                &["storage.googleapis.com"]
            )
            .is_err()
        );
        assert!(
            allowed(
                "https://storage.googleapis.com/claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/claude-code-releases/1.0.0/win32-x64/claude.exe",
                &["storage.googleapis.com"]
            )
            .is_ok()
        );
    }
    #[test]
    fn allowlist_applies_to_every_hop() {
        let host = "github.com";
        let asset = "https://release-assets.githubusercontent.com/file";
        let hosts = [host, "release-assets.githubusercontent.com"];
        assert!(redirect(host, asset, 4, &hosts).is_ok());
        assert!(redirect(host, asset, 5, &hosts).is_err());
        assert!(redirect(host, asset, 0, &[host]).is_err());
        for url in [
            "https://github.com.evil.com/x",
            "//evil.com",
            "http://github.com",
            "https://github.com@evil.com",
        ] {
            assert!(redirect(host, url, 1, &hosts).is_err());
        }
        assert_eq!(
            redirect(host, "/x", 0, &hosts).unwrap(),
            "https://github.com/x"
        );
    }
    #[test]
    fn streaming_progress_size_and_cancellation() {
        let cancel = AtomicBool::new(false);
        let mut events = vec![];
        let mut chunks = [BUFFER, 1, 0].into_iter();
        stream(
            |b| {
                assert_eq!(b.len(), 65536);
                Ok(chunks.next().unwrap())
            },
            Some(65537),
            LIMIT as u64,
            &cancel,
            |_, p| {
                events.push(p);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].downloaded, 65537);
        assert_eq!(events[1].total, Some(65537));
        let mut reads = 0;
        assert!(
            stream(
                |_| {
                    reads += 1;
                    Ok(2)
                },
                None,
                10,
                &cancel,
                |_, _| {
                    cancel.store(true, Ordering::Relaxed);
                    Ok(())
                }
            )
            .is_err()
        );
        assert_eq!(reads, 1);
    }
    #[test]
    fn metadata_limit_and_short_read() {
        let c = AtomicBool::new(false);
        assert!(stream(|_| panic!(), Some(4194305), LIMIT as u64, &c, |_, _| Ok(())).is_err());
        assert!(stream(|_| Ok(BUFFER), None, LIMIT as u64, &c, |_, _| Ok(())).is_err());
        assert!(stream(|_| Ok(0), Some(3), 10, &c, |_, _| Ok(())).is_err());
    }
}
