// 验证第 3 步：用 STS 换控制台令牌，再拿它查额度。
// 这一步是「缓存的控制台令牌失效后」的唯一恢复路径，必须能跑通。
//
// 用法：regen_token.exe

#[path = "../http.rs"]
mod http;
#[path = "../auth.rs"]
mod auth;

fn main() {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let dir = format!("{}/.bailian/oauth", home.replace('\\', "/"));

    let mut sts = auth::Sts::default();
    let mut access = String::new();
    let mut refresh = String::new();
    let mut expires = 0i64;

    let mut found = false;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let Ok(s) = std::fs::read_to_string(e.path()) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) else {
                continue;
            };
            let st = &v["session"]["sts"];
            if st["accessKeyId"].as_str().unwrap_or("").is_empty() {
                continue;
            }
            sts = auth::Sts {
                access_key_id: st["accessKeyId"].as_str().unwrap_or("").to_string(),
                access_key_secret: st["accessKeySecret"].as_str().unwrap_or("").to_string(),
                security_token: st["securityToken"].as_str().unwrap_or("").to_string(),
                expires_at: st["expiresAt"].as_i64().unwrap_or(0),
            };
            access = v["session"]["accessToken"].as_str().unwrap_or("").to_string();
            refresh = v["session"]["refreshToken"].as_str().unwrap_or("").to_string();
            expires = v["session"]["accessTokenExpiresAt"].as_i64().unwrap_or(0);
            found = true;
            break;
        }
    }

    if !found {
        println!("没找到 STS");
        return;
    }

    println!("STS AK    = {}…", &sts.access_key_id[..sts.access_key_id.len().min(20)]);
    println!("STS 到期  = {} ({} 天后)", sts.expires_at, (sts.expires_at - now_ms()) / 86400000);
    println!("AT  到期  = {} ({} 天后)", expires, (expires - now_ms()) / 86400000);

    println!("\n── 换控制台令牌 ──");
    let mut session = auth::Session {
        access_token: access,
        refresh_token: refresh,
        expires_at: expires,
        sts,
        console_token: String::new(),
    };

    match auth::ensure_console_token(&mut session) {
        Ok(t) => {
            println!("✓ 新令牌 = {}…", &t[..t.len().min(12)]);

            println!("\n── 用新令牌查额度 ──");
            match auth::debug_query_usage(&t) {
                Ok(u) => {
                    println!("✓ 成功");
                    println!("  已用      {:.4}%", u.used_pct * 100.0);
                    println!("  已用额度  {:.2}", u.used_credits);
                    println!("  总额度    {:.2}", u.total_credits);
                    println!("  重置时间  {}", u.reset_at_ms);
                    println!("  账号      {}", u.account);
                }
                Err(e) => println!("✗ 失败: {}", e),
            }
        }
        Err(e) => println!("✗ 换令牌失败: {}", e),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
