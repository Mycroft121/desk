// 极简 HTTP 客户端 —— 直接包 WinHTTP
//
// 为什么不用 reqwest / ureq：
//   两者都要 TLS 后端，rustls 拉 ring（C 代码）→ 需要 cc1.exe；
//   native-tls 走 openssl-sys / schannel 也一样要 C 工具链。
//   本机是 GNU target 且没有完整 MinGW GCC，编译必失败。
//
// WinHTTP 是 Windows 自带的，零依赖、走系统代理设置（企业环境友好）。

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(
        agent: *const u16,
        access_type: u32,
        proxy: *const u16,
        bypass: *const u16,
        flags: u32,
    ) -> *mut c_void;
    fn WinHttpCloseHandle(h: *mut c_void) -> i32;
    fn WinHttpConnect(
        session: *mut c_void,
        server: *const u16,
        port: u16,
        reserved: u32,
    ) -> *mut c_void;
    fn WinHttpOpenRequest(
        connect: *mut c_void,
        verb: *const u16,
        object: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept_types: *const *const u16,
        flags: u32,
    ) -> *mut c_void;
    fn WinHttpSendRequest(
        request: *mut c_void,
        headers: *const u16,
        headers_len: u32,
        optional: *mut c_void,
        optional_len: u32,
        total_len: u32,
        context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(
        request: *mut c_void,
        info_level: u32,
        name: *const u16,
        buffer: *mut c_void,
        buffer_len: *mut u32,
        index: *mut u32,
    ) -> i32;
    fn WinHttpReadData(
        request: *mut c_void,
        buffer: *mut c_void,
        to_read: u32,
        read: *mut u32,
    ) -> i32;
    fn WinHttpSetTimeouts(
        handle: *mut c_void,
        resolve: i32,
        connect: i32,
        send: i32,
        receive: i32,
    ) -> i32;
    fn WinHttpSetOption(handle: *mut c_void, option: u32, buf: *mut c_void, len: u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
// 关闭自动重定向：OAuth 网关会 302 到登录页，我们要自己看状态码
const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
const WINHTTP_OPTION_DISABLE_FEATURE: u32 = 63;
const WINHTTP_DISABLE_REDIRECTS: u32 = 2;

pub struct Response {
    pub status: u16,
    pub body: String,
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// 拆 URL → (是否 https, host, port, path+query)
fn parse_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };

    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };

    let (host, port) = match host_port.rfind(':') {
        Some(i) => {
            let p = host_port[i + 1..].parse::<u16>().unwrap_or(if secure { 443 } else { 80 });
            (&host_port[..i], p)
        }
        None => (host_port, if secure { 443 } else { 80 }),
    };

    Some((secure, host.to_string(), port, path.to_string()))
}

/// 发一个请求。headers 用 `Name: Value` 换行分隔的原文。
pub fn request(method: &str, url: &str, headers: &str, body: Option<&str>) -> Result<Response, String> {
    let (secure, host, port, path) = parse_url(url).ok_or_else(|| format!("bad url: {}", url))?;

    unsafe {
        let agent = wide("DevDesk/1.0");
        let session = WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        );
        // 老系统不支持 AUTOMATIC_PROXY（Win8.1 之前），退回默认
        let session = if session.is_null() {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                null(),
                null(),
                0,
            )
        } else {
            session
        };
        if session.is_null() {
            return Err("WinHttpOpen 失败".into());
        }
        // 超时：解析 10s / 连接 15s / 发送 20s / 接收 30s
        WinHttpSetTimeouts(session, 10000, 15000, 20000, 30000);

        let h = wide(&host);
        let conn = WinHttpConnect(session, h.as_ptr(), port, 0);
        if conn.is_null() {
            WinHttpCloseHandle(session);
            return Err(format!("WinHttpConnect 失败: {}", host));
        }

        let verb = wide(method);
        let obj = wide(&path);
        let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
        let req = WinHttpOpenRequest(
            conn,
            verb.as_ptr(),
            obj.as_ptr(),
            null(),
            null(),
            null_mut(),
            flags,
        );
        if req.is_null() {
            WinHttpCloseHandle(conn);
            WinHttpCloseHandle(session);
            return Err("WinHttpOpenRequest 失败".into());
        }

        // 禁止自动跟随重定向（OAuth 回调需要看 302）
        let policy: u32 = 0; // WINHTTP_OPTION_REDIRECT_POLICY_NEVER
        WinHttpSetOption(
            req,
            WINHTTP_OPTION_REDIRECT_POLICY,
            &policy as *const u32 as *mut c_void,
            4,
        );
        let _ = WINHTTP_OPTION_DISABLE_FEATURE;
        let _ = WINHTTP_DISABLE_REDIRECTS;

        let mut body_vec: Vec<u8> = body.map(|b| b.as_bytes().to_vec()).unwrap_or_default();
        let body_len = body_vec.len() as u32;

        // WinHTTP 的头串必须以 CRLF 结尾，长度单位是 WCHAR 字符数（不是字节！）。
        // 传字节数会得到 ERROR_INVALID_PARAMETER(87) —— 这点和 MSDN 字面描述不一致，
        // 是实测出来的（见 src/bin/whtest4.rs）。
        let hdr_owned: Option<Vec<u16>> = if headers.trim().is_empty() {
            None
        } else {
            let mut s = headers.replace("\r\n", "\n").replace('\n', "\r\n");
            if !s.ends_with("\r\n") {
                s.push_str("\r\n");
            }
            Some(wide(&s))
        };
        let (send_headers, send_len) = match hdr_owned.as_ref() {
            Some(v) => (v.as_ptr(), (v.len() - 1) as u32),
            None => (null(), 0u32),
        };

        let ok = WinHttpSendRequest(
            req,
            send_headers,
            send_len,
            if body_len > 0 {
                body_vec.as_mut_ptr() as *mut c_void
            } else {
                null_mut()
            },
            body_len,
            body_len,
            0,
        );
        if ok == 0 {
            let err = GetLastError();
            WinHttpCloseHandle(req);
            WinHttpCloseHandle(conn);
            WinHttpCloseHandle(session);
            return Err(format!("WinHttpSendRequest 失败 (GetLastError={})", err));
        }

        if WinHttpReceiveResponse(req, null_mut()) == 0 {
            WinHttpCloseHandle(req);
            WinHttpCloseHandle(conn);
            WinHttpCloseHandle(session);
            return Err("WinHttpReceiveResponse 失败".into());
        }

        // 状态码
        let mut status: u32 = 0;
        let mut slen: u32 = 4;
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            &mut status as *mut u32 as *mut c_void,
            &mut slen,
            null_mut(),
        );

        // 读 body
        let mut out: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut read: u32 = 0;
            if WinHttpReadData(req, buf.as_mut_ptr() as *mut c_void, 8192, &mut read) == 0 {
                break;
            }
            if read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
            if out.len() > 2 * 1024 * 1024 {
                break; // 兜底，别被超大响应拖死
            }
        }

        WinHttpCloseHandle(req);
        WinHttpCloseHandle(conn);
        WinHttpCloseHandle(session);

        Ok(Response {
            status: status as u16,
            body: String::from_utf8_lossy(&out).to_string(),
        })
    }
}

pub fn post_form(url: &str, headers: &str, body: &str) -> Result<Response, String> {
    request("POST", url, headers, Some(body))
}

pub fn get(url: &str, headers: &str) -> Result<Response, String> {
    request("GET", url, headers, None)
}
