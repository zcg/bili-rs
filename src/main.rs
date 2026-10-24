#![windows_subsystem = "windows"]

// Bili-rs：B站 Windows 客户端（MVP 核心闭环）
// M0 播放器 surface 验证完成（见 docs/adr/0003），M1 起为应用外壳 + 首页推荐流。

use crate::app::run;
use crate::core::diag::Source;
use crate::core::diag::diag;
use crate::core::diag::event;
use crate::core::diag::mem_snapshot;
use crate::core::diag::redirect_stderr_to_file;
use crate::core::diag::start_mem_sampler;
use crate::core::image_cache;
use crate::core::storage;
use crate::window::player::open_player_window;
use std::backtrace::Backtrace;
use std::env::set_var;
use std::env::temp_dir;
use std::env::var;
use std::env::var_os;
use std::fs::remove_file;
use std::fs::write;
use std::panic::set_hook;
mod app;
mod api;
mod core;
mod model;
mod playback;
mod prefs;
mod qr;
mod ui;
mod window;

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
        // 500ms + `generic_collect` 1000：**为内存买的单**，不是可以随便放松的旋钮。
        //
        // 先澄清一个容易误读的单位：`generic_collect` 是"每 N 次**分配**做一次
        // 通用收集"（mimalloc `options.c`：`collect theaps every N (=10000)
        // generic allocation calls`），**不是毫秒**。分配是极高频操作，所以
        // 1000 意味着每秒成百上千次收集——看起来非常频繁。
        //
        // 2026-09-14 用 mimalloc 自己的账本（`StatsJson`，见
        // `core::diag::dump_mi_stats`）做过对照，结论是**这个频繁是值得的**：
        //   - 调紧（500ms / 1000 次）：提交 177.7MB，累计归还 476.9MB，arena_purges 17
        //   - 默认（1000ms / 10000 次）：提交 216.1MB，累计归还 223.9MB，arena_purges 3
        // 放松之后归还少了、提交涨了。两次会话的片源/时长并不相同（120s vs 285s），
        // 所以这组数字不足以精确量化差额，但方向一致：**更勤的收集换得更低的常驻**。
        // 本项目的优先级是 内存 > 跟手性 > 一般性能，因此保留调紧值。
        //
        // 如果哪天要换成"分配吞吐优先"，把这两项改成 mimalloc 默认
        // （1000 / 10000）即可，代价就是上面那几十 MB。
        // `page_full_retain=0` 与 `purge_decommits=true` 保持不变：**全空的页不保留**，
        // 且归还时是真 decommit 而不是只清零。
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

/// 窗口（任务栏/标题栏）图标：build.rs 已把 resources/bilibili.ico 嵌入 exe 资源
/// （那是「exe 文件图标」，资源管理器可见）。WinUI 3 窗口的任务栏/标题栏默认用
/// 自己的默认图标，需运行时 AppWindow.SetIcon(.ico 路径) 显式设置。
/// 这里把图标字节编译期内嵌，启动时解出到 %TEMP%——exe 自包含，不依赖
/// resources/ 目录在运行目录存在；每次启动覆盖，重建后新图标立即生效。
fn extract_window_icon() -> String {
    const ICON_BYTES: &[u8] = include_bytes!("../resources/bilibili.ico");
    let path = temp_dir().join("bili-rs-icon.ico");
    let _ = write(&path, ICON_BYTES);
    path.to_string_lossy().into_owned()
}

fn main() -> windows_core::Result<()> {
    // 分配器调优：必须最先执行（之后的任何分配才走调优后的行为）
    init_allocator();
    // 诊断日志：直接落盘 %TEMP%\bili-rs-diag.log（不依赖 stderr 重定向——GUI
    // 无控制台、SetStdHandle 可能失效导致 eprintln 丢弃）。启动清空，保持文件
    // 只含当前会话；卡死/崩溃排查用，关键路径逐步打点。
    //
    // stderr 重定向文件（%TEMP%\bili-rs-stderr.log）同样在启动清空：此前它
    // **从没被清过**，而 redirect_stderr_to_file 是纯 append —— 残留的 eprintln、
    // 分配器错误、C 库（FFmpeg/libass）输出会跨会话无限累积。
    // **必须在 redirect_stderr_to_file() 之前删**：那个函数以 append 打开文件并
    // `mem::forget` 句柄（句柄必须保持打开，否则后续 stderr 写入会崩），文件被
    // 打开后再删会静默失败（Windows 不允许删除已打开的文件），等于没清。
    // 分配器初始化期的错误写在重定向前、GUI 无控制台时本就不可见，不受此处顺序影响。
    let _ = remove_file(temp_dir().join("bili-rs-diag.log"));
    let _ = remove_file(temp_dir().join("bili-rs-stderr.log"));
    diag("main: startup");
    mem_snapshot("startup");
    redirect_stderr_to_file();
    // panic 捕获（GUI 程序 stderr 不可见，写文件诊断）
    set_hook(Box::new(|info| {
        let msg = format!("panic: {info}\n{}", Backtrace::force_capture());
        let _ = write(temp_dir().join("bili-rs-panic.log"), &msg);
        // 这里**有意保留** eprintln（不换成 diag）：panic 是最严重的现场，
        // 值得同时留 stderr 副本；且 panic 罕见，不会造成日志文件增长。
        eprintln!("{msg}");
        diag(&msg);
    }));
    // 崩溃抓取（访问违规不经过 panic hook，单独挂 VEH 写 bili-rs-crash.txt）
    #[cfg(windows)]
    crate::core::diag::crash_dump::install();
    // 前瞻缓冲的**兜底值**：默认 read-ahead 2MB（约 1-2 秒播放量）——网络抖动时
    // 预取跟不上消费，周期性饥饿（一顿一顿）。官方/PiliPlus 策略是持续
    // 下载大缓冲（10-30 秒）再播放。**32MB** ≈ 1080P 85s 的缓冲（用户要求
    // 尽量多缓存、尽量不饥饿：2026-08-29 从 24MB 上调，+8MB 播放常驻内存
    // 换取网络中断耐受 64s→85s；配合受控缓冲迟滞回填，弱网下按"缓冲-续播"
    // 节奏完整播完）。
    //
    // **这是兜底，不是生效值**：点播路径现在**按画质分档**给出每源 read-ahead
    // （`playback::read_ahead_for_qn` —— 4K 32MB / 1080P 16MB，经
    // `MediaRequest::with_http_read_ahead_bytes` 覆盖）。理由是同样字节数对应的
    // 秒数与码率成反比：32MB 在 4K（约 20MB/s）只够 1.6s，而在 1080P（约
    // 3MB/s）有很大一块是永远等不到播放位置的死缓冲。本变量只在**没有走分档
    // 的调用点**（`Player::open` / `open_dash` 这类不带 qn 的入口）生效。
    //
    // 只作用于**视频流**（diag_slot 0）。DASH 音频流由 Erika 侧独立限幅
    // （2MB read-ahead + 1MB back，音频码率 ~40-96KB/s，2MB 已是 50s+ 缓冲），
    // 不跟随本值——此前音频同用 24MB 纯浪费（省 ~25MB 播放常驻）。音频可用
    // ERIKA_HTTP_READAHEAD_BYTES_AUDIO 覆盖。
    // 必须在任何 Erika HttpRangeSource 创建前设置（main 单线程阶段安全）。
    unsafe {
        set_var("ERIKA_HTTP_READAHEAD_BYTES", "33554432");
    }
    // HTTP 预取诊断：**默认关闭**。此前无条件开启是调试遗留——Erika 的
    // http_trace_log 在 demux 热路径上每个 cache hit（视频流 ~100 次/秒）
    // 都会 format JSON + 打开/追加/关闭 trace 文件，且文件无限增长，是
    // 播放供给线程的实打实 I/O 负担。需要排查 B 站源下载慢（缓冲建立不
    // 起来）时设 BILI_RS_HTTP_TRACE=1 启动，写 %TEMP%\erika_http_trace.jsonl。
    if var_os("BILI_RS_HTTP_TRACE").is_some_and(|v| v != "0") {
        unsafe {
            set_var("ERIKA_HTTP_TRACE", "1");
            set_var(
                "ERIKA_HTTP_TRACE_FILE",
                temp_dir().join("erika_http_trace.jsonl"),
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
    if var_os("BILI_RS_KERNEL_TRACE").is_some_and(|v| v != "0") {
        unsafe {
            set_var("ERIKA_PLAYBACK_TRACE", "1");
            set_var(
                "ERIKA_PLAYBACK_TRACE_FILE",
                temp_dir().join("bili-rs-erika-trace.log"),
            );
        }
        event(
            Source::Client,
            "kernel-trace",
            "已启用 Erika 内核深度 trace → %TEMP%\\bili-rs-erika-trace.log",
        );
    }
    // 持久化数据目录（LOCALAPPDATA）：**必须在 Service::init 之前**——
    // Service 启动即从数据目录读 cookie/access_token 注入客户端；若先 init
    // 后迁移，迁移首启会话会以游客态运行（凭据已迁到新路径但没被读到）。
    storage::init();
    // 主题：强调色（设置页可调，先加载后渲染）
    prefs::theme::load_accent();
    // 播放实例计数启动值。
    //
    // 这个计数一旦**泄漏**（某个 `Player` 的 `Drop` 没跑完，比如上次异常退出、
    // 或窗口析构被跳过），`diag_trusted()` 就**永久**返回 false，而它的唯一
    // 后果是 `advance_cache_frontier` 直接 return —— 于是「已缓冲 0.0%」
    // **永久**停在 0，而同一面板下方的「可跳转范围」却照常有数据（那行直接读
    // 内核 `cache_end`，不过这道闸门）。这个组合症状就是计数泄漏的指纹。
    //
    // 启动就打一条基线：泄漏发生时日志里会有 `实例=2` 而界面只有一个窗口。
    diag(format!(
        "[startup] 播放实例计数基线 = {}",
        playback::live_player_instances()
    ));
    // 字体族 + 全局字号缩放。**必须早于任何窗口创建**：`set_font_scale` 是全局原子，
    // 首次下发字号就按它乘系数 —— 晚加载会让首帧用 1.0 渲染、再整窗重排一遍。
    prefs::font::load_from_disk();
    // 偏好画质/音质（OnceLock 内存缓存，渲染路径零 I/O）
    prefs::playback::load_from_disk();
    // 免登录 1080P 开关（默认开；文件缺失即默认，不覆写磁盘）
    prefs::playback::load_no_login_1080p_from_disk();
    // 默认视频编码（默认 AVC；文件缺失即默认，不覆写磁盘）
    prefs::playback::load_codec_from_disk();
    prefs::audio::load_from_disk();
    // ★ 背景材质：这台机器**到底能不能**渲染当前材质。材质不可用时五种材质会一起
    // 退化成同一块纯色，此前这条路径完全静默，用户只能自己猜（见
    // `appearance::diag_material_support`）。必须在任何窗口创建前问一次。
    {
        // 先 `get()` 触发 `load_from_disk()`（appearance 是惰性加载的）
        let _ = prefs::appearance::get();
        prefs::appearance::diag_material_support();
    }
    // 空降助手（SponsorBlock）设置
    prefs::sponsorblock::load();
    // 首页推荐模式（web/APP）
    prefs::feed_mode::load();
    // ★ **必须在任何 HTTP 客户端构造之前**：rustls 0.23 要求"恰好一个" crypto
    // provider。本仓库的依赖图里两套都被编译进来（reqwest 0.13 启 `aws-lc-rs`，
    // Erika 的 reqwest 0.12 启 `ring`），rustls 无法自动判定 → **首次 TLS 握手
    // 直接 panic**，整个进程退出（2026-10-18 实测：播放中途自己没了，panic 日志
    // 里是 `Could not automatically determine the process-level CryptoProvider`）。
    //
    // 显式选定 `aws-lc-rs`（reqwest 0.13 主路径用的那套），从此不再依赖
    // "依赖图恰好只启用一个 provider" 这种脆弱的隐式前提。
    // 重复调用返回 `Err`（已装过），忽略即可。
    if rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .is_err()
    {
        diag("[tls] rustls provider 已被安装（忽略重复安装）");
    } else {
        diag("[tls] rustls provider = aws-lc-rs（显式安装）");
    }
    api::Service::init();
    // 封面图片磁盘缓存：建目录 + 启动清理过期文件（使用过程中保留）
    image_cache::init();
    // 内存观测：基线快照 + 可选周期采样（BILI_RS_MI_STATS_SECS=<秒>）
    mem_snapshot("after-init");
    start_mem_sampler();
    // 背景材质持久化到磁盘，由根组件在 view 里通过
    // `cx.window_visuals(WindowVisuals::new().backdrop(..))` 声明——新版 reactor
    // 把它从 App 启动参数挪到了「每次发布的窗口声明」，见
    // `app.rs::Root::view` 里的 `visuals_from_saved()`。
    // 崩溃复现专用（默认完全不生效）：`BILIRS_AUTOPLAY=<bvid>` 启动后自动开
    // 该视频的播放窗，配合 `BILIRS_AUTOCOMMENT=1` 让它开窗即停在评论 tab，
    // 从而无人值守地自动复现"点评论 tab 就闪退"。没有这两个环境变量时，
    // 启动流程与原来逐字节一致。
    if let Ok(bvid) = var("BILIRS_AUTOPLAY")
        && !bvid.trim().is_empty()
    {
        let bvid = bvid.trim().to_string();
        diag(format!("[autotest] 自动开播放窗 bvid={bvid}"));
        open_player_window(bvid);
    }
    run()
}
