# 播放卡顿（"一卡一顿"）与"自动暂停 + 提示横条卡住"根因报告

> 调查对象：`D:\Projects\bili-rs`（工作区当前代码，含未提交改动）+ `D:\Projects\Erika`（本地 path 依赖内核）。
> 基线提交：`573a29c`（HEAD），工作区有未提交修改（`M src/playback/mod.rs`、`M src/playback/policy.rs`、`M src/api/cdn.rs` 等）。
> 所有行号以**当前工作区文件**为准。
>
> 证据分级约定：
> - **【代码事实】**：直接在源码中读到的语句/常量/结构，可复现定位。
> - **【推断】**：由代码事实推出、但未在真机上验证的因果链。
> - **【需真机实测】**：必须靠运行日志/抓包才能判定。
>
> 本文档**未修改任何源码**。相关既有资料：`.scratch/reports/_LEDGER.md`、`research_report_cdn_switch_vs_piliplus.md`、`design_http_source_sequential_rework.md`、`design_playback_source_rework.md`、`research_report_playback_diagnosis.md`。

---

## 0. 结论速览（先看这段）

### 0.1 "一卡一顿"的根因排序

| 排序 | 根因 | 证据强度 | 影响面 | 是否可当天改善 |
|---|---|---|---|---|
| **1** | **需求估算失真**：`policy::qn_demand_bps` 是硬编码 `1080P=3.0Mbps` 的粗表，而 B 站 1080P 实际常见 4~6Mbps。需求被低估 → `supply/demand` 比值虚高、"缓冲秒"被高估 → **该降档时不降档**，缓冲在低位持续抖动 = 一顿一顿 | 【代码事实】+【推断】 | 长视频全程 | ✅ 改 30 行 |
| **2** | **饥饿判据有 0.6 死区**：`STARVE_RATIO=0.6` + `buffer_sec<2s` 双条件。供给处于需求的 0.6~1.0 倍这一"轻微但持续不足"区间时**不降档、不提示、不动作**，只表现为卡 | 【代码事实】 | 弱网/被限速时全程 | ✅ 改判据 |
| **3** | **CDN 限速**：Erika 仍是 `256KB/段 × N 段并行 Range` 的"下载器"访问模型（顺序长读 S3 **完全未落地**），客户端还默认走 3 个华为云镜像（实际 `cdn.json = ["hw08c","hw","hw08h"]`），绕过 B 站 GSLB | 【代码事实】 | 全程 | ⚠️ 改配置 1 分钟 |
| **4** | **音频下溢 → 内核丢视频帧救音频**：`release_video_frame_for_buffering_audio_scan` 会为了推进音频恢复扫描而**丢弃已解码视频帧**（`Erika/playback.rs:2441-2459`），画面表现为丢帧/停顿 | 【代码事实】 | 弱网 1080P60/4K | ❌ 需内核改 |
| **5** | **UI 线程周期性重活**：渲染 tick 与 UI 线程同源（`SwapChainPanelEvent::Rendering` 回调内同步 `render_tick`），而 UI 线程上每 500ms 有一轮全量重渲染 + 每 5s 一次同步文件写 + 每 30s 一次同步 WLAN API | 【代码事实】 | 全局帧率稳定性 | ✅ 移后台 |
| **6** | **帧队列仅 8 帧**（`video_frame_queue_capacity: 8`），且该值同时决定 D3D11VA 硬解池下界（队列 8 → 26 片） | 【代码事实】 | 解码突发吸收能力 | ⚠️ 有副作用 |
| **7** | 周期性换源/升降档：`SwitchHost` 判据缺"demux 是否在等字节"守卫，且 3 候选 + 10s 冷却允许每 10s 一次换 host | 【推断】 | 周期性扰动 | ✅ 加守卫 |

**一句话**：`bili-rs` 现在最可能不是"被一件事卡住"，而是**"策略认为网络够好（因为需求估算偏低）+ 实际供给略低于真实需求（因为 CDN 限速）+ 内核为了保音频丢视频帧"**这三者叠加，于是表现为"不换源、不降档、就是一顿一顿"。

### 0.2 "自动暂停 + 横条 + 卡住"的结论

- **自动暂停不是内核行为，是宿主打开链路的行为**：【代码事实】宿主侧只有两处显式 `pause()`——`player.rs:1683`（用户点播放键/空格）与 `player.rs:2645`（用户打开弹幕输入框）。策略明确选择"不暂停"（`player.rs:5389-5390` 注释与实现）。真正的"暂停感"来自 `open_settled()` 在**内核实为 `Opening`** 时把 `play_state.is_playing` 置 `false`（`player.rs:3907`）——而换源/切档走的 `open_dash` 是异步的，100ms 收尾时几乎必然还在 `Opening`。
- **横条（`switch_notice`）在换源路径上会永久挂屏**：【代码事实】`open_settled()` 的 `Opening` 分支（`player.rs:3889-3908`）**不清 `switch_notice`**，而后续 `poll_tick()` 的"换源 Ready 续播"分支（`player.rs:4748-4766`）也**不清**。于是"— 正在切换画质…"/"— 网速不足，自动降到「720P」…"一旦经异步 open 落在 `Opening`，就再也没有清除点。

### 0.3 与既有研究的关系（避免重复劳动）

`research_report_cdn_switch_vs_piliplus.md` 已确立"Erika 是分段 Range 下载器模型、被 CDN 限速"这一结论。本报告**不重复该结论**，重点回答"这些改造落地后为什么还是卡"，并在 §6 逐条核对 `design_http_source_sequential_rework.md` 的落地情况：

| 阶段 | 内容 | 落地状态（本次核对） |
|---|---|---|
| S0 | `DEFAULT_READ_AHEAD_BYTES` 2MB→4MB | ✅ 已落地（`Erika/source.rs:1803`） |
| S1 | `cdn.json` 改 `["default","ali"]` | ❌ **未落地**，实际是 `["hw08c","hw","hw08h"]` |
| S2 | deadline 过期预刷新 + 403 重拉 play_url | ❌ 未落地（全仓无 `deadline` 解析） |
| S3 | `StreamBuffer` + `SequentialReader` + `read_range_stream` | ❌ **完全未落地**（`ERIKA_HTTP_SEQUENTIAL`/`StreamBuffer`/`SequentialReader` 在 Erika 全树 0 命中） |
| S4 | 切换默认到新路径 | ❌ |
| S5 | 删除旧分段预取/桶/host_epoch | ❌ |

**结论：限速问题（S3）一点没动，而 S1 这个"1 分钟就能做"的缓解措施也没做。**

---

## 1. 播放数据通路（逐段 + 行号）

```
卡片点击 → window_bus → PlayerWindow::create → 详情加载(后台)
  → detail 就绪 → maybe_open()
    → build_cdn_candidates()  ← 同步测速（可能阻塞 UI 线程 ≤2s）
    → Player::open_dash()     ← UI 线程同步提交；Erika 内部异步拉流
      → Erika: HttpRangeSource + 分段预取线程（256KB/段）
      → demux 线程 (FFmpeg AVIO read_range)
      → 解码线程（D3D11VA 硬解，池深由队列容量推导）
      → Player::tick()  ← UI 线程每合成帧调用 render_tick()
        → Erika renderer → wgpu → SwapChainPanel（经 PanelProxy）
```

### 1.1 playurl 请求

| 步骤 | 位置 | 事实 |
|---|---|---|
| 播放地址接口 | `src/api/video.rs:1075` | `service.client().video().play_url(params)`，参数 `quality(qn)` / `format_flags(16)` / `fourk(true)`（`src/api/video.rs:1071-1074`） |
| 同步包装 | `src/api/video.rs:1324-1335` | `play_stream_for_qn_with_cdn` 用 `service.block_on(async {…})`——**同步阻塞调用**，必须由调用方放到后台线程 |
| 调用点（详情） | `src/window/player.rs:2079` | `cx.spawn_background(...)` ✅ 后台 |
| 调用点（画质/分P 切换） | `src/window/player.rs:2476` | `cx.spawn_background(...)` ✅ 后台 |
| 调用点（自愈重拉） | `src/window/player.rs:3590-3622` | `cx.spawn_background(...)` ✅ 后台（注释 `3580-3583` 记录了"曾经在 UI 线程直接调 → 整窗卡死"的教训） |

**源选择（候选构造，第一层）**：`src/api/video.rs:1083-1200`
- 候选 = `base_url` + 全部 `backup_url`，剔除 TF 直链（`/v1/resource/`）→ 去重 → 截断 4 条（`video.rs:1135-1153`）；
- 分级 `SourceClass { Mirror, Official, Pcdn }`（`video.rs:1403-1413`），排序 Mirror > Official > Pcdn（`video.rs:1167-1177`）；
- 绝不直接使用 PCDN/MCDN（`video.rs:1642-1663`）。

### 1.2 候选源构造（第二层：多 CDN 镜像）

| 步骤 | 位置 | 事实 |
|---|---|---|
| CDN 名单 | `src/api/cdn.rs:35-56` | 20 个可选镜像 |
| 上限 | `src/api/cdn.rs:74` | `MAX_CDN = 3` |
| 实际配置 | `%LOCALAPPDATA%\bili-rs\cdn.json` | **实测读取结果：`["hw08c","hw","hw08h"]`** |
| 默认值（代码兜底） | `src/api/cdn.rs:100` | 无配置文件时 `["default"]`（即 B 站 GSLB 选路） |
| host 替换 | `src/api/video.rs:1603-1619`、`1669-1675` | `replace_mirror_host`：仅 `/upgcxcode/` 路径可换 host，保留 path+签名、清非标端口、去 `bw=` |
| 候选列表构建 | `src/playback/mod.rs:312-378` | 每个所选 CDN 名 → 一条 URL；去重；≤1 条时不测速 |
| 综合排序 | `src/playback/mod.rs:343-363` | 并行测速（0.6 权重）+ 历史失败分（0.4） |
| 结果缓存 | `src/playback/mod.rs:182`、`331-341`、`371-376` | 60s TTL，key = `{names}\|{base}`（含完整签名） |

### 1.3 probe 预探测

| 项 | 位置 | 事实 |
|---|---|---|
| 测速客户端 | `src/playback/mod.rs:210-221` | 进程级复用，`timeout(2s)` |
| 单候选测速 | `src/playback/mod.rs:236-281` | `Range: bytes=0-65535`，读满 64KB 即停；206 或（200 且 Content-Length 已知）才计分 |
| 并行测速 | `src/playback/mod.rs:284-299` | 每候选一个 OS 线程，`thread::scope` 内 join |
| **执行线程** | `src/playback/mod.rs:548-551`（由 `open_streams` 调用） | **⚠️ 同步跑在 UI 线程**（缓存未命中时）——最坏 2s 冻结。缓解：`warm_cdn()`（`player.rs:2385-2411`）在详情就绪时后台预热 |
| 后台 HEAD 探测 | `src/api/video.rs:1345-1373` | 3s 超时 HEAD，2xx/403 视为可连接；调用点 `player.rs:2298-2299` ✅ 后台；结果只作诊断（`player.rs:1347-1349`） |

### 1.4 `open_dash` / `open` 打开

| 项 | 位置 | 事实 |
|---|---|---|
| 宿主入口 | `src/playback/mod.rs:470-472`（`open_dash`）→ `538-618`（`open_streams`） |
| 阻塞性质 | `src/playback/mod.rs:462-463`、`578` | `runtime.open(request)` 在 **UI 线程同步提交**；注释明确"Erika open 是异步的，提交完成 ≠ 拉流完成" |
| open 前动作 | `src/window/player.rs`（`maybe_open` 尾部，`arm_one_shot(OpenSettled)` 在 `3842`） | `pause_rendering()` → `open_dash()` → 100ms 后 `OpenSettled` |
| 100ms 收尾 | `src/window/player.rs:3846-3943` | 六分支决定 play / preload / 保持暂停（详见 §3） |
| 渲染暂停防呆 | `src/playback/mod.rs:828-836` | 暂停超 1s 自动恢复 |

### 1.5 Erika demux / 解码

| 项 | 位置 | 事实 |
|---|---|---|
| 源实现 | `Erika/crates/erika/src/source.rs:630`（`HttpRangeSource`） |
| 前向缓冲 | `source.rs:1803` `DEFAULT_READ_AHEAD_BYTES = 4MB`；`source.rs:3833` `AUDIO_DEFAULT_READ_AHEAD_BYTES = 2MB` |
| 后向缓冲 | `source.rs:1807` `DEFAULT_BACK_BUFFER_BYTES = 4MB`；`source.rs:3836` 音频 1MB |
| **段大小** | `source.rs:1815` `SEEK_PREFETCH_SEGMENT_BYTES = 256KB`；`source.rs:1828` 下限 `32KB`；动态值 `source.rs:2139-2148`（`est_bps × 3s`，钳 `[32KB, 256KB]`） |
| **并发段数** | `source.rs:3842-3858` `ERIKA_HTTP_PREFETCH_PARALLEL` 默认 **2**；音频固定 2（`source.rs:2575-2576`）；音频优先相位视频压到 1（`source.rs:2577-2580`） |
| 预取启动条件 | `source.rs:2490-2536` | **只有 `range.end > cache_end` 时才补段**（读到窗口边缘）；整片预载桶覆盖时短路 |
| 窗口硬约束 | `source.rs:2557-2564` | 在飞段+新段不得越过 `cache_end + read_ahead_bytes` |
| demux→同步 fetch 预算 | `source.rs:2981` `HTTP_FETCH_TOTAL_BUDGET = 20s`；退避 `2973-2997` |
| 段 join 超时 | `source.rs:2156-2171` | `[5s, 8s]`，`max(5s, min(seg/est_bps×1.5, 8s))` |
| 解码偏好 | `src/playback/mod.rs:423` | `VideoDecodePreference::default()` = Windows 上 `D3d11va`（`Erika/playback.rs:637-642`） |
| 硬解池 | `Erika/ffmpeg.rs:2204-2208` | `d3d11va_pool_floor = base + reference_surfaces + consumer_headroom(consumer_queue_frames)`；注释 `ffmpeg.rs:2107`：**队列 3 → 21 片，队列 8 → 26 片** |
| 池上限 | `Erika/ffmpeg.rs:2226-2236` | 旧固定值 60（H264/HEVC）/40（VP9/AV1）作为**上限** |

**⚠️ 关键结论（回答"DecoderConfig 是否被宿主设置过"）**：
**【代码事实】** 宿主**不能**直接设置 `DecoderConfig`——它是 Erika 内部类型，由 `VideoDecodePreference::decoder_config(video_frame_queue_capacity)`（`Erika/playback.rs:615-627`）推导，其中只有 `d3d11va_consumer_queue_frames` 来自宿主的 `video_frame_queue_capacity`。**宿主调的 `video_queue = 8` 同时决定了硬解池下界**（`Erika/playback.rs:612-614` 注释明说"不会出现队列调大、池没跟上"）。所以"把帧队列从 30 降到 8"这个止血动作，**顺带把硬解池从（旧值）压到 26 片**。

### 1.6 渲染到 SwapChainPanel

| 项 | 位置 | 事实 |
|---|---|---|
| 交换链桥 | `src/window/player.rs:190-288` | `PanelProxy` 实现最小 `ISwapChainPanelNative` vtable，把 Erika 的 `SetSwapChain` 转发给 reactor 的 `request_set_swap_chain`（`player.rs:255-279`） |
| attach | `src/playback/mod.rs:439-455` | `WgpuSurfaceKind::WindowsSwapChainPanel` |
| **驱动源** | `src/window/player.rs:1744-1763` | `surface.observe_surface` 收到 `SwapChainPanelEvent::Rendering` → **回调内直接 `p.tick()`**（不排队，注释 `1729-1730`） |
| 渲染 tick | `src/playback/mod.rs:823-883` | `runtime.render_tick(host_secs)`；耗时写入 `record_tick_us`（`861`） |
| 满频理由 | `src/playback/mod.rs:815-822` | "不能按视频帧率节流…否则 60fps 视频砍到 30fps，视觉上'一顿一顿'" |
| 渲染暂停 | `src/playback/mod.rs:886-898` | `pause_rendering` / `resume_rendering` |

**⚠️ 关键结论**：
**【代码事实】** 渲染节拍 = **XAML 合成帧回调**（每 UI 帧一次），**与 UI 线程完全同源**。UI 线程一旦被同步调用（网络/文件/锁/重渲染）占住，`Rendering` 回调就不会被调用 → **视频画面直接丢帧/停帧**，而音频由独立音频线程继续播。这是"画面一顿一顿、声音正常"的结构性原因。

### 1.7 定时器与缓冲窗口一览

| 定时器 | 周期 | 位置 | 备注 |
|---|---|---|---|
| `Poll` | 500ms | `player.rs:1005-1012`（arm）+ `1428-1431`（派发） | 自唤醒链 |
| `Fps` | 1s | `player.rs:1015-1022` | 采样诊断 |
| `ControlsTick` | 1s | `player.rs:1025-1032` | 控制条自动隐藏 |
| `SurfaceResize` | 150ms 去抖 | `player.rs:1878-1892` | 交换链重建 |
| `OpenSettled` | 100ms | `player.rs:3842` | open 收尾 |
| 进度心跳 | 5s | `player.rs:5405-5419` | **同步文件 IO，UI 线程** |

| 缓冲窗口 | 值 | 换算（1080P ≈3Mbps / 音频 256Kbps） |
|---|---|---|
| 视频前向 | 4MB | ≈10.7s |
| 视频后向 | 4MB | seek 回退用 |
| 音频前向 | 2MB | ≈64s |
| 音频后向 | 1MB | |
| 宿主策略看到的"缓冲秒" | `demux_cache_end - cache_start` ÷ `qn_demand_bps(video)` | `player.rs:5130`、`policy.rs:177-183` |

**【代码事实】`bili-rs` 未启用整片预载桶**：`enable_full_preload`（`Erika/source.rs:2053`）在 `bili-rs/src` 全树 0 命中。因此实际并发 = **视频 2 段 + 音频 2 段 = 4 个 Range 连接**（不是设计文档里说的 5）。

### 1.8 网络 IO 在哪些线程（逐项）

| 行为 | 线程 | 位置 | 风险 |
|---|---|---|---|
| playurl 接口 | 后台（`spawn_background`） | `player.rs:2079` / `2476` / `3590` | ✅ |
| 候选测速 `probe_speeds` | **UI 线程（缓存未命中时）** | `playback/mod.rs:548-551` → `343` | ⚠️ 最坏 2s |
| `runtime.open` 提交 | **UI 线程** | `playback/mod.rs:578` | ⚠️ 同步提交 |
| Erika 分段预取 HTTP | Erika 内部线程池 | `Erika/source.rs:2616-2622` | ✅ 不在 UI |
| Erika demux 同步 fetch | demux 线程 | `Erika/source.rs:2490+` | ✅ 不在 UI（但会阻塞 demux） |
| 进度上报 | 后台 async task | `api/video.rs:1879` | ✅ |
| 详情/评论/弹幕/字幕 | 后台 | `player.rs:2079/2298/2361/2614` 等 | ✅ |
| **进度落盘 `save_progress`** | **UI 线程** | `player.rs:5415` → `4127-4170`（含 `create_dir_all` + `fs::write` + `rename`） | ⚠️ 每 5s 一次同步磁盘 IO |
| **WiFi SSID 查询 `current_ssid`** | **UI 线程** | `player.rs:4979` → `4276-4283`（WinRT `NetworkInformation::GetInternetConnectionProfile` + `WlanConnectionProfileDetails`） | ⚠️ 每 30s 一次同步 WinRT 调用 |
| 弹幕/评论 UI 重渲染 | UI 线程 | `player.rs:5588-5615`（渲染期快照） | ⚠️ 每 500ms 一轮 |

---

## 2. "一卡一顿"根因候选逐条判定

### a. 渲染循环与 UI 线程同源 —— **【成立】**（结构性根因之一）

**代码事实**：
1. `SwapChainPanelEvent::Rendering` 回调内**同步**调用 `p.tick()`（`player.rs:1755`），注释 `1729-1730` 明确"Rendering 事件不排队（每帧排队会让整棵树每帧重渲染）"。
2. `tick()` 里是 `runtime.render_tick(host_secs)`（`playback/mod.rs:845`），**present 必须在 UI 线程**（`playback/mod.rs:3-6` 模块头："SwapChainPanel 的交换链 Present 必须在 UI 线程（XAML 合成器线程亲和）——后台线程渲染的画面合成器不读取（实测 render_video 在跑但黑屏）"）。
3. UI 线程上的阻塞项（§1.8 表）：候选测速 ≤2s、`runtime.open` 同步提交、每 5s 同步文件写、每 30s 同步 WinRT WLAN 查询。
4. **每 500ms 一次全窗口重渲染**：`poll_tick` 尾部按 `key = (playing, shown_pos)` 去重（`player.rs:5460-5474`），而播放中 `shown_pos` 每 tick 都变 → **key 每 tick 都不同** → 写 `play_state`（`5500`）→ `view()` 重跑 → `render_body` 深拷贝详情模型（`5581` `Arc::new(d.clone())`）+ 组装整棵视图树（含评论列表 / 相关视频 / 控制条）。

**【推断】** 若 `view()` + XAML reconciliation 的单次耗时接近或超过 16.7ms，则每 500ms 会出现一次"渲染帧被吞掉"，用户感知为**周期性顿一下**（周期约 0.5s）。若同时发生候选测速/磁盘写，则顿感加重。
**【需真机实测】** 用 FPS 面板的 `渲染 ui={ui_fps}fps tick(n=… avg=… max=…ms)` 字段（`player.rs:3417`）测量：`ui_fps` 是否稳定 60、`tick_max` 是否偶发 >16ms、掉帧是否与 500ms 节拍对齐。

### b. 饥饿（starvation）判据 —— **【部分成立，存在两个真实缺口】**

**判据原文**（`policy.rs:193-197`）：

```rust
pub fn is_starving(s: &Snapshot) -> bool {
    s.since_open_sec >= RAMP_GRACE_SEC            // 10s（79）
        && s.supply_bps < STARVE_RATIO * s.demand_bps   // 0.6 倍（26）
        && buffer_sec(&s.video, qn_demand_bps(s.current_qn)) < STARVE_BUFFER_SEC  // <2s（33）
}
```

供应链：`supply_bps = (video.est_bps + audio.est_bps) × 8`（`player.rs:5049`，源内 2s EMA 实时口径）；`demand_bps = qn_demand_bps(current_qn) + 256kbps`（`player.rs:5075`）。

**缺口 1（最重要）：需求是被"猜"的，不是被"测"的。**
**【代码事实】** `qn_demand_bps` 是硬编码表（`policy.rs:295-307`）：360P=0.5 / 480P=1.0 / 720P=2.0 / **1080P=3.0** / 1080P60=4.0 / 4K=6.0 Mbps，注释自承"粗估有 ±50% 误差"。
**【推断】** B 站 1080P 高码率片源实际可达 4.5~6Mbps。若真实需求 4.5Mbps 而表里写 3.0Mbps：
- `ratio` 被高估 ~45%（真实 0.78 被算成 1.13）→ **不满足 `supply < 0.6×demand`** → 永不降档；
- `buffer_sec` 分母偏小 → 缓冲秒被高估 ~45%（真实 1.5s 被算成 2.2s）→ **`<2s` 也不成立**；
- `is_healthy` 里的 `buffer_sec >= 12s` 反而更容易成立 → 可能触发**不该有的升档**（升到带不动的档 → 又一次重开）。
- 两条判据同时失效 ⇒ **用户持续卡顿，而策略全程显示 `Hold`**。这与用户"卡但什么都没发生"的主观描述高度吻合。

**缺口 2：0.6 比例阈值留出的"死区"。**
**【代码事实】** 只有当供给跌破需求的 **60%** 才判饥饿。供给处于 **60%~100%** 区间时，缓冲只降不升（尤其需求估算偏低时更常见），但策略**不降档、不提示、不换源**（`decide` 走 `Hold`，`policy.rs:385`）。
**【推断】** 这个区间正是"能播但一直不够"的真实弱网区间——卡顿最明显、策略最沉默。

**缺口 3：降档冷却 60s 放大伤害。**
**【代码事实】** `DOWNSHIFT_COOLDOWN_MS = 60_000`（`policy.rs:52`）。降档目标由 `downshift_target` 用**同一张低估表**算 `qn_fits`（`policy.rs:228-248`＋`286-288`）→ 可能降到的档仍然不够 → 但 60s 内不许再降。
**【推断】** 一旦第一次降档没降够，接下来整整一分钟持续卡顿。

**误判风险（反向）**：`buffer_sec` 使用 `demux_cache_end`（`player.rs:5130`，不含桶）——若 Erika 的 demux 窗口读数与真实可播余量不一致，也会误判。当前无桶，风险较低。

### c. 帧队列 / 解码池 —— **【部分成立】**

**【代码事实】**
- `video_frame_queue_capacity: 8`、`audio_frame_queue_capacity: 16`、`audio_lead_time: 1500ms`、`VideoDecodePreference::default()`（`playback/mod.rs:406-432`）。
- 8 帧 ≈ 133ms@60fps / 266ms@30fps 的视频 handoff 缓冲；**同一数字决定 D3D11VA 硬解池下界**（队列 8 → 26 片，`Erika/ffmpeg.rs:2107`、`2204-2208`）。
- 该值来自一次止血回退（`playback/mod.rs:407-414` 注释：24 帧曾把 render 取帧负载翻 3 倍 → `render_tick` 0.6→14.5ms → 音频帧 channel 满 → 音频背压 fatal → AppHang）。**根因不是帧队列大，而是"音频 pump 与渲染 present 未解耦"**（注释自承"待治本"）。

**【推断】** 8 帧在解码抖动（硬解突发、GPU 队列满）时吸收余量偏小，一次解码停顿即表现为画面顿一下。
**【需真机实测】** FPS 面板的 `背压丢帧+{drop_delta}` 与 `解码=xx fps`（`player.rs:3417`）：若播放中 `背压丢帧` 持续增长，即坐实"队列/池不够 → 丢帧"。

### d. 反复换源/升降档 —— **【部分成立（周期性换 host 是真实风险），升降档抖动已修】**

**已修复的部分（不要重复排查）**：
- `upshift_target` 的单位错（bps 当 B/s）已修，并复用 `qn_fits` + 总需求校验（`policy.rs:250-283`，测试 `policy.rs:725-748`）。
- 同 tick 双开重开：已由"每 tick 最多一个 Action"的结构消除（`policy.rs:148-150`）。
- `poll_last_key` 去重吞掉动作：已改为"跳过写入而非跳过整个 tick"（`player.rs:5465-5473`）。

**仍然存在的周期性风险（新发现）**：
**【代码事实】** `SwitchHost` 判据（`policy.rs:336-343`）：

```rust
if s.candidate_count >= 2
    && s.since_open_sec >= RAMP_GRACE_SEC
    && s.video.stalled_sec >= HOST_DEAD_VIDEO_STALLED_SEC   // ≥9s（74）
    && s.audio.stalled_sec < HOST_ALIVE_AUDIO_STALLED_SEC    // <2s（76）
    && s.since_switch_ms >= SWITCH_HOST_COOLDOWN_MS           // ≥10s（50）
```

而 `stalled_sec` 的定义是"`downloaded_bytes` 最近增长的时刻距今"（`player.rs:5090-5092`、`5132`、`5138`）。

**对比 Erika 自己的死连判据**（`Erika/source.rs:1974-1978`）：

```rust
// 死连：长时间无字节，**但 demux 仍在调用 read_range（播放活跃）**。
let stalled = t.saturating_sub(self.last_byte_ms) > MULTI_HOST_STALL_MS
    && t.saturating_sub(self.last_read_call_ms) < MULTI_HOST_ACTIVE_MS;   // ← 宿主没有这个守卫
```

**【推断】** 客户端判据缺"demux 正在等字节"守卫。而 Erika 的预取**只在读到窗口边缘时才补段**（`source.rs:2504` `if end > cache_end { return; }`）+ 窗口硬约束 `cache_end + read_ahead`（`source.rs:2564`）。当视频窗口填满 4MB（≈10.7s 余粮）时，视频流**合法地停止产生字节**，`stalled_sec` 开始累积；而音频窗口 2MB 需 ≈64s 才填满，这段时间音频仍在增长（`audio.stalled_sec < 2s` 成立）→ **双流对照误判为"视频 host 已死"→ `SwitchHost`**。冷却 10s、候选 3 个 ⇒ 最坏每 10s 换一次 host，并给**健康 host**记失败分（`player.rs:5252-5258`）。

**【需真机实测】** 判别信号：`[policy]` 日志（`player.rs:5225-5227`）里是否周期出现 `vstall=9..30s astal=0..2s -> SwitchHost`；以及 `[net]` 日志（`player.rs:5001-5013`）里 `V: speed=... dl=...B` 是否长期不变。

**换 host 是否会造成画面停顿？**
**【代码事实】** 换 host 只替换 URI + 作废旧 host 的在飞段并按新 host 重发（`Erika/source.rs:1982-2025`），**缓存字节不丢**（`source.rs:1944-1945` 注释："字节偏移缓存、预载桶、prefetch 队列全部保留"）。
**【推断】** 换 host 本身通常**不可见**；它的伤害是间接的——① 新 host 起速期 `est_bps` 重置（`refresh_bandwidth` 拉模型，`source.rs:2125-2128`）；② 旧 host 被无辜记失败分，污染后续排序（`api/video.rs:1534-1552`）；③ 与"降档"叠加时才会产生可见重开。因此**换 host 大概率不是"一顿一顿"的直接原因**，而是"策略在瞎忙"的证据。

**升降档才是可见停顿**：降档/升档都经 `switch_qn_request` → 完整 `open_dash`（丢弃全部缓冲、时钟归零，`policy.rs:14-16` 注释自承"单次可见停顿 20s 量级"）。

### e. 缓冲窗口 / reconnect 参数 —— **【成立：参数未与 PiliPlus 对齐，且 reconnect 语义仍是"新请求"】**

| 参数 | bili-rs 现值 | PiliPlus/mpv 对照 | 位置 |
|---|---|---|---|
| 前向缓冲 | 4MB ✅（已对齐） | `demuxer-max-bytes` 4MiB | `Erika/source.rs:1803` |
| 后向缓冲 | 4MB ✅ | 4MiB | `Erika/source.rs:1807` |
| **连接模型** | 每 256KB 一个 Range 请求 + 一线程 | **单连接 open-ended 顺序读** | `Erika/source.rs:1815`、`2616` |
| 并发连接 | 视频 2 + 音频 2 = 4 | 2（video + audio 各 1） | `Erika/source.rs:2575-2583` |
| 段 join 超时 | 5~8s | 不适用 | `Erika/source.rs:2156-2171` |
| 同步 fetch 预算 | 20s | 不适用 | `Erika/source.rs:2981` |
| 内核自发换 host | 6s 无字节 + demux 活跃 | 不适用 | `Erika/source.rs:1975-1976` |
| 客户端换 host | 9s + 双流对照 | 不适用 | `policy.rs:336-343` |

**【代码事实】** 宿主对上述 Erika 参数**没有任何设置入口**（`PresenterConfig` 只暴露 `video_frame_queue_capacity` / `audio_frame_queue_capacity` / `PlaybackSessionConfig`，`playback/mod.rs:415-431`）。可通过环境变量 `ERIKA_HTTP_PREFETCH_PARALLEL`（`Erika/source.rs:3858`）与 `ERIKA_HTTP_FULLPRELOAD_MAX_BYTES`（`Erika/source.rs:2040+`）影响，但**这不是产品方案**。
**【推断】** "reconnect"在当前实现里等于"再发一个新 Range"，本身就带着新 TCP/TLS 握手成本与 CDN 侧"下载器"特征计数——这是 §3 根因之三的直接来源。

### f. 渲染路径上的同步开销 —— **【部分成立】**

**【代码事实】**
- 每帧路径：`observe_surface` 回调 → `player.try_borrow_mut()`（`player.rs:1751`，RefCell 借用，冲突即跳过本帧）→ `p.tick()`；`tick()` 只做 `render_tick` + 3 次原子操作（`playback/mod.rs:857-861`），**无 IO** ✅。
- 每 500ms 路径（更重）：`render_body` 深拷贝详情模型一次（`player.rs:5581` `Arc::new(d.clone())`）；评论/回复列表 Arc 克隆（`5603`、`5609`）；`thread_open` 克隆（`5608`）。
- policy 快照构造已优化为"只取 3 个字段"，但 `qualities.clone()` 仍在（`player.rs:5068-5074`，注释自承"已知且暂时接受"）。
- 早期报告的"字幕纹理每帧新建""每帧深拷贝模型"多数已在 `a169fac` / `c40c779` 中修掉（当前渲染 tick 内确实无 IO/lock）。

**【推断】** 剩余开销集中在"每 500ms 整窗重建"，而非"每帧渲染"。
**【需真机实测】** `tick_avg` / `tick_max`（`player.rs:3417`）应当很小（<3ms）；若很大，说明 render_tick 本身有问题；若 `ui_fps` 掉而 `tick_max` 正常，说明是**别的 UI 工作**吞了帧。

---

## 3. "自动暂停 + 提示横条 + 卡住"的完整链路

### 3.1 所有"写 `is_playing = false` / 暂停内核"的点

**内核暂停（`Player::pause()`）——只有 2 处，都是用户显式行为：**

| 位置 | 触发 | 性质 |
|---|---|---|
| `player.rs:1683` | `PlayerMsg::TogglePlay`：用户点视频区 / 空格键 | ✅ 用户行为 |
| `player.rs:2645` | `set_danmaku_input_open(true)`：用户打开弹幕输入框 | ✅ 用户行为 |

**结论：【代码事实】宿主不存在任何"策略驱动的自动暂停"。** 策略层明确选择不暂停——`player.rs:5389-5390`：

```rust
// 不暂停（用户定规）：缓冲不足也保持播放态，内核
// 缓冲耗尽后自然定格末帧等数据，到位自动续播
```

**`play_state.is_playing = false` 的写入点（UI 层的"暂停观感"）：**

| 位置 | 场景 |
|---|---|
| `player.rs:1413` | `StreamFailed`：拉流失败 |
| `player.rs:3887` | `open_settled`：内核已 `Error` |
| **`player.rs:3907`** | **`open_settled`：内核实为 `Opening`（异步拉流未完成）→ `is_playing=false` + `buffering=true`** |
| `player.rs:3923` | `open_settled`：切换前是暂停态 |
| `player.rs:3940` | `open_settled`：进窗未点播放（preload） |
| `player.rs:4565`/`4572`/`4583` | 自愈换源中 / 预载换源 / 自愈候选耗尽 |
| `player.rs:5477` | poll：`is_playing: playing`，`playing = p.is_playing()`（`4769`）——**内核真值** |

**【推断，高置信】** 用户说的"播放中自己就暂停了"最可能是 `player.rs:3907` 那条：**每一次降档/升档/自愈换源都会强制把 UI 打成"未播放 + 缓冲中"**，因为 `open_dash` 是异步的，100ms 后的 `OpenSettled` 时内核几乎必然还是 `Opening`。用户在画面上看到的是：播放按钮态翻转 + 转圈 + 横条。

**【需真机实测】** 判别"是宿主伪造的暂停还是内核真暂停"：看 `[perf][KERNEL] state` 转换打点（`player.rs:4462-4478`）。若事件序列是 `Playing→Opening→Ready→Playing`，则是打开链路（宿主）；若出现 `Playing→Paused`（无用户操作），则是内核行为，需要去 Erika 查。

### 3.2 `switch_notice`（横条）的全部写入点与清除条件

| # | 写入点 | 文案 | 位置 |
|---|---|---|---|
| W1 | 自愈重拉 play_url 成功后 | "所选镜像多次失败，本视频已临时改用官方源播放" | `player.rs:3587-3589` → `1402` |
| W2 | `switch_qn_request`（手动画质/分P） | "正在切换画质…" | `player.rs:2424` |
| W3 | policy 降档 | "网速不足，自动降到「{label}」以保证流畅播放…" | `player.rs:5281-5282` |
| W4 | policy 升档 | "正在切换画质…" | `player.rs:5301` |
| W5 | policy 慢网提示 | "网络较慢，正在缓冲，稍后自动继续播放…可降低画质或更换 CDN 镜像" | `player.rs:5391-5394` |

| # | 清除点 | 位置 | 条件 |
|---|---|---|---|
| C1 | `StreamFailed` | `player.rs:1421` | 拉流失败 |
| C2 | `reset_for_new_bvid`（切视频） | `player.rs:1983` | 换 bvid |
| C3 | `switch_qn_request` detail 未就绪 / 档位相同 | `player.rs:2438`、`2445` | 早退 |
| C4 | `open_settled` **Error** 分支 | `player.rs:3886` | 内核 Error |
| C5 | `open_settled` **切换恢复**分支 | `player.rs:3911` | `switch_now == Some(true)` |
| C6 | `open_settled` **切换保持暂停**分支 | `player.rs:3922` | `switch_now == Some(false)` |
| C7 | `open_settled` **用户点过播放**分支 | `player.rs:3926` | `req_now > 0` |
| C8 | `open_settled` **preload** 分支 | `player.rs:3938` | 其余 |
| C9 | policy `NotifySlow{clear}` | `player.rs:5385` | 仅当 `net_notice_active.swap(false)` 为 true |

**渲染点**：`player.rs:6594-6629` —— `if let Some(notice) = switch_notice.as_deref()` 就渲染，**没有任何超时**。

### 3.3 判定：横条出现后为什么会"卡住"

**【代码事实 —— 这是本报告最确定的一个缺陷】**

`open_settled()` 的六个分支中，**唯一不清 `switch_notice` 的就是 `Opening` 分支**（`player.rs:3889-3908`）：

```rust
} else if p_state_now == erika::core::PlayerState::Opening {
    // bg_open 未完成（慢网拉流 8-13s 常态）：此刻 seek()/play() 会失败…
    let saved = self.resume_pos.get();
    …
    self.resume_after_heal.store(switch_now == Some(true) || req_now > 0, Ordering::Relaxed);
    self.play_state.is_playing = false;
    self.play_state.buffering = true;
    // ← 没有 self.switch_notice = None;
}
```

而这条分支恰恰是**常态**（注释自己写着"慢网拉流 8-13s 常态"）。后续 `poll_tick()` 的"换源 Ready 续播"分支（`player.rs:4748-4766`）恢复播放时也**不清横条**。

**唯一能在这种情况下清掉横条的路径是 C9**，而 C9 要求 `net_notice_active == true`——`net_notice_active` 只在 **W5（慢网提示）** 时被置位（`player.rs:5388`）。**W3（降档）/ W4（升档）/ W1（镜像降级）都不置位它**，所以：

> **降档/升档/镜像降级这三类横条，只要它们的 open 落在 `Opening` 分支（常态），就永久挂屏，直到用户切视频（C2）或拉流失败（C1）。**

**【推断】** 这正对应"提示一小段文字（切源 / 退回官方源之类的小横条），然后在那里卡住不动"——用户看到的"卡住"既是横条不清除，也是 `buffering=true` + `is_playing=false` 的组合把画面留在"未播放/转圈"观感上（下一 tick `key` 变化后 `buffering` 会被重算为 `false`（`player.rs:5489`：`!playing && dur <= 0.0`，而换源后 `dur` 常仍 >0），于是**转圈与横条状态互相打架**，观感是"卡在半途"）。

**【需真机实测】** 复现步骤：播放 1080P，用 Clumsy 把带宽压到刚好触发一次降档（`[policy] 降档` 日志）→ 观察横条是否永不消失；同时 `[timer100] open 仍在 Opening` 日志（`player.rs:3903-3905`）应当同步出现，即坐实。

### 3.4 自动暂停：内核行为还是宿主行为？

**【代码事实 + 推断】结论：宿主行为（打开链路的副作用），不是内核主动 pause。**

依据：
1. 宿主无策略性 `pause()`（§3.1）；
2. 每次换源/切档必经 `open_settled` 的 `Opening` 分支 → 强制 `is_playing=false`；
3. 内核侧 `is_playing()` 在 `Opening`/`Ready`（未 play 时）确实为 false（`playback/mod.rs:665-673` 转发 `runtime.is_playing()`），所以 UI 显示"未播放"**是忠实的**——问题在于宿主自己制造了这个状态窗口。

**但需要注意一个反向可能**：`poll_tick` 在 Error 自愈后按 `resume_after_heal` 补 `play()`（`player.rs:4756-4758`），且 Erika 的 `seek` 会把状态带到 `Paused`（注释 `player.rs:4700-4701`："先 seek（Ready→Paused）再 play"）。**若时序错乱（seek 之后 play 未跟上），就会真的停在 Paused。**
**【需真机实测】** 抓 `[resume] 播放中纠偏` / `[self-heal] 换源 Ready → 续播` 日志与 `[perf][KERNEL] state` 的先后顺序。

---

## 4. 对照 PiliPlus：它有没有"自动换源 + 提示条"？

**结论：没有。PiliPlus 没有运行中的自动换源，也没有任何"切源提示横条"。**

**【代码事实】**

1. `D:\Projects\PiliPlus\lib\utils\video_utils.dart:23-91` 的 `getCdnUrl` 是**播放前一次性选 URL** 的纯函数：
   - `CDNService.baseUrl` → 直接 `urls.first`（`:30-32`）；
   - 命中 mirror 正则 → `backupUrl` 模式下**原样返回 B 站下发的那个 URL**（`:46-49`，不做 host 替换）；否则替换成用户选择的镜像 host（`:50`）；
   - 全程**没有**任何"运行中改写 URL / 切换 CDN / 升降档"的写入路径。
2. 默认值是 `CDNService.backupUrl`（`lib/utils/storage_pref.dart:283` 的兜底返回）→ 即"用 B 站 GSLB 调度结果，只跳过 mcdn 节点"。
3. 全仓 grep `switchSource` / `换源` / `autoSwitch` / `cdnSwitch` **无命中**（命中的全是 `backupUrl` 这个枚举名与 pb 生成代码）。

**对照意义（判断"bili-rs 的自动换源设计是不是体验灾难"）：**

- PiliPlus 的流畅来自**不折腾**：单连接顺序读（mpv/libavformat）+ 4MB 缓冲 + 不换源。
- bili-rs 的自动换源策略**本身设计是对的**（弱网下 PiliPlus 只能干等），但当前实现有两个致命副作用：
  1. **换 host 会污染 host 评分并重置 `est_bps` 爬坡**（`api/video.rs:1534-1552`、`Erika/source.rs:1982-2025`），且判据缺"demux 活跃"守卫 → 可能周期性空转；
  2. **换画质 = 全量重开**（丢缓冲 + 时钟归零），而横条在异步 open 路径上会永久挂屏 → 用户直接看到"提示条 + 卡住"。
- 因此**问题不在"要不要自动换源"，而在"换源的判据是否只对真失败生效"与"换源期间的 UI 状态机是否自洽"**。

---

## 5. 可实测判别方法（"一卡一顿"到底是哪一类）

打开播放窗口的 FPS 面板（`player.rs:3346-3417`），同时抓 `%TEMP%` 下的诊断日志（`crate::core::diag`）。

### 5.1 三条关键日志

**(1) `[policy]` 行**（`player.rs:5225-5239`，Hold 每 5s 一条，动作立即打印）：
```
[policy] ratio={供给/需求} buf={缓冲秒}s vstall={视频停滞}s astal={音频停滞}s frozen={冻结tick} -> {Action}
```

**(2) `[net]` / `[slot]` 行**（`player.rs:5001-5029`，每 2s）：`V: speed=…KB/s cache=…/…MB pref=… dl=…B`

**(3) FPS 行**（`player.rs:3417`，每 1s）：
```
state=… t=pos/dur | 渲染 ui=…fps tick(n=… avg=… max=…ms) | 内核 视频=…fps 解码=…fps 背压丢帧+N 导入失败=… 渲染失败=… 音频下溢累计=… 队列=…s | 缓冲 v=…% a=…% 在飞v+a=…/… | 网络 v=…KB/s(est …) a=…KB/s(est …)
```

### 5.2 判别表

| 观测特征 | 判定 | 对应根因 |
|---|---|---|
| `ui=60fps` 稳定，`tick_max` 小，但 `背压丢帧`/`音频下溢累计` 持续增长 | **解码/音频侧** | c（队列 8 + 音频下溢丢帧） |
| `ui` 在 45~58 之间抖动，`tick_max` 偶发 >16ms，且顿感与 `t=…` 的 0.5s 节拍对齐 | **UI 线程被拖住** | a（每 500ms 整窗重渲染 / 5s 文件写 / 30s WLAN） |
| `vstall` 周期性到 9~30s 而 `astal` 常年 0~2s，日志里周期性 `-> SwitchHost` | **换 host 判据误判** | d（缺 demux 活跃守卫） |
| `ratio` 长期在 0.6~1.0 之间、`buf` 在 0~2s 附近抖动、日志全程 `-> Hold` | **需求估算失真 + 0.6 死区** | b（本报告头号根因） |
| `ratio < 0.5` 且频繁 `Downshift`，每次降档后横条不消失、进度条跳 | **降档路径 + 横条挂屏** | b + §3.3 |
| `[net]` 里 `V: speed=` 稳定在 150~260KB/s（≈1.2~2.1Mbps）不随 CDN 变化 | **单连接限速**（区分是 per-connection 还是 per-IP 需做裸下载对照实验，见 `research_report_cdn_switch_vs_piliplus.md` §5.1） | e（S3 未落地） |
| 出现 `buffering_audio_recovery` / `release_video_backpressure` trace（`Erika/playback.rs:2446-2457`） | **内核为救音频丢视频帧** | 4（画面一顿一顿的直接证据） |
| 抓包/请求计数：1 小时 1080P 有数千个 Range 请求 | **分段预取模型仍在**（S3 未落地） | e |

---

## 6. 改进方案（按"收益 / 风险 / 改动量"排序）

> ⚠️ 以下为**建议**，本次调查未修改任何源码。
> 「立即见效」标记 = 改动后用户当天即可感知。

### T1. 用**实测码率**替换硬编码需求表（⭐ 收益最高 / 风险低 / 改动小）— **立即见效**

- **改哪里**：`src/playback/policy.rs` 新增 `measured_demand_bps(...)`；在 `src/window/player.rs:5068-5075` 构造 `demand_bps` 时改用它。
- **怎么改**：宿主已经同时拥有两个现成的量——`nd2.video.content_length`（`StreamDiag`，`playback/mod.rs:63`）与播放时长（`p.duration()`，`playback/mod.rs:679-681`）。真实平均码率 = `content_length × 8 / duration`。把它与 `qn_demand_bps` 的表值取 `max()`（表值作为下界，实测值作为上界），并且**`buffer_sec` 的分母同样换掉**（`policy.rs:177-183` 的调用点：`player.rs:5234`、`5288`、`5306`）。
- **为什么能改善**：这是"该降档却全程 Hold"的根因。需求被低估 45% 时，`is_starving`（需 `<0.6×`）与 `buffer_sec<2s` 双重失效；修正后策略才会在真正需要时降档，缓冲得以回填。
- **注意**：`duration` 在 `Opening` 期间为 `None`，需回退到表值；`content_length` 缺失时同样回退。

### T2. `cdn.json` 回退到 `["default","ali"]`（⭐ 收益高 / 风险极低 / 改动 0 行）— **立即见效**

- **改哪里**：`%LOCALAPPDATA%\bili-rs\cdn.json`（当前实测 **`["hw08c","hw","hw08h"]`**）。
- **为什么**：三个华为云镜像全部绕过 B 站 GSLB 按 IP/运营商的调度；且 `upos-tf-all-*` 与 `upos-sz-mirror*` 不是同类节点，混在一条轮换链里等于假设它们等价（`design_http_source_sequential_rework.md:450` 同款结论）。改后主源用 GSLB 结果，`ali` 只作故障退路。
- **代价**：无。**这是 S1，设计文档里写了但一直没落地。**

### T3. 给 `SwitchHost` 判据加"demux 正在等字节"守卫（收益中 / 风险低 / 改动中）— **立即见效**

- **改哪里（宿主侧，最快）**：`src/playback/policy.rs` 的 `Snapshot` 增加字段（如 `demux_waiting: bool`），在 `decide` 的换 host 分支（`policy.rs:336-343`）要求它为真；宿主在 `player.rs:5126-5134` 填充。
- **改哪里（内核侧，治本）**：`Erika/crates/erika/src/source.rs` 的 `SourceDiagSnapshot`（`source.rs:50+`、发布点 `2227-2239`）已内部持有 `last_read_call_ms`（判据在 `1975-1976`）——把它一并发布（如 `since_last_read_call_ms`），宿主即可用与内核同源的口径判断"demux 是否真的在等"。
- **为什么**：消除"缓冲填满 → 字节合法停增 → 误判视频 host 死 → 每 10s 换一次"的空转，并停止给健康 host 记失败分。

### T4. 落地 `design_http_source_sequential_rework.md` 的 S3（收益最高 / 风险中 / 改动大：2~3 天）— **根治限速**

- **改哪里**：`Erika/crates/erika/src/source.rs` 新增 `StreamBuffer` + `SequentialReader`（设计文档 §4.1/§4.2 已给完整骨架），`read_range` 分流到 `read_range_stream`（§4.4），用 `ERIKA_HTTP_SEQUENTIAL=1` 并存过渡（§5）。
- **必须一起做的三件事**（设计文档 §4.3/§7 已列，实施时第一优先）：
  1. 用**无 body 总时长超时**的 agent（复用 `http_live_agent` 的语义——现有 `http_agent` 的 `timeout_recv_body=60s` 会在长连接上掐断）；
  2. 校验 `206` 且 `Content-Range` 起点 == 请求起点，`200` 且 `start>0` 必须报错（防静默错位）；
  3. `consume_to` 必须调用（否则 reader 永久节流 → 播放停摆）+ 单测覆盖。
- **为什么能改善**：请求数从 O(文件) 降到 O(seek)，并发 4→2，"下载器"特征消失，TCP 背压取代"关连接再开新 Range"。这是把 Erika 换到与 mpv 同一访问模型的唯一根本手段。
- **前置判别实验**（10 分钟，决定要不要保留并行旁路）：`research_report_cdn_switch_vs_piliplus.md` §5.1 的恒定速率裸下载对照。

### T5. 修复 `switch_notice` 永久挂屏（收益中高 / 风险极低 / 改动小）— **立即见效**

- **改哪里**：`src/window/player.rs`
  1. `open_settled()` 的 `Opening` 分支（`3889-3908`）**不要**无条件清（此时语义上"还在切换中"），改为**给横条加超时**：新增字段 `switch_notice_deadline: Rc<Cell<u64>>`，写入时同时记 `policy_now_ms() + 15_000`，在 `poll_tick` 里到期即清；
  2. 或者在 `4748-4766`（换源 Ready 续播成功）显式 `self.switch_notice = None;` —— 与 `3911/3926` 的既有做法一致。
- **为什么**：直接消除"提示条 + 卡住"的观感。**注意：横条文案本身对用户是有价值的**（解释为什么糊了一下），所以推荐"超时清"而不是"提前清"。

### T6. 把 UI 线程上的同步重活移走（收益中 / 风险低 / 改动小）— **立即见效**

- **`save_progress`**（`player.rs:5415` → `4127-4170`）：改为经消息交给后台线程（`cx.spawn_background`）或复用 `main.rs` 的异步日志线程模式。
- **`current_ssid`**（`player.rs:4979` → `4276-4283`）：WinRT WLAN 查询移到后台，结果用消息回写（与 `PlayerMsg::ProbeDone` 同款）。
- **`probe_speeds`**（`playback/mod.rs:548-551`）：即便有 `warm_cdn` 预热，缓存未命中时仍会阻塞 UI 线程最多 2s。建议 `open_streams` 在缓存未命中时**先用默认顺序开流**，测速结果只用于后续换 host 排序（或把它也搬进后台，用消息回填候选表）。
- **为什么**：渲染 tick 与 UI 线程同源（§2a），UI 线程少一次 5ms 卡顿，就等于少吞一帧。

### T7. 拉回"帧队列 8 帧"（收益中 / 风险中 / 必须与 T8 一起做）

- **改哪里**：`src/playback/mod.rs:406-414` 的 `let video_queue = 8;`
- **为什么**：8 帧 ≈ 133ms@60fps，吸收解码抖动余量小；且这个数字决定硬解池下界（队列 8 → 26 片，`Erika/ffmpeg.rs:2107`）。
- **风险（必须正视）**：`playback/mod.rs:407-413` 记录了上次调大的失败路径——**根因是"音频 pump 与渲染 present 未解耦"**，不是队列本身。所以正确顺序是 **T8 先做，T7 后做**。

### T8. 内核侧：音频 pump 与渲染 present 解耦（收益高 / 风险中 / 改动大）

- **改哪里**：`Erika/crates/erika/src/playback.rs`（`pump_once` 附近，`2462-2479`；音频背压 fatal 的相关路径）。
- **为什么**：`playback/mod.rs:407-413` 明确写着"音频帧 channel（16）满 → 音频背压 fatal（'audio frame consumer remained full for 10s'）→ UI 线程卡死 AppHang"，而治本方案就是"音频 pump 与渲染 present 解耦后，再评估是否可安全放宽回 16/24"。
- **附带收益**：解耦后 T7 才能安全落地，也才能把 `audio_lead_time`（当前 1500ms，`playback/mod.rs:420`）调到更抗抖动的值。

### T9. 内核侧：把"为救音频丢视频帧"变成可观测 + 可限流（收益中 / 风险中）

- **改哪里**：`Erika/playback.rs:2441-2459`（`release_video_frame_for_buffering_audio_scan`）与 `2462-2469`。
- **怎么改**：
  1. 把丢弃帧数暴露进 `PresenterStats`（与 `underflow_frames` 同路径），让 FPS 面板能显示——**目前这个"一顿一顿"的直接来源在宿主侧完全不可见**；
  2. 给单位时间丢弃帧数设上限（超限则改为"定格等待音频追上"而不是继续丢），避免弱网下画面被持续吞掉。
- **为什么**：这是"画面一顿一顿、声音正常"最直接的内核机制，当前既无计量也无上限。

### T10. 内核侧：把 `stalled` 判据与宿主策略对齐（收益中 / 风险低）

- **改哪里**：`Erika/source.rs:1974-1978`（内核自发 6s 判据）与 `bili-rs/policy.rs:336-343`（客户端 9s 判据）。
- **怎么改**：让内核在换 host 后**不重置 `est_bps` 到 0**（或提供平滑继承），并且在 `publish_diag` 里暴露 `last_switch_reason`，使宿主能区分"内核已自救"与"需要客户端介入"。设计文档 `policy.rs:67-73` 的注释已经给出分级意图（内核先自救、客户端 9s 才介入），但宿主目前看不到内核是否真的换过。
- **为什么**：减少双重换源与评分污染。

---

## 7. 与 `design_http_source_sequential_rework.md` 的逐条落地核对（本次核对结果）

| 设计条目 | 目标值 | 当前实现 | 判定 |
|---|---|---|---|
| G1 请求数 | 每流每 seek 1 个 | `SEEK_PREFETCH_SEGMENT_BYTES=256KB` + `spawn_prefetch_window` 每次补 N 段 | ❌ 未落地 |
| G2 稳态并发 | 2 | 视频 2 + 音频 2 = 4（无桶） | ❌ 未落地 |
| G3 前向缓冲 | ≈11s | 4MB ✅ | ✅ 已达成（S0） |
| G4 换 host 无感 | 天然 | 需作废在飞段重发（`source.rs:2007-2025`） | ⚠️ 部分（已做到零缓存丢失，但非"天然"） |
| G5 代码量 | 净删 600~900 行 | — | ❌ |
| §4.3 agent 语义 | 无 body 总时长超时 | 未改（`HTTP_FETCH_TOTAL_BUDGET=20s` 仍用于同步 fetch） | ❌ |
| §6 删除整片预载桶 | 删除 | 桶仍在（`enable_full_preload`），但**宿主未启用** | ⚠️ 死代码但未删 |
| §10 其一：cdn.json | `["default","ali"]` | `["hw08c","hw","hw08h"]` | ❌ |
| §10 其二：限速判别实验 | 已跑 | 无实验记录（仅报告里有相关观察） | ❌ 建议先补 |

---

## 8. 附：需要真机实测才能定论的三件事

1. **视频字节是否真的会静默 ≥9s 而音频仍在增长**（决定 T3 的紧迫性）。看 `[net]` 的 `V: dl=` 与 `[policy]` 的 `vstall=`。
2. **`ratio` 与 `buf` 在卡顿时刻的真实取值**（决定 T1 收益量级）。需要同时记录真实码率（`content_length/duration`）与 `est_bps`。
3. **`ui_fps` / `tick_max` 抖动与顿感的对齐关系**（决定 T6 的收益量级），以及是否出现 `buffering_audio_recovery` trace（决定 T9 的紧迫性）。
