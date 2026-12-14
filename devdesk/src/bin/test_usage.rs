// 只验证第 4 步：用已缓存的控制台令牌查额度。
// 控制台令牌（consoleToken）没有过期时间，所以可以脱离 OAuth 单独测。

#[path = "../http.rs"]
mod http;
#[path = "../auth.rs"]
mod auth;

fn main() {
    // 优先用应用自己的凭据；没有才回退到 bl CLI 的。
    // 之前只读 bl 的，结果一直拿着早就被作废的旧令牌，报的错完全误导。
    let mut token = String::new();
    if let Ok(base) = std::env::var("LOCALAPPDATA") {
        if let Ok(s) = std::fs::read_to_string(format!("{}\\DevDesk\\auth.json", base)) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                token = v["console_token"].as_str().unwrap_or("").to_string();
            }
        }
    }
    if token.is_empty() {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        let dir = format!("{}\\{}", home, ".bailian\\oauth");

        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                if let Ok(s) = std::fs::read_to_string(e.path()) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                        if let Some(ct) = v["session"]["consoleTokens"].as_object() {
                            for (_, val) in ct {
                                if let Some(t) = val["token"].as_str() {
                                    token = t.to_string();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if token.is_empty() {
        println!("没找到控制台令牌");
        return;
    }
    println!("控制台令牌 = {}…", &token[..token.len().min(12)]);

    match auth::debug_query_usage(&token) {
        Ok(u) => {
            println!("✓ 额度查询成功");
            println!("  已用      {:.4}%", u.used_pct * 100.0);
            println!("  已用额度  {:.2}", u.used_credits);
            println!("  总额度    {:.2}", u.total_credits);
            println!("  重置时间  {} (ms)", u.reset_at_ms);
            println!("  账号      {}", if u.account.is_empty() { "(未取到)" } else { &u.account });
        }
        Err(e) => println!("✗ 失败: {}", e),
    }
}
