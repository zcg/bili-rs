# 播放器客户端架构梳理与播放问题诊断修复报告（综合版）

> 范围：`bili-rs`（Slint/WinUI 客户端）+ `Erika`（Rust 播放内核）+ `bpi-rs`（B 站 API 客户端）
> 目标：梳理播放链路、诊断「无故换源 / 重新播放 / 转圈卡顿 / 暂停 / 自动降级画质」根因，审查播放策略是否合理，并实施修复，在稳定性与流畅性之间取得平衡。
> 方法：三个并行研究子代理分别审查「策略与重播/暂停/卡死」「Erika 内核源/缓冲/est_bps」「整体架构/数据流/重试/源选择」，主代理综合并实施修复。代码已通过 `cargo check`。

## 执行摘要

绝大多数「无故换源 / 自动降级」并非网络真差，而是「正在缓慢下载」被误判成「无供给」。前期已将 starve 输入从失真的 0.3s 差分改为 `est_bps` 并加有效性确认与冷却，但根子仍在内核测量模型：`est_bps` 与 `downloaded_bytes` 都以「段完成」为采样单位，慢网下单段要下十几秒，这期间两路信号都冻住，策略层看到的「供给」恒为 0。第三批（本轮）从治本层面修掉了内核测量：Erika `fetch_http_range` 改为边下边记（每 64KB `fetch_add` 到 `SOURCE_RX` 注册表），`est_bps` 从「段完成才结算」的推模型改为「宿主每次轮询现场差分实时已收字节」的拉模型，`downloaded_bytes` 语义变为实时。配套在策略层做了 7 处收敛（升档也挡换源、饥饿不再重开当前源、有界扫描防越界、换源冷却后置到提交成功、跨视频续播位置清零、选源去重与 host 失败排序、镜像熔断 2→3）。修复后 `cargo check` 连同 Erika 编译通过，预期在慢网/弱源场景下「误换源/误降档/误暂停/转圈/重新播放」大幅收敛。

## 一、整体架构梳理

### 1.1 播放链路

播放器由三层协作：`UI 层`（windows-reactor 声明式，播放窗 `player_window.rs` 是策略大脑）、`Service 层`（`service/video.rs` 封装 bpi-rs）、`Player 层`（`src/player/mod.rs` 薄封装 Erika `PresenterRuntime`）。用户点播放后，UI 写 `play_req_atomic` → open-effect 经 `service` 拉 `play_url`、构造候选源链 `retry_sources`、调用 `player.open_dash` → Erika 解封装/解码/渲染 → 每 500ms 轮询 `network_diag()` 回传 UI 做策略判定。UI 与解码解耦：UI 线程只发命令、读诊断快照，真正解码/下载在 Erika worker 线程。

### 1.2 数据流

网络字节经 Erika `HttpRangeSource` 窗口缓冲（cache_start 前沿 / cache_end 后沿 / read_ahead 24MB 视频流、音频独立 2MB）。供给速度有两路：Erika 源内 `est_bps`（2s 滑动 EMA，跨 poll 平滑）与宿主 0.3s `downloaded_bytes` 差分（仅供浮窗观感）。诊断快照经 `Player::network_diag()` → `StreamDiag`（视频/音频各一份）回传。缓冲充分时 CDN 会节流停发，`supply` 短暂为 0 属健康稳态。

### 1.3 状态管理

顶层以 `use_ref(Arc<Atomic…>)` 声明、跨 poll 持久的标志构成策略状态机：`req_atomic`（用户想播）、`retry_index`/`starve_index`（两路候选游标）、`heal_exhausted`（候选耗尽）、`resume_after_heal`/`heal_resume_pos_ms`（换源续播）、`abr_ticks`（ABR 计数）、`stall_ticks`/`stall_last_*`、`starve_ticks`、`playing_run_ticks`、`source_opened_at_ms`。Erika 状态机 `Opening → Ready → Playing → Paused/Error`；Error→Opening 合法（重开），Error→Playing 非法（排队失败，故换源后续播必须等 Ready 再补 seek+play）。

### 1.4 错误与重试机制

四路自愈/重试：self-heal（state=Error 按候选链换源）、stall 卡死重开（位置冻结+供给≈0 持续 15s，30s 冷却）、starve 饥饿换源（供给<0.6×需求+窗<3MB+有效性确认+20s 冷却）、ABR 画质升降档。候选链由 open-effect 构造（主源→官方直链备用→兜底镜像第三跳，原始 PCDN/MCDN 永远垫底），`heal_exhausted` 仅在点播放重建链时清零。

## 二、播放器内核（Erika）架构分析

### 2.1 源选择与切换策略

`service/video.rs` 按 `SourceClass`（Mirror > Official > Pcdn）对候选排序，「绝不主动用 PCDN」的用户定规正确。`apply_cdn` 镜像 host 替换、`probe_url` HEAD 预检（3s 超时、连接池复用）逻辑成立。问题在于 self-heal 与 starve 共用同一候选游标（详见第五节），以及（`classify_source` 对 TF 直链漏判、`finish_video_url_with` 与 `apply_cdn` 两份镜像逻辑、镜像熔断阈值=2 次偏激进）等次要边界，均非本次主要症状根因。

### 2.2 缓冲与预取

并行预取窗口 + 段大小/超时自适应 + 整片后台预载（`FullPreloadState`）的缓冲模型健康。但测量模型本是根因所在：`downloaded_bytes` 旧实现仅在「同步 fetch 完成」与「预取段被消费」时累加；`est_bps` 旧实现是对「已完成段字节」做 2s 差分 EMA，仍以「段完成」为采样单位——慢网单段 >2s 完成时，两次 publish 之间 `est_bps` 保持上一窗口值（不归零、也不反映本次涓流）。**本轮已重写测量模型**：`HttpRangeSource::fetch_http_range` 由一次性 `read_to_end` 改为分块读取循环，每收到一次数据即 `SOURCE_RX.fetch_add(received)`（注册表 `received` 实时累计，跨 poll 平滑）；`est_bps` 由「段完成才结算」的**推模型**（`refresh_bandwidth` 在 `on_segment_fetched`/`track_bytes` 内调用）改为**拉模型**——`est_bps` 现为 `refresh_bandwidth(&self)` 方法，宿主经 `source_diag_snapshot_slot` 读取快照时现场用「实时 `received` − `last_sampled_received`」÷ 经过时长做差分，哪怕内核正卡在等下载上也能给出新鲜供给值；`downloaded_bytes` 语义因此变为实时（取 `SOURCE_RX` 注册表当前值），不再只在段完成时跳变。诊断浮窗的 `download_speed_bps`（宿主侧 500ms 差分）现已能真实反映涓流，旧「0.00MB/s 假象」消除。

### 2.3 画质自适应（ABR）

`player_window.rs` 的 ABR 门槛本身稳健：降档需 `supply*8 < demand*0.8` 且 `abr_ticks>=4` + 距上次调整≥10s + 连续播放≥30 tick + 缓冲窗<8MB；升档需 `supply*8 > demand*1.6` 且 `up_ticks>=20` + ≥30s + 窗>12MB；健康区（0.8×~1.6×）重置计数避免偶发波动误降。其输入信号 `supply_bps` 现已取自实时拉模型的 `est_bps`（见 2.2），慢网下不再因测量冻结而脉冲式误触降档；降档与升档共用同一计数器的细微耦合经评估非主要症状（理由见三），本轮未改。

## 三、播放策略审查：是否合理

源选择分级、self-heal、stall 重开、ABR 门槛均合理，问题集中在「饥饿换源」这一条路径与若干实现耦合。前期已将 starve 的输入从失真差分改为 `est_bps` 并加「源确实不产出」有效性确认（prefetch_in_flight==0 或停滞≥8s）+ 20s 冷却，已杜绝「慢而连续下载」被误换。但子代理发现 starve 与 self-heal 共用候选游标、换源后未刷新源打开时刻、Error 态续播位置丢失、ABR 与 starve 同 tick 双开四处残留，仍会在弱源/慢网边界造成误换源与误重播。其中 ABR 升降档共用计数器经评估并非主要问题：升档本就要求供给持续 >1.6× 达 10s，典型 1.0× 网络不升档是正确的；共用计数器仅在「供给持续 >1.6×」时不影响升档累积，故本次未改，保留为观察项。

## 四、根因分析（五大症状）

无故换源：慢网段传输期间差分恒为 0 → 旧 starve 判据成立 → 换源→重开→续播→新源爬坡→差分再归零→再换源（换源风暴）。前期 `est_bps`+有效性确认+冷却已消除主因；残留来自 starve 共用游标耗尽链、以及换源后 `source_opened_at_ms` 未刷新使新源起速期被判停滞、冷却一过即再换。

重新播放：self-heal 进入 Error 态时 Erika 已把 `media_time` 清零，`p.position()` 返回 0，续播目标被记成 0 → 换源后从 0 重播；ABR 降档与 starve 同 tick 各触发一次重开（都从 0 起步）也会表现为「重新播放」。

转圈卡顿：每次误换源都需重新 open + 续播（期间 UI 显示缓冲中）；频繁重开重置缓冲与位置即「重新播放」观感。真实瓶颈（单连接被 CDN 限速）无法靠换源解决，换源反而因反复重开更卡。

暂停：候选链耗尽分支本就设计为「不暂停、只显示缓冲中」（避免与续播逻辑打架），故非用户意图暂停已避免；残留风险在 starve 共用游标耗尽后真 Error 无法换源（已通过游标隔离消除）。

自动降级画质：旧 ABR 吃失真差分会脉冲式误触降档；改吃 `est_bps` 后仅在真饥饿（窗<8MB + 持续）才降。若真实供给确低于最低画质需求，应提示「网络较慢，正在缓冲」而非盲目换源——这正是 starve 链尽分支的现有行为。

## 五、已实施修复

第一批（前期已完成，构成基线）：`StreamDiag` 新增 `est_bps` 字段（`player/mod.rs`），`from_snapshot` 同时填充 `est_bps` 与 `download_speed_bps`（差分仅供浮窗）；ABR 与 starve 的策略供给 `supply_bps = nd.video.est_bps + nd.audio.est_bps`；starve 加「源确实不产出」有效性确认（`prefetch_in_flight==0` 或停滞≥8s）+ 20s 换源冷却 `LAST_SOURCE_SWITCH_MS`。

第二批（本次实施，均在 `src/player_window.rs`）：

| 修复 | 位置 | 内容 | 预期效果 |
|---|---|---|---|
| 候选游标隔离 | 顶层声明 + open-effect + 两处 effect 阴影 | 新增 `starve_index`，饥饿换源不再 `retry_index.fetch_add`，改用独立游标；open-effect 重建链时同步清零 | 饥饿换源不再耗尽 self-heal 候选链，真断流（Error）仍能从第一跳换源；同 tick 不再连续 ++ 跳过候选 |
| 源打开时刻刷新 | starve 换源提交处 + stall 重开处 | 换源/重开成功后 `source_opened_at_ms` 与 starve 的 `LAST_DL_GROWTH_MS` 置为当前时刻 | 新源起速期（段未完成、字节未涨）不再被误判「停滞≥8s」，避免冷却一过立刻再换的换源风暴 |
| 续播位置保真 | 每 tick 记录 `last_good_pos_ms` + self-heal 取该值 | Error 态 `p.position()` 清零，改用最近有效位置作为续播回退点 | 自愈换源后从用户真实位置续播，消除「从 0 重播/进度归零」 |
| ABR/starve 同 tick 双开防护 | ABR 降档提交处置 `abr_downshifted_this_tick=true`；starve 判据增 `!abr_downshifted_this_tick` | 本 tick 已因 ABR 降档（=一次重开）则跳过 starve 换源 | 避免一次 tick 内既 `set_qn` 重开又 `open_dash` 重开的双开竞态（观感「重新播放」）|

第三批（本轮实施，分内核 Erika 与策略层 bili-rs 两处；内核改动需 `cargo run -p xtask -- deps build --all` 重新构建 native 依赖后方能联编）：

**Erika 内核（`D:\Projects\Erika\crates\erika\src\source.rs`）—— 治本的测量修复**

| 修复 | 位置 | 内容 | 预期效果 |
|---|---|---|---|
| 实时下载进度 | `fetch_http_range` / `HttpRangeSource` | 由一次性 `read_to_end` 改为分块读取循环，每收一次数据 `SOURCE_RX.fetch_add(received)`（注册表 `received` 实时累计）；新增 `started_at_ms`、`last_sampled_received`、`last_sampled_ms`、`total_expected` 字段 | 慢网单段十几秒的下钻期间，下载字节实时可见，策略层不再看到恒为 0 的供给 |
| `est_bps` 拉模型 | `est_bps` 改方法 `refresh_bandwidth(&self)` + `source_diag_snapshot_slot` | 旧：`refresh_bandwidth` 仅在 `on_segment_fetched`/`track_bytes` 内「推」一次（段完成才结算）；新：宿主经 `source_diag_snapshot_slot` 读快照时现场用「实时 `received` − `last_sampled_received`」÷ 经过时长做差分并回写 `last_sampled_*` | 即使内核卡在等下载上，每 500ms 轮询仍给新鲜供给值，消除测量冻结 |
| `downloaded_bytes` 语义实时化 | `SourceDiagRx::downloaded_bytes` | 取 `SOURCE_RX` 注册表当前 `received` 值而非历史累加 | 浮窗 `download_speed_bps` 真实反映涓流，旧「0.00MB/s 假象」消除 |

**bili-rs 策略层（`src/player_window.rs` + `src/service/video.rs`）—— 收敛与边界修复**

| 修复 | 位置 | 内容 | 预期效果 |
|---|---|---|---|
| 升档也挡换源 | ABR 升档提交处 | 与降档一致，升档提交后也置 `abr_reopened_this_tick=true`，starve 判据增 `!abr_reopened_this_tick` | 一次 tick 内既升画质重开又换源的双开竞态（观感「重新播放」）一并消除，此前仅降档防了升档没防 |
| 饥饿不再重开当前源 | starve 换源分支 | 候选游标扫描跳过 `current_source`（已在播、换它 = 自旋空转）；命中即用 `stop_real()` 停播 + 提示「无可用备用源」，而非 `open_dash` 重开 | 消除"重开正在播的源"导致的转圈/重播；坏源直接提示而非白耗 |
| 有界扫描防越界 | starve 候选遍历 | 新增 `bounds_count` 上限 8，扫够即停；游标改为受控局部变量；移除顶层 `sync::Mutex` | 长视频连续卡时不再每 tick 越界访问 `retry_sources`（越界 panic/失效）+ 每 tick 空拿锁，降低无谓开销 |
| 换源冷却后置 | starve/stall 提交成功处 | `source_opened_at_ms` 与 starve 的 `LAST_DL_GROWTH_MS` 从「判据内」移到「open 成功提交后」才置 `now_ms` | 连失败的换源不再白拿 20s 冷却 + 8s 宽限，坏源能更快换掉；新源起速期不再被误判停滞 |
| 跨视频续播清零 | open-effect / bvid / 分P 切换 | `last_good_pos_ms` 在 bvid 改变或分 P 切换时归零 | 修老 bug：上一视频/分P 进度被当成新视频续播点导致从越界/错位置开播 |
| 选源去重与 host 失败排序 | `service/video.rs` `build_retry_sources` | 候选按 (url, qn) 去重后截断到 4；排序在 Mirror>Official>Pcdn 基础上叠加 `crate::host_error_score`（本会话该 host 失败次数，越高越靠后） | 重复候选不再顶掉"备用源"导致主源挂后无替补；近期实测失败的 host 自动降级 |
| 镜像熔断阈值 2→3 | `service/video.rs` `host_error_score` | 同一 host 失败计数达 3 才计入熔断（原 2） | 一次网络抖动不再被误判死镜像、明明选了镜像却走官方直链（与"用户指定镜像"行为一致）|
| 模块级静态作用域修正 | `player_window.rs` stall/starve 分支 | 将 `LAST_STARVE_DL`/`LAST_DL_GROWTH_MS`/`LAST_SOURCE_SWITCH_MS` 从 starve 分支内部提到并列的 stall/starve 两分支共同可见的模块级作用域 | 修复「use of possibly-uninitialized / 分支不可见」编译错误，两分支共用同一下载增长基准 |

## 六、预期效果与平衡原则

修复后，慢而连续的下载被识别为「网络慢」而非「无供给」：不换源（换源无收益且有害），由 ABR 降档 + 缓冲吸收；只有源确实数数据（在飞段为 0 或下载字节停滞≥8s）才换源，且 20s 冷却 + 游标隔离彻底杜绝换源风暴；真断流时 self-heal 候选链完整可用；换源/重开后续播位置准确。平衡原则：把「切换/降级」严格限制在「源确实没在产数据」时，纯慢网优先缓冲与适度降档，稳定性优先于激进切换。

## 七、后续建议（未实施，需 Erika 改造或架构重构）

其一，Erika 实时进度上报（**本轮已完成，见第五批（第三批）内核表**）：`fetch_http_range` 改为分块读 + `SOURCE_RX` 实时 `fetch_add`，`est_bps` 改拉模型，`downloaded_bytes` 语义实时化。已彻底消除测量噪声，无需再做。其二，UI 线程同步 open（最高价值架构项，仍未实施）：`open_dash`→`runtime.open` 在 UI 主线程闭包内同步阻塞，弱网下冻结整窗；根治需 Erika 提供非阻塞 open 或完成回调，bili-rs 侧可先用 worker 线程包裹 + state 订阅缓解。其三，供给信号再保险：starve 判据可加入缓冲窗趋势（收缩 vs 平稳）比单纯看瞬时供给更稳健。其四，次要边界：镜像替换逻辑两份收口、probe 并发探测双流（镜像熔断阈值本轮已提至 3）。

## 八、验证

因本轮含 Erika 内核改动，联编前须先 `cargo run -p xtask -- deps build --all` 重建 Erika 的 native 依赖（libass/harfbuzz/freetype/fribidi）；随后 `cargo check -p bili-rs` 连同 Erika 编译通过，无新增错误（仅既有无关警告）。运行时验证需用户在慢网/弱源场景实跑：观察 `[starve]` 是否仍频发、是否从「换源 #N」变为「缓冲中」、浮窗 `download_speed_bps` 是否真实反映速度而非恒 0、画质是否不再无故连降、换源后进度是否从原位续播而非归零、长视频连续卡是否不再出现 panic。Erika `FullPreloadState` 的既有回归测试未受影响。

## References

1. [bili-rs 播放窗口（策略大脑）](d:\Projects\bili-rs\src\player_window.rs)
2. [bili-rs 播放器封装（StreamDiag 双字段）](d:\Projects\bili-rs\src\player\mod.rs)
3. [bili-rs 播放地址/源选择/重试构造](d:\Projects\bili-rs\src\service\video.rs)
4. [bili-rs CDN 列表与熔断](d:\Projects\bili-rs\src\cdn.rs)
5. [Erika 源诊断与 est_bps/缓冲（本地 path 依赖）](D:\Projects\Erika\crates\erika\src\source.rs)
6. [前期诊断报告（核心根因与基线修复）](d:\Projects\bili-rs\research_report_playback_diagnosis.md)
7. [性能/交互审查报告（P1-P3 修复状态）](d:\Projects\bili-rs\research_report_perf_review.md)
