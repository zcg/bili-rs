//! 播放源策略中枢（单一决策器，2026-09-02 无感化改造 C1/C2）。
//!
//! 此前 ABR 升降档 / 饥饿换源 / 卡死重开三路逻辑交织在 `window/player.rs` 的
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

use crate::prefs::net_adaptive::host_matches;
use std::collections::hash_map::DefaultHasher;
use std::sync::Mutex;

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
/// 换 host 的**缓冲水位守卫**：视频缓冲高于这个秒数时，字节不涨不算"源死"
/// ——预取窗口填满后 Erika 会合法地停止产字节，此时缓冲是充足的。
/// 取 2× 饥饿线（4s）：既远高于"即将断粮"，又不会因为画质高、窗口字节多
/// 就被误放行。
pub const HOST_DEAD_MAX_BUFFER_SEC: f64 = 4.0;
/// 开播/换源/降档后的缓冲爬坡宽限：这段时间内供给低 + 窗口小是正常
/// 填充，不做任何饥饿判定（修「刚开播就被判饥饿」）。
pub const RAMP_GRACE_SEC: f64 = 10.0;
/// 供给≈0（重开判据的一半）：低于 8KB/s 视为无供给。
pub const SUPPLY_DEAD_BPS: f64 = 8.0 * 1024.0;
/// 「前向预读窗口已满」的饱和比例：前向余量 ≥ `read_ahead × 本值` 即视为窗口满。
///
/// 留 10% 余量吸收**播放位置（秒）→ 文件字节**的换算误差：B 站 m4s 是 VBR，
/// 按平均码率换算在局部会有偏差；而且判据的减数是**播放位置**（比 demux 已
/// 消费前沿更靠后），方向上偏"宽松"。取 0.9 与这两项误差同量级——宁可漏判
/// （少升档），也不错判（窗口没满却说供给充足）。
pub const READ_AHEAD_SATURATED_RATIO: f64 = 0.9;

// ---- 链路吞吐估计（治"背压把 est_bps 钳到消费速率"）----
/// 记忆估计的**上行**系数（每 500ms tick）：采样高于估计时向采样靠拢的比例。
///
/// 取 0.5（时间常数 ≈1.4s）：填窗期很短——高速链路上 32MiB 窗口十几秒就填满，
/// 之后不再有可信采样，必须"见到就立刻记住"；上行慢一拍等于错过整段证据，
/// 本修复（窗口满时用记忆的填窗吞吐判升档）就失效了。
pub const THROUGHPUT_ATTACK: f64 = 0.5;
/// 记忆估计的**下行**系数（每 tick）：采样低于估计时向采样靠拢的比例。
///
/// 比上行小一个数量级（0.05，时间常数 ≈10s）：真实链路变差时"窗口不满"会持续
/// 几分钟（到达 < 消费，窗口只会被吃掉），有充足时间收敛；而单次低谷（demux
/// 一时供不上、一次慢请求、起速期抖动）不该立刻改写容量估计。
pub const THROUGHPUT_RELEASE: f64 = 0.05;
/// 「窗口满 = 暂时无新信息」的宽限：240 tick（120s）。
///
/// 窗口满期间不采样（那时的 `est_bps` 是消费速率），但**也不立刻衰减**——
/// 窗口满本身是"链路跟得上"的正面证据，若此时就往下拉，会把本修复的核心场景
///（高速链路 + 长满窗 → 升档）自己掐死。
///
/// 取 **≥ 一次升档的完整冷却窗（[`UPSHIFT_COOLDOWN_MS`] = 120s）**：两次升档之间
/// 估计必须原样保持，否则"20Mbps 链路从 1080P60 升 4K"这种高门槛升档会被
/// 衰减磨掉——例如宽限只给 60s 时，估计在冷却窗末尾会掉到 ~14Mbps，
/// 低于 4K 的 16Mbps 分层门槛，于是永远升不到 4K（用户可见缺陷）。
///
/// 链路真变差时会先表现为"窗口被消费吃掉 → 不满 → 有采样"，那是下行通道的
/// 活，与本宽限无关；这里只是防止"估计永久停在历史峰值"。
pub const THROUGHPUT_STALE_GRACE_TICKS: u32 = 240;
/// 过期衰减因子（每 tick）：`0.5^(1/240)` ⇒ 半衰期 120s（240 tick）。
///
/// 与 [`THROUGHPUT_STALE_GRACE_TICKS`] 同量级取 120s：宽限之后连续 10 分钟
/// 无任何可信采样，估计才会掉到原值的 ≈3%（20Mbps → ~0.6Mbps，随后被
/// [`THROUGHPUT_MIN_BPS`] 归为"未知"）。这个速率既不会挡住正常升档，也不会
/// 让一个早已不存在的高速历史值长期冒充当前链路容量。
pub const THROUGHPUT_STALE_DECAY_PER_TICK: f64 = 0.997_12;
/// 估计低于此值即视为"未知"（回落 `None`）：512Kbps ≈ 最低档 360P 的需求。
/// 防止长期衰减后的残值（几十 Kbps）继续参与判据——那还不如回落到实测供给。
pub const THROUGHPUT_MIN_BPS: f64 = 512_000.0;
/// 降档路径对估计的惩罚系数：**升档后饿死 → 降档**是"估计偏高"的直接证据，
/// 估计立刻减半（比任何衰减都快），并记一次证据计数供诊断。
pub const THROUGHPUT_PENALTY: f64 = 0.5;
/// [`LinkThroughput::penalize`] 的**上限系数**：估计被打折后仍不得超过
/// 「降档那一刻的实测供给 × 本值」。
///
/// 降档时窗口必然**不满**（饥饿要求缓冲 <2s，与"窗口满"互斥），所以那一刻的
/// 实测供给是**可信的到达速率**，实际容量就在它附近或更低。只做"每次减半"时，
/// 一个虚高的历史峰值（例如 100Mbps）要连抖 5~6 次才掉到升档门槛之下——
/// 用户看到的就是反复的「升-饿-降」；这条上限一次就把估计拉回现实。
/// 取 1.5（而非 1.0）留一点余量：单次饥饿未必等于"容量就那么低"
///（可能是瞬时抖动），不该把估计压到连正常升档都做不了。
pub const THROUGHPUT_PENALTY_CEILING: f64 = 1.5;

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
    /// **本流是否已完整缓冲到服务端声明的文件末尾**（"不需要再下载了"；
    /// 透传 `erika::source::SourceDiagSnapshot::whole_file_cached`）。
    ///
    /// ## 为什么它是一个**独立信号**，而不是"速度 0 的一种"
    ///
    /// 整片下载完之后网络前沿不再前进，于是 [`Self::stalled_sec`] 一路涨、
    /// [`Self::est_bps`] 贴 0——与"链路死了"在**只看到达字节的指标上完全同形**。
    /// 真机日志（2026-09-15，连续 109 分钟）末段：
    ///
    /// ```text
    /// [policy] ratio=0.00 buf=27.3s vstall=606s astal=627s frozen=0
    ///          前向窗口未满 链路吞吐—（尚无估计） 自适应估计=未知（跳过）
    ///          采用供给0.00Mbps -> Hold
    /// [perf]   缓冲 v=前沿18.9/19MB   ← 19MB 的片已经缓冲了 18.9MB
    /// ```
    ///
    /// 读起来像"没网速"，实际是"已经下完了"。本字段是把它俩分开的**正面事实**：
    /// 它为真时，`stalled_sec` 大 + `est_bps` 为 0 是**预期**，[`is_starving`]
    /// 必须因此不成立，[`decide`] 必须因此不出任何换源/重开/降档动作。
    ///
    /// **判据的排除必须是显式的**（而不是"反正缓冲够深就不会触发"）：换源判据
    /// 里唯一挡着它的是缓冲水位守卫（`<4s`），而"整片已缓冲完 + 播到接近末尾"
    /// 时窗口会被消费吃掉、水位**真的会**掉到 4s 以下——那时旧代码会拿
    /// `vstall=600s`（其实是"下完了"）当死连证据去换源、并给健康 host 记失败分。
    pub whole_file_cached: bool,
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
    /// 宿主记忆的**链路吞吐估计**（bps，**估算值，不是测量值**）。
    ///
    /// 由宿主持有的 [`LinkThroughput`] 维护（只在窗口未满时采样，见那里的注释）；
    /// 窗口满时 [`effective_supply_bps`] 用它替代被背压钳住的
    /// [`Snapshot::supply_bps`] 去判升档。`None` = 尚无估计（源刚打开 / 刚换
    /// host / 衰减到底）→ 一律回落实测供给。
    ///
    /// **诊断展示必须标 `≈`**（日志/面板），它是估算值，不能当测量报给用户。
    pub link_estimate_bps: Option<f64>,
    /// **自适应层测得的线路能力**（bps）——
    /// [`crate::prefs::net_adaptive::supply_for_host`] 的返回值。
    ///
    /// 与 [`Snapshot::link_estimate_bps`] 的区别：那个是**宿主自己的**
    /// [`LinkThroughput`] EMA（只在窗口未满时采 `supply_bps`，绑当前源身份）；
    /// 这个是**选路层用独立探测连接**测出来的线路能力。
    ///
    /// ⚠️ **必须与 [`Snapshot::adaptive_host`] 配套**：这条值只对那个 host 有效；
    /// 只有它与 [`Snapshot::active_host`] 一致时才允许参与判据（见
    /// [`supply_sources`] 里"跨线路取小"的长注释——那是一个真实事故：
    /// 内核实测当前链路 20.29Mbps，却因为一次针对**别的 host** 的 4.03Mbps 探测
    /// 而判成"采用供给 4.03Mbps → 不升档"）。
    ///
    /// `None` = 未知（没测过 / 样本过期 >120s / host 反查不出选路名）——
    /// **未知一律跳过，绝不当充裕**。
    pub adaptive_supply_bps: Option<f64>,
    /// [`Snapshot::adaptive_supply_bps`] **所针对的 host**（空串 = 未知/不适用）。
    ///
    /// 存在的全部理由：让判据能回答"这条估计是不是**当下这条线路**的证据"。
    /// 内核的填窗实测属于当前 host，自适应的探测属于它自己测的那个 host；
    /// 两者不同源时取小 = 用不相干的测量否定当下真实能力。
    pub adaptive_host: String,
    /// 内核诊断槽给的**当前活跃 host**（本条流实际在用的那一个）。
    ///
    /// 用途：与 [`Snapshot::adaptive_host`] 做同源比对（见 [`supply_sources`]），
    /// 也是排查"换源之后判据读到的是谁"的锚点。
    pub active_host: String,
    /// 自适应层测得的首字节延迟（ms，`None` = 未知）。
    ///
    /// **不参与档位判据**（判据问的是"吞吐能不能喂饱需求"；延迟影响的是起播与
    /// seek 的等待，由缓冲与既有机制吸收）。它的用途只有两个：让"供给口径"
    /// 在诊断面板/日志里**可解释**，以及给口径分歧检查提供上下文。
    pub adaptive_latency_ms: Option<f64>,
    /// 需求（当前画质码率 + 音频码率，bps）。
    pub demand_bps: f64,
    /// 当前档位的**实测**视频码率（bps），宿主能拿到时填。
    ///
    /// 优先于 [`qn_demand_bps`] 的估算表：那张表把 1080P 记成 3.0Mbps，
    /// 而 B 站 1080P 实际常在 4~6Mbps。表值偏低会让 `ratio = supply/demand`
    /// 与 `buffer_sec` 一起虚高，于是 [`is_starving`] 的两个条件
    ///（ratio < 0.6 且缓冲 < 2s）**双双失效** —— 真正饿着的流被判成
    /// [`Action::Hold`]，缓冲在低位反复抖动（用户反馈的"一卡一顿"）。
    /// 宿主用 `content_length × 8 / duration` 算真实平均码率填入；
    /// 时长未知 / 未开流时为 `None`，回落估算表。
    pub measured_video_demand_bps: Option<f64>,
    pub current_qn: u64,
    pub max_qn: u64,
    /// 可用画质档位（qn, 名称），用于选降/升档目标。
    pub qualities: Vec<(u64, String)>,
    pub video: StreamSide,
    /// **视频「播放位置之前的已缓冲字节」** = `demux_cache_end − 播放位置换算字节`
    /// （播放位置字节 = `pos / duration × 视频流总长`，与 `measured_video_demand_bps`
    /// 同一套换算）。宿主取不到（时长或总长未知、未开流）时为 `None` → 该信号
    /// 不参与判定。
    ///
    /// 唯一用途：判定内核**前向预读窗口是否已满**（见 [`is_read_ahead_saturated`]）
    /// ——顺序长读改造后，这是能证明"供给 ≥ 需求"的正面证据（窗口满时 `est_bps`
    /// 被背压钳到消费速率，见 [`is_healthy`] 的长注释）。
    ///
    /// **口径必须取 `demux_cache_end`**，不能用控制条那条 `max_video_cache_end`
    /// 单调前沿：后者是 `max(demux_end, 整片预载桶 covered_until)` 且只增不减
    /// （宿主 `advance_cache_frontier`），① 掺入桶从 0 顺序预载的进度，seek 后
    /// 会指到旧位置；② 单调不回退，seek 回退后仍停在旧前沿 → 两处都会把
    /// "窗口已满"判成真。策略层算缓冲秒的 `window_bytes` 也坚持用 demux 窗，
    /// 同一口径。
    pub video_ahead_bytes: Option<u64>,
    /// 视频流的前向预读上限（字节）= 内核 `read_ahead_bytes`
    /// （`ERIKA_HTTP_READAHEAD_BYTES`；Erika 默认 4MiB，本程序 `main.rs` 设为
    /// 32MiB）。`0` = 未知 → 窗口满判定不成立（宁可不判，也不误判）。
    pub video_read_ahead_bytes: u64,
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
/// `video_demand_bps` 必须是**视频单流**的需求，调用方一律用
/// [`cur_video_demand_bps`]（实测优先、回落 `qn_demand_bps`）：`window_bytes`
/// 来自视频单流（音频有独立的 demux 窗与独立诊断槽），若除以含音频的总需求，
/// 1080P 下分母变成 3.256Mbps 而非 3.0Mbps，缓冲秒被低估约 8% —— 放大
/// [`is_starving`]、压制 [`is_healthy`]，等于偏激进降档，也与模块头
/// 「缓冲秒 = demux 缓冲窗字节 / **画质**需求字节速率」的口径不符。
/// `video_demand_bps` 为 0（未就绪）时视为无穷。
pub fn buffer_sec(video: &StreamSide, video_demand_bps: f64) -> f64 {
    let bytes_per_sec = video_demand_bps / 8.0;
    if !(bytes_per_sec.is_finite()) || bytes_per_sec <= 0.0 {
        return f64::INFINITY;
    }
    video.window_bytes as f64 / bytes_per_sec
}

/// 饥饿判定（四要素同时成立才算真饥饿，宿主据此累计 starving_ticks）：
/// 1. 过了起速宽限（刚开播/刚换源的爬坡期不算）；
/// 2. **本片还没完整缓冲**（`video.whole_file_cached == false`）；
/// 3. 供给 < 0.6× 需求（"慢"——这是降档的触发条件，不要求源死）；
/// 4. 视频缓冲见底（<2s）。
/// 注意：**不要求 source_idle（在飞=0/停滞≥8s）**。旧逻辑要求源空闲，
/// 会漏掉「慢而仍在产」的弱网——那恰恰是最该降档的场景（降档减需求、
/// 缓冲回填，比重开/换源便宜）。「死源」由双流对照判据交给 `SwitchHost`
/// 优先处理，二者优先级在 `decide` 里已排好，不会冲突。
///
/// ## 第 2 要素为什么必须显式写出来（真机事故 2026-09-15）
///
/// 「整片已缓冲完」时网络前沿不再前进：`est_bps → 0` 使第 3 要素恒成立，
/// 而播到接近片尾时 demux 窗口被消费吃掉、第 4 要素（缓冲 <2s）**也会成立**
/// ——两条判据同时落地，于是一条完全健康的下载（真实原因是"已经下完了"）
/// 被判成"网络慢"：面板弹「网络较慢」、自动降档到最低档、甚至去换源。
/// `stalled_sec` 涨到几百秒这一条在这里是**假证据**：没有字节到达是因为
/// **不需要**字节，不是因为字节来不了。
pub fn is_starving(s: &Snapshot) -> bool {
    s.since_open_sec >= RAMP_GRACE_SEC
        && !s.video.whole_file_cached
        && s.supply_bps < STARVE_RATIO * s.demand_bps
        && buffer_sec(&s.video, cur_video_demand_bps(s)) < STARVE_BUFFER_SEC
}

/// **前向预读窗口是否已满**（内核进入了背压状态）。
///
/// 语义来自内核 2026-09-03 的"顺序长读"改造（`Erika/crates/erika/src/source.rs`）：
/// 源维护一个 `read_ahead` 字节的前向窗口（`StreamBuffer::front_len = write_pos
/// − consumed`），读线程只在 `front_len < front_cap` 时读 socket
/// （`StreamBuffer::has_space()`）；窗口填满就**停止读**——`sequential_reader_loop`
/// 的"背压本体"：不 read、不断连接、不发请求，socket 接收缓冲填满后 TCP 窗口
/// 收缩，服务端自己减速。
///
/// **这是一个正面的健康信号**：前向窗口是消费驱动的。只要到达速率低于消费
/// 速率，`front_len` 就会被消费吃掉、背压解除、读线程重新全速读——窗口**不可能
/// 维持在满水位**。所以窗口满 ⟹（在这段时间里）到达速率 ≥ 消费速率 = 需求，
/// 即**供给 ≥ 需求**。注意这是**下界证据**：它证明"跟得上"，不证明"有多少富余"
/// ——"能带得动更高档位"是另一个问题，见 [`upshift_target`] 的注释。
///
/// 判据用宿主填的 [`Snapshot::video_ahead_bytes`]（`demux_cache_end − 播放位置
/// 字节`）与 [`Snapshot::video_read_ahead_bytes`]：前者 ≥0.9×后者即视为已满。
/// 两侧任一未知（`None` / `0`）都不成立——宁可不判满，也不误判。
pub fn is_read_ahead_saturated(s: &Snapshot) -> bool {
    if s.video_read_ahead_bytes == 0 {
        return false;
    }
    match s.video_ahead_bytes {
        Some(ahead) => ahead as f64 >= s.video_read_ahead_bytes as f64 * READ_AHEAD_SATURATED_RATIO,
        None => false,
    }
}

/// 供给判定的**三源分解**（bps）。`None` = 该源**未知**（判据一律跳过它）。
///
/// 三源的语义（详细理由见 [`effective_supply_bps`]）：
/// * `measured` —— 内核 `est_bps` ×8（**当前这条流**的实测到达速率）；
/// * `memory`   —— 宿主 [`LinkThroughput`] 的填窗期 EMA（**估算**）；
/// * `adaptive` —— 选路层独立探测出的线路能力（**估算**，跨会话）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SupplySources {
    pub measured: Option<f64>,
    pub memory: Option<f64>,
    pub adaptive: Option<f64>,
}

/// 最近一次供给判定的结果（**只给诊断看**：面板"供给口径（统一）"行与
/// `net_adaptive` 的口径分歧检查）。
///
/// 记录动作发生在 [`effective_supply_bps`] 里，但**它不参与任何判定**：
/// 记录的失败（锁中毒）被吞掉、只取最后一次，策略行为不受影响。
#[derive(Debug, Clone, PartialEq)]
pub struct SupplyDecision {
    pub sources: SupplySources,
    /// 最终采用的值（bps）。
    pub chosen: f64,
    /// 判定时前向预读窗口是否已满（决定"实测值算不算可用源"）。
    pub saturated: bool,
    /// 判定时**本片是否已完整缓冲**（[`StreamSide::whole_file_cached`]）。
    ///
    /// 面板读它决定"升降档采用"那一栏该显示 `X.X Mbps` 还是`已完整缓冲`：
    /// 整片下完后判据采用的供给必然是 0，把它显示成 `0.0 Mbps` 就是
    /// 把"不需要"说成"没有了"。
    pub whole_file_cached: bool,
    /// 判定时内核给的当前活跃 host（空 = 未知）。
    pub active_host: String,
    /// 自适应估计所针对的 host（空 = 无估计/未知）。
    pub adaptive_host: String,
    /// 自适应估计**存在但被 host 校验挡下**（跨线路，不允许压制当前实测）。
    /// 面板/日志据此确认"跨线路压制"确实没有发生。
    pub adaptive_gated: bool,
}

static LAST_SUPPLY: Mutex<Option<SupplyDecision>> = Mutex::new(None);

/// 最近一次 [`effective_supply_bps`] 的三源分解（`None` = 还没算过）。
pub fn last_supply_decision() -> Option<SupplyDecision> {
    // `SupplyDecision` 含 host 字符串（不再是 Copy）→ 取一份克隆给调用方
    // （每个 500ms tick 只写一次、面板每次重绘读一次，代价可忽略）。
    LAST_SUPPLY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// 把一个"能力估计"过滤成可用源：`None` / 非有限 / 非正 一律视为**未知**。
fn usable_estimate(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x > 0.0)
}

/// 取所有**可用**源里的最小者（未知一律跳过；全都未知 → `None`）。
fn min_available(sources: &[Option<f64>]) -> Option<f64> {
    sources
        .iter()
        .copied()
        .flatten()
        .filter(|v| v.is_finite() && *v > 0.0)
        .reduce(f64::min)
}

/// 拆出本次判定的三源（每源的"可用性"判定就在这一处，[`effective_supply_bps`]
/// 与诊断面板共用同一份口径）。
///
/// **可用性取决于窗口满不满**（这是既有两个分支语义的直译，不是新发明的规则）：
/// * 窗口**未满** → 实测可用（读线程在全力读，`est_bps` 就是到达速率），
///   记忆估计**不可用**（它是历史 EMA，拿去压低当下真值没有依据）；
/// * 窗口**已满** → 实测**不可用**（被背压钳成消费速率），记忆估计可用。
/// * 自适应估计：**只在它针对的 host 就是当前活跃 host 时可用**（见下）。
///
/// ## ⚠️ 「跨线路取小」是本文件修过的一个真实事故，别再放开
///
/// 真机日志（release，播放 67.5s/774s）：
///
/// ```text
/// [policy] ratio=1.15 buf=87.5s 前向窗口已满  链路吞吐≈20.29 Mbps（估算）
///          自适应估计=4.03Mbps（延迟 148ms）  采用供给 4.03Mbps -> Hold
/// ```
///
/// 内核填窗实测**当前 host** 能跑 20.29Mbps，自适应却给了一个 4.03Mbps —— 那两个
/// 数压根不是一回事：前者是"当下这条链路"的证据，后者是**另一次探测（另一条
/// host / 另一次连接）**的结果。取小等于**用一个不相干的测量否定当下真实能力**，
/// 代价是"高带宽下永远升不了档"（用户看到画质上不去），而且完全不可解释。
///
/// 因此规则收紧为：**先比对 host，同源才允许保守取小**。
/// * host 相同 → 同一条线路的两种测法，取小有意义（保留既有保守语义）；
/// * host 不同 / 任一为空（未知）→ **不得**用它压制当前实测——它最多作为
///   "下次开播选路"的参考（那条路径读 `net_adaptive` 自己的排名，与本函数无关）。
pub fn supply_sources(s: &Snapshot) -> SupplySources {
    let saturated = is_read_ahead_saturated(s);
    SupplySources {
        measured: (!saturated && s.supply_bps.is_finite()).then_some(s.supply_bps),
        memory: if saturated {
            usable_estimate(s.link_estimate_bps)
        } else {
            None
        },
        adaptive: same_host_estimate(s),
    }
}

/// 自适应源是否可用：**它必须针对当前活跃 host**（跨线路一律不可用）。
///
/// 判据全部集中在这里，[`supply_sources`] 与诊断展示共用；单测直接打这个函数
/// （`adaptive_estimate_*` 三条用例）。
fn same_host_estimate(s: &Snapshot) -> Option<f64> {
    let v = usable_estimate(s.adaptive_supply_bps)?;
    host_matches(&s.active_host, &s.adaptive_host).then_some(v)
}

/// **供给判定的唯一口径**（升档 [`upshift_target`] / [`qn_fits`] / 缓冲与健康
/// 判定都经它）。
///
/// ## 三源保守取小，未知一律跳过
///
/// ```text
/// 窗口未满 → min(实测, 自适应估计)        // 实测是当下真值；自适应若更低则保守压低
/// 窗口已满 → min(记忆估计, 自适应估计)    // 实测被背压钳住 → 换成两个"能力估计"取小
/// 可用源全空 → 回落实测原始值（= 既有行为，宁可不升档）
/// ```
///
/// 每源的可用性判定集中在 [`supply_sources`]（那里也解释了"为什么记忆估计在
/// 窗口未满时不可用"）。**为什么保守取小**：高估的后果是"升档后饿死"（用户看到
/// 反复升降档、真卡顿），低估的后果只是"少升一档"（画面比能给的略低，但流畅）。
/// 两者代价不对称，所以宁可取小。**`None` 不是"充裕"**：任何一个源未知就跳过它，
/// 全都未知时退回实测原始值——绝不因为"没数据"就放行升档。
///
/// **适用范围**：本函数服务的是"**这条链路有多大能力**"这类判断——升档
/// [`upshift_target`]、[`qn_fits`]（升/降档的共同门槛）、[`qn_fits`] 的调用方。
/// 而"**现在还活着吗**"这类判断（[`is_starving`] 的 ratio、[`SUPPLY_DEAD_BPS`]
/// 的死源线）**仍读实测 [`Snapshot::supply_bps`]**：那些场景下窗口不可能满
/// （饥饿与窗口满互斥，见 [`is_read_ahead_saturated`] 的说明），实测是当下真值，
/// 拿"能力估计"去判"现在够不够"反而会把"此刻卡了"判成"没卡"。
pub fn effective_supply_bps(s: &Snapshot) -> f64 {
    let decision = supply_breakdown(s);
    // 诊断留证（不参与判定）：面板与口径分歧检查据此看到"policy 实际用了哪个"，
    // 以及"自适应估计是否因为 host 不同而被挡下"。
    *LAST_SUPPLY.lock().unwrap_or_else(|p| p.into_inner()) = Some(decision.clone());
    decision.chosen
}

/// 由快照算出本次供给判定的**完整结果**（**纯函数**：三源分解 + 采用值 +
/// host 校验痕迹）。
///
/// [`effective_supply_bps`] = "算它 + 记一份留证"；单测直接打这个函数——进程级
/// 留证（[`last_supply_decision`]）会被**并行**跑的其他用例覆盖，拿它断言就是
/// 不稳定的测试（踩过一次）。
pub fn supply_breakdown(s: &Snapshot) -> SupplyDecision {
    let src = supply_sources(s);
    let saturated = is_read_ahead_saturated(s);
    let chosen = min_available(&[src.measured, src.memory, src.adaptive]);
    let out = match chosen {
        Some(v) => v,
        // 三源全未知（含"窗口满 + 两个能力估计都没有"）：退回实测原始值，
        // 与引入自适应源之前**逐位一致**（非有限值按 0 处理，方向同样是"不升档"）。
        None => {
            if s.supply_bps.is_finite() {
                s.supply_bps.max(0.0)
            } else {
                0.0
            }
        }
    };
    let adaptive_gated =
        usable_estimate(s.adaptive_supply_bps).is_some() && src.adaptive.is_none();
    SupplyDecision {
        sources: src,
        chosen: out,
        saturated,
        whole_file_cached: s.video.whole_file_cached,
        active_host: s.active_host.trim().to_string(),
        adaptive_host: s.adaptive_host.trim().to_string(),
        adaptive_gated,
    }
}

/// 源身份指纹：宿主每 tick 算一次，交给 [`LinkThroughput::observe`]。
///
/// URL / 当前活跃 host / host 代数任一变化都改变指纹 ⇒ 估计器立刻失效重学
/// （换源、换 host、重开都会命中）。**必须包含 `active_host` 与 `host_epoch`**：
/// 内核换 host 时宿主提交的 URL 可以一个字节都不变（候选 URL 是内核自己切的），
/// 只看 URL 会让"新 host"沿用旧 host 的吞吐估计。
pub fn source_identity(url: Option<&str>, active_host: &str, host_epoch: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    url.unwrap_or("").hash(&mut hasher);
    active_host.hash(&mut hasher);
    host_epoch.hash(&mut hasher);
    hasher.finish()
}

/// 诊断文本：「链路吞吐（估算）」。
///
/// **估算值不能当测量报给用户**：`≈` 前缀与"估算"字样只在本函数里实现一处，
/// 日志与诊断面板共用它——避免某个展示路径漏标，让用户把估计当成实测速度。
///
/// `None`（尚未学到 / 刚换源 / 衰减到底）时给 `—（尚无估计）`，判据此时回落
/// 实测供给（见 [`effective_supply_bps`]）。
pub fn link_estimate_label(bps: Option<f64>) -> String {
    match bps.filter(|v| v.is_finite() && *v > 0.0) {
        Some(v) => format!("≈{:.2} Mbps（估算）", v / 1_000_000.0),
        None => "—（尚无估计）".to_string(),
    }
}

/// 「采用供给」的展示文案——**判据实际采用的那个值**该怎么念给用户看。
///
/// 与 [`link_estimate_label`] 同一个纪律：**措辞只在本函数里实现一处**，
/// `[policy]` 日志行与诊断面板共用，避免某条展示路径漏改。
///
/// ## 为什么不能直接打 `{:.2}Mbps`（真机事故 2026-09-15）
///
/// 整片缓冲完时供给必然是 0（后边没有要下载的字节了），旧文案打出
/// `采用供给0.00Mbps`——用户读到的是"**没有网速**"，而事实是"**已经下完了**"
/// （那一行同时写着 `vstall=606s` 与 `缓冲 前沿18.9/19MB`）。同样的数字，
/// 两种读法指向完全相反的行动（换源/重开 vs 什么都不用做）。
/// 所以这里把「不需要」显式说出来，绝不把它显示成「没有了」。
///
/// `bps` 由调用方传入（就是判据那次算出的 [`effective_supply_bps`]）：
/// 本函数只负责措辞，**不再重算**——重算会多写一次进程级诊断留证，
/// 且可能与判据实际采用的那份不是同一次结算。
pub fn adopted_supply_label(s: &Snapshot, bps: f64) -> String {
    if s.video.whole_file_cached {
        return "已完整缓冲".to_string();
    }
    format!("{:.2}Mbps", bps.max(0.0) / 1_000_000.0)
}

/// 「填窗期实测的链路吞吐」估计器（宿主持有，每个 poll tick（500ms）更新一次）。
///
/// ## 为什么必须有它
/// 顺序长读内核下，前向窗口一满读线程就停读 socket（见
/// [`is_read_ahead_saturated`]），`est_bps` 随之被**消费速率**钳住——窗口满时
/// 它只能证明"跟得上当前档"，**证明不了**"带得动更高档"。而升档判据
/// （[`upshift_target`] 的分层门槛、[`qn_fits`]）问的正是后者，于是高带宽链路
/// 在窗口满的稳态里永远升不了档：1080P 场景下被钳住的供给 ≈3.26Mbps
/// （3.0M 视频 + 0.256M 音频）< 3.84Mbps 分层门槛 → [`upshift_target`] 恒 `None`。
///
/// 本估计器只采**窗口未满**时的 `supply_bps`：那时客户端在全力读，`est_bps` 是
/// 真实链路吞吐。窗口满时**不采样**（那时的值是消费速率，会污染估计），只在
/// 长时间无采样后按 [`THROUGHPUT_STALE_GRACE_TICKS`] /
/// [`THROUGHPUT_STALE_DECAY_PER_TICK`] 过期衰减。
///
/// ## 为什么不会"升档 → 饿死 → 降档"来回抖
/// 1. **升档仍受既有防抖约束**：`healthy_ticks ≥ 60`（30s 连续充裕）+ 距上次
///    升档 ≥120s + 距上次降档 ≥120s（见 [`decide`] 第 4 步）；估计再高也不能连升。
/// 2. **升档后被证伪会立刻改口**：升上去若饿死，走的是降档路径，宿主在那里调
///    [`LinkThroughput::penalize`]（估计减半，且**不超过降档时实测供给的 1.5 倍**
///    ——一次就把虚高拉回现实）。下一次升档又要求 30s 连续健康 + 120s 冷却，
///    而打折后的估计通常已低于分层门槛 → 直接 `None`，要再升必须重新观测到
///    更高的填窗吞吐（真·重新具备条件）。
/// 3. **下降比上升更贴近现实**：链路变差时窗口先被吃掉（到达 < 消费 ⟹ 不满），
///    立即有采样接上下行系数；不必等到饿死才修正。
/// 4. **窗口满期间不衰减**：避免"链路没问题、只是窗口一直满"被错当成"链路变差"
///    而反复下调估计——那才是真正的乒乓来源。
///
/// ## 采样条件（逐条）
/// - 诊断不可信（`!diag_trusted`）→ 完全不采信（多窗口/直播并存时槽里是别人的数字）；
/// - 窗口满 → 不采样（可能触发过期衰减）；
/// - `seek_locked` → 不采样（窗口刚被丢弃/重建，读数无意义）；
/// - 起速宽限内（`since_open_sec < RAMP_GRACE_SEC`）→ 只上不下（慢启动低值不算证据）；
/// - 其余 → 非对称 EMA：上行 [`THROUGHPUT_ATTACK`]、下行 [`THROUGHPUT_RELEASE`]。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkThroughput {
    /// 当前估计（bps）。`<= 0.0` = 未知（[`LinkThroughput::estimate_bps`] 返回 `None`）。
    est_bps: f64,
    /// 累计有效采样次数（诊断）。
    samples: u32,
    /// 距上次有效采样的 tick 数：驱动过期衰减。
    stale_ticks: u32,
    /// 被"升档后饿死 → 降档"证伪的次数（诊断：估计偏高的证据）。
    penalized: u32,
    /// 当前源身份（见 [`source_identity`]）；变化即整份失效。
    source_key: u64,
}

impl Default for LinkThroughput {
    fn default() -> Self {
        Self::new()
    }
}

impl LinkThroughput {
    pub const fn new() -> Self {
        Self {
            est_bps: 0.0,
            samples: 0,
            stale_ticks: 0,
            penalized: 0,
            source_key: 0,
        }
    }

    /// 当前估计（bps）：`None` = 未知（尚未学到 / 已衰减到下限 / 刚失效）。
    pub fn estimate_bps(&self) -> Option<f64> {
        (self.est_bps.is_finite() && self.est_bps > 0.0).then_some(self.est_bps)
    }

    /// 累计有效采样次数（诊断）。
    pub fn samples(&self) -> u32 {
        self.samples
    }

    /// 「升档后饿死 → 降档」把估计证伪的次数（诊断：估计过高的证据）。
    pub fn penalized(&self) -> u32 {
        self.penalized
    }

    /// 每 tick 调用一次：喂本 tick 的观测并推进估计。
    ///
    /// `source_key` 由 [`source_identity`] 算得——源 / host 变化即整份失效重学。
    pub fn observe(&mut self, source_key: u64, s: &Snapshot) {
        // 源身份变化（换源 / 换 host / 重开）→ 整份作废。
        if source_key != self.source_key {
            self.source_key = source_key;
            self.clear();
            self.penalized = 0;
        }
        // 诊断不可信：不采样、也不衰减——拿别人的数字学"我的链路"比不学更糟。
        if !s.diag_trusted {
            return;
        }
        // 窗口满 = 暂时没有链路信息：不采样，只在超过宽限后缓慢过期。
        if is_read_ahead_saturated(s) {
            self.stale_ticks = self.stale_ticks.saturating_add(1);
            if self.stale_ticks > THROUGHPUT_STALE_GRACE_TICKS {
                self.est_bps *= THROUGHPUT_STALE_DECAY_PER_TICK;
                self.normalize();
            }
            return;
        }
        // seek 锁定期：窗口刚被丢弃/重建，此时供给读数与链路容量无关。
        if s.seek_locked {
            return;
        }
        let sample = s.supply_bps;
        if !sample.is_finite() || sample <= 0.0 {
            return;
        }
        self.stale_ticks = 0;
        self.samples = self.samples.saturating_add(1);
        if self.est_bps <= 0.0 {
            self.est_bps = sample;
        } else if sample >= self.est_bps {
            self.est_bps += (sample - self.est_bps) * THROUGHPUT_ATTACK;
        } else if s.since_open_sec >= RAMP_GRACE_SEC {
            // 起速宽限内只上不下：TCP 慢启动 / 请求刚发出的低值是爬坡，不是
            // "链路差"的证据；宽限一过它才有资格把估计拉下来。
            self.est_bps += (sample - self.est_bps) * THROUGHPUT_RELEASE;
        }
        self.normalize();
    }

    /// **升档被证伪**（升上去之后饿死 → 降档）：估计偏高，立刻下调。
    ///
    /// 由宿主在**降档动作**的执行路径上调用（见 `window/player.rs` 的
    /// `Action::Downshift` 分支），传入降档那一刻的**实测供给**。两条限制取更小者：
    ///
    /// 1. 减半（[`THROUGHPUT_PENALTY`]）：单次饥饿未必等于"容量就那么低"，
    ///    留一点余量；
    /// 2. 不得超过「实测供给 × [`THROUGHPUT_PENALTY_CEILING`]」：降档时窗口必然
    ///    **不满**（饥饿要求缓冲 <2s，与窗口满互斥）⟹ 那一刻的实测供给是**可信的
    ///    到达速率**，容量就在它附近。**只做减半时，虚高的历史峰值要连抖 5~6 次
    ///    才掉到门槛之下**（用户看到的正是反复的「升-饿-降」）；这条一次就把估计
    ///    拉回现实。
    ///
    /// 打折后估计通常已低于分层门槛 → [`upshift_target`] 直接 `None`，要再升
    /// 必须先重新观测到更高的填窗吞吐（真·重新具备条件）。
    pub fn penalize(&mut self, observed_supply_bps: f64) {
        self.penalized = self.penalized.saturating_add(1);
        if self.est_bps <= 0.0 {
            return;
        }
        let halved = self.est_bps * THROUGHPUT_PENALTY;
        let ceiling = if observed_supply_bps.is_finite() && observed_supply_bps > 0.0 {
            observed_supply_bps * THROUGHPUT_PENALTY_CEILING
        } else {
            f64::INFINITY
        };
        self.est_bps = halved.min(ceiling);
        self.normalize();
    }

    /// 显式失效（换 host / 整流重开等宿主自己知道的链路变化点）。
    ///
    /// [`LinkThroughput::observe`] 的指纹检查是兜底（指纹只看 URL / `active_host`
    /// / `host_epoch`）；宿主在动作点上再显式调一次，可保证"同一 tick 内刚执行的
    /// 换源/重开不会拿旧链路的估计判下一跳"。
    pub fn reset(&mut self) {
        self.clear();
    }

    fn clear(&mut self) {
        self.est_bps = 0.0;
        self.samples = 0;
        self.stale_ticks = 0;
    }

    /// 低于 [`THROUGHPUT_MIN_BPS`] 的残值统一归零（= 未知），避免继续参与判据。
    fn normalize(&mut self) {
        if !self.est_bps.is_finite() || self.est_bps < THROUGHPUT_MIN_BPS {
            self.est_bps = 0.0;
        }
    }
}

/// 充裕判定（宿主据此累计 healthy_ticks）。**两条通路，任一成立即算充裕**：
/// 1. 实测供给 ≥1.3× 需求 **且** 视频缓冲 ≥12s（原判据，语义不变）；
/// 2. **前向预读窗口已满**（[`is_read_ahead_saturated`]）。
///
/// ## 为什么必须有第 2 条：新内核下 `est_bps` 会系统性失真
///
/// 供给信号 `supply_bps` 来自 Erika 的 `est_bps`（源内 2s EMA，字节/秒 ×8），
/// 而 `est_bps` 的差分基准是**线路上真实到达的字节总量**。顺序长读 + 环形缓冲 +
/// 背压改造之后，窗口一满读线程就不读了（见 [`is_read_ahead_saturated`]），
/// 到达量随之被**消费速率钳住**：demux 消费多少，读线程才补多少。于是
/// `est_bps` 的差分收敛到 **demux 消费速率 ≈ 当前档位需求**，**链路真实余量
/// 不再出现在任何字段里**。结果判据 1（`supply ≥ 1.3× demand`）在网络完全
/// 够用时反而不成立——自动升档的准入门槛被永久封死（用户可见缺陷：画质永远
/// 不升）。改造前（每 256KB 一段、按需补段）不存在这个钳制，`est_bps` 反映
/// 的是链路吞吐，所以旧判据当时是对的——**这条注释就是防止后人再踩回去**。
///
/// 由此得到本函数的结构：判据 1 负责"有余量"（升档要的是这个），判据 2 负责
/// "至少跟得上"（防止失真把健康态判死）。判据 2 不叠加 12s 缓冲门槛：窗口满
/// 本身就蕴含"已缓冲 ≥0.9×read_ahead"，再按**码率**换算一个秒数门槛，会在
/// 高码率档位重新卡死（32MiB ÷ 24Mbps ≈ 10.7s < 12s）。
///
/// `demand_bps > 0` 是必要守卫：需求为 0 时 [`buffer_sec`] 返回 `INFINITY`
/// （语义是"未就绪"），`INFINITY >= 12s` 恒真会把未就绪误判成"余粮充足"
/// → 触发升档。虽然当前 `demand_bps` 恒含 `AUDIO_DEMAND_BPS` 不会为 0，
/// 但该守卫让本函数对输入自洽，不依赖调用方的不变量。
pub fn is_healthy(s: &Snapshot) -> bool {
    if s.demand_bps <= 0.0 || s.since_open_sec < RAMP_GRACE_SEC {
        return false;
    }
    is_read_ahead_saturated(s)
        || (s.supply_bps >= HEALTHY_RATIO * s.demand_bps
            && buffer_sec(&s.video, cur_video_demand_bps(s)) >= HEALTHY_BUFFER_SEC)
}

/// 「供给已恢复」判定（宿主据此累计 `recovered_ticks`，仅用于**清除**
/// 「网络较慢」提示）。
///
/// 必须与 [`is_healthy`] 分开：后者是升档专用判据，要求 1.3× 富余 + 12s
/// 缓冲；而 B 站 CDN 单连接按 ≈1× 码率限速，**稳态 ratio≈1.0 就是健康**。
/// 若用 `healthy_ticks` 做清除条件，稳态下该计数恒为 0，提示一旦显示就
/// 再也清不掉（用户可见缺陷）。清除只需要「供给够得上消耗」。
///
/// **`est_bps` 的失真同样会打到这条判据**：窗口满时 `est_bps` ≈ 消费速率，
/// 而 `demand_bps` 是"实测平均码率 + 固定 256K 音频"，两者可以差出几个百分点
/// 且方向不定（音频常量本就高于 B 站常见的 128~192K），比值可能长期
/// `< 1.0` → 提示再也清不掉。因此这里同样接受 [`is_read_ahead_saturated`]
/// 作为"供给够得上消耗"的证据：窗口满 ⟹ 供给 ≥ 需求，与显示条件
/// （[`is_starving`] 要求缓冲 <2s）天然互斥，不会造成显示/清除抖动。
pub fn is_recovered(s: &Snapshot) -> bool {
    s.demand_bps > 0.0
        && s.since_open_sec >= RAMP_GRACE_SEC
        // **整片已缓冲完 = 供给必然够得上消耗**（后边已经没有要下载的字节了）：
        // 此时 `supply_bps` 贴 0，若不给这条通路，「网络较慢」提示一旦显示就
        // 再也清不掉（`is_healthy` 同样不会成立）。
        && (s.video.whole_file_cached
            || is_read_ahead_saturated(s)
            || s.supply_bps >= s.demand_bps)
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
/// `window/player.rs` 的 `supply_bps` 构造）。本函数早期写成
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
///
/// ⚠️ **与 [`is_healthy`] 第 2 条通路配套的判据（2026-09-03 修正）**：
/// 顺序长读内核下，窗口满时 `supply_bps` 只反映消费速率（≈需求，见
/// [`is_healthy`] 的长注释），拿它判"能不能带得动更高档"会**恒答"不能"**
/// （1080P 稳态 ≈3.26Mbps < 3.84Mbps 门槛 → 本函数恒 `None`，高带宽下画质永不
/// 自动提升）。因此本函数与 [`qn_fits`] 改用 [`effective_supply_bps`]：
/// **窗口未满**时仍是实测供给（行为与修正前逐位一致，那时 `est_bps` 是真实
/// 链路吞吐）；**窗口已满**时改用宿主记忆的填窗期吞吐 [`LinkThroughput`]
/// （`Snapshot::link_estimate_bps`，诊断里标 `≈`）。
///
/// 只靠"窗口满"（[`is_healthy`] 第 2 条）不足以升档：那是"跟得上当前档"的
/// 下界证据，而升档要的是"有余量"。所以两道门都保留——分层门槛与 `qn_fits`
/// 现在读同一个有效吞吐。
fn upshift_target(s: &Snapshot) -> Option<u64> {
    let supply = effective_supply_bps(s);
    let cap = if supply >= 16.0 * 1_000_000.0 {
        u64::MAX
    } else if supply >= 3.84 * 1_000_000.0 {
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
        .filter(|q| qn_fits(*q, s) && qn_demand_bps(*q) + AUDIO_DEMAND_BPS <= supply)
        .max()
}

/// 档位需求是否被当前供给覆盖（0.75 余量）。
///
/// 供给取 [`effective_supply_bps`]：窗口未满时 = 实测供给（**降档路径走的正是
/// 这一支**——真饥饿要求视频缓冲 <2s，而"窗口满"要求前向余量 ≥0.9×read_ahead
/// （本程序 32MiB ⇒ ≥28.8MiB），同一份快照上不可能同时成立，所以降档路径上
/// 本函数的行为与修正前逐位一致）；窗口满时 = 宿主记忆的链路吞吐。
fn qn_fits(qn: u64, s: &Snapshot) -> bool {
    qn_demand_bps(qn) <= effective_supply_bps(s) * 0.75
}

/// 按 qn 粗估播放码率需求（bps）。B 站 DASH 实际码率随视频源波动，
/// 此表是**兜底估算**：当前档位只要宿主持有实测值（`content_length × 8 /
/// duration`）就优先走 [`cur_video_demand_bps`]；本表仍用于 ① 实测不可用的
/// 场合（时长未知 / 未开流 / 值超界被钳掉）、② 挑选升/降档目标（那些档位
/// 还没下载，没有实测值）。取典型值：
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

/// 当前档位的视频需求：**实测优先**，拿不到时回落 [`qn_demand_bps`] 估算表。
///
/// 只用于"当前正在播的这一档"。选升/降档目标（[`upshift_target`]）仍走估算表
/// —— 那些档位还没下载，没有实测值可算。
pub fn cur_video_demand_bps(s: &Snapshot) -> f64 {
    s.measured_video_demand_bps
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| qn_demand_bps(s.current_qn))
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
        // **整片已缓冲完 → 供给 0 是"下完了"，不是"断网"**：此时位置冻结是
        // 解码/渲染或播放结束的问题，重开一次源要丢掉全部缓冲从头爬坡，
        // 是纯粹的体验倒退（见 [`StreamSide::whole_file_cached`]）。
        && !s.video.whole_file_cached
    {
        return Action::ReopenFrozen;
    }
    // —— 2. 换 host：双流对照判据 ——
    // 视频流停滞而音频流在涨 = 用户整体网络是好的，只是视频这条 host
    // 死了/卡了 → 换下一个候选（零缓存丢失，无感）。双流皆停 = 整体
    // 断网，换了也没用，不动作（等网络恢复或走降档/重开）。
    // ⚠️ 必须同时要求"视频缓冲真的见底"：`stalled_sec` 只说明"字节没涨"，
    // 而 Erika 的预取窗口**填满后会合法地停止产字节**（窗口上界
    // `cache_end + read_ahead`，见 `Erika/src/source.rs`）——此时视频字节不涨
    // 而音频（窗口 2MB，秒数尺度大得多）可能仍在涨。双流对照判据会把
    // "窗口已满"误判成"视频 host 死了"，于是每 10 秒空转一次换 host，并给
    // 健康 host 记失败分污染下次排序（`docs/research/playback-starvation-rootcause.md`
    // 的"卡顿根因 6"）。加上缓冲水位守卫后，只有"字节停了**且**余粮不足"
    // 才算真死。缓冲充足时字节不涨是好事（已经预读够了），不该动它。
    if s.candidate_count >= 2
        && s.since_open_sec >= RAMP_GRACE_SEC
        && s.video.stalled_sec >= HOST_DEAD_VIDEO_STALLED_SEC
        && s.audio.stalled_sec < HOST_ALIVE_AUDIO_STALLED_SEC
        && buffer_sec(&s.video, cur_video_demand_bps(s)) < HOST_DEAD_MAX_BUFFER_SEC
        && s.since_switch_ms >= SWITCH_HOST_COOLDOWN_MS
        // **整片已缓冲完 → 视频"字节不涨"是"不需要再下"**（真机 `vstall=596s`
        // 配 `前沿18.9/19MB`）。这条守卫**必须显式存在**：双流对照判据原本只
        // 挡"缓冲充足"（<4s 水位），而播到接近片尾时 demux 窗口被消费吃掉、
        // 水位真的会掉到 4s 以下——那时音频流若恰好还在涨（`astal < 2s`），
        // 判据就会拿"下完了"当死连证据换源，并给健康 host 记失败分污染排序。
        && !s.video.whole_file_cached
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
        // 的：此时 is_starving 为真 → 与 is_healthy 互斥（**缓冲侧**互斥：
        // is_starving 要求视频缓冲 <2s（1080P 约 750KB 播放量），而 is_healthy
        // 要么要求 ≥12s、要么要求前向窗口已满 ≥0.9×read_ahead（本程序
        // `main.rs` 固定 32MiB ⇒ ≥28.8MiB），差两个数量级，同一份快照上不可能
        // 同时成立），第 4 步升档不可能成立，最终落到第 5 步显示提示
        //（notice_active 去重后每轮只显示一次）。
    }
    // —— 4. 升档：充裕持续 30s + 距上次升档 120s + 距上次降档 120s ——
    //
    // **两道门读不同的量，别混淆**：
    // · 「充裕」= `is_healthy`（窗口满时走"前向窗口已满"那条通路，见那里的长注释）
    //   ——它只证明"跟得上**当前**档"；
    // · 「带不带得动更高档」= `upshift_target`，它读 [`effective_supply_bps`]：
    //   窗口**满**时用"能力估计"（`Snapshot::link_estimate_bps` 宿主记忆的填窗
    //   吞吐 与 `Snapshot::adaptive_supply_bps` 自适应层的独立探测结果**取小**），
    //   窗口**未满**时用实测供给（与引入该函数之前逐位一致）。
    // 修复的正是"窗口满时拿被背压钳住的供给去判升档 → 恒 None → 画质永不升"。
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
            // 基准 = 「还在下载中」：既有用例的语义都建立在"字节不涨 = 有事发生"
            // 之上，所以默认必须是 false（整片已缓冲完的形态由专门用例覆盖）。
            whole_file_cached: false,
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
            // 基准快照**不带链路吞吐估计**（宿主尚未学到 / 已失效）：窗口满时
            // `effective_supply_bps` 会回落到实测 `supply_bps`，既有用例语义不变。
            link_estimate_bps: None,
            // 自适应源默认未知（`None` 且 host 为空）：既有用例因此与引入它之前
            // **逐位一致**（未知一律跳过，绝不参与判据）。
            adaptive_supply_bps: None,
            adaptive_host: String::new(),
            active_host: String::new(),
            adaptive_latency_ms: None,
            demand_bps: demand,
            measured_video_demand_bps: None,
            current_qn: 80,
            max_qn: 116,
            qualities: vec![(116, "1080P60".into()), (80, "1080P".into()), (64, "720P".into()), (32, "480P".into()), (16, "360P".into())],
            // 2MB / 375KB/s ≈ 5.3s，与上面注释的"缓冲 5s"一致
            video: side(2_000_000, 350.0 * 1024.0, 0.5, 2),
            // 前向余量 2MB ≪ 0.9×32MiB：**窗口未满**，所以基准快照只走"实测
            // 供给"那条通路，新加的"窗口已满"通路不参与——既有用例语义不变。
            video_ahead_bytes: Some(2_000_000),
            video_read_ahead_bytes: 32 * 1024 * 1024,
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
        // **缓冲也必须见底**：只满足"字节不涨"不够（预取窗口填满后 Erika 会
        // 合法停字节，见判据处的注释）。
        s.video.window_bytes = 300_000; // ≈0.8s
        assert_eq!(
            decide(&s),
            Action::SwitchHost { note_host_error: true }
        );
    }

    #[test]
    fn full_prefetch_window_does_not_look_like_dead_host() {
        // 回归：视频字节停了 10s、音频仍在涨，但**视频缓冲还有 5s 余粮**
        // ——这是预取窗口填满后的正常状态，不是 host 死了。旧判据会在这里
        // 每 10s 空转一次换 host 并给健康 host 记失败分。
        let mut s = base();
        s.video.stalled_sec = 10.0;
        s.video.in_flight = 0;
        s.audio.stalled_sec = 0.5;
        assert_eq!(decide(&s), Action::Hold);
    }

    /// **整片已缓冲完**——真机事故（2026-09-15）的完整复刻。
    ///
    /// 四条现实同时出现：视频"距上次字节"涨到 600 秒、供给 0、demux 窗口被
    /// 消费吃到见底（播到接近片尾）、音频流还在涨（双流对照成立）。在**只看
    /// 到达字节**的旧判据下这四条凑齐就是"视频 host 死了"，于是一条其实已经
    /// 下完整片源的健康下载被判成死连 → 换源 + 给健康 host 记失败分。
    #[test]
    fn whole_file_cached_is_not_starvation_and_never_switches() {
        let mut s = base();
        s.video.whole_file_cached = true;
        s.video.stalled_sec = 600.0; // vstall=600s ≠ 死连：没有字节是因为不需要
        s.video.window_bytes = 100_000; // 播到接近片尾，窗口被消费吃掉（<4s 水位）
        s.video.est_bps = 0.0;
        s.supply_bps = 0.0;
        s.audio.stalled_sec = 0.5; // 音频还活着 → 双流对照判据会成立
        s.starving_ticks = STARVE_TICKS;
        s.since_switch_ms = u64::MAX;
        assert!(!is_starving(&s), "已完整缓冲不得判饥饿");
        assert_eq!(
            decide(&s),
            Action::Hold,
            "已完整缓冲时不得换源/降档/弹「网络较慢」"
        );
        assert_eq!(
            adopted_supply_label(&s, 0.0),
            "已完整缓冲",
            "供给文案必须说「已完整缓冲」，不许显示成 0.00Mbps"
        );
        // **回归（必须有）**：把同一个"已完整缓冲"事实撤掉，判据必须马上恢复
        // 动作能力——排除不是把功能关掉，而是只在事实成立时才闭嘴。
        s.video.whole_file_cached = false;
        assert_eq!(
            decide(&s),
            Action::SwitchHost {
                note_host_error: true
            },
            "未缓冲完的真死连仍必须触发恢复"
        );
    }

    /// 已完整缓冲时**位置冻结**也不得整流重开：重开要丢掉全部缓冲从 0 爬坡，
    /// 而这里根本不是网络问题（供给 0 是"下完了"）。
    #[test]
    fn whole_file_cached_never_triggers_frozen_reopen() {
        let mut s = base();
        s.video.whole_file_cached = true;
        s.video.stalled_sec = 600.0;
        s.supply_bps = 0.0;
        s.frozen_ticks = REOPEN_FREEZE_TICKS;
        s.since_reopen_ms = u64::MAX;
        assert_eq!(decide(&s), Action::Hold, "已完整缓冲 + 位置冻结不得重开源");
    }

    /// 已完整缓冲 = 供给必然够得上消耗：否则「网络较慢」提示一旦显示就再也
    /// 清不掉（`is_healthy` 在供给 0 时同样不会成立）。
    #[test]
    fn whole_file_cached_counts_as_recovered_for_notice_clear() {
        let mut s = base();
        s.video.whole_file_cached = true;
        s.supply_bps = 0.0;
        s.notice_active = true;
        s.recovered_ticks = NOTICE_CLEAR_TICKS;
        assert!(is_recovered(&s));
        assert_eq!(decide(&s), Action::NotifySlow { clear: true });
    }

    /// 供给文案的两面：还在下载 → 报 Mbps；已下完 → 报「已完整缓冲」。
    #[test]
    fn adopted_supply_label_is_honest_about_completed_source() {
        let mut s = base();
        assert_eq!(adopted_supply_label(&s, 18_500_000.0), "18.50Mbps");
        s.video.whole_file_cached = true;
        assert_eq!(adopted_supply_label(&s, 0.0), "已完整缓冲");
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
        // 超过阈值（内核自救失败）才由客户端接管；缓冲同时见底才算真死
        s.video.stalled_sec = HOST_DEAD_VIDEO_STALLED_SEC + 0.1;
        s.video.window_bytes = 300_000;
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

    /// **修复核心断言**（顺序长读内核的背压失真）：窗口满时 `est_bps` 的差分
    /// 只剩 demux 消费速率（≈需求），`supply ≥ 1.3×demand` 永远不成立；而
    /// "前向预读窗口已满"本身就是"供给 ≥ 需求"的正面证据，必须判健康——
    /// 否则自动升档的准入门槛被永久封死（画质永不升）。
    #[test]
    fn saturated_read_ahead_window_counts_as_healthy() {
        let mut s = base();
        // 背压稳态：供给被钳到与需求同量级（ratio = 1.0，够不上 1.3×）
        s.supply_bps = s.demand_bps;
        assert!(!is_healthy(&s), "窗口未满 + ratio 1.0：不该判充裕（回归基线）");
        // 预读窗口已满（30MiB / 32MiB = 93.75% ≥ 0.9）
        s.video_read_ahead_bytes = 32 * 1024 * 1024;
        s.video_ahead_bytes = Some(30 * 1024 * 1024);
        assert!(is_healthy(&s), "窗口已满必须被视为供给充足");
        // 同一份"窗口满"证据也解除"网络较慢"提示的清除阻塞（判据同源：
        // 窗口满 ⟹ 供给 ≥ 需求，而显示条件要求缓冲 <2s，天然互斥）
        assert!(is_recovered(&s));
        // 阈值留了 10% 余量吸收"位置秒 → 字节"的 VBR 换算误差：85% 不算满
        s.video_ahead_bytes = Some(27 * 1024 * 1024);
        assert!(!is_healthy(&s), "85% 不该判满：宁可漏判（少升档）不误判");
    }

    /// **反向守卫**：窗口**没满** + 供给不足 → 仍必须是不健康 / 饥饿。
    /// 防止"把窗口满当健康"被顺手放宽成"任何情况都健康"（改过头）。
    #[test]
    fn unsaturated_window_with_low_supply_stays_unhealthy_and_starving() {
        let mut s = base();
        s.video_read_ahead_bytes = 32 * 1024 * 1024;
        s.video_ahead_bytes = Some(4 * 1024 * 1024); // 12.5%：远未满
        s.supply_bps = 100.0 * 1024.0; // 0.03× 需求
        s.video.window_bytes = 100_000; // ≈0.27s：缓冲见底
        assert!(!is_healthy(&s), "窗口未满 + 供给不足 → 不健康");
        assert!(is_starving(&s), "窗口未满 + 供给不足 → 仍是饥饿");
        assert!(!is_recovered(&s));
        // 未知口径不得被当成"满"：ahead 取不到 / read_ahead 未知
        s.video_ahead_bytes = None;
        assert!(!is_read_ahead_saturated(&s));
        s.video_ahead_bytes = Some(u64::MAX);
        s.video_read_ahead_bytes = 0;
        assert!(!is_read_ahead_saturated(&s), "read_ahead 未知时不判满");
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

    // ============ 链路吞吐估计（窗口满时替代被背压钳住的 supply_bps） ============

    /// **本次修复的核心断言**：窗口满 + 记住的填窗期高吞吐 → 允许升档。
    ///
    /// 修复前：`is_healthy` 已被"窗口满"放行，但 `upshift_target` 仍读被背压钳住
    /// 的 `supply_bps`（1080P 稳态 ≈3.26Mbps = 1.0× 需求 < 3.84Mbps 分层门槛）
    /// → 恒 `None`，**高带宽下画质永不自动提升**。
    #[test]
    fn saturated_window_uses_remembered_throughput_to_upshift() {
        let mut s = base();
        // 背压稳态：窗口满，est_bps 被钳到 1.0× 需求（3.256Mbps）
        s.supply_bps = s.demand_bps;
        s.video_ahead_bytes = Some(30 * 1024 * 1024); // 93.75% ≥ 0.9 → 窗口满
        s.video.window_bytes = 30 * 1024 * 1024;
        assert!(is_read_ahead_saturated(&s));
        assert!(is_healthy(&s), "窗口满本身就是「供给 ≥ 需求」的证据");
        // 回归：只看被钳住的实测供给，永远升不了档（这就是用户报的缺陷）
        assert_eq!(upshift_target(&s), None, "被钳住的 3.26Mbps < 3.84Mbps 门槛");
        // 宿主记住了填窗期实测到的 20Mbps → 分层门槛与 qn_fits 都读它
        s.link_estimate_bps = Some(20.0 * 1_000_000.0);
        assert_eq!(effective_supply_bps(&s), 20.0 * 1_000_000.0);
        assert_eq!(upshift_target(&s), Some(116));
        // 决策链：充裕计数满 + 冷却都过 → 真的产出升档动作
        s.healthy_ticks = HEALTHY_TICKS;
        s.since_downshift_ms = 150_000;
        match decide(&s) {
            Action::Upshift { to_qn } => assert_eq!(to_qn, 116),
            other => panic!("expected Upshift, got {other:?}"),
        }
    }

    /// 反向守卫：窗口满 + 记住的吞吐很低 → **不许升档**（防"改过头"），
    /// 且估计缺失/非法时一律回落到实测供给（旧行为：不升）。
    #[test]
    fn saturated_window_with_low_remembered_throughput_does_not_upshift() {
        let mut s = base();
        s.supply_bps = s.demand_bps;
        s.video_ahead_bytes = Some(30 * 1024 * 1024);
        s.video.window_bytes = 30 * 1024 * 1024;
        s.healthy_ticks = HEALTHY_TICKS;
        s.since_downshift_ms = 150_000;
        // ① 估计低于分层门槛（3.84Mbps）→ 不升
        s.link_estimate_bps = Some(1.5 * 1_000_000.0);
        assert_eq!(upshift_target(&s), None);
        assert_eq!(decide(&s), Action::Hold);
        // ② 过了分层门槛但 qn_fits 不成立：1080P60 要 4.0M ≤ 0.75×供给 → 供给 ≥5.33M
        s.link_estimate_bps = Some(4.0 * 1_000_000.0);
        assert_eq!(upshift_target(&s), None, "分层放行也必须再过 qn_fits");
        // ③ 估计未知 → 回落被钳住的实测供给（不升，与改前一致）
        s.link_estimate_bps = None;
        assert_eq!(upshift_target(&s), None);
        // ④ 非法估计（0 / NaN / 负）同样回落，绝不当成"充裕"
        s.link_estimate_bps = Some(0.0);
        assert_eq!(upshift_target(&s), None);
        s.link_estimate_bps = Some(f64::NAN);
        assert_eq!(upshift_target(&s), None);
        s.link_estimate_bps = Some(-1.0);
        assert_eq!(upshift_target(&s), None);
    }

    /// 回归：**窗口未满时判据与改前完全一致** —— 那时实测供给本就可信，
    /// 吞吐估计一律不参与（给高给低都不影响）。
    #[test]
    fn unsaturated_window_ignores_link_throughput_estimate() {
        let mut s = base();
        assert!(!is_read_ahead_saturated(&s)); // 基准：前向余量 2MB ≪ 28.8MB
        s.video.window_bytes = 8 * 1024 * 1024;
        // ① 实测供给充裕 → 升档；同时给一个荒谬的低估计也不影响
        s.supply_bps = 20.0 * 1_000_000.0;
        s.link_estimate_bps = Some(100_000.0);
        assert_eq!(effective_supply_bps(&s), s.supply_bps);
        assert_eq!(upshift_target(&s), Some(116));
        // ② 实测供给不足 → 不升；给一个很高的估计也不放行（"改过头"守卫）
        s.supply_bps = s.demand_bps;
        s.link_estimate_bps = Some(100.0 * 1_000_000.0);
        assert_eq!(effective_supply_bps(&s), s.supply_bps);
        assert_eq!(upshift_target(&s), None);
        // ③ 降档同源判据 `qn_fits` 也仍走实测供给（窗口满与饥饿互斥，
        //    降档路径上 effective == supply，行为逐位不变）
        s.supply_bps = 1_000_000.0; // 实测 1Mbps
        assert!(qn_fits(16, &s), "360P 0.5Mbps ≤ 1Mbps×0.75");
        assert!(!qn_fits(64, &s), "720P 2Mbps 带不动");
        // 供给掉到 102.4Kbps：连最低档也不该判通过
        s.supply_bps = 100.0 * 1024.0;
        assert!(!qn_fits(16, &s), "360P 需求已远超 102.4Kbps×0.75");
    }

    // ============ 三源供给口径（实测 / 记忆估计 / 自适应估计） ============

    /// 造一个"窗口已满"的快照（背压稳态：实测被钳到 1.0× 需求）。
    fn saturated_base() -> Snapshot {
        let mut s = base();
        s.supply_bps = s.demand_bps;
        s.video_ahead_bytes = Some(30 * 1024 * 1024);
        s.video.window_bytes = 30 * 1024 * 1024;
        assert!(is_read_ahead_saturated(&s));
        s
    }

    /// 同一条线路（host 一致）时的三源快照：实测/记忆/自适应都挂在 `host` 上。
    fn same_host_base(host: &str) -> Snapshot {
        let mut s = saturated_base();
        s.active_host = host.to_string();
        s.adaptive_host = host.to_string();
        s
    }

    /// **三源保守取小**：窗口满时，记忆估计与自适应估计里取**较小**的那个
    /// （前提：自适应估计针对的是**同一条 host**，见下面的跨线路用例）。
    #[test]
    fn saturated_window_takes_min_of_memory_and_adaptive_estimate() {
        let mut s = same_host_base("upos-sz-mirror08c.bilivideo.com");
        s.link_estimate_bps = Some(20.0 * 1_000_000.0);
        s.adaptive_supply_bps = Some(8.0 * 1_000_000.0);
        let src = supply_sources(&s);
        assert_eq!(src.measured, None, "窗口满时实测是消费速率，不算可用源");
        assert_eq!(src.memory, Some(20.0 * 1_000_000.0));
        assert_eq!(src.adaptive, Some(8.0 * 1_000_000.0), "host 一致 → 参与取小");
        assert_eq!(
            effective_supply_bps(&s),
            8.0 * 1_000_000.0,
            "两个能力估计必须取小（保守：高估会升档后饿死）"
        );
        // 反过来：记忆更低 → 取记忆
        s.link_estimate_bps = Some(6.0 * 1_000_000.0);
        s.adaptive_supply_bps = Some(30.0 * 1_000_000.0);
        assert_eq!(effective_supply_bps(&s), 6.0 * 1_000_000.0);
    }

    /// **本次修复的核心断言：跨线路的估计不得压制当下实测**。
    ///
    /// 真机事故（release 日志）：内核实测当前 host 能跑 20.29Mbps，自适应层给了一个
    /// **针对另一条 host** 的 4.03Mbps → 取小后"采用供给 4.03Mbps → 不升档"，
    /// 高带宽下画质永远上不去。修复后：host 不同（或任一为空）→ 自适应源**不可用**，
    /// 判据照旧用当前链路的证据，升档不受影响。
    #[test]
    fn adaptive_estimate_from_another_host_never_suppresses_current_link() {
        let mut s = same_host_base("upos-sz-mirror08c.bilivideo.com");
        s.link_estimate_bps = Some(20.29 * 1_000_000.0);
        s.adaptive_supply_bps = Some(4.03 * 1_000_000.0);
        s.adaptive_host = "upos-sz-mirrorhwb.bilivideo.com".to_string(); // 另一条线路
        let src = supply_sources(&s);
        assert_eq!(src.adaptive, None, "跨线路 → 不可用（这是本修复的核心）");
        assert_eq!(
            effective_supply_bps(&s),
            20.29 * 1_000_000.0,
            "当下链路的实测能力必须原样保留"
        );
        // 升档照常（20.29Mbps 足以带 1080P60）
        assert_eq!(upshift_target(&s), Some(116), "高带宽必须还能升档");
        // 诊断留证（用**纯函数** `supply_breakdown` 断言：进程级留证会被并行
        // 用例覆盖，拿它断言就是不稳定测试）：能看出"自适应估计存在但被 host
        // 校验挡下"，面板/日志据此确认跨线路压制没有发生。
        let rec = supply_breakdown(&s);
        assert!(rec.adaptive_gated, "面板/日志要能确认跨线路压制没有发生");
        assert_eq!(rec.adaptive_host, "upos-sz-mirrorhwb.bilivideo.com");
        assert_eq!(rec.active_host, "upos-sz-mirror08c.bilivideo.com");
    }

    /// host 未知（任一为空）同样**不得**压制——"未知"不能当成"同一条线路"。
    #[test]
    fn unknown_hosts_never_enable_suppression() {
        // ① 自适应 host 未知（旧宿主/老版本填值的形态）
        let mut s = same_host_base("upos-sz-mirror08c.bilivideo.com");
        s.link_estimate_bps = Some(20.0 * 1_000_000.0);
        s.adaptive_supply_bps = Some(4.0 * 1_000_000.0);
        s.adaptive_host = String::new();
        assert_eq!(supply_sources(&s).adaptive, None);
        assert_eq!(effective_supply_bps(&s), 20.0 * 1_000_000.0);
        // ② 当前活跃 host 未知
        let mut s2 = same_host_base("");
        s2.link_estimate_bps = Some(20.0 * 1_000_000.0);
        s2.adaptive_supply_bps = Some(4.0 * 1_000_000.0);
        assert_eq!(supply_sources(&s2).adaptive, None);
        assert_eq!(effective_supply_bps(&s2), 20.0 * 1_000_000.0);
        // ③ 大小写/空白差异不算不同（同一条 host 的两种写法）
        let mut s3 = same_host_base("UPOS-SZ-Mirror08C.bilivideo.com ");
        s3.link_estimate_bps = Some(20.0 * 1_000_000.0);
        s3.adaptive_supply_bps = Some(4.0 * 1_000_000.0);
        assert_eq!(
            supply_sources(&s3).adaptive,
            Some(4.0 * 1_000_000.0),
            "大小写/首尾空白必须视为同一条 host"
        );
    }

    /// **未知一律跳过**：某一源缺失/非法时不影响其余源；全未知时回落实测原始
    /// 值（= 既有行为，不升档），**绝不把"没数据"当"充裕"**。
    #[test]
    fn unknown_supply_sources_are_skipped_and_never_mean_plenty() {
        let host = "upos-sz-mirror08c.bilivideo.com";
        let mut s = same_host_base(host);
        // ① 记忆未知 → 用自适应
        s.link_estimate_bps = None;
        s.adaptive_supply_bps = Some(8.0 * 1_000_000.0);
        assert_eq!(effective_supply_bps(&s), 8.0 * 1_000_000.0);
        // ② 自适应未知 → 用记忆（既有行为）
        s.link_estimate_bps = Some(20.0 * 1_000_000.0);
        s.adaptive_supply_bps = None;
        assert_eq!(effective_supply_bps(&s), 20.0 * 1_000_000.0);
        // ③ 全未知 → 回落实测原始值（被钳住的 1.0× 需求）→ 判据拒绝升档
        s.link_estimate_bps = None;
        s.adaptive_supply_bps = None;
        assert_eq!(effective_supply_bps(&s), s.supply_bps);
        s.healthy_ticks = HEALTHY_TICKS;
        s.since_downshift_ms = 150_000;
        assert_eq!(upshift_target(&s), None, "未知绝不等于充裕");
        assert_eq!(decide(&s), Action::Hold);
        // ④ 非法值（0 / NaN / 负）同样视为未知并跳过，不会污染取小结果
        s.link_estimate_bps = Some(20.0 * 1_000_000.0);
        s.adaptive_supply_bps = Some(f64::NAN);
        assert_eq!(effective_supply_bps(&s), 20.0 * 1_000_000.0);
        s.adaptive_supply_bps = Some(0.0);
        assert_eq!(effective_supply_bps(&s), 20.0 * 1_000_000.0);
        s.adaptive_supply_bps = Some(-1.0);
        assert_eq!(effective_supply_bps(&s), 20.0 * 1_000_000.0);
    }

    /// **自适应估计真的会闸住升档**（同一条 host 时）：记忆估计本来够升 1080P60，
    /// 但自适应层实测这条线路只有 3Mbps → 不许升；自适应未知时行为与改前一致。
    #[test]
    fn adaptive_estimate_can_block_upshift_when_window_full() {
        let mut s = same_host_base("upos-sz-mirror08c.bilivideo.com");
        s.link_estimate_bps = Some(20.0 * 1_000_000.0);
        s.adaptive_supply_bps = None;
        assert_eq!(upshift_target(&s), Some(116), "改前行为：记忆估计够就升");
        s.adaptive_supply_bps = Some(3.0 * 1_000_000.0);
        assert_eq!(
            upshift_target(&s),
            None,
            "同一条 host 上自适应层说只有 3Mbps → 保守取小后不升"
        );
        // 自适应估计够高时不阻碍（取小取的是记忆的 20M）
        s.adaptive_supply_bps = Some(50.0 * 1_000_000.0);
        assert_eq!(upshift_target(&s), Some(116));
    }

    /// **窗口未满时的回归**：实测仍是主源（记忆估计一律不参与，与改前逐位一致）；
    /// 自适应估计只在**同一条 host** 且它**更低**时把估计压低（保守方向）。
    #[test]
    fn unsaturated_window_reads_measured_and_only_lowered_by_adaptive() {
        let host = "upos-sz-mirror08c.bilivideo.com";
        let mut s = base();
        s.supply_bps = 20.0 * 1_000_000.0;
        s.video.window_bytes = 8 * 1024 * 1024;
        s.link_estimate_bps = Some(100_000.0);
        s.active_host = host.to_string();
        s.adaptive_host = host.to_string();
        // ① 自适应未知 → 与改前逐位一致（记忆估计被忽略：它不是"能力证据"）
        s.adaptive_supply_bps = None;
        assert_eq!(supply_sources(&s).memory, None, "窗口未满时记忆估计不可用");
        assert_eq!(effective_supply_bps(&s), s.supply_bps);
        assert_eq!(upshift_target(&s), Some(116));
        // ② 自适应更低 → 取小（保守：同一条线路的另一条连接也测出它不快）
        s.adaptive_supply_bps = Some(5.0 * 1_000_000.0);
        assert_eq!(effective_supply_bps(&s), 5.0 * 1_000_000.0);
        // ③ 自适应更高 → 不放大（只往下压，绝不把估计抬高）
        s.adaptive_supply_bps = Some(50.0 * 1_000_000.0);
        assert_eq!(effective_supply_bps(&s), s.supply_bps);
        // ④ 跨线路 → 窗口未满时同样不得压制（同一道 host 闸门）
        s.adaptive_host = "upos-sz-mirrorhwb.bilivideo.com".to_string();
        s.adaptive_supply_bps = Some(5.0 * 1_000_000.0);
        assert_eq!(effective_supply_bps(&s), s.supply_bps);
    }

    /// 诊断留证：`effective_supply_bps` 每次都会记下一份三源分解，面板与口径
    /// 分歧检查据此看到"policy 实际用了哪个值"。
    #[test]
    fn supply_decision_is_recorded_for_diagnostics() {
        let mut s = same_host_base("upos-sz-mirror08c.bilivideo.com");
        s.link_estimate_bps = Some(20.0 * 1_000_000.0);
        s.adaptive_supply_bps = Some(8.0 * 1_000_000.0);
        // 纯函数部分的断言（不依赖那个进程级留证，见 `supply_breakdown` 的注释）
        let rec = supply_breakdown(&s);
        assert_eq!(rec.chosen, 8.0 * 1_000_000.0);
        assert!(rec.saturated, "留证里要能看出当时窗口满不满");
        assert!(!rec.adaptive_gated, "host 一致 → 没有被挡下");
        // 走一遍正式入口，确认它确实留下了一份可读的留证
        assert_eq!(effective_supply_bps(&s), rec.chosen);
        assert!(last_supply_decision().is_some(), "必须留下诊断留证");
    }

    /// 吞吐估计**会衰减**：学到高吞吐后持续喂低吞吐，估计必须掉到低位
    /// （防"永久记住历史峰值"），并让升档判据回到"拒绝"。
    #[test]
    fn throughput_estimate_decays_under_sustained_low_throughput() {        const KEY: u64 = 0x1234_5678;
        let mut tp = LinkThroughput::new();
        let mut s = base(); // 窗口未满 → 有采样
        // 填窗期：连续 10 tick 观测到 20Mbps
        s.supply_bps = 20.0 * 1_000_000.0;
        for _ in 0..10 {
            tp.observe(KEY, &s);
        }
        let high = tp.estimate_bps().expect("学到高吞吐");
        assert!(high > 18.0e6, "got {high:.0}");
        // 链路变差：持续 60s 低吞吐（窗口仍未满 → 持续采样）
        s.supply_bps = 1.5 * 1_000_000.0;
        for _ in 0..120 {
            tp.observe(KEY, &s);
        }
        let low = tp.estimate_bps().expect("仍高于未知下限");
        assert!(low < 2.0e6, "估计必须能掉下来，got {low:.0}");
        assert!(low > 1.4e6, "但应贴着实测值而不是穿底，got {low:.0}");
        // 衰减后的估计不得再放行升档（窗口满场景）
        let mut w = base();
        w.supply_bps = w.demand_bps;
        w.video_ahead_bytes = Some(30 * 1024 * 1024);
        w.video.window_bytes = 30 * 1024 * 1024;
        w.link_estimate_bps = tp.estimate_bps();
        w.healthy_ticks = HEALTHY_TICKS;
        w.since_downshift_ms = 150_000;
        assert_eq!(upshift_target(&w), None, "衰减后的估计不得再放行升档");
        assert_eq!(decide(&w), Action::Hold);
    }

    /// 「窗口满 = 暂时没有链路信息」：宽限内（120s = 一次完整升档冷却窗）**不衰减**
    /// （否则高速链路 + 长满窗这个核心场景会被自己的衰减掐死），但长时间无采样
    /// 后必须过期（不能永久记住历史峰值）。
    #[test]
    fn throughput_estimate_survives_short_silence_but_expires_when_long() {
        const KEY: u64 = 42;
        let mut tp = LinkThroughput::new();
        let mut s = base();
        s.supply_bps = 20.0 * 1_000_000.0;
        for _ in 0..10 {
            tp.observe(KEY, &s);
        }
        let high = tp.estimate_bps().expect("学到高吞吐");
        // 窗口满：不采样、宽限内也不衰减
        s.video_ahead_bytes = Some(30 * 1024 * 1024);
        s.supply_bps = s.demand_bps; // 被钳住的实测值，不参与采样
        for _ in 0..THROUGHPUT_STALE_GRACE_TICKS {
            tp.observe(KEY, &s);
        }
        assert_eq!(tp.estimate_bps(), Some(high), "宽限内不得因窗口满而衰减");
        assert_eq!(tp.samples(), 10, "窗口满期间不得采样");
        // 持续满窗 10 分钟（半衰期 120s）→ 必须过期，不能永久记住峰值
        for _ in 0..1200 {
            tp.observe(KEY, &s);
        }
        let aged = tp.estimate_bps();
        assert!(
            aged.is_none() || aged.unwrap() < 5.0e6,
            "长时间无采样必须过期，got {aged:?}"
        );
    }

    /// 采样条件逐条：诊断不可信不采信、seek 锁定不采样、起速宽限内只上不下、
    /// 指纹变化（换源/换 host）整份作废、降档（升档被证伪）立刻下调。
    #[test]
    fn throughput_sampling_conditions_penalty_and_reset() {
        const KEY_A: u64 = 1;
        const KEY_B: u64 = 2;
        let mut tp = LinkThroughput::new();
        let mut s = base();
        // ① 诊断不可信（多窗口/直播并存时槽里是别人的数字）→ 完全不采信
        s.diag_trusted = false;
        s.supply_bps = 20.0 * 1_000_000.0;
        for _ in 0..10 {
            tp.observe(KEY_A, &s);
        }
        assert_eq!(tp.estimate_bps(), None);
        assert_eq!(tp.samples(), 0);
        // ② 恢复可信 → 开始学习
        s.diag_trusted = true;
        for _ in 0..10 {
            tp.observe(KEY_A, &s);
        }
        let learned = tp.estimate_bps().expect("学到 20Mbps 量级");
        assert!(learned > 18.0e6);
        // ③ seek 锁定期不采样（窗口刚被丢弃/重建，读数无意义）
        let before = tp.samples();
        s.seek_locked = true;
        tp.observe(KEY_A, &s);
        s.seek_locked = false;
        assert_eq!(tp.samples(), before);
        // ④ 起速宽限内只上不下：爬坡期低采样不得拉低估计
        s.since_open_sec = 1.0;
        s.supply_bps = 800_000.0;
        for _ in 0..60 {
            tp.observe(KEY_A, &s);
        }
        assert_eq!(tp.estimate_bps(), Some(learned), "爬坡期低值不得拉低估计");
        // ⑤ 宽限过后（同一低采样）下行通道打开，估计必须降下来
        s.since_open_sec = 30.0;
        for _ in 0..120 {
            tp.observe(KEY_A, &s);
        }
        assert!(
            tp.estimate_bps().unwrap() < 1.0e6,
            "宽限后必须能下行，got {:?}",
            tp.estimate_bps()
        );
        // ⑥ 换源 / 换 host：指纹变化 → 旧链路的估计整份作废，重新学习。
        //    （用"窗口满"的快照喂这一 tick：换源后没有任何可信的新观测，
        //     估计必须回到"未知"，而不是继续留着旧链路的值。）
        s.video_ahead_bytes = Some(30 * 1024 * 1024);
        tp.observe(KEY_B, &s);
        assert_eq!(tp.estimate_bps(), None, "换源/换 host 后估计必须作废");
        assert_eq!(tp.samples(), 0, "作废同时清空采样计数");
        s.video_ahead_bytes = Some(2_000_000); // 回到窗口未满（base 口径）
        // ⑦ 降档路径（升档后饿死 = 估计偏高的证据）→ penalize 立刻下调
        s.supply_bps = 20.0 * 1_000_000.0;
        for _ in 0..10 {
            tp.observe(KEY_B, &s);
        }
        let high = tp.estimate_bps().unwrap();
        tp.penalize(20.0 * 1_000_000.0); // 实测供给也高 → 只走"减半"这一支
        assert_eq!(tp.penalized(), 1, "这次降档被记为「估计过高」的证据");
        let after = tp.estimate_bps().unwrap();
        assert!(after < high * 0.6, "penalize 必须立刻下调：{high:.0} → {after:.0}");
        // ⑧ 实测供给很低时，一次 penalize 必须**把虚高的历史峰值拉回现实**
        //    （只减半要连抖 5~6 次才掉到门槛下 → 用户看到反复升-饿-降）
        s.supply_bps = 100.0 * 1_000_000.0;
        for _ in 0..10 {
            tp.observe(KEY_B, &s);
        }
        assert!(tp.estimate_bps().unwrap() > 99.0e6, "先在快链路上学到 100Mbps");
        tp.penalize(3.5 * 1_000_000.0); // 降到这一刻的实测供给只有 3.5Mbps
        let capped = tp.estimate_bps().unwrap();
        assert!(
            capped <= 3.5e6 * THROUGHPUT_PENALTY_CEILING + 1.0,
            "必须被实测供给(×1.5)压住，got {capped:.0}"
        );
        // 压在这个量级后升档判据必须拒绝：4K 要 ≥16Mbps 且 6.0M ≤ 0.75×估计
        let mut w = base();
        w.supply_bps = w.demand_bps;
        w.video_ahead_bytes = Some(30 * 1024 * 1024);
        w.video.window_bytes = 30 * 1024 * 1024;
        w.link_estimate_bps = tp.estimate_bps();
        w.healthy_ticks = HEALTHY_TICKS;
        w.since_downshift_ms = 150_000;
        assert_eq!(upshift_target(&w), None, "被拉回现实后不得再升档");
        // ⑨ 显式 reset（宿主在换 host / 整流重开时调用）
        tp.reset();
        assert_eq!(tp.estimate_bps(), None);
    }

    /// **防抖端到端**：估计虚高（100Mbps）而实际链路只有 3.5Mbps 的完整链路
    /// —— 升档 → 饿 → 降档（penalize）→ **不再升档**。
    ///
    /// 这条测试直接回答"会不会升-饿-降来回抖"：只允许**一次**误升（链路刚好
    /// 还能喂饱当前档 ⟹ 窗口仍满 ⟹ 没有采样能戳破那个虚高估计），降档路径把
    /// 估计拉回现实（不超过降档时实测供给的 1.5 倍）之后，判据必须长期拒绝
    /// 升档——即使充裕计数再次攒满、所有冷却都到期。
    #[test]
    fn overestimated_throughput_causes_at_most_one_bad_upshift() {
        const KEY: u64 = 0x5A5A;
        let mut tp = LinkThroughput::new();
        // ① 快链路上学到 100Mbps（填窗期采样）
        let mut s = base();
        s.supply_bps = 100.0 * 1_000_000.0;
        for _ in 0..20 {
            tp.observe(KEY, &s);
        }
        assert!(tp.estimate_bps().unwrap() > 90.0e6);
        // ② 链路实际只有 3.5Mbps，但刚好还能喂饱 1080P（需求 3.256Mbps）
        //    ⟹ 窗口仍会满、没有采样能戳破虚高估计 ⟹ 第一次误升不可避免
        let mut h = base();
        h.supply_bps = h.demand_bps; // 被背压钳到 1.0× 需求
        h.video_ahead_bytes = Some(30 * 1024 * 1024);
        h.video.window_bytes = 30 * 1024 * 1024;
        h.link_estimate_bps = tp.estimate_bps();
        h.healthy_ticks = HEALTHY_TICKS;
        h.since_downshift_ms = 150_000;
        assert!(
            matches!(decide(&h), Action::Upshift { .. }),
            "第一次（也是唯一一次）误升"
        );
        // ③ 升上去就饿 → 降档路径 penalize（传入降档那一刻的实测供给）
        tp.penalize(3.5 * 1_000_000.0);
        assert!(
            tp.estimate_bps().unwrap() <= 3.5e6 * THROUGHPUT_PENALTY_CEILING + 1.0,
            "一次降档就必须把虚高拉回现实"
        );
        // ④ 继续播放：窗口仍满、仍无采样，估计不得回升；冷却全部到期也不得再升
        for _ in 0..10 {
            h.link_estimate_bps = tp.estimate_bps();
            h.healthy_ticks = HEALTHY_TICKS;
            h.since_downshift_ms = 150_000;
            h.since_upshift_ms = 150_000;
            assert_eq!(decide(&h), Action::Hold, "被证伪后不得再升档（否则就是抖动）");
        }
    }

    /// 源身份指纹：同输入稳定；URL / host / host 代数任一变化都必须变。
    #[test]
    fn source_identity_tracks_url_host_and_epoch() {
        let a = source_identity(Some("https://x/v.m4s?sig=1"), "a.example", 0);
        assert_eq!(
            a,
            source_identity(Some("https://x/v.m4s?sig=1"), "a.example", 0),
            "同输入必须稳定（指纹每 tick 都要算）"
        );
        assert_ne!(
            a,
            source_identity(Some("https://x/v.m4s?sig=1"), "b.example", 0),
            "换 host 必须变（内核换 host 时宿主提交的 URL 可以不变）"
        );
        assert_ne!(
            a,
            source_identity(Some("https://x/v.m4s?sig=1"), "a.example", 1),
            "host 代数变化必须变"
        );
        assert_ne!(
            a,
            source_identity(Some("https://y/v.m4s?sig=2"), "a.example", 0),
            "换源必须变"
        );
    }

    /// **接口诚实性**：估算值在诊断文本里必须看得出是估算（`≈` + "估算"），
    /// 不能当测量报给用户。
    #[test]
    fn link_estimate_label_marks_estimates_as_estimates() {
        let text = link_estimate_label(Some(20.0 * 1_000_000.0));
        assert!(text.starts_with('≈'), "必须以 ≈ 标注：{text}");
        assert!(text.contains("估算"), "必须写明是估算值：{text}");
        assert!(link_estimate_label(None).contains("尚无估计"));
        // 非法值按"未知"处理，不得显示成 0 或负数
        assert!(link_estimate_label(Some(0.0)).contains("尚无估计"));
        assert!(link_estimate_label(Some(f64::NAN)).contains("尚无估计"));
    }
}
