# 播放器客户端架构梳理与播放问题诊断修复报告

> 范围：`bili-rs`（Slint 客户端 UI + 播放窗口）+ `Erika`（Rust 播放器内核：解封装 / 网络源 / 渲染）
> 目标：梳理播放链路、诊断「无故换源 / 重新播放 / 转圈卡顿 / 自动降级画质」根因，实施修复并平衡稳定性。
> 结论先放：**绝大多数"无故换源/自动降级"并非网络真差，而是上层把"正在缓慢下载"误判成"无供给"。** 根因是供给速度测量被宿主差分覆盖导致慢网下恒为 0。

---

## 一、整体架构梳理

### 1.1 播放链路（组件与调用关系）

```
[Slint UI: player_window.rs]
   │  req_atomic / set2(PlayState) / DispatcherTimer(500ms poll)
   ▼
[Player: src/player/mod.rs]  —— 薄封装，转换错误类型、持有 PresenterRuntime
   │  open() / open_dash() / play() / pause() / seek() / preload()
   ▼
[Erika Presenter]            —— 跨线程：UI 线程发命令，worker 线程跑解码
   │  PresenterRuntime / PlaybackSession
   ▼
[Erika PlaybackSession]      —— 解封装 + 时钟 + 音视频同步
   ▼
[Erika HttpRangeSource]      —— 网络源：窗口化缓冲、并行预取、整片后台预载
        │
        ├─ fetch_http_range()  同步按需拉取（demux 卡住时兜底）
        └─ spawn_prefetch_window()  多段并行预取（常驻，向前铺缓冲）
```

- UI 与解码解耦：`Player` 把调用转给 `PresenterRuntime`；UI 线程只发命令、读诊断快照，真正的解码/下载在 Erika worker 线程。
- `player_window.rs` 是**策略大脑**：所有自愈、ABR、饥饿检测都在其 `DispatcherTimer` 500ms 轮询闭包里。

### 1.2 数据流（网络 → 缓冲 → 解码 → 渲染）

```
网络字节 → HttpRangeSource 窗口缓冲(cache_start..cache_end)
         → 并行预取段填充窗口(PREFETCH 队列)
         → demux 消费(cache_start 前移) → 解码帧 → Presenter 时钟驱动渲染
```

- 缓冲模型：`HttpRangeSource` 维护 `cache_start`（已消费前沿）/ `cache_end`（已下载前沿）/ `read_ahead_bytes`（向前预取窗口，默认 32MB）/ 多段 `prefetch` 在飞队列。
- 供给速度测量有两路：
  - **源内估算 `est_bps`**（Erika，`source.rs` 的 `SourceDiagSnapshot.est_bps`）：每 2s 窗口对「完成的 fetch 字节」做滑动 EMA。
  - **宿主差分 `download_speed_bps`**：`player_window.rs` 每 0.3s 用 `downloaded_bytes` 差分算出。
- 诊断快照经 `Player::network_diag()` → `StreamDiag` 回传 UI 线程，供浮窗显示与策略判定。

### 1.3 状态管理

关键标志位（均在 `player_window.rs` 顶层以 `use_ref(Arc<Atomic…>)` 声明，跨 poll 持久）：

| 标志 | 作用 |
|---|---|
| `req_atomic` | 用户是否"想播放"（驱动自愈/续播） |
| `retry_index` | 自愈/饥饿候选源游标（**两路共用**，见下方问题） |
| `heal_exhausted` | 候选链耗尽后置位，停止重试（点播放才重置） |
| `resume_after_heal` | 换源/重开后续播（Ready 后补 seek+play） |
| `abr_ticks` | ABR 升降档计数（降/升分支共用） |
| `abr_last_downshift_ms` | 上次画质调整时刻（防抖冷却） |
| `starve_ticks` | 饥饿换源计数 |
| `playing_run_ticks` | 连续播放计数（排除开播爬坡） |
| `source_opened_at_ms` | 当前源 open 时刻（用作停滞基准） |
| `heal_resume_pos_ms` | 换源前位置（续播回跳点） |

播放状态机（`erika::PlayerState`）：`Opening → Ready → Playing → Paused/Error`。错误走 `Error → Opening`（重新 open 合法）。

### 1.4 错误处理与重试机制

- **open 失败（state=Error）→ self-heal 自愈**：`player_window.rs` poll 检测到 `Error`，按 `retry_sources` 候选链（主源→兜底镜像→PCDN，非 PCDN 优先）依次换源重开。
- **卡死保护（[stall]）**：播放中位置冻结 + 供给≈0 持续 15s → 主动重开当前源（避免等 Erika 60s body 超时）。
- **饥饿换源（[starve]）**：供给 < 0.6×需求 + 缓冲窗<3MB + 播放≥10s 持续 3s → 换源。
- **ABR 画质自适应**：降档 <0.8×需求，升档 >1.6×需求，带冷却与多重门槛。
- 重试上限：`retry_sources` 链耗尽 → `heal_exhausted`，停止重试，提示用户点播放重开。

---

## 二、播放器内核架构分析

### 2.1 源选择策略（CDN / 镜像）

- `service/video.rs` 拉 `play_url`，按 `SourceClass` 分级：`Official/Backup` > `Mirror` > **绝不 `PCDN/MCDN`**（用户定规）。
- `cdn.rs` 维护镜像 hosts 与 `host_errors` 会话级熔断；候选链排序保证"先非 PCDN、再兜底"。
- 结论：源选择本身合理，问题不在"选错源"，而在"**选好后误判它不给数据而反复换**"。

### 2.2 切换策略（自愈 / 卡死重开 / 饥饿换源）

三条换源路径：

1. **self-heal（Error）**：真·源失败才走，正确。
2. **stall 重开**：位置冻结+供给≈0 才走，正确（且 30s 冷却）。
3. **starve 换源（问题路径）**：仅看 `supply_bps < 0.6×demand` + 窗<3MB，未确认"源是否真的在产数据"。**这是"无故换源"的主入口。**

### 2.3 缓冲管理（Erika prefetch / read_ahead）

- 并行预取 `spawn_prefetch_window`：段大小自适应带宽（`prefetch_segment_bytes`），join 超时自适应（`prefetch_join_timeout`），避免慢段被误杀退化同步 fetch。
- 整片后台预载 `FullPreloadState`：桶顺序下载，带 floor 前移（跳过 demux 已覆盖区间）+ demux 播放中让路机制（上一轮修复，避免重复下载砍半带宽）。
- 缓冲充分时 CDN 会节流停发，`supply` 短暂为 0 属健康稳态——但上层误把它当饥饿。

### 2.4 画质自适应（ABR）

`player_window.rs` 的 ABR 逻辑**本身已较稳健**：

- 降档需：`supply*8 < demand*0.8` 且 `abr_ticks>=4`（2s）+ `距上次调整≥10s` + `连续播放≥15s` + `缓冲窗<8MB`。
- 升档需：`supply*8 > demand*1.6` 且 `up_ticks>=20`（10s）+ `≥30s` + `窗>12MB`。
- 健康区（0.8×~1.6×需求）已重置 `abr_ticks`，避免偶发波动累积误降。
- **但供给 `supply_bps` 取自被覆盖的差分**，慢网下脉冲式归零 → 仍可能触发降档。

---

## 三、策略审查：现有判断逻辑是否合理

| 策略 | 是否合理 | 问题 |
|---|---|---|
| 源选择分级（绝不 PCDN） | ✅ 合理 | — |
| self-heal 自愈 | ✅ 合理 | — |
| stall 卡死重开（30s 冷却） | ✅ 合理 | — |
| ABR 升降档门槛 | ✅ 自身合理 | 输入信号（supply）失真 |
| **饥饿换源** | ❌ **不合理** | 只看供给<需求，**未确认源是否真在产数据**；且供给信号失真 |
| **供给速度测量** | ❌ **致命缺陷** | 宿主差分覆盖 est_bps，慢网下恒为 0 |

### 核心缺陷：供给速度测量

Erika 源码早就警告过（`source.rs` 的 `SourceDiagSnapshot.est_bps` 注释）：

> 源内带宽估算（字节/秒，2s 滑动 EMA）。基于每次 fetch 完成的字节累加差分，与宿主 poll 时机无关——宿主轮询差分在慢网下（一段 2s+ 才完成一次 publish）大部分采样为 0。

`player/mod.rs` 的 `from_snapshot` **原本正确**地用 `est_bps`：

```rust
// player/mod.rs
download_speed_bps: snap.est_bps,   // 源内估算，稳定
```

但 `player_window.rs` 为了浮窗"观感灵敏"，**每次轮询用 0.3s 宿主差分覆盖了它**：

```rust
// player_window.rs（诊断浮窗段）
nd.video.download_speed_bps = v_dl.saturating_sub(pv) as f64 / dt_s;
```

而 `downloaded_bytes` **只在「预取段完成」时累加**。慢网下一个段要数秒到十几秒才完成，传输期间它不增长 → 差分**恒为 0**。上层据此判定 `supply≈0 < 0.6×demand` → **误判饥饿**。

日志铁证（实测）：
```
[net] V: speed=0KB/s cache=0.0/104.0MB pref=1 dl=0B   ← 明明有 1 段在飞(pref=1)，速度却报 0
[net] V: speed=21KB/s  ... dl=262144B                  ← 段完成后才"突跳"到 21KB/s
```
即：数据一直在缓慢传输，却被当成"无供给"。

---

## 四、根因分析

### 4.1 为何"无故换源"
- 慢网/段传输期间 `download_speed_bps` 差分恒为 0。
- starve 判据 `supply*8 < 0.6*demand` 成立，且缓冲窗因数据未到而 <3MB。
- 触发换源 → 重新 open + 续播（转圈）→ 新源又开始爬坡 → 差分又归零 → **再换源** → 换源风暴。用户感知："一直转圈、反复重播、无故换源"。

### 4.2 为何"自动降级画质"
- ABR 同样吃 `supply_bps`（时为差分）。差分脉冲式归零使 `supply*8 < 0.8*demand` 时常成立。
- 虽有门槛（2s+10s+15s+窗<8MB）缓冲，但慢网长期贴底仍会降档。若真实网络只是"慢而连续"，降到最低档也于事无补，徒增画质损失与抖动。

### 4.3 为何"转圈 / 卡顿 / 重新播放"
- 每次误换源都要重新 open + 补 seek+play，期间 UI 显示"缓冲中"（转圈）。
- 频繁重开会重置缓冲与播放位置，观感即"重新播放"。
- 真正的网络瓶颈（单连接被 CDN 限速、总带宽仅 ~23KB/s）无法通过换源解决，**换源反而因反复重开让体验更差**。

> 注：若真实供给确远低于最低画质需求，则应提示用户"网络过慢"而非盲目换源——这正是修复后 starve 候选链耗尽分支已有的行为（"网络较慢，正在缓冲…"）。

---

## 五、修复方案与实施

### 修复 1：分离"策略供给"与"浮窗供给"（`src/player/mod.rs`）

`StreamDiag` 新增 `est_bps` 字段，保留源内估算专供策略判定；差分流只用于浮窗观感。

```rust
pub struct StreamDiag {
    ...
    /// 宿主侧 0.3s 差分（仅供浮窗显示，慢网下会脉冲式归零，不可用于策略）
    pub download_speed_bps: f64,
    /// 源内带宽估算（Erika 2s EMA，跨 poll 平滑）——策略判定专用
    pub est_bps: f64,
}
```
`from_snapshot` 同时填充两者（初值同源内估算，差分随后被轮询覆盖供浮窗）。

### 修复 2：策略判定改用 `est_bps`（`src/player_window.rs`）

ABR 与 starve 共用的 `supply_bps` 改为源内估算：

```rust
// 策略判定用源内 est_bps，不用宿主 0.3s 差分——后者在慢网下把"正在缓慢
// 下载"误判成"无供给"，是无故换源/连环降档的根因。
let supply_bps = nd2.video.est_bps + nd2.audio.est_bps;
```
浮窗显示仍用 `download_speed_bps`（差分），观感受影响。

### 修复 3：饥饿换源加"有效性确认" + 换源冷却（核心，`src/player_window.rs`）

只有**源确实数据**时才允许换源，杜绝"慢而连续下载"被误换：

```rust
// 源确实不产出 = ① 没有任何在飞预取段(prefetch_in_flight==0)
//                 或 ② 有在飞段但累计下载字节停滞 ≥8s（连接挂死）
let source_idle = nd2.video.prefetch_in_flight == 0 || stalled;
// 换源冷却 20s：新源 open+预取起速需数秒，未爬坡就再判"也慢"会形成风暴
let switch_ready = now_ms.saturating_sub(LAST_SOURCE_SWITCH_MS) >= 20_000;
let starving = playing_run >= 20
    && v_window < 3 * 1024 * 1024
    && supply_bps * 8.0 < 0.6 * demand_bps
    && source_idle
    && switch_ready;
```
- `stalled` 基准取「上次增长时刻」与「本源 open 时刻」的较新者，避免换源瞬间把新源误判为停滞。
- 换源成功后记录 `LAST_SOURCE_SWITCH_MS` 进入冷却。

---

## 六、预期效果

| 现象 | 修复前 | 修复后 |
|---|---|---|
| 慢网连续下载 | 误判无供给→反复换源/降级 | 识别为"网络慢"，**不换源**，由 ABR 降档+缓冲吸收 |
| 连接挂死（真断） | 换源（正确，但可能连换） | 换源（确认停滞≥8s）+ 20s 冷却，避免风暴 |
| ABR 降档 | 差分归零误触发 | 用 est_bps 平滑信号，仅真饥饿才降 |
| 转圈/重播 | 频繁换源导致 | 显著减少（只在源真失败时换） |
| 浮窗速度显示 | 脉冲式跳动 | 不变（仍用差分，观感灵敏） |

**平衡原则**：把"切换/降级"严格限制在"源确实数数据"时。网络只是慢、但数据在流动时，不再用换源（换源无收益且有害），改为缓冲等待 + 适度降档，稳定性优先。

---

## 七、后续建议（可选，未实施）

1. **Erika 实时进度上报（治本）**：`fetch_http_range` 按已接收字节实时累加到 `est_window_bytes`（而非段完成才计），可让 `est_bps` 在传输期间平滑反映真实供给，进一步消除慢网测量噪声。改动集中在 `fetch_http_range` + `PendingHttpFetch`（加 `Arc<AtomicU64>` 进度），需补回归测试。
2. **供给信号再保险**：可在 starve 判据中再加入"缓冲窗趋势"（窗口在收缩 vs 平稳），比单纯看瞬时供给更稳健。
3. **候选链隔离**：当前 `retry_index` 被 self-heal 与 starve 共用，若 starve 误判耗尽链会影响真 Error 时换源；修复 3 的冷却已大幅降低该风险，但彻底解法是两路各自维护候选游标。

---

## 附：验证

- `cargo check`（bili-rs）：通过，无新增 error（仅 21 个 pre-existing 警告，与本次无关）。
- 上一轮已对 Erika `FullPreloadState`（重复下载根因）补回归测试，482 个 Erika 测试全过。
- 运行时验证（待用户实跑）：观察慢网下 `[starve]` 是否仍频发；确认"正在缓冲中"而非频繁"换源 #N"；确认画质不再无故连降。
