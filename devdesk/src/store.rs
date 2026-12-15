// 本地 JSON 文件存储
//
// 目前管两份数据，都放在 %LOCALAPPDATA%\DevDesk\ 下，跟 auth.json 同一个目录：
//   projects.json  项目 URL 地址表
//   todos.json     待办清单
//
// 为什么不用 localStorage：
//   —— 换机器、清缓存就没了，而这两份都是日常要用的东西，丢了很烦。
//   —— 放在数据目录里能跟 auth.json 一起备份、一起带走。
//
// 写入用「先写临时文件再 rename」：直接覆盖写如果中途断电，
// 文件会变成半截，整份数据就废了。rename 是原子的，中途挂掉要么是旧的、要么是新的。

use std::path::PathBuf;

/// 单个文件的上限。这类数据正常也就几十 KB，给 4MB 已经非常宽松，
/// 主要是挡住前端 bug 或恶意构造导致的超大写入。
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// 同一个文件不能并发写。
///
/// 之前踩过：前端连着发两次保存，两条工作线程共用同一个 .tmp，
/// 第一条 rename 成功后临时文件没了，第二条就报「系统找不到指定的文件」。
/// 用互斥锁把写入串起来，顺带让临时文件带随机后缀，双重保险。
static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn data_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(format!("{}\\DevDesk", base))
}

fn path_of(name: &str) -> PathBuf {
    data_dir().join(name)
}

/// 读整份数据。文件不存在是正常情况（首次运行），返回 fallback。
fn load(name: &str, fallback: serde_json::Value) -> Result<String, String> {
    let p = path_of(name);
    match std::fs::read_to_string(&p) {
        Ok(s) => {
            if s.len() > MAX_BYTES {
                return Err(format!("{} 过大，拒绝读取", name));
            }
            // 必须能解析成 JSON 再交出去，否则前端拿到半截文件会更难排查
            serde_json::from_str::<serde_json::Value>(&s)
                .map_err(|e| format!("{} 内容损坏: {}", name, e))?;
            Ok(s)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(fallback.to_string()),
        Err(e) => Err(format!("读取 {} 失败: {}", name, e)),
    }
}

/// 写整份数据。先写 .tmp 再 rename，避免写一半留下坏文件。
fn save(name: &str, json: &str) -> Result<(), String> {
    if json.len() > MAX_BYTES {
        return Err(format!(
            "数据过大（{} 字节），上限 {} 字节",
            json.len(),
            MAX_BYTES
        ));
    }
    // 先校验是合法 JSON，别把坏数据写进去
    serde_json::from_str::<serde_json::Value>(json)
        .map_err(|e| format!("要保存的内容不是合法 JSON: {}", e))?;

    let _guard = SAVE_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败: {}", e))?;

    let target = path_of(name);
    // 带随机后缀，即使锁失效也不会互相覆盖临时文件
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!("{}.{}.tmp", name, nonce));

    std::fs::write(&tmp, json).map_err(|e| format!("写入临时文件失败: {}", e))?;

    // Windows 上 rename 到已存在的文件会失败，所以先删目标。
    let _ = std::fs::remove_file(&target);
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换 {} 失败: {}", name, e)
    })
}

// ───────────────────────── 项目 URL 地址表 ─────────────────────────

pub fn load_projects() -> Result<String, String> {
    load("projects.json", serde_json::json!({ "projects": [] }))
}

pub fn save_projects(json: &str) -> Result<(), String> {
    save("projects.json", json)
}

pub fn projects_file_hint() -> String {
    path_of("projects.json").to_string_lossy().to_string()
}

// ───────────────────────── 待办清单 ─────────────────────────

pub fn load_todos() -> Result<String, String> {
    load("todos.json", serde_json::json!({ "todos": [] }))
}

pub fn save_todos(json: &str) -> Result<(), String> {
    save("todos.json", json)
}

pub fn todos_file_hint() -> String {
    path_of("todos.json").to_string_lossy().to_string()
}
