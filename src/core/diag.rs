//! 诊断基础设施：日志落盘（diag / diag_file）、性能打点（perf）、内存快照、
//! stderr 重定向与崩溃抓取（crash_dump）。
//!
//! 本文件由原 `perf_log.rs` 与 `main.rs` 里的 `diag` / `async_logger` /
//! `crash_dump`（含 `redirect_stderr_to_file`、周期内存采样）合并而成，
//! 调用点统一为 `crate::core::diag::*`。
//!
//! # 播放性能日志（原 perf_log.rs）
//!
//! 播放性能日志：分步打点 + 来源标记（排查播放卡顿/掉帧用）。
//!
//! ## 来源标记（区分问题归属：客户端逻辑 vs 播放器内核）
//! - `[perf][CLIENT]`：bili-rs 客户端逻辑——UI 渲染 tick 耗时、open/play/
//!   seek 提交、换源/自愈决策、内存快照。问题出在这层 = 宿主代码可修。
//! - `[perf][KERNEL]`：播放器内核（Erika）——内核状态机转换（Opening/
//!   Ready/Playing/Error）、解码/渲染帧计数、背压丢帧、音频下溢等快照数据
//!   （宿主只能观测，修复要动 Erika）。
//!   内核深度逐阶段 trace（worker_loop 各阶段耗时 / 逐帧 late_by / demux
//!   阻塞 / seek 预滚）由环境变量 `BILI_RS_KERNEL_TRACE=1` 启用（见
//!   main.rs 的开关），行前缀 `[erika-playback-trace]`，写入
//!   `%TEMP%\bili-rs-erika-trace.log`。
//!
//! ## 输出通道与实时性
//! 全部经 `crate::core::diag::diag()` 异步落盘 `%TEMP%\bili-rs-diag.log`（后台日志
//! 线程，不阻塞 UI/渲染线程，写入实时）；stderr 镜像到
//! `%TEMP%\bili-rs-stderr.log`（redirect_stderr_to_file）。程序运行期间
//! 实时输出，无需等退出。
//!
//! ## 打点清单（对应排查目标）
//! - 播放开始时间：open-begin / open-done / kernel-open / first-frame /
//!   first-video-frame / play 链，均带本地墙钟时间（wall=HH:MM:SS.mmm），
//!   可与用户体感时间对齐。**出画锚点是 `first-video-frame`**（内核确认有
//!   解码帧上屏）；`first-frame` 只是 open 后渲染循环恢复成功，那一刻通常
//!   还没有解码帧，把它当"首帧"会把排查方向带到渲染侧。
//!   `kernel-open` 给出内核那几秒的内部构成（`avformat_open_input` /
//!   `avformat_find_stream_info` 各读了多少字节、花了多少毫秒、解码器初始化
//!   占多少），数据源是 `erika::playback::last_open_stages`。
//! - 缓冲状态：1s 汇总的「缓冲」段（内核双流缓存窗口字节 + 占比 + 在飞
//!   预取段）+ 播放轮询的内核状态转换（Opening=缓冲中 / Ready=缓冲完成）。
//! - 帧渲染耗时：每帧 tick 耗时原子聚合（[`record_tick_us`]），由播放窗
//!   FPS timer 每秒取走输出 avg/max——逐帧打点会产生 60fps 文件 IO，
//!   在渲染热路径上是真实开销，故只聚合不逐帧。
//! - 丢帧数量：内核 `video_frame_backpressure_drops`（帧池满被丢的帧）
//!   每秒增量；导入失败（import_failures）与渲染失败同段输出。
//! - 解码耗时：Erika 未逐帧暴露解码耗时，以解码 fps 增量近似（解码 fps
//!   持续低于渲染 fps = 解码跟不上 = 内核侧瓶颈；硬解正常时解码 fps ≈
//!   渲染 fps 且远高于源帧率）。精确到阶段的解码耗时开
//!   `BILI_RS_KERNEL_TRACE` 看 worker_loop 的 video_ms。
//! - 网络加载速度：宿主侧**字节差分**速度（观感灵敏；差分下限守卫是 0.3s，
//!   **实际粒度 = `PlayerMsg::Fps` 的 1s 采样周期**）+ est_bps（内核 2s
//!   EMA，策略判定用——两者语义差异见 `StreamDiag` 注释）。
//! - 内存占用：1s 汇总的 rss/commit（mimalloc ProcessInfo，进程级真实值）。
//!
//! ## 日志量预估
//! 稳态 ~1 行/秒（1s 汇总）+ 罕见事件行；长时间观看不膨胀（无逐帧行）。

use std::sync::atomic::{AtomicU64, Ordering};
use better_mimalloc_rs::ProcessInfo;
use better_mimalloc_rs::StatsJson;
use jiff::Zoned;
use std::collections::HashMap;
use std::env::temp_dir;
use std::env::var;
use std::ffi::c_void;
use std::fmt;
use std::fs::OpenOptions;
use std::fs::write;
use std::mem::forget;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::mpsc::SyncSender;
use std::sync::mpsc::sync_channel;
use std::thread::Builder;
use std::thread::sleep;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 日志来源：区分客户端逻辑与播放器内核。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// bili-rs 客户端逻辑（UI / Service / 播放封装层）
    Client,
    /// Erika 播放器内核（状态机 / 解码 / 渲染 / 网络源）
    Kernel,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Client => "CLIENT",
            Source::Kernel => "KERNEL",
        }
    }
}

/// 事件级打点：立即经 diag 落盘。用于低频关键步骤（open/play/seek/
/// 内核状态转换/1s 汇总），**不用于热路径**（热路径走 [`record_tick_us`]
/// 原子聚合，每秒汇总一次，避免 60fps 文件 IO）。
pub fn event(source: Source, step: &str, msg: impl fmt::Display) {
    diag(format!("[perf][{}][{step}] {msg}", source.as_str()));
}

/// 本地墙钟时间（HH:MM:SS.mmm）。「播放开始时间」锚点用——diag 行首的
/// 时间戳是进程启动起的毫秒数，无法直接对应钟表时间。
pub fn wall_now() -> String {
    let z = Zoned::now();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        z.hour(),
        z.minute(),
        z.second(),
        z.millisecond()
    )
}

// —— render_tick 每帧耗时聚合 ——
// 渲染回调每帧调用（60fps），必须零分配零 IO：只做 3 次原子操作。
// 每秒由播放窗 FPS timer take_ticks() 取走汇总输出 avg/max。
// Relaxed 序即可：三个计数只被 UI 线程写、UI 线程每秒读回（同线程，
// fetch_* 自身已保证原子性），无跨线程顺序要求。
static TICK_N: AtomicU64 = AtomicU64::new(0);
static TICK_SUM_US: AtomicU64 = AtomicU64::new(0);
static TICK_MAX_US: AtomicU64 = AtomicU64::new(0);

/// 渲染回调记录单帧 tick 耗时（微秒）。
pub fn record_tick_us(us: u64) {
    TICK_N.fetch_add(1, Ordering::Relaxed);
    TICK_SUM_US.fetch_add(us, Ordering::Relaxed);
    TICK_MAX_US.fetch_max(us, Ordering::Relaxed);
}

/// 取走自上次调用以来的聚合 `(count, avg_ms, max_ms)` 并清零。
pub fn take_ticks() -> (u64, f64, f64) {
    let n = TICK_N.swap(0, Ordering::Relaxed);
    let sum = TICK_SUM_US.swap(0, Ordering::Relaxed);
    let max = TICK_MAX_US.swap(0, Ordering::Relaxed);
    if n == 0 {
        return (0, 0.0, 0.0);
    }
    (
        n,
        sum as f64 / n as f64 / 1000.0,
        max as f64 / 1000.0,
    )
}


/// 内存观测打点：mimalloc 进程级快照写入 diag 日志。
/// rss = 工作集（真实物理占用），commit = 已提交（含换出/未触碰页）。
pub fn mem_snapshot(tag: &str) {
    let i = ProcessInfo::get();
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
pub fn start_mem_sampler() {
    let Some(secs) = var("BILI_RS_MI_STATS_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&s| s > 0)
    else {
        return;
    };
    Builder::new()
        .name("mem-sampler".into())
        .spawn(move || loop {
            sleep(Duration::from_secs(secs));
            mem_snapshot("tick");
            dump_mi_stats();
        })
        .ok();
}

/// 把 mimalloc **自己的**统计写成 JSON 落盘（`%TEMP%\bili-rs-mi-stats.json`）。
///
/// 为什么需要它：进程级 rss/commit 只说明"占了多少"，说明不了"谁占的"。
/// mimalloc 是全局分配器，它先预留一大块地址空间（实测 1 GB 的 arena）再按需
/// 提交，所以「commit 里多少是活跃数据、多少是已 purge 或未归还的空闲页」
/// 只有它自己答得上来——这正是判断"要不要动 purge / arena 参数"的依据。
///
/// 用独立文件而不是 diag 日志：JSON 每个 size class 一条，体积远超一行汇总，
/// 混进日志会把真正的高频打点淹没。只在采样线程里调用（默认关闭）。
fn dump_mi_stats() {
    let Ok(stats) = StatsJson::capture() else {
        return;
    };
    let path = temp_dir().join("bili-rs-mi-stats.json");
    let _ = write(path, stats.as_bytes());
}

/// 将 stderr 重定向到临时文件（GUI 程序 stderr 不可见，
/// 崩溃/错误日志统一落盘便于诊断）
pub fn redirect_stderr_to_file() {
    use std::os::windows::io::AsRawHandle;
    unsafe extern "system" {
        fn SetStdHandle(n_std_handle: u32, h_handle: *mut c_void) -> i32;
    }
    const STD_ERROR_HANDLE: u32 = u32::MAX - 11; // -12 = 0xFFFFFFF4
    let path = temp_dir().join("bili-rs-stderr.log");
    if let Ok(file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        unsafe {
            let _ = SetStdHandle(STD_ERROR_HANDLE, file.as_raw_handle() as *mut _);
        }
        // 句柄必须保持打开（drop 会导致后续 stderr 写入崩溃）
        forget(file);
    }
}

/// 异步日志写入器（按路径复用）：调用方只做一次 channel send，真正的
/// 文件 append 由专用后台线程完成——文件句柄只开一次、循环复用。
///
/// **为什么改**：旧版 diag() 每次调用都 OpenOptions+write+close 三个系统调用，
/// 而调用点是高频 UI 路径——搜索页每次渲染 10+ 条、播放窗 500ms 轮询一条、
/// 进度条拖拽每次值变化一条。鼠标拖动进度条时 = 每秒几十次「打开/关闭文件」
/// 的同步 IO 直接插在输入事件处理链路上（跟手性劣化点）。
/// 改为有界 channel + 常驻写线程后，调用方只剩一次内存拷贝入队。
/// 代价：进程退出瞬间未刷盘的尾部日志可能丢失（诊断日志可接受）；
/// panic 钩子里的 diag 在写线程存活时照常落盘，崩溃主证据仍走 panic.log 直写。
///
/// **为什么有界而不是无界**：写线程**逐行 flush**（每行一次 syscall），磁盘卡顿
/// 或线程被抢占时生产端不会减速，无界队列就会单调堆积——这是"可回收但没及时
/// 回收"里唯一真正无界的一处。上界见 [`DIAG_QUEUE_CAP`]。
///
/// **关键：发送端必须用 `try_send` 而不是 `send`**。有界 channel 满时 `send`
/// 会**阻塞调用线程**，而调用方是 UI 线程与若干后台线程——为了几条诊断日志把
/// 界面卡住，比丢日志严重得多。满了就丢这条（见各调用点的注释）。
fn async_logger(path: PathBuf) -> SyncSender<String> {
    static LOGGERS: OnceLock<
        Mutex<HashMap<PathBuf, SyncSender<String>>>,
    > = OnceLock::new();
    let map = LOGGERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap();
    guard
        .entry(path.clone())
        .or_insert_with(|| {
            let (tx, rx) = sync_channel::<String>(DIAG_QUEUE_CAP);
            Builder::new()
                .name("diag-writer".into())
                .spawn(move || {
                    use std::io::Write;
                    // 句柄只开一次（append 模式），channel 关闭或线程退出即止。
                    // 打开失败则静默丢弃（诊断日志不阻断功能）。
                    let file = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .ok();
                    let Some(file) = file else {
                        // 打不开就别再空转：把队列里的东西直接丢掉（读走 rx 防
                        // 生产者把有界 channel 堵满），线程随即退出。
                        for _ in rx {}
                        return;
                    };
                    // ★ **批量缓冲 + 按需 flush**（2026-10-24 性能专项）。
                    //
                    // 旧实现是**逐行** `writeln! + flush()`：每行一次 write 系统调用
                    // **加**一次 flush 系统调用。日志调用点全在高频路径上（播放窗
                    // 每秒 4~5 条、拖拽进度条每秒数十条、滚动/渲染路径十余条），
                    // 稳态下写线程每秒要做几十次 syscall——它虽然不在 UI 线程上，
                    // 但这些 syscall 会持续占用内核时间并和 UI 抢同一块磁盘。
                    //
                    // 现在：BufWriter 攒 64KiB，或**距上次 flush 超过 FLUSH_EVERY_MS**
                    // 才真正落盘。两个触发条件缺一不可：
                    //   · 只按容量：低频日志（空闲时几十秒一条）会一直卡在缓冲里，
                    //     崩溃时全丢 —— 这正是旧实现"逐行 flush"要保的东西；
                    //   · 只按时间：突发几十条时会反复小批量写，还是碎。
                    //
                    // 时间判断用 `recv_timeout` 做出来：队列空时阻塞等 FLUSH_EVERY_MS，
                    // **超时就 flush 一次**再继续等；等到了日志就先入缓冲、顺手判一下
                    // 是否到点。空转代价 = 每 FLUSH_EVERY_MS 醒一次（1 次 wakeup/秒），
                    // 比旧实现每秒几十次 syscall 便宜得多。
                    //
                    // 崩溃时可接受的损失：最近 FLUSH_EVERY_MS 内的日志。诊断日志
                    // 本来就容忍尾部丢失（见上面的模块注释），且 panic 主证据走
                    // panic.log 直写、崩溃主证据走 crash_dump 直写，都不经过这里。
                    const FLUSH_EVERY_MS: u64 = 500;
                    let mut out = std::io::BufWriter::with_capacity(64 * 1024, file);
                    loop {
                        match rx.recv_timeout(Duration::from_millis(FLUSH_EVERY_MS)) {
                            Ok(line) => {
                                let _ = writeln!(out, "{line}");
                                // 突发场景：直接把缓冲写满的，立即刷（否则要等到
                                // 下一次 recv_timeout 才落盘，峰值时缓冲可能反复重建）。
                                if out.buffer().len() >= 48 * 1024 {
                                    let _ = out.flush();
                                }
                            }
                            // 队列空了一拍 → 到点收割（把缓冲里攒的写下去）
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                let _ = out.flush();
                            }
                            // 发送端全部 drop（进程退出）→ 收尾 flush 后退出
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                let _ = out.flush();
                                break;
                            }
                        }
                    }
                })
                .ok();
            tx
        })
        .clone()
}

/// 诊断日志队列的条目上限。
///
/// 取 8192：正常速率（播放窗 500ms 一条 + 拖动进度条每秒几十条 + 搜索页每次
/// 渲染十余条）离它差三个数量级；写线程逐行 flush，只要磁盘正常就能实时跟上。
/// 8192 条 × 约 200B ≈ 1.6MB 最坏占用——**有界且可忽略**，却能挡住"磁盘卡住
/// 时队列无限堆积"这个唯一真正无界的点。满了之后走 `try_send` 丢弃（诊断日志
/// 丢几行远好过卡住 UI 线程）。
const DIAG_QUEUE_CAP: usize = 8192;

/// 指定路径的异步诊断日志（供播放窗全屏/控制条诊断 bili-rs-fullscreen.log 等复用）。
pub fn diag_file(path: PathBuf, msg: &str) {
    let tx = async_logger(path);
    // 队列满 = 写线程已经跟不上了（磁盘卡顿/线程被抢占）。丢这一条而不是
    // 阻塞调用方：调用方可能是 UI 线程。诊断日志丢几行不影响任何功能。
    let _ = tx.try_send(msg.to_string());
}

/// `diag()` 的落盘目标：路径解析 + 写线程 Sender 进程内只做一次。
///
/// **为什么**：`diag()` 的调用点全在热路径上（弹幕 drain 每 250ms、搜索页每次
/// 渲染 10+ 条、播放窗 500ms 轮询），而旧实现**每次调用**都要付：`temp_dir()`
/// （Win32 真调 `GetTempPath2W`）+ PathBuf 分配 + `async_logger` 里的全局 Mutex
/// + HashMap 查找 + 中间 String 分配——与模块注释承诺的「调用方只剩一次内存拷贝
/// 入队」不符。缓存后热路径只剩：一次 `format!` + 一次 channel send。
///
/// **时序约束**：首次调用会以 append 方式把日志文件打开，因此必须晚于 `main`
/// 启动时对 `bili-rs-diag.log` 的清空——Windows 不允许删除已被打开的文件，
/// 顺序颠倒会让清空静默失败（日志跨会话累积）。若将来要在启动更早处调 `diag`，
/// 需把清空改成写线程内的截断。
static DIAG_SINK: OnceLock<SyncSender<String>> =
    OnceLock::new();

/// 诊断日志：追加写 `%TEMP%\bili-rs-diag.log`（毫秒时间戳）。
/// 不依赖 stderr 重定向——GUI 程序 eprintln 可能因句柄问题丢弃，卡死/闪退
/// 排查时必须保证日志一定落盘。写入走后台线程（见 [`async_logger`]），
/// Sender 经 [`DIAG_SINK`] 复用，UI 线程调用方零文件 IO、零路径解析。
pub fn diag(msg: impl AsRef<str>) {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let tx = DIAG_SINK.get_or_init(|| async_logger(temp_dir().join("bili-rs-diag.log")));
    // `try_send` 而非 `send`：队列满时 `send` 会阻塞，而本函数在 UI 线程与
    // 多个后台线程上都被调用。理由见 `async_logger` 的说明。
    let _ = tx.try_send(format!("[{ms}] {}", msg.as_ref()));
}

// —— 以下为原 main.rs 的崩溃抓取（VEH）——
// 崩溃抓取：访问违规（0xc0000005，memcpy 等 UAF）不经过 Rust panic hook，
// 常规 bili-rs-panic.log 抓不到。这里挂一个 vectored exception handler，在崩溃
// 瞬间把故障地址 + 符号化调用栈写到 %TEMP%/bili-rs-crash.txt，便于精确定位
// （需 [profile.release] debug=true 才会带符号）。返回 EXCEPTION_CONTINUE_SEARCH
// 仍交还 OS 终止，WER 照常写 dump。
#[cfg(windows)]
pub mod crash_dump {
    use std::ffi::c_void;
    use std::os::raw::c_int;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::env::temp_dir;
    use std::fs::File;
    use std::fs::OpenOptions;
    use std::panic::AssertUnwindSafe;
    use std::panic::catch_unwind;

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

    /// 崩溃文件路径（`install` 时在正常线程上定好）。handler 里只 `get()`：
    /// 故障线程上不该再解析临时目录、拼路径（每一步都可能分配）。
    static CRASH_PATH: OnceLock<PathBuf> = OnceLock::new();

    /// **递归闸**：VEH 跑在**故障线程**上下文。若 0xC0000005 本身源于堆损坏
    /// 或内存耗尽，处理器自己的分配（`String` / `format!` / `backtrace` 符号化
    /// 内部加锁与分配）会**再次触发同一异常** → 递归到栈耗尽，
    /// `bili-rs-crash.txt` 反而写不出来（`catch_unwind` 拦不住访问违规）。
    /// 已在处理中就立刻返回。
    static IN_HANDLER: AtomicBool = AtomicBool::new(false);

    /// 把 `v` 的小写 16 进制（无前缀、无前导零）写进 `buf`，返回写入字节数。
    /// **全程栈上、零堆分配**——关键信息必须在故障线程上"第一时间"落盘。
    fn hex_into(buf: &mut [u8], v: u64) -> usize {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut tmp = [0u8; 16];
        let mut i = 16usize;
        let mut x = v;
        loop {
            i -= 1;
            tmp[i] = HEX[(x & 0xF) as usize];
            x >>= 4;
            if x == 0 || i == 0 {
                break;
            }
        }
        let n = 16 - i;
        buf[..n].copy_from_slice(&tmp[i..]);
        n
    }

    extern "system" fn handler(p: *mut ExceptionPointers) -> c_int {
        // —— 递归闸（第一行）——
        if IN_HANDLER
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return 0; // EXCEPTION_CONTINUE_SEARCH：正在处理中，不再递归
        }
        unsafe {
            if p.is_null() {
                // 放行并**复位闸门**：否则后面真正的 AV 会被这个闸永久吃掉
                IN_HANDLER.store(false, Ordering::Release);
                return 0;
            }
            let rec = &*(*p).exception_record;
            if rec.exception_code != 0xC0000005 {
                IN_HANDLER.store(false, Ordering::Release);
                return 0;
            }
            // —— 第一步：先落「异常码 + 故障地址」（栈上缓冲，零 format!/String）——
            // 这两项足以离线定位（映射回符号只需 pdb）；即使下一步的符号化
            // 再次触雷，关键信息已经在盘上。
            let Some(path) = CRASH_PATH.get() else {
                IN_HANDLER.store(false, Ordering::Release);
                return 0;
            };
            {
                use std::io::Write;
                const HEAD: &[u8] = b"=== bili-rs CRASH: ACCESS_VIOLATION (0xC0000005) ===\n\
code=0xC0000005 fault_address=0x";
                let mut buf = [0u8; 128];
                buf[..HEAD.len()].copy_from_slice(HEAD);
                let mut n = HEAD.len();
                n += hex_into(&mut buf[n..], rec.exception_address as u64);
                buf[n] = b'\n';
                n += 1;
                if let Ok(mut f) = File::create(path) {
                    let _ = f.write_all(&buf[..n]);
                }
            }
            // —— 第二步：符号化调用栈（**保留既有抓取能力**，追加写）——
            // 这段会分配：`backtrace::resolve` 内部可能加锁/建符号表，`String`
            // 也会堆分配。递归闸 + 上一步已落盘，保证"最坏情况下也有东西可看"。
            let mut out = String::from("stack (deepest = fault site):\n");
            // backtrace::trace 自行处理符号解析所需的链接，避免直接调 Win32 API 的
            // 链接问题；VEH 运行在故障线程上下文，回溯栈包含了故障点。
            let _ = catch_unwind(AssertUnwindSafe(|| {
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
            {
                use std::io::Write;
                if let Ok(mut f) = OpenOptions::new().append(true).open(path) {
                    let _ = f.write_all(out.as_bytes());
                }
            }
            IN_HANDLER.store(false, Ordering::Release);
            0 // EXCEPTION_CONTINUE_SEARCH
        }
    }

    pub fn install() {
        // 路径在安装时（正常线程、可安全分配）定好，handler 只读它。
        let _ = CRASH_PATH.set(temp_dir().join("bili-rs-crash.txt"));
        unsafe {
            AddVectoredExceptionHandler(1, handler);
        }
    }
}
