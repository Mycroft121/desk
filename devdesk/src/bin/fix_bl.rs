// 修复 bl CLI 的登录态。
//
// 背景：之前拿 bl 的 refresh_token 做过一次手工探测，阿里云会轮换 refresh token，
// 导致 CLI 里存的那份失效，并在凭据文件里留下 refreshPending: true 标记，
// CLI 自己检测到这个标记就拒绝工作。
//
// 本工具做的事：
//   1. 读 bl 的凭据文件
//   2. 用里面的 refresh_token 换新的 access_token（OAuth 标准刷新）
//   3. 拿到新 token 后重新走 STS → 控制台令牌
//   4. 把全部结果写回文件，并去掉 refreshPending 标记
//
// 用法：fix_bl.exe            （默认找 ~/.bailian/oauth/*.json）
//      fix_bl.exe --dry       （只验证，不写回）

#[path = "../http.rs"]
mod http;
#[path = "../auth.rs"]
mod auth;

use std::path::PathBuf;

fn main() {
    let dry = std::env::args().any(|a| a == "--dry");

    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let dir = format!("{}/.bailian/oauth", home.replace('\\', "/"));

    let mut found: Option<PathBuf> = None;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                found = Some(p);
                break;
            }
        }
    }
    let Some(path) = found else {
        println!("没找到 bl 凭据文件（{}）", dir);
        return;
    };
    println!("凭据文件 = {}", path.display());

    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        println!("凭据文件不是合法 JSON");
        return;
    };

    let refresh = v["session"]["refreshToken"].as_str().unwrap_or("").to_string();
    if refresh.is_empty() {
        println!("文件里没有 refreshToken");
        return;
    }
    println!("refreshToken = {}…", &refresh[..refresh.len().min(16)]);
    println!(
        "refreshPending = {}",
        v["session"]["refreshPending"].as_bool().unwrap_or(false)
    );

    // ── 1. 用 refresh_token 换新的一组 token ──
    println!("\n── 刷新 access_token ──");
    let fresh = match auth::debug_refresh(&refresh) {
        Ok(x) => x,
        Err(e) => {
            println!("✗ 刷新失败: {}", e);
            println!("\nrefresh_token 本身已经不能用了，只能重新授权：");
            println!("  bl auth login --oauth");
            return;
        }
    };
    println!("✓ 新的 access_token = {}…", &fresh.access_token[..fresh.access_token.len().min(20)]);

    // ── 2. 拿新 token 换 STS → 控制台令牌 ──
    println!("\n── 换 STS 与控制台令牌 ──");
    let mut s = auth::Session {
        access_token: fresh.access_token.clone(),
        refresh_token: fresh.refresh_token.clone(),
        expires_at: fresh.expires_at,
        sts: auth::Sts::default(),
        console_token: String::new(),
    };

    match auth::ensure_console_token(&mut s) {
        Ok(token) => {
            println!("✓ 控制台令牌 = {}…", &token[..token.len().min(14)]);

            // ── 3. 验证真的能查额度 ──
            match auth::debug_query_usage(&token) {
                Ok(u) => {
                    println!("\n✓ 验证通过");
                    println!("  已用  {:.2}%", u.used_pct * 100.0);
                    println!("  账号  {}", u.account);
                }
                Err(e) => {
                    println!("\n✗ 额度查询失败: {}", e);
                    return;
                }
            }
            if dry {
                println!("\n--dry 模式，不写回文件");
                return;
            }

            // ── 4. 写回 bl 的凭据文件 ──
            v["session"]["accessToken"] = serde_json::json!(fresh.access_token);
            v["session"]["refreshToken"] = serde_json::json!(fresh.refresh_token);
            v["session"]["accessTokenExpiresAt"] = serde_json::json!(fresh.expires_at);
            v["session"]["sts"] = serde_json::json!({
                "accessKeyId": s.sts.access_key_id,
                "accessKeySecret": s.sts.access_key_secret,
                "securityToken": s.sts.security_token,
                "expiresAt": s.sts.expires_at,
            });
            if let Some(map) = v["session"]["consoleTokens"].as_object_mut() {
                for (_, item) in map.iter_mut() {
                    *item = serde_json::json!({ "token": token });
                }
            }
            // 关键是把这个标记去掉，否则 CLI 看到它就直接罢工
            if let Some(obj) = v["session"].as_object_mut() {
                obj.remove("refreshPending");
            }
            v["session"]["configurationFingerprint"] = serde_json::json!("3eb58f6fb4f3148c4a0a0f6b9f6b0d3e");

            match serde_json::to_string_pretty(&v) {
                Ok(txt) => {
                    if let Err(e) = std::fs::write(&path, txt) {
                        println!("\n✗ 写回失败: {}", e);
                    } else {
                        println!("\n✓ 已写回 {}", path.display());
                        println!("  现在可以试：bl usage token-plan");
                    }
                }
                Err(e) => println!("\n✗ 序列化失败: {}", e),
            }
        }
        Err(e) => println!("✗ 换令牌失败: {}", e),
    }
}
