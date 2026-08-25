# 弱网播放体验调查报告与修复方案

> 调查对象：bili-rs（`D:\Projects\bili-rs`）客户端策略 + Erika 播放内核（`D:\Projects\Erika\crates\erika`）
> 参考对象：PiliPlus（`D:\Projects\piliplus`，Flutter + media_kit/libmpv）
> 调查时间：本会话　方式：源码级审查（引用文件:行号）

---

## 一、结论摘要（TL;DR）

弱网下体验劣化的根因是**两层叠加**：

1. **客户端策略层（bili-rs）**：默认永远请求**账号最高可用画质**（登录 1080P / 会员 4K），
   无带宽感知、无"上次画质"记忆、播放中缓冲饥饿时**无任何自愈动作**（不降档、不换源、不提示）。
   打开视频即超出弱网带宽承受力，开局就卡。

2. **内核层（Erika `source.rs`）**：HTTP 预取参数**全部固定**，不随实际带宽自适应：
   段大小固定 256KB、join 超时固定 5s、并行段数固定 8。
   带宽低于 ~400KB/s 时，8 段均摊后单段完成时间超过 5s join 超时 → 预取段被超时放弃 →
   退化为 demux 线程同步小步 fetch → **一顿一顿**（这是"网络差时播放内核也差"的直接机制）。
   此外 DASH 双流各自满额并行（视频 8 段 + 音频 8 段 = 16 并发），音频流（仅需 ~40KB/s）
   与视频流抢带宽，慢网下进一步分薄视频预取。

Erika 已做过一轮 PiliPlus 对齐优化（8 段并行 / 256KB 小段 / 5s join 超时 / 后向缓冲 4MB，
见 `source.rs:454-479` 注释），但**参数是为 ~1MB/s 场景调的**，更低的带宽下机制失效。

---

## 二、三方现状对比

| 维度 | bili-rs（现状） | Erika 内核（现状） | PiliPlus（参考） |
|---|---|---|---|
| 默认画质 | 永远请求最高档 qn=120（`video.rs:467-469`，`model.rs:102-106`） | — | 手机端按 WiFi/蜂窝区分默认画质，桌面端可设 `defaultVideoQa`（`video/controller.dart:808-816`）；播放中可手动切 |
| 带宽感知选画质 | ❌ 无（"画质 自动"是禁用占位，`player_window.rs:3901`） | ❌ 无 | 部分（按网络类型粗分；无实时 ABR） |
| 缓冲策略 | —（预载 60s，`player_window.rs:1418`） | 字节基准 read_ahead=2MB + 8 段×256KB 并行预取（`source.rs:455-479`） | mpv 时间基准 `cache-secs=16s` + `demuxer-max-bytes=8MB` 上限 + `demuxer-hysteresis-secs`（`storage_pref.dart:819-829`），bufferSize/bufferSec 用户可调 |
| 播放中饥饿自愈 | ❌ 仅 open 失败（state=Error）时换源（`player_window.rs:1643`） | ❌ 只上报缓冲事件，不主动降档 | mpv 内核级 cache + demux 缓冲兜底，无自动降档 |
| CDN 选择 | 手动测速后手选（`app.rs:811`）；默认 `CDN_LIST[0]`（`cdn.rs:43`） | — | 设置页手动 CDN 测速（`setting/models/video_settings.dart:72-74`），默认官方多 CDN 自动 |
| 卡死保护 | ❌ 无（网络断开时等 Erika 60s body 超时 + 20s 重试预算，期间无提示） | HTTP 层：4s 连接 / 15s 响应头 / 60s body / 单次逻辑 fetch 20s 预算（`source.rs:1068-1113`） | mpv `network-timeout` 族 + 播放器错误回调 |
| 播放中诊断 | 500ms poll + 2s 节流的网络/缓冲 diag（`player_window.rs:1801-1819`） | `SourceDiagSnapshot` 双槽（速度/缓存窗口/在飞段，`source.rs:50-107`） | 无 |

---

## 三、根因分析

### 3.1 内核层：固定参数预取在低带宽下失效（主根因）

`HttpRangeSource` 的预取机制（`source.rs:722-811`）：

- 顺序播放时，从 `cache_end` 起把 `read_ahead_bytes`（默认 2MB）拆成 **256KB 小段**，
  最多 **8 段并行** 下载（`MAX_PREFETCH_IN_FLIGHT=8`，`source.rs:466`）。
- demux 线程消费时 `take_prefetch` 对覆盖请求范围的段做 **5s 超时 join**
  （`PREFETCH_JOIN_TIMEOUT`，`source.rs:479`）；超时则放弃该段、走同步小范围 fetch 兜底。

在总带宽 B（KB/s）下，8 段均摊单段带宽 ≈ B/8：

| 总带宽 | 单段带宽 | 256KB 段完成时间 | 5s join 超时 | 预取机制 |
|---|---|---|---|---|
| 2MB/s | 256KB/s | 1.0s | 5s | ✅ 正常 |
| 1MB/s | 128KB/s | 2.0s | 5s | ✅ 正常（注释中实测场景） |
| 500KB/s | 62.5KB/s | 4.1s | 5s | ⚠️ 临界 |
| **300KB/s** | 37.5KB/s | **6.8s** | 5s | ❌ 超时放弃 → 同步 fetch（一顿一顿） |
| 150KB/s | 18.75KB/s | 13.7s | 5s | ❌ 同上，更严重 |

一旦预取段超时被放弃，`read_range` 走同步小段 fetch（`fetch_length` 仍按 256KB 上限，
`source.rs:583`），demux 线程每次读都阻塞在单个慢请求上 —— 播放呈现"播 1 秒卡 N 秒"。

**为何参数是为 1MB/s 调的**：`source.rs:463-473` 注释明确写了"慢网（总带宽 ~1MB/s，
均摊每段 ~125KB/s）时 256KB 小段约 2s 完成，显著小于 join 超时（5s）"。低于该带宽即失效。

### 3.2 内核层：双流并发无分配（加重带宽争抢）

- DASH 双流各自独立构造 `HttpRangeSource`（`playback.rs:827-846`），各自满额 8 段并行，
  最坏 16 个并发连接。
- 音频流（B 站 DASH 音频 ~40KB/s 需求）占用的并发额度与视频流相同，慢网下
  16 连接均摊带宽，视频预取更慢。
- mpv 侧无此问题：mpv 是单 demux 双流读取，网络层由 cache 统一调度。

### 3.3 宿主层：画质策略与网络无关（体验劣化的起点）

- `video_detail` 拉流恒请求 qn=120+fourk（`video.rs:467-469`），`actual_qn` 只反映
  **账号权限上限**（`model.rs:102-106`），与带宽无关。
- 画质下拉中"自动"为禁用占位（`player_window.rs:3901` `button("画质 自动").enabled(false)`），
  没有任何基于带宽/缓冲水位选档的逻辑。
- 无"上次使用画质"持久化：每次打开视频都回到最高档，用户上次手动降的档位不保留。

### 3.4 宿主层：播放中饥饿无自愈（卡住只能等）

- self-heal 仅覆盖 `state=Error`（open 失败）换源（`player_window.rs:1643-1700`）。
- 播放中网络恶化：Erika state 仍为 Playing（或进入 buffering），poll 每 500ms 只同步
  状态（`player_window.rs:1606-1891`），**不触发任何动作**——不降档、不换 CDN、不提示。
- 网络完全断开时，用户看到的是"画面冻结"，直到 Erika HTTP 层 60s body 超时 →
  Error → self-heal 换同源重试（大概率再失败）→ 全部候选失败停止（`player_window.rs:1691`）。
  整个过程无用户提示，时间长达数分钟。

### 3.5 次要项

- CDN 测速为手动触发（设置页按钮 → `app.rs:811`），弱网用户通常不测速、长期使用慢 CDN。
- Erika `read_ahead_bytes` 为字节基准固定 2MB：300KB/s 下仅 ~6.7s 前瞻；PiliPlus/mpv
  用时间基准 16s（`storage_pref.dart:824`），前瞻随带宽伸缩。
- `timeout_recv_body=60s` 为总时长 deadline（`source.rs:1079`），弱网大范围 seek 后
  同步 fetch 理论上可阻塞 demux 60s（有 5s join 超时与 256KB 上限实际约束，风险有限）。

---

## 四、修复方案（按优先级）

### P0 内核层（Erika `source.rs`）—— 带宽自适应预取

**目标：任何带宽下预取段都能在 join 超时内完成，预取机制不退化。**

1. **滑动带宽估算器**（`HttpRangeSource` 内）：
   - 每次同步 fetch / 预取段消费完成后更新：`est_bps = 0.8×est_bps + 0.2×瞬时bps`（EMA）。
2. **段大小自适应**（替换 `SEEK_PREFETCH_SEGMENT_BYTES` 固定值）：
   - `segment = (est_bps × 目标完成时长2s).clamp(64KB, 256KB)`；
   - 冷启动（无估算）保持 256KB；带宽下降自动缩段，上升自动扩段。
3. **join 超时与段大小联动**：
   - `join_timeout = max(5s, segment × 4 / est_bps)`——确保段以估算带宽的 1/4 也能完成。
4. **音频流并发上限**（解决双流争抢）：
   - `HttpRangeSource` 增加实例字段 `max_prefetch_in_flight`（默认 8）；
   - 新增 `source_from_uri_with_hint_and_headers_slot_limits(..., max_in_flight)`；
   - `playback.rs` 构造音频源时传 2（音频只需维持 ~40KB/s），视频保持 8。
5. **时间基准 read_ahead**（可选，低风险）：
   - `read_ahead = max(2MB, est_bps × 16s)`，上限 32MB，在 `maybe_start_prefetch` 每次调用时更新。

**改动文件**：`crates/erika/src/source.rs`（估算器 + 自适应 + 上限参数）、
`crates/erika/src/playback.rs`（音频源传上限 2）。其余平台（android/apple/ohos）不调用
slot 函数、不受影响。

### P1 宿主层（bili-rs `player_window.rs` / `service/video.rs`）—— 播放中自动降画质（ABR-lite）

**目标：网络不足以支撑当前画质时，自动降一档并续播，而不是干等。**

1. 复用现有 500ms poll 的 `p.network_diag()`（`player_window.rs:1804`）：
   - 计算 `供给速度 = video.speed + audio.speed`；
   - 计算 `当前画质需求`（按 qn 的码率粗估表：360P≈0.6 / 480P≈1.0 / 720P≈2.0 / 1080P≈3.0 / 4K≈6.0 Mbps）；
   - 当 `供给 < 需求×1.15`（连续 ≥6s，约 12 次 poll）且用户未手动干预、画质非最低档 → 自动降一档：
     `set_qn.call(下一档)` → 复用现有画质切换（拉流 + seek 续播，`player_window.rs:1437-1486`）。
   - 降档后冷却 30s 防抖动；带宽恢复不自动升档（避免来回抖）。
2. 降档时 `crate::diag` 记录 + 流诊断浮窗画质行可见（`player_window.rs:2733`）。
3. **默认画质记忆**：画质切换成功时持久化 qn（复用 `%TEMP%\bili-rs\` 下 JSON 持久化模式，
   如 `qn.json`）；下次进入详情、detail 就绪后若记忆画质 < 当前 `actual_qn` → 自动应用
   （一次额外拉流，换来"上次降过档的弱网用户不再每次开 4K"）。

### P2 宿主层 —— 卡死保护

- poll 中检测：`state==Playing` 且 `pos` 冻结（±0.1s）且 `供给速度 < 10KB/s` 持续 ≥15s
  （且非 seek 锁定期）→ 提示 + 触发一次"重开当前 URL"（open 同 key 重建 demux，
  复用现有 open 路径）；仍卡则提示用户检查网络。

### P3 可选（后续）

- CDN 自动测速开关（设置项，默认关——测速耗流量）：弱网下 `cdn_speed_test` 的
  8s/3MB 上限（`video.rs:1284-1295`）已能容忍低带宽（按实际下载量算速度）。
- Erika 缓冲事件上抛：`PlayerEvent::BufferingChanged` 已有（`core.rs:2052`），
  宿主可据此做更精确的降档触发（替代 poll 估算）。

---

## 五、修复实施记录

### 已实施（本会话）

**P0 内核层（Erika `crates/erika/src/source.rs` + `playback.rs`）**：

1. **带宽估算器**：`HttpRangeSource` 新增 `est_bps`（EMA，2s 差分窗口），
   同步 fetch 与预取段消费时累计字节（并行段叠加吞吐被正确计入）。
2. **自适应段大小** `prefetch_segment_bytes()`：`est_bps × 3s / 并发段数`，
   范围 32KB~256KB。带宽 <~400KB/s 时自动缩段，预取段不再被 join 超时放弃、
   不再退化为同步 fetch（"一顿一顿"根因消除）。冷启动保持 256KB 原行为。
3. **自适应 join 超时** `prefetch_join_timeout()`：`max(5s, 整窗完成时间 × 1.5)`，
   带宽估算低于实际时兜底放宽，避免慢段被误杀。
4. **音频流并发上限**：`with_http_headers_and_diag_slot_limits` +
   `source_from_uri_with_hint_and_headers_slot_limits`，DASH 音频源并发
   预取上限 2（`AUDIO_PREFETCH_IN_FLIGHT`，`playback.rs`），视频保持 8——
   慢网下不再 16 连接均摊带宽、音频抢视频带宽。
5. 同步 fetch 的段上限也随带宽自适应（`fetch_length`）。

**验证**：`cargo check -p erika` 通过（0 error）。`cargo test -p erika --lib source::`
**32/32 全部通过**（0 failed）。注：本机运行测试需设置 `CXXFLAGS=/MT` +
bindgen 环境（见 `windows-rs` 记忆：PATH 剔除 llvm-mingw、INCLUDE/LIB/
LIBCLANG_PATH 指向 MSVC/Scoop LLVM）——soundtouch-ffi 以 `/MD` 编译会与
第三方静态库 `/MT` 链接冲突（既有环境问题，非代码问题）。顺带修复了工作树
既有的两个测试缺陷（`prefetch_fills_multiple_parallel_segments` /
`reset_cache_keeps_segments_beyond_new_window` 的 mock server 只配 5 个
响应连接，与 MAX_PREFETCH_IN_FLIGHT=8 不符——参数从 5 段调到 8 段时未同步）。

**P1 宿主层（bili-rs `src/player_window.rs`）**：

1. **画质"自动"选项（完整 ABR）**：画质菜单列表头新增"自动"项（`AUTO_QN`
   哨兵），**默认自动模式**（`auto_qn` use_ref）：
   - 饥饿：实测供给持续 4s 低于当前画质需求（qn 码率表 ×1.15 容差）→ 自动
     降一档续播（复用画质切换：拉新流 + seek 回当前位置，无感）；
   - 带宽充裕：供给持续 10s ≥ 需求 ×1.6 → 自动升一档（逐步试探）；
   - 调整后 30s 冷却；已最低/最高可用档不调；
   - 用户手动选具体档位 → 退出自动（尊重手动选择）；再选"自动"重新进入。
2. **默认画质记忆**：手动切画质或自动降档后持久化生效 qn
   （`%TEMP%\bili-rs\last_qn.txt`）；下次打开视频、detail 就绪后若记忆画质
   低于默认最高档 → 自动应用（弱网用户不用每次重新降档）。
3. **卡死保护**：播放中位置冻结（±150ms）且供给≈0 持续 15s → 主动重开当前源
   （重建 demux + 连接，复用 self-heal 的 Ready 后 seek+play 续播机制）；
   30s 冷却，seek 锁定期不判。

**验证**：`cargo check` 通过（0 error；7 个 warning 均为既有 dead-code 警告）。

**P2 构建修复（windows-rs 新 API 迁移，用户要求）**：

windows-rs 近期大更新（reactor capability trait 从 `Element` 枚举改为具体控件
变体实现），bili-rs 工作树 ~29 处编译错误。已完成迁移：

1. **reactor 补丁**（`D:\Projects\windows-rs\crates\libs\reactor\src\element.rs`）：
   `InputExt` 补 `on_pointer_wheel`（字段已存在，缺 trait 方法）与
   `hit_test_visible`（原 `is_hit_test_visible` 新名）两个方法，`cargo check -p
   windows-reactor` 通过。
2. **bili-rs 逐处迁移**（7 个文件）：
   - 构造修饰链保持具体类型：去掉 `let x: Element = <widget>...into()` 的
     `: Element` 标注与结尾 `.into()`（`vstack`/`hstack`/`grid`/`border`/
     `button`/`Slider`/`RefreshContainer` 等返回具体类型，容器处自动
     `Into<Element>`）；
   - if-else 分支类型分裂的变量（`popup_layer`/`pager` 等）：重构分支统一为
     同一具体类型（空容器分支），或对 Element 值包 `border(x)` 后再修饰
     （`side_panel` content、me/search/up 的卡片网格）；
   - 函数返回类型收紧：`player_area -> Grid`、`info_section -> (Grid, Grid)`、
     `side_panel -> Grid`、`diag_float: Button` 参数；
   - `group(vec![...])` → `fragment(vec![...])`（app.rs 3 处，Fragment 实现
     IntoChild）；
   - 修正 poll effect 的 `one_shot_timers` use-after-move（open-effect 捕获区
     补 clone，hooks 区变量不被 move 闭包捕获走）。

**验证**：`cargo check` 通过（0 error）。

### 待办（后续）

- 弱网实测（限速模拟：Clumsy/NetLimiter 限到 300KB/s~1MB/s 验证自动降档与
  预取平滑）；关注 Erika 带宽估算器冷启动行为与 ABR 升档抖动。
- P2/P3：CDN 自动测速开关（设置项）；Erika `BufferingChanged` 事件驱动降档
  （替代 poll 估算，响应更快）。
- Erika 时间基准 read_ahead（`est_bps × 16s`，上限 16MB）作为可选优化，
  当前未启用（内存上限考量）。
- 可考虑 piliplus 的 `bufferSize/bufferSec` 用户可配置项（映射 Erika 的
  `ERIKA_HTTP_READAHEAD_BYTES`/`ERIKA_HTTP_BACK_BYTES` 环境变量）。

---

## 六、附录：关键代码引用

| 位置 | 说明 |
|---|---|
| `Erika/crates/erika/src/source.rs:454-479` | 固定预取参数（8 段/256KB/5s）与设计注释 |
| `Erika/crates/erika/src/source.rs:722-811` | 顺序预取窗口填充逻辑 |
| `Erika/crates/erika/src/source.rs:596-667` | join 超时放弃慢段 → 同步兜底 |
| `Erika/crates/erika/src/source.rs:1068-1113` | HTTP agent 超时与 20s 重试预算 |
| `Erika/crates/erika/src/playback.rs:827-846` | DASH 双流各自独立 source（各 8 段） |
| `Erika/crates/erika/src/core.rs:29-31,2105-2261` | 缓冲判定（500ms grace / 250ms 恢复水位） |
| `bili-rs/src/service/video.rs:467-469` | 详情恒请求 qn=120 |
| `bili-rs/src/service/video.rs:997-1017` | apply_cdn（mirror 替换 + 去 bw 限速） |
| `bili-rs/src/player_window.rs:1643-1700` | self-heal（仅 open 失败换源） |
| `bili-rs/src/player_window.rs:1801-1819` | 播放中网络/缓冲诊断（2s 节流） |
| `bili-rs/src/player_window.rs:1437-1486` | 画质切换（拉流 + seek 续播，自动降档复用） |
| `PiliPlus/lib/utils/storage_pref.dart:819-837` | mpv 时间基准缓冲参数（16s/8MB） |
| `PiliPlus/lib/pages/video/controller.dart:808-816,903-917` | 按网络类型选默认画质 |
