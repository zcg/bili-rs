# bili-rs 播放源策略全局梳理：从客户端到 Erika 内核

## 执行摘要

当前的播放源体系实际是**两层**：Erika 内核的字节级多 host 无缝换源（`HttpRangeSource::maybe_switch_host`，只换 URI、缓存零丢失），与 bili-rs 客户端的整流重开式换源（starve / stall / self-heal / ABR 四路，全部走 `open_dash` 重建会话）。前者在原理上已经具备"用户完全无感"的能力，但存在三个实现缺口（在飞段不撤销、join 超时最长 30s、切换判据在 demux 阻塞期间不可达），使它在慢网/死连时仍会露出数秒到数十秒的卡顿。后者**在现有架构下不可能无感**：`core.rs` 的 `open()` 会丢弃整个 playback runtime、时钟归零、缓冲清零，再靠 seek 回位加 8 秒起播门闸兜底，单次事件的最坏可见停顿在 20 秒量级。

策略本身的方向是对的（供给信号统一用源内 `est_bps`、换源需确认"源确实不产出"、候选游标解耦、同 tick 防双开），但结构上存在一个根本错配：**所有切换手段都是"整流重开"这一 O(会话) 级原子操作，而策略层在做 O(秒) 级的频繁决策**。为了压制重开带来的副作用，又叠加了冷却、游标、防双开标志、起播门闸、僵尸状态，最终形成"一团乱麻"。治本路径只有两条：把切换下沉成 O(段) 级的内核能力，或者把策略上提成 O(分钟) 级的低频决策。

---

## 一、全景：一次播放经过哪些"源决策"

从用户点开视频到播放稳定，源相关决策分布在四个位置：

| 阶段 | 位置 | 决策内容 | 代价 |
|---|---|---|---|
| 开播前 | `player/mod.rs:196-266` `build_cdn_candidates` | 把 1~3 个 CDN 名映射成 host 替换后的 URL 列表，≥2 个候选时并行测速（每候选拉 `bytes=0-65535`，2s 超时），按 `0.6×测速 + 0.4×历史成功率` 排序 | **UI 线程同步阻塞**，最坏约 2s；结果按 `base URL + CDN 集合` 缓存 60s |
| 开播 | `player/mod.rs:412-452` `open_streams` | 把候选注入 `MediaRequest::with_video_candidates/with_audio_candidates`，Erika `open()` **异步**在后台建会话 | open 提交非阻塞，但候选测速在提交前 |
| 播放中（内核） | `source.rs:1104-1138` `maybe_switch_host` | 死连（>6s 无字节且 demux 仍在读）或慢速（`est_bps < 25KB/s`）→ 换下一个候选 host，4s 冷却，循环回起点 | **零缓存丢失**，只替换 `uri` 字符串 |
| 播放中（客户端） | `player_window.rs:2336` 起的 500ms poll | ABR 升降档 / starve 换源 / stall 重开 / self-heal 四路 | **全部是整流重开**，时钟归零、缓冲清零 |

候选链共两条、互不相通：

- **内核候选链**：`cdn::current_names()`（最多 `MAX_CDN = 3`，`src/cdn.rs:55`）生成的 host 列表，注入 Erika，由内核自己轮换。
- **客户端候选链**：`retry_sources`（`player_window.rs:1890-1930`），最多三跳 —— 主源（CDN 策略选出的 URL）、官方备用直链、兜底镜像重写；按 `(is_pcdn_url, host_error_score)` 稳定排序，原始 PCDN 永远垫底。

也就是说：**同一个"换源"这个词，在内核层是换 host（廉价），在客户端层是换整条 URL 并重开（昂贵）**。整个策略的复杂度，几乎全部来自"客户端层试图用昂贵手段解决廉价手段没解决的问题"。

---

## 二、内核层：缓冲模型与多 host 无缝换源

### 2.1 缓冲与预取参数（`crates/erika/src/source.rs`）

| 参数 | 值 | 位置 |
|---|---|---|
| 视频 read-ahead 窗口 | 2 MB | `:989` |
| 视频后向缓冲 | 4 MB | `:993` |
| 音频 read-ahead / 后向 | 2 MB / 1 MB | `:2797`、`:2800` |
| 顺序预取段大小 | `est_bps × 3` 秒，钳制 [32KB, 256KB] | `:1203-1212` |
| 预取 join 超时 | `max(5s, 段完成时间 × 1.5)`，上限 **30s** | `:1006`、`:1217-1235` |
| 并行在飞段数 | 默认 2（音频强制 1），上限 8 | `:2819-2825` |
| 整片预载桶 | 仅视频流（slot 0），上限 512 MB | `:1143-1155`、`:809-814` |
| 桶让路判定 | demux 最近 500ms 内读过 → 桶不下载 | `:819`、`:899-906` |
| 带宽估计 | 2s 窗口 EMA（新值 0.3），<1bps 归零 | `:147`、`:150`、`:203-210` |

由此可算出**播放中的稳态缓冲预算**：视频 2 MB。1080P（约 3 Mbps ≈ 375 KB/s）下约 **5.3 秒**；720P 约 8 秒；480P 约 16 秒。音频侧 2 MB 对 40~96 KB/s 的音频码率是 20~50 秒，通常不是瓶颈。

这个数字是整个"无感"问题的物理上限：**任何需要重新建立连接、重新探测、重新填缓冲的动作，都必须在这 5 秒内完成，否则必然可见。**

### 2.2 多 host 无缝换源（Option A）

实现在 `source.rs:1104-1138`，设计意图明确写在 `:1101-1103` 的注释里："切 host 只替换 `uri`（字节偏移缓存、预载桶、prefetch 队列全部保留），因此零缓存丢失、零重建 source"。触发条件：

- 需要 ≥2 个候选（`:1105`）；
- 死连：`last_byte_ms` 超过 `MULTI_HOST_STALL_MS = 6s` 未更新，且 `last_read_call_ms` 在 `MULTI_HOST_ACTIVE_MS = 6s` 内（即 demux 还在读，说明在播而非暂停）；
- 或慢速：`est_bps > 1000 且 < 25 000 B/s`（`:1117`）；
- 换后 4s 冷却，候选按 `(active_idx + 1) % len` 循环。

**这是正确的做法，也是业界（HLS Content Steering / DASH 多 BaseURL + Service Location 黑名单）的标准答案。** 但当前实现有三个缺口，使它达不到"无感"：

**缺口一：在飞段不撤销。** 预取段在 spawn 时就把 URI `clone` 进线程（`source.rs:1643-1648`），换 host 不影响已经在旧 host 上飞着的段。旧 host 已死时，这些段会一直挂到 join 超时才被放弃。

**缺口二：join 超时在慢网会被放大到 30 秒。** `prefetch_join_timeout` 是 `max(5s, seg / est_bps × 1.5)`，上限 30s（`:1230-1234`）。当 `est_bps` 掉到 2 KB/s 量级时，段大小被钳在 32KB，超时变成 `32K/2K×1.5 = 24s`。也就是说**链路越慢，这一段挂死的代价越大**——与"慢网要更快放弃"的直觉正好相反。

**缺口三：切换判据在 demux 阻塞期间不可达。** `maybe_switch_host` 只在两个调用点：`read_range` 入口（`:2507`）和 `publish_diag`（`:1268`）。而 demux 卡在 `take_prefetch` 的 `recv_timeout` 里时（`:1376-1410`），既不会进入下一次 `read_range`，也不会触发 `publish_diag`——**换 host 的判定要等这一次阻塞结束才能发生**。三个缺口叠加出的最坏链路是：段挂死 → demux 阻塞 5~30s → 期间无法换 host → 超时返回后才切换 → 新 host 重新起速。

值得注意的是，整片预载桶在这里起了一半的补救作用：demux 阻塞超过 500ms 后桶线程判定 demux 不活跃、开始自己下载，等 demux 从 `recv_timeout` 返回后再进 `read_range` 时，若桶已覆盖所需区间就直接从桶里 `copy_range` 返回（`source.rs:2521-2537`）。但如果旧 host 是彻底死的，桶在同一 host 上也会失败退避，救不回来；如果只是慢，桶反而会和在飞段抢带宽（并发从 2 变 3），加剧拥塞。

---

## 三、客户端层：500ms poll 里的四路策略

poll 周期 500ms（`player_window.rs:2336`）。四路策略全部以"提交一次 `open_dash`/`open`/`set_qn`"为终点，而 `set_qn` 内部同样是重开当前流。

| 分支 | 触发条件（全部满足） | 冷却 / 计数 | 动作 |
|---|---|---|---|
| ABR 降档 | `supply×8 < demand×0.8`；`abr_ticks ≥ 4`(2s)；距上次调整 ≥10s；`abr_played_ticks ≥ 12`(累计播放 6s)；视频缓冲窗 < 8MB | 调档后清零计数 | 一次跳到"需求 ≤ 供给×0.75"的最高档 |
| ABR 升档 | `supply×8 > demand×1.6`；`abr_ticks ≥ 20`(10s)；距上次调整 ≥30s；缓冲窗 >12MB | 同上 | ≥2MB/s 升最高档；≥480KB/s 升到 ≤116；否则不升 |
| starve 换源 | `playing_run ≥ 20`(10s)；缓冲窗 <3MB；`supply×8 < 0.6×demand`；`source_idle`；距上次换源 ≥20s；本 tick 未因 ABR 重开；连续 6 tick(3s) | 20s | 取候选链下一个 URL，`open_dash` 重开，Ready 后 seek 回位 |
| stall 重开 | 位置冻结（≤150ms/500ms）且 `supply < 10KB/s`；连续 30 tick(15s)；距上次重开 ≥30s；非 seek 锁定期 | 30s | 重开**当前**源 |
| self-heal | `state == Error` | 候选链耗尽即停 | 跳过当前失败源取下一跳，Ready 后 seek + play |

供给信号统一取 `nd.video.est_bps + nd.audio.est_bps`（`:2857`），刻意不用宿主 0.3s 差分——这一点是正确的，源内 EMA 跨 poll 平滑，不会把"正在缓慢下载"误判成"无供给"（注释在 `:2849-2856`）。

续播位置保持走 `resume_after_heal` + `heal_resume_pos_ms`：换源提交时记录位置，`state == Ready` 后先 seek 再 play（`:2502-2592`）；Error 态 `p.position()` 已被内核清零，改用每 tick 记录的 `last_good_pos_ms`（`:2599-2600`）。起播还有一道门闸：缓冲窗未达 `qn_demand_bps(qn)` 字节（4K≈6MB / 1080P≈2.9MB / 720P≈1.9MB / 480P≈1MB，且不低于 512KB）时等待自然预读，**8 秒兜底放行**（`:2541-2566`）。

---

## 四、问题一：能否做到真正的无感连续播放

答案要分三类切换分别给，因为它们的物理代价差了两个数量级。

### 4.1 同一媒体换 CDN host —— 可以做到无感，且应当做到

原理上这条链路不需要动 demuxer、decoder、字节缓存和播放时钟，只需让后续 Range 请求打到另一个 host。Erika 的 `maybe_switch_host` 正是这个设计，且 B 站各 mirror 域名返回的是同一份字节（host 替换保留 path 与签名，`player/mod.rs:199-201` 注释明确）。**这是唯一一类可以做到用户完全不可感知的切换**，补齐 2.2 的三个缺口后即可达成。

具体要补的是：

1. 换 host 时把落在旧 host 上的在飞预取段标记为废弃，立即用新 host 重发同区间（而不是等 join 超时）。
2. join 超时不要随 `est_bps` 反向放大。更合理的形态是"固定上限 + 基于近几次段完成时间的分位数"，慢网时上限应收紧而非放宽。
3. 把切换判定从"只在 `read_range` 入口"搬到独立位置：让预取线程/桶线程在发现无字节进展时也能触发切换，或由 `publish_diag` 的宿主轮询侧驱动（宿主每 500ms 已经在 poll 诊断槽，可以让它调一个 `source_request_host_switch(slot)`）。

### 4.2 换整条链路 / 换画质 —— 现有架构下不可能无感

`core.rs:1270-1289` 的 `open()` 会 `lifecycle.playback.take()` 丢弃整个 playback runtime，`:1353` 把 `playback_clock` 重置为 `paused_at(ZERO)`。这意味着换源或换档的代价是：丢弃全部已缓冲数据（视频最多 2MB、音频最多 2MB）→ 新建连接并重新探测格式 → 重新初始化解码器 → seek 回原位置（目标位置处没有任何缓冲）→ 等起播门闸（最多 8s）→ 出首帧。

在 200 KB/s 的慢网下填 2.9MB 起播水位需要约 15 秒，必然触发 8 秒兜底；加上 stall 判定的 15 秒和 seek 与解码器初始化，**一次客户端换源事件的可见停顿在 20 秒量级**。这就是为什么用户看到的是"在那个地方不停地转圈切换"。

要做到这类切换也无感，需要内核新增"影子缓冲"能力：新会话在后台 open + preload 到当前播放位置之后，旧会话继续出帧，等新会话缓冲超过阈值（比如 3 秒）后原子切换并做时钟对齐。工程成本不小（DASH 双流、硬解帧池、渲染 surface 都要能并存或快速交接），但这是唯一的正解。在此之前，现实的替代方案是**承认它是昂贵操作，把它变成极低频事件**：换源冷却从 20s 提到分钟级，并且在缓冲窗还很大时绝不触发。

### 4.3 "无感"的充要条件（可作为验收清单）

1. 切换不改变 demuxer / decoder / 字节缓存 —— 内核 host 切换满足，客户端重开不满足；
2. 切换不引入"等待在飞段"的空窗 —— 当前不满足（缺口一、二）；
3. 切换决策在等待期间仍然可达 —— 当前不满足（缺口三）；
4. 切换后的起速期不被判据误伤 —— 已满足（换源后刷新 `source_opened_at_ms` 与 `LAST_DL_GROWTH_MS`，`:3234-3241`）；
5. 缓冲预算以**秒**而非 MB 计量，且策略阈值按秒推导 —— 当前不满足（8MB / 3MB / 12MB 是字节口径，在不同画质下对应 2s~40s 不等的余量，导致同一套阈值在 1080P 和 480P 下行为完全不同）。

---

## 五、问题二：现有策略是否合理、是否足够优秀

**方向正确，结构错位。** 逐条评价。

### 5.1 做对的部分

供给信号统一到源内 `est_bps`（`:2857`）、换源前要求确认"源确实不产出"（在飞段为 0 或字节停滞 ≥8s，`:3146-3168`）、饥饿换源与 self-heal 各自维护游标（`:259-266`）、同 tick 防 ABR 与 starve 双开（`:2848`、`:3182`）、降档用累计播放计数而非连续计数（`:2898-2902`）、换源后刷新起速基准（`:3234-3241`）、候选链按 PCDN 垫底 + 历史失败分排序（`:1917-1927`）。这些都是有实测依据、针对性很强的修复，方向没有问题。

### 5.2 结构性问题（按严重程度）

**第一，分层错位。** 客户端层的 starve/stall/self-heal 三路，本质上都在解决"当前这条链路不给数据"。而"链路不给数据"这个信号只有内核能看到（字节级、段级），客户端只能看到 500ms 粒度的聚合快照。结果是客户端用最昂贵的手段（整流重开）去响应一个它感知最迟钝的信号，且响应本身会摧毁内核刚刚建立的全部缓冲。

**第二，频率与代价不匹配。** 所有切换手段都是 O(会话) 级，而判据的时间常数是 2s~15s。为了不让重开风暴失控，又叠加了：ABR 10s/30s 冷却、starve 20s 冷却、stall 30s 冷却、8s 起播门闸、三个游标（retry_index / starve_index / heal_exhausted）、四个防双开标志。**复杂度不是来自策略本身，而是来自"用昂贵操作做频繁决策"这一错配。**

**第三，三套阈值互不统辖。** 降档 `supply < 0.8×demand`、starve `supply < 0.6×demand`、stall `supply < 10KB/s` 是三个独立阈值，没有统一的"网络状态机"把它们串起来。一个 0.7×demand 的网络会同时满足降档与接近 starve，两路可能先后各重开一次。阈值的绝对值也缺乏推导（0.8、0.6、1.6、1.15 这几个系数是分批打补丁时引入的），且都是字节口径，画质一变行为就变。

**第四，缓冲窗口口径混用。** 源诊断里的 `cache_end = max(demux 端 cache_end, 桶 covered_until)`（`source.rs:1273-1276`），而 `cache_start` 是 demux 侧的。整片预载桶是从偏移 0 顺序推进的，一旦 seek 到桶已覆盖但 demux 未覆盖的区间，`cache_end - cache_start` 会被严重高估。后果是 ABR 的"缓冲窗 < 8MB 才降档"和 starve 的"< 3MB 才换源"可能因为虚高的窗口而完全不触发。

**第五，"在飞段为 0"这条判据对视频流是死的。** `in_flight_segments()` 只要桶未完成且未停止就恒返回 1（`source.rs:872-880`），而 `prefetch_in_flight = prefetch.len() + 桶.in_flight_segments()`（`:1277-1280`）。视频流恒启用桶，所以 `prefetch_in_flight == 0` 在播放中几乎永不成立，`source_idle` 实际退化为"字节停滞 ≥8s"单条件。这不是 bug，但它让注释里描述的"两个条件之一"变成了误导。

**第六，僵尸状态。** `age_rotated`（`:310` 声明、`:2610` 复位）在 poll 中没有任何读取点，"源存活 ≥45s 且缓冲收缩 → 主动换源"这条设计从未落地，是残留状态。

**第七，开播路径上的 UI 阻塞。** `build_cdn_candidates` 在 UI 线程同步并行测速，单候选超时 2s（`player/mod.rs:151-194`）。虽有 60s 缓存兜底，但冷启动、切 P、换画质后的首次 open 都可能撞上。

### 5.3 与业界做法的对照

HLS（RFC 8216 §3、§4.3.2.3、§6.2.4）与 DASH-IF IOP 都把无缝切换严格定义在**可独立解码单元**边界（IDR / SAP type 1-2），并要求跨 Representation 时间戳对齐；多 CDN 是另一条独立机制（HLS Content Steering、DASH 多 BaseURL + Service Location 黑名单）。dash.js 把"卡顿"定义为缓冲间隙超过 0.3s、`smallGapLimit` 默认 1.5s。ExoPlayer 的 `DefaultLoadErrorHandlingPolicy` 明确区分**换位置（location fallback）**与**换码率轨（track fallback）**：只有 403/404/410/416/500/503 这类"资源不可用"才配触发换源，超时和连接失败走的是指数退避重试；失败的位置会被短期排除。

对照下来，本项目最突出的偏差是：**用"重开整条流"去回应"超时/慢"这类本该重试而非换源的信号**。ExoPlayer 的默认答案（超时→重试、4xx/5xx→换源）值得直接借鉴：客户端层的换源动作应该只在 `state == Error` 且错误是可恢复的资源类错误时发生，其余的慢与卡都归内核重试 + ABR 降档。

---

## 六、改造路线（按性价比排序）

**P0 — 把"卡顿转圈"压下去（1~2 天，纯内核）**

1. 换 host 时撤销旧 host 上的在飞段并用新 host 重发（`source.rs` 的 `maybe_switch_host` 里给 `PendingHttpFetch` 加取消/作废标记）。
2. join 超时收紧：上限从 30s 降到 8~10s，慢网时不再反向放大。慢段放弃后走同步 fetch 兜底的代价远小于 30s 冻结。
3. 切换判定脱离 `read_range`：由预取线程或盒外的诊断轮询驱动，保证 demux 阻塞期间也能换 host。

做完这三条，**同一媒体换 host 这一类切换就基本无感了**，而它是实际发生频率最高的一类。

**P0 — 让客户端停止"用重开解决慢"（半天，纯客户端）**

4. starve 分支降级：不再 `open_dash`，改为只做两件事——（a）触发降档，（b）若确实要换链路，也要求 `state == Error` 或字节停滞 ≥15s 且缓冲窗 < 1 秒（按秒口径）。把 starve 的 20s 冷却提到 60s。
5. stall 重开保留但门槛提到 30s（当前 15s 太容易与慢网起速期重合）。

**P1 — 收敛成单一决策器（2~3 天，重构）**

6. 把 ABR / starve / stall / self-heal 四路合并成一个"网络状态机 → 动作"的纯函数：输入 `(state, buffer_seconds, supply_bps, demand_bps, seconds_since_last_action)`，输出 `Noop | Downshift | Upshift | SwitchHost | Reopen(next_url)`。所有冷却、游标、防双开标志收进这个状态机的内部状态，poll 里只调用一次。现在"同 tick 多分支竞争"这类问题会从根上消失，而不是靠标志位打补丁。
7. 缓冲口径统一为秒：`buffer_seconds = window_bytes / demand_bps × 8`。阈值从 8MB/3MB/12MB 改成 4s / 1.5s / 6s 这类与画质无关的量。
8. 修掉 `cache_end` 混用桶覆盖的问题（诊断字段拆成 `demux_window` 与 `preload_covered`，策略只认前者）。

**P2 — 治本（需要内核新能力）**

9. 影子缓冲切换：新会话后台 open + preload 到当前位置之后，旧会话继续出帧，缓冲达阈值后原子切换 + 时钟对齐。这是让"换链路/换画质"也无感的唯一路径。
10. 段边界切档：若要让 ABR 变成高频低成本操作，需要内核支持在同一会话内切换 Representation（对应 HLS/DASH 的 IDR 边界切换）。在此之前，ABR 的迟滞应该继续加大（降档后 60s 内不升档）。

---

## 七、结论

**能不能做到无感？** 分两半回答。CDN host 级别的切换：**能，而且已经写好了九成**，缺的是"撤销在飞段、收紧 join 超时、让切换判定在阻塞期可达"这三件事，做完即可做到用户完全不可感知。换整条链路和换画质：在现有 `open()` 语义下**不可能**无感，除非内核提供影子缓冲或段边界切档。在此之前，正确做法不是继续调阈值，而是承认它是昂贵操作、把它做成分钟级的低频事件。

**现有策略够不够好？** 单点判断大多是正确且有实测依据的，但整体结构存在"用昂贵操作做频繁决策"的错配，复杂度全部由此派生。现在的策略树不是"不合理"，而是"在没有 O(段) 级切换能力的前提下，被迫用补丁逼近一个它无法达到的目标"。建议按 P0 → P1 → P2 的顺序推进：先花一两天把内核换 host 补成真正的无感（收益最大、风险最小），再用单一决策器把客户端的四路策略收敛成一个可推理的状态机，最后再评估影子缓冲的投入是否值得。

## 局限性

本报告的结论来自对当前工作副本代码的静态分析（`src/player_window.rs`、`src/player/mod.rs`、`src/cdn.rs` 与 Erika 的 `source.rs`、`core.rs`），未做运行时验证。慢网下的具体停顿时长（如 join 超时的实际取值、起播门闸的命中率）需要用 `%TEMP%` 下的 `diag.log` 中 `[net]`、`[abr]`、`[starve]`、`[stall]` 各行与 `mhost_switch` 事件（`ERIKA_HTTP_TRACE`）交叉核对。ExoPlayer 的具体常量值随 Media3 版本变化，报告只引用了其策略语义（超时重试 vs 资源错误换源），未引用数值。

## 代码引用

- `src/player_window.rs:1890-1930` 客户端候选链构建；`:2336` poll 周期；`:2401-2592` self-heal 与续播；`:2830-3038` ABR；`:3042-3125` stall；`:3126-3293` starve；`:8035-8041` 码率需求表
- `src/player/mod.rs:149-266` 候选构建与测速；`:291-311` 队列与 audio_lead_time；`:412-452` open_streams
- `src/cdn.rs:16-37`、`src/cdn.rs:55` CDN 列表与 `MAX_CDN`
- `D:\Projects\Erika\crates\erika\src\source.rs:962-969` 多 host 常量；`:1104-1138` maybe_switch_host；`:1179-1235` 带宽估计与自适应段/超时；`:1266-1303` publish_diag；`:1376-1410` take_prefetch；`:1643-1648` 预取段 spawn；`:2505-2640` read_range；`:2797-2825` 音频窗口与并行度
- `D:\Projects\Erika\crates\erika\src\core.rs:1264-1290` 异步 open；`:1353` 时钟归零

## 参考

1. [RFC 8216 - HTTP Live Streaming](https://datatracker.ietf.org/doc/html/rfc8216)
2. [DASH-IF Interoperability Points](https://dashif.org/guidelines/iop-v4.2/)
3. [dash.js Settings（stallThreshold / smallGapLimit / 黑名单）](https://github.com/Dash-Industry-Forum/dash.js/blob/development/src/dash/models/MediaPlayerModel.js)
4. [hls.js Content Steering 实现](https://github.com/video-dev/hls.js/blob/master/src/controller/content-steering-controller.ts)
5. [ExoPlayer DefaultLoadErrorHandlingPolicy API 参考](https://developer.android.com/reference/androidx/media3/exoplayer/upstream/DefaultLoadErrorHandlingPolicy)
6. [BOLA：缓冲占用的最优自适应码率（SIGCOMM 2016）](https://dl.acm.org/doi/10.1145/2934872.2934896)
