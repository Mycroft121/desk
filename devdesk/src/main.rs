// 研发效能台 —— Windows 桌面外壳 (devdesk)
//
// 技术栈 : 纯 Rust + webview2-com，复用系统自带的 WebView2 运行时
// 构建   : GNU toolchain 可用；不依赖 MSVC / windres / dlltool
// 分发   : devdesk.exe + WebView2Loader.dll，合计约 450KB
//
// 界面来源: 编译期把 workbench/token-balance.html 内嵌进 exe；
//          运行时写入 %LOCALAPPDATA%\DevDesk\www\index.html，
//          再通过虚拟主机 https://app.local/ 加载 ——
//          这样页面拥有真实 origin，localStorage 可以正常持久化。
//
// 关键设计：WebView2 的 Navigate 不能在 controller-created 回调里直接调用
// （会重入 COM 导致卡死），必须 PostMessage 回消息循环后再导航。

#![windows_subsystem = "windows"]

mod auth;
mod bridge;
mod http;
mod store;

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, Microsoft::Web::WebView2::Win32::*,
};
use windows::{
    core::{Interface, PCWSTR, PWSTR, HSTRING},
    Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Win32::Graphics::Gdi::{UpdateWindow, COLOR_WINDOW, HBRUSH},
    Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
    Win32::System::LibraryLoader::GetModuleHandleW,
    Win32::UI::WindowsAndMessaging::*,
};

// ───────────────────────────── 内嵌资源 ─────────────────────────────

const APP_HTML: &str = include_str!("../../workbench/token-balance.html");
const APP_TITLE: &str = "研发效能台";
const APP_HOST: &str = "app.local";

const WIN_W: i32 = 1120;
const WIN_H: i32 = 780;
const MIN_W: i32 = 760;
const MIN_H: i32 = 540;

const DATA_DIR: &str = "DevDesk";

// 自定义消息：环境就绪后，从消息循环里执行导航
const WM_APP_NAVIGATE: u32 = WM_APP + 1;
const WM_APP_PROBE: u32 = WM_APP + 2;

// ───────────────────────────── DPI ─────────────────────────────

#[link(name = "user32")]
extern "system" {
    fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    fn GetDpiForWindow(hwnd: HWND) -> u32;
}

const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;

fn dpi_of(hwnd: HWND) -> u32 {
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d == 0 { 96 } else { d }
}

fn scale(v: i32, dpi: u32) -> i32 {
    ((v as i64 * dpi as i64) / 96) as i32
}

// ───────────────────────────── 全局状态 ─────────────────────────────

thread_local! {
    static CONTROLLER: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
    static CORE: RefCell<Option<ICoreWebView2>> = const { RefCell::new(None) };
    static WWW_DIR: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

const PROBE_TIMER: usize = 0x1001;

const PROBE_JS: &str = r#"
    (function(){
        var out = {
            href: location.href,
            ready: document.readyState,
            title: document.title,
            bodyLen: document.body ? document.body.innerHTML.length : -1,
            idCount: document.querySelectorAll('[id]').length
        };
        var r = document.getElementById('remainPct');
        var u = document.getElementById('usedPct');
        var d = document.getElementById('resetDate');
        out.remain = r ? r.textContent : null;
        out.used   = u ? u.textContent : null;
        out.reset  = d ? d.textContent : null;
        try { out.ls = localStorage.length + ' keys'; } catch(e) { out.ls = 'ERR:' + e.name; }
        // 页面结构自检：三个页面（Token / 项目 URL / 待办）
        function on(id){ var e = document.getElementById(id); return e ? (e.classList.contains('on') ? 'on' : 'off') : 'X'; }
        out.pageToken = on('pageToken');
        out.pageUrl   = on('pageUrl');
        out.pageTodo  = on('pageTodo');
        out.hasNavUrl  = !!document.getElementById('navUrl');
        out.hasNavTodo = !!document.getElementById('navTodo');
        // 账号卡（内嵌在 Token 页）
        function disp(id){ var e = document.getElementById(id); return e ? (e.style.display === 'none' ? 'hidden' : 'show') : 'X'; }
        out.gate    = disp('gate');
        out.main    = disp('mainCard');
        out.accCard = disp('accCard');
        out.accName = (document.getElementById('accName') || {}).textContent;
        out.accQuota= (document.getElementById('accQuota')|| {}).textContent;
        // 项目 URL 页
        out.projCount  = document.querySelectorAll('#urlProjects .uitem').length;
        out.cardCount  = document.querySelectorAll('#urlGrid .ucard').length;
        out.svcCount   = document.querySelectorAll('#urlGrid .usvc:not(.add)').length;
        out.tagCount   = document.querySelectorAll('#urlTags .utag').length;
        // 任务看板页
        out.boardCols   = document.querySelectorAll('#tdBoard .col').length;
        out.boardCards  = document.querySelectorAll('#tdBoard .tcard').length;
        out.todoBadge   = (document.getElementById('navTodoCount') || {}).textContent;
        // 回收站 / 归档 / 管理 三个入口
        out.hasManage   = !!document.getElementById('btnTdManage');
        out.hasArchive  = !!document.getElementById('btnTdArchive');
        out.hasTrash    = !!document.getElementById('btnTdTrash');
        out.archCount   = (document.getElementById('tdArchCount') || {}).textContent;
        out.trashCount  = (document.getElementById('tdTrashCount') || {}).textContent;
        // 三个弹层都在页面里（默认关闭）
        out.masks = ['tdEditMask','tdManageMask','tdRecMask'].map(function(id){
            var e = document.getElementById(id);
            return e ? (e.classList.contains('on') ? 'open' : 'shut') : 'X';
        }).join(',');
        // 卡片上的边框告警计数
        out.dueToday = document.querySelectorAll('#tdBoard .tcard.due-today').length;
        out.dueOver  = document.querySelectorAll('#tdBoard .tcard.due-over').length;
        out.hasUserBtn = !!document.getElementById('userBtn');
        out.hasBtnLogout = !!document.getElementById('btnLogout');
        out.logoutLabel = (function(){
            var b = document.getElementById('btnLogout');
            return b ? b.textContent.trim() : null;
        })();
        return JSON.stringify(out);
    })()
"#;

/// 自检脚本：真实走一遍点击，验证三个页面切换、项目 URL 页、待办清单。
/// 只在设置了 DEVDESK_SELFTEST=1 时执行，正常使用不会跑。
const SELFTEST_JS: &str = r#"
    (function(){
        var log = [];
        var errs = [];
        window.addEventListener('error', function(e){ errs.push(e.message); });
        function on(id){ var e = document.getElementById(id); return e ? (e.classList.contains('on') ? 'on' : 'off') : 'X'; }
        function snap(tag){
            log.push(tag + ' => token:' + on('pageToken') + ' url:' + on('pageUrl') + ' todo:' + on('pageTodo'));
        }
        snap('初始');

        // 切到项目 URL 页
        var nu = document.getElementById('navUrl');
        if (!nu) { return 'FAIL: 没有 navUrl'; }
        nu.click();
        snap('点项目URL');
        var projCount = document.querySelectorAll('#urlProjects .uitem').length;
        var cardCount = document.querySelectorAll('#urlGrid .ucard').length;
        var svcCount  = document.querySelectorAll('#urlGrid .usvc:not(.add)').length;
        var tagCount  = document.querySelectorAll('#urlTags .utag').length;

        var se = document.getElementById('urlSearch');
        se.value = '大丰';
        se.dispatchEvent(new Event('input', { bubbles: true }));
        var afterSearch = document.querySelectorAll('#urlGrid .ucard').length;
        se.value = '';
        se.dispatchEvent(new Event('input', { bubbles: true }));

        // 切到任务看板
        var nt = document.getElementById('navTodo');
        if (!nt) { return 'FAIL: 没有 navTodo'; }
        nt.click();
        snap('点任务看板');

        var colCount = document.querySelectorAll('#tdBoard .col').length;
        var colNames = [];
        var cs = document.querySelectorAll('#tdBoard .col .nm');
        for (var i = 0; i < cs.length; i++) colNames.push(cs[i].textContent);

        var todoBefore = document.querySelectorAll('#tdBoard .tcard').length;

        // 加一条：带标签、日期 —— 应落在「待办」栏
        var ti = document.getElementById('tdInput');
        ti.value = '自检添加的任务 #测试 @12-31';
        document.getElementById('btnTdAdd').click();
        var todoAfterAdd = document.querySelectorAll('#tdBoard .tcard').length;
        var todoColCount = document.querySelectorAll('#tdBoard .col[data-col="todo"] .tcard').length;
        var addedTxt = (document.querySelector('#tdBoard .col[data-col="todo"] .tcard .tx') || {}).textContent;

        // 拖拽：把「待办」栏的卡片拖到「进行中」
        // 直接派发 dragover/drop，模拟真实的拖放序列
        var card = document.querySelector('#tdBoard .col[data-col="todo"] .tcard');
        var targetCol = document.querySelector('#tdBoard .col[data-col="doing"] .colbody');
        var dragOk = false, dropOk = false;
        if (card && targetCol) {
            var dt = new DataTransfer();
            var evStart = new DragEvent('dragstart', { bubbles: true, dataTransfer: dt });
            card.dispatchEvent(evStart);
            dragOk = card.classList.contains('dragging');

            targetCol.dispatchEvent(new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: dt }));
            targetCol.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }));
            dropOk = true;
        }
        var doingCount = document.querySelectorAll('#tdBoard .col[data-col="doing"] .tcard').length;
        var todoAfterDrag = document.querySelectorAll('#tdBoard .col[data-col="todo"] .tcard').length;
        var badgeAfterDrag = (document.getElementById('navTodoCount') || {}).textContent;

        // 再拖到「已完成」
        var card2 = document.querySelector('#tdBoard .col[data-col="doing"] .tcard');
        var doneCol = document.querySelector('#tdBoard .col[data-col="done"] .colbody');
        if (card2 && doneCol) {
            var dt2 = new DataTransfer();
            card2.dispatchEvent(new DragEvent('dragstart', { bubbles: true, dataTransfer: dt2 }));
            doneCol.dispatchEvent(new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: dt2 }));
            doneCol.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt2 }));
        }
        var doneCount = document.querySelectorAll('#tdBoard .col[data-col="done"] .tcard').length;
        var doneStruck = !!document.querySelector('#tdBoard .col[data-col="done"] .tcard.done');
        var badgeAfterDone = (document.getElementById('navTodoCount') || {}).textContent;

        // 进度条文案
        var progressTxt = (document.getElementById('tdProgressText') || {}).textContent;

        // ── 新增功能自检 ──
        // 1) 管理弹层：建一个「项目」，看卡片上能不能选到
        document.getElementById('btnTdManage').click();
        var manageOpen = document.getElementById('tdManageMask').classList.contains('on');
        var manageTabs = document.querySelectorAll('#tdManageTabs button').length;

        // 三个 tab 逐一点开，确认都能渲染出表单
        var tabOk = [];
        var tabBtns = document.querySelectorAll('#tdManageTabs button');
        for (var ti2 = 0; ti2 < tabBtns.length; ti2++) {
            tabBtns[ti2].click();
            tabOk.push(!!document.getElementById('mfName'));
        }
        // 停回「项目」页签再建一条
        document.querySelector('#tdManageTabs button[data-tab="proj"]').click();
        var mname = document.getElementById('mfName');
        mname.value = '自检项目';
        document.getElementById('mfAdd').click();
        var projRows = document.querySelectorAll('#tdManageBody .mlist .row').length;
        // 建完切到标签页签，确认刚才的标签也被收进字典了
        document.querySelector('#tdManageTabs button[data-tab="tag"]').click();
        var tagRows = document.querySelectorAll('#tdManageBody .mlist .row').length;
        document.getElementById('tdManageClose').click();
        var manageClosed = !document.getElementById('tdManageMask').classList.contains('on');

        // 2) 编辑弹层：双击卡片打开，改项目 / 加标签 / 设当天日期
        var firstCard = document.querySelector('#tdBoard .col[data-col="todo"] .tcard');
        var editOpened = false, hasProjSel = false, hasTagPick = false;
        if (firstCard) {
            firstCard.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
            editOpened = document.getElementById('tdEditMask').classList.contains('on');
            hasProjSel = !!document.getElementById('efProj') && document.getElementById('efProj').options.length > 1;
            hasTagPick = document.querySelectorAll('#efTags .tg').length > 0;

            // 选项目、勾一个标签、把截止日期设成今天
            var ps = document.getElementById('efProj');
            if (ps && ps.options.length > 1) ps.selectedIndex = 1;
            var tg1 = document.querySelector('#efTags .tg');
            if (tg1) tg1.click();
            var today = new Date();
            var mm = today.getMonth() + 1, dd = today.getDate();
            var todayIso = today.getFullYear() + '-' + (mm < 10 ? '0' + mm : mm) + '-' + (dd < 10 ? '0' + dd : dd);
            document.getElementById('efDue').value = todayIso;
            document.getElementById('tdEditOk').click();
        }
        var editClosed = !document.getElementById('tdEditMask').classList.contains('on');
        // 当天到期 → 卡片应有 due-today 类（黄框）
        var todayCard = document.querySelector('#tdBoard .tcard.due-today');
        var dueTodayOk = !!todayCard;
        var hasProjChip = document.querySelectorAll('#tdBoard .tcard .chip').length > 0;

        // 3) 归档：把已完成栏的卡片归档，看板里应少一张
        var doneCardBtn = document.querySelector('#tdBoard .col[data-col="done"] [data-act="arch"]');
        var doneBeforeArch = document.querySelectorAll('#tdBoard .col[data-col="done"] .tcard').length;
        if (doneCardBtn) doneCardBtn.click();
        var doneAfterArch = document.querySelectorAll('#tdBoard .col[data-col="done"] .tcard').length;
        var archCount = (document.getElementById('tdArchCount') || {}).textContent;

        // 打开归档列表，确认能列出来并取消归档
        document.getElementById('btnTdArchive').click();
        var archRows = document.querySelectorAll('#tdRecBody .rc').length;
        var unarchBtn = document.querySelector('#tdRecBody [data-rec="unarch"]');
        if (unarchBtn) unarchBtn.click();
        var doneAfterUnarch = document.querySelectorAll('#tdBoard .col[data-col="done"] .tcard').length;
        document.getElementById('tdRecClose').click();

        // 4) 回收站：删一张 → 回收站里有 → 恢复 → 回看板
        var cardsBeforeDel = document.querySelectorAll('#tdBoard .tcard').length;
        var victim = document.querySelector('#tdBoard .col[data-col="todo"] .tcard');
        var victimId = victim ? victim.getAttribute('data-tid') : null;
        if (victim) {
            var db = victim.querySelector('[data-act="del"]');
            if (db) db.click();
        }
        var cardsAfterDel = document.querySelectorAll('#tdBoard .tcard').length;
        var trashCount = (document.getElementById('tdTrashCount') || {}).textContent;

        document.getElementById('btnTdTrash').click();
        var trashRows = document.querySelectorAll('#tdRecBody .rc').length;
        var recBtn = document.querySelector('#tdRecBody [data-rec="restore"]');
        if (recBtn) recBtn.click();
        var cardsAfterRestore = document.querySelectorAll('#tdBoard .tcard').length;
        document.getElementById('tdRecClose').click();

        // 5) 逾期红框：把某张卡的截止日期改成昨天
        var y = new Date(Date.now() - 86400000);
        var ym = y.getMonth() + 1, yd = y.getDate();
        var yesterday = y.getFullYear() + '-' + (ym < 10 ? '0' + ym : ym) + '-' + (yd < 10 ? '0' + yd : yd);
        var anyCard = document.querySelector('#tdBoard .tcard');
        var overOk = false;
        if (anyCard) {
            anyCard.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
            document.getElementById('efDue').value = yesterday;
            document.getElementById('tdEditOk').click();
            overOk = !!document.querySelector('#tdBoard .tcard.due-over');
        }

        // 切回 Token 页
        document.getElementById('navToken').click();
        snap('切回Token');

        return JSON.stringify({
            steps: log,
            errs: errs,
            projCount: projCount,
            cardCount: cardCount,
            svcCount: svcCount,
            tagCount: tagCount,
            afterSearch: afterSearch,
            colCount: colCount,
            colNames: colNames,
            todoBefore: todoBefore,
            todoAfterAdd: todoAfterAdd,
            todoColCount: todoColCount,
            addedTxt: addedTxt,
            dragOk: dragOk,
            dropOk: dropOk,
            doingCount: doingCount,
            todoAfterDrag: todoAfterDrag,
            badgeAfterDrag: badgeAfterDrag,
            doneCount: doneCount,
            doneStruck: doneStruck,
            badgeAfterDone: badgeAfterDone,
            progressTxt: progressTxt,
            manageOpen: manageOpen,
            manageTabs: manageTabs,
            tabOk: tabOk,
            projRows: projRows,
            tagRows: tagRows,
            manageClosed: manageClosed,
            editOpened: editOpened,
            hasProjSel: hasProjSel,
            hasTagPick: hasTagPick,
            editClosed: editClosed,
            dueTodayOk: dueTodayOk,
            hasProjChip: hasProjChip,
            doneBeforeArch: doneBeforeArch,
            doneAfterArch: doneAfterArch,
            archCount: archCount,
            archRows: archRows,
            doneAfterUnarch: doneAfterUnarch,
            cardsBeforeDel: cardsBeforeDel,
            cardsAfterDel: cardsAfterDel,
            trashCount: trashCount,
            trashRows: trashRows,
            cardsAfterRestore: cardsAfterRestore,
            overOk: overOk,
            victimId: victimId,
            logoutText: (document.getElementById('btnLogout') || {}).textContent
        });
    })()
"#;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

// ───────────────────────────── 诊断日志 ─────────────────────────────

pub fn log(msg: &str) {
    use std::io::Write;
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    let dir = format!("{}\\{}", base, DATA_DIR);
    let _ = std::fs::create_dir_all(&dir);
    let path = format!("{}\\devdesk.log", dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{}", msg);
    }
}

/// 用系统默认浏览器打开一个 URL（用于 OAuth 授权页）
pub fn open_url(url: &str) {
    let op = wide("open");
    let f = wide(url);
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            PCWSTR(op.as_ptr()),
            PCWSTR(f.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    log(&format!("[open] ShellExecute={} url={}", r, url));
}

// ───────────────────────────── 资源落地 ─────────────────────────────

fn prepare_www() -> Vec<u16> {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());

    let www = format!("{}\\{}\\www", base, DATA_DIR);
    let _ = std::fs::create_dir_all(&www);
    let index = format!("{}\\index.html", www);
    let _ = std::fs::write(&index, APP_HTML);

    wide(&www)
}

fn user_data_dir() -> Vec<u16> {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    let p = format!("{}\\{}\\data", base, DATA_DIR);
    let _ = std::fs::create_dir_all(&p);
    wide(&p)
}

// ───────────────────────────── 布局 ─────────────────────────────

fn resize_webview(hwnd: HWND) {
    let mut rc = RECT::default();
    unsafe {
        if GetClientRect(hwnd, &mut rc).is_err() {
            return;
        }
    }
    CONTROLLER.with(|c| {
        if let Some(ctrl) = c.borrow().as_ref() {
            let _ = unsafe { ctrl.SetBounds(rc) };
        }
    });
}

// ───────────────────────────── 导航（在消息循环里执行） ─────────────────────────────

fn do_navigate(hwnd: HWND) {
    CORE.with(|c| {
        let guard = c.borrow();
        let core = match guard.as_ref() {
            Some(x) => x,
            None => {
                log("[nav] 无 core，放弃");
                return;
            }
        };

        // 先注册 NavigationCompleted，用来拿确切错误码
        unsafe {
            if let Ok(nav) = core.cast::<ICoreWebView2_2>() {
                let handler = webview2_com::NavigationCompletedEventHandler::create(Box::new(
                    |_sender, args: Option<ICoreWebView2NavigationCompletedEventArgs>| {
                        if let Some(a) = args {
                            unsafe {
                                let mut ok = windows::Win32::Foundation::BOOL(0);
                                let _ = a.IsSuccess(&mut ok);
                                let mut st = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                                let _ = a.WebErrorStatus(&mut st);
                                log(&format!(
                                    "[navdone] success={} status={:?}",
                                    ok.as_bool(),
                                    st
                                ));
                            }
                        } else {
                            log("[navdone] args=None");
                        }
                        Ok(())
                    },
                ));
                let mut token = windows::Win32::System::WinRT::EventRegistrationToken::default();
                let hr = nav.add_NavigationCompleted(&handler, &mut token);
                log(&format!("[nav] 事件注册 ok={}", hr.is_ok()));
                std::mem::forget(handler);
            }
        }

        // 虚拟主机映射 https://app.local/ -> %LOCALAPPDATA%\DevDesk\www
        let mapped = match core.cast::<ICoreWebView2_3>() {
            Ok(c3) => WWW_DIR.with(|d| {
                let dir = d.borrow();
                let host = wide(APP_HOST);
                unsafe {
                    c3.SetVirtualHostNameToFolderMapping(
                        PCWSTR(host.as_ptr()),
                        PCWSTR(dir.as_ptr()),
                        COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
                    )
                    .is_ok()
                }
            }),
            Err(_) => false,
        };

        // 依次尝试多种加载方式，第一个成功的即采用
        let mut loaded = false;

        if mapped {
            let url = format!("https://{}/index.html", APP_HOST);
            log(&format!("[nav] 尝试虚拟主机: {}", url));
            let u = wide(&url);
            unsafe {
                if core.Navigate(PCWSTR(u.as_ptr())).is_ok() {
                    log("[nav] 虚拟主机导航已投递");
                    loaded = true;
                }
            }
        }

        if !loaded {
            // 退回本地文件 URL —— 这是最稳的一条路，不依赖虚拟主机服务
            let file_url = WWW_DIR.with(|d| {
                let dir = d.borrow();
                let p = String::from_utf16_lossy(&dir[..dir.len().saturating_sub(1)]);
                format!("file:///{}/index.html", p.replace('\\', "/"))
            });
            log(&format!("[nav] 尝试 file: {}", file_url));
            let u = wide(&file_url);
            unsafe {
                if core.Navigate(PCWSTR(u.as_ptr())).is_ok() {
                    log("[nav] file 导航已投递");
                    loaded = true;
                }
            }
        }

        if !loaded {
            log("[nav] 降级 NavigateToString");
            let html = HSTRING::from(APP_HTML);
            unsafe {
                let _ = core.NavigateToString(&html);
            }
        }

        unsafe {
            let t = SetTimer(hwnd, PROBE_TIMER, 3000, None);
            log(&format!("[timer] SetTimer={}", t));
        }
    });
}

fn do_probe(hwnd: HWND) {
    // 健康检查：Source 仍是 about:blank 说明 WebView2 没跑起来（进程崩溃或渲染失败），
    // 此时退回系统浏览器，保证用户总能看到界面。
    CORE.with(|c| {
        let guard = c.borrow();
        if let Some(core) = guard.as_ref() {
            unsafe {
                let mut src = PWSTR::null();
                let url = if core.Source(&mut src).is_ok() {
                    src.to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                log(&format!("[probe] Source={}", url));

                if url.is_empty() || url.starts_with("about:blank") {
                    log("[probe] WebView2 未加载页面，降级到系统浏览器");
                    fallback_browser(hwnd);
                    return;
                }
            }

            let js = HSTRING::from(PROBE_JS);
            let h = webview2_com::ExecuteScriptCompletedHandler::create(Box::new(
                |hr, result: String| {
                    log(&format!("[dom] hr={:?} raw={}", hr.is_ok(), result));
                    Ok(())
                },
            ));
            unsafe {
                match core.ExecuteScript(&js, &h) {
                    Ok(()) => log("[probe] ExecuteScript 已投递"),
                    Err(e) => log(&format!("[probe] ExecuteScript 失败: {:?}", e)),
                }
            }

            // 自检模式：真实点一遍导航按钮，把结果写进日志
            if std::env::var("DEVDESK_SELFTEST").as_deref() == Ok("1") {
                let js2 = HSTRING::from(SELFTEST_JS);
                let h2 = webview2_com::ExecuteScriptCompletedHandler::create(Box::new(
                    |_hr, result: String| {
                        log(&format!("[selftest] {}", result));
                        Ok(())
                    },
                ));
                unsafe {
                    let _ = core.ExecuteScript(&js2, &h2);
                }
                std::mem::forget(h2);
            }
        } else {
            log("[probe] 无 core");
        }
    });
}

// ───────────────────────────── 兜底：系统浏览器 ─────────────────────────────

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut core::ffi::c_void,
        op: PCWSTR,
        file: PCWSTR,
        params: PCWSTR,
        dir: PCWSTR,
        show: i32,
    ) -> isize;
}

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(hwnd: HWND, text: PCWSTR, caption: PCWSTR, utype: u32) -> i32;
}

const SW_SHOWNORMAL: i32 = 1;
const MB_OK: u32 = 0x0000_0000;
const MB_ICONWARNING: u32 = 0x0000_0030;

/// WebView2 不可用时，用系统默认浏览器打开同一个页面
fn fallback_browser(hwnd: HWND) {
    let file_url = WWW_DIR.with(|d| {
        let dir = d.borrow();
        if dir.is_empty() {
            return String::new();
        }
        let p = String::from_utf16_lossy(&dir[..dir.len().saturating_sub(1)]);
        format!("file:///{}/index.html", p.replace('\\', "/"))
    });
    if file_url.is_empty() {
        return;
    }

    let op = wide("open");
    let f = wide(&file_url);
    let r = unsafe {
        ShellExecuteW(
            hwnd.0,
            PCWSTR(op.as_ptr()),
            PCWSTR(f.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    log(&format!("[fallback] ShellExecute={}", r as isize));

    let text = wide(
        "本机 WebView2 内嵌浏览器启动失败，已改用系统浏览器打开工作台。\n\n\
         常见原因：WebView2 运行时被安全软件拦截，或运行环境限制了\n\
         浏览器多进程沙箱。安装/修复 “Microsoft Edge WebView2 Runtime”\n\
         后本窗口即可正常显示界面。",
    );
    let cap = wide("研发效能台");
    unsafe {
        MessageBoxW(hwnd, PCWSTR(text.as_ptr()), PCWSTR(cap.as_ptr()), MB_OK | MB_ICONWARNING);
    }
}

// ───────────────────────────── WebView2 初始化 ─────────────────────────────

fn init_webview(hwnd: HWND) {
    let user_data = user_data_dir();
    log("[init] 开始创建 WebView2 环境");

    let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |hr, env: Option<ICoreWebView2Environment>| {
            log(&format!("[env] ok={} got={}", hr.is_ok(), env.is_some()));
            let env = match env {
                Some(e) => e,
                None => {
                    log("[env] 环境创建失败");
                    return Ok(());
                }
            };

            let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |hr2, ctrl: Option<ICoreWebView2Controller>| {
                    log(&format!(
                        "[ctrl] ok={} got={}",
                        hr2.is_ok(),
                        ctrl.is_some()
                    ));
                    let ctrl = match ctrl {
                        Some(c) => c,
                        None => {
                            log("[ctrl] 控制器创建失败");
                            return Ok(());
                        }
                    };

                    unsafe {
                        let _ = ctrl.SetIsVisible(true);

                        // 先存控制器，resize 才取得到
                        CONTROLLER.with(|c| *c.borrow_mut() = Some(ctrl.clone()));
                        resize_webview(hwnd);
                    }

                    // 取出 core webview
                    match unsafe { ctrl.CoreWebView2() } {
                        Ok(core) => {
                            unsafe {
                                if let Ok(s) = core.Settings() {
                                    let _ = s.SetAreDefaultContextMenusEnabled(false);
                                    let _ = s.SetAreDevToolsEnabled(false);
                                    let _ = s.SetIsStatusBarEnabled(false);
                                    let _ = s.SetIsZoomControlEnabled(false);
                                    if let Ok(s3) = s.cast::<ICoreWebView2Settings3>() {
                                        let _ = s3.SetAreBrowserAcceleratorKeysEnabled(false);
                                    }
                                }
                            }
                            CORE.with(|c| *c.borrow_mut() = Some(core.clone()));
                            bridge::set_core(core.clone());
                            register_message_bridge(core);
                            log("[ctrl] core 就绪");

                            // 关键：不在回调里导航，扔回消息循环
                            unsafe {
                                let _ = PostMessageW(hwnd, WM_APP_NAVIGATE, WPARAM(0), LPARAM(0));
                            }
                        }
                        Err(e) => log(&format!("[ctrl] CoreWebView2 获取失败: {:?}", e)),
                    }

                    Ok(())
                },
            ));

            unsafe {
                let _ = env.CreateCoreWebView2Controller(hwnd, &ctrl_handler);
            }
            Ok(())
        },
    ));

    unsafe {
        // 传 Chromium 启动参数：某些受限环境（安全软件注入、受限账户、
        // 容器/沙箱）会让 WebView2 的沙箱初始化失败，浏览器进程直接崩。
        // --no-sandbox 关掉渲染进程沙箱，--disable-gpu 避免无显卡环境的问题。
        // 从环境变量覆盖，方便排查时切换：
        //   DEVDESK_WEBVIEW_ARGS="--no-sandbox" 或 "" 关闭
        let extra = std::env::var("DEVDESK_WEBVIEW_ARGS").unwrap_or_else(|_| {
            "--no-sandbox --disable-gpu --disable-software-rasterizer".to_string()
        });
        log(&format!("[env-create] 浏览器参数={:?}", extra));

        let opts = webview2_com::CoreWebView2EnvironmentOptions::default();
        if !extra.is_empty() {
            opts.set_additional_browser_arguments(extra.clone());
        }
        // 转成 ICoreWebView2EnvironmentOptions 接口指针传给 API
        let opts_iface: ICoreWebView2EnvironmentOptions = opts.into();

        let r = CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            PCWSTR(user_data.as_ptr()),
            &opts_iface,
            &env_handler,
        );
        log(&format!("[env-create] {:?}", r.is_ok()));
    }
}

// ───────────────────────────── 页面 ↔ 程序 消息桥 ─────────────────────────────

/// 注册 WebMessageReceived。页面发来的每条消息都丢到工作线程处理，
/// 因为刷新额度和登录都要走网络（登录还要等浏览器回调，最多几分钟），
/// 在 UI 线程同步做会直接卡死窗口。
fn register_message_bridge(core: ICoreWebView2) {
    let handler = webview2_com::WebMessageReceivedEventHandler::create(Box::new(
        move |_sender, args: Option<ICoreWebView2WebMessageReceivedEventArgs>| {
            let args = match args {
                Some(a) => a,
                None => return Ok(()),
            };
            let raw = unsafe {
                let mut p = PWSTR::null();
                if args.WebMessageAsJson(&mut p).is_err() {
                    return Ok(());
                }
                p.to_string().unwrap_or_default()
            };
            if raw.is_empty() {
                return Ok(());
            }

            // 只做解析，实际处理放后台
            let v: serde_json::Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(_) => return Ok(()),
            };
            // WebMessageAsJson 会把字符串再包一层 JSON 字符串
            let inner = if let Some(s) = v.as_str() {
                serde_json::from_str::<serde_json::Value>(s).unwrap_or(serde_json::Value::Null)
            } else {
                v
            };
            let id = inner["id"].as_str().unwrap_or("").to_string();
            let cmd = inner["cmd"].as_str().unwrap_or("").to_string();
            if id.is_empty() {
                return Ok(());
            }
            log(&format!("[msg] cmd={} id={}", cmd, id));

            // 必须把整个 inner 原样传下去，不能只挑 id 和 cmd。
            // 之前这里重新拼了一个只有 id/cmd 的 JSON，导致 projects.save 的
            // data 字段在到达 handle() 之前就被丢掉了——保存一直失败，
            // 而日志里看不出任何线索，因为 cmd 是对的、id 也是对的。
            let full = inner.to_string();

            std::thread::spawn(move || {
                match bridge::handle(&full) {
                    Some((id, ok, payload)) => bridge::reply(&id, ok, &payload),
                    None => bridge::reply(&id, false, "{\"error\":\"消息格式错误\"}"),
                }
            });

            Ok(())
        },
    ));

    let mut token = windows::Win32::System::WinRT::EventRegistrationToken::default();
    unsafe {
        let r = core.add_WebMessageReceived(&handler, &mut token);
        log(&format!("[msg] 注册消息桥 ok={}", r.is_ok()));
    }
    std::mem::forget(handler);
}

// ───────────────────────────── 窗口过程 ─────────────────────────────

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            bridge::set_host(hwnd);
            init_webview(hwnd);
            LRESULT(0)
        }
        WM_APP_NAVIGATE => {
            do_navigate(hwnd);
            LRESULT(0)
        }
        WM_APP_PROBE => {
            do_probe(hwnd);
            LRESULT(0)
        }
        // 工作线程处理完请求，回到 UI 线程执行 ExecuteScript
        bridge::WM_APP_REPLY => {
            bridge::flush_outbox();
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == PROBE_TIMER {
                KillTimer(hwnd, PROBE_TIMER);
                do_probe(hwnd);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            resize_webview(hwnd);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mmi = lparam.0 as *mut MINMAXINFO;
            if !mmi.is_null() {
                let d = dpi_of(hwnd);
                (*mmi).ptMinTrackSize.x = scale(MIN_W, d);
                (*mmi).ptMinTrackSize.y = scale(MIN_H, d);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let rc = lparam.0 as *const RECT;
            if !rc.is_null() {
                let r = *rc;
                SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            resize_webview(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ───────────────────────────── 入口 ─────────────────────────────

fn main() {
    log("[boot] main 进入");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        log("[boot] 准备 www 资源");
        let www = prepare_www();
        log("[boot] www 就绪");
        WWW_DIR.with(|d| *d.borrow_mut() = www);

        let hmodule = match GetModuleHandleW(PCWSTR::null()) {
            Ok(h) => h,
            Err(_) => {
                log("[boot] GetModuleHandleW 失败");
                return;
            }
        };
        let hinstance = HINSTANCE(hmodule.0);

        let class_name = wide("DevDeskWebViewHost");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 as isize + 1) as *mut core::ffi::c_void),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };

        if RegisterClassExW(&wc) == 0 {
            log("[boot] RegisterClassExW 失败");
            CoUninitialize();
            return;
        }
        log("[boot] 窗口类注册成功");

        let title = wide(APP_TITLE);

        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let w = WIN_W.min(sw - 80).max(MIN_W);
        let h = WIN_H.min(sh - 120).max(MIN_H);
        let x = (sw - w) / 2;
        let y = (sh - h) / 2;

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            w,
            h,
            None,
            None,
            hinstance,
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log(&format!("[boot] CreateWindowExW 失败: {}", e));
                CoUninitialize();
                return;
            }
        };

        log("[boot] 窗口创建成功");
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        CoUninitialize();
    }
}
