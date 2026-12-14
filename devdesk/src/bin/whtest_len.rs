#![allow(non_snake_case)]
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(a: *const u16, t: u32, p: *const u16, b: *const u16, f: u32) -> *mut c_void;
    fn WinHttpCloseHandle(h: *mut c_void) -> i32;
    fn WinHttpConnect(s: *mut c_void, server: *const u16, port: u16, r: u32) -> *mut c_void;
    fn WinHttpOpenRequest(c: *mut c_void, verb: *const u16, obj: *const u16, ver: *const u16,
        ref_: *const u16, acc: *const *const u16, flags: u32) -> *mut c_void;
    fn WinHttpSendRequest(r: *mut c_void, h: *const u16, hl: u32, o: *mut c_void,
        ol: u32, tl: u32, ctx: usize) -> i32;
    fn WinHttpReceiveResponse(r: *mut c_void, res: *mut c_void) -> i32;
}
#[link(name = "kernel32")]
extern "system" { fn GetLastError() -> u32; fn SetLastError(e: u32); }
fn w(s: &str) -> Vec<u16> { OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect() }

unsafe fn tryone(raw: &str, len_mode: &str) -> String {
    let agent = w("DevDesk/1.0");
    let s = WinHttpOpen(agent.as_ptr(), 0, null(), null(), 0);
    let host = w("oauth.aliyun.com");
    let c = WinHttpConnect(s, host.as_ptr(), 443, 0);
    let verb = w("GET");
    let obj = w("/v1/token");
    let r = WinHttpOpenRequest(c, verb.as_ptr(), obj.as_ptr(), null(), null(), null_mut(), 0x00800000);
    let h = w(raw);
    let chars = (h.len() - 1) as u32;
    let bytes = chars * 2;
    let hl = match len_mode { "chars" => chars, "bytes" => bytes, "chars+2" => chars + 2, "bytes-2" => bytes - 2, _ => chars };
    SetLastError(0);
    let ok = WinHttpSendRequest(r, h.as_ptr(), hl, null_mut(), 0, 0, 0);
    let e = GetLastError();
    let mut msg = format!("len={}({}) ok={} err={}", hl, len_mode, ok, e);
    if ok != 0 {
        let rr = WinHttpReceiveResponse(r, null_mut());
        msg.push_str(&format!(" recv={}", rr));
    }
    WinHttpCloseHandle(r); WinHttpCloseHandle(c); WinHttpCloseHandle(s);
    msg
}

fn main() {
    unsafe {
        for len_mode in ["chars", "bytes", "chars+2", "bytes-2"] {
            for raw in ["Accept: application/json\r\n", "Accept: application/json\r\n\r\n"] {
                let r = tryone(raw, len_mode);
                println!("{:<40} {:<10} {}", raw.escape_debug().to_string(), len_mode, r);
            }
        }
    }
}
