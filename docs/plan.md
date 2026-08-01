# Bili-rs 实施计划

> 范围：MVP 核心闭环（首页推荐流 → 视频详情 → 播放器含弹幕 → 搜索 → 登录）。
> 架构：三层（UI = windows-reactor / Service = bpi-rs 封装 / Player = Erika 封装），见 ADR-0001~0004。
> UI 以 `docs/ui-blueprint.md` 为准（待评论定稿）。

## 里程碑

### M0 —— 骨架与风险验证（最高优先级）

1. **Workspace 初始化**：`bili-rs` 单 crate + 本地依赖接线（`D:\Projects\windows-rs` path 依赖、`D:\Projects\bpi-rs` path 依赖、`D:\Projects\Erika` git/path 依赖）。
2. **Erika 构建验证**：按 `Erika/docs/building.zh.md` 用 xtask 预构建 FFmpeg 等原生依赖，确认 `cargo build` 通过。
3. **⚠️ 播放器 surface 嵌入验证（ADR-0003 风险趟平）**：最小窗口 + SwapChainPanel + Erika 渲染首帧。不通过则启用备选（DXGI 共享表面）。
4. **应用外壳**：NavigationView 骨架 + 双主题 ThemeResource 接入 + header（logo/搜索框/头像）。
5. **验收**：能显示窗口、切主题无事故、播放器占位区渲染 Erika 测试图样。

### M1 —— 首页推荐流

1. Service 层 `VideoService`（bpi-rs `homepage_recommendations` 分页封装）+ 领域模型映射。
2. 双列瀑布流（ItemsRepeater）+ 滚动分页加载 + 骨架屏。
3. 图片 LRU 缓存（磁盘 + 内存两级）。
4. 卡片交互全套（hover 上浮、时长角标、播放按钮浮层、右键菜单）。
5. **验收**：滚到底连续加载不卡顿，图片二次进入秒开。

### M2 —— 视频详情与播放器（核心）

1. Player 层封装：Erika presenter 生命周期（create → attach → open → play → render_tick/poll_event 循环）、事件桥（进度/缓冲/状态 → reducer）。
2. 详情页布局：播放器区（SwapChainPanel）+ 相关视频栏 + 标题/UP主/操作栏/简介。
3. 播放器控制栏全套：进度条 seek、音量、倍速、弹幕开关、全屏、快捷键。
4. 分P 切换、播放结束相关推荐横幅。
5. 弹幕验证（Erika 内置，XML/JSON 拉取 bpi-rs danmaku 模块）。
6. **验收**：从首页点卡片 → 详情自动播放 → 控制栏全功能 → 全屏 → 返回列表，全程无崩溃无卡顿。

### M3 —— 搜索与登录

1. 搜索页（单列结果 + 关键字高亮 + 分页）。
2. 登录 Service（bpi-rs qr_generate/qr_poll/cookie_refresh）+ 登录对话框（二维码轮询状态机）。
3. cookie 持久化（JSON）+ 自动续期 + 游客/登录态切换。
4. "我的"页（个人信息卡 + 功能占位卡片 + 退出登录）+ header 头像导航联动。
5. **验收**：游客全程可用；扫码登录后重启免登录；登录解锁接口正常。

### M4 —— 打磨与发布

1. 评论区楼中楼（一级 + 折叠二级 + 分页 + 长评折叠）。
2. 空状态/错误重试/加载态全页面补齐。
3. 动画细节（页面过渡、hover、控制栏浮现）、快捷键全局接入。
4. 性能检查：滚动帧率、内存、图片缓存命中率。
5. MSIX 打包（自签名）与分发说明。
6. **验收**：对照 ui-blueprint.md 逐页逐交互过一遍验收清单。

## 依赖关系

```
M0 → M1 ─→ M2 ─→ M3 ─→ M4
  └──────→ M3（登录不依赖首页）
```

- M2 只依赖 M0（播放器验证）与 M1 的图片缓存（封面/头像），不依赖瀑布流完成。
- M3 搜索与登录相互独立，可并行。

## 风险登记

| 风险 | 等级 | 缓解 |
|---|---|---|
| SwapChainPanel 嵌入 Erika surface 不通 | 🔴 高 | M0 第一天验证；备选 DXGI 共享表面；再备选独立 HWND 全屏桥 |
| Erika 原生依赖构建失败/耗时 | 🟡 中 | M0 按官方 building 指南执行，一次构建缓存 |
| bpi-rs play_url 签名/风控（WBI） | 🟡 中 | bpi-rs 已封装 sign；M2 早期验证真实播放地址获取 |
| reactor 对某控件支持缺口 | 🟡 中 | 查 `$WINDOWS_RS_ROOT/docs/crates/reactor.md` 与 samples；缺口用原生 COM 层补 |
| 弹幕高密度性能 | 🟢 低 | Erika GPU glyph atlas 渲染，密度/透明度可调 |
