# 播放器 surface 通过 SwapChainPanel 嵌入 XAML 树

Erika 的渲染目标是 HWND 级 surface（`ErikaWgpuSurfaceKind::WindowsHwnd`），而 WinUI 3 是 XAML 合成器。本决策：播放器画面经 **SwapChainPanel 嵌入**详情页 XAML 树——利用 wgpu 的 `create_surface_from_swapchain_panel` 路径（或等价 DXGI 互操作），让 Erika 把帧写入嵌入 XAML 的交换链，而不是开独立播放窗口。

## 实现状态（M0 已验证 ✅）

- Erika 本地改造完成（3 处，`WindowsHwnd` 路径未动）：`WgpuSurfaceKind` 新增 `WindowsSwapChainPanel` variant（core.rs）、`attach_surface` 分支（d3d11.rs）、`create_swapchain` 的 `CreateSwapChainForComposition` + 手写 `ISwapChainPanelNative` vtbl 绑定（crates.io windows 0.62.2 未导出该接口，GUID f92f19d2-3ade-45a6-a20c-f6f1ea90554b）。
- reactor 侧加 `SwapChainPanelHandle::panel_native_raw()`（windows-rs 本地仓库）。
- 验证结果：attach → 渲染循环（render_tick）→ 窗口稳定无崩溃，用户确认黑屏为预期（未 open 媒体）。

## Considered Options

- **独立 HWND 播放窗口**：Erika 直接 attach，互操作最简单，但播放器脱离页面、体验分裂，违背 ADR-0001 的原生体验要求。
- **SwapChainPanel 嵌入**：画面是 XAML 树的一等成员，控制栏/弹幕 UI 可自然叠加在画面上，全屏只需 surface 尺寸变化。
- **Erika 自带 overlay**：Erika presenter 处理弹幕/字幕 overlay，控制 UI 仍由宿主绘制。

## Consequences

- **这是本项目最大的未验证风险**：M0 里程碑第一项就是做最小验证——WinUI 3 窗口 + SwapChainPanel + Erika 渲染首帧（文档：`Erika/docs/integration.zh.md` presenter 模型 + `examples/windows_native_demo`）。
- 若 wgpu 的 SwapChainPanel surface 路径不通，备选为 DXGI 共享表面（D3D11 共享 handle 注入 SwapChainPanel）。
- 全屏模式：surface resize 到屏幕物理像素，控制栏与弹幕由 XAML 叠加层继续负责。
