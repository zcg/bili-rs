# 播放源切换「无感化」改造方案

配套文档：`research_report_playback_source_strategy.md`（现状梳理与根因论证）。本文件只讲怎么改。

---

## 1. 问题根因分析

**根因一：所有"切换"都是整流重开，而策略在做秒级决策。**
`core.rs:1270-1289` 的 `open()` 会 `lifecycle.playback.take()` 丢弃整个 playback runtime，`:1353` 把时钟重置为 `paused_at(ZERO)`。因此客户端四路策略（ABR 升降档 / starve 换源 / stall 重开 / self-heal）执行的都是同一个昂贵原子操作：丢弃全部缓冲 → 重建连接与解码器 → seek 回位 → 等 8 秒起播门闸。策略判据的时间常数是 2~15 秒，手段代价是 20 秒量级，两者不匹配，全部复杂度由此派生（三套冷却、三个游标、四个防双开标志）。

**根因二：真正廉价且无感的切换手段没有打通。**
内核 `HttpRangeSource::maybe_switch_host`（`source.rs:1104-1138`）只替换 `uri`，字节缓存与 demuxer 全部保留，设计上就是无感的。但三个实现缺口让它失效：

- 预取段在 spawn 时把 `uri` clone 进线程（`:1643-1648`），换 host 不撤销旧 host 上的在飞段；
- `prefetch_join_timeout` 是 `max(5s, 段完成时间×1.5)` 且上限 30s（`:1217-1235`），链路越慢超时越长；
- 切换判定只挂在 `read_range`（`:2507`）与 `publish_diag`（`:1268`）两个调用点，而 demux 阻塞在 `recv_timeout` 里时两个点都不可达 —— **卡住的时候恰好换不了 host**。

**根因三：判据口径不统一。**
阈值用字节（8MB / 3MB / 12MB），在不同画质下对应 2s~40s 不等的余量；`cache_end` 混入了整片预载桶的 `covered_until`（`:1273-1276`）导致缓冲窗被高估；`prefetch_in_flight == 0` 因桶的 `in_flight_segments()` 恒返回 1（`:872-880`）而永不成立。

**根因四：缺少"换源是否有效"的反馈闭环。** 换源后只有冷却，没有对旧 host 记失败分；`note_host_error` 只在 `state == Error` 时调用，而慢/死的 host 往往到不了 Error。

---

## 2. 目标

### 2.1 功能目标

| 编号 | 目标 | 现状 | 目标值 |
|---|---|---|---|
| G1 | 同一媒体换 CDN host 用户无感知 | 死 host 时冻结 5~30s | 冻结 ≤ 2s，不出转圈 |
| G2 | 播放中不因"慢"而整流重开 | starve 每 20s 可重开一次 | 慢网下 5 分钟内 Reopen 次数 = 0 |
| G3 | ABR 升降档不再是"重新播放"观感的来源 | 与 starve 竞争重开 | 单位时间最多一次档位动作，与换源互斥 |
| G4 | 真断流仍能恢复 | 15s 冻结后重开，常误触发 | 20s 冻结 + 供给≈0 才重开，且必然恢复 |
| G5 | 策略可推理、可测试 | 四路交织于 8273 行 UI 文件 | 单一纯函数 + 表驱动单测 |

### 2.2 量化验收指标（详见第 6 节）

- 1080P / 限速 200KB/s 连续播放 5 分钟：>2s 冻结 ≤ 2 次，Reopen = 0，SwitchHost ≤ 6 次；
- 注入 8s 死 host：恢复 ≤ 8s 且无 Reopen；
- 正常网络 10 分钟：策略输出只有 `Hold`；
- 开播首帧（`open-begin → first-frame`）P95 不比改造前差 10% 以上。

### 2.3 非目标（本次不做）

- 换画质（ABR）的无感化 —— 需要内核段边界切档能力，投入产出比不足，本次只用迟滞把它压成低频事件；
- 影子缓冲双会话切换 —— 长期项，本方案只做前置准备（诊断字段、策略中枢解耦）；
- 直播流（`HttpLiveStreamSource`）源切换 —— 访问模型不同，单独议题。

---

## 3. 方案设计

### 3.1 架构：把职责重新分层

核心思路是**让廉价的手段处理高频事件，昂贵的手段只处理真失败**。

| 层 | 职责 | 可使用的手段 | 频率 |
|---|---|---|---|
| 内核（Erika source） | 字节级：死连/慢速检测、host 轮换、在飞段作废重发 | 换 `uri`、撤销在飞段、同步 fetch 兜底 | 秒级 |
| 策略中枢（新增 `src/player/policy.rs`） | 决策：把观测快照映射成一个动作 | `SwitchHost` / `Downshift` / `Upshift` / `Reopen` / `Hold` | 500ms 评估，动作受冷却约束 |
| 宿主（`player_window.rs` poll） | 执行：调用 Player API、置 UI 状态、写日志 | 执行中枢给出的唯一动作 | 每 tick 最多一个动作 |

分层后的关键性质：**内核负责"换 host"，客户端只在真失败（Error / 长时间全断）时才"换 URL 重开"**。starve 这路策略从"换源"降级为"降档 + 请求换 host"。

### 3.2 内核改造（K1~K5）

#### K1 — 换 host 时撤销在飞段并按新 host 重发

给 `HttpRangeSource` 加 `host_epoch: u64`，`PendingHttpFetch` 记录 spawn 时的 epoch。切换时清掉在飞段并从最早未覆盖处按新 host 重发 —— 完全复用 `prefetch_hint`（`:1685-1694`）已有的"clear + respawn"语义。

```rust
// source.rs: maybe_switch_host 内部，切换成功后
self.host_epoch = self.host_epoch.wrapping_add(1);
if !self.prefetch.is_empty() {
    // 取被作废段中最小的起始偏移，从那里按新 host 重新铺预取窗口
    let from = self.prefetch.iter().map(|p| p.range.start).min().unwrap_or(0);
    self.prefetch.clear(); // drop receiver：后台线程跑完自退，结果丢弃
    self.spawn_prefetch_window(from, self.prefetch_segment_bytes());
}
```

`PendingHttpFetch` 增加字段 `host_epoch: u64`（构造点仅 `spawn`，`source.rs:1701`）。

#### K2 — join 超时收紧为有界

```rust
/// 预取段 join 上界。**不随 est_bps 反向放大**：慢网下放弃慢段、走同步小段
/// fetch（只取当前读取所需）远比干等廉价。原实现上限 30s，实测把一次 host
/// 死连放大成半分钟冻结（见 research_report_playback_source_strategy.md）。
const PREFETCH_JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const PREFETCH_JOIN_TIMEOUT_MAX: Duration = Duration::from_secs(8);

fn prefetch_join_timeout(&self) -> Duration {
    if !(self.est_bps.is_finite() && self.est_bps >= 1.0) {
        return Self::PREFETCH_JOIN_TIMEOUT;          // 守卫必须在除法之前
    }
    let seg = self.prefetch_segment_bytes() as f64;
    let needed = (seg / self.est_bps * 1.5).min(Self::PREFETCH_JOIN_TIMEOUT_MAX.as_secs_f64());
    Self::PREFETCH_JOIN_TIMEOUT.max(Duration::from_secs_f64(needed))
}
```

结果区间固定为 `[5s, 8s]`。保留原有的 `is_finite()` 守卫（FFMPEG AVIO 回调内 panic 会 abort 进程）。

#### K3 — 等待期间也能换 host

把 `take_prefetch`（`:1376-1447`）的单次 `recv_timeout` 改为分片轮询，每片结束后判定一次 host 切换；若 epoch 已变，本段作废并返回 `None`，让 `read_range` 走同步 fetch —— 同步 fetch 取的是**当前** `uri`，即新 host（`:1331-1343`）。

```rust
let deadline = Instant::now() + self.prefetch_join_timeout();
let slice = Duration::from_millis(250);
loop {
    let remain = deadline.saturating_duration_since(Instant::now());
    if remain.is_zero() {
        http_trace_log(/* http_prefetch_join_timeout */);
        return None;                       // 交回同步 fetch 兜底
    }
    match pending.receiver.recv_timeout(slice.min(remain)) {
        Ok(result) => { /* 原有结算逻辑 */ return Some(...) }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // 阻塞期间也要能换 host：这是「卡住时换不了 host」缺口的直接修复
            self.maybe_switch_host();
            if pending.host_epoch != self.host_epoch {
                http_trace_log(/* http_prefetch_abandoned_after_host_switch */);
                return None;               // 旧 host 的段作废，同步 fetch 走新 host
            }
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Some(Err(SourceError::Http("http prefetch thread panicked".into())));
        }
    }
}
```

`pending` 在 `:1382` 已从 `self.prefetch` 中移除（owned 局部量），因此循环内 `&mut self` 调用不存在借用冲突。

#### K4 — 对外请求换 host + 诊断字段补齐

沿用已有的全局静态量模式（`SOURCE_DIAG` / `SOURCE_RX`），避免跨线程持有 source 引用：

```rust
static HOST_SWITCH_REQ: [AtomicU64; SOURCE_DIAG_SLOTS] = [AtomicU64::new(0), AtomicU64::new(0)];

/// 宿主请求指定槽位立即换到下一个候选 host（返回 false = 槽位越界）。
/// 只是把请求计数 +1，实际切换由该源的 `maybe_switch_host` 在下一次
/// 判定点执行 —— 不触碰 source 所有权，demux 线程安全。
pub fn request_host_switch(slot: usize) -> bool { /* fetch_add */ }
```

`maybe_switch_host` 增加强制分支：

```rust
let req = HOST_SWITCH_REQ[self.diag_slot].load(Ordering::Relaxed);
let forced = req != self.last_switch_req;
if forced { self.last_switch_req = req; }
let cooldown = if forced { MULTI_HOST_FORCED_COOLDOWN } else { MULTI_HOST_COOLDOWN };
if !forced && !stalled && !slow { return; }
// 强制切换也尊重冷却，只是更短（2s），避免宿主高频请求把候选链转飞
```

`MULTI_HOST_FORCED_COOLDOWN = Duration::from_secs(2)`。新源构造（`with_http_headers_and_diag_slot`）与 `set_candidates` 都要把 `last_switch_req` 初始化为当前计数值，防止一开播就被旧请求误触发。

`SourceDiagSnapshot` 新增两个字段：

- `demux_cache_end: u64` —— 未合并整片预载桶的 demux 窗口终点，供策略算真实缓冲秒；
- `host_epoch: u64` —— 供宿主确认"请求确实生效了"。

注意 `SourceDiagSnapshot` 在 `SOURCE_DIAG` 初始化处（`:100-123`）是字面量构造，加字段需同步更新这两处。

同时修正 `in_flight_segments()`：demux 活跃（桶正在让路）时返回 0，让 `prefetch_in_flight == 0` 这条判据重新有效。

#### K5 — 死 host 记失败分（闭环）

宿主在 `SwitchHost` 时若满足"视频停滞而音频在涨"（强证据表明是单 host 问题），调用既有的 `service::video::note_host_error(current_video_url)`，让 `build_cdn_candidates` 的历史分排序在下次开播时把该 host 沉后。

### 3.3 策略中枢（C1~C3）

#### C1 — 新增 `src/player/policy.rs`（纯函数，无 hooks、无 I/O）

```rust
pub struct NetSnapshot {
    pub state: PlayerState,
    pub candidate_count: usize,     // 内核候选数，<2 时不能产出 SwitchHost
    pub buffer_sec: f64,            // 视频缓冲秒 = demux_window_bytes / (video_bytes_per_sec)
    pub audio_buffer_sec: f64,
    pub supply_bps: f64,            // video.est_bps + audio.est_bps
    pub demand_bps: f64,            // qn_demand_bps(current_qn) + AUDIO_DEMAND_BPS
    pub video_stalled_sec: f64,     // 视频流字节无增长时长
    pub audio_stalled_sec: f64,     // 音频流字节无增长时长（对照流）
    pub frozen_sec: f64,            // 播放位置冻结时长
    pub since_open_sec: f64,
    pub auto_quality: bool,
    pub current_qn: u64,
    pub max_qn: u64,
    pub qualities: Vec<(u64, String)>,
}

pub enum Action {
    Hold,
    SwitchHost,                       // 廉价：只请求内核换 host
    Downshift { to_qn: u64 },
    Upshift { to_qn: u64 },
    Reopen { reason: ReopenReason },  // 昂贵：整流重开
    NotifySlow { clear: bool },
}

pub struct PolicyState {              // 由 player_window 用 use_ref 持有
    pub last_action_at_ms: u64,
    pub last_downshift_at_ms: u64,
    pub last_reopen_at_ms: u64,
    pub starving_ticks: u32,
    pub healthy_ticks: u32,
    pub frozen_ticks: u32,
    pub notice_active: bool,
}

pub fn decide(snap: &NetSnapshot, st: &mut PolicyState, now_ms: u64) -> Action;
```

#### C2 — 决策表（全部阈值在「秒」与「倍率」空间）

先算两个派生量：

```
ratio      = supply_bps / demand_bps                 // 供给/需求倍率
buffer_sec = demux_window_bytes / (demand_bps / 8)   // 真实可播秒数
```

| 条件（全部满足） | 动作 | 冷却 |
|---|---|---|
| `state == Error` | `Reopen{Error}`（走既有 self-heal 分支） | 候选链耗尽即停 |
| `candidate_count >= 2` 且 `video_stalled_sec >= 6` 且 `audio_stalled_sec < 2`（视频停、音频在涨 = 单 host 问题） | `SwitchHost` | 10s |
| `ratio < 0.6` 且 `buffer_sec < 2` 且 `video_stalled_sec >= 8`（源确认无产出）持续 6s | `Downshift`（一次跳到 `demand <= supply*0.7` 的最高档，保底最低档） | 60s |
| `ratio >= 1.3` 且 `buffer_sec >= 12` 持续 30s 且距上次降档 ≥120s 且 `auto_quality` | `Upshift`（升一档） | 120s |
| `frozen_sec >= 20` 且 `supply_bps < 8KB/s` | `Reopen{Frozen}`（重开当前源） | 120s |
| `buffer_sec < 1.5` 且已无可用动作 | `NotifySlow` | 去重显示 |

设计要点：

- **双流对照判据**是这次新增的关键信号。DASH 视频/音频是两条独立流，音频在涨而视频不涨，几乎可以确定是视频 host 的问题，而不是用户整体网络断了 —— 这解决了"换源到底有没有用"的判断难题，也让 `SwitchHost` 可以安全地做得比现在激进（10s 冷却，而非现在的"6s 停滞 + 20s 冷却"）。
- **降档替代换源**：慢（而非死）不再触发重开，只触发降档。这直接消灭了 G2 描述的"慢网下周期性重开"。
- **升档迟滞加大**（30s 持续 + 120s 冷却）：因为每次升档都是一次重开，在有无感切档能力前，宁可不升。
- **同一 tick 只产出一个动作**，从结构上消除"ABR 与 starve 双开"，四个 `abr_reopened_this_tick` 类标志位随之删除。
- `auto_quality == false` 时不产出任何 `Downshift` / `Upshift`（尊重手动选择，既有约定）。

#### C3 — poll 集成

替换 `player_window.rs:2830-3293`（ABR + stall + starve 三个分支）为：

```rust
let snap = build_net_snapshot(&p, &detail_now, &nd2, &policy_state, now_ms);
let action = crate::player::policy::decide(&snap, &mut *policy_state.borrow_mut(), now_ms);
crate::diag(format!("[policy] state={:?} ratio={:.2} buf={:.1}s vstall={:.0}s astal={:.0}s -> {:?}",
                    snap.state, ratio, snap.buffer_sec, snap.video_stalled_sec,
                    snap.audio_stalled_sec, action));
match action {
    Action::Hold => {}
    Action::SwitchHost => { erika::source::request_host_switch(0); note_host_error_if_video_only_stalled(); }
    Action::Downshift { to_qn } | Action::Upshift { to_qn } => { /* 既有 set_qn + 续播标记 */ }
    Action::Reopen { .. } => { /* 既有 pause_rendering → open_dash → resume_after_heal 流程 */ }
    Action::NotifySlow { clear } => { /* 既有 notice 逻辑 */ }
}
```

**保留不动**的部分：`state == Error` 的 self-heal 分支（含 `retry_index` 游标、`note_host_error`、`resume_after_heal` 续播、起播门闸）。它是"真失败"路径，已经过实战检验；`Reopen{Frozen}` 复用它的执行流程但走独立的 `last_reopen_at_ms` 冷却。这一阶段性的边界能显著降低重构风险。

被删除的僵尸状态：`age_rotated`（无读取点）、`abr_ticks` / `abr_played_ticks` / `starve_ticks` / `stall_ticks` / `healthy_ticks` / `playing_run_ticks`（全部并入 `PolicyState` 的计数器）、`abr_reopened_this_tick`（结构互斥后不再需要）。

#### C4 — 观测（P1 同批）

- 新增 `[policy]` 日志行（每 tick 一行，含 `ratio` / `buffer_sec` / 双流停滞秒数 / 动作），过渡期与 `[abr]` `[starve]` `[stall]` 语义保持可比；
- 内核 `http_trace_log` 新增事件：`http_prefetch_abandoned_after_host_switch`、`host_switch_forced`；
- 诊断浮窗增加两行：`缓冲 X.Xs`（秒口径，替代字节）、`host: ali (#1/3, epoch 5)`。

### 3.4 后续项（P2，本次只做预研与引导）

- **开播竞速**：open 时若候选 ≥2，首段在两个 host 上并发发起，谁先到用谁（happy eyeballs）。能显著改善"点开先卡一下"，且不需要影子缓冲。
- **设置页引导**：当前用户只选 1 个 CDN 时（`cdn.json` 长度为 1），提示"启用 ≥2 个镜像可获得无感换源"。可在 `ui/settings.rs` 的 CDN 选择区加一行说明。
- **影子缓冲**：新会话后台 open + preload 到当前位置之后，旧会话继续出帧，缓冲达阈值后原子切换。需要 Erika 支持双 runtime 并存与时钟对齐，先出设计不做实现。

---

## 4. 实施步骤与优先级

| 阶段 | 步骤 | 涉及文件 | 预估 | 依赖 |
|---|---|---|---|---|
| **P0** | K2 join 超时有界 | `Erika/source.rs` | 0.2d | 无 |
| **P0** | K1 host_epoch + 撤销在飞段 | `Erika/source.rs` | 0.5d | 无 |
| **P0** | K3 take_prefetch 分片轮询 | `Erika/source.rs` | 0.5d | K1 |
| **P0** | K4 诊断字段 + `in_flight_segments` 修正 | `Erika/source.rs` | 0.3d | 无 |
| **P0** | 内核单测（4 条，见 §6.1） | `Erika/source.rs` tests | 0.5d | K1~K4 |
| **P1** | K5 `request_host_switch` 公共 API | `Erika/source.rs` | 0.3d | K4 |
| **P1** | C1 `policy.rs` 纯函数 | 新增 `bili-rs/src/player/policy.rs` | 1.0d | 无（可与 P0 并行） |
| **P1** | C2 poll 集成（替换三分支） | `bili-rs/src/player_window.rs` | 0.5d | C1 |
| **P1** | C3 缓冲秒口径 + `[policy]` 日志 | `player/mod.rs`、`player_window.rs` | 0.3d | K4 |
| **P1** | 策略表驱动单测（8 场景） | `policy.rs` tests | 0.4d | C1 |
| **P1** | 删除僵尸状态与旧分支 | `player_window.rs` | 0.3d | C2 |
| **P2** | 开播竞速 / 设置页引导 / 影子缓冲预研 | `source.rs`、`ui/settings.rs`、设计文档 | 1.0d | P0+P1 稳定后 |

**执行顺序建议**：K2 与 C1 可并行（互不相干）；K2 → K1 → K3 顺序做，每步单独提交；P0 全部完成后先在真实网络跑一轮验证 G1，再进入 P1 的客户端重构（因为 P0 单独就能消除大部分"转圈"）。

**回滚方式**：不保留双实现（避免再造一套僵尸代码），回滚靠 git。每个动作都有 `[policy]` 日志，线上可快速定位是判据问题还是执行问题。

---

## 5. 风险与应对

| 风险 | 影响 | 应对 |
|---|---|---|
| `take_prefetch` 与 `maybe_switch_host` 在 FFMPEG AVIO `extern "C"` 回调内，panic → 进程 abort 闪退 | 最高：闪退 | 新增代码禁止 `unwrap` / `expect` / 无守卫除法；沿用现有 `is_finite()` 守卫；`saturating_duration_since` 替代减法；`spawn_prefetch_window` 的线程创建沿用既有路径（不新增 panic 面） |
| 换 host 变激进（10s 冷却）导致抖动 | 画质/流畅度波动 | 三重约束：双流对照判据（音频在涨才换）、强制切换 2s 冷却、按 host 轮换而非随机；换后 K5 记失败分，坏 host 会自然沉底 |
| `prefetch.clear()` 后重发的起点偏移错误 → 窗口错位/坏包 | 花屏、解码错误 | 复用 `prefetch_hint`（`:1685-1694`）已验证的语义；单测断言重发请求起点 == 被作废段最小起点，且窗口字节连续 |
| join 超时从 30s 降到 8s，慢网下过早放弃段 | 同步 fetch 频繁，吞吐下降 | 同步 fetch 段大小是 `max(requested, prefetch_segment_bytes)`（自适应 32~256KB），与预取段同量级，不会退化成一顿一顿；验收时用 50KB/s 极慢网专项测试，若吞吐下降 >20% 则把上界放宽到 10s |
| `qn_demand_bps` 是粗估表（±50% 误差），导致 `buffer_sec` 不准 | 策略误判 | `buffer_sec` 只用于"余粮是否充足"的粗判，阈值留 2× 余量；诊断同时打印字节与秒两种口径便于校准 |
| `SourceDiagSnapshot` 加字段影响其他构造点 | 编译错误 | 已确认只有 `SOURCE_DIAG` 初始化（`:100-123`）与 `publish_diag`（`:1291-1301`）两处；字段带 `Default`，影响可控 |
| 客户端策略中枢重构引入行为回归 | 卡顿/画质异常 | 表驱动单测覆盖 8 个场景（见 §6.2）；`[policy]` 日志保留旧语义关键词一段时间，便于与历史 diag 对比 |
| `Reopen` 冻结门槛从 15s 提到 20s，真断流恢复变慢 | 断流时多等 5s | 20s 内内核应已完成 host 轮换（5~8s）；若实测发现 20s 内频繁无恢复，把 `REOPEN_FREEZE_SEC` 调回 15（常量集中定义，一处改动） |
| 用户只配了 1 个 CDN，`SwitchHost` 无候选可用 | 功能不生效 | 策略以 `candidate_count >= 2` 为前提；单源时降级为"降档 + 等待 + 提示"；P2 在设置页引导开启多镜像 |
| Erika 是本地 path 依赖，改动影响其他工程 | 编译/行为外溢 | 只改 Rust 内部实现 + 新增 `pub fn`，不修改任何既有函数签名；`packages/` 下的绑定不触碰 |

---

## 6. 验收标准与验证方式

### 6.1 内核单测（复用 `source.rs` 已有的 `spawn_mock_http_server` 基础设施）

| 用例 | 断言 |
|---|---|
| `host_switch_abandons_inflight_segments` | 构造 host A 延迟 30s 返回、host B 立即返回；触发切换后，A 不再收到新请求，B 收到被作废区间的重发请求 |
| `join_timeout_is_bounded_when_bandwidth_low` | `est_bps = 2KB/s` 时 `prefetch_join_timeout() <= 8s`；`est_bps = 1MB/s` 时 `>= 5s` |
| `take_prefetch_abandons_segment_after_host_switch` | 段在飞时调用 `request_host_switch(slot)`，`take_prefetch` 在 ≤1s 内返回 `None`，随后同步 fetch 打到新 host |
| `in_flight_segments_zero_while_demux_active` | 桶让路期间 `in_flight_segments() == 0`，`publish_diag` 的 `prefetch_in_flight` 只反映 demux 预取段数 |

### 6.2 策略单测（表驱动，8 场景）

| 场景 | 输入要点 | 期望输出 |
|---|---|---|
| 视频 host 死 | `video_stalled=10s`、`audio_stalled=0.5s`、`candidates=3` | `SwitchHost` |
| 整体断网 | 双流皆停滞 10s | `Hold`（不换 host，换也没用） |
| 单纯慢 | `ratio=0.5`、`buffer=1s`、双流皆在涨 | 先 `Hold`，持续 6s 后 `Downshift` |
| 慢且已降过档 | 同上但距上次降档 30s | `Hold`（冷却内） |
| 网络转好 | `ratio=1.5`、`buffer=15s` 持续 30s、距降档 150s | `Upshift` |
| 位置冻结 + 无供给 | `frozen=25s`、`supply<8KB/s` | `Reopen{Frozen}` |
| 位置冻结 + 供给正常 | `frozen=25s`、`supply=1MB/s` | `Hold`（是解码/渲染问题，不是网络问题） |
| 手动画质 | `auto_quality=false` + 慢网 | 不产出 `Downshift` / `Upshift` |

### 6.3 手动验收（三档网络）

用 Clumsy（Windows 限速/丢包）或路由器限速模拟，每档连续播放 5 分钟，`ERIKA_HTTP_TRACE=1` 开内核 trace：

| 场景 | 通过标准 |
|---|---|
| 正常网（>5MB/s，1080P） | `[policy]` 输出只有 `Hold`；无 `mhost_switch`；无重开 |
| 慢网（200KB/s，1080P） | >2s 冻结 ≤2 次；`Reopen` = 0；`SwitchHost` ≤6 次；期间应出现 1~2 次 `Downshift` 且降档后稳定不来回跳 |
| 极慢 + 抖动（50KB/s，偶发 3s 断流） | 不出现连续重开；`SwitchHost` 与 `Downshift` 交替但间隔均 ≥各自冷却；最终稳定在可播档位 |
| 死 host 注入（hosts 屏蔽当前 mirror 域名 8s 后恢复） | 冻结 ≤8s 恢复，且**没有** `Reopen`；`mhost_switch` 事件 ≥1，之后 `active_host` 改变 |
| 开播（三档各测 5 次） | `open-begin → first-frame` P95 不超过改造前基线 +10% |

### 6.4 回归验收

- 切画质、切 P、seek、暂停/恢复、关闭播放窗、切下一个视频：逐一手动走一遍，确认 `resume_after_heal` 续播、起播门闸、SponsorBlock 跳过未受影响；
- 直播流播放 3 分钟（slot 0 走 `HttpLiveStreamSource`，不经过本次改动路径），确认无回归；
- 连续播放 30 分钟长视频，观察 `%TEMP%\diag.log` 体积与 `[policy]` 行频，确认无日志风暴；观察 RSS 无持续增长（确认撤销在飞段没有泄漏线程）。

### 6.5 判定"可以结束"

同时满足：6.1 全绿、6.2 全绿、6.3 四档全部达标、6.4 无回归，且关闭 trace 后连续播放 30 分钟内 `Reopen` 次数为 0。此时 P0+P1 可合入，进入 P2 评估。
