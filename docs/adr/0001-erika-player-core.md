# 播放内核用 Erika，且播放体验必须 100% 原生

播放内核选用本地 Erika 仓库（`D:\Projects\Erika`，Rust 自研内核，Bilibili 弹幕原生支持），而不是 libmpv 封装、网页播放器或 B站网页内嵌观感。用户明确要求：画面由 Erika 原生渲染（Windows 上为 D3D11VA 零拷贝、HDR10），弹幕/字幕由 Erika 内置渲染，控制 UI 用 WinUI 原生 Fluent 控件自绘叠加——不做任何"壳子"式播放。

## Considered Options

- **libmpv 封装（libmpv2）**：跨平台成熟，但无弹幕支持、缺现代特性（HDR、超分），且仍是外部 C 库。
- **B站网页版内嵌（WebView2 播放）**：用户明确否决——"那样我还不如直接用网页"。
- **Erika**：纯 Rust 可嵌入内核，弹幕原生内置，presenter 模型专为宿主嵌入设计。

## Consequences

- 构建依赖 Erika 的 xtask 预构建 FFmpeg 等原生依赖，一次构建后 `cargo build` 正常。
- 宿主需维护渲染循环（`render_tick` + `poll_event`），播放状态经事件桥接到 UI。
- 播放器与 WinUI 的 surface 互操作是主要技术风险，见 ADR-0003。
