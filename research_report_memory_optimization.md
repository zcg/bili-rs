# 内存优化专项审计（第三轮·合并版）

> 2026-09-26。**本文件为两路独立调查的合并稿**：一路是全仓四路并行走查（window/app、core/api、playback/model、Erika 内核），另一路是"播放链路 + 窗口架构"专项（bili-rs 侧 + windows-reactor 框架侧）。两路结论**独立重合的部分已标注 `[双路确认]`**——这类项可信度最高；单路项按来源标注。前两轮（`research_report_perf_review.md`、`research_report_perf_optimization_round2.md`）已修掉的项不重复。

---

## 〇、一句话结论

**宿主 Rust 侧的缓存与列表基本已全部有界**（空载合计 <10MB，两路各自独立确认）。真正的结构性发现是：

> **内存不是"某个缓存太大"，而是"每窗口成本"×"窗口数无上界"的乘法结果。**
> 每开一个窗口，固定背上：WinUI 窗口对象（XamlRoot/CoreWindow/合成目标/交换链 backbuffer）、一整套独立的 reactor 引擎（Element 树 + ComponentStore + 约 45 个 per-window 容器 + 主题 Style 重新编译）；**播放窗口还要额外背上 Erika 的一份 26 片硬解帧池**（1080p ≈81MB，4K ≈323MB，4K 10bit ≈647MB）。而当前架构**对窗口数量没有任何约束**。

空闲 300MB 的主体不在 Rust 堆，而在 WinUI3/XAML 原生层与 mimalloc 高水位；这部分要靠**消灭瞬态尖峰**（弹幕合并、雪碧图整页解码）来压，不是靠调缓存。

> **实施状态**：本报告 §二 的发现已按 §四 落地。**已完成 E6-1 / B1+B2 / B3 / C1 / A4 / D1~D5**（用户就 A4、C1、E6-2 三处取舍拍板后）；
> **A1 / A2 / A3 / D6 / D7 / D8 / E6-2 刻意未做，技术理由见 §4.3**——其中 A1 是因为内核已用实测数据与回归单测锁定了相反的结论，报告给的方案会换回 `get_buffer failed` 崩溃。

---

## 一、内存构成分解

> ⚠️ **本节的 300MB / 700-800MB 是估算，已被 §五 的运行时实测部分推翻**：实测空闲基线是 **425~485MB（debug）**、播放窗只占 **~57MB**、4K 峰值 790MB。**下面这张表保留作为"当初的推理链"**，但结论请以 §五 为准——尤其是"空闲 300MB"那一行，实测连空闲本身就已经超过它。

| 场景 | 构成 | 归属 | 实测校正 |
|---|---|---|---|
| 空闲 ~300MB | WinUI3/XAML 运行时 + 封面原生解码位图 + Mica 合成 + mimalloc arena 预留 + tokio/reqwest 线程与连接池 | 原生层为主，Rust 堆 <10MB | **实测 425~485MB（debug）**；静置 5 分钟回落到 424.5MB |
| **每多开一个窗口（固定成本）** | WinUI 窗口对象 + 交换链 backbuffer（150% 缩放下单块 ≈8.3MB）+ 独立 reactor 引擎 + 独立 Element 树 + 主题 Style 重编译 | 见 §2.E | 播放窗整体 ≈**57MB**（含帧池 81MB 的抵消，见 §5.1） |
| **每个播放窗口（叠加成本）** | D3D11VA 帧池 323MB(4K) / 81MB(1080p) + read-ahead + demux 包队列 + 弹幕 + 雪碧图 | Erika 内核 | **4K−1080P 差 254MB vs 预测 242MB，误差 5%** ✅ |
| 4K 多窗 → 700-800MB | 上述"每窗成本" × N | 乘法，非累加 | 4K 单窗实测 **790MB**；多窗乘法已被 E6-1 消除 |

**口径提醒**：iGPU 的 D3D11 纹理物理上吃系统内存，是否计入任务管理器"内存"列取决于计数口径。归因须交叉用：`%TEMP%\bili-rs-mi-stats.json`（mimalloc `StatsJson`，按 size class）+ `mem_snapshot`（mimalloc rss/commit）+ VMMap（进程内分区归因）。**注意 700-800MB 里有相当部分不在 mimalloc 账本内**（WinUI 原生层 + D3D 纹理），只看 StatsJson 会严重低估。

---

## 二、发现清单（按可回收量级排序）

### A. 4K 多窗口层（单窗最大块）

**A1. D3D11VA 硬解纹理池 floor=26 片 → 4K ≈323MB/窗（P010 10bit ≈647MB）** `[双路确认]`
- 证据：`Erika/crates/erika/src/ffmpeg.rs:2448`（floor = 1 工作面 + 参考帧规范上限 16 + 宿主 handoff 队列 8 + 渲染器 1 = 26）、`:2355`（注释自认"1440P/4K 的折算值低于下界，最终由 floor 决定"）、`:2458`（NV12 1.5B/px → 4K 单片 12.4MB）、`:2513-2530`（`pool = (64MiB/单片字节).clamp(floor, 60)`）。
- 两路各自独立算得同一量级：4K NV12 = 3840×2160×1.5 = 12.44MB/片 × 26 = **323MB**；P010（3B/px）= 24.88MB/片 × 26 = **647MB**。**预算机制在高分辨率下完全失效**——64MiB 预算折算 4K 只有 5 片，远低于 floor 26，被 floor 击穿 4~6 倍。1080p 下 26×3.13MB = 81MB，与 `ffmpeg.rs:2351` 注释一致，所以**1080p 无感、4K 直接爆**。
- 宿主未设置 `d3d11va_pool_budget_bytes`（全仓仅 `src/playback/mod.rs:632/639` 注释提及，无赋值）→ 走 64MiB 默认。宿主队列现状 8（`src/playback/mod.rs:642`，曾改 24 引发 AppHang 已回退，**勿单独动**）。
- 参考帧按规范上限 16 计，但 `ffmpeg.rs:2429` 注释自测 B 站通常 ref 2~4。`d3d11va_pool_size` 已有 `min_frames_override` 参数（`:2520`，现全部调用点传默认）。
- 方向：对高分辨率（≥1440p）收紧参考帧预留（16→8），floor 26→18，**4K 每窗省 ~100MB**；更稳妥的是 open 时从 codec 上下文读真实 ref（SPS 可得）而非按规范上限。
- 风险：**中**。池深与队列必须同源（`ffmpeg.rs:2443-2446` 已强制）；历史上"池低估 → `get_buffer failed`"崩过两次。**在 Erika 仓库，且与第四轮"切视频后解码槽卡死"同域，建议同批或待其收口后再动。**

**A2. 软解回退帧队列 48 帧 → 4K 软解 ≈595MB RAM**
- 证据：`Erika/crates/erika/src/playback.rs:78`（`STREAMING_VIDEO_FRAME_QUEUE_LIMIT = 48`，HTTP 源一律走它），4K NV12 单帧 12.4MB。
- 方向：按字节预算折算（如 96MB 封顶）替代固定 48。
- 风险：低（仅硬解初始化失败时生效，宿主默认硬解 D3D11VA）。

**A3. demux 包队列 1024 包按"数"不限"字节"**
- 证据：`Erika/crates/erika/src/playback.rs:119-124,274`。注释按 720P 折算（512 包 ≈5MB），但 4K HEVC 单个关键帧包可达几十~几百 KB，1024 包最坏几十至上百 MB。
- 方向：加并行字节预算（如 32MB），包数预算保留。
- 风险：中低——B 站 CDN"供给≈需求"靠它吸收抖动，压太小回到冻帧（`:112-118` 注释教训）。

**A4. 视频流 read-ahead 32MB/窗（刻意配置，仅列为决策项）**
- `src/main.rs:158-160`。2026-08-29 用户要求"尽量多缓存、尽量不饥饿"从 24MB 上调，**未经点名不动**。可选项：按码率缩放（4K 32MB / 1080p 16MB），省 ~16MB/1080p 窗。

### B. 弹幕链路（每窗，1080p 也显著）

**B1. raw + 内核 timeline 双份常驻 ≈36MB/10 万条/窗；切视频不清 raw** `[双路确认]`
- 证据：`src/window/player.rs:1238`（`danmaku_raw: Arc<Mutex<Option<Vec<Danmaku>>>>，注释说明合并设置变化要靠它重算）、`:1231`（`danmaku` 槽）、`:3385`（写入）、`:3408`（读取）；reset 路径 `player.rs:3060-3139` 清了 comments/thread/sb/sprite 四组，**唯独没清 `danmaku_raw` 也没清 `danmaku`** → 切视频后到新弹幕到达前，旧数据整份留着。
- 内核侧对位：`Erika/crates/erika/src/danmaku/dfm_core/model.rs:146-198`（`DanmakuItem`）。
- 量级（两路独立估算一致）：宿主 `Danmaku`（`core/danmaku_merge.rs:67-95`）≈180-200 B/条，内核 `DanmakuItem` ≈290 B/条，**合计 ≈480 B/条**。10 万条 ≈ 48MB，3 万条 ≈ 14MB。合并功能关闭时 raw 与 timeline 条数相同，成本正好翻倍。
- 方向（组合）：① 合并关闭时**不留 raw**（直喂内核，省整份）；② 换视频 reset 先清旧 raw；③ raw 改存紧凑形式（只留重合并所需字段）。

**B2. refeed 整份深拷贝 ≈20MB 瞬态（每次改合并设置）** `[双路确认]`
- 证据：`player.rs:3408` `self.danmaku_raw.lock().unwrap().clone()` —— `Option<Vec<Danmaku>>` 的 clone 是**全量深拷贝**（每条 3 个 String），整份 move 进后台任务，紧接着 `danmaku_build` 又产出一份新 timeline → 峰值约 3× raw。
- 方向：raw 存 `Arc<Vec<Danmaku>>`，后台合并按引用迭代，O(1) 传递。改动一行级，风险极低。

**B3. 合并期瞬态尖峰 ≈raw 的 2~4 倍（10 万条热门视频峰值几十 MB）**
- 证据：`src/core/danmaku_merge.rs:839`（每条 `Prepared::new`：normalized String + freq/grams/pinyin_freq 三个 HashMap）、`:861,873,880`（`d.clone()` 全量克隆入簇）、`:892`（out 整表克隆排序）。合并完成即释放，但 mimalloc 空闲页不必然立刻归还 → **"看完热门视频后空闲水位抬高"的主要来源之一**。
- 方向：簇成员存下标不克隆；Prepared 的 freq 可由 grams 推导去掉一个 HashMap。有单测保护，风险中低。

**B4. 弹幕 XML 响应瞬态 10-20MB**（`src/api/video.rs:1747-1759`，解析后即丢）——与 B3 同属水位问题，流式 XML 解析收益/复杂度比差，仅记录。

### C. 雪碧图预览

**C1. 整页解码无缩放保护 → 大规格 39MB 瞬态（RGBA 口径 52MB），每批悬停/预取触发**
- 证据：`src/core/sprite.rs:18-19` 注释声称"解码峰值受 CDN `@1200w_675h.webp` 缩放参数限制"，**但取数路径 `player.rs:3747-3757` 原样用 `plan.images[page]`，全链路无代码追加缩放参数**（`image_cache.rs:118-120` 对 `/videoshot` 还明确跳过缩略参数）。实为 1600×900 单页（`api/video.rs:3227` 注释"数百 KB"），10×10 格 × 480×270 → 整页 4800×2700。
- 方向：fetch URL 追加缩放参数（如 `@2400w_1350h.webp` 折半）并按 `sprite.rs:28-30` 已写明的规则同步缩放 plan 的 `img_x_size/img_y_size`。
- 代价：单帧预览清晰度下降，**需用户拍板清晰度档位**。
- 常驻部分已有界（LRU 128 帧 ≈3MB + 页字节 FIFO 3 页 ≈1MB，`player.rs:206`），**无需动**。

### E. 窗口架构（结构性——本轮最重要的发现，两路中的架构专项）

> 这一节回答用户原始疑问：**"点卡片就弹新窗口"是不是内存失控的元凶？**
> 结论：**是放大器，但不是"独立窗口"本身有罪。真正的问题是窗口数量无上界。**

**E1. 架构断层：主窗口有 6 个路由，详情级页面却全在独立窗口**
- `src/app.rs:300-323`：`Route` 枚举已有 `Home / Search(_) / Live / Me / Settings / About` 六条**窗口内路由**，`route_tag` 是"页面身份的唯一真源"。
- `src/app.rs:294` 的注释自认了这个断层：**"页面路由（无 Detail——详情在独立播放窗口）"**。
- `src/app.rs:1130-1192`：根组件 tick 里 drain `window_bus` 队列，**每一条请求都直接 `cx.open_window(..)` 开一个新窗口**——Player / Live / Up / Pgc / Article / DynamicComments / ColorPicker / Appearance 共 8 类。
- 迁移遗留：`src/window/up.rs:97-101`、`src/window/live.rs:7-9`、`src/window/player.rs:5947-5950` 三处注释一致记载——**旧版 reactor 有 `ReactorWindow` + thread_local `WindowHandle` 的"单窗口约束"（开新窗先关旧窗），新版删掉了该 API，约束一并丢失**。

**E2. 窗口数量没有任何约束（这是可修的实质缺陷）**
- `src/core/window_bus.rs:98-132`：唯一的去重是 **600ms 时间窗内"完全相同请求"只留一条**（吸收双击）。这**只挡双击同一视频**，挡不住"依次点 5 个不同视频"——那是 5 个播放窗口。
- `src/app.rs:1130-1192`：drain 侧只有"同一拍完全相同请求只开第一个"，**没有"已存在同类窗口就复用/聚焦"的逻辑**。
- 框架侧同样没有兜底：`windows-reactor` 的窗口注册表 `thread_local HOST { windows: HashMap<WindowToken, Box<dyn LivePump>>, ... }` 是**进程级内部调度表，不对外暴露**，公开 API 只有 `open_window / open_windows / run_window / WindowRef::{request_activate, request_close}`，**无 `focus_existing`、无单例化、无去重**。并发上限 `MAX_PENDING_WINDOW_OPENS = 64`。
- **可证伪的推论**：5 个 1080p 播放窗口 ≈ 5×81MB 帧池 = **405MB**，尚未计入 5×(backbuffer + 弹幕 36MB + read-ahead 32MB)。**"窗口开得多 → 700-800MB"在数学上完全闭合。**

**E3. 每窗口固定成本（框架侧，另一代理在 `D:\Projects\windows-rs` 核实，建议改动前亲自复读）**
- 每个窗口 root = **一个全新的 `ComponentLoop` + 一个全新 `Pump::new(WinUiRuntime::with_application(..))`**（`app/mod.rs:1309-1326`）→ 每窗口一套独立 reactor 引擎 + Element 树 + ComponentStore。
- `WinUiRuntime`（`native/winui/mod.rs:568-619`）含约 **45 个 per-window 容器**：`handles` / `windows` / `window_hosts` / `window_subscriptions` / `window_backdrops` / `window_visuals` / `window_title_bars` / `subscriptions` / `events` / `retained_subtrees` / `flyouts` / `content_dialogs` / `image_decode_tickets` 等。
- **`theme_styles: HashMap<(MountedKind, ThemeStyle), Style>`（`mod.rs:603`）是 per-window 的** → bili-rs 的主题 Style **每个窗口要重新编译一遍**。
- **无泄漏**（已核实）：`Drop for Pump`（`pump/mod.rs:888-896`）→ `runtime.reset()`（`mod.rs:5223-5299` 清空所有 map、关窗）+ `native_window_closed`。`HOST.windows` 条目在 `dispatch_window_closed`（`app/mod.rs:1531`）时 remove。`retained_subtrees` 只服务 `ExitTransition` 淡出，非页面缓存。
- **不存在的成本**（省得白查）：**没有 per-window 线程**，全进程一个 `DispatcherQueue`（全 crate grep `DispatcherQueueController|CreateDispatcherQueue` = 0 命中）；**没有 per-window Compositor**。
- **WinUI 原生侧（未实测，给出可算的下限）**：每窗口一个 WinRT `Window`（`native/winui/mod.rs:2495-2531`），含 XamlRoot / CoreWindow / 合成目标 / 交换链。**仅 backbuffer 一项**：播放窗口 `client_size(1120×820 DIP)`（`player.rs:2779`），在 200% 缩放下 = 2240×1640×4B = **14.7MB**；UP 窗口 `1120×720` = 11.5MB。（100% 缩放则各约 3.7/3.2MB。）叠加 Mica 合成与 XAML 元素的合成表面，每窗口原生侧实际更高——**这一项必须实测**。

**E4. 栈式换页的可行性：`embedded` 缝合线已经在代码里了**（关键发现）
- **同一组件已支持双模式**：`UpWindow` 有 `embedded: bool` 字段（`up.rs:131` 构造参数、`:485` 状态字段），两个调用点分别是 `app.rs:1147`（`embedded: false` → 独立窗口）与 `app.rs:2566`（`embedded: true` → **内嵌在"我的"页里**）。
- 判定模式就写在 `up.rs:1138` 与 `:1197`：
  ```
  if !win.embedded {
      cx.window_title(..);            // 1138-1145
      cx.window_visuals(..);          // 1146-1148
  }
  if !win.embedded { /* on_window_size */ }   // 1197
  ```
  注释说得很清楚：*"内嵌模式（"我的"页面复用本视图）跳过——那些属于宿主窗口，内嵌时改会把主窗口标题/尺寸改掉。"*
- **框架支持组件内嵌**：`View::component::<C>(input)` 生成 `ViewKind::Component`，作为同窗口树的子节点挂载（`element.rs:1210`，`pump/planner/view.rs:1910-1930`）。reactor 官方 gallery 的 `shell.rs:16,112-141,174-194` 就是**单窗口 NavigationView + `history: Vec<String>` 栈**换页，页面全是 `View::component::<..>`。bili-rs 已在用（`app.rs:2566`、`ui/page/login.rs:766`、`window/live.rs:1507`）。
- **无命令式"替换 Window.Content" API**：窗口 content 是固定 host `Grid`（`mod.rs:2500-2503`），`Pump` 只有一个 `root`，二次 mount 报 `AlreadyMounted`（`pump/mod.rs:209-210`）。**唯一路径是根组件返回不同的 View** —— 这恰好就是"栈式换页"的低成本实现方式（bili-rs 的 `Route` 已经在做）。
- **keyed fragment 语义 = 销毁重建**：新 key 集合里没有的 key 立刻 `collect_retired_components` + `retire_planned_subtree`（`planner/view.rs:1219-1224, 1784-1804`），**离屏组件状态不保留**。→ 想"返回时保状态"就得把离屏组件留在树里，**那就不省内存，只省 WinUI 窗口开销**。这是栈式方案的一个隐藏代价。

**E5. 窗口级硬依赖清单（决定哪些页面能内嵌、哪些不能）**

| 依赖 | 位置 | 判定 |
|---|---|---|
| `cx.window_title` + `cx.window_visuals` | `player.rs:2772-2785`、`live.rs:1283-1286`、`article.rs:118-128`、`pgc.rs:193-203`、`color_picker_window.rs:77-78`、`appearance_window.rs:77-79` | **需加 `embedded` 分支**（照抄 `up.rs:1138` 即可，各 3~5 行） |
| `WindowPresenter::FullScreen` | `player.rs:2780-2784`（visuals 的字段） | **内嵌模式无解——唯一真能力损失** |
| `cx.on_window_size` / `on_color_scheme` | 每窗口各注册一次（`pump/mod.rs:820-845`） | 内嵌时改读宿主尺寸（`up.rs:1207` 已有此范式） |
| `cx.window().request_close()` | `live.rs:1162`（关的是**宿主**窗口） | 内嵌会关掉主窗口 → 需改成隐藏/返回栈 |
| SwapChainPanel `observe_surface` | `player.rs:2799`（`use_effect_guard`） | **可内嵌**（guard 卸载即退订） |
| teardown | 无 `impl Drop`，靠 `use_effect_guard` | **可内嵌**（卸载即退订） |

**E6. 建议的架构收敛（分两级，见 §四优先级）**
- **一级（必做，收益最大、改动最小）：给播放窗口恢复"单实例"约束。** 新开播放请求时，若已有 Player 窗口则**复用/聚焦**（或原地换 bvid）而不是新开。这直接把 E2 的乘法项从 `N×81MB` 压回 `1×81MB`。框架侧无 `focus_existing`，但可以在 bili-rs 侧用 `static` 记住当前 Player 窗口的 `WindowRef`（`reference.rs:278` 有 `request_activate`）实现。**改动量 ≈ 30 行，无能力损失。**
- **二级（可选）：把内容型页面（Up / Pgc / Article / DynamicComments）收进主窗口的 `Route` 栈**，播放器保持独立窗口。二者**正交**——播放窗照旧开着，用户在主窗口里进 UP 空间/文章，返回栈回到上一层。每省一个内容窗口 ≈ 十几~几十 MB（WinUI 原生侧为主，框架侧较小），同时白送"返回"体验。

### D. 零碎项（全部低风险，单项 0.5~4MB 或纯防御）

| # | 项 | 位置 | 动作 |
|---|---|---|---|
| D1 | 整片预载落盘失败退化内存桶，最坏 512MB 进 RAM | `Erika/.../source.rs:4228,4919` | 退化路径钳 32MB（`WINDOW_COLD_MEMORY_ONLY_MAX` 同款） |
| D2 | 直播弹幕 WS 队列 2000 条（≈1-1.5MB/窗，消费 250ms 节拍下过剩） | `src/api/live.rs:308` | 降 500（≈2 分钟缓冲） |
| D3 | appearance 订阅表死条目靠下次广播才回收（退役窗口被 sender 钉住） | `src/prefs/appearance.rs:361,407` | 关窗 teardown 时顺手 prune |
| D4 | CANDIDATE_CACHE 仅 TTL 60s 兜底、无条目上限 | `src/playback/mod.rs:346` | 加条目上限（如 128）。**两路结论合并**：架构专项确认它有 `retain` 淘汰（`:528`）与 60s TTL（`:526-531`），量级约几 MB、**不构成泄漏**；但 TTL 只约束"时间"不约束"窗口内条数"，加 cap 仍属廉价防御 |
| D5 | diag 异步日志 channel 无界（写线程被卡才积压，每行 flush） | `src/core/diag.rs:212-245` | 改 `sync_channel(N)`，满即丢最旧 `[双路确认]` |
| D6 | "我的"三列表 Root 与 UpWindow 各存一份（各 cap 3000） | `src/app.rs:590` ↔ `src/window/up.rs:223` | 共享 Arc 槽，省 2-4MB |
| D7 | 弹幕系统字体缓存上限 128MB（装大字体机器接近上限） | `Erika/.../danmaku.rs:78` | 可选降 64MB（逐出=重读文件） |
| D8 | 策略 tick 每 500ms 克隆档位表/host（≈1KB/2s，碎片噪声） | `player.rs:7411-7426` | 低优先，顺手改借用 |

### 已核实无需动的（两路各自独立确认，避免重复劳动）

- **mimalloc 调优已到位**：`main.rs::init_allocator`（500ms purge / decommit / collect 1000 / retain 0），有 StatsJson 对照数据支撑，**不建议再动**。
- **播放器生命周期干净**（架构专项新增核实）：`playback/mod.rs:310-332` 的 `Drop` → `runtime.stop()`；`player.rs:2877-2881` teardown effect `*guard = None`；`LIVE_PLAYERS` 增减配平。`player.rs` 仅 4 个 static（`:553`/`:6023`/`:6124`/`:6225`），**无 static/thread_local 持有 Player 或 PlayerWindow，未见 Rc 环**。500ms `set_timeout` 链（`player.rs:1502`）挂在组件上，窗口卸载即消。**"关窗后没释放"不是泄漏源。**
- **有上界的小缓存**（架构专项逐一核过，均不增长）：`PROGRESS_CACHE`（`player.rs:6124`，`CAP=4096` 到顶清空 ≈300KB）、`host_errors_cell`（`api/video.rs:2591`，`CAP=256`）、评论 `COMMENTS_CAP=300`（`player.rs:338`）、`one_shot_timers` 硬上限 16（`player.rs:1491`）、`self_danmaku_tracks` `CAP=32`（`playback/mod.rs:1128`）、雪碧图 LRU 128 帧 + FIFO 3 页（`sprite.rs:154`、`player.rs:206`）、`URI_CACHE` `MAX=4096`（`image_cache.rs:34`）、直播弹幕队列 D2。
- 封面图只走磁盘缓存、Rust 侧无内存位图（`core/image_cache.rs`，`decode_width` 已限 320/144/80）；CDN 测速/探测全流式；UI 列表全部有 cap；HTTP client/runtime 进程单例无每窗复制；直播 WS 线程关窗退出；软硬解设备丢失释放路径干净；音频 2MB 已限幅；字幕/libass 释放干净；prefs 无整文件驻留；`RelatedItem.aid/.danmaku` 两死字段仅数百字节。

---

## 三、窗口架构专项：多窗口 vs 栈式换页 vs 用户设置项

> 直接回答用户的三连问。

### Q1：多窗口架构是不是内存元凶？

**部分是，但需要精确表述。** 不是"独立窗口"有罪，而是**"窗口数无上界"**有罪。拆开看：

| 窗口类型 | 每窗固定成本 | 是否有乘法风险 |
|---|---|---|
| Player / Live（带解码） | 帧池 81MB(1080p) / 323MB(4K) + 32MB read-ahead + demux 队列 + backbuffer 14.7MB + 弹幕 36MB | **⚠️ 极高**——这就是 700-800MB 的来源 |
| Up / Pgc / Article / DynamicComments | backbuffer 11.5MB + 独立 reactor 引擎 + 独立 Element 树 + 主题 Style 重编译（无帧池） | 低（十几~几十 MB/个） |
| ColorPicker / Appearance | 同上，且是短命对话框 | 极低 |

所以：**"边播边看"这个能力只对播放器窗口是必需的**。为了它而给所有页面都开独立窗口，是纯粹的架构惯性（`app.rs:294` 注释自认"无 Detail"），收益却只有十几 MB/窗。

### Q2：栈式（LIFO）换页会不会更好？

**会更好，但收益比"限制播放窗口数"小一个量级。** 三个必须知道的约束：

1. **reactor 换 key 即销毁**（`planner/view.rs:1219-1224`）。想"返回时保状态"，就得把离屏组件留在树里——**那就不省内存，只省 WinUI 的窗口开销**。用户提出的"一个页面一个栈、后进先出"，如果保状态，收益会进一步缩水。
2. **全屏是播放器的硬能力**（`player.rs:2780-2784` 的 `WindowPresenter::FullScreen`）。内嵌模式没有窗口可全屏。**这是栈式方案唯一无法弥补的能力损失**，也是不建议把播放器也做成内嵌的原因。
3. **但栈式与独立播放窗是正交的**——播放器留在独立窗口，主窗口内部走栈，两者不冲突。这是最优解。

### Q3：设置项"弹出新窗口 / 当前窗口打开"——值得做吗？

**不建议作为用户可见设置项。** 理由：

- **它掩盖问题而非解决问题。** 内存失控的根因是 E2（无约束），加个开关只是让用户自己去规避。
- **测试矩阵翻倍**：8 类窗口 × 2 种模式，播放器还多一套"内嵌时全屏怎么办"的分支。而 E2 的修复只需要 30 行、零分支。
- **能力不对等**：内嵌模式没有全屏/小窗，作为对等选项是残缺的，用户选了会后悔。
- **收益不对称**：选"当前窗口"省下的是十几 MB（内容页）/ 全部帧池（播放页，但代价是失去边播边看）。真正该省的那部分（帧池）恰好是用户**最想要保留**的能力。

**若一定要给用户一个选项，正确的轴不是"窗口 vs 内嵌"，而是「新开播放窗 / 复用已有播放窗」**——这与播放器能力对等（两者都全屏、都边播边看），且直接命中 E2 的乘法项。

### Q4：推荐路径（按投入产出排序）

1. **恢复播放窗口单实例**（E6 一级）——约 30 行，零能力损失，直接把乘法项从 N 压到 1。**这是本节最高 ROI 的动作。**
2. **内容页走主窗口 `Route` 栈**（E6 二级）——需给 4 个组件加 `embedded` 分支（各 3~5 行，照抄 `up.rs:1138`），并把 `live.rs:1162` 的 `request_close` 改成返回栈。每省一个内容窗十几~几十 MB，顺带白送返回键。
3. **窗口级分配器/预算**（可选进阶）——若仍要支持多播放窗，给每个播放窗设内存预算并在超限时拒绝开窗，比让用户自己省内存更可控。

---

## 四、实施结果（2026-09-27）

> 本节记录**实际落地的改动**与**刻意未做的项及其技术理由**。用户已就三处取舍拍板：
> A4 = 按码率缩放、C1 = 折半 2400×1350、E6-2 = 推迟到实测后再定。
> 验证口径：`cargo check` 零新增警告（38 个既有 `Callback::call` 警告不变）+ `cargo test` **295 passed / 0 failed**。

### 4.1 已完成

| 项 | 落点 | 内容 | 状态 |
|---|---|---|---|
| **E6-1** 播放窗单实例 | `window/player.rs:611` `request_player_window`、`:651` `register_active_player`、`:2343` 激活、`app.rs:1137` 分发 | thread_local 登记**至多一个**播放窗；新请求让既有窗原地换片（复用组件内已有的 `switch_bvid`）并拉前台。存活判定用 `LocalSender::is_alive`（**不是** `send` 的返回值——后者三种 false 会把活窗误判成死窗）；激活由播放窗在**自己的 `update`** 里发 `request_activate`（reactor 只在宿主窗口的组件回合内接受该请求） | ✅ 编译 + 5 处过时注释同步修正 |
| **B1** 弹幕 raw 治理 | `player.rs:1347`、`:3192` 附近、`reset_for_new_bvid` | ① `danmaku_raw` 改 `Arc<Vec<..>>`；② **合并关闭时不再留 raw**（`danmaku_build(None)` 是 1:1 转换，留着纯重复），缺 raw 且用户打开合并时**回退为重新拉取**（保住"改完设置立刻生效"）；③ 切视频时清 `danmaku_raw` **与** `danmaku` 两个槽——后者顺带修掉一个潜在错屏（`feed_danmaku` 取播放器借用失败会把旧时间线留在槽里，切视频后喂给新视频） | ✅ 295 测试通过 |
| **B2** refeed 去深拷贝 | `player.rs` `refeed_danmaku` | 交接从"整份 `Vec` 深拷贝"（每条 3 个 `String`，10 万条 ≈20MB 瞬时）变成 `Arc` 引用计数（O(1)） | ✅ |
| **B3** 合并期去克隆 | `core/danmaku_merge.rs:964` | `Cluster::members` 从 `Vec<Danmaku>` 改为 `Vec<usize>`（存输入切片下标）。原来**每条输入都被深拷贝一次**，10 万条 ≈20MB 纯瞬态；现在整条链只在 `Cluster::finish` 里为输出 `Merged::item` 克隆**一次**（输出本来就得拥有一份）。`flush_expired` 同步带上 `items` 参数 | ✅ 47 个弹幕单测全过 |
| **C1** 雪碧图降采样 | `core/sprite.rs:204` `downsample_page`、`:242` `sprite_page_url`、`:73` 新增 `cdn_page_size` 字段 | 整页 4800×2700（RGB 38.9MB）→ 2400×1350（≈9.7MB）。**URL 与格子尺寸由同一个函数一次写好**，避免"改了 URL 没改裁切矩形"导致整批丢弃。**刻意不加 `_1c`**（那是裁切标记，会把 100 格挤成 1 格——`image_cache.rs` 已踩过这个坑）。追加前先剥掉已有 `@` 段（否则 `..jpg@a_b@c_d.webp` 会被服务端整段当查询串忽略、**静默返回原图**） | ✅ 新增 6 个单测（含幂等性、`_1c` 缺席、已有 `@` 段替换）；单测**当场抓到一个真 bug**：重入调用会把 `cdn_page_size` 清成 `None` 却保留缩小后的格子尺寸 → 已修 |
| **A4** read-ahead 按码率 | `playback/mod.rs:78` `read_ahead_for_qn`、`:331` `video_read_ahead_bytes`、`:801` `open_dash_for_qn`；`player.rs:3192` `current_qn`；`main.rs` 注释 | 4K 及以上 32MB（维持 2026-08-29 的要求不变）/ 1080P 及以下 16MB。走 Erika 的**每源** `MediaRequest::with_http_read_ahead_bytes` | ✅ 含分界单测（119 vs 120） |
| **D1** 落盘退化封顶 | `Erika/crates/erika/src/source.rs` `append_chunk` | 冷区预算默认 256MB；落盘失败时原实现把**整扇窗读回 RAM**（256MB 常驻），且恰好发生在磁盘已出问题时。改为超 `window_cold_budget(false)`（= 32MB，"落盘关闭时的预算"，复用既有函数做唯一真源）就**直接丢弃**——走与"文件被外部删掉"完全相同的既有路径，不是新语义 | ⚠️ 仅编译验证（见 4.3） |
| **D2** 直播弹幕队列 | `api/live.rs:315` | 2000 → 500（消费端是**事件驱动 + 攒批**：200ms 一批全量搬走，队列只在消费端卡住时才涨） | ✅ |
| **D3** 外观订阅回收 | `prefs/appearance.rs:430` `prune_dead_subscribers` + `player.rs` teardown effect | 死条目原本只在"用户改外观"时才被剔除；其闭包捕获的 `LocalSender` 持有组件消息队列的 `Rc`，等于把已关闭窗口的队列钉住。改为**关窗 teardown 时顺手回收** | ✅ |
| **D4** 候选缓存容量 | `playback/mod.rs:384` | TTL 只约束时间不约束条数（key 含签名，每次重拉都变）。加 128 上限，到顶整体清空（与 `URI_CACHE` / `PROGRESS_CACHE` 同一取舍） | ✅ |
| **D5** 诊断日志有界 | `core/diag.rs:229`/`:262` | 无界 → `sync_channel(8192)`。**关键：必须用 `try_send` 而非 `send`**——有界 channel 满时 `send` 会**阻塞调用线程**，而调用方是 UI 线程；为了几条日志卡住界面比丢日志严重得多 | ✅ |
| 附带修正 | `player.rs` `poll_last_key` / `controls_last_active_at` / `playback/mod.rs` `LIVE_PLAYERS` 注释 | E6-1 落地后，这几处"多窗口是受支持特性"的注释**变成了错的**，全部改写为"约束是运行时策略而非类型保证，字段仍保持实例级作为零成本防御" | ✅ |

### 4.2 A4 的一个隐藏耦合（值得单独记）

改 A4 时发现一个**必须一起处理**的耦合，否则会静默劣化网络策略：

`playback::video_read_ahead_bytes()` 原本读环境变量、喂给 `policy::is_read_ahead_saturated` 与 `net_adaptive` 的 `starved` 判定，函数注释明确写着"**值必须与内核实际生效的值一致**……不要再复制一份字面常量（两份值迟早漂移，判据会拿错阈值）"。read-ahead 改成按画质分档后，若不同步，**判据阈值会错 4 倍**（内核实际 16MB、判据以为 32MB → 永远判不出"窗口已满" → 供给被误判为健康）。

处理方式：把 `read_ahead_for_qn(qn)` 做成**唯一决策点**，`open_streams` 每次 open 写一次进程级 `CURRENT_VIDEO_QN`，判据方仍调 0 参的 `video_read_ahead_bytes()`（读全局 qn 推导）——判据方一行没改，两侧自动一致。同时**删掉了不带 qn 的 `Player::open` / `open_dash`**：read-ahead 分档之后"忘了传 qn"不再无害，它会静默退回 32MB 而判据报告 16MB。让每个点播 open 都必须显式声明画质，是消除这个漂移最省事的办法。三个调用点（首次 open、自愈换源、预载停滞重开、位置冻结重开）已全部改为带 qn。

### 4.3 刻意未做（附技术理由）

| 项 | 不做的理由 |
|---|---|
| **A1** D3D11VA 帧池 floor 26→18 | **报告的方案与内核已锁定的决策冲突，且报告低估了风险。** `ffmpeg.rs:2400-2403` 明写"这里**不**按 B 站通常 ref=4 去压这个数字：池在 open 时按 SPS 定容、之后无法增长，低估一次就是一次 `get_buffer failed`"；`:5483-5484` 的单测注释更直接——"4K 10bit 预算只折算得出 2 片，仍然不能击穿下界。**这是刻意的：高分辨率省内存靠的是『不再乘 60 片』，不是靠赌参考帧数**"。`d3d11va_pool_size_tracks_the_consumer_queue_capacity` 更是被注释为"『队列与池深必须同源』的**回归线**"。补充一个报告未算清的 fact：**64MiB 预算从来没有 binding 过**——4K 折算 5 片、1080P 折算 20 片，两次都低于 floor 26，所以预算机制是**死代码**，真正决定一切的只有 floor。要安全地降 4K 的 323MB，只有"open 时从 SPS 读真实参考帧数"这一条路——那是需要真实片源验证的实质改动，不该在没有 4K 测试环境的情况下盲做。**真正的杠杆是 E6-1（乘法项 N→1）**，已做完。 |
| **A2** 软解帧队列字节预算 | 在目标配置（本机走 D3D11VA 硬解）上**收益为 0**——`active_video_frame_queue_limit()` 只对 `DecoderBackend::Software` 返回 48。而它恰恰是三条路径里我最无法验证的一条（既没有让硬解失败的测试环境，也无法跑 Erika 自己的测试，见 4.4）。 |
| **A3** demux 包队列字节预算 | 报告自评"需回归弱网冻帧场景"，风险中低。实现要在 `send_demux_message` 里加第二道字节背压（只能让 `try_send` 的"等 5ms 并服务命令"循环**更早**触发），而 `playback.rs:112-118` 的注释记着"压太小回到冻帧"这条**用户实测反馈过的**教训。典型 4K 期望收益 20~50MB（占 700-800MB 的 ~5%），换来的是一条我无法在此验证的冻帧回归风险——不划算。**需要弱网实测后再做。** |
| **D6** 共享"我的"三列表 | `up.rs:220-221` 明写两处是**各自独立拉取**的（"不依赖 app.rs 的共享槽"）。共享要把 `Arc` 槽跨模块重新穿线（迁移时这条通道已被移除过，见 `up.rs:1130-1131`）并**耦合两个窗口的数据生命周期**（一边的分页/清空会影响另一边）。收益 2-4MB，且仅在"我的页已加载 + 独立空间窗也开着"时出现。 |
| **D7** 弹幕字体缓存 128→64MB | `danmaku.rs:75-77` 有**实测数据**：单个 `.ttc` 达 111.9MB（且被 `fontdb` 登记成 45 个 face），并明写"低于单个最大字体文件时该字体会被反复读入，**因此不能再小**"。降到 64MB 会让装了大字体的机器**永远读不进缓存**、每次回退重读。 |
| **D8** 策略 tick 克隆档位表 | 现场注释已给出经考虑的拒绝理由（`qualities` 定义在 model 层，改 `Arc<[(u64,String)]>` 会牵连详情写回、序列化与画质菜单；而 guard 必须块作用域释放，见 2026-09-01 AppHang 事故）。收益约 2KB/s 瞬态垃圾，报告自评"碎片噪声"、排在末位。 |
| **E6-2** 内容页进 Route 栈 | 用户已拍板"先只做 E6-1，实测后再定"。 |

### 4.4 验证覆盖与缺口

**已覆盖**：`cargo check` 零新增警告（38 个既有 `Callback::call` 警告，与改动前一致）；`cargo test` **295 passed / 0 failed / 3 ignored**，其中弹幕合并 47 项、雪碧图 27 项、read-ahead 分界 1 项为本次新增/相关。C1 的 6 个新单测**当场抓到一个真 bug**（幂等重入会清掉 `cdn_page_size` 却保留缩小后的格子尺寸 → 按原图下载、按小格子裁切 → 整批丢弃），已修。

**缺口（必须靠运行时数据补）**：
1. **Erika 侧改动只做到编译验证。** `cargo test -p erika` 在本机**无法构建**——`soundtouch-ffi v0.4.1` 的 build script 用 bindgen 解析 MSVC 14.51 头文件失败（`vcruntime_typeinfo.h` 报 "expected class name"）。这是**先前就存在**的环境问题，与本次改动无关；D1 是经 bili-rs（以 `default-features = false` 引用 Erika，不走 soundtouch）编译通过的，但**没有跑过 Erika 自己的测试**。
2. §五 场景矩阵全部未执行。特别是"依次开 5 个 4K 视频"这一条——它是 E6-1 唯一有说服力的证明，也是给 A1 重新定优先级的依据。
3. 空闲 300MB 的主体（WinUI3/XAML 原生层 + mimalloc 高水位）**没有被本轮任何改动触及**。B3/C1 削掉的是瞬态尖峰，它们是否就是"空闲水位不回落的"主因，仍需 `StatsJson` 的 `current` vs `peak` 长时对比。

---

## 五、运行时实测（2026-09-27，debug 构建，Windows）

> 数据来自**正在运行的实例**（`target\debug\bili-rs.exe`，pid 53508）+ 应用自带的 1s 性能日志（`[perf][CLIENT][1s] ... mem rss=… commit=…`）。本节推翻了本报告 §一 的一个关键假设。

### 5.1 空闲基线不是 300MB，是 425~485MB（debug）

| 时刻 | 场景 | 进程 RSS | commit |
|---|---|---|---|
| `after-init` | 启动完、**未开窗** | **23.7MB** | 21.6MB |
| 4419202 | 1080P 播放中 | 536MB | 576MB |
| 3840755 | 1080P 播放中 | 578MB | 641MB |
| 3021603 | **4K** 播放中 | **790MB** | **860MB** |
| 关播放窗后 | 空闲（主窗口，最小化） | 484.6MB | 513.6MB |
| 静置 5 分钟后 | 空闲 | **424.5MB** | — |

**这条修正了 §一 的核心判断**：原报告假设"空闲 300MB = WinUI 原生层 + mimalloc 高水位，播放窗再加几百MB"。实测是——

- **空闲（只有主窗口）就已经 425~485MB**，本身就超过用户报的 300MB（debug 构建放大了它；release 待测）。
- **播放窗只占约 57MB**（541 → 484.6MB），**远小于**报告按"帧池 81MB + backbuffer + 24MB 窗口 + 弹幕"估的 130MB。
- 空闲水位**会随时间自己回落**（484.6 → 424.5MB），说明 mimalloc 的 purge 在正常工作，**不是泄漏**。

### 5.2 A1 的数字被实测印证（这是 §4.3 拒绝改 A1 的数据支撑）

4K 与 1080P 的 RSS 差 = **790 − 536 = 254MB**；A1 预测的帧池差 = 323（4K）− 81（1080P）= **242MB**。**误差 5%，A1 的折算成立**——同时也说明 4K 的 323MB 是真实且必要的开销（Erika 用回归单测锁死 floor 不许压，见 §4.3）。

### 5.3 内存落在 mimalloc 之外（`VirtualQueryEx` 地址空间归因）

空闲时按区域类型统计**已提交**内存：

| 类型 | MB | 区域数 |
|---|---|---|
| **PRIVATE + 可写** | **378.7MB** | 995 |
| IMAGE + 只读（模块代码） | 317.4MB | 772 |
| MAPPED + 只读 | 158.3MB | 80 |
| IMAGE + 可写 | 14.9MB | 287 |
| MAPPED + 可写 | 9.4MB | 133 |

主体是 **PRIVATE+可写 378.7MB**，其中有 5 个 23~36MB 的大区。**mimalloc 究竟占其中多少，仍缺一次带 `BILI_RS_MI_STATS_SECS` 的重启采样**（§六 第 0 项）。两种可能导向完全不同的修法：

- mimalloc 只占几十 MB ⇒ 主体是 **WinUI/XAML/D3D 原生层**，得从窗口装饰、backdrop、元素树入手；
- mimalloc 就占 300MB+ ⇒ 那是**已提交但无数据的空闲页**，要重新审视 §"mimalloc 已调优、别动"那条结论（`arena_eager_commit=2` 的预提交嫌疑最大）。

### 5.4 已排除的三个嫌疑

| 嫌疑 | 结论与证据 |
|---|---|
| **整片预载落进内存** | **排除**。`%LOCALAPPDATA%\bili-rs\preload` 有 66 个分段、共 **461.8MB** 真实落盘。日志里 `前沿209.1/328MB` 里的"209"是 `cache_end` 绝对偏移，**内存窗口只有 35.9MB**（`v_win`），其余在磁盘。D1 的修法前提成立。 |
| **句柄/线程泄漏** | **排除**。连续 66 秒采样：句柄 3066→3066→3071→3068→**4716**→4137→4111→4117→4122→4122，线程 62→63→65→**130**→112→107→107→107。**振荡而非单调增长**（尖峰是用户开了播放窗）。线程来源已核对：tokio 共享 runtime 2 + 兜底 1 + 5 个 reqwest blocking client 各 1 + 应用自身约 5 + Erika 约 4 ≈ 15，**其余约 90 个是 Windows 侧**（XAML / DirectWrite / RPC endpoint mapper）。107 线程 × 约 100KB 触页 ≈ 10MB，**不是内存主因**。 |
| **`amdxx64.dll`(47.7MB) / `amdenc64.dll` / `D3D10Warp.dll` 被加载** | **不是驻留主因**。模块映像大小 ≠ 工作集（IMAGE+只读 317MB 几乎全未驻留）。全仓无任何 AMF/编码器调用（Erika 与 reactor 各 grep 0 命中），这些是 D3D11/WinRT 枚举硬件 MFT 与适配器时被顺带加载的。 |

### 5.5 环境事实（影响解读）

- **本机是虚拟机**：AMD Radeon(TM) Graphics **仅 1024MB VRAM**，另有 `OrayIddDriver Device`（向日葵虚拟显示）与 `MuMu Virtual Display Adapter` 两个虚拟适配器。D3D11VA 帧池在 1GB VRAM 下更可能落在系统内存，且驱动可能额外做 staging——**这会放大 5.2 的 254MB 差值**，但不影响结论方向。
- **16 逻辑核 / 62.7GB 物理内存**；**DPI=144（缩放 150%）**——所以 §2.E3 里"200% 缩放下 backbuffer 14.7MB/窗"要改成 **150% 下的 8.3MB/窗**。
- 当前 `target\debug\bili-rs.exe` 模块映像 **94.3MB**（release 配 `line-tables-only` 会小得多）。**debug 与 release 不可比**，用户报的 300MB 与这里的 425~485MB 大概率不是同一种构建。

### 5.6 本轮修掉的一个真回归（C1 的 WebP 事故）

运行日志暴露：

```
[viewpoint] 雪碧图 JPEG 解码失败: The image format WebP is not supported
[viewpoint] 帧解码/下载失败 → 气泡保持纯时间，下一步拖动不受影响
```

C1 追加的 `@2400w_1350h.webp` 让 CDN 返回 **WebP**，而 `image` crate 只开了 `png`/`jpeg` 解码 ⇒ **进度条预览整条链失效**。**6 个单测全绿**——它们只断言 URL 字符串，从不验证响应真能解码。

实测三种写法（220KB 原图）：`@2400w_1350h` → `image/jpeg` 118KB；`@2400w_1350h.jpg` → `image/jpeg` 118KB；`@2400w_1350h.webp` → **`image/webp`** 68KB。**已改为显式 `.jpg`**（不是省略格式：省略等于依赖"服务端默认保留原格式"这个隐式行为，服务端改默认值就会静默变回 WebP）。用户亦确认雪碧图只用 JPEG（又快又省又好看）。

**注意别把结论错推到封面上**：`core/image_cache.rs` 的 `thumbnail_url` 同样追加 `@480w_270h_1c.webp`，但封面交给 **WinUI 的 `Image` 控件**渲染，WinUI 原生支持 WebP，所以一直没事。**雪碧图是唯一走 Rust `image` crate 解码的图片链路**，也正是唯一对格式敏感的地方。

**教训**：C1 的单测只覆盖了"我们发出什么"，没覆盖"对方回什么"。凡是**跨网络边界的格式/协议假设**，单测断言字符串是不够的——必须有实测或契约测试兜底。

### 5.7 E6-1 运行时确认生效

日志实证：

```
[player-window] 复用既有播放窗口（单实例约束生效）
[detail] view 完成 bvid=BV1icem62EfF …
```

用户点第二个视频时**没有开出新窗口**，而是复用了既有播放窗。**§2.E2 的乘法项已从 N 压到 1。**

---

## 六、验证方法（改动前后同口径）

仓库现成基建：`mem_snapshot`（启动 / after-init 基线）、`BILI_RS_MI_STATS_SECS=<秒>` 周期采样 + `%TEMP%\bili-rs-mi-stats.json`（mimalloc `StatsJson`，按 size class 归因）。**必须叠加 VMMap**——因为 700-800MB 中有相当部分不在 mimalloc 账本内。

**场景矩阵**（每场景记录 mimalloc commit/peak_commit + 任务管理器专用工作集 + Private Bytes）：

| 场景 | 目的 |
|---|---|
| 空闲 5 分钟 | 300MB 基线是否可压（对标 B3/C1 的瞬态尖峰） |
| 1080p 单窗 30s | 帧池 81MB + 弹幕基线 |
| 4K 单窗 | 验证 A1 的 323MB 折算 |
| **依次开 5 个不同视频（4K）** | **量化 E2 乘法效应——这是本轮架构结论的决定性实验** |
| 同上，E6-1 修复后 | 验证乘法项已被压回 1 |
| 10 万条弹幕视频加载瞬间 | B1/B2/B3 |
| 进度条反复拖动预览 1 分钟 | C1 |
| 窗口最小化后闲置 5 分钟 | 验证 E3 里被遮挡窗口的合成面是否可回收（**未验证项**） |

---

## 七、未验证 / 需实测的开放项

0. **【最高优先】mimalloc 到底占那 378.7MB PRIVATE 中的多少**——决定 §5.3 两条分支里走哪条。需带 `BILI_RS_MI_STATS_SECS=3` 重启一次（脚本：`%TEMP%\opencode\measure.ps1`）。**在此之前不要动 mimalloc 参数，也不要改窗口装饰**——两个方向完全相反。
1. **debug 与 release 的对比**。用户报的"平常 300MB"与本轮实测的 425~485MB 不是同一种构建，两者不可比。需要 release 构建 + 同一场景矩阵。
2. **WinUI 3 每窗口真实内存**（XamlRoot / CoreWindow / 交换链 / **Mica/Acrylic backdrop** / 字体缓存 / XAML 元素树）——纯 native，代码里不可见。backbuffer 可算下限为 **8.3MB/窗**（150% 缩放，1120×820 DIP）。**backdrop 是下一个最值得实测的嫌疑**：`WindowVisuals::new().backdrop(..)` 每窗口一个 Mica 对象，其 GPU staging 在系统内存，量级未知。
3. **A1 的实际生效池深**——需 `ERIKA_FFMPEG_DEBUG=1` 看 `initial_pool_size`，以及确认 B 站 4K 是否走 P010（10bit）。§5.2 已从 RSS 差值侧面印证 242MB 的折算，但池深本身未直接观测。
4. **§四 场景矩阵剩余项**：依次开 5 个 4K 视频（E6-1 修复**前**的乘法量已无法复现，因为修复已生效——若要量化旧行为需临时回退）、10 万条弹幕视频加载瞬间、进度条反复拖动预览 1 分钟（验证 C1 修复后预览真的能用）、窗口最小化后闲置 5 分钟。
5. **`use_effect_guard` 在窗口关闭路径（非 key 切换）上的确切执行时机**——影响"关窗后 Erika 是否立即停帧"的时间窗长度。
6. **reactor 官方 `secondary-window` / `window` sample 未读**——可能含额外的开窗约束或推荐用法。
7. **A2 / A3 / D6 / D7 / D8 的结论均基于代码与实测数据，未做实验验证**（理由见 §4.3）。A3 待弱网冻帧回归场景可用时再评估。

