#![windows_subsystem = "windows"]

// Bili-rs：B站 Windows 客户端（MVP 核心闭环）
// M0 播放器 surface 验证完成（见 docs/adr/0003），M1 起为应用外壳 + 首页推荐流。

mod app;
mod cdn;
mod img_cache;
mod live_window;
mod model;
mod player;
mod player_window;
mod qr;
mod service;
mod ui;

use windows_reactor::*;

/// 将 stderr 重定向到临时文件（GUI 程序 stderr 不可见，
/// 崩溃/错误日志统一落盘便于诊断）
fn redirect_stderr_to_file() {
    use std::os::windows::io::AsRawHandle;
    unsafe extern "system" {
        fn SetStdHandle(n_std_handle: u32, h_handle: *mut std::ffi::c_void) -> i32;
    }
    const STD_ERROR_HANDLE: u32 = u32::MAX - 11; // -12 = 0xFFFFFFF4
    let path = std::env::temp_dir().join("bili-rs-stderr.log");
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        unsafe {
            let _ = SetStdHandle(STD_ERROR_HANDLE, file.as_raw_handle() as *mut _);
        }
        // 句柄必须保持打开（drop 会导致后续 stderr 写入崩溃）
        std::mem::forget(file);
    }
}

/// 诊断日志：追加写 `%TEMP%\bili-rs-diag.log`（毫秒时间戳）。
/// 直接写文件、不依赖 stderr 重定向——GUI 程序 eprintln 可能因句柄问题丢弃，
/// 卡死/闪退排查时必须保证日志一定落盘。
pub fn diag(msg: impl AsRef<str>) {
    use std::io::Write;
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = std::env::temp_dir().join("bili-rs-diag.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "[{ms}] {}", msg.as_ref());
    }
}

/// 窗口（任务栏/标题栏）图标：build.rs 已把 resources/bilibili.ico 嵌入 exe 资源
/// （那是「exe 文件图标」，资源管理器可见）。WinUI 3 窗口的任务栏/标题栏默认用
/// 自己的默认图标，需运行时 AppWindow.SetIcon(.ico 路径) 显式设置。
/// 这里把图标字节编译期内嵌，启动时解出到 %TEMP%——exe 自包含，不依赖
/// resources/ 目录在运行目录存在；每次启动覆盖，重建后新图标立即生效。
fn extract_window_icon() -> String {
    const ICON_BYTES: &[u8] = include_bytes!("../resources/bilibili.ico");
    let path = std::env::temp_dir().join("bili-rs-icon.ico");
    let _ = std::fs::write(&path, ICON_BYTES);
    path.to_string_lossy().into_owned()
}

fn main() -> windows_core::Result<()> {
    // 诊断日志：直接落盘 %TEMP%\bili-rs-diag.log（不依赖 stderr 重定向——GUI
    // 无控制台、SetStdHandle 可能失效导致 eprintln 丢弃）。启动清空，保持文件
    // 只含当前会话；卡死/崩溃排查用，关键路径逐步打点。
    let _ = std::fs::remove_file(std::env::temp_dir().join("bili-rs-diag.log"));
    diag("main: startup");
    redirect_stderr_to_file();
    // panic 捕获（GUI 程序 stderr 不可见，写文件诊断）
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("panic: {info}\n{}", std::backtrace::Backtrace::force_capture());
        let _ = std::fs::write(std::env::temp_dir().join("bili-rs-panic.log"), &msg);
        eprintln!("{msg}");
        diag(&msg);
    }));
    // 前瞻缓冲：Erika 默认 read-ahead 2MB（约 1-2 秒播放量）——网络抖动时
    // 预取跟不上消费，周期性饥饿（一顿一顿）。官方/PiliPlus 策略是持续
    // 下载大缓冲（10-30 秒）再播放。32MB ≈ 1080P 60s+ 的缓冲。
    // 必须在任何 Erika HttpRangeSource 创建前设置（main 单线程阶段安全）。
    unsafe {
        std::env::set_var("ERIKA_HTTP_READAHEAD_BYTES", "33554432");
    }
    // 诊断：Erika 播放内核逐事件 trace（worker_start / video_frame / Play 命令）。
    // 黑屏排查用；问题解决后移除。
    unsafe {
        std::env::set_var("ERIKA_PLAYBACK_TRACE", "1");
    }
    // 诊断：HttpRangeSource 每次 range 请求/缓存命中/预取落盘。seek 后卡死
    // 排查用（需要确认 seek 到缓存窗口外时是否发起了新 range 请求、挂在哪）。
    // 启动即清空，保证 trace 文件只含当前会话。
    {
        let http_trace = std::env::temp_dir().join("erika_http_trace.jsonl");
        let _ = std::fs::remove_file(&http_trace);
        unsafe {
            std::env::set_var("ERIKA_HTTP_TRACE", "1");
            std::env::set_var("ERIKA_HTTP_TRACE_FILE", &http_trace);
        }
    }
    service::Service::init();
    // 封面图片磁盘缓存：建目录 + 启动清理过期文件（使用过程中保留）
    img_cache::init();
    // 背景材质：启动即应用设置页保存的选择（持久化）
    let saved = crate::cdn::backdrop_name();
    let mut app = App::new()
        .title("Bili-rs")
        // 窗口图标（任务栏/标题栏）：解出内嵌的官方图标到 %TEMP% 后交给 reactor
        .icon(extract_window_icon())
        // 初始尺寸 = 显示器工作区 70%（reactor 自动居中，维持屏幕长宽比）
        .inner_size_ratio(0.7, 0.7);
    match saved.as_str() {
        "mica_alt" => {
            app = app.backdrop(Backdrop::MicaAlt);
        }
        "acrylic" => {
            app = app.backdrop(Backdrop::Acrylic);
        }
        "none" => {
            // 不设置 backdrop（无背景材质）
        }
        _ => {
            app = app.backdrop(Backdrop::Mica);
        }
    }
    app.render(app::app)
}
