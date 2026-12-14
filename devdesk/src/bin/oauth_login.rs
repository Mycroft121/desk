// OAuth 登录的独立验证工具（不用 GUI）
//
// 用法：cargo run --release --bin oauth_login
// 会打印授权 URL 并等待你在浏览器里完成授权，然后把凭据写入 auth.json
// 并立刻验证能否取到额度。

#[path = "../http.rs"]
mod http;
#[path = "../auth.rs"]
mod auth;

fn main() {
    // 已登录就不重复登
    if let Some(s) = auth::load_session() {
        if !s.access_token.is_empty() {
            println!("已存在凭据，先尝试直接取数…");
            match auth::fetch_usage() {
                Ok(u) => {
                    println!("OK  已用 {:.2}%  {:.2}/{:.2}  重置 {}  账号 {}",
                        u.used_pct * 100.0, u.used_credits, u.total_credits, u.reset_at_ms, u.account);
                    return;
                }
                Err(e) => {
                    println!("取数失败（{}），重新登录…", e);
                    auth::clear_session();
                }
            }
        }
    }

    // 起本地回调，打印 URL，用系统浏览器打开
    let handle = match auth::begin_login() {
        Ok(h) => h,
        Err(e) => { println!("起回调监听失败: {}", e); return; }
    };
    println!("\n请在浏览器里完成授权：\n{}\n", handle.auth_url);
    println!("回调地址：{}", handle.redirect);
    println!("等待授权中（最多 5 分钟）…\n");

    // 用 ShellExecuteW 打开
    open_url(&handle.auth_url);

    let code = match handle.wait_code(std::time::Duration::from_secs(300)) {
        Ok(c) => c,
        Err(e) => { println!("等待回调失败: {}", e); return; }
    };
    println!("收到授权码（{} 字符），换 token…", code.len());

    let mut s = match handle.finish(&code) {
        Ok(s) => s,
        Err(e) => { println!("换 token 失败: {}", e); return; }
    };
    println!("access_token 长度 {}  refresh_token 长度 {}", s.access_token.len(), s.refresh_token.len());

    println!("取 STS + 控制台令牌…");
    let token = match auth::ensure_console_token(&mut s) {
        Ok(t) => t,
        Err(e) => { println!("失败: {}", e); return; }
    };
    println!("console token = {}…", &token[..token.len().min(12)]);

    if let Err(e) = auth::save_session(&s) {
        println!("凭据保存失败: {}", e);
    } else {
        println!("凭据已写入 auth.json");
    }

    println!("\n查询额度…");
    match auth::fetch_usage() {
        Ok(u) => {
            println!("OK  已用 {:.4}%", u.used_pct * 100.0);
            println!("    额度 {:.2} / {:.2}", u.used_credits, u.total_credits);
            println!("    重置 {} ({})", u.reset_at_ms, fmt_date(u.reset_at_ms));
            println!("    账号 {}", if u.account.is_empty() { "(未取到)" } else { &u.account });
        }
        Err(e) => println!("取数失败: {}", e),
    }
}

fn fmt_date(ms: i64) -> String {
    if ms <= 0 { return "—".into(); }
    let secs = ms / 1000;
    let days = secs / 86400;
    let rem = secs % 86400;
    let (y, mo, d) = ymd(days);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", y, mo, d, rem / 3600, (rem % 3600) / 60)
}

fn ymd(mut days: i64) -> (i64, i64, i64) {
    let mut y = 1970;
    loop {
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let len = if leap { 366 } else { 365 };
        if days < len { break; }
        days -= len;
        y += 1;
    }
    let mdays = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut mo = 1;
    for (i, m) in mdays.iter().enumerate() {
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let mut len = *m as i64;
        if i == 1 && leap { len += 1; }
        if days < len { break; }
        days -= len;
        mo += 1;
    }
    (y, mo, days + 1)
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut core::ffi::c_void,
        op: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn open_url(url: &str) {
    let op = wide("open");
    let f = wide(url);
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            f.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    println!("ShellExecute={}", r);
}
