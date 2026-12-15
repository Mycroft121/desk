// 本地 JSON 文件存储：项目 URL 管理数据
//
// 放在 %LOCALAPPDATA%\DevDesk\projects.json，跟 auth.json 同一个目录。
// 为什么不用 localStorage：
//   —— 换机器、清缓存就没了，而这份地址表是日常要用的东西，丢了很烦。
//   —— 放在数据目录里能跟 auth.json 一起备份、一起带走。
//
// 写入用「先写临时文件再 rename」：直接覆盖写如果中途断电，
// 文件会变成半截，整份数据就废了。rename 是原子的，中途挂掉要么是旧的、要么是新的。

use std::path::PathBuf;

/// 单个文件的上限。地址表正常也就几十 KB，给 4MB 已经非常宽松，
/// 主要是挡住前端 bug 或恶意构造导致的超大写入。
const MAX_BYTES: usize = 4 * 1024 * 1024;

fn data_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(format!("{}\\DevDesk", base))
}

pub fn projects_path() -> PathBuf {
    data_dir().join("projects.json")
}

/// 读整份数据。文件不存在是正常情况（首次运行），返回空对象。
pub fn load_projects() -> Result<String, String> {
    let p = projects_path();
    match std::fs::read_to_string(&p) {
        Ok(s) => {
            // 必须能解析成 JSON 再交出去，否则前端拿到半截文件会更难排查
            serde_json::from_str::<serde_json::Value>(&s)
                .map_err(|e| format!("projects.json 内容损坏: {}", e))?;
            if s.len() > MAX_BYTES {
                return Err("projects.json 过大，拒绝读取".to_string());
            }
            Ok(s)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(serde_json::json!({ "projects": [] }).to_string())
        }
        Err(e) => Err(format!("读取 projects.json 失败: {}", e)),
    }
}

/// 同一个文件不能并发写。
///
/// 之前踩过：前端连着发两次保存，两条工作线程共用 projects.json.tmp，
/// 第一条 rename 成功后临时文件没了，第二条就报「系统找不到指定的文件」。
/// 用互斥锁把写入串起来，顺带让临时文件带随机后缀，双重保险。
static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 写整份数据。先写 .tmp 再 rename，避免写一半留下坏文件。
pub fn save_projects(json: &str) -> Result<(), String> {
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

    let target = projects_path();
    // 带随机后缀，即使锁失效也不会互相覆盖临时文件
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!("projects.json.{}.tmp", nonce));

    std::fs::write(&tmp, json).map_err(|e| format!("写入临时文件失败: {}", e))?;

    // Windows 上 rename 到已存在的文件会失败，所以先删目标。
    let _ = std::fs::remove_file(&target);
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换 projects.json 失败: {}", e)
    })
}

/// 备份/导出：返回文件路径，前端提示用
pub fn projects_file_hint() -> String {
    projects_path().to_string_lossy().to_string()
}
