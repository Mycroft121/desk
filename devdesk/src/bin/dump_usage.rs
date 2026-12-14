// 把控制台接口的原始 JSON 打出来，用于核对真实字段结构。
// 用法：dump_usage.exe [consoleToken]
//   不给参数就从 %LOCALAPPDATA%\DevDesk\auth.json 或 ~/.bailian 里读。

#[path = "../http.rs"]
mod http;

use std::env;

fn console_call(token: &str, api: &str) -> Result<String, String> {
    let params = serde_json::json!({
        "Api": api,
        "V": "1.0",
        "Data": {
            "cornerstoneParam": {
                "protocol": "V2",
                "console": "ONE_CONSOLE",
                "productCode": "p_efm",
                "switchUserType": 3,
                "consoleSite": "BAILIAN_ALIYUN"
            }
        }
    });

    let body = format!(
        "params={}&region={}",
        form_escape(&params.to_string()),
        "cn-beijing"
    );
    let url = format!(
        "https://bailian-cs.console.aliyun.com/cli/api.json?action=BroadScopeAspnGateway&product=sfm_bailian&api={}",
        url_escape(api)
    );
    let headers = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/x-www-form-urlencoded\r\nAccept: */*",
        token
    );
    let r = http::post_form(&url, &headers, &body)?;
    Ok(format!("HTTP {}\n{}", r.status, r.body))
}

fn form_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                o.push(b as char)
            }
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{:02X}", b)),
        }
    }
    o
}

fn url_escape(s: &str) -> String {
    form_escape(s)
}

fn find_token() -> String {
    // 1. 先看应用自己的凭据
    if let Ok(base) = env::var("LOCALAPPDATA") {
        let p = format!("{}\\DevDesk\\auth.json", base);
        if let Ok(s) = std::fs::read_to_string(&p) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                if let Some(t) = v["console_token"].as_str() {
                    if !t.is_empty() {
                        return t.to_string();
                    }
                }
            }
        }
    }
    // 2. 再看 bl CLI
    if let Ok(home) = env::var("USERPROFILE") {
        let d = format!("{}\\{}\\.bailian\\oauth", home, "");
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                if let Ok(s) = std::fs::read_to_string(e.path()) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                        if let Some(ct) = v["session"]["consoleTokens"].as_object() {
                            for (_, val) in ct {
                                if let Some(t) = val["token"].as_str() {
                                    if !t.is_empty() {
                                        return t.to_string();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    String::new()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let token = if args.len() > 1 {
        args[1].clone()
    } else {
        find_token()
    };
    if token.is_empty() {
        println!("没找到控制台令牌");
        return;
    }
    println!("== token = {}… ==", &token[..token.len().min(12)]);

    for (label, api) in [
        (
            "usage",
            "zeldaHttp.apikeyMgr./tokenplan/personal/api/v2/usage",
        ),
        ("loginInfo", "zeldaEasy.cornerstone-portal.cs-console.loginInfo"),
    ] {
        println!("\n──── {} ────", label);
        match console_call(&token, api) {
            Ok(s) => println!("{}", s),
            Err(e) => println!("ERR: {}", e),
        }
    }
}
