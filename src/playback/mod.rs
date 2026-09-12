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

pub mod policy;
pub mod url_ttl;

/// B站播放地址防盗链所需的请求头。
/// UA 必须用 Safari：B站 CDN 对 Chrome UA 限速（参考 PiliPlus，
/// 测速代码同款结论）——Chrome UA 播放会周期性饥饿（一顿一顿）。
const BILI_HEADERS: &[(&str, &str)] = &[
    ("Referer", "https://www.bilibili.com"),
    (
        "User-Agent",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.2 Safari/605.1.15",
    ),
];

/// 自发言弹幕 Manual 轨数量上限：单视频会话内发送超过后淘汰最旧轨，防无界累积。
const SELF_DANMAKU_TRACK_CAP: usize = 32;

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
    /// 渲染失败提示节流（ms）：Erika 自愈失败时 render_tick 持续报错，5s 一条
    last_render_error_at: AtomicU64,
    /// 本次 open 提交时刻（性能打点锚点）：open-begin/open-done/play/
    /// first-frame 四步链都以此计算耗时，量化「点播放到出画面」的构成。
    opened_at: Option<std::time::Instant>,
    /// 首帧渲染打点只发一次（open 后第一次 render_tick 成功）；换源/重开
    /// 时重置，保证每次开播链都有独立的 first-frame 锚点。
    first_frame_logged: bool,
    /// 自发言弹幕注入的 Manual 轨 id 队列（按发送顺序，超上限淘汰最旧的）
    self_danmaku_tracks: std::collections::VecDeque<u64>,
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
    /// 实时下载速度（字节/秒）。**宿主侧 0.3s 差分**（`player_window` 每次
    /// 采样用 `downloaded_bytes` 覆盖本值）——随网络波动实时跳动，观感灵敏，
    /// **只适合诊断浮窗显示**。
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
    /// 源 host 代数（Erika 每次实际切换 +1）。宿主确认 request_host_switch 生效。
    pub host_epoch: u64,
}

impl StreamDiag {
    fn from_snapshot(snap: erika::source::SourceDiagSnapshot) -> Self {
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
            // player_window 用 0.3s 差分覆盖（浮窗观感），`est_bps` 保持源内
            // 估算不被覆盖，专供策略判定。
            download_speed_bps: snap.est_bps,
            est_bps: snap.est_bps,
            active_host: snap.active_host,
            active_idx: snap.active_idx,
            candidate_count: snap.candidate_count,
            demux_cache_end: snap.demux_cache_end,
            host_epoch: snap.host_epoch,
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
/// 本项目允许多窗口同时播放（见 `open_player_window` 注释），于是第二个
/// 播放窗口、或「直播 + 播放」并存时，`network_diag()` 读到的
/// `supply_bps` / `candidate_count` / demux 窗口 / 停滞基准全是**别的窗口、
/// 别的流**的数字 → 策略会无收益换 host、错误升降档、误报「网络较慢」。
///
/// **权宜之计**：根因在内核的全局槽（要彻底修就得让 Erika 按源实例分配
/// 槽位，公开 API 影响面大）。宿主侧只做**保守降级**：多实例并存时判定
/// 「诊断不可信」（见 [`diag_trusted`]），策略拿 0 值也没关系——它直接 Hold，
/// 绝不用错数据决策。单窗口（绝大多数场景）行为完全不变。
static LIVE_PLAYERS: AtomicUsize = AtomicUsize::new(0);

/// 当前 tick 的 Erika 诊断槽数据是否可信（见 [`LIVE_PLAYERS`]）。
///
/// 单实例（≤1）→ 可信；多实例并存 → 槽位归属不明，策略不可采信。
pub fn diag_trusted() -> bool {
    LIVE_PLAYERS.load(Ordering::Relaxed) <= 1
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
        eprintln!("[player] Player drop：停止播放");
        let _ = self.runtime.stop();
        unregister_player_instance();
    }
}

/// 候选排序结果缓存的保留期。命中判断与插入前清理**共用这一个常量**：两处各写
/// 一个字面量迟早会漂移（清理阈值 > 命中阈值 = 过期条目永远留着；反过来 = 刚插
/// 进去就被清掉，等于没有缓存）。
const CANDIDATE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// 候选排序结果缓存：按「base URL + 所选 CDN 名集合」缓存，避免 self-heal
/// 重开时重复测速冻结 UI。测速是有限时长的同步探测，仅首次开播触发（且 ≥2 候选）。
///
/// **key 必须含完整 base（含 query），不要"优化"成 host+path**：value 里的候选
/// URL 是从 base 派生出来的，而带签名的 query（`deadline`/`upsig`/`trid`）每次
/// 重拉 `play_url` 都会变。剔掉 query 看似能提高命中率，实则会命中**上一次签名
/// 的候选 URL** → 换源即 403。因此这里只做保留期清理，不动 key。
static CANDIDATE_CACHE: std::sync::OnceLock<
    std::sync::Mutex<
        std::collections::HashMap<String, (std::time::Instant, Vec<(String, f64)>)>,
    >,
> = std::sync::OnceLock::new();

/// 测速专用 HTTP 客户端（整个进程只构造一次）。
///
/// **为什么复用**：`reqwest::blocking::Client::build()` 每次调用都会新建连接池，
/// 而 reqwest 0.12 的 blocking 封装为此还要拉起自己的 runtime 与后台线程；
/// `probe_speeds` 又是「每个候选一个 OS 线程」，于是 N 个候选 = N 个 Client =
/// N 套 runtime/线程，只为了各发一次 64KB 的 Range 请求。更贵的是这段跑在
/// **UI 线程**上（缓存未命中时由 `open_streams` 同步调用，见那里的打点注释），
/// 构造开销直接叠进「点播放后没反应」的时长。复用后：连接池跨候选、跨次调用
/// 共享（同一 host 再探测免重新握手），构造只在首次发生。
///
/// 缓存 `Option` 而非直接缓存 Client：`OnceLock::get_or_init` 无法把构建失败
/// 传出来，把失败也记成 `None` 后，行为与旧实现一致（该候选记为 0 分、排末尾），
/// 且不会为每个候选重试一次注定失败的构建。
fn probe_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .ok()
        })
        .as_ref()
}

/// 对单个候选 URL 做限时测速：拉取 `bytes=0-65535`，按实际吞吐算 bps。
/// 超时（2s）/ 连接失败 / 状态码不可用 → 0（视为不可用，排末尾）。
/// 客户端经 [`probe_client`] 进程级复用。
///
/// **测量上限 64KB**（与 Range 请求量一致）：旧实现用 `resp.bytes()` 整体缓冲，
/// 而 B 站 CDN **有忽略 Range、直接回 200 + 整个 m4s 的行为**——高带宽机器在
/// 2s 超时内能把几十~上百 MB（1080P 整片）读进内存，而这段代码位于
/// `build_cdn_candidates → open_streams` 的 **UI 线程同步**路径上，项目常驻
/// 内存预算只有 200~300MB。现在用 `Read::take(64KB)`，读满即停。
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
    let start = std::time::Instant::now();
    let Ok(resp) = req.send() else {
        return 0.0;
    };
    let status = resp.status();
    let ranged = status == reqwest::StatusCode::PARTIAL_CONTENT;
    let whole_with_known_len = status.is_success() && resp.content_length().is_some();
    if !(ranged || whole_with_known_len) {
        return 0.0;
    }
    let mut reader = resp.take(PROBE_BYTES);
    let mut buf = [0u8; 8 * 1024];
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
    std::thread::scope(|s| {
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

/// 按所选 CDN 构建多源候选 URL 列表（按快→慢排序，供 Erika 无缝换 host）。
///
/// 排序依据「历史成功率 + 本次测速」混合（用户所选策略）：
/// - 每个所选 CDN 名 → `cdn_candidate_url` 生成 host 替换后的 URL（保留
///   path+签名，字节与官方直链一致）。
/// - 单一候选时跳过测速（默认单源场景，免冻结 UI），直接返回。
/// - ≥2 候选：并行限时测速取 bps，与历史失败分（`host_error_score`，失败少=稳）
///   归一化后加权（测速 0.6 / 历史 0.4）综合排序；测速全超时则回退纯历史序。
/// 返回 `(url, score)`，`score` 仅用于诊断展示。
// `pub(crate)`：供 `player_window` 在 detail 就绪时后台预热 `CANDIDATE_CACHE`，
// 使用户点播放时 `open_streams` 命中缓存、无需在 UI 线程同步测速冻结。
pub(crate) fn build_cdn_candidates(base: &str, names: &[String]) -> Vec<(String, f64)> {
    use crate::api::video::{cdn_candidate_url, host_error_score};
    use std::collections::HashSet;
    // 去重候选 URL
    let mut seen = HashSet::new();
    let mut urls: Vec<String> = Vec::new();
    for name in names {
        let url = cdn_candidate_url(base, name);
        if seen.insert(url.clone()) {
            urls.push(url);
        }
    }
    if urls.is_empty() {
        return Vec::new();
    }
    // 单候选：不测速，直接返回（默认单源场景免 UI 冻结）
    if urls.len() <= 1 {
        return urls.into_iter().map(|u| (u, 1.0)).collect();
    }
    // 缓存命中（同 base + 同 CDN 集合，60s 内）→ 复用上次排序，避免自愈重开重复测速
    let cache_key = format!("{:?}|{}", names, base);
    if let Some(cell) = CANDIDATE_CACHE.get() {
        if let Ok(g) = cell.lock() {
            if let Some((ts, list)) = g.get(&cache_key) {
                if ts.elapsed() < CANDIDATE_CACHE_TTL {
                    return list.clone();
                }
            }
        }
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
                0.6 * speed_norm + 0.4 * hist
            } else {
                hist
            };
            (u.clone(), score)
        })
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    // 写入缓存（自愈重开可复用，避免重复测速冻结 UI）。
    // **插入前先淘汰过期项**：key 含完整签名，而签名每次重拉 play_url 都变 →
    // 每个视频 / 每次自愈 / 每次预热（`player_window` 详情就绪时走同一函数）都
    // 产生一个再也命中不到的新 key。旧实现只在命中时判过期、从不删除 = 只判不
    // 删，条目连同 value 里整条带签名的 URL 克隆会在进程生命周期内持续堆积。
    // 清理放在插入前而非命中路径上：未命中本来就要付测速的代价，淘汰扫描摊在
    // 这里不影响开播；命中路径（open 提交前的热路径）保持 O(1) 查表。
    if let Some(cell) = CANDIDATE_CACHE.get() {
        if let Ok(mut g) = cell.lock() {
            g.retain(|_, (ts, _)| ts.elapsed() < CANDIDATE_CACHE_TTL);
            g.insert(cache_key, (std::time::Instant::now(), scored.clone()));
        }
    }
    scored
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
            last_render_error_at: AtomicU64::new(0),
            opened_at: None,
            first_frame_logged: false,
            self_danmaku_tracks: std::collections::VecDeque::new(),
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
            playback: erika::playback::PlaybackSessionConfig {
                timing: erika::playback::PlaybackTimingConfig {
                    audio_lead_time: Duration::from_millis(1500),
                    ..Default::default()
                },
                video_decode: erika::playback::VideoDecodePreference::default(),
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
        self.runtime.attach_surface(surface).map_err(|e| e.to_string())
    }

    /// 面板尺寸变化：`w`/`h` 物理像素，`content_scale` 同 `attach_panel`。
    pub fn resize(&mut self, w: u32, h: u32, content_scale: f64) {
        let _ = self.runtime.resize_surface(w, h, content_scale);
    }

    /// 打开播放地址（UI 线程同步网络 IO——调用前应置 render_paused；
    /// 4s 连接超时 + probe 预检保证快速失败）
    pub fn open(&mut self, url: &str) -> Result<(), String> {
        self.open_streams(url, None)
    }

    /// 打开 DASH 双流（video + audio m4s，Erika 内核合并为统一时间轴）。
    /// 与 `open` 相同的前置条件与超时策略。
    pub fn open_dash(&mut self, video_url: &str, audio_url: &str) -> Result<(), String> {
        self.open_streams(video_url, Some(audio_url))
    }

    /// 打开直播流（HTTP-FLV over HTTPS）：以流式源打开（不可 seek、无总
    /// 时长），Erika 侧 flv demuxer 进入 live 模式。与 `open` 相同的前置
    /// 条件（UI 线程、先 pause_rendering）与超时策略。
    pub fn open_live(&mut self, url: &str) -> Result<(), String> {
        let started = std::time::Instant::now();
        // 性能打点锚点重置：每次 open 都是一次新的「开播链」（open-begin →
        // open-done → play → first-frame），首帧打点随之重新武装。
        self.opened_at = Some(started);
        self.first_frame_logged = false;
        eprintln!("[player] open_live 入口：构造 MediaRequest（HttpStream）");
        let request = MediaRequest::new(url)
            .with_source_hint(MediaSourceHint::HttpStream)
            .with_http_headers(
                BILI_HEADERS
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            );
        eprintln!("[player] open_live：调用 runtime.open（阻塞直到完成/超时）");
        let result = self.runtime.open(request).map_err(|e| e.to_string());
        eprintln!(
            "[player] open_live：runtime.open 返回 in {:.0}ms",
            started.elapsed().as_millis()
        );
        // 性能打点：live open 提交结果（UI 线程同步阻塞时长 = 用户点进
        // 直播间到内核开始拉流的等待，过长说明 host 探测/握手慢）。
        match &result {
            Ok(_) => crate::core::diag::event(
                crate::core::diag::Source::Client,
                "open-done",
                format!(
                    "LIVE 提交完成（异步拉流进行中） 耗时={:.0}ms wall={}",
                    started.elapsed().as_millis(),
                    crate::core::diag::wall_now()
                ),
            ),
            Err(e) => crate::core::diag::event(
                crate::core::diag::Source::Client,
                "open-fail",
                format!(
                    "LIVE 耗时={:.0}ms err={e}",
                    started.elapsed().as_millis()
                ),
            ),
        }
        let _ = std::fs::write(
            std::env::temp_dir().join("bili-rs-open.log"),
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

    fn open_streams(&mut self, url: &str, audio_url: Option<&str>) -> Result<(), String> {
        let started = std::time::Instant::now();
        // 性能打点锚点重置（见 open_live 同名注释）。
        self.opened_at = Some(started);
        self.first_frame_logged = false;
        let kind = if audio_url.is_some() { "DASH" } else { "MP4" };
        // 多源无缝换 host：按所选 CDN（最多 3 个）生成候选 URL，按历史失败分
        // 升序排快→慢（失败少=稳/快），注入 request。当前 host 慢/死时 Erika
        // 会零缓存丢失地切到下一个候选并循环回起点。
        let names = crate::api::cdn::current_names();
        let video_candidates = build_cdn_candidates(url, &names);
        let audio_candidates = audio_url
            .map(|a| build_cdn_candidates(a, &names))
            .unwrap_or_default();
        // 性能打点：open-begin。候选构建耗时单独标出——≥2 候选且缓存未命中
        // 时会同步并行测速（probe_speeds），这段是「点播放后没反应」的常见
        // 元凶；缓存命中时应 <1ms。
        crate::core::diag::event(
            crate::core::diag::Source::Client,
            "open-begin",
            format!(
                "{kind} wall={} 候选 v={} a={} 候选构建耗时={:.0}ms",
                crate::core::diag::wall_now(),
                video_candidates.len(),
                audio_candidates.len(),
                started.elapsed().as_millis()
            ),
        );
        let mut request = MediaRequest::new(url)
            .with_video_candidates(video_candidates)
            .with_audio_candidates(audio_candidates);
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
            Ok(_) => crate::core::diag::event(
                crate::core::diag::Source::Client,
                "open-done",
                format!(
                    "{kind} 提交完成（异步拉流进行中） 耗时={:.0}ms wall={}",
                    started.elapsed().as_millis(),
                    crate::core::diag::wall_now()
                ),
            ),
            Err(e) => crate::core::diag::event(
                crate::core::diag::Source::Client,
                "open-fail",
                format!("{kind} 耗时={:.0}ms err={e}", started.elapsed().as_millis()),
            ),
        }
        // open 结果日志（播放诊断；记录耗时——UI 线程阻塞时长）
        let _ = std::fs::write(
            std::env::temp_dir().join("bili-rs-open.log"),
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
        let started = std::time::Instant::now();
        let result = self.runtime.play();
        // 「播放开始时间」锚点：play 提交 + 距 open 提交的总耗时（含 UI
        // 线程同步 open 阻塞）。真正的出画锚点是 first-frame 事件（首次
        // render_tick 成功），两行对照可拆出「内核就绪」与「首帧上屏」。
        let since_open = self
            .opened_at
            .map(|t| started.duration_since(t).as_millis())
            .unwrap_or(0);
        crate::core::diag::event(
            crate::core::diag::Source::Client,
            "play",
            format!(
                "ok={} wall={} 距open提交={since_open}ms 提交耗时={:.1}ms",
                result.is_ok(),
                crate::core::diag::wall_now(),
                started.elapsed().as_secs_f64() * 1000.0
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
    }

    /// 停止播放（退出详情页时调用）
    pub fn stop(&mut self) {
        // 打点在 stop 前：stop 后 position/duration 可能已清零。
        crate::core::diag::event(
            crate::core::diag::Source::Client,
            "stop",
            format!("pos={:.2}s", self.position()),
        );
        let _ = self.runtime.stop();
        self.opened = None;
    }

    pub fn is_playing(&self) -> bool {
        self.runtime.is_playing()
    }

    /// Erika 播放器状态机快照。open 是异步的（后台拉流），失败后状态回填
    /// `Error`；宿主据此感知 open 失败并换源重试，避免误显示"播放中"。
    pub fn state(&self) -> erika::core::PlayerState {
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
        crate::core::diag::event(
            crate::core::diag::Source::Client,
            "seek",
            format!(
                "目标={secs:.2}s 当前={:.2}s wall={}",
                self.position(),
                crate::core::diag::wall_now()
            ),
        );
        let _ = self.runtime.seek(Duration::from_secs_f64(secs));
    }

    pub fn set_rate(&mut self, rate: f64) {
        self.rate = rate;
        let _ = self.runtime.set_playback_rate(rate);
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
    pub fn set_danmaku_timeline(&mut self, timeline: erika::danmaku::DanmakuTimeline) {
        self.runtime.set_danmaku_timeline(timeline);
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
    pub fn apply_danmaku_style(&mut self, style: &crate::prefs::danmaku::DanmakuStyle) {
        let mut config = style.to_erika();
        if let Some(cur) = self.runtime.danmaku_config() {
            config.enabled = cur.enabled;
        }
        self.runtime.set_danmaku_config(config);
    }

    /// 弹幕显示开关
    pub fn set_danmaku_enabled(&mut self, enabled: bool) {
        self.runtime.set_danmaku_enabled(enabled);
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
        let (r, g, b) = ((color_rgb >> 16) & 0xFF, (color_rgb >> 8) & 0xFF, color_rgb & 0xFF);
        let item = DanmakuItem {
            id: 0,
            pts: Duration::from_secs_f64(position_secs.max(0.0)),
            text: text.to_string(),
            mode: DanmakuMode::Scroll,
            // 0 → 使用设置页弹幕字号（effective_font_size 解析为 config 默认）
            font_size: 0.0,
            color: DanmakuColor::rgb_u8(r as u8, g as u8, b as u8),
            opacity: 1.0,
            is_self: true,
        };
        let Ok(timeline) = DanmakuTimeline::new(vec![item]) else {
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
        Ok(config.id)
    }

    /// 关闭字幕（None = 禁用所有字幕轨）
    pub fn disable_subtitle(&mut self) {
        let _ = self.runtime.select_subtitle_track(None);
    }

    /// 应用字幕样式（字号全局缩放 + 样式配置，override 全量强制）。换视频/分P
    /// 或播放器自愈重建后需重设（Erika open 不清，但 presenter 重建会重置）。
    pub fn apply_subtitle_style(&mut self, style: &crate::prefs::subtitle::SubtitleStyle) {
        self.runtime.set_subtitle_scale(style.font_scale);
        self.runtime.set_subtitle_style(style.to_erika());
    }

    /// 渲染循环（UI 渲染帧驱动；暂停期间跳过，超时自动恢复防呆）。
    ///
    /// 满频渲染：每个 UI 帧都调用 `render_tick`（Erika 内部按媒体时间对齐，
    /// 重复帧无害——官方 demo 即满频调用）。**不能按视频帧率节流**：
    /// 节流会把 60fps 视频砍到 30fps 渲染，60Hz 屏幕上每帧停留 2 个 vsync，
    /// 视觉上"一顿一顿"。
    ///
    /// 返回本次 `render_tick` 耗时，供 FPS 面板诊断 UI 线程负担。
    pub fn tick(&mut self) -> Option<Duration> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if self.render_paused.load(Ordering::Relaxed) {
            // 防呆：暂停超过 1s 自动恢复（timer 异常/丢失时避免永久黑屏/帧池耗尽——
            // 快 CDN 源 1s 内解码器会产满帧池导致解码卡死）
            if now.saturating_sub(self.paused_since.load(Ordering::Relaxed)) > 1_000 {
                self.render_paused.store(false, Ordering::Relaxed);
            } else {
                return None;
            }
        }
        let started = std::time::Instant::now();
        // 传真实 host 时间（对齐官方 demo：`render_tick(start.elapsed().as_secs_f64())`）
        let host_secs = now as f64 / 1000.0;
        // render_tick 返回 Err = 渲染失败。Erika 内部含 GPU 设备丢失自愈
        // （GetDeviceRemovedReason 检测 → 重建渲染器 → 重新 open → player
        // Ready 后延迟恢复状态），走到这里说明自愈也失败（如网络 open 失败），
        // 节流提示宿主，避免每帧刷屏。
        let mut render_ok = false;
        if let Err(error) = self.runtime.render_tick(host_secs) {
            let last = self.last_render_error_at.load(Ordering::Relaxed);
            if now.saturating_sub(last) > 5_000 {
                self.last_render_error_at.store(now, Ordering::Relaxed);
                eprintln!("[player] 渲染失败（GPU 自愈未成功，请重开播放窗口）：{error}");
            }
        } else {
            self.last_render_error_at.store(0, Ordering::Relaxed);
            render_ok = true;
        }
        let elapsed = started.elapsed();
        // 帧渲染耗时聚合：每帧只做 3 次原子操作（零 IO），由播放窗 FPS
        // timer 每秒 take_ticks() 汇总输出 avg/max——逐帧写日志会在渲染
        // 热路径产生 60fps 文件 IO（见 perf_log 模块注释）。
        crate::core::diag::record_tick_us(elapsed.as_micros() as u64);
        // 首帧渲染锚点：open 后第一次 render_tick 成功 = 客户端可感知的
        // 「出画面」。与 open-begin/play 对照即得「点播放到出画面」全链
        // 耗时构成；换源/重开（open 重置 opened_at/first_frame_logged）
        // 后同样有独立锚点，可对比换源前后起播速度。
        if render_ok && !self.first_frame_logged && self.opened_at.is_some() {
            self.first_frame_logged = true;
            let since_open = self
                .opened_at
                .map(|t| started.duration_since(t).as_millis())
                .unwrap_or(0);
            crate::core::diag::event(
                crate::core::diag::Source::Client,
                "first-frame",
                format!(
                    "open后首帧渲染 wall={} 距open提交={since_open}ms 本帧tick={:.2}ms",
                    crate::core::diag::wall_now(),
                    elapsed.as_secs_f64() * 1000.0
                ),
            );
        }
        Some(elapsed)
    }

    /// 暂停渲染循环（open 前调用；记录暂停起始时间）
    pub fn pause_rendering(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.paused_since.store(now, Ordering::Relaxed);
        self.render_paused.store(true, Ordering::Relaxed);
    }

    /// 恢复渲染循环
    pub fn resume_rendering(&self) {
        self.render_paused.store(false, Ordering::Relaxed);
    }

    /// 解码/渲染统计
    pub fn stats(&self) -> erika::presenter::PresenterStats {
        self.runtime.stats()
    }

    /// 内核运行时快照（性能 1s 汇总用）：音频输出队列时长/下溢帧等
    /// PresenterStats 没有的指标。音频队列持续走低 + 下溢增长 = 缓冲不足
    /// 型卡顿（内核侧供给跟不上消费）。
    pub fn runtime_snapshot(&self) -> erika::presenter::PresenterRuntimeSnapshot {
        self.runtime.runtime_snapshot()
    }

    /// 网络/缓冲诊断快照（流诊断浮窗数据源）。
    ///
    /// 读 `erika::source` 各诊断槽（DASH：video=0 / audio=1，独立发布互不
    /// 覆盖）；各槽累计下载字节与上次采样差分得实时速度。无播放时（source
    /// 未创建/已销毁）对应槽回零——UI 据此显示"未在播放"。
    pub fn network_diag(&self) -> NetworkDiag {
        let video_snap = erika::source::source_diag_snapshot_slot(0);
        let audio_snap = erika::source::source_diag_snapshot_slot(1);
        NetworkDiag {
            video: StreamDiag::from_snapshot(video_snap),
            audio: StreamDiag::from_snapshot(audio_snap),
        }
    }
}
