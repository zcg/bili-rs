# bili-rs 项目全面调查报告

> 调查方式：6 个子代理并行调查（架构外壳 / 播放器内核 / 服务层 / UI 层 / 打包构建 / git 与代码质量），全部结论均引用具体文件与行号。
> 工作目录：`D:\Projects\bili-rs`　调查时间：本会话

---

## 一、项目概况

**bili-rs** 是一个 **B 站（bilibili.com）Windows 桌面客户端**，Rust 实现（edition 2024），单 crate 二进制。

- **UI**：WinUI 3 Fluent 风格，用 `windows-reactor` 声明式 UI（函数 + hooks，类似 React）
- **数据**：B 站 API 封装来自本地 path 依赖 `bpi-rs`
- **播放**：Erika 播放内核（wgpu/DXGI 渲染，含 libass 弹幕字幕渲染）
- **规模**：src 下 26 个 .rs 文件，共 **17,335 行**；git 33 个提交，单作者 zcg，45 个跟踪文件

### 依赖架构（全部为本地 path 依赖，绑定开发者机器）

| 依赖 | 路径 | 角色 |
|---|---|---|
| windows-reactor / windows / windows-core / windows-threading | `D:\Projects\windows-rs\...` | WinUI3 声明式 UI + WinRT 底层 |
| windows-reactor-setup（build-dep） | `D:\Projects\windows-rs\...` | 编译期下载并自包含注入 WindowsAppSDK 2.3.1 运行时 |
| bpi-rs | `D:\Projects\bpi-rs` | Bilibili API 封装 |
| erika（feature: libass） | `D:\Projects\Erika\crates\erika` | 播放内核（需 xtask 预构建 FFmpeg 等 native 库） |

## 二、总体架构

```
┌──────────────────────── UI 层（windows-reactor 声明式）───────────────────────┐
│ 主窗口 app.rs:app::app（1,649 行）NavigationView 5 页路由（首页/搜索/直播/我的/设置）│
│ 独立窗口（各占 ReactorWindow + 独立 UI 线程）                                  │
│   ├─ player_window.rs（视频播放，5,874 行/257KB ★God Object）                  │
│   ├─ live_window.rs（直播，1,161 行）                                          │
│   └─ up_window.rs（UP 主空间，432 行，未提交的新功能）                          │
├──────────────────────── 服务层 service/（自身建 tokio runtime，block_on 同步化）──┤
│   Service 单例(OnceLock) → auth/video/comment/fav/live/up + model.rs DTO       │
├──────────────────────── bpi-rs（B站API）/ Erika（播放内核）──────────────────────┤
│ 支撑：img_cache（图片缓存）/ cdn（CDN测速）/ qr（二维码）/ danmaku/subtitle 样式  │
│ 跨线程：Arc<Mutex> + std::thread::spawn + mutation fire                        │
└─────────────────────────────────────────────────────────────────────────────────┘
```

**启动流程**（main.rs:75）：日志/panic hook 落盘 → Erika 环境变量 → `Service::init()`（注入持久化 cookie/access_token/buvid）→ 图片缓存初始化 → 背景材质恢复 → 创建主窗口。

**多窗口模型**：主窗口承载 5 页路由；播放/直播/UP 空间全部走独立 ReactorWindow（thread_local 句柄做单窗口约束），主窗口与独立窗口之间**仅传 id、无共享状态**。

## 三、各层调查结果

### 1. 应用外壳（app.rs / main.rs / model.rs）

- 所有 hooks 集中在 `app::app` 单函数头部（约 200 行 hooks + 6 个 fire 闭包），**页面组件禁止调 cx.use_\***（app.rs:257-260 明令）
- model.rs 为 `From<bpi_rs>` 映射的 DTO，但混装了格式化工具函数（fmt_*，model.rs:334-440）
- **无详情路由**：点卡片直接开独立播放窗口（app.rs:958）

### 2. 播放器内核（player_window.rs 5,874 行 + player/mod.rs 528 行）

- Erika 经 `SwapChainPanel` 嵌入：`on_mounted` 取 `ISwapChainPanelNative*` → `attach_panel` → wgpu surface（player_window.rs:2876-2922）
- **渲染循环绑 UI 线程**（XAML 合成线程亲和），`tick()` 每 UI 帧调用；网络 IO 靠后台线程 + 4s 超时 + HEAD 预探测
- 播放流程：详情加载（view 先行 + 4 接口并发）→ probe 预探测 → open effect 构造 DASH 双流/MP4 候选源 → 500ms 轮询同步 PlayState（兼做 self-heal 换源、进度上报、样式兜底）
- 弹幕：XML 全量解析成 Erika DanmakuTimeline（后台线程），渲染在 Erika 内部；自发言弹幕走 Manual 轨乐观回显
- 控制功能齐全：进度条（拖拽双保险防误判）、倍速 6 档、全屏、分P 选集、相关视频、画质（会员档置灰）、字幕 VTT、快捷键、进度持久化、流诊断浮窗

### 3. 服务层（service/ + cdn/img_cache/qr）

- `Service::block_on` 每次调用**新建 current-thread tokio runtime**（~50µs 开销），规避共享 runtime 并发 panic
- 错误处理：`Result<T, String>` 全展平为字符串（bpi-rs 的丰富错误枚举在边界丢失结构）；仅 `friendly_play_error` 做语义分级（登录→大会员→风控→权限→网络）
- 登录：**TV 端扫码登录**（返回 access_token，APP 写接口必需）+ 短信登录；cookie 明文存 `%TEMP%\bili-rs\`
- 服务能力清单（详见 `service-layer.md`）：推荐流、6 类搜索、详情并发拉取、DASH/MP4 拉流降档重试、CDN 应用/测速、弹幕/字幕、点赞投币收藏关注、评论楼中楼、收藏夹/云历史/稍后再看、直播（推荐/分区/详情/实时弹幕 WS 自动重连）、UP 空间
- 图片缓存：FNV-1a 哈希键 + 服务端 `@480w_270h_1c.webp` 降采样 + 两级内存缓存 + 6 并发下载，**无 LRU，7 天过期清理**
- ⚠️ **无 cookie 自动刷新机制**，过期只能重新登录

### 4. UI 层（ui/ + live_window + up_window）

- 模式统一：`use_state`（UI 态）+ `Arc<Mutex>`（后台数据）+ `use_mutation().fire`（网络）+ `use_effect`（副作用）
- 页面内私有子组件有，但**无跨文件公共组件库**：竖版视频卡片在 4 处各自手写（home.rs/me.rs/search.rs/up_window.rs），颜色常量在 9 个文件各重复一份，虚拟化网格算法在首页与直播复制两份
- **主题是写死的深色亚克力单主题**，无明暗切换（文档声称"双主题完整适配"，与代码不符）；可切换的只有背景材质（Mica/Acrylic/无）
- 登录二维码过期后需**手动点刷新**，无倒计时自动刷新

### 5. 打包与发布

- build.rs：`as_self_contained()` 编译期下载 WindowsAppSDK 2.3.1 运行时自包含部署（免预装）+ embed-resource 嵌入 B 站图标 + `/ignore:4217` 抑制 LNK4217
- **两份 AppxManifest.xml**：根目录一份是草稿（身份 BiliRs、指向 debug 目录），`msix/layout/` 里才是真清单（身份 BiliRs.Client、runFullTrust、CN=Bili-Rs 与自签证书匹配）
- 发布产物：`bili-rs.msix`（43MB 自签名侧载）+ `bili-rs-setup.exe`（27MB NSIS 免签名胖包，当前主推分发路径）
- **无任何打包自动化脚本**（无 .ps1/.bat），手工 makeappx/signtool/makensis
- ⚠️ `bili-rs-err.log` 显示**打包的 FFmpeg 未启用 HTTPS/DTLS 协议**（Erika xtask 构建时未开 openssl），播放网络流有隐患
- 可移植性弱：path 依赖与 `.cargo/config.toml` 的 LLVM 路径全硬编码 `D:\Projects\` / `D:\Applications\`，无 CI

## 四、Git 历史与未提交改动

- 33 个提交，演进主线：MVP 闭环 → 评论区 → 封面缓存/瀑布流 → "我的"页/云历史 → 账号联动（点赞投币收藏关注弹幕评论短信登录）→ 直播窗口（HTTP-FLV + 实时弹幕）→ **系统性能治理期**（封面降采样、瀑布流上限、回调记忆化、probe 门禁修竞态）
- 风格：**大批次阶段存档**（末次提交 27 文件 +4695/-682），不便于回溯
- **工作树有未提交的完整 UP 主空间功能**：新增 `src/service/up.rs`（78 行）+ `src/up_window.rs`（432 行，独立窗口 + 投稿卡片网格），并接线 13 个文件（+1245/-383），处于待整合状态

## 五、文档体系

- `docs/plan.md`：M0~M4 里程碑 + 风险登记表，质量高但**已过期**（规划的 no-go：直播/UP 主页均已实现）
- `docs/ui-blueprint.md`：UI 唯一事实来源，详尽到像素与色板 token，标注已定稿
- `docs/adr/`：4 个 ADR 格式规范（0001 Erika 内核 / 0002 windows-reactor / 0003 SwapChainPanel 嵌入 / 0004 MVP no-go）
- 偏差点：ADR-0003 声称"SwapChainPanel 嵌入详情页已验证"，**实际实现拐回独立播放窗口**；文档声称双主题，代码只有深色

## 六、代码质量雷达

| 指标 | 数据 | 评价 |
|---|---|---|
| TODO/FIXME | **0 处** | 很干净 |
| `.unwrap()` | **261 处**（app.rs 103 / player_window.rs 83 / live_window 16…） | 多为 lock().unwrap()，panic 面局限但量大 |
| `.expect(` | 10 处 | 启动期不变量，语义合理 |
| `unsafe` 块 | **仅 5 处**（main.rs 3 / app.rs 2，纯 FFI） | 安全状态良好 |
| 超长文件 | player_window.rs **5,874 行**（占全仓 1/3） | ★ 最高风险 |
| 超长函数 | player_window 主函数 **~2,425 行**、player_area ~504、info_section ~466 | ★ 显著维护红灯 |
| lints | `unsafe_op_in_unsafe_fn = "allow"` | 轻微安检放松，影响有限 |

**主要问题清单（按严重度）**：
1. **God Object**：player_window.rs 5,874 行 + 2,425 行单函数，职责混合（播放+账号+评论+分享+收藏），函数参数爆炸被 `#[allow(clippy::too_many_arguments)]` 压制
2. **重复代码**：open 流程 resume/seek 段 5 处几乎整段复制；set_play 快照模式重复 4 遍；卡片/颜色/虚拟化网格多处复制
3. **渲染路径内存拷贝**：`detail.borrow().lock().unwrap().clone()` 每帧 clone 整个 VideoDetailModel/评论列表（player_window.rs:1942-1955）
4. **hooks 契约矛盾**：app.rs 明令页面不得调 cx.use_*，但 login_dialog 接收 cx 并调 20 处 hooks（ui/login.rs:88）
5. **服务层代价**：每网络调用自建 runtime（丢连接池复用）；错误全展平为 String 丢失结构
6. **调试残留**：perf/route 测量散布渲染热路径（app.rs:38-86），ERIKA_HTTP_TRACE 默认开启
7. **安全/隐私**：cookie 与 access_token 明文存 `%TEMP%`
8. **FFmpeg 缺 HTTPS 协议**（err.log 实证）

**亮点**：
- 注释文化极佳："踩过的坑+为何如此"式注释遍布关键分支（progress bar 循环播放根因、mcdn/backup 坑、跨线程约束等）
- 并发优化主动且有根因记录（detail 5 接口串行→并发）
- 播放 self-heal 换源链 + 流诊断浮窗 + 缓冲条，接近 mpv/网页播放器调试能力
- unsafe 极收敛（仅 5 处 FFI），安全边界清晰
- 性能意识强：虚拟化网格只看视口±1屏、Callback 记忆化、封面降采样、DIP→物理像素换算

## 七、建议（按优先级）

1. **拆分 player_window.rs**：按「播放会话 / 账号互动 / 评论区 / 弹幕字幕样式 / 侧栏」拆成独立模块
2. **抽取公共组件库**：视频卡片、颜色 token（design tokens）、虚拟化网格统一收口
3. **服务层错误结构化**：定义统一 Error 枚举替代 String 展平；补 cookie 自动刷新
4. **消减 lock().unwrap() panic 面**（261 处），关键路径改 expect 或错误传播
5. **打包自动化**：补 .ps1/xtask 脚本；根治 FFmpeg HTTPS（Erika xtask 开 openssl）；统一两份 AppxManifest
6. **提交未完成的 UP 主空间功能**；恢复小步提交习惯
7. **文档同步**：更新 plan.md 范围、ADR-0003 漂移、主题双色声明

---

## 附录：子代理报告文件

| 报告 | 路径 |
|---|---|
| 服务层与辅助模块 | `.investigation/service-layer.md` |
| UI 层 | `.investigation/ui-layer.md` |
| 架构外壳 | （见会话内完整报告） |
| 播放器内核 | （见会话内完整报告） |
| 打包构建 | （见会话内完整报告） |
| git/文档/质量 | （见会话内完整报告） |
