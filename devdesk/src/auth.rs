// 阿里云百炼额度 —— 登录、鉴权、取数
//
// 完整链路（每一步都实测过）：
//   1. OAuth2 + PKCE(S256) 授权码 → access_token / refresh_token
//   2. access_token → POST https://oauth.aliyun.com/v1/exchange → STS 临时凭据
//   3. STS + ACS3-HMAC-SHA256 签名 → POST modelstudio.cn-beijing.aliyuncs.com
//                                       /modelstudio/cli/generateAccessToken
//                                    → cliAccessToken（控制台令牌）
//   4. cliAccessToken（Bearer）→ POST bailian-cs.console.aliyun.com/cli/api.json
//                                    → 百分比 + 已用/总额度 + 重置时间
//
// 凭据只落在 %LOCALAPPDATA%\DevDesk\auth.json，页面拿不到任何 token。

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::http;

type HmacSha256 = Hmac<Sha256>;

// ───────────────────────── 常量 ─────────────────────────

const CLIENT_ID: &str = "4001958595402383681";
const SCOPE: &str = "openid /internal/bailian/cli";
const AUTH_URL: &str = "https://signin.aliyun.com/oauth2/v1/auth";
const OAUTH_BASE: &str = "https://oauth.aliyun.com";
const CONSOLE_GATEWAY: &str = "https://bailian-cs.console.aliyun.com";
const MODELSTUDIO_HOST: &str = "modelstudio.cn-beijing.aliyuncs.com";
const CONSOLE_REGION: &str = "cn-beijing";

const USAGE_API: &str = "zeldaHttp.apikeyMgr./tokenplan/personal/api/v2/usage";
const LOGIN_INFO_API: &str = "zeldaEasy.cornerstone-portal.cs-console.loginInfo";

// ───────────────────────── 数据结构 ─────────────────────────

#[derive(Clone, Default)]
pub struct Sts {
    pub access_key_id: String,
    pub access_key_secret: String,
    pub security_token: String,
    pub expires_at: i64,
}

#[derive(Clone, Default)]
pub struct Session {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub sts: Sts,
    /// 控制台令牌。没有 expiresAt 字段，但服务端会主动作废它，
    /// 因此只能当缓存用：被拒时清掉，重新走 STS + 签名换一个。
    pub console_token: String,
}

#[derive(Clone, Default)]
pub struct Usage {
    pub used_pct: f64,        // 0..1
    pub used_credits: f64,
    pub total_credits: f64,
    pub reset_at_ms: i64,
    pub account: String,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ───────────────────────── 本地存储 ─────────────────────────

fn auth_path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(format!("{}\\DevDesk\\auth.json", base))
}

pub fn load_session() -> Option<Session> {
    let raw = std::fs::read_to_string(auth_path()).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let s = Session {
        access_token: v["access_token"].as_str().unwrap_or("").to_string(),
        refresh_token: v["refresh_token"].as_str().unwrap_or("").to_string(),
        expires_at: v["expires_at"].as_i64().unwrap_or(0),
        sts: Sts {
            access_key_id: v["sts"]["access_key_id"].as_str().unwrap_or("").to_string(),
            access_key_secret: v["sts"]["access_key_secret"].as_str().unwrap_or("").to_string(),
            security_token: v["sts"]["security_token"].as_str().unwrap_or("").to_string(),
            expires_at: v["sts"]["expires_at"].as_i64().unwrap_or(0),
        },
        console_token: v["console_token"].as_str().unwrap_or("").to_string(),
    };
    if s.refresh_token.is_empty() && s.access_token.is_empty() && s.console_token.is_empty() {
        return None;
    }
    Some(s)
}

pub fn save_session(s: &Session) -> Result<(), String> {
    let p = auth_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let v = serde_json::json!({
        "access_token": s.access_token,
        "refresh_token": s.refresh_token,
        "expires_at": s.expires_at,
        "console_token": s.console_token,
        "sts": {
            "access_key_id": s.sts.access_key_id,
            "access_key_secret": s.sts.access_key_secret,
            "security_token": s.sts.security_token,
            "expires_at": s.sts.expires_at,
        }
    });
    std::fs::write(&p, serde_json::to_string_pretty(&v).unwrap_or_default())
        .map_err(|e| format!("写入凭据失败: {}", e))
}

pub fn clear_session() {
    let _ = std::fs::remove_file(auth_path());
}

pub fn is_logged_in() -> bool {
    load_session().is_some()
}

// ───────────────────────── 复用 bl CLI 的登录态 ─────────────────────────

/// 阿里云官方命令行工具 bl 把凭据存在 ~/.bailian/ 下。
/// 本程序用的是同一个 OAuth 客户端 ID，所以控制台令牌可以直接拿来用 ——
/// 用户如果已经在终端里 `bl auth login --oauth` 过，就不用再授权一次。
///
/// 注意：控制台令牌**会被服务端作废**（实测返回 BailianGateway.Login.NotLogined），
/// 不是永久有效。所以接管前必须验证，不能直接信任。
pub fn import_from_bl_cli() -> Option<Session> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    let dir = format!("{}/.bailian/oauth", home.replace('\\', "/"));

    let rd = std::fs::read_dir(&dir).ok()?;
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };

        // consoleTokens 是个 map，键是 region/site 组合，值里有 token
        let mut console_token = String::new();
        if let Some(map) = v["session"]["consoleTokens"].as_object() {
            for (_, item) in map {
                if let Some(t) = item["token"].as_str() {
                    if !t.is_empty() {
                        console_token = t.to_string();
                        break;
                    }
                }
            }
        }
        if console_token.is_empty() {
            continue;
        }

        let st = &v["session"]["sts"];
        let s = Session {
            access_token: v["session"]["accessToken"].as_str().unwrap_or("").to_string(),
            refresh_token: v["session"]["refreshToken"].as_str().unwrap_or("").to_string(),
            expires_at: v["session"]["accessTokenExpiresAt"].as_i64().unwrap_or(0),
            // STS 必须一起带过来：控制台令牌会被服务端作废，
            // 没有 STS 就没法重新换一个，只能让用户重新授权。
            sts: Sts {
                access_key_id: st["accessKeyId"].as_str().unwrap_or("").to_string(),
                access_key_secret: st["accessKeySecret"].as_str().unwrap_or("").to_string(),
                security_token: st["securityToken"].as_str().unwrap_or("").to_string(),
                expires_at: st["expiresAt"].as_i64().unwrap_or(0),
            },
            console_token,
        };
        return Some(s);
    }
    None
}

/// 启动时调用：本地没有凭据，但 bl CLI 有，就静默接管。
/// 这样「装过 bl 并登录过」的用户打开就能直接用。
///
/// 注意：不要无条件写进本地。bl 的凭据可能已经被服务端作废
/// （比如 refreshPending 状态、或换过账号），直接接管会让界面
/// 一度显示"已登录"再报错。这里先真查一次额度，能查到才接管。
pub fn try_adopt_bl_cli(trace: impl Fn(&str)) -> bool {
    if load_session().is_some() {
        return false;
    }
    let Some(mut s) = import_from_bl_cli() else {
        return false;
    };

    // 先验证：拿它的控制台令牌真查一次。失效就换，换不出来就放弃。
    let token = match ensure_console_token(&mut s) {
        Ok(t) => t,
        Err(e) => {
            trace(&format!("[adopt] bl 凭据不可用，放弃接管: {}", e));
            return false;
        }
    };
    if usage_with(&token).is_err() {
        // 令牌作废了，尝试用 STS 重新换一个
        s.console_token.clear();
        match ensure_console_token(&mut s) {
            Ok(t2) if usage_with(&t2).is_ok() => {
                trace("[adopt] 旧令牌失效，已用 STS 换新后接管");
            }
            _ => {
                trace("[adopt] bl 凭据已失效，放弃接管");
                return false;
            }
        }
    }

    let ok = save_session(&s).is_ok();
    if ok {
        trace("[adopt] 已接管 bl CLI 的登录态（已验证可用）");
    }
    ok
}

// ───────────────────────── 编码工具 ─────────────────────────

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    hex(&h.finalize())
}

fn hmac_sha256_hex(key: &str, msg: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("hmac key");
    mac.update(msg.as_bytes());
    hex(&mac.finalize().into_bytes())
}

/// encodeURIComponent 语义
fn url_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        let c = *b;
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')') {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{:02X}", c));
        }
    }
    out
}

/// URLSearchParams 语义（空格 → +，其余同 percent-encode 但更严格）
fn form_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        let c = *b;
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~') {
            out.push(c as char);
        } else if c == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", c));
        }
    }
    out
}

// ───────────────────────── PKCE ─────────────────────────

fn rand_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

fn pkce_pair() -> (String, String) {
    // verifier: 32 字节随机 → base64url，长度 43
    let verifier = URL_SAFE_NO_PAD.encode(rand_bytes(32));
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

fn rand_state() -> String {
    URL_SAFE_NO_PAD.encode(rand_bytes(32))
}

// ───────────────────────── 1. 登录 ─────────────────────────

pub struct LoginHandle {
    pub auth_url: String,
    pub redirect: String,
    listener: TcpListener,
    verifier: String,
    state: String,
}
/// 起一个本地端口等回调。redirect_uri 的路径必须是 /oauth/callback，
/// 换成 /callback 会直接 redirect_uri_mismatch。
pub fn begin_login() -> Result<LoginHandle, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("监听本地端口失败: {}", e))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("取端口失败: {}", e))?
        .port();

    let redirect = format!("http://127.0.0.1:{}/oauth/callback", port);
    let (verifier, challenge) = pkce_pair();
    let state = rand_state();

    let auth_url = format!(
        "{}?response_type=code&client_id={}&scope={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
        AUTH_URL,
        CLIENT_ID,
        url_escape(SCOPE),
        url_escape(&redirect),
        state,
        challenge,
    );

    Ok(LoginHandle {
        auth_url,
        redirect,
        listener,
        verifier,
        state,
    })
}

impl LoginHandle {
    /// 阻塞等浏览器回调，返回 authorization code
    pub fn wait_code(&self, timeout: Duration) -> Result<String, String> {
        let listener = self
            .listener
            .try_clone()
            .map_err(|e| format!("克隆监听器失败: {}", e))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {}", e))?;

        let deadline = now_ms() + timeout.as_millis() as i64;

        loop {
            if now_ms() > deadline {
                return Err("登录超时，请重试".into());
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let first = req.lines().next().unwrap_or("");
                    // GET /oauth/callback?code=xxx&state=yyy HTTP/1.1
                    let query = first.split_whitespace().nth(1).unwrap_or("");
                    let qs = query.split_once('?').map(|(_, q)| q).unwrap_or("");

                    let mut code = String::new();
                    let mut got_state = String::new();
                    let mut err = String::new();
                    for kv in qs.split('&') {
                        let (k, v) = match kv.split_once('=') {
                            Some(x) => x,
                            None => continue,
                        };
                        let v = percent_decode(v);
                        match k {
                            "code" => code = v,
                            "state" => got_state = v,
                            "error" => err = v,
                            "error_description" => {
                                if err.is_empty() {
                                    err = v
                                }
                            }
                            _ => {}
                        }
                    }

                    // 先回一个页面，别让浏览器空等
                    let (msg, color) = if !code.is_empty() {
                        ("登录成功，可以关闭此页面回到研发效能台。", "#059669")
                    } else {
                        ("登录失败，请回到研发效能台重试。", "#dc2626")
                    };
                    let page = format!(
                        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>研发效能台</title></head>\
                         <body style=\"margin:0;height:100vh;display:flex;align-items:center;justify-content:center;\
                         font-family:-apple-system,'Microsoft YaHei',sans-serif;background:#f6f7f9;color:#111827\">\
                         <div style=\"text-align:center\"><div style=\"font-size:17px;font-weight:600;color:{}\">{}</div>\
                         <div style=\"margin-top:8px;font-size:12.5px;color:#9ca3af\">DevDesk</div></div></body></html>",
                        color, msg
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();

                    if !err.is_empty() {
                        return Err(format!("授权被拒绝: {}", err));
                    }
                    if code.is_empty() {
                        // 可能是 favicon 之类的请求，继续等
                        continue;
                    }
                    if got_state != self.state {
                        return Err("state 校验失败（可能是伪造回调）".into());
                    }
                    return Ok(code);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(120));
                }
                Err(e) => return Err(format!("接收回调失败: {}", e)),
            }
        }
    }

    pub fn finish(&self, code: &str) -> Result<Session, String> {
        exchange_code(code, &self.verifier, &self.redirect)
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = (b[i + 1] as char).to_digit(16);
                let l = (b[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (h, l) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                out.push(b[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn token_request(body: &str) -> Result<serde_json::Value, String> {
    let url = format!("{}/v1/token", OAUTH_BASE);
    let r = http::post_form(
        &url,
        "Content-Type: application/x-www-form-urlencoded\r\nAccept: application/json",
        body,
    )?;
    let v: serde_json::Value =
        serde_json::from_str(&r.body).map_err(|_| format!("换 token 返回非 JSON (HTTP {})", r.status))?;
    if r.status != 200 {
        let d = v["error_description"].as_str().unwrap_or("未知错误");
        return Err(format!("换 token 失败: {}", d));
    }
    Ok(v)
}

fn session_from_token_json(v: &serde_json::Value) -> Session {
    let expires_in = v["expires_in"].as_i64().unwrap_or(3600);
    Session {
        access_token: v["access_token"].as_str().unwrap_or("").to_string(),
        refresh_token: v["refresh_token"].as_str().unwrap_or("").to_string(),
        expires_at: now_ms() + expires_in * 1000,
        sts: Sts::default(),
        console_token: String::new(),
    }
}

fn exchange_code(code: &str, verifier: &str, redirect: &str) -> Result<Session, String> {
    let body = format!(
        "grant_type=authorization_code&code={}&code_verifier={}&redirect_uri={}&client_id={}",
        form_escape(code),
        form_escape(verifier),
        form_escape(redirect),
        CLIENT_ID
    );
    let v = token_request(&body)?;
    let s = session_from_token_json(&v);
    if s.access_token.is_empty() {
        return Err("授权码换 token 未返回 access_token".into());
    }
    Ok(s)
}

pub fn refresh_session(old: &Session) -> Result<Session, String> {
    if old.refresh_token.is_empty() {
        return Err("没有 refresh_token，需要重新登录".into());
    }
    let body = format!(
        "grant_type=refresh_token&client_id={}&refresh_token={}",
        CLIENT_ID,
        form_escape(&old.refresh_token)
    );
    let v = token_request(&body)?;
    let mut s = session_from_token_json(&v);
    // 有的实现不返回新的 refresh_token，沿用旧的
    if s.refresh_token.is_empty() {
        s.refresh_token = old.refresh_token.clone();
    }
    Ok(s)
}

// ───────────────────────── 2. access_token → STS ─────────────────────────

fn fetch_sts(access_token: &str) -> Result<Sts, String> {
    let url = format!("{}/v1/exchange", OAUTH_BASE);
    let headers = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json",
        access_token
    );
    let r = http::post_form(&url, &headers, "{}")?;
    let v: serde_json::Value = serde_json::from_str(&r.body)
        .map_err(|_| format!("STS 置换返回非 JSON (HTTP {})", r.status))?;
    if r.status != 200 {
        let d = v["error_description"].as_str().unwrap_or("未知错误");
        return Err(format!("STS 置换失败: {}", d));
    }

    let sts = Sts {
        access_key_id: v["AccessKeyId"].as_str().unwrap_or("").to_string(),
        access_key_secret: v["AccessKeySecret"].as_str().unwrap_or("").to_string(),
        security_token: v["SecurityToken"].as_str().unwrap_or("").to_string(),
        expires_at: {
            let e = v["Expiration"].as_str().unwrap_or("");
            parse_iso8601_ms(e).unwrap_or(0)
        },
    };
    if sts.access_key_id.is_empty() || sts.security_token.is_empty() {
        return Err("STS 凭据不完整".into());
    }
    Ok(sts)
}

/// 解析 `2026-12-14T11:12:37Z` → 毫秒时间戳（不引 chrono，手算）
fn parse_iso8601_ms(s: &str) -> Option<i64> {
    // 期望格式 YYYY-MM-DDTHH:MM:SS(.mmm)?Z
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let num = |a: usize, n: usize| -> i64 { s.get(a..a + n).and_then(|x| x.parse::<i64>().ok()).unwrap_or(-1) };
    let y = num(0, 4);
    let mo = num(5, 2);
    let d = num(8, 2);
    let h = num(11, 2);
    let mi = num(14, 2);
    let se = num(17, 2);
    if y < 1970 || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }

    // days since epoch
    let mut days: i64 = 0;
    for year in 1970..y {
        days += if is_leap(year) { 366 } else { 365 };
    }
    let mdays = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    for m in 1..mo {
        days += mdays[(m - 1) as usize] as i64;
        if m == 2 && is_leap(y) {
            days += 1;
        }
    }
    days += d - 1;

    Some(((days * 24 + h) * 60 + mi) * 60_000 + se * 1000)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

// ───────────────────────── 3. STS → cliAccessToken（ACS3 签名）─────────────────────────

fn acs3_headers(
    action: &str,
    version: &str,
    host: &str,
    pathname: &str,
    body: &str,
    sts: &Sts,
) -> Vec<(String, String)> {
    let date = iso8601_now();
    let nonce = uuid_v4();
    let body_hash = sha256_hex(body);

    // 参与签名的头（都小写）
    let mut h: BTreeMap<String, String> = BTreeMap::new();
    h.insert("host".into(), host.into());
    h.insert("x-acs-action".into(), action.into());
    h.insert("x-acs-version".into(), version.into());
    h.insert("x-acs-date".into(), date);
    h.insert("x-acs-signature-nonce".into(), nonce);
    h.insert("x-acs-content-sha256".into(), body_hash.clone());
    h.insert("content-type".into(), "application/json".into());
    if !sts.security_token.is_empty() {
        h.insert("x-acs-security-token".into(), sts.security_token.clone());
    }

    let signed_headers: Vec<&str> = h.keys().map(|s| s.as_str()).collect();
    let canonical_headers: String = signed_headers
        .iter()
        .map(|k| format!("{}:{}\n", k, h[*k]))
        .collect();
    let signed_joined = signed_headers.join(";");

    let canonical_request = ["POST", pathname, "", &canonical_headers, &signed_joined, &body_hash].join("\n");
    let string_to_sign = format!("ACS3-HMAC-SHA256\n{}", sha256_hex(&canonical_request));
    let signature = hmac_sha256_hex(&sts.access_key_secret, &string_to_sign);

    let authorization = format!(
        "ACS3-HMAC-SHA256 Credential={},SignedHeaders={},Signature={}",
        sts.access_key_id, signed_joined, signature
    );

    vec![
        ("host".into(), host.into()),
        ("x-acs-action".into(), h["x-acs-action"].clone()),
        ("x-acs-version".into(), h["x-acs-version"].clone()),
        ("x-acs-date".into(), h["x-acs-date"].clone()),
        ("x-acs-signature-nonce".into(), h["x-acs-signature-nonce"].clone()),
        ("x-acs-content-sha256".into(), body_hash),
        ("content-type".into(), "application/json".into()),
        ("x-acs-security-token".into(), sts.security_token.clone()),
        ("authorization".into(), authorization),
    ]
}

fn iso8601_now() -> String {
    // 用 SystemTime + 手算 UTC，避免依赖 chrono
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs / 86400;
    let rem = secs % 86400;
    let (y, mo, d) = days_to_ymd(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        mo,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn days_to_ymd(mut days: i64) -> (i64, i64, i64) {
    let mut y = 1970;
    loop {
        let len = if is_leap(y) { 366 } else { 365 };
        if days < len {
            break;
        }
        days -= len;
        y += 1;
    }
    let mdays = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut mo = 1;
    for (i, m) in mdays.iter().enumerate() {
        let mut len = *m as i64;
        if i == 1 && is_leap(y) {
            len += 1;
        }
        if days < len {
            break;
        }
        days -= len;
        mo += 1;
    }
    (y, mo, days + 1)
}

fn uuid_v4() -> String {
    let mut b = rand_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // variant
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn generate_cli_token(sts: &Sts) -> Result<String, String> {
    let path = "/modelstudio/cli/generateAccessToken";
    let body = "{}";
    let hdrs = acs3_headers("GenerateCLIAccessToken", "2026-02-10", MODELSTUDIO_HOST, path, body, sts);

    let header_text = hdrs
        .iter()
        .map(|(k, v)| format!("{}: {}", k, v))
        .collect::<Vec<_>>()
        .join("\r\n");

    let url = format!("https://{}{}", MODELSTUDIO_HOST, path);
    let r = http::post_form(&url, &header_text, body)?;

    let v: serde_json::Value = serde_json::from_str(&r.body)
        .map_err(|_| format!("换控制台令牌返回非 JSON (HTTP {})", r.status))?;

    if r.status != 200 {
        let msg = v["Message"].as_str().or_else(|| v["message"].as_str()).unwrap_or("未知错误");
        return Err(format!("换控制台令牌失败: {}", msg));
    }

    v["cliAccessToken"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "响应里没有 cliAccessToken".to_string())
}

// ───────────────────────── 4. 查询额度 ─────────────────────────

fn console_call(token: &str, api: &str) -> Result<serde_json::Value, String> {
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
        CONSOLE_REGION
    );

    let url = format!(
        "{}/cli/api.json?action=BroadScopeAspnGateway&product=sfm_bailian&api={}",
        CONSOLE_GATEWAY,
        url_escape(api)
    );

    let headers = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/x-www-form-urlencoded\r\nAccept: */*",
        token
    );

    let r = http::post_form(&url, &headers, &body)?;
    if r.status != 200 {
        return Err(format!("控制台接口 HTTP {}", r.status));
    }
    serde_json::from_str(&r.body).map_err(|_| "控制台接口返回非 JSON".to_string())
}

fn query_usage(token: &str) -> Result<(f64, f64, f64, i64), String> {
    let v = console_call(token, USAGE_API)?;

    // 网关层失败：{"code":"200","data":{"success":false,"errorCode":"...NotLogined"}}
    // 这种响应里根本没有 DataV2，必须先单独判断，否则会被误报成「没开通 Token Plan」。
    if v["data"]["success"].as_bool() == Some(false) {
        let code = v["data"]["errorCode"].as_str().unwrap_or("");
        let msg = v["data"]["errorMsg"].as_str().unwrap_or("");
        let text = if msg.is_empty() { code } else { msg };
        if is_auth_error(text) {
            return Err(auth_err(text));
        }
        return Err(format!("控制台接口返回失败：{}", text));
    }

    let d = &v["data"]["DataV2"]["data"];
    if d["success"].as_bool() == Some(false) {
        let m = d["data"]["msg"].as_str().unwrap_or("接口返回失败");
        if is_auth_error(m) {
            return Err(auth_err(m));
        }
        return Err(m.to_string());
    }
    let data = &d["data"];

    let pct = data["per1MonthPercentage"].as_f64().unwrap_or(-1.0);
    if pct < 0.0 {
        return Err("响应里没有额度数据（可能未开通 Token Plan）".into());
    }
    Ok((
        pct,
        data["per1MonthUsedCredits"].as_f64().unwrap_or(0.0),
        data["per1MonthTotalCredits"].as_f64().unwrap_or(0.0),
        data["per1MonthResetTime"].as_i64().unwrap_or(0),
    ))
}

/// 鉴权类错误的统一前缀。上层看到这个前缀就知道该把人踢回登录页，
/// 而不是弹一个让人摸不着头脑的报错。
pub const AUTH_PREFIX: &str = "AUTH:";

pub fn auth_err(msg: &str) -> String {
    format!("{}{}", AUTH_PREFIX, msg)
}

pub fn is_auth_error(s: &str) -> bool {
    // 已经带了前缀的直接认
    if s.starts_with(AUTH_PREFIX) {
        return true;
    }
    let l = s.to_ascii_lowercase();
    l.contains("notlogined")
        || l.contains("not_logined")
        || l.contains("not logged in")
        || l.contains("invalid refreshtoken")
        || l.contains("invalid_grant")
        || l.contains("unauthorized")
        || l.contains("invalid token")
}

/// 去掉鉴权错误前缀，给用户看的文案
pub fn strip_auth_prefix(s: &str) -> String {
    s.strip_prefix(AUTH_PREFIX).unwrap_or(s).to_string()
}

fn query_account(token: &str) -> Option<String> {
    let v = console_call(token, LOGIN_INFO_API).ok()?;
    let a = &v["data"]["DataV2"]["data"]["data"]["aliyun"];
    let uid = a["uid"].as_str().or_else(|| a["parentUid"].as_str())?;
    if uid.is_empty() {
        return None;
    }
    // 中间打码：153****2560
    let chars: Vec<char> = uid.chars().collect();
    if chars.len() >= 8 {
        Some(format!(
            "{}****{}",
            chars[..3].iter().collect::<String>(),
            chars[chars.len() - 4..].iter().collect::<String>()
        ))
    } else {
        Some(uid.to_string())
    }
}

// ───────────────────────── 对外主流程 ─────────────────────────

/// 确保 session 里的 STS 有效（超过 1 分钟就刷新）
fn ensure_sts(s: &mut Session) -> Result<(), String> {
    if !s.sts.access_key_id.is_empty() && s.sts.expires_at > now_ms() + 60_000 {
        return Ok(());
    }
    s.sts = fetch_sts(&s.access_token)?;
    Ok(())
}

/// 拿到可用的控制台令牌。
///
/// 优先用缓存。控制台令牌没有 expiresAt 字段，但**服务端会主动作废它**，
/// 所以缓存只是"少一次请求"，不是"永久凭据"。被拒时由调用方清掉重换。
/// 重新换取要走「access_token → STS → 签名」这条完整链路。
pub fn ensure_console_token(s: &mut Session) -> Result<String, String> {
    // 1. 有缓存就直接用，先拿它试一次
    if !s.console_token.is_empty() {
        return Ok(s.console_token.clone());
    }

    // 2. 没有缓存：需要 access_token
    if s.access_token.is_empty() {
        return Err("未登录".into());
    }

    // access_token 快过期就先刷
    if s.expires_at > 0 && s.expires_at <= now_ms() + 60_000 && !s.refresh_token.is_empty() {
        let fresh = refresh_session(s)?;
        s.access_token = fresh.access_token;
        s.refresh_token = fresh.refresh_token;
        s.expires_at = fresh.expires_at;
        s.sts = Sts::default();
        let _ = save_session(s);
    }

    ensure_sts(s)?;
    let token = generate_cli_token(&s.sts)?;
    s.console_token = token.clone();
    let _ = save_session(s);
    Ok(token)
}

/// 完整取数：登录态 → 额度。
///
/// 注意：控制台令牌虽然没有 expiresAt 字段，但**服务端会主动作废它**
/// （实测返回 BailianGateway.Login.NotLogined）。所以不能当作永久凭据，
/// 被拒时要用 STS 重新换一个；换不出来说明整份登录态都废了，必须重新授权。
pub fn fetch_usage() -> Result<Usage, String> {
    let mut s = load_session().ok_or_else(|| auth_err("未登录"))?;
    let token = ensure_console_token(&mut s)?;

    match usage_with(&token) {
        Ok(u) => Ok(u),
        Err(first_err) => {
            if !is_auth_error(&first_err) {
                return Err(first_err);
            }
            // 缓存的令牌被服务端作废了，清掉重走一次
            s.console_token.clear();
            s.sts = Sts::default();
            let fresh = match ensure_console_token(&mut s) {
                Ok(t) => t,
                Err(e) => {
                    // 换不出来 = 整份登录态失效，让上层清凭据并提示重新登录
                    return Err(auth_err(&format!("登录已失效，请重新登录（{}）", e)));
                }
            };
            usage_with(&fresh).map_err(|e| {
                if is_auth_error(&e) {
                    auth_err("登录已失效，请重新登录")
                } else {
                    e
                }
            })
        }
    }
}

fn usage_with(token: &str) -> Result<Usage, String> {
    let (pct, used, total, reset) = query_usage(token)?;
    let account = query_account(token).unwrap_or_default();
    Ok(Usage {
        used_pct: pct,
        used_credits: used,
        total_credits: total,
        reset_at_ms: reset,
        account,
    })
}

/// 完整取数：登录态 → 额度
/// 走完整登录流程：开浏览器 → 等回调 → 换 token → 查一次额度。
///
/// `open` 由调用方提供（只有 UI 侧知道怎么唤起浏览器），
/// `trace` 用来打诊断日志，传空闭包即可。
pub fn login_and_fetch(
    open: impl FnOnce(&str),
    trace: impl Fn(&str),
) -> Result<Usage, String> {
    let handle = begin_login()?;
    trace(&format!("[login] 回调地址 {}", handle.redirect));
    open(&handle.auth_url);

    let code = handle.wait_code(Duration::from_secs(300))?;
    trace("[login] 收到授权码");

    let mut s = handle.finish(&code)?;
    let token = ensure_console_token(&mut s)?;
    save_session(&s)?;
    trace("[login] 凭据已保存");

    usage_with(&token)
}

// ───────────────────────── 验证用（给 src/bin 下的调试工具）─────────────────────────

/// 用已有的控制台令牌查一次额度
pub fn debug_query_usage(token: &str) -> Result<Usage, String> {
    let (pct, used, total, reset) = query_usage(token)?;
    let account = query_account(token).unwrap_or_default();
    Ok(Usage {
        used_pct: pct,
        used_credits: used,
        total_credits: total,
        reset_at_ms: reset,
        account,
    })
}

/// 只刷新 token，供修复工具使用（不碰文件、不碰 STS）
pub fn debug_refresh(refresh_token: &str) -> Result<Session, String> {
    let stub = Session {
        access_token: String::new(),
        refresh_token: refresh_token.to_string(),
        expires_at: 0,
        sts: Sts::default(),
        console_token: String::new(),
    };
    refresh_session(&stub)
}

/// 用固定输入算一遍签名，供 test_sig 与 Node 实现对比
pub fn debug_signature_preview() -> String {
    let sts = Sts {
        access_key_id: "STS.testak".into(),
        access_key_secret: "testsk".into(),
        security_token: "fakests".into(),
        expires_at: 0,
    };
    let body = "{}";
    let body_hash = sha256_hex(body);

    let host = MODELSTUDIO_HOST;
    let pathname = "/modelstudio/cli/generateAccessToken";
    let date = "2026-12-14T14:00:00Z";
    let nonce = "abc-123";

    let mut h: BTreeMap<String, String> = BTreeMap::new();
    h.insert("host".into(), host.into());
    h.insert("x-acs-action".into(), "GenerateCLIAccessToken".into());
    h.insert("x-acs-version".into(), "2026-02-10".into());
    h.insert("x-acs-date".into(), date.into());
    h.insert("x-acs-signature-nonce".into(), nonce.into());
    h.insert("x-acs-content-sha256".into(), body_hash.clone());
    h.insert("content-type".into(), "application/json".into());
    h.insert("x-acs-security-token".into(), sts.security_token.clone());

    let keys: Vec<&str> = h.keys().map(|s| s.as_str()).collect();
    let canonical_headers: String = keys.iter().map(|k| format!("{}:{}\n", k, h[*k])).collect();
    let signed = keys.join(";");
    let canonical_request = ["POST", pathname, "", &canonical_headers, &signed, &body_hash].join("\n");
    let cr_hash = sha256_hex(&canonical_request);
    let sts_str = format!("ACS3-HMAC-SHA256\n{}", cr_hash);
    let sig = hmac_sha256_hex(&sts.access_key_secret, &sts_str);

    format!(
        "canonical_request={:?}\ncanonical_request_hash={}\nsigned_headers={}\nsignature={}",
        canonical_request, cr_hash, signed, sig
    )
}

// ───────────────────────── 取消授权（注销时调）─────────────────────────

pub fn revoke(s: &Session) {
    if s.access_token.is_empty() {
        return;
    }
    let url = format!("{}/v1/revoke", OAUTH_BASE);
    let body = format!(
        "client_id={}&token={}",
        CLIENT_ID,
        form_escape(&s.access_token)
    );
    let _ = http::post_form(
        &url,
        "Content-Type: application/x-www-form-urlencoded",
        &body,
    );
}
