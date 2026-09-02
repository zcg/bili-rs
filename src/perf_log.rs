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
//! 全部经 `crate::diag()` 异步落盘 `%TEMP%\bili-rs-diag.log`（后台日志
//! 线程，不阻塞 UI/渲染线程，写入实时）；stderr 镜像到
//! `%TEMP%\bili-rs-stderr.log`（redirect_stderr_to_file）。程序运行期间
//! 实时输出，无需等退出。
//!
//! ## 打点清单（对应排查目标）
//! - 播放开始时间：open-begin / open-done / play / first-frame 四步链，
//!   均带本地墙钟时间（wall=HH:MM:SS.mmm），可与用户体感时间对齐。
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
//! - 网络加载速度：双流 0.3s 差分速度（观感灵敏）+ est_bps（内核 2s
//!   EMA，策略判定用——两者语义差异见 `StreamDiag` 注释）。
//! - 内存占用：1s 汇总的 rss/commit（mimalloc ProcessInfo，进程级真实值）。
//!
//! ## 日志量预估
//! 稳态 ~1 行/秒（1s 汇总）+ 罕见事件行；长时间观看不膨胀（无逐帧行）。

use std::sync::atomic::{AtomicU64, Ordering};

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
pub fn event(source: Source, step: &str, msg: impl std::fmt::Display) {
    crate::diag(format!("[perf][{}][{step}] {msg}", source.as_str()));
}

/// 本地墙钟时间（HH:MM:SS.mmm）。「播放开始时间」锚点用——diag 行首的
/// 时间戳是进程启动起的毫秒数，无法直接对应钟表时间。
pub fn wall_now() -> String {
    let z = jiff::Zoned::now();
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
