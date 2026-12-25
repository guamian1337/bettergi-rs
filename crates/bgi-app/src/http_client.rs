//! 基于 Windows 原生 WinHTTP 的同步 HTTP(S) 客户端与加密编码工具。
//!
//! 直接使用 Windows SChannel 与系统代理，无需额外 TLS/HTTP 三方依赖。

#![allow(unsafe_op_in_unsafe_fn)]

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::time::{Duration, Instant};

const USER_AGENT: &str = concat!("BetterGI-Rust/", env!("CARGO_PKG_VERSION"));

fn apply_timeouts(session: *mut c_void, timeout_ms: u32) {
    let timeout_bytes = timeout_ms.to_ne_bytes();
    unsafe {
        for (name, opt) in [
            ("connect", WINHTTP_OPTION_CONNECT_TIMEOUT),
            ("send", WINHTTP_OPTION_SEND_TIMEOUT),
            ("receive", WINHTTP_OPTION_RECEIVE_TIMEOUT),
        ] {
            if let Err(err) = WinHttpSetOption(Some(session), opt, Some(&timeout_bytes)) {
                tracing::warn!("设置 WinHTTP {name} 超时 ({timeout_ms}ms) 失败: {err}");
            }
        }
    }
}

fn format_headers(headers: &BTreeMap<String, String>, has_body: bool) -> Result<String, String> {
    let mut has_content_type = false;
    let mut header_block = String::new();
    for (k, v) in headers {
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let val = v.trim();
        if key.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
            || val.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
        {
            return Err(format!("HTTP 请求头包含非法控制字符 (CRLF/NUL): {key}"));
        }
        if key.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        header_block.push_str(key);
        header_block.push_str(": ");
        header_block.push_str(val);
        header_block.push_str("\r\n");
    }
    if has_body && !has_content_type {
        header_block.push_str("Content-Type: application/json; charset=utf-8\r\n");
    }
    Ok(header_block)
}

use windows::Win32::Networking::WinHttp::{
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_CONNECT_TIMEOUT, WINHTTP_OPTION_RECEIVE_TIMEOUT, WINHTTP_OPTION_SEND_TIMEOUT,
    WINHTTP_QUERY_RAW_HEADERS_CRLF, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders,
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption,
};
use windows::core::PCWSTR;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status_code: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl HttpResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status_code)
    }
}

struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn new(raw: *mut c_void, context: &str) -> Result<Self, String> {
        if raw.is_null() {
            return Err(format!(
                "{context} 失败: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self(raw))
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct CrackedUrl {
    host: String,
    path_and_query: String,
    port: u16,
    https: bool,
}

fn crack_url(url: &str) -> Result<CrackedUrl, String> {
    let trimmed = url.trim();
    let wide = to_wide_null(trimmed);
    if wide.len() <= 1 {
        return Err("URL 不能为空".to_string());
    }
    let mut host_buf = vec![0u16; 512];
    let mut path_buf = vec![0u16; 4096];
    let mut extra_buf = vec![0u16; 4096];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: windows::core::PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: windows::core::PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        lpszExtraInfo: windows::core::PWSTR(extra_buf.as_mut_ptr()),
        dwExtraInfoLength: extra_buf.len() as u32,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&wide[..wide.len() - 1], 0, &mut comps)
            .map_err(|e| format!("解析 URL 失败 ({url}): {e}"))?;
    }
    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    if host.is_empty() {
        return Err(format!("URL 缺少主机名: {url}"));
    }
    let path = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    let extra = String::from_utf16_lossy(&extra_buf[..comps.dwExtraInfoLength as usize]);
    let mut path_and_query = format!("{path}{extra}");
    if path_and_query.is_empty() {
        path_and_query = "/".to_string();
    }
    // INTERNET_SCHEME_HTTPS = 2
    let https = comps.nScheme.0 == 2 || trimmed.to_ascii_lowercase().starts_with("https://");
    let port = if comps.nPort == 0 {
        if https { 443 } else { 80 }
    } else {
        comps.nPort
    };
    Ok(CrackedUrl {
        host,
        path_and_query,
        port,
        https,
    })
}

pub fn send_request(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: &BTreeMap<String, String>,
    timeout_ms: u32,
) -> Result<HttpResponse, String> {
    let parsed = crack_url(url)?;
    let method_upper = method.trim().to_ascii_uppercase();
    if method_upper.is_empty() {
        return Err("HTTP method 不能为空".to_string());
    }

    let ua_wide = to_wide_null(USER_AGENT);
    let session = WinHttpHandle::new(
        unsafe {
            WinHttpOpen(
                PCWSTR(ua_wide.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        },
        "WinHttpOpen",
    )?;

    let deadline = (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms as u64));
    apply_timeouts(session.0, timeout_ms);

    let host_wide = to_wide_null(&parsed.host);
    let connect = WinHttpHandle::new(
        unsafe { WinHttpConnect(session.0, PCWSTR(host_wide.as_ptr()), parsed.port, 0) },
        "WinHttpConnect",
    )?;

    let verb_wide = to_wide_null(&method_upper);
    let obj_wide = to_wide_null(&parsed.path_and_query);
    let flags = if parsed.https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request = WinHttpHandle::new(
        unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR(verb_wide.as_ptr()),
                PCWSTR(obj_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        },
        "WinHttpOpenRequest",
    )?;

    let header_block = format_headers(headers, body.is_some())?;
    if !header_block.is_empty() {
        let header_wide = to_wide_null(&header_block);
        unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                &header_wide[..header_wide.len() - 1],
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|e| format!("设置 HTTP 请求头失败: {e}"))?;
        }
    }

    let payload = body.map(|s| s.as_bytes());
    let (data_ptr, data_len) = match payload {
        Some(bytes) => (Some(bytes.as_ptr() as *const c_void), bytes.len() as u32),
        None => (None, 0),
    };

    unsafe {
        WinHttpSendRequest(
            request.0,
            None,
            data_ptr,
            data_len,
            data_len,
            0,
        )
        .map_err(|e| format!("发送 HTTP 请求失败 ({url}): {e}"))?;

        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("接收 HTTP 响应失败 ({url}): {e}"))?;
    }

    let status_code = query_status_code(request.0)?;
    let resp_headers = query_raw_headers(request.0);
    let resp_body = read_response_body(request.0, deadline)?;

    Ok(HttpResponse {
        status_code,
        headers: resp_headers,
        body: resp_body,
    })
}

fn query_status_code(request: *mut c_void) -> Result<u16, String> {
    let mut buf = [0u16; 16];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("读取状态码失败: {e}"))?;
    }
    let chars = (len as usize) / 2;
    let text = String::from_utf16_lossy(&buf[..chars]);
    text.trim()
        .parse::<u16>()
        .map_err(|e| format!("解析状态码失败 ({text}): {e}"))
}

fn query_raw_headers(request: *mut c_void) -> BTreeMap<String, String> {
    let mut len = 0u32;
    let _ = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            PCWSTR::null(),
            None,
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if len == 0 {
        return BTreeMap::new();
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2)];
    let ok = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if ok.is_err() {
        return BTreeMap::new();
    }
    let chars = (len as usize) / 2;
    let raw = String::from_utf16_lossy(&buf[..chars]);
    let mut map = BTreeMap::new();
    for line in raw.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if !key.is_empty() {
                map.entry(key.to_string())
                    .or_insert_with(|| v.trim().to_string());
            }
        }
    }
    map
}

pub fn http_get_bytes(url: &str, timeout_ms: u32) -> Result<Vec<u8>, String> {
    let parsed = crack_url(url)?;
    let ua_wide = to_wide_null(USER_AGENT);
    let session = WinHttpHandle::new(
        unsafe {
            WinHttpOpen(
                PCWSTR(ua_wide.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        },
        "WinHttpOpen",
    )?;
    let deadline = (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms as u64));
    apply_timeouts(session.0, timeout_ms);
    let host_wide = to_wide_null(&parsed.host);
    let connect = WinHttpHandle::new(
        unsafe { WinHttpConnect(session.0, PCWSTR(host_wide.as_ptr()), parsed.port, 0) },
        "WinHttpConnect",
    )?;
    let verb_wide = to_wide_null("GET");
    let obj_wide = to_wide_null(&parsed.path_and_query);
    let flags = if parsed.https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request = WinHttpHandle::new(
        unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR(verb_wide.as_ptr()),
                PCWSTR(obj_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        },
        "WinHttpOpenRequest",
    )?;
    unsafe {
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| format!("发送 HTTP 请求失败 ({url}): {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("接收 HTTP 响应失败 ({url}): {e}"))?;
    }
    let status = query_status_code(request.0)?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP 下载失败 (status={status}): {url}"));
    }
    read_response_bytes(request.0, 256 * 1024 * 1024, deadline)
}

fn read_response_bytes(
    request: *mut c_void,
    max_bytes: usize,
    deadline: Option<Instant>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            return Err("HTTP 响应读取总超时".to_string());
        }
        let mut avail = 0u32;
        unsafe {
            WinHttpQueryDataAvailable(request, &mut avail)
                .map_err(|e| format!("查询响应数据长度失败: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let mut chunk = vec![0u8; avail as usize];
        let mut read = 0u32;
        unsafe {
            WinHttpReadData(
                request,
                chunk.as_mut_ptr() as *mut c_void,
                avail,
                &mut read,
            )
            .map_err(|e| format!("读取响应体失败: {e}"))?;
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..read as usize]);
        if out.len() > max_bytes {
            return Err(format!("HTTP 响应体超过 {} MiB 上限", max_bytes / (1024 * 1024)));
        }
    }
    Ok(out)
}

fn read_response_body(request: *mut c_void, deadline: Option<Instant>) -> Result<String, String> {
    let out = read_response_bytes(request, 16 * 1024 * 1024, deadline)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{:02X}", byte)),
        }
    }
    out
}

pub fn hmac_sha256_base64(secret: &str, message: &str) -> String {
    base64_encode(&hmac_sha256(secret.as_bytes(), message.as_bytes()))
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    let mut digest = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut o_pad = [0x5cu8; 64];
    let mut i_pad = [0x36u8; 64];
    for i in 0..64 {
        o_pad[i] ^= k_block[i];
        i_pad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    inner.extend_from_slice(&i_pad);
    inner.extend_from_slice(data);
    let inner_hash = sha256(&inner);

    let mut outer = Vec::with_capacity(64 + 32);
    outer.extend_from_slice(&o_pad);
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc4231_case1() {
        let key = std::str::from_utf8(&[0x0bu8; 20]).unwrap();
        let digest = hmac_sha256(key.as_bytes(), b"Hi There");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn url_encode_escapes_reserved_characters() {
        assert_eq!(url_encode("a+b/c=d 1"), "a%2Bb%2Fc%3Dd%201");
    }

    #[test]
    fn user_agent_tracks_package_version() {
        assert!(USER_AGENT.ends_with(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn format_headers_rejects_crlf_and_nul() {
        let mut bad_val = BTreeMap::new();
        bad_val.insert("X-Test".to_string(), "ok\r\nInjected: 1".to_string());
        assert!(format_headers(&bad_val, false).is_err());

        let mut bad_key = BTreeMap::new();
        bad_key.insert("X-Bad\nName".to_string(), "val".to_string());
        assert!(format_headers(&bad_key, false).is_err());

        let mut bad_nul = BTreeMap::new();
        bad_nul.insert("X-Nul".to_string(), "a\0b".to_string());
        assert!(format_headers(&bad_nul, false).is_err());

        let mut ok = BTreeMap::new();
        ok.insert("X-Ok".to_string(), "value".to_string());
        let formatted = format_headers(&ok, true).expect("valid header");
        assert!(formatted.contains("X-Ok: value\r\n"));
        assert!(formatted.contains("Content-Type: application/json; charset=utf-8\r\n"));
    }
}
