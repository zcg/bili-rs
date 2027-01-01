# Bili-rs

B 站（bilibili.com）第三方 Windows 桌面客户端，使用 Rust + WinUI 3（windows-reactor）实现，播放由自研 Erika 内核驱动。

> ## ⚠️ 项目状态：已停止开发，不再维护
>
> 本项目已停止开发，后续不会再更新功能、修复问题或发布新版本。仓库仅作为代码归档保留，最后一份可用安装包与签名证书见 [Releases](../../releases)（最终版 **v1.0.2**）。
>
> 这是非官方第三方客户端，与哔哩哔哩官方无关；接口随时可能因官方变更而失效。

## 技术栈

| 层面 | 选型 |
| --- | --- |
| 语言 | Rust（edition 2024） |
| 界面 | WinUI 3 / Fluent Design，使用声明式 UI 库 **windows-reactor**（基于 `zcg/windows-rs` 本地改造分支） |
| 运行时 | Windows App SDK 2.5.1 **自包含**部署（运行时 DLL / PRI / 语言资源随包携带，目标机无需另装 Windows App Runtime） |
| 播放内核 | **Erika**：FFmpeg 解封装/解码、D3D11VA 硬解、libass 字幕、DXGI/wgpu 呈现，内置弹幕解析与 GPU 渲染 |
| B 站 API | **bpi-rs**（Rust 版 Bilibili API SDK，含风控签名、登录态、直播弹幕等） |
| 内存分配器 | **better_mimalloc_rs**（mimalloc v3.5.0，开启 `config` + `secure` 调优与堆加固） |
| 网络 | reqwest 0.13 + rustls 0.23 + tokio |
| 其他 | WebView2（极验滑块验证窗口）、qrcode / image（扫码登录与进度条雪碧图预览）、pinyin（弹幕谐音合并）、jiff |
| 打包 | MSIX（makeappx + signtool，自签名证书 `CN=BiliRs`） |

## 功能概览

- 首页推荐流（瀑布流、无限滚动）
- 视频详情（播放、简介、分P、相关视频、评论区）
- 原生播放器：Erika 内核播放、弹幕、外部/AI 字幕、倍速、全屏、进度条雪碧图预览
- 搜索、番剧/排行榜（PGC）、动态、个人中心、消息
- 直播页与直播弹幕
- 扫码登录与登录态管理
- 浅色/深色主题跟随系统

## 目录结构

```
src/
  api/        bpi-rs 调用与数据转换
  core/       存储、图片缓存、诊断、弹幕合并等
  playback/   Erika 播放器封装
  prefs/      设置项（含网络自适应等）
  ui/         WinUI 3 页面（首页/搜索/直播/登录/设置/排行/我的）
  window/     独立窗口（播放器、直播、专栏、UP 主、风控验证等）
packaging/    AppxManifest.xml、Assets、MSIX 打包脚本与一键安装 bat
docs/         设计文档、ADR、调研记录
msix/         本地打包输出（已被 .gitignore 忽略）
```

## 依赖的本地仓库

`Cargo.toml` 中的依赖仍使用本机绝对路径（项目停止开发后未改为 git 依赖）。这些依赖已同步到 GitHub 归档：

| 本地路径 | GitHub 仓库 | 分支 |
| --- | --- | --- |
| `D:/Projects/windows-rs` | <https://github.com/zcg/windows-rs> | `merge/upstream-20261205`（含 reactor 本地改造） |
| `D:/Projects/bpi-rs` | <https://github.com/zcg/bpi-rs> | `bili-rs-main`（对应本项目使用的本地版本） |
| `D:/Projects/Erika` | <https://github.com/zcg/Erika> | `main` |
| `D:/Projects/better_mimalloc_rs` | <https://github.com/zcg/better_mimalloc_rs> | `mimalloc-v3.5.0` |

> 如需重新构建，请将上述仓库 clone 到对应路径（或修改 `Cargo.toml` 中的 path 依赖）。Erika 的 libass 等 native 依赖需按 Erika 仓库说明预先构建。

## 构建与打包

```powershell
# 1. 构建 release（产物在 target/release）
cargo build --release

# 2. 使用现有证书重新打包并签名（输出到 msix/）
pwsh packaging/package-msix.ps1 -SkipCert -SourceDir target/release
```

打包脚本会：

- 将 `target/release` 下的 exe、自包含运行时 DLL/PRI 与 `zh-CN`/`en-us` 语言资源暂存；
- 保留 Windows App SDK 自带的 `resources.pri`（`--skip-pri`），并校验其哈希未被覆盖；
- 校验包内清单没有 `PackageDependency`（确认自包含）；
- 生成并验证 Authenticode 签名的 `bili-rs.msix`。

## 安装说明（最终版 v1.0.2）

Release 附件中包含 `bili-rs.msix`、`bili-rs.cer`、`install-bili-rs.bat` 以及打包好的 zip。

1. 以管理员身份导入证书 `bili-rs.cer` 到「本地计算机 → 受信任人」（或直接运行 `install-bili-rs.bat`，脚本会自动提权并完成导入与安装）。
2. 双击 `bili-rs.msix` 安装，安装后从开始菜单启动 **Bili-rs**。

签名证书信息：

- Subject：`CN=BiliRs`
- Thumbprint：`94E00F920657BE73181A71AC9A6EED8EA0BF8809`
- 有效期：2026-09-27 → 2029-09-26

## 声明

本项目仅用于个人学习与技术研究，所有视频、弹幕、字幕等内容版权归原作者及哔哩哔哩所有。项目已停止维护，请勿用于商业用途。
