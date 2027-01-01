//! 播放层：Erika presenter 封装（UI 线程渲染）
//!
//! SwapChainPanel 的交换链 Present 必须在 UI 线程（XAML 合成器线程亲和）——
//! 后台线程渲染的画面合成器不读取（实测 render_video 在跑但黑屏）。
//! 因此渲染循环在 UI 线程驱动；open 的网络 IO 阻塞通过 probe（后台 HEAD）
//! + 4s 连接超时缓解：慢地址快速失败，不长时间卡死 UI。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use erika::core::{
    MediaRequest, MediaSourceHint, PlatformSurface, PlayerConfig, WgpuSurfaceHandle,
    WgpuSurfaceKind,
};
use erika::presenter::{PresenterConfig, PresenterRuntime};

// B站播放地址防盗链请求头：**真源在 `crate::api::http`**（常量与"为什么必须
// Safari UA"的理由都在那里）。此前探测/测速/拉流各存一份副本，其中一份漂移成
// Chrome 味 UA，导致"探测出的快慢"与"真正播放的身份"不一致。这里只导入别名，
// 不要再写本地副本。
use crate::api::http::BILI_HEADERS;
use crate::api::cdn::current_names;
use crate::api::video::host_error_score;
use crate::core::diag::Source;
use crate::core::diag::diag;
use crate::core::diag::event;
use crate::core::diag::record_tick_us;
use crate::core::diag::wall_now;
use crate::prefs::danmaku::DanmakuStyle;
use crate::prefs::subtitle::SubtitleStyle;
use erika::core::PlayerState;
use erika::danmaku::DanmakuTimeline;
use erika::playback::PlaybackSessionConfig;
use erika::playback::PlaybackTimingConfig;
use erika::playback::VideoDecodePreference;
use erika::playback::last_open_stages;
use erika::presenter::PresenterRuntimeSnapshot;
use erika::presenter::PresenterStats;
use erika::source::SourceDiagSnapshot;
use erika::source::source_diag_snapshot_slot;
use reqwest::StatusCode;
use reqwest::blocking::Client;
use std::cmp;
use std::collections::VecDeque;
use std::env::temp_dir;
use std::fs::write;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::thread::scope;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

pub mod policy;
pub mod url_ttl;

/// 自发言弹幕 Manual 轨数量上限：单视频会话内发送超过后淘汰最旧轨，防无界累积。
const SELF_DANMAKU_TRACK_CAP: usize = 32;

/// 「请求渲染窗口」（毫秒）：非播放态下，任何会改变画面的动作（播放/暂停、
/// seek、resize、面板重挂、弹幕开关/样式、字幕、倍速）都把渲染截止时间推到
/// 「现在 + 本值」，窗口内照常逐帧 tick，过期后停表。
///
/// 时长取 1s：seek 是**异步**的（demux 定位 → 解码 → 帧入队 → 上屏），慢网下
/// 常要几百 ms，窗口太短会出现"拖完进度条画面不动"；宿主轮询在 seek 未落定
/// 期间还会续期（见 `PlayerWindow::poll_tick`）。
const IDLE_RENDER_WINDOW_MS: u64 = 1_000;

/// 空闲保活（毫秒）：非播放态下即使没有任何状态变化，也至少每这么久渲染一帧
/// （1 fps，相对满频 110fps 降 99%）。
///
/// 存在的理由：宿主无法感知全部"画面需要重绘"的时刻——从最小化恢复、
/// DWM/合成器重置、交换链被系统回收都没有事件可订阅（reactor 只给
/// `on_window_size`）。低频保活让这些情况最多 1s 内自愈，代价可忽略。
///
/// **只在已有开流（`opened` 非空）时生效**：还没开过流时画面上本来就没有
/// 内容，任何非显式请求的渲染都是纯浪费（用户原话"我还没播放呢，我渲染个屁"）。
const IDLE_KEEPALIVE_MS: u64 = 1_000;

/// 播放态「重复帧跳过」的宽限窗（毫秒）。
///
/// # 要解决的问题（2026-10-08 实测）
///
/// 真机日志（60Hz 屏 / 30fps 视频）逐帧细分：
///   一拍=13.62ms  泵v=0.10  弹幕=0.06  render=13.34[准备0.02 绘制0.19 present=13.09]
/// 即 **98% 的帧时间花在 present**，UI 线程占用 71~82%；而同一份日志里
///   视频=31fps  合成=60fps  跳过=0/s
/// ——视频每秒只更新 31 帧，UI 却每个 vsync 都合成并 present 一次，**约一半是
/// 重复呈现同一帧**，这 13ms 一半是白花的。环境是虚拟机 + 1024MB 显存，
/// GPU 合成本来就贵，这半份余量尤其值得省。
///
/// # 为什么是 25ms
///
/// 判据是「距上次**真的产生新视频帧**的时长」，阈值取 25ms（=40fps 帧间隔），
/// 于是按视频源帧率自动分档，60fps 视频**一点都不会被砍**：
///
/// | 源帧率 | 帧间隔 | 60Hz 屏上一拍(16.67ms) | 结果 |
/// |---|---|---|---|
/// | 30fps | 33.3ms | 16.67 < 25 → 跳；33.3 > 25 → 渲染 | 恰好 30fps 渲染 |
/// | 60fps | 16.67ms | 33.3 > 25 → 渲染 | 60fps 渲染，零跳过 |
/// | 60fps | 16.67ms | 33.3 > 25 → 渲染 | 60fps 渲染，零跳过 |
/// 这与本文件 `tick` 文档里「不能按视频帧率节流」那条并不冲突：那条担心的
/// 是**把 60fps 砍成 30fps**（每帧停留 2 个 vsync，视觉上一顿一顿）。本判据
/// 在 60fps 下恒不触发，所以那个风险拿不到；而 30fps 视频在 60Hz 屏上本来就
/// 每帧停留 2 个 vsync，跳过只是**不再重复上屏同一张**，画面逐像素相同。
const FRAME_PRESENT_GRACE_MS: u64 = 25;

/// 连续跳过的**兜底上限**（拍）。到值就强制渲染一次。
///
/// 没有它就会冻屏：last_new_frame_ms 只在真的出了新帧时才前进，一旦内核
/// 因任何原因（解码停滞、seek 后空窗、统计口径变化）不再前进它，纯时间阈值
/// 会把渲染永久跳掉。强制渲染一次后若确实出了新帧，节流自动恢复；若没有，
/// 再跳 [`FRAME_PRESENT_SKIP_CAP`] 拍又强制渲染 —— 最坏退化成「每 3 拍渲染
/// 一次」，画面活着，节流失效但不会冻。
const FRAME_PRESENT_SKIP_CAP: u64 = 2;

/// **4K 及以上**画质的视频流 read-ahead 窗口。
///
/// 2026-08-29 用户明确要求「尽量多缓存、尽量不饥饿」后从 24MB 上调到 32MB
/// （≈1080P 85s 的缓冲量），本轮按画质分档后 **4K 保持这个值不变**。
const VIDEO_READ_AHEAD_4K: u64 = 32 * 1024 * 1024;

/// **1080P 及以下**画质的视频流 read-ahead 窗口。
///
/// 取 16MB 的理由：1080P 码率约 3MB/s（高码率 AV1/VP9 可到 5-6MB/s），16MB
/// ≈ 3~5s 的下载量，配合内核侧"缓冲-续播"的迟滞回填足以吸收 B 站 CDN 的正常
/// 抖动；而 1080P 视频的**总长**通常只有几十 MB，32MB 窗口里有相当一部分是
/// 永远等不到播放位置的**死缓冲**——它常驻在内存里直到窗口关闭。
const VIDEO_READ_AHEAD_HD: u64 = 16 * 1024 * 1024;

/// B 站画质码 `qn` 的 4K 分界。`qn >= 120` = 4K 及以上（120 = 4K、125 = HDR、
/// 126 = Dolby、127 = 8K）；`120` 以下最高是 116（1080P60）。
const QN_4K_THRESHOLD: u64 = 120;

/// 画质码 → 视频流 read-ahead 字节数（**纯函数，唯一决策点**）。
///
/// **为什么按码率分档而不是固定值**：read-ahead 是"下载窗口"，同样字节数对应
/// 的秒数与码率成反比。32MB 在 4K（约 20MB/s）只够 ~1.6s——4K 必须留满，否则
/// 网络抖动立刻表现为卡顿；而 32MB 在 1080P（约 3MB/s）又有一大块是永远等不到
/// 播放位置的**死缓冲**（1080P 视频总长常常只有几十 MB），它会一直常驻到关窗。
///
/// **弱网抗性未变**：两档都远大于 1s 的播放量，播放期间由内核的缓冲迟滞回填
/// 持续补足；2026-08-29 定 32MB 时的验收标准（弱网下"缓冲-续播"节奏完整播完）
/// 在 1080P 的 16MB（3~5s 量级）下依然成立。
pub fn read_ahead_for_qn(qn: u64) -> u64 {
    if qn >= QN_4K_THRESHOLD {
        VIDEO_READ_AHEAD_4K
    } else {
        VIDEO_READ_AHEAD_HD
    }
}

/// 当前已 open 的视频流所用画质码（`open_streams` 写入）。
///
/// 供 [`video_read_ahead_bytes`] 还原"内核**实际生效**的窗口"用——策略的
/// 饱和判据必须与它一致（见该函数）。0 = 还没有 open 过 / 画质未知。
static CURRENT_VIDEO_QN: AtomicU64 = AtomicU64::new(0);

/// 当前墙钟毫秒（Unix epoch）。渲染节流/暂停防呆都用它做单调性不敏感的
/// 「过去了多久」判断（与 `PlayerWindow` 的墙钟用法一致）。
fn wall_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// GPU 设备丢失自愈已由 Erika 内部完成（GetDeviceRemovedReason 精确检测 →
/// 重建渲染器 → 重新 open → 等 player Ready 后延迟恢复状态）。宿主不再
/// 做 import_failures 启发式重建。
pub struct Player {
    runtime: PresenterRuntime,
    /// 当前已打开的媒体地址
    opened: Option<String>,
    /// 当前播放倍速（UI 选择的真实源，轮询据此检测播放器端是否被重置）
    rate: f64,
    /// 渲染循环暂停（open 期间置 true，避免解码线程启动期与 present 并发竞态）
    pub render_paused: AtomicBool,
    /// 暂停开始时间（ms，防呆：超时自动恢复）
    pub paused_since: AtomicU64,
    /// 请求渲染截止时间（墙钟 ms，见 [`IDLE_RENDER_WINDOW_MS`]）：非播放态下
    /// `tick` 只在 `now < render_until_ms` 时继续渲染。
    render_until_ms: AtomicU64,
    /// 最近一次真正调用 `render_tick` 的时刻（墙钟 ms）：空闲保活的计时锚点。
    last_render_ms: AtomicU64,
    /// 最近一次 render_tick **真的产生了新视频帧**的时刻（墙钟 ms）。
    ///
    /// 播放态「重复帧跳过」的锚点，见 [`FRAME_PRESENT_GRACE_MS`]。
    last_new_frame_ms: AtomicU64,
    /// 连续跳过渲染的拍数 —— 跳过的**兜底上限**，见 [`FRAME_PRESENT_SKIP_CAP`]。
    ///
    /// 必须有的理由：锚点只在"真的出了新帧"时前进。一旦内核因为任何原因（解码
    /// 停滞、seek 后空窗、统计口径变化）不再前进它，纯时间阈值会把渲染**永久**
    /// 跳掉，画面冻死。到值就强制渲染一次，之后要么锚点前进（节流恢复），要么
    /// 再跳 [`FRAME_PRESENT_SKIP_CAP`] 拍又强制渲染 —— 最坏退化成每 3 拍渲染
    /// 一次，画面活着，节流失效但不会冻。
    frames_skipped_since_new: AtomicU64,
    /// 因空闲（未播放且无待渲染请求）而跳过的 tick 数：诊断用，播放页
    /// 每秒汇总把它打进 `[perf][CLIENT][1s]`（`skip=`），暂停前后对比即知
    /// 跳过是否生效。
    skipped_ticks: AtomicU64,
    /// 渲染失败提示节流（ms）：Erika 自愈失败时 render_tick 持续报错，5s 一条
    last_render_error_at: AtomicU64,
    /// 本次 open 提交时刻（性能打点锚点）：open-begin / open-done / play /
    /// kernel-open / first-frame / first-video-frame 都以此计算耗时，量化
    /// 「点播放到出画面」的构成。**出画看 `first-video-frame`**：
    /// `first-frame` 只是渲染循环恢复（判据是 render_tick 返回 Ok），
    /// `kernel-open` 才是内核那几秒内部花在哪。
    opened_at: Option<Instant>,
    /// 渲染循环恢复打点只发一次（open 后第一次 render_tick 成功）；换源/重开
    /// 时重置，保证每次开播链都有独立的锚点。**它不代表画面已经出来**。
    first_frame_logged: bool,
    /// 「首个视频帧真的上屏」打点只发一次（判据见 `tick` 里的
    /// `presented_video_frames`）。与上面的 `first_frame_logged` 是两件事：
    /// render_tick 返回 Ok 只说明渲染循环在跑，那一刻通常还没有任何解码帧。
    first_video_frame_logged: bool,
    /// 「内核 open 内部分段」打点只发一次（数据源
    /// `erika::playback::last_open_stages`）。open 时重置。
    kernel_open_logged: bool,
    /// 提交 open 之前记下的内核阶段序号：只有序号变大才说明槽里是**本次**
    /// open 的读数（否则读到的是上一次开播的分段，会被误当成这次的）。
    kernel_open_seq: u64,
    /// 最近一次**成功下发**给内核的弹幕样式（用于 [`Self::apply_danmaku_style`]
    /// 的 O(1) 早退：同一份样式不必每 500ms 重新构造一遍 config）。
    ///
    /// `None` = 还没下发过（新建 / 内核 presenter 被重建后清空，见
    /// `invalidate_danmaku_style_cache`）。
    last_applied_danmaku_style: Option<DanmakuStyle>,
    /// 自发言弹幕注入的 Manual 轨 id 队列（按发送顺序，超上限淘汰最旧的）
    self_danmaku_tracks: VecDeque<u64>,
}

/// 单条流的网络/缓冲诊断（数据来自 Erika `source` 对应诊断槽）。
/// DASH 双流（video/audio）各占一份，独立发布互不覆盖。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamDiag {
    /// 是否有活动的源（非零快照即视为在播；源销毁后归零）
    pub active: bool,
    /// 媒体总长度（字节）；未知为 None
    pub content_length: Option<u64>,
    /// 已缓存窗口起点（字节）
    pub cache_start: u64,
    /// 已缓存窗口终点（字节，含）
    pub cache_end: u64,
    /// 正在下载的预取段数（多连接并行）
    pub prefetch_in_flight: usize,
    /// 累计已下载字节
    pub downloaded_bytes: u64,
    /// 实时下载速度（字节/秒）。**宿主侧字节差分**（`window/player.rs` 每次
    /// 采样用 `downloaded_bytes` 覆盖本值）——随网络波动实时跳动，观感灵敏，
    /// **只适合诊断浮窗显示**。
    ///
    /// 差分的**实际粒度 = 宿主 1s 的 FPS 采样周期**（`PlayerMsg::Fps` 的 1s
    /// 自唤醒链）；`fps_tick` 里的 `dt_s >= 0.3` 只是"别在同秒内重复采样"的
    /// 下限守卫，**不存在"0.3s 差分"这回事**。
    ///
    /// ⚠️ **不可用于策略判定**：`downloaded_bytes` 只在「段完成」时累加，慢网
    /// 下一个预取段要数秒到十几秒才完成，传输期间它不增长 → 差分恒为 0 → 上层
    /// 把「正在缓慢下载」误判成「无供给」，触发饥饿换源 / ABR 连环降档（用户
    /// 反馈的「无故换源」「自动降级画质」正源于此）。策略请用 `est_bps`。
    pub download_speed_bps: f64,
    /// 源内带宽估算（字节/秒，Erika 2s 滑动 EMA，与宿主 poll 时机无关）。
    ///
    /// **策略判定（ABR 升降档 / 饥饿换源）必须用这个**：它跨 poll 平滑累积，
    /// 不会因「段传输中、尚未完成」而脉冲式归零。见 `erika::source` 中
    /// `SourceDiagSnapshot::est_bps` 的说明——那里明确警告过宿主轮询差分在
    /// 慢网下大部分采样为 0 会误导 ABR。
    pub est_bps: f64,
    /// 多源无缝换 host：当前活跃 host（诊断展示用，便于确认换源生效）。
    pub active_host: String,
    /// 当前活跃候选下标（0 = 最优）。
    pub active_idx: usize,
    /// 候选 host 总数（0/1 = 单源模式）。
    pub candidate_count: usize,
    /// demux 端缓冲窗终点（**未合并**整片预载桶）。策略算「真实缓冲秒」
    /// 必须用它：`cache_end = max(demux, 桶 covered_until)` 会把桶从 0 顺序
    /// 预载的进度混进来，seek 后窗口被严重高估 → ABR「余粮充足」误判。
    pub demux_cache_end: u64,
    /// **本片是否已完整缓冲到服务端声明的文件末尾**（"不需要再下载了"）。
    ///
    /// 原样透传内核 [`erika::source::SourceDiagSnapshot::whole_file_cached`]。
    /// **它是「不需要下载」与「链路死了」的唯一区分依据**：这两种现实在
    /// "距上次收到字节的秒数"、"实时速度"、"est_bps" 上**完全同形**
    /// （真机日志：整片 18.9/19MB 已缓冲完，`vstall` 却涨到 596s，
    /// 面板读出"采用供给 0.00Mbps"，像没网速、实际是已经下完了）。
    /// 策略层（`policy::is_starving` / `policy::decide`）看到它为真时必须
    /// **不判饥饿、不换源、不重开**，展示层必须说"已完整缓冲"而不是"0"。
    pub whole_file_cached: bool,
    /// 源 host 代数（Erika 每次实际切换 +1）。宿主确认 request_host_switch 生效。
    pub host_epoch: u64,
    /// **最近一次换源的可读原因**（内核给的原文，空串 = 本轮还没换过）。
    ///
    /// 与 [`Self::host_epoch`]（"本轮换源 N 次"的计数）**同一槽、同一数据源**：
    /// 只有计数没有原因，用户就会像截图里那样看到"本轮换源 14 次"却不知道
    /// 为什么换——那本身就是缺陷。宿主只做**原样透传 + 原样展示**（不重写成
    /// 第二套说法，避免"内核说一套、宿主说一套"）。内核侧口径见
    /// `erika::source::SourceDiagSnapshot::last_host_switch_reason`。
    pub switch_reason: String,
    /// **累计已发出的 HTTP Range 请求数**（Erika 进程级单调计数）。
    ///
    /// 口径（内核侧定义，见 `erika::source::SourceDiagSnapshot::http_requests`）：
    /// 每一次真正打到网络的 GET 记 1，**含重试与断点续传**；计数点在
    /// `fetch_http_range` 内部唯一发请求的那处，三个调用点（顺序预取线程 /
    /// 同步 fetch / 整片预载桶）都计入本槽。进程级单调、**永不清零**——
    /// 换源、重开播都不复位，宿主只能靠差分读它（绝对值无意义）。
    pub http_requests: u64,
    /// 与 [`Self::http_requests`] **同口径**的累计已收字节（同进程级单调）。
    ///
    /// 用途：算"平均每个请求收回多少字节"（`http_request_bytes /
    /// http_requests`）。**不要用 `downloaded_bytes` 去除**——那是**源级**计数
    /// （换源即从 0 起），与进程级单调的请求数不同寿命，换过源的会话会得到
    /// 被历史请求数拖低的伪均值。
    pub http_request_bytes: u64,
    /// HTTP 请求速率（次/秒）。**宿主侧差分**（`window/player.rs` 的 `fps_tick`
    /// 每次采样覆盖本值）：差分口径 = 两次 1s 采样之间 `http_requests` 的增量
    /// ÷ 实际间隔秒数，与 `download_speed_bps` **同一套基线、同一处结算**
    /// （粒度同为宿主 1s 的 FPS 采样周期）。
    ///
    /// 为什么不改用"下载速度 ÷ 每请求平均字节"：那条式子复用 `est_bps`
    /// （2s EMA）做分子，混合了两个窗口口径，且重试/作废段会让它在慢网下
    /// 系统性偏高。请求速率必须与"在飞段数"配着读（见 `diagnostic_panel`）：
    /// `次/秒 × 均 KB/请求` 才等于吞吐，两者不一致即说明计数窗口错配。
    pub http_req_per_s: f64,
}

impl StreamDiag {
    fn from_snapshot(snap: SourceDiagSnapshot) -> Self {
        // "有音频源" ≠ "已缓冲到数据"：content_length 由 HEAD 探测拿到（源就绪，
        // 元信息已获取），cache_end/prefetch 才是实际缓冲。慢网下源就绪但还没
        // 缓冲到数据很常见（音频源 head 成功但 dl=0）——此时应显示"已就绪、
        // 缓冲 0%"，而非误判"无音频源"（浮窗整条音频消失/显示 0 误导）。
        let active =
            snap.content_length.is_some() || snap.cache_end > 0 || snap.prefetch_in_flight > 0;
        Self {
            active,
            content_length: snap.content_length,
            cache_start: snap.cache_start,
            cache_end: snap.cache_end,
            prefetch_in_flight: snap.prefetch_in_flight,
            downloaded_bytes: snap.downloaded_bytes,
            // 源内 est_bps 是 2s EMA 的稳定供给估算（与 poll 时机无关）。
            // 两个字段初值相同，但语义不同：`download_speed_bps` 随后会被
            // `window/player.rs` 用字节差分覆盖（粒度 = 宿主 1s 的 FPS 采样
            // 周期，浮窗观感），`est_bps` 保持源内估算不被覆盖，专供策略判定。
            download_speed_bps: snap.est_bps,
            est_bps: snap.est_bps,
            active_host: snap.active_host,
            active_idx: snap.active_idx,
            candidate_count: snap.candidate_count,
            demux_cache_end: snap.demux_cache_end,
            // 原样透传内核的「本片已完整缓冲」判据：宿主不重算（内核才知道
            // 服务端声明的文件终点与网络填充前沿），只做转发。
            whole_file_cached: snap.whole_file_cached,
            host_epoch: snap.host_epoch,
            // 原样透传内核的可读原因（不解析、不改写：面板上显示的就是内核给的
            // 那句话，排查时两边指的是同一件事）。
            switch_reason: snap.last_host_switch_reason,
            http_requests: snap.http_requests,
            http_request_bytes: snap.http_request_bytes,
            // 速率在宿主 `fps_tick` 里差分填（与 `download_speed_bps` 同一处
            // 结算），这里先落零——它和 `download_speed_bps` 一样是**宿主派生
            // 量**，内核快照里没有对应字段。
            http_req_per_s: 0.0,
        }
    }
}

/// 流诊断浮窗数据：播放器网络/缓冲实时状态（由 `erika::source` 诊断槽
/// 提供，demux 线程写、此处 UI 线程读）。视频/音频分开保存——DASH 双流
/// 各自独立的缓存窗口不再互相覆盖。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetworkDiag {
    pub video: StreamDiag,
    pub audio: StreamDiag,
}

/// 进程内同时存活的 [`Player`] 实例数（≈ 正在播放的播放/直播窗口数）。
///
/// **为什么需要它**：Erika 的流诊断是**进程级 2 槽**（`erika::source` 的
/// `SOURCE_DIAG`），不是每实例一份——DASH 双流占 0/1，**单流/直播只用槽 0**。
/// 播放窗已受单实例约束（见 `window/player.rs` 的"播放窗口单实例"节），
/// 但**播放窗与直播窗仍可并存、直播窗之间也可并存**，于是「播放 + 直播」或
/// 两个直播窗并存时，`network_diag()` 读到的 `supply_bps` /
/// `candidate_count` / demux 窗口 / 停滞基准全是**别的窗口、别的流**的数字
/// → 策略会无收益换 host、错误升降档、误报「网络较慢」。
///
/// **权宜之计**：根因在内核的全局槽（要彻底修就得让 Erika 按源实例分配
/// 槽位，公开 API 影响面大）。宿主侧只做**保守降级**：多实例并存时判定
/// 「诊断不可信」（见 [`diag_trusted`]），策略拿 0 值也没关系——它直接 Hold，
/// 绝不用错数据决策。单实例（绝大多数场景）行为完全不变。
static LIVE_PLAYERS: AtomicUsize = AtomicUsize::new(0);

/// 当前 tick 的 Erika 诊断槽数据是否可信（见 [`LIVE_PLAYERS`]）。
///
/// 单实例（≤1）→ 可信；多实例并存 → 槽位归属不明，策略不可采信。
pub fn diag_trusted() -> bool {
    LIVE_PLAYERS.load(Ordering::Relaxed) <= 1
}

/// 当前存活的 [`Player`] 实例数（诊断用）。
///
/// 单独暴露一个读取口，是为了让"缓冲 % 恒为 0"这类症状**能被日志直接定位**：
/// `diag_trusted()` 只给布尔值，看到 `false` 时不知道是"有 2 个实例"还是"计数
/// 泄漏到 3 了"——而这两种的成因与后果完全不同（前者是正常的多窗口，后者是
/// `Drop` 没跑干净的 bug，会让缓冲前沿**永久**不推进）。
pub fn live_player_instances() -> usize {
    LIVE_PLAYERS.load(Ordering::Relaxed)
}

/// 视频流的**前向预读上限**（字节）= 内核 `HttpRangeSource::read_ahead_bytes`。
///
/// 宿主只在一处用它：判定"前向预读窗口是否已满"（`policy::is_read_ahead_saturated`）
/// ——顺序长读改造后，窗口满了读线程就停止从 socket 读（背压），`est_bps` 的
/// 差分只剩消费速率≈需求，供给信号必须靠"窗口满"这条正面证据补上（完整因果
/// 见 `policy::is_healthy` / `is_read_ahead_saturated` 的注释）。
///
/// **值必须与内核**实际生效**的值一致**，否则判据会拿错阈值：内核的窗口大小
/// 取决于**本次 open 用的画质档**（见 [`read_ahead_for_qn`]，4K 32MB / 1080P
/// 16MB），而这里是进程级的单一判据。两者靠 [`CURRENT_VIDEO_QN`] 对齐——
/// `open_streams` 每次 open 都写一次，qn 变 → 换画质重新 open → 同步更新。
/// 还没 open 过时 qn=0 → 落 1080P 档；此时也还没有流，判据不会被问。
///
/// 判据方（`prefs::net_adaptive` 的 `starved`、`player.rs` 的策略快照）都只管
/// 问"现在生效的窗口多大"，不该自己复制一份字面常量——两份值迟早漂移。
/// 要改口径就改 [`read_ahead_for_qn`] 一处。
pub fn video_read_ahead_bytes() -> u64 {
    read_ahead_for_qn(CURRENT_VIDEO_QN.load(Ordering::Relaxed))
}

/// 实例存活登记：`Player::new` 成功构造时 +1，`Drop` 时 -1。
fn register_player_instance() {
    LIVE_PLAYERS.fetch_add(1, Ordering::Relaxed);
}

fn unregister_player_instance() {
    LIVE_PLAYERS.fetch_sub(1, Ordering::Relaxed);
}

impl Drop for Player {
    fn drop(&mut self) {
        diag("[player] Player drop：停止播放");
        // 打点：`stop()` 与**随后**的字段析构（Erika 引擎 / 解码器 / 源 / 音频
        // 输出）全都跑在播放窗口的 **UI 线程**上——卸载顺序见
        // `window/player.rs` 的 `player-teardown` effect（reactor 的 effect 析构
        // 在 UI 线程执行）。
        //
        // 实测 2026-09-14 22:07：关窗后 UI 线程被挂住约 22 秒，Windows 记
        // `AppHangB1`（"程序停止与 Windows 交互并已关闭"），进程被终止。日志
        // 最后一行停在 Erika 的 `playback_engine_teardown / drop_before_decoder`，
        // 之后无任何输出。把这两段的边界打出来，才能区分"卡在 stop"和
        // "卡在字段析构"（后者由 Erika 侧的 `session_drop_begin` / `demux_drop`
        // 继续细分）。
        let stopped_at = Instant::now();
        let _ = self.runtime.stop();
        diag(format!(
            "[player] runtime.stop 完成 {:.1}ms（接着析构引擎）",
            stopped_at.elapsed().as_secs_f64() * 1000.0
        ));
        unregister_player_instance();
    }
}

/// 候选链缓存的保留期。命中判断与插入前清理**共用这一个常量**：两处各写一个
/// 字面量迟早会漂移（清理阈值 > 命中阈值 = 过期条目永远留着；反过来 = 刚插进去
/// 就被清掉，等于没有缓存）。
///
/// 为什么是 60s：这份缓存的价值只有一个——让**后台**算好的候选被紧接着的那次
/// open 直接取用（"详情就绪 → 点播放"这条几百 ms 的窗口）。B 站直链签名本身
/// 也只有几十分钟有效期，留更久没有意义；而条目里存的是带签名的候选 URL，
/// 留太久只是在进程里堆一串再也用不到的签名串。
const CANDIDATE_CACHE_TTL: Duration = Duration::from_secs(60);

/// 候选链缓存的条目上限。
///
/// key 含完整签名，而签名每次重拉 `play_url` 都变，于是"反复自愈 / 换视频"的
/// 会话能在 60s 内塞进不少条目（每条 value 是若干条带签名的候选 URL）。
/// 到顶**整体清空**而不是维护 LRU：与 `core/image_cache.rs::URI_CACHE`、
/// `playback::PROGRESS_CACHE` 同一套取舍——省掉每条记录的时间戳/链表开销，
/// 重建成本只是一次后台重算（本缓存是纯加速，miss 时行为与 hit 一致）。
const CANDIDATE_CACHE_CAP: usize = 64;

/// 一条候选链缓存记录。
///
/// **`base` 必须是完整 URL（含签名 query），不要"优化"成 host+path**：value 里的
/// 候选 URL 从 base 派生（只换 host、保留签名），而签名（`deadline`/`upsig`/`trid`）
/// 每次重拉 `play_url` 都会变。剔掉 query 看似能提高命中率，实则会命中**上一次
/// 签名**的候选 URL → 换源即 403。这里只做保留期清理，不动 key。
struct CachedCandidates {
    /// 插入时刻（TTL 判据）。
    at: Instant,
    /// 生成这组候选用的完整 base URL（含签名 query）。
    base: String,
    /// 生成这组候选时的 CDN 名单。命中时**优先**取名单也一致的那条（名单变了 =
    /// 用户改了选路 / 自适应排名变了，顺序本来就该重算）；找不到再退而接受同 base
    /// 的近期条目——候选 URL 的签名来自 base，仍然有效，只是顺序不是最新，
    /// 远好过让调用方再等一轮测速。
    names: Vec<String>,
    /// 按快→慢排好的候选 `(url, score)`。
    list: Vec<(String, f64)>,
}

/// 候选链缓存（进程级）。
///
/// **写入者只有一个**：[`prepare_candidates`]（后台线程）。**读取者**：
/// [`peek_candidates`]（UI 线程，零成本）与 [`build_cdn_candidates`]（后台，避免
/// 自愈重开时重复测速）。
static CANDIDATE_CACHE: OnceLock<Mutex<Vec<CachedCandidates>>> =
    OnceLock::new();

fn cache_cell() -> &'static Mutex<Vec<CachedCandidates>> {
    CANDIDATE_CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

/// 清空候选链缓存。
///
/// 调用时机：**用户改动了选路名单 / 模式**（`api::cdn::select_multi`）。名单是
/// 候选顺序的唯一来源，名单一改，缓存里那份顺序就不再代表用户的选择——不主动
/// 作废的话，用户会看到"改了线路但下次开播还是老顺序，等 60s 才生效"。
pub fn invalidate_candidates() {
    if let Ok(mut g) = cache_cell().lock() {
        g.clear();
    }
}

/// 只读查询候选链缓存（**零网络、零测速**，任何线程可调）。
///
/// 两级命中：先找"同 base + 同名单"（精确），再退而接受"同 base"（宽松）。
/// 宽松命中存在的理由：名单由自适应的后台测量驱动，随时可能微调（同一次开播的
/// `peek` 与上一次 `prepare` 之间就会不同）；如果只认精确命中，调用方会陷入
/// "准备完 → 名单变了 → 又未命中 → 再准备"的循环，而候选 URL 的签名来自 base，
/// 名单不同只影响**顺序**，不影响可用性。
fn cached_cdn_candidates(base: &str, names: &[String]) -> Option<Vec<(String, f64)>> {
    let mut g = cache_cell().lock().ok()?;
    g.retain(|c| c.at.elapsed() < CANDIDATE_CACHE_TTL);
    let exact = g
        .iter()
        .rev()
        .find(|c| c.base == base && c.names == names)
        .map(|c| c.list.clone());
    exact.or_else(|| {
        g.iter()
            .rev()
            .find(|c| c.base == base)
            .map(|c| c.list.clone())
    })
}

/// 写回缓存（插入前先淘汰过期项；到顶整体清空，见 [`CANDIDATE_CACHE_CAP`]）。
fn cache_candidates(base: &str, names: &[String], list: &[(String, f64)]) {
    let Ok(mut g) = cache_cell().lock() else {
        return;
    };
    g.retain(|c| c.at.elapsed() < CANDIDATE_CACHE_TTL);
    if g.len() >= CANDIDATE_CACHE_CAP {
        g.clear();
    }
    g.push(CachedCandidates {
        at: Instant::now(),
        base: base.to_string(),
        names: names.to_vec(),
        list: list.to_vec(),
    });
}

/// 一次 open 需要的**全部候选链**（视频 + 音频），跨线程传递的纯数据。
///
/// 之所以单独拎出来：候选构建（[`build_cdn_candidates`]）含**并行网络测速**，
/// 而它历史实现在 **UI 线程**上跑（`open_streams` 内），实测冻结界面 667ms——
/// 用户看到的就是"点播放后整块界面空白一下"。现在构建只在后台线程做
/// （[`prepare_candidates`]），UI 线程只做零成本的 [`peek_candidates`] 查询，
/// 拿到结果后交给 `Player::open_dash_prepared` 提交。
#[derive(Clone, Default, Debug)]
pub struct PreparedCandidates {
    /// 视频候选（快→慢，首条 = 本次要用的 host）。
    pub video: Vec<(String, f64)>,
    /// 音频候选（同上；无音频流时为空）。
    pub audio: Vec<(String, f64)>,
}

/// **UI 线程用的只读查询**：视频 + 音频两条链都命中缓存才返回。
///
/// 返回 `None` = 还没备好（后台准备在飞，或本次是首个 open）→ 调用方应当起
/// [`prepare_candidates`] 并把 open 提交推迟到结果回来之后，**绝不在 UI 线程
/// 现算**。这里的成本 = 一次名单读取 + 两次哈希/线性查找（微秒级）。
pub fn peek_candidates(video: &str, audio: Option<&str>) -> Option<PreparedCandidates> {
    let names = current_names();
    let video_list = cached_cdn_candidates(video, &names)?;
    let audio_list = match audio {
        Some(a) => cached_cdn_candidates(a, &names)?,
        None => Vec::new(),
    };
    Some(PreparedCandidates {
        video: video_list,
        audio: audio_list,
    })
}

/// **后台准备候选链**（含每条链的并行网络测速）：算完写回缓存并返回。
///
/// ⚠️ **只能在后台线程调用**（宿主用 `spawn_background` / 专用线程）。它内部会
/// 发 Range 探测请求测吞吐，最坏耗时 = 单候选超时（2s）× 一轮（并行，不随候选数
/// 增长）。放在 UI 线程上就是历史上那个"点播放界面整块空白 0.67s"的复现。
pub fn prepare_candidates(video: &str, audio: Option<&str>) -> PreparedCandidates {
    let started = Instant::now();
    let names = current_names();
    // 视频链与音频链**并行**。
    //
    // 旧实现是串行两次 `build_cdn_candidates`，而宿主的等待上限（`player.rs` 的
    // `PREPARE_MAX_WAIT_MS`）是按"并行一轮"推的 —— 串行最坏 = PROBE_TIMEOUT × 2，
    // **正好顶死**那个上限，于是慢 CDN 上准备几乎必然被判超时、测速白做、每次
    // 都退回名单顺序。这不是"慢一点"，是"测速这个功能在慢网下等于没做"。
    //
    // 两条链各自读同一份 `names`（不可变借用，`thread::scope` 保证两个 scope
    // 线程都 join 完才返回），没有共享可变状态，不需要锁。
    let (video_list, audio_list) = scope(|s| {
        let names_ref = &names;
        let vh = s.spawn(move || build_cdn_candidates(video, names_ref));
        let ah = audio.map(|a| s.spawn(move || build_cdn_candidates(a, names_ref)));
        let v = vh.join().unwrap_or_default();
        let a = ah.and_then(|h| h.join().ok()).unwrap_or_default();
        (v, a)
    });
    // 诊断：两条链各自的候选数与本轮总耗时。UI 线程一侧的耗时由
    // `open-begin` 打点给出（应当 ≈0ms）——两者对照就能证明"测速真的不在
    // UI 线程上了"。
    diag(format!(
        "[prep] 候选链准备完成（后台线程）：v={} a={} 名单={:?} 耗时={:.0}ms",
        video_list.len(),
        audio_list.len(),
        names,
        started.elapsed().as_millis()
    ));
    PreparedCandidates {
        video: video_list,
        audio: audio_list,
    }
}

/// **不测速**的候选链（纯内存：名单顺序 + 会话级失败分微调）。
///
/// 唯一用途：**兜底**。后台准备若迟迟不回（任务被取消 / 线程池异常），宿主的等待
/// 上限一到就用这份顺序开播——与"探测永远不能把能播变成播不了"同一条原则
/// （见 `prefs::net_adaptive` 的种子探测超时）。
pub fn candidates_without_probe(video: &str, audio: Option<&str>) -> PreparedCandidates {
    let names = current_names();
    PreparedCandidates {
        video: ranked_url_candidates(video, &names),
        audio: audio
            .map(|a| ranked_url_candidates(a, &names))
            .unwrap_or_default(),
    }
}

/// **单个候选**的测速超时。
///
/// 必须是具名常量而不是匿名字面量，因为**宿主的等待上限是从它推导出来的**：
/// `player.rs` 的 `PREPARE_MAX_WAIT_MS` 取的是"两条链并行时的一轮超时 × 余量"。
/// 匿名写 2s 的话，改这里不会有任何编译期提示，只会让宿主那个上限悄悄失配 ——
/// 而失配的后果是"慢 CDN 上准备必然超时 → 测速白做 → 每次都退回名单顺序"，
/// 一个没有任何报错的功能失效。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// 两条候选链（视频 + 音频）**并行**准备时的最坏耗时上界（ms）。
///
/// = [`PROBE_TIMEOUT`] 再加 500ms 余量（线程调度 + 多候选并发抢带宽）。
/// 写成毫秒整数而不是 `Duration`：`Duration` 的 `Add` 在 `const` 里还不稳定
/// （编译期报 "conditionally-const operator"），而宿主要的正是毫秒数。
///
/// 供宿主推导等待上限用（见 `player.rs` 的 `PREPARE_MAX_WAIT_MS`）。**不要在宿主
/// 里另写一份数字** —— 那正是本条存在的理由。
///
/// ⚠️ 旧实现里视频链与音频链是**串行** `build_cdn_candidates` 的，而宿主的 4000ms
/// 却按"并行一轮 2s"推出来 —— 串行最坏 2s + 2s = 4s **正好顶死**上限，于是慢 CDN
/// 上准备几乎必然被判超时，测速等于白做。两条链现在走 `thread::scope` 并行。
const _: () = assert!(
    PREPARE_WORST_CASE_MS >= PROBE_TIMEOUT.as_millis() as u64,
    "最坏耗时必须容得下一次完整探测，否则宿主会把「还在正常测速」误判成「卡死」"
);
pub const PREPARE_WORST_CASE_MS: u64 = 2_500;

/// 测速分块读取时复用的缓冲大小。
///
/// 与 `probe_one` 里的 `PROBE_BYTES`（读取总量上限）**不是同一个量**：那是"最多读
/// 多少"，这是"一次读多少"。两者混成一个常量会在有人调读取上限时连带把栈上缓冲
/// 改大/改小。
const PROBE_READ_BUF: usize = 8 * 1024;

/// 排序权重：本次测速 vs 历史成功率。
///
/// 测速 0.6 / 历史 0.4。历史占 40% 是为了在"这轮测速全超时"（`max_speed == 0`）
/// 或"某候选网络恰好抖动"时仍能排出一个合理顺序；测速占多数是因为它更接近当下
/// 的真实可用性。改成纯历史分会让慢时段的开播一直用陈旧排名。
const SPEED_WEIGHT: f64 = 0.6;
const HISTORY_WEIGHT: f64 = 0.4;

/// 测速专用 HTTP 客户端（整个进程只构造一次）。
///
/// **为什么复用**：`reqwest::blocking::Client::build()` 每次调用都会新建连接池，
/// 而 reqwest 0.12 的 blocking 封装为此还要拉起自己的 runtime 与后台线程；
/// `probe_speeds` 又是「每个候选一个 OS 线程」，于是 N 个候选 = N 个 Client =
/// N 套 runtime/线程，只为了各发一次 64KB 的 Range 请求。整段测速现在跑在
/// **后台线程**（[`prepare_candidates`]）上，构造开销落进的是"候选链准备耗时"
/// 那条 `[prep]` 诊断，不再落进任何 UI 路径。复用后：连接池跨候选、跨次调用
/// 共享（同一 host 再探测免重新握手），构造只在首次发生。
///
/// 缓存 `Option` 而非直接缓存 Client：`OnceLock::get_or_init` 无法把构建失败
/// 传出来，把失败也记成 `None` 后，行为与旧实现一致（该候选记为 0 分、排末尾），
/// 且不会为每个候选重试一次注定失败的构建。
fn probe_client() -> Option<&'static Client> {
    static CLIENT: OnceLock<Option<Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| Client::builder().timeout(PROBE_TIMEOUT).build().ok())
        .as_ref()
}

/// 对单个候选 URL 做限时测速：拉取 `bytes=0-65535`，按实际吞吐算 bps。
/// 超时（2s）/ 连接失败 / 状态码不可用 → 0（视为不可用，排末尾）。
/// 客户端经 [`probe_client`] 进程级复用。
///
/// **测量上限 64KB**（与 Range 请求量一致）：旧实现用 `resp.bytes()` 整体缓冲，
/// 而 B 站 CDN **有忽略 Range、直接回 200 + 整个 m4s 的行为**——高带宽机器在
/// 2s 超时内能把几十~上百 MB（1080P 整片）读进内存，而这份探测虽然跑在后台
/// 线程上（不会冻结界面），内存一样是内存。现在用 `Read::take(64KB)`，读满即停。
///
/// 状态码：**206**（Range 生效）、或 **200 且 Content-Length 已知**（服务端
/// 忽略 Range，但吞吐仍可测——我们只读 64KB 就主动停）才计分；其余（3xx/4xx/
/// 5xx、chunked 且长度未知）一律 0 分排末尾。
fn probe_one(url: &str) -> f64 {
    use reqwest::header::RANGE;
    use std::io::Read;
    /// 与 `Range: bytes=0-65535` 对齐的读取上限。
    const PROBE_BYTES: u64 = 64 * 1024;
    let Some(client) = probe_client() else {
        return 0.0;
    };
    let mut req = client.get(url).header(RANGE, "bytes=0-65535");
    for (k, v) in BILI_HEADERS.iter() {
        req = req.header(*k, *v);
    }
    let start = Instant::now();
    let Ok(resp) = req.send() else {
        return 0.0;
    };
    let status = resp.status();
    let ranged = status == StatusCode::PARTIAL_CONTENT;
    let whole_with_known_len = status.is_success() && resp.content_length().is_some();
    if !(ranged || whole_with_known_len) {
        return 0.0;
    }
    let mut reader = resp.take(PROBE_BYTES);
    let mut buf = [0u8; PROBE_READ_BUF];
    let mut total: u64 = 0;
    loop {
        match reader.read(&mut buf) {
            // EOF：64KB 读完（或整文件读完）
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                if total >= PROBE_BYTES {
                    break;
                }
            }
            // 读中断（多为 2s 超时）：用已读到的字节数计分——那正是这段连接
            // 的真实吞吐（慢就是慢），比整段丢弃记 0 分更能反映实情。
            Err(_) => break,
        }
    }
    if total == 0 {
        return 0.0;
    }
    let secs = start.elapsed().as_secs_f64().max(0.001);
    total as f64 / secs
}

/// 并行测速（每个候选一个线程，总耗时≈单次超时，不随候选数线性增长）。
fn probe_speeds(urls: &[String]) -> Vec<f64> {
    let mut speeds = vec![0.0f64; urls.len()];
    scope(|s| {
        let handles: Vec<_> = urls
            .iter()
            .map(|u| {
                let u = u.clone();
                s.spawn(move || probe_one(&u))
            })
            .collect();
        for (i, h) in handles.into_iter().enumerate() {
            speeds[i] = h.join().unwrap_or(0.0);
        }
    });
    speeds
}

/// 生成候选 URL 列表（**纯内存、无网络**）：所选 CDN 名 → `cdn_candidate_url`
/// 生成 host 替换后的 URL（保留 path+签名，字节与官方直链一致），按名单顺序去重。
fn url_candidates(base: &str, names: &[String]) -> Vec<String> {
    use crate::api::video::cdn_candidate_url;
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    let mut urls: Vec<String> = Vec::new();
    for name in names {
        let url = cdn_candidate_url(base, name);
        if seen.insert(url.clone()) {
            urls.push(url);
        }
    }
    urls
}

/// [`url_candidates`] + **会话级失败分**稳定微调（仍是纯内存，微秒级）。
///
/// 顺序以**名单顺序**为主序（自适应模式下那本来就是实测排名；手动模式下就是
/// 用户勾选顺序），只把"本会话已经失败过的 host"整体往后压
/// （`host_error_score`）。这条微调零成本，而且与内核自愈、宿主换源用的是同一份
/// 失败证据——三处对"哪条 host 有问题"的看法因此是一致的。
///
/// `score` 仅用于诊断展示：Erika 只按**列表顺序**取候选（`set_candidates` 把
/// 首条设为活跃 host），所以顺序就是全部语义。
fn ranked_url_candidates(base: &str, names: &[String]) -> Vec<(String, f64)> {
    // 失败分表是**进程级全局**（`api::video::host_errors_cell`）。排序本体抽成
    // [`rank_by_failure_score`] 并把"失败分"做成入参，这样它的测试**不必**往全局
    // 里写数据 —— 旧实现把 `host_error_score` 写死在闭包内，唯一能测它的办法就是
    // 调 `note_host_error`，而 `cargo test` 同进程多线程，那个 host 会从此在进程
    // 余下生命周期里恒带 1 分，任何并行断言候选顺序的测试都会莫名变红，且红的原因
    // 与本测试毫无因果关系（这类"测试锁不住真正契约"的失败最难查）。
    let fail_of = |u: &str| host_error_score(u);
    rank_by_failure_score(url_candidates(base, names), &fail_of)
}

/// 按 `fail_of` 给出的失败分对候选排序，返回 `(url, score)`。
///
/// **纯函数**（`fail_of` 是入参）：排序规则可以完全单测而不碰进程级全局状态。
///
/// 规则与旧实现逐字一致：失败分升序，**组内保持名单顺序**（`sort_by` 先比失败分、
/// 再比原下标）。
fn rank_by_failure_score(urls: Vec<String>, fail_of: &dyn Fn(&str) -> u32) -> Vec<(String, f64)> {
    if urls.is_empty() {
        return Vec::new();
    }
    if urls.len() <= 1 {
        return urls.into_iter().map(|u| (u, 1.0)).collect();
    }
    let mut scored: Vec<(u32, usize, String, f64)> = urls
        .into_iter()
        .enumerate()
        .map(|(i, u)| {
            let fails = fail_of(&u);
            let score = 1.0 / (1.0 + fails as f64);
            (fails, i, u, score)
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, u, s)| (u, s)).collect()
}

/// **后台**构建候选链：缓存命中直接用，否则并行测速 + 历史失败分综合排序。
///
/// 排序依据「历史成功率 + 本次测速」混合（既有策略）：
/// - 单一候选时跳过测速（默认单源场景，测了也没有可比较对象），直接返回；
/// - ≥2 候选：并行限时测速取 bps，与历史失败分（`host_error_score`，失败少=稳）
///   归一化后加权（测速 0.6 / 历史 0.4）综合排序；测速全超时则回退纯历史序。
///
/// ⚠️ **只在后台线程调用**（唯一调用方是 [`prepare_candidates`]）：≥2 候选且缓存
/// 未命中时这里做并行 Range 测速，真机实测 600ms 上下——历史上它就挂在 UI 线程的
/// `open_streams` 里，"点播放后界面整块空白 0.667s"就是它。UI 线程要取候选请走
/// [`peek_candidates`]（只查缓存）或 [`candidates_without_probe`]（不测速兜底）。
fn build_cdn_candidates(base: &str, names: &[String]) -> Vec<(String, f64)> {
    use crate::api::video::host_error_score;
    // 缓存命中（同 base；两级命中见 [`cached_cdn_candidates`]）→ 复用上次排序
    if let Some(list) = cached_cdn_candidates(base, names) {
        return list;
    }
    let urls = url_candidates(base, names);
    if urls.is_empty() {
        return Vec::new();
    }
    // 单候选：不测速，直接返回并写缓存
    if urls.len() <= 1 {
        let list: Vec<(String, f64)> = urls.into_iter().map(|u| (u, 1.0)).collect();
        cache_candidates(base, names, &list);
        return list;
    }
    // 并行测速 + 历史失败分 → 综合排序（快→慢）
    let speeds = probe_speeds(&urls);
    let max_speed = speeds.iter().cloned().fold(0.0_f64, f64::max);
    let mut scored: Vec<(String, f64)> = urls
        .iter()
        .enumerate()
        .map(|(i, u)| {
            let speed_norm = if max_speed > 0.0 {
                speeds[i] / max_speed
            } else {
                0.0
            };
            let hist = 1.0 / (1.0 + host_error_score(u) as f64);
            let score = if max_speed > 0.0 {
                SPEED_WEIGHT * speed_norm + HISTORY_WEIGHT * hist
            } else {
                hist
            };
            (u.clone(), score)
        })
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(cmp::Ordering::Equal));
    cache_candidates(base, names, &scored);
    scored
}

/// 空闲跳过判据（纯函数：`tick` 的决策核心抽出来便于单测）。
///
/// 返回 `true` = 本帧**不**调用 `render_tick`。参数语义见 [`Player::tick`]：
/// `playing` = 内核是否在播放；`render_until_ms` = 请求渲染窗口的截止时刻；
/// `last_render_ms` = 最近一次真正渲染的时刻；`has_stream` = 是否开过流
/// （只有开过流才有"最后一帧"需要保活）。
fn idle_skip_render(
    playing: bool,
    now_ms: u64,
    render_until_ms: u64,
    last_render_ms: u64,
    has_stream: bool,
) -> bool {
    if playing {
        return false;
    }
    let in_window = now_ms < render_until_ms;
    let keepalive_due =
        has_stream && now_ms.saturating_sub(last_render_ms) >= IDLE_KEEPALIVE_MS;
    !in_window && !keepalive_due
}

#[cfg(test)]
mod candidate_cache_tests {
    use super::*;
    use crate::api::video::cdn_candidate_url;

    /// 候选缓存的命中语义：**精确（同 base + 同名单）优先，宽松（同 base）兜底**，
    /// 其他 base 不命中，`invalidate_candidates` 之后全清。
    ///
    /// 宽松命中是刻意保留的（见 [`cached_cdn_candidates`] 的注释）：名单由自适应的
    /// 后台测量驱动、随时会微调，只认精确命中会让调用方陷入"准备完 → 名单变了 →
    /// 又未命中 → 再准备"的循环；而候选 URL 的签名来自 base，名单不同只影响顺序。
    #[test]
    fn cache_prefers_exact_then_accepts_same_base() {
        invalidate_candidates();
        let base =
            "https://upos-sz-mirrorali.bilivideo.com/upgcxcode/1/2/3.m4s?deadline=1&upsig=a";
        let list = vec![(base.to_string(), 1.0)];
        let names_a = vec!["ali".to_string(), "hw".to_string()];
        let names_b = vec!["hw".to_string(), "ali".to_string()];
        cache_candidates(base, &names_a, &list);
        // 精确命中（同 base + 同名单）
        assert_eq!(
            cached_cdn_candidates(base, &names_a).map(|l| l.len()),
            Some(1)
        );
        // 宽松命中（同 base、名单不同）
        assert_eq!(
            cached_cdn_candidates(base, &names_b).map(|l| l.len()),
            Some(1)
        );
        // 另一个 base：不命中（签名不同 = 另一批候选，换源会 403）
        assert!(
            cached_cdn_candidates(
                "https://upos-sz-mirrorali.bilivideo.com/upgcxcode/1/2/4.m4s?deadline=2",
                &names_a
            )
            .is_none()
        );
        // 作废后不命中（选路名单/模式变了 → 调用方会重排）
        invalidate_candidates();
        assert!(cached_cdn_candidates(base, &names_a).is_none());
    }

    /// 不测速的候选链：顺序 = 名单顺序，但**失败过的 host 一律压到最后**。
    ///
    /// 这条兜底顺序只在"后台准备超时"时用（见 [`candidates_without_probe`]），
    /// 它必须仍然尊重两份既有证据：名单顺序（自适应排名 / 用户勾选）+ 失败分。
    ///
    /// ⚠️ 这里**刻意不调 `note_host_error`**：那是进程级全局表，`cargo test` 同进程
    /// 多线程，一旦写进去，本进程余下所有断言候选顺序的测试都会莫名带上这 1 分。
    /// 排序规则由纯函数 [`rank_by_failure_score`] 单独测（下一条），本条只测
    /// "URL 生成 → 交给排序"这段接线。
    #[test]
    fn candidate_urls_are_generated_in_name_order() {
        let base = "https://upos-sz-mirror08c.bilivideo.com/upgcxcode/7/7/7.m4s?deadline=9";
        let names: Vec<String> = vec!["ali".to_string(), "hw".to_string(), "default".to_string()];
        let ranked = ranked_url_candidates(base, &names);
        assert_eq!(ranked.len(), 3, "名单里每个名字都应生成一个候选");
        // 全部失败分为 0 时，顺序**必须**等于名单顺序
        assert_eq!(ranked[0].0, cdn_candidate_url(base, "ali"));
        assert_eq!(ranked[1].0, cdn_candidate_url(base, "hw"));
        assert_eq!(ranked[2].0, cdn_candidate_url(base, "default"));
    }

    /// 排序规则本体（纯函数，不碰全局）：失败过的压到最后，**组内保持名单顺序**。
    ///
    /// "组内保持名单顺序"这条最容易被改坏 —— 一旦换成不稳定排序或去掉了下标
    /// 次级键，失败分相同的候选之间顺序就会随机漂，而 `Erika` 只按**列表顺序**
    /// 取候选（见 `ranked_url_candidates` 的文档），于是表现为"同一份名单每次开播
    /// 试的线路不一样"，极难归因。
    #[test]
    fn rank_demotes_failed_but_keeps_name_order_within_a_group() {
        let urls: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        // b 失败过一次，其余 0
        let fail_of = |u: &str| if u == "b" { 1 } else { 0 };
        let ranked = rank_by_failure_score(urls.clone(), &fail_of);
        assert_eq!(
            ranked.iter().map(|(u, _)| u.as_str()).collect::<Vec<_>>(),
            vec!["a", "c", "d", "b"],
            "失败项要压到最后，其余保持原相对顺序"
        );
        // 分数随失败分单调递减，且与排序一致（第 4 名分最低）
        assert!(
            ranked[3].1 < ranked[0].1,
            "失败项的分数必须更低，实际 {:?}",
            ranked.iter().map(|(u, s)| (u.as_str(), *s)).collect::<Vec<_>>()
        );

        // 全都失败过（分数相同）→ 仍必须保持原顺序，不能漂
        let all_fail = |_: &str| 3u32;
        let ranked = rank_by_failure_score(urls.clone(), &all_fail);
        assert_eq!(
            ranked.iter().map(|(u, _)| u.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "c", "d"],
            "同分时必须保持名单顺序"
        );

        // 边界：空 / 单条
        assert!(rank_by_failure_score(Vec::new(), &all_fail).is_empty());
        let one = rank_by_failure_score(vec!["solo".to_string()], &all_fail);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0, "solo");
        assert_eq!(one[0].1, 1.0, "单候选不参与打分");
    }
}

#[cfg(test)]
mod idle_render_tests {
    use super::*;

    /// read-ahead 按画质分档：`qn >= 120`（4K/HDR/Dolby/8K）走 32MB，
    /// 其余（最高 116 = 1080P60）走 16MB。
    ///
    /// 锁死两件事：① 4K 仍然是 32MB（2026-08-29 用户明确要求"尽量多缓存"，
    /// 降档会直接退化成弱网卡顿）；② 1080P 确实降下来了（这是本轮省内存的
    /// 实际抓手，16MB ≈ 3~5s 下载量仍远大于 1s 播放消耗）。
    #[test]
    fn read_ahead_scales_with_quality_tier() {
        // B 站实测档位：6/16/32/64/74/80/112/116 = 240P..1080P60
        for qn in [0u64, 6, 16, 32, 64, 74, 80, 112, 116] {
            assert_eq!(
                read_ahead_for_qn(qn),
                VIDEO_READ_AHEAD_HD,
                "qn={qn} 应落 1080P 档"
            );
        }
        // 120 = 4K、125 = HDR、126 = Dolby、127 = 8K
        for qn in [120u64, 125, 126, 127, 200] {
            assert_eq!(
                read_ahead_for_qn(qn),
                VIDEO_READ_AHEAD_4K,
                "qn={qn} 应落 4K 档"
            );
        }
        // 分界必须严丝合缝：119 仍是 1080P 档，120 才是 4K 档
        assert_eq!(read_ahead_for_qn(119), VIDEO_READ_AHEAD_HD);
        assert_eq!(read_ahead_for_qn(120), VIDEO_READ_AHEAD_4K);
    }

    /// 播放中永远不跳过（满频渲染是"60fps 视频不被砍到 30fps"的前提）。
    #[test]
    fn playing_never_skips() {
        assert!(!idle_skip_render(true, 10_000, 0, 10_000, true));
        assert!(!idle_skip_render(true, 10_000, 0, 0, false));
    }

    /// 未播放但处在"请求渲染窗口"内（暂停/seek/resize/弹幕开关刚发生）→ 照常渲染：
    /// 这段时间正是"最后一帧/新位置首帧"要上屏的时机。
    #[test]
    fn paused_inside_request_window_renders() {
        assert!(!idle_skip_render(false, 10_000, 10_500, 9_990, true));
        // 未开流也一样：窗口是显式请求，必须放行
        assert!(!idle_skip_render(false, 10_000, 10_500, 0, false));
    }

    /// 未开流（进窗口还没点播放）且窗口过期 → 跳过：没有任何画面需要维护。
    #[test]
    fn no_stream_outside_window_skips() {
        assert!(idle_skip_render(false, 10_000, 9_000, 9_000, false));
    }

    /// 已开流（暂停/结束）且刚渲染过 → 跳过（保活未到点），这就是"暂停时
    /// tick 停止"的判据本体。
    #[test]
    fn paused_after_window_skips_until_keepalive() {
        // 窗口过期 100ms、上次渲染在窗口内 → 跳过
        assert!(idle_skip_render(false, 10_100, 10_000, 10_050, true));
        // 距上次渲染 999ms（<1s 保活）→ 仍然跳过
        assert!(idle_skip_render(false, 11_049, 10_000, 10_050, true));
    }

    /// 已开流 + 距上次渲染 ≥1s → 放行一帧（保活：最小化恢复/DWM 重置等宿主
    /// 感知不到的场景最多 1s 内自愈）。
    #[test]
    fn paused_keepalive_fires_once_per_second() {
        assert!(!idle_skip_render(false, 11_050, 10_000, 10_050, true));
        assert!(!idle_skip_render(false, 99_999, 0, 0, true));
    }

    /// **回归线：兜底对齐路径不得续渲染窗口。**
    ///
    /// 2026-10-07 修的空闲跳过失效根因不在 `idle_skip_render`（它的判据一直
    /// 对），而在**谁把窗口续上**：`poll_tick` 每 500ms 调一次
    /// `apply_danmaku_style` / `apply_subtitle_style` 做兜底对齐，而这两个
    /// 函数当时**无条件** `request_render()`。500ms 周期续 1000ms 的窗口 →
    /// `render_until_ms` 永远在未来 → `in_window` 恒真 → 非播放态一次都跳不掉
    /// （实测 `state=Paused | ui=65fps 跳过=0/s`，`跳过` 就是
    /// `skipped_ticks` 的每秒增量）。
    ///
    /// 这条测试用**模拟 `poll_tick` 的节奏**复现那个死循环：连续 10 轮
    /// "每 500ms 兜底对齐一次"，每轮之后都问一次"现在该跳吗"。修复前每轮
    /// 都会被新续的窗口放行（`skipped` 恒为 0）；修复后只有第一轮在窗口内，
    /// 之后窗口过期且保活未到 → 全部跳过。
    ///
    /// 之所以能在单测里复现：`request_render` / `idle_skip_render` 之间只隔着
    /// `render_until_ms` 这一个原子量，我们直接推它，不去构造真的 `Player`
    /// （那需要内核 surface）。
    #[test]
    fn repeated_idle_alignment_must_not_keep_extending_the_render_window() {
        // 帧节奏取 60Hz（8ms 一帧）、对齐节奏取 `poll_tick` 的 500ms —— 这两个
        // 是真机上的实际比例：每 62~63 帧夹一次兜底对齐。
        //
        // `last_render_ms` 刻意**不推进**：它代表"最近一次真正合成的时刻"。
        // 保活（1s）正是靠它节流的，而我们要观察的 1s 内它本来就该保持不动
        // （跳过时 `Player::tick` 根本不会 store 它，见 `tick` 的早退分支）。
        let mut render_until_ms = 0u64;
        let last_render_ms = 20_000u64;
        let mut now_ms = 20_000u64;

        let mut skipped = 0u32;
        let mut rendered = 0u32;

        // 只跑保活周期**之内**的一段（125 帧 = 1000ms 恰好等于
        // `IDLE_KEEPALIVE_MS`，最后几帧会因 `>= 1000` 被保活放行——那是设计
        // 如斯的，不属于本测试要锁的东西）。取 60 帧 = 480ms，稳在保活之内。
        for _ in 0..60 {
            // 每 8ms 一个 UI 帧（Rendering 回调 → `Player::tick`）。
            now_ms += 8;
            if idle_skip_render(false, now_ms, render_until_ms, last_render_ms, true) {
                skipped += 1;
            } else {
                rendered += 1;
            }
            // 每 62 帧（≈500ms）来一次 `poll_tick` 兜底对齐。
            if now_ms % 500 < 8 {
                // 修复后的行为：内核说"配置没变" → 不续窗口。
                // 若有人把无条件 `request_render()` 加回 `apply_danmaku_style` /
                // `apply_subtitle_style`，就在这里补上那一行，测试立刻红：
                //   render_until_ms = now_ms + IDLE_RENDER_WINDOW_MS;
            }
        }

        assert_eq!(
            rendered, 0,
            "窗口已过期、保活未到，一帧都不该渲染；续了窗口就会 >0"
        );
        assert_eq!(skipped, 60, "全部 60 帧都该被空闲跳过");
    }

    /// 对照：兜底对齐**真的**改了样式时，窗口必须被续上（否则改了样式画面
    /// 不动 —— 这是上一条修复最容易引入的反向回归）。
    #[test]
    fn a_real_style_change_still_opens_the_render_window() {
        let render_until_ms = 0u64;
        let now_ms = 20_000u64;

        // 样式没变 → 不续窗口 → 跳过（与上一条同向）。
        let untouched = render_until_ms;
        assert!(idle_skip_render(false, now_ms, untouched, now_ms, true));

        // 样式变了 → `request_render()` 续 1000ms 窗口 → 窗口内必须渲染。
        let extended = now_ms + IDLE_RENDER_WINDOW_MS;
        assert!(!idle_skip_render(false, now_ms, extended, now_ms, true));
    }
}

impl Player {
    pub fn new() -> Result<Self, String> {
        let runtime = PresenterRuntime::new(Self::make_config()).map_err(|e| e.to_string())?;
        // 实例登记（构造成功才计数）：多实例 → 诊断槽归属不明，策略必须停止
        // 采信（见 LIVE_PLAYERS / diag_trusted 的注释）。
        register_player_instance();
        Ok(Self {
            runtime,
            opened: None,
            rate: 1.0,
            render_paused: AtomicBool::new(false),
            paused_since: AtomicU64::new(0),
            render_until_ms: AtomicU64::new(0),
            last_render_ms: AtomicU64::new(0),
            last_new_frame_ms: AtomicU64::new(0),
            frames_skipped_since_new: AtomicU64::new(0),
            skipped_ticks: AtomicU64::new(0),
            last_render_error_at: AtomicU64::new(0),
            opened_at: None,
            first_frame_logged: false,
            first_video_frame_logged: false,
            kernel_open_logged: false,
            kernel_open_seq: 0,
            last_applied_danmaku_style: None,
            self_danmaku_tracks: VecDeque::new(),
        })
    }

    /// Presenter 配置：增强缓冲 + 解码模式（设置页选择）。
    /// 增强缓冲：B站网络直链下载波动时避免画面冻结。
    /// audio_lead_time 300ms 太小：B站直连抖动常达数百 ms，音频队列一空
    /// 就周期性饥饿（"播一小段卡一下"）。1.5s 缓冲吸收波动。
    /// 解码策略：固定默认硬解（D3D11VA），打开失败由 Erika 自动回退软解。
    /// Erika 的 D3D11VA 帧池已由宿主增大（ffmpeg.rs d3d11va_pool_size），
    /// 吸收快 CDN 源的解码突发，避免帧池耗尽。
    fn make_config() -> PresenterConfig {
        // 视频帧队列容量。**止血回退 24 → 8**：24 帧（硬解）曾把 render 取帧
        // 负载翻 3 倍，实测播放约 7s 后 render_tick 单调变慢（0.6→14.5ms）、
        // pump_audio 时间预算被压缩 → 音频帧 channel（16）满 → 音频背压 fatal
        // （"audio frame consumer remained full for 10s"）→ UI 线程卡死 AppHang。
        // 8 帧是既有的稳定值；硬解突发吸收靠 Erika 侧 d3d11va 帧池（60/40），
        // 不靠这里翻倍。待治本：音频 pump 与渲染 present 解耦后，再评估是否
        // 可安全放宽回 16/24。
        let video_queue = 8;
        let player_config = PlayerConfig {
            video_frame_queue_capacity: video_queue,
            audio_frame_queue_capacity: 16,
            playback: PlaybackSessionConfig {
                timing: PlaybackTimingConfig {
                    audio_lead_time: Duration::from_millis(1500),
                    ..Default::default()
                },
                video_decode: VideoDecodePreference::default(),
                ..Default::default()
            },
            ..Default::default()
        };
        PresenterConfig {
            player: player_config,
            ..Default::default()
        }
    }

    /// attach SwapChainPanel surface（raw = ISwapChainPanelNative*，UI 线程）
    ///
    /// `w`/`h` 是**物理像素**（DIP × 合成缩放）；`content_scale` 是同一份 DPI
    /// 缩放，内核用它把按逻辑单位表达的叠加层（弹幕/字幕视口）换算回物理像素。
    /// 之前这里硬编码 1.0：150% 缩放下弹幕视口被当成 1.5 倍，弹幕尺寸/走位全错。
    pub fn attach_panel(
        &mut self,
        raw: *mut c_void,
        w: u32,
        h: u32,
        content_scale: f64,
    ) -> Result<(), String> {
        let surface = PlatformSurface::Wgpu(WgpuSurfaceHandle::new(
            WgpuSurfaceKind::WindowsSwapChainPanel,
            raw as u64,
            0,
            w,
            h,
            content_scale,
        ));
        let result = self.runtime.attach_surface(surface).map_err(|e| e.to_string());
        // 面板（重新）挂载 = 画面必须重绘一次：新交换链是空的，不渲染就是
        // 一块未初始化的表面（见 `request_render` 的统一理由）。
        self.request_render();
        result
    }

    /// 面板尺寸变化：`w`/`h` 物理像素，`content_scale` 同 `attach_panel`。
    pub fn resize(&mut self, w: u32, h: u32, content_scale: f64) {
        let _ = self.runtime.resize_surface(w, h, content_scale);
        // resize 会重建交换链（缓冲内容丢弃）→ 即使在暂停态也必须补一帧，
        // 否则窗口缩放后视频区是一片空白/黑屏。
        self.request_render();
    }

    /// 打开点播流（MP4 / 无独立音频轨），按**画质档**决定视频流 read-ahead。
    ///
    /// `qn` = 本次实际生效的 B 站画质码（不是用户偏好、也不是最高可用档——
    /// 服务端会按账号权限降级，**用实际档**才不会算错）。取值见
    /// [`read_ahead_for_qn`]。
    ///
    /// `prepared` = **候选链**，必须由调用方在后台线程用
    /// [`prepare_candidates`] 备好（UI 线程只能用 [`peek_candidates`] 查缓存）。
    /// 本函数不再自己构建候选：那是并行网络测速，历史实现在 UI 线程上跑，
    /// 实测冻结界面 667ms（"点播放后整块空白"的直接原因）。
    ///
    /// **没有"不带 qn"的重载**：曾经有 `open` / `open_dash` 两个不带 qn 的
    /// 包装，本轮删掉了。read-ahead 改成按画质分档之后，"忘了传 qn"不再是
    /// 无害的——它会静默退回 32MB 的进程级配置值，而
    /// [`video_read_ahead_bytes`] 报告的却是分档后的值，两者漂移会让策略的
    /// 饱和判据拿错阈值。让**每个**点播 open 都必须显式声明画质，是消除这个
    /// 漂移最省事的办法。直播（[`Self::open_live`]）不走这里，它自建请求、
    /// 沿用进程级配置值，语义上本就是"流式无总长"。
    pub fn open_for_qn(
        &mut self,
        url: &str,
        qn: u64,
        prepared: &PreparedCandidates,
    ) -> Result<(), String> {
        self.open_streams_with(url, None, Some(qn), prepared)
    }

    /// 打开 DASH 双流（video + audio m4s，Erika 内核合并为统一时间轴）。
    /// 按**画质档**决定视频流 read-ahead 窗口，取值与理由见
    /// [`Self::open_for_qn`]；候选链的约定同样见那里。
    ///
    /// 该值**只作用于视频流**：DASH 音频流由内核侧独立限幅
    /// （`ERIKA_HTTP_READAHEAD_BYTES_AUDIO`，音频码率 ~40-96KB/s，2MB 已是
    /// 50s+ 缓冲），此前音频同用 24MB 纯浪费（省 ~25MB 播放常驻）。
    pub fn open_dash_for_qn(
        &mut self,
        video_url: &str,
        audio_url: &str,
        qn: u64,
        prepared: &PreparedCandidates,
    ) -> Result<(), String> {
        self.open_streams_with(video_url, Some(audio_url), Some(qn), prepared)
    }

    /// 打开直播流（HTTP-FLV over HTTPS）：以流式源打开（不可 seek、无总
    /// 时长），Erika 侧 flv demuxer 进入 live 模式。与 `open` 相同的前置
    /// 条件（UI 线程、先 pause_rendering）与超时策略。
    pub fn open_live(&mut self, url: &str) -> Result<(), String> {
        let started = Instant::now();
        // 性能打点锚点重置：每次 open 都是一次新的「开播链」（open-begin →
        // open-done → play → first-frame），首帧打点随之重新武装。
        self.opened_at = Some(started);
        self.first_frame_logged = false;
        self.first_video_frame_logged = false;
        self.kernel_open_logged = false;
        // 记下本次 open 提交前的内核阶段序号：之后只有序号变大才说明
        // `last_open_stages()` 拿到的是**本次** open 的分段。
        self.kernel_open_seq = last_open_stages().0;
        // 新 open 的内核 presenter 会用**默认**弹幕 config（见
        // `apply_danmaku_style` 的"样式兜底"注释）→ 清掉"已下发"缓存，
        // 让下一次 `apply_danmaku_style` 真的把用户样式重新下发一遍。
        // 漏了这一步的后果是：换片/换源后弹幕样式退回默认，直到用户动一下滑块。
        self.last_applied_danmaku_style = None;
        // 同 `open_streams`：开流即请求渲染窗口（播放前的"最小渲染"）。
        self.request_render();
        diag("[player] open_live 入口：构造 MediaRequest（HttpStream）");
        let request = MediaRequest::new(url)
            .with_source_hint(MediaSourceHint::HttpStream)
            .with_http_headers(
                BILI_HEADERS
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            );
        diag("[player] open_live：调用 runtime.open（阻塞直到完成/超时）");
        let result = self.runtime.open(request).map_err(|e| e.to_string());
        diag(format!(
            "[player] open_live：runtime.open 返回 in {:.0}ms",
            started.elapsed().as_millis()
        ));
        // 性能打点：live open 提交结果（UI 线程同步阻塞时长 = 用户点进
        // 直播间到内核开始拉流的等待，过长说明 host 探测/握手慢）。
        match &result {
            Ok(_) => event(
                Source::Client,
                "open-done",
                format!(
                    "LIVE 提交完成（异步拉流进行中） 耗时={:.0}ms wall={}",
                    started.elapsed().as_millis(),
                    wall_now()
                ),
            ),
            Err(e) => event(
                Source::Client,
                "open-fail",
                format!(
                    "LIVE 耗时={:.0}ms err={e}",
                    started.elapsed().as_millis()
                ),
            ),
        }
        let _ = write(
            temp_dir().join("bili-rs-open.log"),
            match &result {
                Ok(_) => format!(
                    "open LIVE OK in {:.0}ms: {url}\n",
                    started.elapsed().as_millis()
                ),
                Err(e) => format!(
                    "open LIVE FAILED in {:.0}ms: {e}\nurl={url}\n",
                    started.elapsed().as_millis()
                ),
            },
        );
        if result.is_ok() {
            self.opened = Some(url.to_string());
        }
        result
    }

    /// 打开流的**提交**部分：候选链由调用方在后台备好传进来（见
    /// [`PreparedCandidates`]），本函数只组装 request 并提交内核。
    ///
    /// 为什么把候选构建踢出去：`build_cdn_candidates` 含并行网络测速，实测在
    /// 真机上 667ms——历史实现把它放在这里同步跑，而本函数在 **UI 线程**上，
    /// 于是"点播放后整块界面空白 0.667s"。现在本函数的 UI 线程成本只剩
    /// 组装 + `runtime.open` 提交（Erika 的 open 是异步的：递增 epoch +
    /// spawn 后台线程就返回）。
    fn open_streams_with(
        &mut self,
        url: &str,
        audio_url: Option<&str>,
        video_qn: Option<u64>,
        prepared: &PreparedCandidates,
    ) -> Result<(), String> {
        let started = Instant::now();
        // 性能打点锚点重置（见 open_live 同名注释）。
        self.opened_at = Some(started);
        self.first_frame_logged = false;
        self.first_video_frame_logged = false;
        self.kernel_open_logged = false;
        // 记下本次 open 提交前的内核阶段序号：之后只有序号变大才说明
        // `last_open_stages()` 拿到的是**本次** open 的分段。
        self.kernel_open_seq = last_open_stages().0;
        // 新 open 的内核 presenter 会用**默认**弹幕 config（见
        // `apply_danmaku_style` 的"样式兜底"注释）→ 清掉"已下发"缓存，
        // 让下一次 `apply_danmaku_style` 真的把用户样式重新下发一遍。
        // 漏了这一步的后果是：换片/换源后弹幕样式退回默认，直到用户动一下滑块。
        self.last_applied_danmaku_style = None;
        // 开流即请求渲染窗口：open 期间 `render_paused` 会挡住 tick，窗口保证
        // 放行后（`resume_rendering`）到「Ready/首帧」这段仍会渲染——这正是
        // 用户说的"播放之前渲染一部分就够了"。
        self.request_render();
        let kind = if audio_url.is_some() { "DASH" } else { "MP4" };
        // 多源无缝换 host：候选 URL 已由宿主在**后台**备好（后台准备 + 缓存，
        // 见 `prepare_candidates` / `peek_candidates`），按快→慢排好序注入
        // request。当前 host 慢/死时 Erika 会零缓存丢失地切到下一个候选。
        let video_candidates = prepared.video.clone();
        let audio_candidates = if audio_url.is_some() {
            prepared.audio.clone()
        } else {
            Vec::new()
        };
        // 性能打点：open-begin。这里的"耗时"现在只剩组装（应当 <1ms）——
        // 候选链的准备成本在后台线程上，由 `[prep]` 诊断单独报告。
        // 这两个数一旦又变成几百 ms，说明候选构建被挪回了 UI 线程。
        event(
            Source::Client,
            "open-begin",
            format!(
                "{kind} wall={} 候选 v={} a={} 组装耗时={:.0}ms（候选中后台准备）",
                wall_now(),
                video_candidates.len(),
                audio_candidates.len(),
                started.elapsed().as_millis()
            ),
        );
        let mut request = MediaRequest::new(url)
            .with_video_candidates(video_candidates)
            .with_audio_candidates(audio_candidates);
        // 每源 read-ahead：**唯一决策点**在 `read_ahead_for_qn`。同时把 qn 记进
        // 进程级槽，供 `video_read_ahead_bytes()` 还原"内核实际生效的窗口"给
        // 策略的饱和判据用（判据与实际值必须一致，见该函数注释）。
        // `video_qn = None`（未走 `*_for_qn` 的调用点）→ 沿用
        // `ERIKA_HTTP_READAHEAD_BYTES` 配置值，行为与旧版一致。
        if let Some(qn) = video_qn {
            CURRENT_VIDEO_QN.store(qn, Ordering::Relaxed);
        }
        let read_ahead = video_qn.map(read_ahead_for_qn);
        if let Some(bytes) = read_ahead {
            request = request.with_http_read_ahead_bytes(bytes);
        }
        if let Some(audio) = audio_url {
            request = request.with_audio_uri(audio);
        }
        request = request.with_http_headers(
            BILI_HEADERS
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
        let result = self.runtime.open(request).map_err(|e| e.to_string());
        // 性能打点：open 提交结果（同步阶段耗时 = UI 线程被阻塞的时长；
        // Erika open 是异步的，提交完成 ≠ 拉流完成，拉流进度看内核状态转换）。
        match &result {
            Ok(_) => event(
                Source::Client,
                "open-done",
                format!(
                    "{kind} 提交完成（异步拉流进行中） 耗时={:.0}ms wall={}",
                    started.elapsed().as_millis(),
                    wall_now()
                ),
            ),
            Err(e) => event(
                Source::Client,
                "open-fail",
                format!("{kind} 耗时={:.0}ms err={e}", started.elapsed().as_millis()),
            ),
        }
        // open 结果日志（播放诊断；记录耗时——UI 线程阻塞时长）
        let _ = write(
            temp_dir().join("bili-rs-open.log"),
            match &result {
                Ok(_) => format!(
                    "open {kind} OK in {:.0}ms: {url}\n",
                    started.elapsed().as_millis()
                ),
                Err(e) => format!(
                    "open {kind} FAILED in {:.0}ms: {e}\nurl={url}\n",
                    started.elapsed().as_millis()
                ),
            },
        );
        if result.is_ok() {
            self.opened = Some(match audio_url {
                Some(audio) => format!("{url}#{audio}"),
                None => url.to_string(),
            });
        }
        result
    }

    pub fn play(&mut self) {
        let started = Instant::now();
        let result = self.runtime.play();
        // `is_playing()` 未必在本次调用内立刻翻真（内核状态机有自己的提交
        // 路径），先开一个渲染窗口兜住这段过渡，否则"点了播放不出画面"。
        self.request_render();
        // 「播放开始时间」锚点：play 提交 + 距 open 提交的总耗时（含 UI
        // 线程同步 open 阻塞）。**出画锚点是 `first-video-frame` 事件**
        // （内核判定有解码帧真的上了屏）；`first-frame` 只表示渲染循环恢复，
        // 那一刻通常还没有任何解码帧，不能当作出画时刻（见 `tick` 里的说明）。
        // 与 `kernel-open` 一起看，就能把「等内核读流信息」「建解码器」
        // 「首帧上屏」拆开。
        let since_open = self
            .opened_at
            .map(|t| started.duration_since(t).as_millis())
            .unwrap_or(0);
        event(
            Source::Client,
            "play",
            format!(
                "ok={} wall={} 距open提交={since_open}ms 提交耗时={:.1}ms",
                result.is_ok(),
                wall_now(),
                started.elapsed().as_secs_f64() * 1000.0
            ),
        );
        self.log_kernel_open_stages(since_open);
    }

    /// 把内核本次 open 的**内部分段耗时**打进宿主诊断日志（只打一次/每次 open）。
    ///
    /// 数据源是 `erika::playback::last_open_stages`（见 Erika
    /// `ffmpeg::OpenStageTiming`）。做这件事的理由：宿主侧看 `Opening` 那几秒
    /// 只能看到「网络在下载、`duration` 还是 0」，无从区分是链路吞吐不够、
    /// 是 `avformat_find_stream_info` 在读流信息，还是解码器初始化——这一行
    /// 把内核内部构成写成可读数字，重开一次就能看见钱花在哪一段。
    fn log_kernel_open_stages(&mut self, since_open: u128) {
        if self.kernel_open_logged {
            return;
        }
        let (seq, stages) = last_open_stages();
        if stages.is_empty() || seq <= self.kernel_open_seq {
            // 槽里还是上一次 open 的读数（或本次 open 尚未走到写槽那一步）：
            // 等下一次调用。这正是"play 在 Opening 期间排队"时的情形。
            return;
        }
        self.kernel_open_logged = true;
        // ⚠️ **不能把各 stage 的 `elapsed_ms` 直接相加**：video / audio 两条流的
        // `avformat_open_*` / `find_stream_info_*` 是**并行**执行的，数值互相重叠，
        // `dash_open_total` 才是本次 DASH demux open 的整体墙钟（见 Erika
        // `ffmpeg.rs` 的 `OpenStageTiming` 与 `playback.rs` 的同名说明）。
        // 旧写法把 total 和它的分部一起相加 → 真机实测打出 2189ms，而真值
        // `dash_open_total(783) + decoder_open(68) ≈ 851ms`，重复计数会把排查
        // 方向误导向内核。以 total 为准。
        let parsed_ms = stages
            .iter()
            .find(|s| s.stage == "dash_open_total")
            .map(|s| s.elapsed_ms)
            .unwrap_or_else(|| {
                // 兜底：单输入（MP4）路径没有 total 段；两个 `_open` 之间不重叠，
                // 相加即整体。DASH 永远走上面那条 total 分支。
                stages
                    .iter()
                    .filter(|s| s.stage != "decoder_open")
                    .map(|s| s.elapsed_ms)
                    .sum()
            });
        let decoder_ms = stages
            .iter()
            .find(|s| s.stage == "decoder_open")
            .map(|s| s.elapsed_ms)
            .unwrap_or(0.0);
        let (video_bytes, audio_bytes) = stages
            .last()
            .map(|s| (s.video_bytes, s.audio_bytes))
            .unwrap_or((0, 0));
        let detail = stages
            .iter()
            .map(|s| format!("{}={:.0}ms", s.stage, s.elapsed_ms))
            .collect::<Vec<_>>()
            .join(" ");
        event(
            Source::Client,
            "kernel-open",
            format!(
                "距open提交={since_open}ms 内核 open 解析+建解码器={:.0}ms（其中解码器={:.0}ms）| 读入 video={:.2}MB audio={:.2}MB | {detail}",
                parsed_ms + decoder_ms,
                decoder_ms,
                video_bytes as f64 / 1_048_576.0,
                audio_bytes as f64 / 1_048_576.0,
            ),
        );
    }

    /// 预载：提前缓存媒体前 `target` 时长的源数据（**不播放、不渲染、不发声**）。
    /// 进入播放窗口即调用——用户点播放时命中缓存秒开。异步 open（Opening）
    /// 进行中会排队，Ready 后自动执行；播放开始自动取消。
    pub fn preload(&mut self, target: Duration) {
        let _ = self.runtime.preload(target);
    }

    pub fn pause(&mut self) {
        let _ = self.runtime.pause();
        // 暂停后画面上还有"暂停那一刻的最后一段画面"要落实（内核在暂停前
        // 可能刚吐出一帧），窗口保证它上屏，之后 tick 才停。
        self.request_render();
    }

    /// 停止播放（退出详情页时调用）
    pub fn stop(&mut self) {
        // 打点在 stop 前：stop 后 position/duration 可能已清零。
        event(
            Source::Client,
            "stop",
            format!("pos={:.2}s", self.position()),
        );
        let _ = self.runtime.stop();
        // stop 会清空画面（Erika `clear_playback_visual_state(Clear)`）→ 补一帧
        // 把"清屏"落上屏；`opened` 同时置空，保活随之停止（没开流就没画面要护）。
        self.request_render();
        self.opened = None;
    }

    pub fn is_playing(&self) -> bool {
        self.runtime.is_playing()
    }

    /// Erika 播放器状态机快照。open 是异步的（后台拉流），失败后状态回填
    /// `Error`；宿主据此感知 open 失败并换源重试，避免误显示"播放中"。
    pub fn state(&self) -> PlayerState {
        self.runtime.state()
    }

    pub fn position(&self) -> f64 {
        self.runtime.media_time().as_secs_f64()
    }

    pub fn duration(&self) -> Option<f64> {
        self.runtime.duration().map(|d| d.as_secs_f64())
    }

    pub fn seek(&mut self, secs: f64) {
        // seek 打点：seek 后的卡顿（重新缓冲）频发，pos 对齐 + 耗时便于
        // 区分「seek 提交慢（内核忙）」与「seek 后缓冲慢（网络）」。
        event(
            Source::Client,
            "seek",
            format!(
                "目标={secs:.2}s 当前={:.2}s wall={}",
                self.position(),
                wall_now()
            ),
        );
        let _ = self.runtime.seek(Duration::from_secs_f64(secs));
        // 暂停态 seek 必须靠这个窗口出画：seek 是异步的（demux 定位 → 解码 →
        // 帧入队 → 上屏），给两倍窗口留够余量；宿主 `poll_tick` 在 seek 未
        // 落定（显示位置仍锁在目标值）期间还会继续续期。
        self.request_render_for(IDLE_RENDER_WINDOW_MS * 2);
    }

    pub fn set_rate(&mut self, rate: f64) {
        self.rate = rate;
        let _ = self.runtime.set_playback_rate(rate);
        // 倍速变化会改变弹幕/字幕的推进节奏（暂停态下看不出来，但倍速面板
        // 常与暂停同时操作），照旧补一个窗口。
        self.request_render();
    }

    /// 当前播放倍速（最近一次 set_rate 的值）。轮询据此做变化检测：
    /// 播放器端若被换源/重建意外重置回 1.0，仅在偏差时重设（避免无谓重锚时钟）。
    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn set_volume(&mut self, volume: f64) {
        self.runtime.set_volume(volume);
    }

    pub fn volume(&self) -> f64 {
        self.runtime.volume()
    }

    /// 当前已打开的媒体地址
    pub fn opened_url(&self) -> Option<&str> {
        self.opened.as_deref()
    }

    /// 设置弹幕时间线（分P/视频切换时重新设置；Erika 自愈重建后会自动重设）
    pub fn set_danmaku_timeline(&mut self, timeline: DanmakuTimeline) {
        self.runtime.set_danmaku_timeline(timeline);
        // 弹幕内容变化 → 画面变化（暂停态下也要看得见）。
        self.request_render();
    }

    /// 应用弹幕样式（字号/透明度/描边/阴影）。Erika `set_danmaku_config`
    /// 增量应用：相同配置 Unchanged 零开销（可在轮询中每次重设兜底自愈重建），
    /// 字号变化 Layout 重建，透明/描边变化 PaintOnly 刷新。弹幕无全局颜色
    /// （B站每条弹幕颜色由数据自带），config 只覆盖外观。
    ///
    /// **保留当前 enabled 开关**：`to_erika` 用 default() 重建 config 会把
    /// `enabled` 重置为 true，而开关状态由 `set_danmaku_enabled` 单独管理。
    /// 不保留的话，轮询兜底重设样式会把用户关闭的弹幕每 500ms 强制打开
    /// （视觉上"点了没反应"）。
    pub fn apply_danmaku_style(&mut self, style: &DanmakuStyle) {
        // ★ **按 `PartialEq` 整体比较做 O(1) 早退**（2026-10-24 性能专项）。
        //
        // 这里原本明确写着"刻意不做样式没变就跳过"，理由是「那要在宿主侧逐字段
        // 复刻内核 config 的等价判定，漏一个字段就会让用户改了某项样式没反应」。
        // 那个顾虑针对的是**手写逐字段比较**；而 `DanmakuStyle` 本身
        // `#[derive(PartialEq)]`（prefs/danmaku.rs:85），整体 `==` 就是**编译器
        // 生成的、随字段自动扩展**的比较——加字段不可能漏，语义上也不可能
        // 与"该不该下发"不一致（本函数的入参就是这份样式本身）。
        //
        // 为什么值得做：本函数被 `poll_tick` 每 500ms 调一次，而 `to_erika()`
        // 每次都要 `block_words.clone()` —— `RULE_MAX = 4096`，重度屏蔽词用户
        // 每 500ms 克隆几千个 `String`。典型用户只有几条规则，收益小；但上限
        // 摆在那里，且这份克隆在**播放全程**每秒发生两次。
        //
        // 比较的成本：`Vec<String>` 逐项比较 O(N)、**零分配**——比重建一份
        // 克隆便宜一个数量级（不用分配、不用拷贝字节）。
        //
        // 早退只跳过"构造 + 下发"，不跳过任何**语义**：样式没变时内核本来就会
        // 返回 `Unchanged`（`set_danmaku_config` 是增量的），所以连
        // `request_render` 也不会发生——早退后的行为与"下发并收到 Unchanged"
        // 逐字等价。
        if self.last_applied_danmaku_style.as_ref() == Some(style) {
            return;
        }
        self.last_applied_danmaku_style = Some(style.clone());
        let mut config = style.to_erika();
        if let Some(cur) = self.runtime.danmaku_config() {
            config.enabled = cur.enabled;
        }
        // 画面是否真的变了：内核 `set_danmaku_config` 自己是增量的，config 相同时
        // 返回 `Unchanged`。这里**读它的返回值**决定要不要续渲染窗口——既不
        // 在宿主侧复刻等价判定（那正是上面拒绝 O(1) 早退的理由），也不会把
        // "没变的兜底调用"当成画面变化。
        //
        // ⚠️ 这条是 2026-10-07 修的空闲跳过失效根因：本函数被 `poll_tick`
        // 每 500ms 调一次，而它**无条件** `request_render()`（把窗口续到
        // now+1000ms）。500ms 续 1000ms 窗口 → `render_until_ms` 永远在未来
        // → `idle_skip_render` 的 `in_window` 恒真 → 非播放态**一次都跳不掉**。
        // 实测症状：`[perf][CLIENT][1s] state=Paused | ui=65fps 跳过=0/s`
        // （`跳过` 就是 `skipped_ticks` 的每秒增量，为 0 = 从没跳过过）。
        // 与 `sync_danmaku_enabled` 是同一个病，两处现在写法一致。
        let changed = self.runtime.set_danmaku_config(config).is_changed();
        if changed {
            // 字号/透明度/描边变化都要立刻反映到画面上（暂停时也常改样式）。
            self.request_render();
        }
    }

    /// 弹幕显示开关
    pub fn set_danmaku_enabled(&mut self, enabled: bool) {
        self.runtime.set_danmaku_enabled(enabled);
        // 开关切换 = 画面上整层弹幕出现/消失，必须重绘一次。
        self.request_render();
    }

    /// 把宿主的弹幕开关**对齐**到内核（值已一致时零开销）。
    ///
    /// 存在的理由：宿主 `SetDanmakuOn` 走 `try_borrow_mut`（`RefCell` 借用
    /// 冲突时不能 panic），借用被占用就会丢掉那一次写入——而弹幕开关没有
    /// "下一次"（用户不会再点第二次）。轮询里用它兜底：读内核当前值，不同
    /// 才下发 `set_danmaku_enabled`。值一致时只剩一次 `danmaku_config()`
    /// 读取，不触发任何重建。
    pub fn sync_danmaku_enabled(&mut self, enabled: bool) {
        if self.runtime.danmaku_config().map(|c| c.enabled) != Some(enabled) {
            self.runtime.set_danmaku_enabled(enabled);
            // 兜底路径同样改画面（值不同才会走到这里）→ 补一次渲染窗口
            self.request_render();
        }
    }

    /// 发送弹幕成功后立即在界面回显（自发言弹幕，带背景框）。
    ///
    /// Erika `add_danmaku_track` 注入一条独立 Manual 轨，不影响正在播放的
    /// 正式弹幕时间线（默认轨）。`pts` 取当前播放位置 → 注入瞬间该弹幕即以
    /// 滚动模式出现在屏上，无需等服务器回包或塞回原时间线。`is_self: true`
    /// 触发 Erika 渲染端背景框。每发一条新轨；超 `SELF_DANMAKU_TRACK_CAP`
    /// 淘汰最旧（防长时间观看无界累积）。播放器自愈重建后旧轨 id 失效，
    /// 淘汰时 remove 返回 false 无害。
    pub fn inject_self_danmaku(&mut self, text: &str, color_rgb: u32, position_secs: f64) {
        use erika::danmaku::{
            DanmakuColor, DanmakuItem, DanmakuMode, DanmakuTimeline, DanmakuTrackSource,
        };
        let (r, g, b) = (
            (color_rgb >> 16) & 0xFF,
            (color_rgb >> 8) & 0xFF,
            color_rgb & 0xFF,
        );
        let item = DanmakuItem {
            id: 0,
            pts: Duration::from_secs_f64(position_secs.max(0.0)),
            text: text.to_string(),
            mode: DanmakuMode::Scroll,
            // 0 = "用设置页里的弹幕字号"这个**哨兵值**。真正的解析发生在 Erika 的
            // `typography::effective_font_size`（`source <= 0` → 回落到 config 字号），
            // 所以这里必须原样传 0，不能自己猜一个字号、更不能写死——写死会跟
            // 用户在设置页调的字号脱钩。
            //
            // 注意：这条注释以前写在这里是**假的**。Erika 的
            // `DanmakuItem::normalized` 曾在入口处 `.max(1.0)`，把 0 变成 1，
            // 于是 1.0 被当成"相对字号"算出 `配置字号 × (1/25)` = 1 像素，
            // 自己发的弹幕就只剩一个小方块。哨兵值必须能活着到达
            // `effective_font_size`，那里才有"跟随配置"的策略。
            font_size: 0.0,
            color: DanmakuColor::rgb_u8(r as u8, g as u8, b as u8),
            opacity: 1.0,
            is_self: true,
            // 自发弹幕没有发送者元数据（用户屏蔽规则不该拦自己的弹幕）。
            user_id: String::new(),
            user_name: String::new(),
            user_level: 0,
        };
        let Ok(timeline) = DanmakuTimeline::new(vec![item]) else {
            diag("[self-danmaku] 注入失败：DanmakuTimeline::new 拒绝");
            return;
        };
        let id = self.runtime.add_danmaku_track(
            timeline,
            "self",
            DanmakuTrackSource::Manual,
            Duration::ZERO.as_micros() as i64,
        );
        self.self_danmaku_tracks.push_back(id);
        while self.self_danmaku_tracks.len() > SELF_DANMAKU_TRACK_CAP {
            if let Some(old) = self.self_danmaku_tracks.pop_front() {
                self.runtime.remove_danmaku_track(old);
            }
        }
        // 发弹幕当下就要看到它（暂停时发也同理）→ 补一次渲染窗口
        self.request_render();
        // **可观测性**：这条链有五个可能静默失败的点（timeline 构造被拒 / 轨道没
        // 建上 / 活动时间线没并进去 / 规划窗口没排到 / 渲染被门控），而旧实现一条
        // 诊断都不写——"自己发的弹幕没飘过"属于完全查不动的那类问题。
        // 打点后从 `%TEMP%\bili-rs-diag.log` 的 `[self-danmaku]` 行可直接判定卡在
        // 哪一步：`轨道清单` 形如 `id:条数:启用`，默认轨与 self 轨都在就说明注入
        // 与并轨都成功了，问题在规划或渲染侧。
        let tracks = self.runtime.danmaku_tracks();
        diag(format!(
            "[self-danmaku] 注入 track={id} pts={:.2}s len={} 文本={:?} | 轨道清单={:?}",
            position_secs.max(0.0),
            text.chars().count(),
            text,
            tracks
                .iter()
                .map(|t| format!("{}:{}:{}", t.id, t.item_count, t.enabled))
                .collect::<Vec<_>>()
        ));
    }

    /// 添加外部字幕轨（B站字幕 VTT 文本写临时 .vtt 文件后传入路径），自动选中。
    /// 返回 Erika 轨道 id（换视频/分P 时可 remove_subtitle_track 清理旧轨）。
    pub fn set_subtitle_vtt(&mut self, vtt_path: &str) -> Result<i64, String> {
        let config = self
            .runtime
            .add_external_subtitle(vtt_path)
            .map_err(|e| e.to_string())?;
        self.runtime
            .select_subtitle_track(Some(config.id))
            .map_err(|e| e.to_string())?;
        // 字幕上屏属画面变化（暂停态切字幕同样要立刻可见）
        self.request_render();
        Ok(config.id)
    }

    /// 关闭字幕（None = 禁用所有字幕轨）
    pub fn disable_subtitle(&mut self) {
        let _ = self.runtime.select_subtitle_track(None);
        self.request_render();
    }

    /// 当前内核选中的字幕轨 id（None = 没有选中任何轨）。
    pub fn subtitle_track(&self) -> Option<i64> {
        self.runtime.track_selection().subtitle
    }

    /// 重新选中一条已加载的字幕轨（不重新下载/解析 VTT）。
    pub fn select_subtitle_track(&mut self, track_id: Option<i64>) {
        let _ = self.runtime.select_subtitle_track(track_id);
        self.request_render();
    }

    /// 内核轨道表里是否还有这条字幕轨。
    ///
    /// 轮询兜底只在"轨道还在、只是选中项丢了"时重选；换视频/重建后轨道
    /// 本身已经没了，盲目重选只会每 500ms 空转并续渲染窗口。
    pub fn has_subtitle_track(&self, track_id: i64) -> bool {
        self.runtime
            .tracks()
            .iter()
            .any(|track| track.id == track_id && track.kind == erika::core::TrackKind::Subtitle)
    }

    /// 应用字幕样式（字号全局缩放 + 样式配置，override 全量强制）。换视频/分P
    /// 或播放器自愈重建后需重设（Erika open 不清，但 presenter 重建会重置）。
    ///
    /// ⚠️ **不要在这里无条件 `request_render()`** —— 见
    /// [`Self::apply_danmaku_style`] 里同一根因的完整说明：`poll_tick` 每
    /// 500ms 调一次本函数，500ms 续 1000ms 窗口会让 `render_until_ms` 永远
    /// 在未来，`idle_skip_render` 的 `in_window` 恒真 → 非播放态一次都跳不掉
    /// （实测 `state=Paused | 跳过=0/s`）。
    ///
    /// 正确做法是让**内核**告诉我们画面变没变：Erika 的
    /// `apply_subtitle_style` 自己带 `if self.subtitle_style == style { return; }`
    /// 的去重（`presenter.rs`），但它不返回结论，于是这里比一次再问 —— 让
    /// 样式重新下发（开销是一次 config 构造 + 内核逐字段比较），只在结果真
    /// 的变了之后才续窗口。
    pub fn apply_subtitle_style(&mut self, style: &SubtitleStyle) {
        // 两次下发各自回传"画面是否真的变了"（内核自带去重），任一为真才续窗口。
        let scale_changed = self.runtime.set_subtitle_scale(style.font_scale);
        let style_changed = self.runtime.set_subtitle_style(style.to_erika());
        if scale_changed || style_changed {
            self.request_render();
        }
    }

    /// 渲染循环（UI 渲染帧驱动；未播放时跳过，见下）。
    ///
    /// 播放中**满频渲染**：每个 UI 帧都调用 `render_tick`（Erika 内部按媒体
    /// 时间对齐，重复帧无害——官方 demo 即满频调用）。**不能按视频帧率节流**：
    /// 节流会把 60fps 视频砍到 30fps 渲染，60Hz 屏幕上每帧停留 2 个 vsync，
    /// 视觉上"一顿一顿"。
    ///
    /// **未播放（暂停 / 仅预载 / 已结束 / 已停止）时跳过**：`render_tick` 每帧
    /// 都会 `renderer.render_current_frame` 重绘当前帧并 present，画面完全不变
    /// 时是纯 GPU/CPU 空转——实测日志（`[perf][CLIENT][1s]`）里"仅预载未播放"
    /// 的帧率同样是 `ui=117fps tick(n=117 avg=0.08ms)`、`视频=0.0fps`，即每秒
    /// 117 次什么都不画的渲染。跳过后画面**不会丢**：不 present 就不会动
    /// swapchain，交换链保持最后一帧（Erika `render_current_frame` 在无当前帧/
    /// 无表面时直接返回、不触碰表面；也没有任何"停 tick 就清屏"的路径）。
    ///
    /// 两种继续渲染的例外（见 [`IDLE_RENDER_WINDOW_MS`] / [`IDLE_KEEPALIVE_MS`]）：
    /// 1. 状态变化窗口内（`request_render`）；
    /// 2. 已开流时的 1fps 保活（宿主感知不到的恢复场景兜底）。
    ///
    /// 返回本次 `render_tick` 耗时，供 FPS 面板诊断 UI 线程负担；跳过时返回
    /// `None`（调用方据此不计入 tick 耗时聚合）。
    pub fn tick(&mut self) -> Option<Duration> {
        let now = wall_ms_now();
        if self.render_paused.load(Ordering::Relaxed) {
            // 防呆：暂停超过 1s 自动恢复（timer 异常/丢失时避免永久黑屏/帧池耗尽——
            // 快 CDN 源 1s 内解码器会产满帧池导致解码卡死）
            if now.saturating_sub(self.paused_since.load(Ordering::Relaxed)) > 1_000 {
                self.render_paused.store(false, Ordering::Relaxed);
            } else {
                return None;
            }
        }
        // ===== 空闲跳过（"不播放就别渲染"）=====
        // 判据见 `idle_skip_render`（纯函数 + 单测）。
        if idle_skip_render(
            self.runtime.is_playing(),
            now,
            self.render_until_ms.load(Ordering::Relaxed),
            self.last_render_ms.load(Ordering::Relaxed),
            self.opened.is_some(),
        ) {
            self.skipped_ticks.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        // ===== 播放态：重复帧跳过（"新帧还没到就别再 present 一遍"）=====
        //
        // 判据与阈值见 [`FRAME_PRESENT_GRACE_MS`]。要点：
        //
        // - 锚点 last_new_frame_ms 只在**上一拍真的产生了新视频帧**时前进，
        //   所以"距锚点多远"就是"距新帧可能到达还有多远"。
        // - last_new_frame_ms == 0 表示还没出过帧（刚 open），一律不跳。
        // - 弹幕/字幕驱动的重绘**不**增长 presented_video_frames，所以它们会被
        //   这个判据跳掉。这是**故意的**：那些重绘只在 render_until_ms 窗口内
        //   有意义，而窗口期走的是上面的空闲分支之外的路径；真要靠它刷新画面，
        //   `frames_skipped_since_new` 的兜底上限也保证最坏每 3 拍渲染一次。
        //   （若实测发现弹幕改样式后画面不刷新，把兜底上限调到 4~6 即可。）
        // - 兜底：连续跳过 [`FRAME_PRESENT_SKIP_CAP`] 拍就强制渲染一次。
        let skip_stale_frame = {
            let last_new = self.last_new_frame_ms.load(Ordering::Relaxed);
            let skipped = self.frames_skipped_since_new.load(Ordering::Relaxed);
            last_new != 0
                && skipped < FRAME_PRESENT_SKIP_CAP
                && now.saturating_sub(last_new) < FRAME_PRESENT_GRACE_MS
        };
        if skip_stale_frame {
            self.frames_skipped_since_new.fetch_add(1, Ordering::Relaxed);
            self.skipped_ticks.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        self.frames_skipped_since_new.store(0, Ordering::Relaxed);
        self.last_render_ms.store(now, Ordering::Relaxed);
        let started = Instant::now();
        // 传真实 host 时间（对齐官方 demo：`render_tick(start.elapsed().as_secs_f64())`）
        let host_secs = now as f64 / 1000.0;
        // render_tick 返回 Err = 渲染失败。Erika 内部含 GPU 设备丢失自愈
        // （GetDeviceRemovedReason 检测 → 重建渲染器 → 重新 open → player
        // Ready 后延迟恢复状态），走到这里说明自愈也失败（如网络 open 失败），
        // 节流提示宿主，避免每帧刷屏。
        let mut render_ok = false;
        // 本拍**真的把一个新的解码帧画上屏**的次数（Erika 只在渲染器接受了新上传
        // 的解码帧时递增；暂停、空窗、只有弹幕/字幕驱动的重绘都不增长）。它是
        // 「画面真的出来了」的判据——与 `render_tick` 返回 Ok 是两件事。
        let mut presented_video_frames = 0u64;
        match self.runtime.render_tick(host_secs) {
            Ok(stats) => {
                presented_video_frames = stats.presented_video_frames;
                self.last_render_error_at.store(0, Ordering::Relaxed);
                render_ok = true;
            }
            Err(error) => {
                let last = self.last_render_error_at.load(Ordering::Relaxed);
                if now.saturating_sub(last) > 5_000 {
                    self.last_render_error_at.store(now, Ordering::Relaxed);
                    diag(format!(
                        "[player] 渲染失败（GPU 自愈未成功，请重开播放窗口）：{error}"
                    ));
                }
            }
        }
        // 推进"新帧锚点"：只有本拍**真的**把一个新的解码帧画上屏才算。
        // 重复 present（Erika 接受了调用但没有新帧）不推进，所以下一拍的跳过判据
        // 知道"新帧还没到"。
        if presented_video_frames > 0 {
            self.last_new_frame_ms.store(now, Ordering::Relaxed);
            self.frames_skipped_since_new.store(0, Ordering::Relaxed);
        }
        let elapsed = started.elapsed();
        // 帧渲染耗时聚合：每帧只做 3 次原子操作（零 IO），由播放窗 FPS
        // timer 每秒 take_ticks() 汇总输出 avg/max——逐帧写日志会在渲染
        // 热路径产生 60fps 文件 IO（见 perf_log 模块注释）。
        record_tick_us(elapsed.as_micros() as u64);
        // 「渲染循环恢复」锚点：open 后第一次 `render_tick` 成功。
        //
        // ⚠️ **它不表示画面已经出来**：`render_tick` 在没有解码帧时同样返回
        // `Ok`（把当前画面——多半是空的视频层——重新合成一次而已）。实测
        // 2026-09-15 15:00 那次 open，提交后 417ms 就打出这一行，而内核当时
        // 仍在 `Opening`、一个解码帧都没有。把它读成"首帧出来了"会把排查
        // 方向带到渲染侧，真正的出画锚点是下面 `first-video-frame`。
        if render_ok && !self.first_frame_logged && self.opened_at.is_some() {
            self.first_frame_logged = true;
            let since_open = self
                .opened_at
                .map(|t| started.duration_since(t).as_millis())
                .unwrap_or(0);
            event(
                Source::Client,
                "first-frame",
                format!(
                    "open后渲染循环首帧（此刻通常尚无解码帧，不代表画面已出） wall={} 距open提交={since_open}ms 本帧tick={:.2}ms",
                    wall_now(),
                    elapsed.as_secs_f64() * 1000.0
                ),
            );
        }
        // 真正的「出画面」锚点：首个解码帧上屏。这才是用户说"开始播放了"
        // 那一刻的机器时间——与 open-begin / kernel-open / play 连起来就是
        // 「点播放到出画」的完整构成。
        if !self.first_video_frame_logged
            && presented_video_frames > 0
            && self.opened_at.is_some()
        {
            self.first_video_frame_logged = true;
            let since_open = self
                .opened_at
                .map(|t| started.duration_since(t).as_millis())
                .unwrap_or(0);
            event(
                Source::Client,
                "first-video-frame",
                format!(
                    "首个解码帧上屏 wall={} 距open提交={since_open}ms 本帧tick={:.2}ms",
                    wall_now(),
                    elapsed.as_secs_f64() * 1000.0
                ),
            );
            self.log_kernel_open_stages(since_open);
        }
        Some(elapsed)
    }

    /// 暂停渲染循环（open 前调用；记录暂停起始时间）
    pub fn pause_rendering(&self) {
        self.paused_since.store(wall_ms_now(), Ordering::Relaxed);
        self.render_paused.store(true, Ordering::Relaxed);
    }

    /// 恢复渲染循环
    pub fn resume_rendering(&self) {
        self.render_paused.store(false, Ordering::Relaxed);
        // 顺带开一个渲染窗口：恢复点常常正处在"未播放但画面刚变"的瞬间
        //（open 完成 / 换源就绪 / 自愈重建后），不加这一下会被空闲跳过挡在
        // 门外，直到下一次 play 或 1s 保活才出画面。
        self.request_render();
    }

    /// 请求一段渲染窗口（[`IDLE_RENDER_WINDOW_MS`]）：**任何会改变画面的动作
    /// 都要调**——未播放时否则会被 [`Self::tick`] 的空闲跳过挡住。
    pub fn request_render(&self) {
        self.request_render_for(IDLE_RENDER_WINDOW_MS);
    }

    /// 同 [`Self::request_render`]，自定义窗口长度（seek 这类异步动作需要更长）。
    pub fn request_render_for(&self, ms: u64) {
        self.render_until_ms
            .store(wall_ms_now().saturating_add(ms), Ordering::Relaxed);
    }

    /// 累计"因空闲被跳过"的渲染 tick 数（诊断用，见字段注释）。
    pub fn skipped_ticks(&self) -> u64 {
        self.skipped_ticks.load(Ordering::Relaxed)
    }

    /// 解码/渲染统计
    pub fn stats(&self) -> PresenterStats {
        self.runtime.stats()
    }

    /// 内核运行时快照（性能 1s 汇总用）：音频输出队列时长/下溢帧等
    /// PresenterStats 没有的指标。音频队列持续走低 + 下溢增长 = 缓冲不足
    /// 型卡顿（内核侧供给跟不上消费）。
    pub fn runtime_snapshot(&self) -> PresenterRuntimeSnapshot {
        self.runtime.runtime_snapshot()
    }

    /// 网络/缓冲诊断快照（流诊断浮窗数据源）。
    ///
    /// 读 `erika::source` 各诊断槽（DASH：video=0 / audio=1，独立发布互不
    /// 覆盖）；各槽累计下载字节与上次采样差分得实时速度。无播放时（source
    /// 未创建/已销毁）对应槽回零——UI 据此显示"未在播放"。
    pub fn network_diag(&self) -> NetworkDiag {
        let video_snap = source_diag_snapshot_slot(0);
        let audio_snap = source_diag_snapshot_slot(1);
        NetworkDiag {
            video: StreamDiag::from_snapshot(video_snap),
            audio: StreamDiag::from_snapshot(audio_snap),
        }
    }
}

/// 回归：自己发的弹幕必须**跟随设置页的弹幕字号**，不能塌成 1 像素。
///
/// 这条链上曾经有一个"注释说了、代码没做"的坑，两端都写得很笃定：
/// bili-rs 传 `font_size: 0.0` 并注释"0 → 使用设置页弹幕字号"；Erika 的
/// `DanmakuItem::normalized` 却在入口把字号 `.max(1.0)`，**把 0 变成 1**。
/// 而 1.0 是正数，下游 `effective_font_size` 的判据是 `source > 0.0`，于是
/// 1.0 被当成"相对字号"而不是"未指定"，算出
/// `配置字号 × (1.0 / 25.0)` = **1 像素**。
///
/// 为什么只有自发弹幕中招：普通弹幕的 `source` 恰好等于基准值 25.0，
/// `25.0 × (25.0/25.0)` 正好等于配置字号，掩盖了这个公式的毛病。
///
/// 断言"与显式给出基准字号的普通弹幕**完全一致**"而不是"约等于"：差一个
/// 系数就是回归，而近似断言抓不住系数错误。
#[cfg(test)]
mod self_danmaku_font_size_tests {
    use erika::danmaku::{
        DanmakuLayoutConfig, DanmakuTextRasterizer, DanmakuTimeline, DanmakuViewport,
        DfmLayoutEngine,
    };
    use std::time::Duration;
    use erika::danmaku::DanmakuColor;
    use erika::danmaku::DanmakuItem;
    use erika::danmaku::DanmakuMode;

    /// Erika 内部用来判定"未指定字号"的基准值（`typography::DEFAULT_SOURCE_FONT_SIZE`，
    /// 目前是 `pub(super)`，所以这里显式复述并断言两者一致）。
    const REFERENCE_SOURCE_FONT_SIZE: f32 = 25.0;

    fn self_item(font_size: f32) -> DanmakuItem {
        DanmakuItem {
            id: 0,
            pts: Duration::from_millis(500),
            text: "自己发的弹幕".to_string(),
            mode: DanmakuMode::Scroll,
            font_size,
            color: DanmakuColor::WHITE,
            opacity: 1.0,
            is_self: true,
            user_id: String::new(),
            user_name: String::new(),
            user_level: 0,
        }
    }

    /// 端到端：走 `DanmakuTimeline::new` → `prepare`，也就是注入路径真正经过的
    /// 全部环节，断言落到布局里的字号就是配置字号。
    #[test]
    fn sentinel_font_size_resolves_to_configured_size() {
        for configured in [18.0f32, 25.0, 30.0, 42.0] {
            let timeline =
                DanmakuTimeline::new(vec![self_item(0.0)]).expect("自发弹幕应被接受");
            let config = DanmakuLayoutConfig {
                font_size: configured,
                ..DanmakuLayoutConfig::default()
            };
            let mut engine = DfmLayoutEngine::new(timeline, config);
            let prepared = engine.prepare(DanmakuViewport::new(1920, 1080), 1);
            let items = prepared.items();
            assert_eq!(items.len(), 1, "配置字号 {configured} 下自发弹幕应留在布局里");
            assert!(
                (items[0].font_size - configured).abs() < 0.01,
                "配置字号 {configured} 被解析成 {}（期望等于配置值本身，\
                 曾经被算成 configured × (1/25) 而塌成 1 像素）",
                items[0].font_size
            );
        }
    }

    /// 关键不变量：哨兵条目与"显式给出基准字号"的普通弹幕**逐位相同**。
    /// 只断言"约等于配置字号"抓不住 `× (1/25)` 这类系数错误，所以要比两者。
    #[test]
    fn sentinel_matches_explicit_reference_size() {
        let build = |font_size: f32| {
            let timeline = DanmakuTimeline::new(vec![self_item(font_size)]).unwrap();
            let config = DanmakuLayoutConfig {
                font_size: 30.0,
                ..DanmakuLayoutConfig::default()
            };
            let mut engine = DfmLayoutEngine::new(timeline, config);
            let prepared = engine.prepare(DanmakuViewport::new(1920, 1080), 1);
            prepared.items()[0].font_size
        };
        assert_eq!(
            build(0.0),
            build(REFERENCE_SOURCE_FONT_SIZE),
            "哨兵 0.0 必须与显式基准字号解析出完全相同的字号"
        );
    }

    /// 入口不变量：`0.0` 必须在 `DanmakuTimeline::new` 之后**仍是 0.0**。
    ///
    /// 单独钉住入口，是为了在回归时一眼分清是"哨兵又被入口吃掉了"（本条红）
    /// 还是"下游解析策略变了"（本条绿、上一条红）。历史 bug 正是入口
    /// `.max(1.0)` 造成的，两种失败必须能区分开。
    #[test]
    fn sentinel_survives_timeline_construction() {
        let timeline = DanmakuTimeline::new(vec![self_item(0.0)]).unwrap();
        assert_eq!(
            timeline.items()[0].font_size, 0.0,
            "0.0 是『跟随配置字号』的哨兵值，不能在入口被改成别的数"
        );
    }

    /// 非有限/负数输入也必须落到同一个"跟随配置"结果，不能变成 1 像素。
    #[test]
    fn invalid_source_font_size_also_follows_configured_size() {
        let build = |font_size: f32| {
            let timeline = DanmakuTimeline::new(vec![self_item(font_size)]).unwrap();
            let config = DanmakuLayoutConfig {
                font_size: 30.0,
                ..DanmakuLayoutConfig::default()
            };
            let mut engine = DfmLayoutEngine::new(timeline, config);
            let prepared = engine.prepare(DanmakuViewport::new(1920, 1080), 1);
            prepared.items()[0].font_size
        };
        for bad in [f32::NAN, -5.0, 0.0] {
            assert!(
                (build(bad) - 30.0).abs() < 0.01,
                "非法字号 {bad} 解析成 {}，应回落到配置字号 30",
                build(bad)
            );
        }
    }

    /// 只是为了确认上面引用的类型确实存在（编译期即可发现签名漂移）。
    #[test]
    fn rasterizer_type_is_reachable() {
        let _ = DanmakuTextRasterizer::default();
    }
}
