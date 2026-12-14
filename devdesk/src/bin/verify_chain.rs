// 独立验证：把 bl CLI 已有的凭据转成 DevDesk 的 auth.json 格式，
// 然后跑一遍 fetch_usage，确认 WinHTTP + ACS3 签名 + 网关解析都正确。
//
// 用法（在 devdesk 目录）：
//   cargo run --release --bin verify_chain

#[path = "../http.rs"]
mod http;
#[path = "../auth.rs"]
mod auth;

use std::io::Write;

fn log(msg: &str) {
    println!("{}", msg);
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    let dir = format!("{}\\DevDesk", base);
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{}\\verify.log", dir))
    {
        let _ = writeln!(f, "{}", msg);
    }
}

fn main() {
    // 1. HTTP 连通性
    log("=== 1. WinHTTP 连通性 ===");
    match http::get("https://oauth.aliyun.com/v1/token", "Accept: application/json") {
        Ok(r) => log(&format!("   GET oauth.aliyun.com → HTTP {} body={}B", r.status, r.body.len())),
        Err(e) => {
            log(&format!("   FAIL: {}", e));
            return;
        }
    }

    // 2. 从 bl 的凭据里读 access_token
    log("=== 2. 读取 bl 凭据 ===");
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let dir = format!("{}\\{}", home, ".bailian\\oauth");
    let mut token = String::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            if let Ok(s) = std::fs::read_to_string(e.path()) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                    if let Some(t) = v["session"]["accessToken"].as_str() {
                        token = t.to_string();
                        log(&format!("   找到 access_token（{} 字符）", t.len()));
                        break;
                    }
                }
            }
        }
    }
    if token.is_empty() {
        log("   没找到 bl 凭据，跳过后续步骤");
        return;
    }

    // 3. access_token → STS
    log("=== 3. access_token → STS ===");
    let session = auth::Session {
        access_token: token.clone(),
        ..Default::default()
    };
    // 借用内部函数：通过 console_token 的路径走一遍
    let mut s = session;
    match auth::ensure_console_token(&mut s) {
        Ok(ct) => {
            log(&format!("   STS ok: ak={}... sts_exp={}", 
                &s.sts.access_key_id[..s.sts.access_key_id.len().min(16)], s.sts.expires_at));
            log(&format!("   console token = {}...", &ct[..ct.len().min(12)]));

            // 4. 查额度
            log("=== 4. 查询额度 ===");
            let st = auth::load_session();
            match st {
                Some(mut ss) => {
                    ss.access_token = token;
                    // 直接复用 auth::fetch_usage 需要落盘，这里改走公开接口
                    match auth::fetch_usage() {
                        Ok(u) => {
                            log(&format!("   已用 {:.2}%", u.used_pct * 100.0));
                            log(&format!("   额度 {:.2} / {:.2}", u.used_credits, u.total_credits));
                            log(&format!("   重置 {}", u.reset_at_ms));
                            log(&format!("   账号 {}", u.account));
                        }
                        Err(e) => log(&format!("   FAIL: {}", e)),
                    }
                }
                None => log("   无 session"),
            }
        }
        Err(e) => log(&format!("   FAIL: {}", e)),
    }
}
