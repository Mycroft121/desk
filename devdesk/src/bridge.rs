// JS ↔ Rust 的桥
//
// 页面 → Rust：window.chrome.webview.postMessage({id, cmd, ...})
// Rust → 页面：ExecuteScript 调 window.__devdesk.resolve(id, ok, payload)
//
// 设计要点：页面永远拿不到 access_token / STS / console token，
// 所有签名和 HTTP 都在 Rust 侧完成。

use std::cell::RefCell;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::auth;

/// 工作线程 → UI 线程投递结果用的自定义消息
pub const WM_APP_REPLY: u32 = WM_APP + 10;

thread_local! {
    static CORE: RefCell<Option<ICoreWebView2>> = const { RefCell::new(None) };
}

/// UI 线程的窗口句柄，工作线程 PostMessage 用。
///
/// 注意：这里必须用全局变量，不能用 thread_local —— reply() 是在工作线程里
/// 被调用的，如果做成 thread_local，工作线程读到的是自己那份初始值 0，
/// PostMessageW 就永远不会发出去，页面的 promise 会一直挂着。
static HOST: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// 跨线程结果队列：工作线程往里塞，UI 线程取出来执行 ExecuteScript
static OUTBOX: std::sync::Mutex<Vec<(String, bool, String)>> = std::sync::Mutex::new(Vec::new());

pub fn set_core(core: ICoreWebView2) {
    CORE.with(|c| *c.borrow_mut() = Some(core));
}

pub fn set_host(hwnd: HWND) {
    HOST.store(
        hwnd.0 as isize,
        std::sync::atomic::Ordering::SeqCst,
    );
}

fn eval(js: &str) {
    CORE.with(|c| {
        if let Some(core) = c.borrow().as_ref() {
            let h = webview2_com::ExecuteScriptCompletedHandler::create(Box::new(|_hr, _r: String| Ok(())));
            let code = HSTRING::from(js);
            unsafe {
                let _ = core.ExecuteScript(&code, &h);
            }
            std::mem::forget(h);
        }
    });
}

fn push_result(id: &str, ok: bool, payload: &str) {
    let js = format!(
        "(function(){{try{{window.__devdesk&&window.__devdesk.resolve({}, {}, JSON.parse({}));}}catch(e){{console.error(e)}}}})()",
        serde_json::to_string(id).unwrap_or_else(|_| "\"\"".into()),
        if ok { "true" } else { "false" },
        serde_json::to_string(payload).unwrap_or_else(|_| "\"\"".into())
    );
    eval(&js);
}

/// 主动通知页面（不做请求-响应配对）
pub fn emit(event: &str, payload: &str) {
    let js = format!(
        "(function(){{try{{window.__devdesk&&window.__devdesk.emit({}, JSON.parse({}));}}catch(e){{}}}})()",
        serde_json::to_string(event).unwrap_or_else(|_| "\"\"".into()),
        serde_json::to_string(payload).unwrap_or_else(|_| "\"\"".into())
    );
    eval(&js);
}

/// 在 UI 线程调用：把工作线程攒下的结果全部推给页面
pub fn flush_outbox() {
    let items: Vec<(String, bool, String)> = {
        let mut g = match OUTBOX.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        std::mem::take(&mut *g)
    };
    if items.is_empty() {
        return;
    }
    crate::log(&format!("[flush] 推送 {} 条结果到页面", items.len()));
    for (id, ok, payload) in items {
        push_result(&id, ok, &payload);
    }
}

// ───────────────────────── 命令分发 ─────────────────────────

#[derive(Clone, Default)]
pub struct CachedUsage {
    pub used_pct: f64,
    pub used_credits: f64,
    pub total_credits: f64,
    pub reset_at_ms: i64,
    pub account: String,
    pub updated_at: i64,
}

thread_local! {
    static LAST: RefCell<Option<CachedUsage>> = const { RefCell::new(None) };
}

pub fn last_usage() -> Option<CachedUsage> {
    LAST.with(|c| c.borrow().clone())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn usage_json(u: &CachedUsage) -> String {
    serde_json::json!({
        "usedPct": u.used_pct,
        "usedCredits": u.used_credits,
        "totalCredits": u.total_credits,
        "resetAt": u.reset_at_ms,
        "account": u.account,
        "updatedAt": u.updated_at,
    })
    .to_string()
}

fn status_payload() -> String {
    let logged = auth::is_logged_in();
    if !logged {
        return serde_json::json!({ "loggedIn": false }).to_string();
    }
    match last_usage() {
        Some(u) => {
            let mut v: serde_json::Value =
                serde_json::from_str(&usage_json(&u)).unwrap_or(serde_json::json!({}));
            v["loggedIn"] = serde_json::json!(true);
            v.to_string()
        }
        None => serde_json::json!({ "loggedIn": true }).to_string(),
    }
}

/// 处理页面发来的一条消息。所有命令都是同步阻塞的，
/// 因此调用方必须放到工作线程里，不能占用 UI 线程。
pub fn handle(raw: &str) -> Option<(String, bool, String)> {
    let v: serde_json::Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(_) => return None,
    };
    let id = v["id"].as_str().unwrap_or("").to_string();
    let cmd = v["cmd"].as_str().unwrap_or("");
    if id.is_empty() {
        return None;
    }

    let out = match cmd {
        "status" => {
            // 首次进来先看看本机 bl CLI 有没有现成登录态，有就接管
            auth::try_adopt_bl_cli(crate::log);
            (true, status_payload())
        }

        "refresh" => match auth::fetch_usage() {
            Ok(u) => {
                let cu = CachedUsage {
                    used_pct: u.used_pct,
                    used_credits: u.used_credits,
                    total_credits: u.total_credits,
                    reset_at_ms: u.reset_at_ms,
                    account: u.account,
                    updated_at: now_ms(),
                };
                LAST.with(|c| *c.borrow_mut() = Some(cu.clone()));
                let mut j: serde_json::Value =
                    serde_json::from_str(&usage_json(&cu)).unwrap_or(serde_json::json!({}));
                j["loggedIn"] = serde_json::json!(true);
                (true, j.to_string())
            }
            Err(e) => {
                // 登录态彻底失效：把本地凭据清掉，页面收到 needLogin 后回登录页。
                if auth::is_auth_error(&e) {
                    auth::clear_session();
                    LAST.with(|c| *c.borrow_mut() = None);
                    crate::log("[refresh] 登录态失效，已清除本地凭据");
                    return Some((
                        id,
                        true,
                        serde_json::json!({
                            "loggedIn": false,
                            "needLogin": true,
                            "error": auth::strip_auth_prefix(&e),
                        })
                        .to_string(),
                    ));
                }
                (false, serde_json::json!({ "error": e }).to_string())
            }
        },

        "login" => match auth::login_and_fetch(crate::open_url, crate::log) {
            Ok(u) => {
                let cu = CachedUsage {
                    used_pct: u.used_pct,
                    used_credits: u.used_credits,
                    total_credits: u.total_credits,
                    reset_at_ms: u.reset_at_ms,
                    account: u.account,
                    updated_at: now_ms(),
                };
                LAST.with(|c| *c.borrow_mut() = Some(cu.clone()));
                let mut j: serde_json::Value =
                    serde_json::from_str(&usage_json(&cu)).unwrap_or(serde_json::json!({}));
                j["loggedIn"] = serde_json::json!(true);
                (true, j.to_string())
            }
            Err(e) => (false, serde_json::json!({ "error": e }).to_string()),
        },

        "logout" => {
            if let Some(s) = auth::load_session() {
                auth::revoke(&s);
            }
            auth::clear_session();
            LAST.with(|c| *c.borrow_mut() = None);
            (true, serde_json::json!({ "ok": true }).to_string())
        }

        // 用系统默认浏览器打开链接。
        // 页面里的 window.open 在 WebView2 里会被拦，也不该在应用窗口内导航，
        // 所以统一交给 Rust 侧 ShellExecute。
        "open" => {
            let url = v["url"].as_str().unwrap_or("").trim();
            // 只放行 http/https，避免被拼出 file:// 或 javascript: 之类的地址
            if url.starts_with("http://") || url.starts_with("https://") {
                crate::open_url(url);
                (true, serde_json::json!({ "ok": true }).to_string())
            } else {
                (
                    false,
                    serde_json::json!({ "error": "只支持 http/https 链接" }).to_string(),
                )
            }
        }

        // 项目 URL 数据：读写 %LOCALAPPDATA%\DevDesk\projects.json
        // 前端只传/取 JSON 字符串，结构由前端自己管，Rust 侧不关心字段含义。
        "projects.load" => match crate::store::load_projects() {
            Ok(s) => (true, s),
            Err(e) => (false, serde_json::json!({ "error": e }).to_string()),
        },

        "projects.save" => {
            let data = v["data"].as_str().unwrap_or("");
            crate::log(&format!(
                "[projects.save] 收到 {} 字节，data 字段类型={}",
                data.len(),
                if v["data"].is_null() { "null" } else { "string" }
            ));
            match crate::store::save_projects(data) {
                Ok(()) => (
                    true,
                    serde_json::json!({
                        "ok": true,
                        "path": crate::store::projects_file_hint(),
                    })
                    .to_string(),
                ),
                Err(e) => {
                    crate::log(&format!("[projects.save] 失败: {}", e));
                    (false, serde_json::json!({ "error": e }).to_string())
                }
            }
        }

        // 让页面知道数据文件在哪，界面上要给用户看
        "projects.path" => (
            true,
            serde_json::json!({ "path": crate::store::projects_file_hint() }).to_string(),
        ),

        // 待办清单：读写 %LOCALAPPDATA%\DevDesk\todos.json
        "todos.load" => match crate::store::load_todos() {
            Ok(s) => (true, s),
            Err(e) => (false, serde_json::json!({ "error": e }).to_string()),
        },

        "todos.save" => {
            let data = v["data"].as_str().unwrap_or("");
            match crate::store::save_todos(data) {
                Ok(()) => (
                    true,
                    serde_json::json!({
                        "ok": true,
                        "path": crate::store::todos_file_hint(),
                    })
                    .to_string(),
                ),
                Err(e) => {
                    crate::log(&format!("[todos.save] 失败: {}", e));
                    (false, serde_json::json!({ "error": e }).to_string())
                }
            }
        }

        _ => (false, serde_json::json!({ "error": "未知命令" }).to_string()),
    };

    Some((id, out.0, out.1))
}

/// 在工作线程调用：把结果塞进队列并唤醒 UI 线程
pub fn reply(id: &str, ok: bool, payload: &str) {
    let n = {
        let mut g = match OUTBOX.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        g.push((id.to_string(), ok, payload.to_string()));
        g.len()
    };
    let h = HOST.load(std::sync::atomic::Ordering::SeqCst);
    crate::log(&format!(
        "[reply] id={} ok={} len={} host=0x{:x} 待发={}",
        id,
        ok,
        payload.len(),
        h,
        n
    ));
    if h != 0 {
        let posted = unsafe {
            PostMessageW(
                HWND(h as *mut core::ffi::c_void),
                WM_APP_REPLY,
                WPARAM(0),
                LPARAM(0),
            )
        };
        if let Err(e) = posted {
            crate::log(&format!("[reply] PostMessage 失败: {}", e));
        }
    } else {
        crate::log("[reply] 没有窗口句柄，结果无人接收");
    }
}
