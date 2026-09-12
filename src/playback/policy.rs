//! 播放源策略中枢（单一决策器，2026-09-02 无感化改造 C1/C2）。
//!
//! 此前 ABR 升降档 / 饥饿换源 / 卡死重开三路逻辑交织在 `player_window` 的
//! poll 循环里：三套阈值（0.8× / 0.6× / 10KB/s）互不统辖、缓冲口径用字节
//! （8MB / 3MB / 12MB 在不同画质下对应 2s~40s 余量）、同 tick 需要防双开
//! 标志位。本模块把全部决策收敛为**一个纯函数**：输入观测快照
//! [`Snapshot`]，输出唯一动作 [`Action`]。宿主（poll）只负责采集快照、
//! 维护 tick 计数器、执行动作。
//!
//! 决策哲学（与 `design_playback_source_rework.md` 一致）：
//! - **廉价手段处理高频事件**：换 host 只替换内核源 URI（Erika K1~K4 已做
//!   到零缓存丢失无感切换），策略层用「双流对照判据」确认换 host 有收益
//!   后即可相对激进地触发（10s 冷却）。
//! - **昂贵手段只处理真失败**：整流重开（`open_dash`）会丢弃全部缓冲、
//!   时钟归零，单次可见停顿 20s 量级——只留给 `state == Error`（self-heal
//!   路径，仍在宿主）与「位置冻结 20s 且供给≈0」。
//! - **阈值全部在「秒 + 倍率」空间**：缓冲秒 = demux 缓冲窗字节 / 画质
//!   需求字节速率，与画质档位解耦；倍率 = 供给 / 需求。

/// 音频流码率需求（bps）。B 站音频 128~320Kbps（杜比 ~768Kbps），取 256K
/// 保守中值：供给倍率的分母含音频需求，避免「视频够、音频饿」被漏判。
pub const AUDIO_DEMAND_BPS: f64 = 256_000.0;

// ---- 倍率阈值（supply / demand）----
/// 饥饿线：供给低于需求的 60% 且缓冲见底，才进入降档判定。
pub const STARVE_RATIO: f64 = 0.6;
/// 充裕线：供给持续高于需求 1.3 倍才累计升档 tick（CDN 按 ≈1× 码率限速
/// 单连接，稳态 ratio≈1.0 属健康，不应触发任何动作）。
pub const HEALTHY_RATIO: f64 = 1.3;

// ---- 缓冲秒阈值（demux 窗口 / 画质需求，与档位解耦）----
/// 缓冲见底线：低于 2s 才算「即将断粮」。
pub const STARVE_BUFFER_SEC: f64 = 2.0;
/// 升档余量线：缓冲 ≥12s 才说明网络有真实富余（防刚降就升的乒乓）。
pub const HEALTHY_BUFFER_SEC: f64 = 12.0;

// ---- tick 阈值（poll 500ms）----
/// 饥饿持续 6 tick（3s）才降档——吸收瞬时抖动。
pub const STARVE_TICKS: u32 = 6;
/// 充裕持续 60 tick（30s）才升档——升档=一次重开，宁迟勿早。
pub const HEALTHY_TICKS: u32 = 60;
/// 位置冻结 40 tick（20s）才重开——内核换 host 修复后 5~8s 内应自愈，
/// 过早重开反而摧毁缓冲；真断流时 20s 与 15s 的差别只是转圈时长。
pub const REOPEN_FREEZE_TICKS: u32 = 40;
/// 网络提示恢复清除：供给恢复 10 tick（5s）。
pub const NOTICE_CLEAR_TICKS: u32 = 10;

// ---- 冷却（毫秒）----
/// 换 host 冷却：新 host 起速 + est_bps 跟上需要数秒。
pub const SWITCH_HOST_COOLDOWN_MS: u64 = 10_000;
/// 降档冷却：降档后新档缓冲爬坡期数据失真，60s 内不再降。
pub const DOWNSHIFT_COOLDOWN_MS: u64 = 60_000;
/// 升档后给降档留的**短保护期** 20s。升档=一次全量重开，重开后缓冲从 0
/// 爬坡，这段时间供给/缓冲读数失真，若允许立即降档会与升档反复乒乓。
/// 但只需 20s（足够爬坡），不能沿用降档的 60s——升档选错时用户要硬卡
/// 60s 才能降回来，代价过高。
pub const UPSHIFT_PROTECT_MS: u64 = 20_000;
/// 升档额外要求距上次**降档** ≥120s（防降档后很快又升回去的乒乓）。
pub const UPSHIFT_SINCE_DOWNSHIFT_MS: u64 = 120_000;
/// 两次升档的最小间隔 120s。升档即重开，连续升档（1080P→1080P60→4K）
/// 会连着重开多次，必须留足观察窗。
pub const UPSHIFT_COOLDOWN_MS: u64 = 120_000;
/// 整流重开冷却：120s——这是最昂贵的动作，冷却必须最长。
pub const REOPEN_COOLDOWN_MS: u64 = 120_000;

// ---- 信号判定参数 ----
/// 双流对照：视频流停滞 ≥9s 且音频流 <2s 在涨 → 视频 host 确实死了。
/// **必须明显大于内核自发的 `MULTI_HOST_STALL_MS`(6s)**：内核在 6s 就位已
/// 零缓存丢失地自发换过一轮 host，若客户端阈值同为 6s，同一时刻会再强制
/// 切一次，把刚换上、尚未验证的下一候选直接跳过（6s 切到 B、6s 又强制切
/// 到 C）。错开后形成分级：内核先自救；自救成功则字节恢复增长、本判据的
/// `stalled_sec` 自动归零，客户端永不触发；只有内核自救失败（新 host 也拿
/// 不到字节）才由客户端在 9s 介入——记失败分 + 再强制换一轮。
pub const HOST_DEAD_VIDEO_STALLED_SEC: f64 = 9.0;
/// 双流对照：音频流停滞 <2s 视为「音频还活着」。
pub const HOST_ALIVE_AUDIO_STALLED_SEC: f64 = 2.0;
/// 开播/换源/降档后的缓冲爬坡宽限：这段时间内供给低 + 窗口小是正常
/// 填充，不做任何饥饿判定（修「刚开播就被判饥饿」）。
pub const RAMP_GRACE_SEC: f64 = 10.0;
/// 供给≈0（重开判据的一半）：低于 8KB/s 视为无供给。
pub const SUPPLY_DEAD_BPS: f64 = 8.0 * 1024.0;

/// 单条流（视频/音频）的观测快照。由宿主从 Erika 诊断槽采集。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamSide {
    /// demux 缓冲窗字节（**不含**整片预载桶——桶从 0 顺序预载的进度混入
    /// 会把 seek 后的窗口严重高估，用 `SourceDiagSnapshot::demux_cache_end`）。
    pub window_bytes: u64,
    /// 源内带宽估算（字节/秒，2s EMA）。策略判定的唯一供给信号。
    pub est_bps: f64,
    /// 字节无增长时长（秒）。以「上次增长时刻」与「源打开时刻」的较新者
    /// 为基准——新源起速期不算停滞。
    pub stalled_sec: f64,
    /// 在飞预取段数（含桶修正后的真实口径）。
    ///
    /// **注意：仅供诊断展示，不参与任何策略判定。** 早期的 `source_idle`
    /// 判据（在飞=0 或停滞≥8s）已废弃——它会漏掉「慢而仍在产」的弱网，
    /// 而那恰恰是最该降档的场景。当前「死源」只由双流对照判据
    /// （`stalled_sec`）判定。修改本字段不会影响任何决策。
    pub in_flight: usize,
}

/// 策略输入快照。宿主每 tick（500ms）采集一次。
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub playing: bool,
    pub seek_locked: bool,
    /// 诊断数据是否可信。Erika 的流诊断是**进程级 2 槽**（`erika::source`），
    /// 多窗口/直播并存时槽里是别人的数字；宿主用 `crate::playback::diag_trusted()`
    /// 填入，为 `false` 时 [`decide`] 一律 Hold（见那里的注释）。
    pub diag_trusted: bool,
    /// 用户是否选择了「自动」画质。手动画档绝不自动升降（用户定规）。
    pub auto_quality: bool,
    /// 网络提示是否正在显示（去重用）。
    pub notice_active: bool,
    /// 距源打开的秒数（缓冲爬坡宽限）。源未打开时为 0（仍在宽限内）。
    pub since_open_sec: f64,
    /// 内核候选 host 数（<2 时换 host 无处可换，直接跳过该动作）。
    pub candidate_count: usize,
    /// 供给（视频+音频 est_bps ×8，bps）。
    pub supply_bps: f64,
    /// 需求（当前画质码率 + 音频码率，bps）。
    pub demand_bps: f64,
    pub current_qn: u64,
    pub max_qn: u64,
    /// 可用画质档位（qn, 名称），用于选降/升档目标。
    pub qualities: Vec<(u64, String)>,
    pub video: StreamSide,
    pub audio: StreamSide,
    /// 连续位置冻结 tick 数（500ms/tick，由宿主维护）。
    pub frozen_ticks: u32,
    /// 连续饥饿 tick 数（由宿主按 [`is_starving`] 维护）。
    pub starving_ticks: u32,
    /// 连续充裕 tick 数（由宿主按 [`is_healthy`] 维护）。
    pub healthy_ticks: u32,
    /// 连续「供给已恢复」tick 数（由宿主按 [`is_recovered`] 维护）。
    pub recovered_ticks: u32,
    /// 距上次换 host（或重开，共用锚点）的毫秒数；从未 = u64::MAX。
    pub since_switch_ms: u64,
    /// 距上次降档的毫秒数；从未 = u64::MAX。
    pub since_downshift_ms: u64,
    /// 距上次升档的毫秒数；从未 = u64::MAX。
    pub since_upshift_ms: u64,
    /// 距上次整流重开的毫秒数；从未 = u64::MAX。
    pub since_reopen_ms: u64,
}

/// 策略动作。每个 tick 最多产出一个——从结构上消除「ABR 与换源同 tick
/// 双开重开」这类竞态（原先靠 `abr_reopened_this_tick` 等标志位打补丁）。
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// 什么都不做（绝大多数 tick 的正确答案）。
    Hold,
    /// 请求内核换到下一个候选 host（零缓存丢失，用户无感知）。
    /// `note_host_error`：双流对照成立时给旧 host 记失败分，
    /// 下次开播排序自动沉底（反馈闭环）。
    SwitchHost { note_host_error: bool },
    /// 自动降档（一次跳到带宽可承载的最高档，绝不逐档试探——每档切换
    /// = 一次重开）。
    Downshift { to_qn: u64 },
    /// 自动升档。
    Upshift { to_qn: u64 },
    /// 整流重开当前源（最昂贵的动作，只留给真失败）。
    ReopenFrozen,
    /// 显示（`clear=false`）或清除（`clear=true`）「网络较慢」提示。
    NotifySlow { clear: bool },
}

/// 视频流的真实可播缓冲秒 = 视频 demux 缓冲窗字节 / **视频档**需求字节速率。
///
/// `video_demand_bps` 必须是**视频单流**的需求（`qn_demand_bps(current_qn)`）：
/// `window_bytes` 来自视频单流（音频有独立的 demux 窗与独立诊断槽），若除以
/// 含音频的总需求，1080P 下分母变成 3.256Mbps 而非 3.0Mbps，缓冲秒被低估约
/// 8% —— 放大 [`is_starving`]、压制 [`is_healthy`]，等于偏激进降档，也与模块头
/// 「缓冲秒 = demux 缓冲窗字节 / **画质**需求字节速率」的口径不符。
/// `video_demand_bps` 为 0（未就绪）时视为无穷。
pub fn buffer_sec(video: &StreamSide, video_demand_bps: f64) -> f64 {
    let bytes_per_sec = video_demand_bps / 8.0;
    if !(bytes_per_sec.is_finite()) || bytes_per_sec <= 0.0 {
        return f64::INFINITY;
    }
    video.window_bytes as f64 / bytes_per_sec
}

/// 饥饿判定（三要素同时成立才算真饥饿，宿主据此累计 starving_ticks）：
/// 1. 过了起速宽限（刚开播/刚换源的爬坡期不算）；
/// 2. 供给 < 0.6× 需求（"慢"——这是降档的触发条件，不要求源死）；
/// 3. 视频缓冲见底（<2s）。
/// 注意：**不要求 source_idle（在飞=0/停滞≥8s）**。旧逻辑要求源空闲，
/// 会漏掉「慢而仍在产」的弱网——那恰恰是最该降档的场景（降档减需求、
/// 缓冲回填，比重开/换源便宜）。「死源」由双流对照判据交给 `SwitchHost`
/// 优先处理，二者优先级在 `decide` 里已排好，不会冲突。
pub fn is_starving(s: &Snapshot) -> bool {
    s.since_open_sec >= RAMP_GRACE_SEC
        && s.supply_bps < STARVE_RATIO * s.demand_bps
        && buffer_sec(&s.video, qn_demand_bps(s.current_qn)) < STARVE_BUFFER_SEC
}

/// 充裕判定（宿主据此累计 healthy_ticks）：供给 ≥1.3× 需求且缓冲 ≥12s。
/// `demand_bps > 0` 是必要守卫：需求为 0 时 [`buffer_sec`] 返回 `INFINITY`
/// （语义是"未就绪"），`INFINITY >= 12s` 恒真会把未就绪误判成"余粮充足"
/// → 触发升档。虽然当前 `demand_bps` 恒含 `AUDIO_DEMAND_BPS` 不会为 0，
/// 但该守卫让本函数对输入自洽，不依赖调用方的不变量。
pub fn is_healthy(s: &Snapshot) -> bool {
    s.demand_bps > 0.0
        && s.since_open_sec >= RAMP_GRACE_SEC
        && s.supply_bps >= HEALTHY_RATIO * s.demand_bps
        && buffer_sec(&s.video, qn_demand_bps(s.current_qn)) >= HEALTHY_BUFFER_SEC
}

/// 「供给已恢复」判定（宿主据此累计 `recovered_ticks`，仅用于**清除**
/// 「网络较慢」提示）。
///
/// 必须与 [`is_healthy`] 分开：后者是升档专用判据，要求 1.3× 富余 + 12s
/// 缓冲；而 B 站 CDN 单连接按 ≈1× 码率限速，**稳态 ratio≈1.0 就是健康**。
/// 若用 `healthy_ticks` 做清除条件，稳态下该计数恒为 0，提示一旦显示就
/// 再也清不掉（用户可见缺陷）。清除只需要「供给够得上消耗」。
pub fn is_recovered(s: &Snapshot) -> bool {
    s.demand_bps > 0.0
        && s.since_open_sec >= RAMP_GRACE_SEC
        && s.supply_bps >= s.demand_bps
        && !is_starving(s)
}

/// 降档目标：一次跳到「需求 ≤ 供给×0.75（留余量）」的**最高**档，绝不
/// 逐档试探（1080P→720→480→360 四连跳是极差体验）。全部档位都不达标
/// （供给低于最低档需求）→ 最低可用档保底。
fn downshift_target(s: &Snapshot) -> Option<u64> {
    // 单次扫描取「低于当前档 + 需求被供给覆盖」的**最高**档，无中间 Vec 分配。
    let fitting = s
        .qualities
        .iter()
        .map(|(q, _)| *q)
        .filter(|q| *q < s.current_qn && qn_fits(*q, s))
        .max();
    if fitting.is_some() {
        return fitting;
    }
    // 供给低于所有更低档需求 → 保底跳到**更低的**最低档。
    // 这里必须继续约束 `*q < current_qn`：qualities 未必含当前档以下的档
    // （如当前 80 而列表仅 [116]），直接取 min 会让「降档」路径返回一个
    // 更高档 → 需求反而变大，越降越卡。宁可返回 None（交缓冲与换 host 兜底）。
    s.qualities
        .iter()
        .map(|(q, _)| *q)
        .filter(|q| *q < s.current_qn)
        .min()
}

/// 升档目标：在「供给确实带得动」的档位里取**最高**档。
///
/// 网络质量分层沿用既有经验值，但单位是 **bps**——`Snapshot::supply_bps` 是
/// 比特/秒（宿主把 Erika 的 `est_bps`（字节/秒）×8 后填入，见
/// `player_window` 的 `supply_bps` 构造）。本函数早期写成
/// `2.0*1024.0*1024.0` 并把注释写「≥2MB/s」，**单位差了 8 倍**：注释是字节
/// 语义、代码按比特判读，门槛实际只有 2.1Mbps / 480Kbps。现统一为十进制
/// Mbps：好网络（≥16 Mbps）→ 最高可用档；中（≥3.84 Mbps）→ 1080P 系（≤116）；
/// 差 → 不升。且不超过 `max_qn`（账号权限）。
///
/// **分层只是"允许升到哪一档"的上限，准入必须再过一遍 `qn_fits`**
/// （与降档同源的可行性判据：需求 + 音频 ≤ 供给 × 0.75）。早期只看分层：
/// 480P 在播（需求 1.0M + 0.256M）时 `is_healthy` 只要求供给 ≥1.63Mbps，
/// 而 cap=116（1080P60，需求 4.26Mbps）→ 供给落在 [1.63M, 4.26M) 时**每次
/// 升档都选中带不动的档**；升降档都是全量重开 → 饿 → 降回 → 120s 后再升，
/// 每约 150s 一个循环、每循环两次重开（用户感知为周期性卡顿重开）。
fn upshift_target(s: &Snapshot) -> Option<u64> {
    let cap = if s.supply_bps >= 16.0 * 1_000_000.0 {
        u64::MAX
    } else if s.supply_bps >= 3.84 * 1_000_000.0 {
        116
    } else {
        return None;
    };
    s.qualities
        .iter()
        .map(|(q, _)| *q)
        .filter(|q| *q > s.current_qn && *q <= s.max_qn && *q <= cap)
        // 双保险：`qn_fits`（视频档需求 ≤ 0.75×供给）之外，再显式要求「视频档
        // + 音频」的**总需求**被供给覆盖——低档位（360P 仅 0.5Mbps）时 25%
        // 的余量小于音频的 0.256Mbps，只靠 `qn_fits` 会放过带不动的档。
        .filter(|q| qn_fits(*q, s) && qn_demand_bps(*q) + AUDIO_DEMAND_BPS <= s.supply_bps)
        .max()
}

/// 档位需求是否被当前供给覆盖（0.75 余量）。
fn qn_fits(qn: u64, s: &Snapshot) -> bool {
    qn_demand_bps(qn) <= s.supply_bps * 0.75
}

/// 按 qn 粗估播放码率需求（bps）。B 站 DASH 实际码率随视频源波动，
/// 此表用于「供给速度 vs 当前画质需求」的判定与缓冲秒换算，取典型值：
/// 360P≈0.5 / 480P≈1.0 / 720P≈2.0 / 1080P≈3.0 / 1080P60≈4.0 / 4K≈6.0 Mbps。
/// 粗估有 ±50% 误差，因此所有阈值都留了余量（倍率阈值 0.6/1.3、缓冲秒
/// 阈值 2/12），且 `buffer_sec` 只做「余粮是否充足」的粗判。
pub fn qn_demand_bps(qn: u64) -> f64 {
    match qn {
        120 | 125 | 126 => 6.0 * 1_000_000.0, // 4K / HDR / 杜比
        112 | 116 => 4.0 * 1_000_000.0,       // 1080P+ / 1080P60
        80 | 100 => 3.0 * 1_000_000.0,        // 1080P
        64 => 2.0 * 1_000_000.0,              // 720P
        32 => 1.0 * 1_000_000.0,              // 480P
        16 => 0.5 * 1_000_000.0,              // 360P
        // 未知档位按中低档 1.5Mbps 估（沿袭原表）：往高了估更保守——
        // 供给不足会倾向降档而不是硬扛
        _ => 1.5 * 1_000_000.0,
    }
}

/// 单一决策入口。动作优先级即判定顺序：
/// 重开（真失败） > 换 host（廉价，先于降档尝试） > 降档 > 升档 > 提示。
pub fn decide(s: &Snapshot) -> Action {
    // —— 0. 诊断可信性门禁 ——
    // 多窗口 / 直播并存时，Erika 的**进程级**诊断槽里可能全是别的流的数字，
    // 据此决策比不动作更糟（无收益换 host、错误升降档、误报「网络较慢」）。
    // 宿主用 `diag_trusted` 表达「本 tick 的观测能不能用」，不可信一律 Hold。
    if !s.diag_trusted {
        return Action::Hold;
    }
    if !s.playing || s.seek_locked {
        return Action::Hold;
    }
    // —— 1. 整流重开：位置冻结 + 供给≈0 + 冷却 ——
    // 网络瞬断/连接挂起时 Erika 要等 60s body 超时才报 Error；主动重开
    // 让恢复的网络立即续播。注意供给正常的位置冻结是解码/渲染问题，
    // 不是网络问题——重开救不了，不触发。
    if s.frozen_ticks >= REOPEN_FREEZE_TICKS
        && s.supply_bps < SUPPLY_DEAD_BPS
        && s.since_reopen_ms >= REOPEN_COOLDOWN_MS
    {
        return Action::ReopenFrozen;
    }
    // —— 2. 换 host：双流对照判据 ——
    // 视频流停滞而音频流在涨 = 用户整体网络是好的，只是视频这条 host
    // 死了/卡了 → 换下一个候选（零缓存丢失，无感）。双流皆停 = 整体
    // 断网，换了也没用，不动作（等网络恢复或走降档/重开）。
    if s.candidate_count >= 2
        && s.since_open_sec >= RAMP_GRACE_SEC
        && s.video.stalled_sec >= HOST_DEAD_VIDEO_STALLED_SEC
        && s.audio.stalled_sec < HOST_ALIVE_AUDIO_STALLED_SEC
        && s.since_switch_ms >= SWITCH_HOST_COOLDOWN_MS
    {
        return Action::SwitchHost { note_host_error: true };
    }
    // —— 3. 降档：真饥饿持续 3s 且过了降档冷却 ——
    // 慢（而非死）不再整流重开——重开丢掉全部缓冲再从 0 爬坡，是纯粹的
    // 体验倒退；降档减少需求，缓冲自然回填。此处重复 `is_starving` 判定
    // 而不依赖 starving_ticks 计数：计数由宿主维护，决策自证一致性。
    if s.auto_quality
        && is_starving(s)
        && s.starving_ticks >= STARVE_TICKS
        && s.since_downshift_ms >= DOWNSHIFT_COOLDOWN_MS
        && s.since_upshift_ms >= UPSHIFT_PROTECT_MS
    {
        if let Some(to_qn) = downshift_target(s) {
            return Action::Downshift { to_qn };
        }
        // 已是最低可用档、无档可降：交给缓冲与换 host 兜底。**此处不能
        // return**——否则会吞掉第 5 步的「网络较慢」提示，而这恰恰是最需要
        // 告知用户的时刻（已无法再降，只能等缓冲）。继续 fall through 是安全
        // 的：此时 is_starving 为真 → 与 is_healthy（供给 ≥1.3×）互斥，第 4
        // 步升档不可能成立，最终落到第 5 步显示提示（notice_active 去重后
        // 每轮只显示一次）。
    }
    // —— 4. 升档：充裕持续 30s + 距上次升档 120s + 距上次降档 120s ——
    if s.auto_quality
        && is_healthy(s)
        && s.healthy_ticks >= HEALTHY_TICKS
        && s.since_downshift_ms >= UPSHIFT_SINCE_DOWNSHIFT_MS
        && s.since_upshift_ms >= UPSHIFT_COOLDOWN_MS
    {
        if let Some(to_qn) = upshift_target(s) {
            return Action::Upshift { to_qn };
        }
    }
    // —— 5. 网络提示：显示（去重）与恢复清除 ——
    if is_starving(s) && !s.notice_active {
        return Action::NotifySlow { clear: false };
    }
    // 清除只要求「供给已恢复」，不能复用 healthy_ticks：后者是升档专用
    // 判据（需 1.3× 富余 + 12s 缓冲），而 CDN 单连接稳态就是 ratio≈1.0
    // ——用它做清除条件，提示在真实稳态下永远不会消失。
    if s.notice_active && s.recovered_ticks >= NOTICE_CLEAR_TICKS {
        return Action::NotifySlow { clear: true };
    }
    Action::Hold
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(window_bytes: u64, est_bps: f64, stalled_sec: f64, in_flight: usize) -> StreamSide {
        StreamSide {
            window_bytes,
            est_bps,
            stalled_sec,
            in_flight,
        }
    }

    /// 基准快照：1080P（3Mbps）、供给 375KB/s（≈1× 需求）、缓冲 5s、
    /// 双流都活着、宽限已过、从未动作过。默认健康稳态 → Hold。
    fn base() -> Snapshot {
        let demand = 3.0 * 1_000_000.0 + AUDIO_DEMAND_BPS;
        Snapshot {
            playing: true,
            seek_locked: false,
            diag_trusted: true,
            auto_quality: true,
            notice_active: false,
            since_open_sec: 30.0,
            candidate_count: 3,
            supply_bps: demand, // ratio = 1.0：CDN ≈1× 限速的健康稳态
            demand_bps: demand,
            current_qn: 80,
            max_qn: 116,
            qualities: vec![(116, "1080P60".into()), (80, "1080P".into()), (64, "720P".into()), (32, "480P".into()), (16, "360P".into())],
            video: side(1_500_000, 350.0 * 1024.0, 0.5, 2),
            audio: side(1_500_000, 32.0 * 1024.0, 0.5, 1),
            frozen_ticks: 0,
            starving_ticks: 0,
            healthy_ticks: 0,
            recovered_ticks: 0,
            since_switch_ms: u64::MAX,
            since_downshift_ms: u64::MAX,
            since_upshift_ms: u64::MAX,
            since_reopen_ms: u64::MAX,
        }
    }

    #[test]
    fn healthy_steady_state_holds() {
        assert_eq!(decide(&base()), Action::Hold);
    }

    #[test]
    fn video_stalled_audio_alive_switches_host() {
        let mut s = base();
        s.video.stalled_sec = 10.0;
        s.video.in_flight = 0;
        s.audio.stalled_sec = 0.5;
        assert_eq!(
            decide(&s),
            Action::SwitchHost { note_host_error: true }
        );
    }

    #[test]
    fn both_streams_stalled_holds_overall_network_down() {
        // 双流皆停 = 整体断网，换 host 没用 → 不换；也不降档（源空闲判定
        // 成立但缓冲耗尽是断网的必然，等网络恢复）。冻结不足 20s 也不重开。
        let mut s = base();
        s.video.stalled_sec = 30.0;
        s.video.in_flight = 0;
        s.audio.stalled_sec = 30.0;
        s.starving_ticks = 100;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn video_stalled_under_client_threshold_holds_for_kernel_self_heal() {
        // 内核在 6s 就位已零缓存丢失地自发换过一轮 host；客户端阈值必须明显
        // 大于 6s（否则同刻双重切换会跳过刚换上、未验证的候选）。7s 属于
        // 「内核刚自救、等待验证」的区间 → 客户端不应介入。
        let mut s = base();
        s.video.stalled_sec = 7.0;
        s.video.in_flight = 0;
        s.audio.stalled_sec = 0.5;
        assert_eq!(s.video.stalled_sec < HOST_DEAD_VIDEO_STALLED_SEC, true);
        assert_eq!(decide(&s), Action::Hold);
        // 超过阈值（内核自救失败）才由客户端接管
        s.video.stalled_sec = HOST_DEAD_VIDEO_STALLED_SEC + 0.1;
        assert_eq!(
            decide(&s),
            Action::SwitchHost { note_host_error: true }
        );
    }

    #[test]
    fn downshift_never_returns_higher_quality() {
        // qualities 只含比当前档更高的档（当前 80，列表仅 [116]）：保底分支
        // 若直接取 min 会在**降档**路径返回 116（升档）→ 需求变大、越降越卡。
        let mut s = base();
        s.qualities = vec![(116, "1080P60".into())];
        s.current_qn = 80;
        s.supply_bps = 100.0 * 1024.0;
        s.video.window_bytes = 100_000;
        s.starving_ticks = STARVE_TICKS;
        assert_eq!(downshift_target(&s), None, "无更低档时必须放弃降档");
        assert!(
            !matches!(decide(&s), Action::Downshift { .. }),
            "无更低档时不应产出降档动作"
        );
    }

    #[test]
    fn upshift_does_not_block_downshift_for_60s() {
        // 升档选错时，降档只需等升档短保护期（20s），而不是降档冷却（60s）。
        let mut s = base();
        s.supply_bps = 100.0 * 1024.0;
        s.video.window_bytes = 100_000;
        s.starving_ticks = STARVE_TICKS;
        s.since_downshift_ms = u64::MAX;
        // 刚升完档（保护期内）→ 不降
        s.since_upshift_ms = UPSHIFT_PROTECT_MS - 1;
        assert!(!matches!(decide(&s), Action::Downshift { .. }));
        // 过了 20s 保护期即可降档（无需等满 60s 的降档冷却）
        s.since_upshift_ms = UPSHIFT_PROTECT_MS + 1;
        assert!(matches!(decide(&s), Action::Downshift { .. }));
    }

    #[test]
    fn at_lowest_quality_still_notifies_slow_network() {
        // 已降到最低档、无档可降时，不能因为"降不了"就静默——必须继续走到
        // 提示分支告知用户（否则用户只看到转圈、没有任何解释）。
        let mut s = base();
        s.qualities = vec![(80, "1080P".into()), (16, "360P".into())];
        s.current_qn = 16; // 已在最低档
        s.supply_bps = 100.0 * 1024.0;
        s.video.window_bytes = 100_000;
        s.starving_ticks = STARVE_TICKS;
        assert_eq!(
            decide(&s),
            Action::NotifySlow { clear: false },
            "最低档仍饥饿时应给出网络提示"
        );
        // 提示已显示（去重）→ 不再重复
        s.notice_active = true;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn notice_clears_at_steady_state_without_13x_surplus() {
        // 回归：清除提示不能依赖 healthy_ticks。B 站 CDN 单连接稳态就是
        // ratio≈1.0（供给≈需求），而 is_healthy 要求 1.3× 富余 + 12s 缓冲，
        // 稳态下 healthy_ticks 恒为 0 —— 若用它做清除条件，提示永不消失。
        let mut s = base();
        s.notice_active = true;
        // 稳态：供给 ≈ 需求（1.0×），缓冲 5s（够播但远不到 12s）
        s.supply_bps = s.demand_bps;
        s.video.window_bytes = 1_500_000; // ≈3.7s
        s.healthy_ticks = 0; // is_healthy 不成立 → 宿主会一直清零
        s.recovered_ticks = NOTICE_CLEAR_TICKS;
        assert_eq!(
            decide(&s),
            Action::NotifySlow { clear: true },
            "稳态（ratio≈1.0）下提示必须能被清除"
        );
        // 恢复计数不足 → 不清除（防抖）
        s.recovered_ticks = NOTICE_CLEAR_TICKS - 1;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn is_recovered_requires_supply_at_least_demand() {
        let mut s = base();
        s.video.window_bytes = 1_500_000;
        // 供给略低于需求 → 未恢复
        s.supply_bps = s.demand_bps * 0.9;
        assert!(!is_recovered(&s));
        // 供给达到需求 → 恢复
        s.supply_bps = s.demand_bps;
        assert!(is_recovered(&s));
    }

    #[test]
    fn upshift_requires_gap_since_previous_upshift() {
        let mut s = base();
        // 20 Mbps：过 16 Mbps 分层门槛（supply_bps 是 bps，不是字节/秒）
        s.supply_bps = 20.0 * 1_000_000.0;
        s.video.window_bytes = 8 * 1024 * 1024;
        s.healthy_ticks = HEALTHY_TICKS;
        s.since_downshift_ms = u64::MAX;
        // 刚升过档 → 120s 内不再升（防 1080P→60→4K 连着重开）
        s.since_upshift_ms = UPSHIFT_COOLDOWN_MS - 1;
        assert!(!matches!(decide(&s), Action::Upshift { .. }));
        s.since_upshift_ms = u64::MAX;
        assert!(matches!(decide(&s), Action::Upshift { .. }));
    }

    #[test]
    fn single_candidate_never_switches_host() {
        let mut s = base();
        s.candidate_count = 1;
        s.video.stalled_sec = 30.0;
        s.audio.stalled_sec = 0.5;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn starving_persists_then_downshifts_to_highest_fitting() {
        let mut s = base();
        // 弱网「慢而仍在产」：供给 100KB/s（≈0.03× 需求），缓冲 0.4s，
        // 在飞段在跑（in_flight>0）——这不是死源，换 host 没用，应降档。
        s.supply_bps = 100.0 * 1024.0;
        s.video.window_bytes = 100_000;
        s.video.stalled_sec = 0.5;
        s.video.in_flight = 1;
        s.starving_ticks = STARVE_TICKS;
        // 期望：跳到需求 ≤ 供给×0.75 的最高档（480P 1Mbps ≤ 768Kbps？否；
        // 360P 0.5Mbps ≤ 768Kbps 是 → 360P=16）
        match decide(&s) {
            Action::Downshift { to_qn } => assert_eq!(to_qn, 16),
            other => panic!("expected Downshift, got {other:?}"),
        }
    }

    #[test]
    fn downshift_respects_cooldown_and_manual_quality() {
        let mut s = base();
        s.supply_bps = 100.0 * 1024.0;
        s.video.window_bytes = 100_000;
        s.video.stalled_sec = 0.5;
        s.video.in_flight = 1;
        s.starving_ticks = STARVE_TICKS;
        // 冷却内不降（可能转为网络提示，但绝不降档）
        s.since_downshift_ms = DOWNSHIFT_COOLDOWN_MS - 1;
        assert!(
            !matches!(decide(&s), Action::Downshift { .. }),
            "冷却内不应降档"
        );
        // 冷却过了但用户手动画质 → 也不降
        s.since_downshift_ms = u64::MAX;
        s.auto_quality = false;
        assert!(
            !matches!(decide(&s), Action::Downshift { .. }),
            "手动画质不应降档"
        );
    }

    #[test]
    fn sustained_surplus_upshifts_one_tier() {
        let mut s = base();
        // 好网络：供给 **20 Mbps**（= 2.5 MB/s，过 16 Mbps 分层门槛；
        // 注意 supply_bps 是**比特/秒**，早期测试照字节语义填 5MiB/s 是
        // 单位混淆，恰好与实现里被误读的常量互相掩盖），缓冲 20s+，
        // 持续充裕 30s（healthy_ticks 满），距上次降档 150s
        s.supply_bps = 20.0 * 1_000_000.0;
        s.video.window_bytes = 8 * 1024 * 1024;
        s.healthy_ticks = HEALTHY_TICKS;
        s.since_downshift_ms = 150_000;
        match decide(&s) {
            Action::Upshift { to_qn } => assert_eq!(to_qn, 116), // 好网络升最高可用
            other => panic!("expected Upshift, got {other:?}"),
        }
    }

    #[test]
    fn upshift_blocked_right_after_downshift() {
        let mut s = base();
        // 供给需真正满足 is_healthy（≥1.3× 需求）**且过升档分层门槛**，
        // 否则本例会因"不够健康/不够好"而通过，测不到降档锚点这条判据
        s.supply_bps = 20.0 * 1_000_000.0;
        s.video.window_bytes = 8 * 1024 * 1024;
        s.healthy_ticks = HEALTHY_TICKS;
        s.since_upshift_ms = u64::MAX; // 排除升档间隔的干扰
        s.since_downshift_ms = UPSHIFT_SINCE_DOWNSHIFT_MS - 1;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn frozen_with_dead_supply_reopens_after_cooldown() {
        let mut s = base();
        s.frozen_ticks = REOPEN_FREEZE_TICKS;
        s.supply_bps = 0.0;
        assert_eq!(decide(&s), Action::ReopenFrozen);
        // 冷却内不重开
        s.since_reopen_ms = REOPEN_COOLDOWN_MS - 1;
        assert_eq!(decide(&s), Action::Hold);
        // 供给正常的位置冻结是解码/渲染问题 → 不重开
        s.supply_bps = base().supply_bps;
        s.since_reopen_ms = u64::MAX;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn ramp_grace_blocks_all_judgement() {
        let mut s = base();
        s.since_open_sec = 2.0; // 刚开播：爬坡期供给低+窗口小是正常填充
        s.supply_bps = 100.0 * 1024.0;
        s.video.window_bytes = 100_000;
        s.video.stalled_sec = 10.0;
        s.video.in_flight = 0;
        s.starving_ticks = STARVE_TICKS;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn paused_or_seeking_holds() {
        let mut s = base();
        s.playing = false;
        assert_eq!(decide(&s), Action::Hold);
        s.playing = true;
        s.seek_locked = true;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn buffer_sec_uses_demand_and_is_infinite_when_unknown() {
        let v = side(1_500_000, 0.0, 0.0, 0);
        // 参数是**视频档**需求：1080P 3.0Mbps ≈ 375KB/s → 1.5MB ≈ 4.0s
        // （早期传含音频的总需求 3.256Mbps，分母偏大 → 低估约 8%）
        let sec = buffer_sec(&v, 3.0 * 1_000_000.0);
        assert!((3.8..4.2).contains(&sec), "got {sec}");
        assert_eq!(buffer_sec(&v, 0.0), f64::INFINITY);
    }

    #[test]
    fn untrusted_diag_holds_even_when_starving() {
        // 多窗口/直播并存 → Erika 进程级诊断槽是别人的数字：必须 Hold，
        // 绝不能按错数据降档 / 换 host / 报「网络较慢」。
        let mut s = base();
        s.supply_bps = 100.0 * 1024.0;
        s.video.window_bytes = 100_000;
        s.video.stalled_sec = 30.0;
        s.audio.stalled_sec = 30.0;
        s.starving_ticks = STARVE_TICKS;
        s.frozen_ticks = REOPEN_FREEZE_TICKS;
        assert_ne!(decide(&s), Action::Hold, "可信时同一个快照会动作");
        s.diag_trusted = false;
        assert_eq!(decide(&s), Action::Hold);
    }

    #[test]
    fn upshift_skips_tier_that_supply_cannot_sustain() {
        // 480P 在播（需求 1.0M + 音频 0.256M），供给 4.0Mbps：已过 is_healthy
        // （≥1.3×1.256M），也过分层门槛（≥3.84M → cap=116）。旧实现只按分层给
        // cap → 每次都升到 1080P60（需求 4.256Mbps > 4.0M 供给），升档后必然
        // 又饥饿，20s 保护期后降回 → 120s 后再升：周期性重开抖动。新实现复用
        // 降档同源的 `qn_fits` → 只升到真正吃得下的 1080P（80）。
        let mut s = base();
        s.current_qn = 32;
        s.demand_bps = qn_demand_bps(32) + AUDIO_DEMAND_BPS;
        s.supply_bps = 4.0 * 1_000_000.0;
        s.video.window_bytes = 6_000_000; // ≈48s，过 12s 余粮线
        s.healthy_ticks = HEALTHY_TICKS;
        s.since_downshift_ms = 150_000;
        match decide(&s) {
            Action::Upshift { to_qn } => assert_eq!(to_qn, 80, "只升到供给带得动的档"),
            other => panic!("expected Upshift, got {other:?}"),
        }
        // 供给掉到分层「中」档以下（<3.84Mbps）→ 不升（"差 network" 不升档）
        s.supply_bps = 3.0 * 1_000_000.0;
        assert_eq!(upshift_target(&s), None);
        // 供给真正充裕（≥16Mbps）→ 最高可用档在候选里
        s.supply_bps = 20.0 * 1_000_000.0;
        assert_eq!(upshift_target(&s), Some(116));
    }
}
