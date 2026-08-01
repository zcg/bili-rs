# Bili-rs

B站（bilibili.com）Windows 桌面客户端，Rust 实现。UI 为 WinUI 3 Fluent 风格（windows-reactor 声明式），API 数据来自 bpi-rs，播放由 Erika 内核驱动。第一版为 MVP 核心闭环：首页推荐流 → 视频详情 → 播放器（含弹幕）→ 搜索 → 登录。

## 语言

**推荐流 (Feed)**:
首页无限滚动的视频卡片列表，双列瀑布流布局，数据来自 bpi-rs `homepage_recommendations`，滚动到底自动加载下一页。
_Avoid_: 首页列表、推荐

**视频详情 (Video Detail)**:
点击卡片后进入的页面，承载播放器、视频信息（标题/UP主/操作栏/简介）、评论区与相关视频栏。
_Avoid_: 详情页（表述可用，术语以"视频详情"为准）

**播放器 (Player)**:
由 Erika 内核驱动的原生播放区域。视频画面由 Erika 直接渲染，控制 UI（进度条/控制栏/倍速/弹幕开关）由 WinUI 原生控件叠加。全屏是播放器的一种状态，不是独立窗口。
_Avoid_: 播放窗口、播放器组件

**播放 surface**:
Erika 渲染的目标表面。宿主（本应用）提供一个由 SwapChainPanel 承载的渲染表面，Erika 经 wgpu/DXGI 写入。
_Avoid_: 渲染窗口、画布

**弹幕 (Danmaku)**:
视频画面上滚动的实时评论，Erika 内置 XML/JSON 解析与 GPU 渲染，宿主只控制开关与密度。
_Avoid_: 滚动评论

**楼中楼 (Threaded Comments)**:
评论区结构：一级评论列表 + 可展开的二级回复（"共 N 条回复"），分页/按热度加载。
_Avoid_: 嵌套评论

**登录态 (Session)**:
用户的认证状态，以 Cookie 承载。扫码登录获得（qr_generate → qr_poll），可自动续期（cookie_refresh）。游客态是登录态为空的正常使用状态。
_Avoid_: 账号、账号登录

**分P (Video Pages)**:
一个视频（BV）下的多个分段（part），详情页播放器内含选集控件，数据来自 bpi-rs `page_list`。

**相关视频 (Related Videos)**:
视频详情右侧栏的推荐列表，点击无缝切换当前播放，数据来自 bpi-rs `related_videos`。
_Avoid_: 侧栏推荐

**全屏模式 (Fullscreen)**:
播放器铺满屏幕的状态，surface 尺寸变化，控制栏与弹幕保留，Esc/F 退出。

## 规则

- **原生优先**：播放器观感与操控必须原生（Erika 渲染 + WinUI 控件），不做任何网页/壳子式播放。
- **主题跟随系统**：浅色/深色双主题完整适配，不做单主题。
- **游客可用的默认**：所有页面在游客态下可浏览，登录只解锁受限能力。
