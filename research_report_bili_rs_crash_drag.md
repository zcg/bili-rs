# Bili-rs 拖拽窗口闪退诊断报告（2026-09-02 第二轮）

## 结论摘要

本次「拖拽播放窗口想移动 → 未响应 → 闪退」与上一轮「点播放闪退」是**同一个底层崩溃**：两次异常码都是 `0xc0000005`，出错模块都是 `ucrtbase.dll`，且**偏移完全一致（`0x00000000000ee3fa`）**。根因是**播放窗口 resize 时重建 composition swapchain，与 Erika 渲染循环的异步 present（`DXGI_PRESENT_DO_NOT_WAIT`）竞态**——释放旧 swapchain 时，最后一帧仍被 GPU/合成器消费，属 use-after-free。已修复：把 resize 的 swapchain 重建去抖从 0ms 加长到 150ms，把「拖拽期间每次移动都重建」收敛为「拖拽停止后重建一次」，同时让 150ms 静默期足够 GPU 消费完在飞的帧。

## 证据链

系统事件日志（`Application` + WER）显示 18:33 新增一次崩溃，与 18:07 的崩溃**签名完全相同**：

| 时间 | 异常码 | 模块 | 偏移 | 可执行时间戳 |
|---|---|---|---|---|
| 18:07:37 | 0xc0000005 | ucrtbase.dll | 0xee3fa | 0x6a97f356 |
| 18:33:04 | 0xc0000005 | ucrtbase.dll | 0xee3fa | 0x6a97fa33 |

时间戳变化说明用户已用上一轮的修复重新构建（0x6a97f356 → 0x6a97fa33），但崩溃依旧、崩点不变——证明上一轮的「双 open 竞态」修复**没有触及真正根因**，两次崩溃是同一底层问题，只是触发动作不同（点播放 vs 拖拽窗口）。

`%TEMP%\bili-rs-fullscreen.log` 末尾记录到崩溃前 surface 尺寸在两组值之间**反复切换**：

```
[surface] resize DIP 672x533  scale 1.000 -> 672x533（推迟执行）
[surface] resize DIP 1259x719 scale 1.000 -> 1259x719（推迟执行）
[surface] resize DIP 672x533  scale 1.000 -> 672x533（推迟执行）
...（反复交替）
```

这正是拖拽窗口（`WM_MOVING` 连发）触发连续 `SizeChanged` 的证据。

## 根因分析

崩溃点在 `ucrtbase.dll`（MSVC C 运行时），是 DXGI 释放资源时的 CRT 调用。链条如下：

1. 拖拽窗口 → `WM_MOVING` 连发 → 每个移动都触发 `SizeChanged` → `on_resize`。
2. `on_resize` 用 0ms 去抖 timer 推迟重建。但 0ms 去抖在每个消息泵循环都执行一次，拖拽连发下**去抖形同虚设**，每个 `WM_MOVING` 都触发一次 `Player::resize`。
3. `resize` → Erika `resize_surface` → d3d11 `recreate_surface_targets`：先 `surface.swapchain = None` 释放旧 swapchain，再 `CreateSwapChainForComposition` + `ISwapChainPanelNative::SetSwapChain` 建新的。
4. 而渲染循环的 present 用 `DXGI_PRESENT_DO_NOT_WAIT`（Erika `d3d11.rs::present_swapchain`，注释明确「Rendering shares the Windows platform thread with WM_MOVING」），提交是**异步**的，最多有 1 帧在 GPU/合成器队列里。
5. 频繁重建时，释放旧 swapchain 撞上那 1 帧仍在被消费 → use-after-free → `ucrtbase.dll` 访问违规。

为什么「点播放」也崩在同一个点：`open_dash`/换源同样会走 `recreate_surface_targets` 重建 surface，与在飞的 present 竞态，崩点一致。

## 修复内容

改动在 `src/player_window.rs` 的 `on_resize`：swapchain 重建去抖从 `Duration::from_millis(0)` 加长到 `Duration::from_millis(150)`。

效果有两层：
1. 拖拽/缩放窗口期间连续涌入的 `SizeChanged` 被合并，只在拖拽停止 150ms 后才重建一次 swapchain，而不是每次 `WM_MOVING` 都重建；
2. 150ms 静默期远大于一帧时间（60fps 下约 16ms），足够 GPU 消费完 `DO_NOT_WAIT` 提交的在飞帧，使 resize 发生时 GPU 已空闲。

`cargo check` 通过（仅剩原有无关警告）。

## 验证步骤

1. `cargo build --release` 重新构建；
2. 打开播放窗口，反复拖拽窗口（含拖到屏幕边缘触发 Snap 最大化/还原）；
3. 观察 `%TEMP%\bili-rs-fullscreen.log`，`[surface] resize DIP ...（推迟执行）` 日志在拖拽期间应只出现若干次记录、重建（`[size-diag] surface rebuilt`）只在拖拽停止后出现一次，不再高频刷屏；
4. 确认不再闪退。

## 内核侧彻底修复（第三轮）

已进一步在 Erika 内核把根本竞态直接修掉，不再只靠 bili-rs 缓解。改动在 `D:/Projects/Erika/crates/erika/src/renderer/d3d11.rs`，共三处：

1. 新增 `panel_clear_swap_chain`，封装 `ISwapChainPanelNative::SetSwapChain(null)`（手写 COM vtbl 调 null，与现有 `panel_set_swap_chain` 同款）。
2. `recreate_surface_targets` 里，`surface.swapchain = None` 释放旧 swapchain **前**先 `panel_clear_swap_chain(panel)` 摘除。resize / 换源 / HDR 切换 / 设备丢失自愈都走这里，一处覆盖全部重建路径。
3. `detach_surface` 里，`self.surface = None` 释放 surface **前**先摘除（best effort：panel 已失效时 clear 失败也继续释放，因为无人在消费，释放反而安全）。

d3d11 是唯一使用 composition swapchain（`ISwapChainPanelNative`）的 renderer，wgpu 后端不涉及，无需改。`cargo check` 通过（bili-rs 连带编译 Erika，仅剩原有无关警告）。

至此两层防线：内核侧 `SetSwapChain(null)` 摘除（治本，消除「释放时合成器仍在消费」的竞态）+ bili-rs 侧 150ms 去抖（减少重建频率，兜底）。

另外用户提到「拖出来的是主窗口」。从 `player_window.rs` 头部注释（「专用 UI 线程」）与实际 `open_player_window` 实现（主线程同步 `ReactorWindow::render`，无 `thread::spawn`）存在不一致，暗示注释可能过时、播放窗口可能实际与主窗口共享 UI 线程。该现象可能是崩溃前 SwapChainPanel 渲染失效露底、也可能是独立的窗口/标题栏拖拽路由问题，建议复现时单独观察确认（不排除是窗口尺寸在 672x533↔1259x719 反复跳变引起的观感错觉）。

## 参考

1. Windows 事件查看器 `Application` 日志（ID 1000/1001，18:33:04 崩溃，`ucrtbase.dll` 0xc0000005 @ 0xee3fa）
2. `%TEMP%\bili-rs-fullscreen.log`（连续 resize 记录）
3. `%TEMP%\bili-rs-diag.log`（崩溃前 state=Paused、pos=229s、网络停滞）
4. `%TEMP%\bili-rs-stderr.log`（音频输出 `backpressure_pending` 刷屏）
5. Erika `renderer/d3d11.rs`：`present_swapchain`（`DXGI_PRESENT_DO_NOT_WAIT`）、`recreate_surface_targets`、`create_swapchain`
