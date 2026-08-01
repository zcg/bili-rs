# UI 用 windows-reactor 声明式框架，而非 XAML/C#

UI 以 windows-reactor（本地 `D:\Projects\windows-rs` 仓库，React 风格 hooks 声明式）实现 WinUI 3 Fluent 界面，而不是手写 XAML 文件或改用 C#。

## Considered Options

- **传统 XAML + Rust**：需要 XAML 编译链路与 bindgen 绑定，状态绑定（尤其是播放器进度/缓冲这类高频更新）体验差。
- **C#/WinUI 3**：生态成熟但失去纯 Rust 单栈（Erika、bpi-rs 均为 Rust），双语言工程复杂。
- **windows-reactor**：windows-rs 官方主推的 Rust WinUI 方案，`fn(&mut RenderCx) -> Element` + `use_state/use_effect/use_resource` hooks，自带 NavigationView/SwapChainPanel 等控件封装。

## Consequences

- 依赖尚未发布 crates.io，需以 path/git 依赖指向本地仓库。
- 声明式 hooks 与三层架构的 use_resource 异步绑定天然契合（见 ADR-0004 接线方式）。
- 复杂自定义渲染（播放器 surface 嵌入）依赖 reactor 的 SwapChainPanel 支持，见 ADR-0003。
