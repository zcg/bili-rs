# bili-rs 卡死闪退根因定位与修复

## 执行摘要

程序在 2026-09-01 10:21:53 崩溃，异常为 `0xc0000005`（访问违规），故障模块是 `Microsoft.ui.xaml.dll`，没有 Rust panic 日志。证据链指向：崩溃发生在 `SwapChainPanel` 表面 `resize`/`present` 路径，且代码对面板销毁缺乏交换链解绑与渲染循环停止（`player_window.rs` 与 `live_window.rs` 的 `swap_chain_panel()` 均无 `on_unmounted`）。本次修复为两处：①卸载时停渲染循环 + `SetSwapChain(null)` 解绑交换链，杜绝面板释放后悬垂指针访问；②把 `on_resize` 里的交换链重建改为「离屏、去抖」执行，避免与 XAML 布局/合成再入触发同一类 AV。`cargo check` 已通过。

## 现场证据

- Windows 应用日志 Application Error 1000：`Faulting application bili-rs.exe`，`Faulting module Microsoft.ui.xaml.dll` 版本 `3.2.3.0`，异常码 `0xc0000005`，偏移 `0x00000000003ebf4e`。进程路径 `D:\Projects\bili-rs\target\release\bili-rs.exe`。
- `%TEMP%\bili-rs-panic.log` 最后写入 8/31 15:31，说明本次不是 Rust panic（否则为 `0xc0000409` fail-fast），是原生 XAML 访问违规。
- `%TEMP%\bili-rs-fullscreen.log` 最后一行：`[surface] resize DIP 672x533 scale 1.000 -> 672x533`（10:21:52），紧邻崩溃点。崩溃落在该 `on_resize` 回调链（→ `Player::resize` → Erika `resize_surface` → `surface.configure`）或其后的 `present`。
- `%TEMP%\bili-rs-diag.log` 同秒出现 `[open-effect] 触发` 连续 3 次、`[open] open 失败: playback error: no media is open`（8ms 即失败，但后台 `bg_open_ok` 随后成功），属 open 状态机在高 churn 下的非致命重试，不是本次崩溃的直接原因（崩溃是 XAML AV，非 Rust 错误返回）。
- WER 有 `AppCrash_bili-rs.exe_...` 报告，但 `ReportArchive` 的 `Temp` 子目录已清空、无 minidump 留存，故只能靠代码+日志推理。

## 根因分析

### 核心缺陷：面板销毁前未解绑交换链、未停止渲染循环

`swap_chain_panel()` 的 `on_mounted` 把原始 `ISwapChainPanelNative*` 交给 Erika（`p.attach_panel(raw, 960, 540)`），Erika 内部 `SurfaceTarget::SwapChainPanel(ISwapChainPanelNative)` 持有该指针并通过 `SetSwapChain` 把一个 DXGI 交换链挂到面板上。渲染循环（`on_rendering`，UI 线程每帧 `p.tick()` → `present()`）持续 present 这个交换链。

问题在于：
- `player_window.rs` 的 `swap_chain_panel()` 只有 `on_mounted` / `on_resize`，**没有 `on_unmounted`**（`live_window.rs` 同样缺）。
- 现有的卸载清理 `use_effect_with_cleanup`（player_window 约 1398 行）只做 `p.stop()` + 释放 `Player`（`*guard = None`），**从未把交换链从面板上 `SetSwapChain(null)` 解绑**。
- Erika 的 `WgpuRenderer`（非 Android 路径）`Drop` 仅释放资源，不调用 `SetSwapChain(null)`；`detach_surface` 只把 `self.surface` 置空。

于是当面板被 XAML 销毁后：XAML 合成器仍持有那个（已被释放的）DXGI 交换链的引用；下一次合成/`present` 命中已释放内存、`ISwapChainPanelNative` 指针悬垂 → 直接以 `0xc0000005` 命中 `Microsoft.ui.xaml.dll`。这正是「无 Rust panic、模块却是 XAML」的崩溃特征。最后一个日志是 resize，符合「退出全屏/关窗时窗口缩到 672x533 → 面板开始销毁 → 残留的渲染帧/resize 触碰悬垂指针」的时序。

本仓库 `windows-rs/crates/libs/reactor/src/canvas_bridge.rs` 的既有范式也印证这一点：其 `swap_chain_panel().on_unmounted(move |_| { state = None })` 就是通过在卸载时打断渲染回调来规避同类 AV。

### 次要诱因：SizeChanged 内同步重建交换链

`on_resize` 在 `IFrameworkElement::SizeChanged` 回调里**直接**调用 `p.resize` → Erika `resize_surface` → `wgpu::Surface::configure`（对 SwapChainPanel 走 `CreateSwapChainForComposition`/ResizeBuffers，触碰面板合成）。`SizeChanged` 在 XAML 布局/测量过程中触发，在该调用栈内重建交换链会与 XAML 合成重入，是 WinUI3 `SwapChainPanel` 触发 `Microsoft.ui.xaml.dll` 访问违规的已知模式。拖拽窗口时连续 `SizeChanged` 还会反复重建，进一步放大风险。

## 修复

### 1. 卸载时停渲染循环 + 解绑交换链（`player_window.rs`、`live_window.rs`）

在 `swap_chain_panel()` 增加 `on_unmounted`：
- `rendering.borrow_mut().take()` 丢弃 `Rendering` 句柄，打断 UI 帧 `present` 循环（canvas_bridge 同款范式）。
- `panel.clear_swap_chain()`（reactor 内部即 `SetSwapChain(null)`）在面板仍有效时摘掉交换链，使 XAML 合成器不再引用该 swapchain；即便随后 `Player` drop 释放它，也不会被悬垂引用。
- `Player` 的释放仍交给外层 `use_effect_with_cleanup`（负责保存进度 + `stop`），此处不抢先丢弃，避免「关窗不保存进度」回归。循环已停 + 链已摘，面板释放后不会再有任何 `present`/`resize` 触碰它。

`player_window.rs` 还需把渲染循环句柄 `rendering` 透传进 `player_area`（函数新增 `rendering: HookRef<Option<Rendering>>` 参数并在调用点传入），供 `on_unmounted` 使用。

### 2. resize 离屏去抖（`player_window.rs`、`live_window.rs`）

`on_resize` 改为只记录最新尺寸到 `pending_size`（`HookRef<Option<(u32,u32)>>`，下限 1 防 0 尺寸），并由一个 0ms 一次性 `DispatcherTimer` 在消息泵下一次调度（离开 `SizeChanged` 调用栈）执行真正的 `p.resize`；已有挂起 timer 时只更新尺寸（去抖），合并拖拽期间的连续 resize。仍保留 `try_borrow_mut` 冲突跳过的既有保护。

## 验证

- `cargo check -p bili-rs` 通过（仅 `ui/me.rs` 的既有 dead-code 警告，与本次改动无关）。
- 因 GUI 崩溃无法在本环境复现，最终需用户在 release 构建（`cargo run -p xtask -- deps build --all` 之后 `cargo build --release`）下自测：重点验证「正常播放→退出全屏/关闭播放窗口」「窗口拖拽缩放」「直播窗口开关」不再闪退。

## 局限与后续

- 无 minidump，根因为代码+日志推理，无法 100% 反汇编确认偏移 `0x3ebf4e` 对应指令；但两类修复（悬垂解绑 + 离屏重建）已分别覆盖「面板销毁」与「实时 resize」两条最可能的触发路径，且均对应当前全部证据。
- 若复现，建议开启 `dump` 收集（WER 本地转储或 `BILI_RS_MI_STATS_SECS` 之外的崩溃落盘）以拿到真实栈。
- 可考虑的治本增强：Erika `WgpuRenderer::Drop`/卸载路径主动 `clear_swap_chain`，从依赖侧彻底消除「面板释放后仍持有 swapchain」的窗口期。

## 参考

- 崩溃事件：Windows 应用日志 Application Error 1000（`bili-rs.exe` / `Microsoft.ui.xaml.dll` / `0xc0000005`）。
- 本地代码：`d:\Projects\bili-rs\src\player_window.rs`、`d:\Projects\bili-rs\src\live_window.rs`、`D:\Projects\windows-rs\crates\libs\reactor\src\widgets\swap_chain_panel.rs`、`D:\Projects\windows-rs\crates\libs\reactor\src\canvas_bridge.rs`、`D:\Projects\Erika\crates\erika\src\renderer\wgpu.rs`（presenter.rs `resize_surface` / `configure_surface`）、`D:\Projects\Erika\third_party\wgpu-hal\src\dx12\mod.rs`（`configure` 的 `ResizeBuffers`/`SetSwapChain` 路径）。
