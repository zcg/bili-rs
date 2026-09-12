#![windows_subsystem = "windows"]

// Bili-rs：B站 Windows 客户端（MVP 核心闭环）
// M0 播放器 surface 验证完成（见 docs/adr/0003），M1 起为应用外壳 + 首页推荐流。

mod app;
mod appearance;
mod audio_pref;
mod cdn;
mod danmaku_settings;
mod feed_mode;
mod img_cache;
mod live_window;
mod model;
mod playback_pref;
mod perf_log;
mod player;
mod player_window;
mod qr;
mod service;
mod sponsorblock;
mod storage;
mod subtitle_settings;
mod theme;
mod ui;
mod up_window;
/// 开窗请求总线：深层回调（卡片点击等）没有 ComponentContext，先入队，
/// 由组件的周期 tick 在 update 里 drain 并真正 open_window。见模块注释。
mod window_bus;

use better_mimalloc_rs::{config, MiMalloc, MiMallocConfig};

/// 全局内存分配器：mimalloc v3.5.0（替代默认 Windows 堆）。
/// 所有 Rust 分配（Vec/String/JSON/图片解码缓冲…）与经过系统 malloc 的
/// native 代码（FFmpeg/libass）统一走这里；调优见 `init_allocator`。
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// 分配器调优：目标 = **尽快回收 > 低常驻 > 必要时才增长**。
///
/// 与 mimalloc 默认值的差异（默认值核对自 v3.5.0 options.c）：
/// - `purge_delay` 1000ms → **500ms**：空闲页 500ms 后归还 OS（默认 1 秒）。
///   实测 0（页一空立刻 decommit）会让窗口拖拽/缩放的分配-释放风暴每帧
///   触发 decommit/commit 系统调用 + 缺页 → 明显掉帧；500ms 让突发分配
///   几乎全命中复用（purge 频率比 100ms 再低 5×），内存代价可忽略——
///   本应用大头是长生命周期媒体缓冲，短命 UI 分配仅 MB 量级。
/// - `purge_decommits` true（保持显式声明）：purge 用真 decommit
///   （Windows MEM_DECOMMIT），commit 配额随工作集同步回落，而不只是清零页面。
/// - `generic_collect` 10000 → **1000**：全量收集频率提高 10×，废弃页更快被
///   跨线程回收重用——本应用线程多且生命周期短（tokio per-call runtime、
///   6 个图片下载 worker、播放/直播/弹幕线程），废弃页堆积是碎片主要来源。
/// - `page_full_retain` 2 → **0**：不再为复用保留已全空的页（默认每尺寸类
///   留 2 个），空页尽快归还 OS。
///
/// 保持默认不动的项及原因：
/// - `arena_eager_commit=2`：大块预提交 arena 减少提交/反提交抖动与 VMA
///   碎片，配合 purge_decommits 空闲时照样归还；
/// - `allow_large_os_pages=0` / 不开 huge pages：大页 2MB 粒度会抬高内存
///   占用下限，与低内存目标相反；
/// - `destroy_on_exit=0`：FFmpeg/libass 的 C++ 静态析构可能在 main 返回后
///   free，提前释放 OS 内存有退出崩溃风险（进程退出本就会整体回收）；
/// - `page_reclaim_on_free=0`（跨线程 free 时立即回收废弃页）：作者默认值，
///   跨线程抢页会让页在线程间弹跳产生争用；废弃页回收已由
///   generic_collect=1000 高频兜底，收益重复；
/// - `minimal_purge_size=64KiB`：更小可进一步压低回收粒度，但系统调用
///   频次上升，64KiB 已足够细。
///
/// 编译期特性取舍（Cargo.toml features）：
/// - `secure`（MI_SECURE=4）✅ 开启：地址随机化 + free list 指针加密 +
///   页尾 guard 页 + 元数据损坏 abort。进程内有大量解析**不可信网络数据**
///   的 C 库——libass 渲染用户上传的字幕（还会加载内嵌字体进
///   freetype/harfbuzz）、FFmpeg 解封装网络流——这是真实攻击面，堆利用
///   加固对它们是实打实的防线。代价约分配性能 -10%（本应用瓶颈在网络+GPU）；
///   guard 页 = VirtualProtect(PAGE_NOACCESS)，占 commit 配额但无物理页背书，
///   不影响工作集。
/// - `win_direct_tls` ❌：编译掉 malloc 快速路径一个可完美预测的兜底分支，
///   收益 <1%；若初始化时 TlsAlloc 已被占超 64 槽（安全软件注入钩子 DLL）
///   分配器直接失败。上游 v3.5.0 已弃用；
/// - `debug`/`debug_in_debug` ❌：MI_DEBUG=3 全量不变量检查，分配慢数倍，
///   仅适合排查堆损坏时临时开启；
/// - `override`/`local_dynamic_tls`/`no_thp` ❌：分别只作用于 Unix malloc
///   替换、dlopen 插件场景、Linux THP，Windows 静态链接无关；
/// - `nightly_allocator_api` ❌：需 nightly 工具链，且 Allocator API 场景
///   （自定义 arena 容器）目前不存在。
fn init_allocator() {
    let mut cfg = MiMallocConfig {
        // 500ms：平衡点。0（立即回收）会让窗口拖拽/缩放的分配-释放风暴每帧
        // 触发 decommit/commit 系统调用+缺页 → 明显掉帧；100ms 已消除大部分，
        // 500ms 进一步降低 purge 频率（突发分配几乎全命中复用）。内存代价
        // 可忽略：本应用大头是长生命周期媒体缓冲，短命 UI 分配仅 MB 量级，
        // 常驻 RSS 与 100ms 基本一致。仍比 mimalloc 默认 1000ms 快一倍。
        purge_delay: Some(500),
        purge_decommits: Some(true),
        generic_collect: Some(1000),
        ..MiMallocConfig::default()
    };
    cfg.set(config::mi_option_page_full_retain, 0);
    // 分配器错误输出到 stderr（已被 redirect_stderr_to_file 落盘到
    // %TEMP%\bili-rs-stderr.log）。默认关闭；开启零稳态开销，仅在出错时写。
    cfg.set(config::mi_option_show_errors, 1);
    // 必须在任何分配前、单线程阶段调用（option 设置非线程安全）
    MiMalloc::init_with(&cfg);
}

/// 内存观测打点：mimalloc 进程级快照写入 diag 日志。
/// rss = 工作集（真实物理占用），commit = 已提交（含换出/未触碰页）。
pub fn mem_snapshot(tag: &str) {
    let i = better_mimalloc_rs::ProcessInfo::get();
    diag(format!(
        "[mem:{tag}] rss={:.1}MB peak_rss={:.1}MB commit={:.1}MB peak_commit={:.1}MB",
        i.current_rss as f64 / 1048576.0,
        i.peak_rss as f64 / 1048576.0,
        i.current_commit as f64 / 1048576.0,
        i.peak_commit as f64 / 1048576.0,
    ));
}

/// 周期内存采样（可选）：设环境变量 `BILI_RS_MI_STATS_SECS=<秒>` 开启，
/// 每 N 秒写一条快照到 diag 日志——用应用一段时间后回看曲线即可验证
/// 「峰值回落、常驻低位」。不开销任何资源（未设变量时不启动线程）。
fn start_mem_sampler() {
    let Some(secs) = std::env::var("BILI_RS_MI_STATS_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&s| s > 0)
    else {
        return;
    };
    std::thread::Builder::new()
        .name("mem-sampler".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(secs));
            mem_snapshot("tick");
        })
        .ok();
}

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

/// 异步日志写入器（按路径复用）：调用方只做一次 channel send，真正的
/// 文件 append 由专用后台线程完成——文件句柄只开一次、循环复用。
///
/// **为什么改**：旧版 diag() 每次调用都 OpenOptions+write+close 三个系统调用，
/// 而调用点是高频 UI 路径——搜索页每次渲染 10+ 条、播放窗 500ms 轮询一条、
/// 进度条拖拽每次值变化一条。鼠标拖动进度条时 = 每秒几十次「打开/关闭文件」
/// 的同步 IO 直接插在输入事件处理链路上（跟手性劣化点）。
/// 改为无界 channel + 常驻写线程后，调用方只剩一次内存拷贝入队。
/// 代价：进程退出瞬间未刷盘的尾部日志可能丢失（诊断日志可接受）；
/// panic 钩子里的 diag 在写线程存活时照常落盘，崩溃主证据仍走 panic.log 直写。
fn async_logger(path: std::path::PathBuf) -> std::sync::mpsc::Sender<String> {
    static LOGGERS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, std::sync::mpsc::Sender<String>>>,
    > = std::sync::OnceLock::new();
    let map = LOGGERS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().unwrap();
    guard
        .entry(path.clone())
        .or_insert_with(|| {
            let (tx, rx) = std::sync::mpsc::channel::<String>();
            std::thread::Builder::new()
                .name("diag-writer".into())
                .spawn(move || {
                    use std::io::Write;
                    // 句柄只开一次（append 模式），channel 关闭或线程退出即止。
                    // 打开失败则静默丢弃（诊断日志不阻断功能）。
                    let mut file = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .ok();
                    for line in rx {
                        if let Some(f) = file.as_mut() {
                            let _ = writeln!(f, "{line}");
                            // 逐行 flush：崩溃时已入队日志尽量落盘
                            let _ = f.flush();
                        }
                    }
                })
                .ok();
            tx
        })
        .clone()
}

/// 指定路径的异步诊断日志（供播放窗全屏/控制条诊断 bili-rs-fullscreen.log 等复用）。
pub fn diag_file(path: std::path::PathBuf, msg: &str) {
    let tx = async_logger(path);
    let _ = tx.send(msg.to_string());
}

/// 诊断日志：追加写 `%TEMP%\bili-rs-diag.log`（毫秒时间戳）。
/// 不依赖 stderr 重定向——GUI 程序 eprintln 可能因句柄问题丢弃，卡死/闪退
/// 排查时必须保证日志一定落盘。写入走后台线程（见 [`async_logger`]），
/// UI 线程调用方零文件 IO。
pub fn diag(msg: impl AsRef<str>) {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let tx = async_logger(std::env::temp_dir().join("bili-rs-diag.log"));
    let _ = tx.send(format!("[{ms}] {}", msg.as_ref()));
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

// 崩溃抓取：访问违规（0xc0000005，memcpy 等 UAF）不经过 Rust panic hook，
// 常规 bili-rs-panic.log 抓不到。这里挂一个 vectored exception handler，在崩溃
// 瞬间把故障地址 + 符号化调用栈写到 %TEMP%/bili-rs-crash.txt，便于精确定位
// （需 [profile.release] debug=true 才会带符号）。返回 EXCEPTION_CONTINUE_SEARCH
// 仍交还 OS 终止，WER 照常写 dump。
#[cfg(windows)]
mod crash_dump {
    use std::ffi::c_void;
    use std::os::raw::c_int;

    #[repr(C)]
    struct ExceptionRecord {
        exception_code: u32,
        _flags: u32,
        _record: *mut c_void,
        exception_address: *mut c_void,
        _number_parameters: u32,
        _pad: u32,
        _parameters: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        exception_record: *mut ExceptionRecord,
        _context_record: *mut c_void,
    }

    unsafe extern "system" {
        fn AddVectoredExceptionHandler(
            first: u32,
            handler: extern "system" fn(*mut ExceptionPointers) -> c_int,
        ) -> *mut c_void;
    }

    extern "system" fn handler(p: *mut ExceptionPointers) -> c_int {
        unsafe {
            if p.is_null() {
                return 0;
            }
            let rec = &*(*p).exception_record;
            if rec.exception_code != 0xC0000005 {
                return 0;
            }
            let mut out = String::from(
                "=== bili-rs CRASH: ACCESS_VIOLATION (0xC0000005) ===\n",
            );
            out.push_str(&format!("fault_address: {:p}\n", rec.exception_address));
            out.push_str("stack (deepest = fault site):\n");
            // backtrace::trace 自行处理符号解析所需的链接，避免直接调 Win32 API 的
            // 链接问题；VEH 运行在故障线程上下文，回溯栈包含了故障点。
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                backtrace::trace(|frame| {
                    let addr = frame.ip();
                    let mut sym_line = String::new();
                    backtrace::resolve(addr, |sym| {
                        if let Some(name) = sym.name() {
                            sym_line.push_str(&format!("  {}", name));
                            if let (Some(file), Some(line)) = (sym.filename(), sym.lineno()) {
                                sym_line.push_str(&format!(" ({}:{})", file.display(), line));
                            }
                        }
                    });
                    let tail = if sym_line.is_empty() {
                        String::new()
                    } else {
                        format!("  =>{sym_line}")
                    };
                    out.push_str(&format!("  {:p}{}\n", addr, tail));
                    true
                });
            }));
            let _ = std::fs::write(std::env::temp_dir().join("bili-rs-crash.txt"), out);
            0 // EXCEPTION_CONTINUE_SEARCH
        }
    }

    pub fn install() {
        unsafe {
            AddVectoredExceptionHandler(1, handler);
        }
    }
}

fn main() -> windows_core::Result<()> {
    // 分配器调优：必须最先执行（之后的任何分配才走调优后的行为）
    init_allocator();
    // 诊断日志：直接落盘 %TEMP%\bili-rs-diag.log（不依赖 stderr 重定向——GUI
    // 无控制台、SetStdHandle 可能失效导致 eprintln 丢弃）。启动清空，保持文件
    // 只含当前会话；卡死/崩溃排查用，关键路径逐步打点。
    let _ = std::fs::remove_file(std::env::temp_dir().join("bili-rs-diag.log"));
    diag("main: startup");
    mem_snapshot("startup");
    redirect_stderr_to_file();
    // panic 捕获（GUI 程序 stderr 不可见，写文件诊断）
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("panic: {info}\n{}", std::backtrace::Backtrace::force_capture());
        let _ = std::fs::write(std::env::temp_dir().join("bili-rs-panic.log"), &msg);
        eprintln!("{msg}");
        diag(&msg);
    }));
    // 崩溃抓取（访问违规不经过 panic hook，单独挂 VEH 写 bili-rs-crash.txt）
    #[cfg(windows)]
    crash_dump::install();
    // 前瞻缓冲：Erika 默认 read-ahead 2MB（约 1-2 秒播放量）——网络抖动时
    // 预取跟不上消费，周期性饥饿（一顿一顿）。官方/PiliPlus 策略是持续
    // 下载大缓冲（10-30 秒）再播放。**32MB** ≈ 1080P 85s 的缓冲（用户要求
    // 尽量多缓存、尽量不饥饿：2026-08-29 从 24MB 上调，+8MB 播放常驻内存
    // 换取网络中断耐受 64s→85s；配合受控缓冲迟滞回填，弱网下按"缓冲-续播"
    // 节奏完整播完）。
    // 注意：此变量只作用于**视频流**（diag_slot 0）。DASH 音频流由 Erika
    // 侧独立限幅（2MB read-ahead + 1MB back，音频码率 ~40-96KB/s，2MB 已
    // 是 50s+ 缓冲），不再跟随本值——此前音频同用 24MB 纯浪费（省 ~25MB
    // 播放常驻）。音频可用 ERIKA_HTTP_READAHEAD_BYTES_AUDIO 覆盖。
    // 必须在任何 Erika HttpRangeSource 创建前设置（main 单线程阶段安全）。
    unsafe {
        std::env::set_var("ERIKA_HTTP_READAHEAD_BYTES", "33554432");
    }
    // HTTP 预取诊断：**默认关闭**。此前无条件开启是调试遗留——Erika 的
    // http_trace_log 在 demux 热路径上每个 cache hit（视频流 ~100 次/秒）
    // 都会 format JSON + 打开/追加/关闭 trace 文件，且文件无限增长，是
    // 播放供给线程的实打实 I/O 负担。需要排查 B 站源下载慢（缓冲建立不
    // 起来）时设 BILI_RS_HTTP_TRACE=1 启动，写 %TEMP%\erika_http_trace.jsonl。
    if std::env::var_os("BILI_RS_HTTP_TRACE").is_some_and(|v| v != "0") {
        unsafe {
            std::env::set_var("ERIKA_HTTP_TRACE", "1");
            std::env::set_var(
                "ERIKA_HTTP_TRACE_FILE",
                std::env::temp_dir().join("erika_http_trace.jsonl"),
            );
        }
    }
    // 内核深度 trace（可选）：BILI_RS_KERNEL_TRACE=1 启用 Erika 内核
    // playback trace——worker_loop 各阶段耗时（commands/clock/video/av ms）、
    // 逐帧 late_by、demux 读包阻塞、seek 预滚等。这是「内核侧卡顿归因」的
    // 逐级证据（宿主 1s 汇总只能看到内核计数增量）。行前缀
    // `[erika-playback-trace]` = [perf][KERNEL] 来源标记，写
    // %TEMP%\bili-rs-erika-trace.log（ERIKA_PLAYBACK_TRACE_FILE 必须显式
    // 指定：Erika 默认路径是 /tmp，Windows 上会落到不可预期的盘符根目录）。
    // 默认关：trace::log 每行同步 eprintln+文件 append，逐帧 stage=
    // video_frame 行在内核 worker 线程上是真实 I/O 开销（可能本身造成卡顿），
    // 排查内核侧问题时才打开。
    if std::env::var_os("BILI_RS_KERNEL_TRACE").is_some_and(|v| v != "0") {
        unsafe {
            std::env::set_var("ERIKA_PLAYBACK_TRACE", "1");
            std::env::set_var(
                "ERIKA_PLAYBACK_TRACE_FILE",
                std::env::temp_dir().join("bili-rs-erika-trace.log"),
            );
        }
        crate::perf_log::event(
            crate::perf_log::Source::Client,
            "kernel-trace",
            "已启用 Erika 内核深度 trace → %TEMP%\\bili-rs-erika-trace.log",
        );
    }
    // 持久化数据目录（LOCALAPPDATA）：**必须在 Service::init 之前**——
    // Service 启动即从数据目录读 cookie/access_token 注入客户端；若先 init
    // 后迁移，迁移首启会话会以游客态运行（凭据已迁到新路径但没被读到）。
    storage::init();
    // 主题：强调色（设置页可调，先加载后渲染）
    theme::load_accent();
    // 偏好画质/音质（OnceLock 内存缓存，渲染路径零 I/O）
    playback_pref::load_from_disk();
    audio_pref::load_from_disk();
    // 空降助手（SponsorBlock）设置
    sponsorblock::load();
    // 首页推荐模式（web/APP）
    feed_mode::load();
    service::Service::init();
    // 封面图片磁盘缓存：建目录 + 启动清理过期文件（使用过程中保留）
    img_cache::init();
    // 内存观测：基线快照 + 可选周期采样（BILI_RS_MI_STATS_SECS=<秒>）
    mem_snapshot("after-init");
    start_mem_sampler();
    // 背景材质持久化到磁盘，由根组件在 view 里通过
    // `cx.window_visuals(WindowVisuals::new().backdrop(..))` 声明——新版 reactor
    // 把它从 App 启动参数挪到了「每次发布的窗口声明」，见
    // `app.rs::Root::view` 里的 `visuals_from_saved()`。
    crate::app::run()
}
