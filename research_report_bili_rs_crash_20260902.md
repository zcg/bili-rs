# Bili-rs 卡死闪退诊断报告（2026-09-02）

## 结论摘要

本次「打开播放页 → 看到转圈圈 → 点击播放按钮 → 卡死闪退」的根因是**播放窗口的「双 open 竞态」**：`open-effect` 在首次 `open_dash` 仍在 `Opening`（后台 `bg_open` 拉流未完成）期间被无关原因重跑，对同一地址再次调用 `open_dash`，导致内核 `playback_engine_teardown`（首个引擎）与重开（`epoch` 递增）叠加。首个引擎的后台线程仍在飞，teardown 释放了它仍在使用的内存，最终以访问违规（`0xc0000005`）闪退。该问题已修复，改动在 `src/player_window.rs` 的 `open-effect`。

## 证据链（来自系统日志）

系统事件日志（`Application` 日志 + WER）记录了两次崩溃，均发生在「打开播放页」这一动作附近：

1. 17:54:36（debug 构建，`target\debug\bili-rs.exe`）：异常码 `0xc0000409`（`__fastfail`，即 Rust panic 被 `abort_on_panic` 转成 abort）。`%TEMP%\bili-rs-panic.log` 记录到 windows-reactor reconciler 的断言失败：`assertion left == right failed: logical child mirror disagrees with old child list, left: 0, right: 4`，位置在 `reconciler\child.rs:85`（`reconcile_positional_live`）。这是**另一个独立问题**（reconciler mirror 失步，见文末），非本次「刚刚」的崩溃。

2. 18:07:37（release 构建，`target\release\bili-rs.exe`）：异常码 `0xc0000005`（访问违规），出错模块 `ucrtbase.dll`。这是用户所述「刚刚」的崩溃，也是本报告聚焦的根因。

`%TEMP%\bili-rs-diag.log`（18:07 会话）清晰记录了双 open 时序：

```
[open-effect] 触发 probe=Idle   play_req=0 detail=Success
[open-effect] 放行 → open                     ← 第一次 open
[open] 登记自愈备用源（官方直链）
[open] 登记自愈第三跳（兜底镜像）
[perf][CLIENT][open-begin] ... 候选构建耗时=842ms
[perf][CLIENT][open-done] ...
[open] open OK
...
[open-effect] 触发 probe=Success play_req=0 detail=Success
[open-effect] 放行 → open                     ← 第二次 open（重复！）
```

`%TEMP%\bili-rs-stderr.log` 末尾印证了内核侧的双开：先是 `event: playback_engine_teardown`（首个引擎被拆）、随后 `event: bg_open_start, epoch: 2`（第二次拉流）、再 `event: bg_open_ok, epoch: 2`。

## 根因分析

`open-effect`（`src/player_window.rs` 的 `cx.use_effect`）的依赖项包含 `probe_mutation`。由于 open 逻辑早已改成「进入窗口即 open、不等 probe 完成」（代码注释 `[open-effect] 放行 → open` 上方明确写了「probe 只作诊断参考，不再参与选源」），`probe_mutation` 这个依赖已经失去功能意义，但仍在依赖列表里。后果是：

1. `detail=Success` 触发首次 open → `open_dash` 异步提交，播放器进入 `Opening` 状态；
2. 约 0.8s 后 `probe=Success`（URL HEAD 探测完成）→ 依赖变化 → `open-effect` 重跑；
3. 此时 `opened_url()` 与 `opened_once` 尚未置位（它们要等 `bg_open` 完成后才设置），所以「已 open 同一地址」的捷径分支不命中；
4. 于是走到「未 open 过」的完整 open 分支，对同一地址再次 `open_dash` → 内核 teardown 首个引擎 + 重开（`epoch` 递增）。

双击播放按钮也会触发同样的重跑（`play_requested` 递增），在 `Opening` 期间走到完整 open 分支同样会二次 `open_dash`。

首个引擎的 `bg_open` 后台线程仍在飞时就被 `playback_engine_teardown` 拆掉，属于典型的使用后释放（use-after-free）。其内存分配经由 MSVC 的 `ucrtbase.dll`（FFmpeg 等 C 库），故崩溃点落在 `ucrtbase.dll` 的 `0xc0000005`。

## 修复内容

改动均在 `src/player_window.rs`，共两处：

1. 从 `open-effect` 的依赖中移除 `probe_mutation`（保留闭包内对它的只读日志引用）。这直接消除「probe 完成 → 无关重跑 → 二次 open」的主路径。

2. 在「未 open 过」的完整 open 分支入口加一道守卫：若播放器已处于 `PlayerState::Opening`（说明首次 `open_dash` 仍在飞），则跳过本次重开并 `return`。首次 open 完成后的 `timer100` 会依据 `req_atomic`（用户是否点过播放）与 `resume` 正确续播或 preload，不丢失任何用户意图。这道守卫同时兜住「Opening 期间点播放」这类触发重跑的其它来源。

两道改动合起来，保证同一地址在首次 open 尚未完成期间绝不会被第二次 `open_dash`。

## 建议验证步骤

1. 重新构建（release）：`cargo build --release`；
2. 复现原操作：从首页点视频卡片进入播放页，在「转圈圈」期间点播放；
3. 观察 `%TEMP%\bili-rs-diag.log`，应只出现一次 `[open-effect] 放行 → open`，不再出现第二次；
4. 观察 `%TEMP%\bili-rs-stderr.log`，`bg_open_start` 的 `epoch` 应恒为 1（不再递增到 2）。

## 遗留问题（建议后续跟进）

17:54 的 debug 崩溃是**独立的 windows-reactor reconciler「mirror 失步」**问题，与本报告的 double-open 不在同一窗口（它发生在主窗口 `app::app` 的渲染循环，栈底为 `main.rs:343`）。断言 `logical child mirror disagrees with old child list: left 0, right 4` 说明某父控件在树镜像里已被清空（0 个子节点），而旧元素列表仍认为有 4 个子节点。该断言是 `child.rs` 里的 `debug_assert_eq!`，release 下被编译掉、失步会进一步演变成内存损坏。它属于框架层（`D:/Projects/windows-rs`）的已知隐患，代码中多处注释（「外层固定 border，避免 overlay 结构切换触发 mirror bug」）已用固定容器包裹来规避，但仍有未覆盖的触发点。因其无可靠复现、且修复需在 windows-reactor 内定位失步的确切来源，本次未改动框架，建议在 debug 构建下重点复现主窗口首页/搜索列表的渲染以定位失步触发点。

## 参考

1. 崩溃事件（Windows 事件查看器 `Application` 日志，ID 1000/1001，2026-09-02 17:54 与 18:07）
2. `%TEMP%\bili-rs-panic.log`（17:54 reconciler 断言）
3. `%TEMP%\bili-rs-diag.log`（18:07 双 open 时序）
4. `%TEMP%\bili-rs-stderr.log`（`playback_engine_teardown` / `bg_open_start epoch 2`）
5. `C:\ProgramData\Microsoft\Windows\WER\ReportArchive\AppCrash_BiliRs_*` 与 `AppCrash_bili-rs.exe_*` 报告
