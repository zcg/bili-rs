# bili-rs UI 层调查报告

> 项目：`D:\Projects\bili-rs`（B 站 Windows 桌面客户端，UI 基于 `windows-reactor` 声明式 WinUI 3，库位于 `D:/Projects/windows-rs/crates/libs/reactor`）
> 范围：`src/ui/*`、`src/app.rs`、`src/live_window.rs`、`src/up_window.rs`、`src/main.rs`
> 方法：通读全部目标文件，逐条核对行号；两个后台子代理交叉复核（结论一致）。

---

## 0. 核心结论（TL;DR）

- **架构 = 「一个巨大的 app.rs 状态编排壳 + 多个纯渲染的页面函数」**。所有 `cx.use_*` hooks 强制集中在 `app.rs` 的单一 `app()` 函数里（reactor 全局 hook 序列按调用顺序编号的约束，路由切换不能改变槽位），页面文件一律"无 hooks、纯渲染、状态全经参数与回调传入/传出"。
- 风格统一、注释极详尽、性能考量到位（虚拟化、Callback 缓存、后台线程化、`catch_unwind` 防 FFI 崩溃）。但**重复代码严重**：竖版视频卡片在 4 处各自复制，颜色常量在 9 个文件各重复定义，虚拟化网格算法在首页/直播两处整块复制。
- **没有浅色主题**，只有固定深色 + 可切换的亚克力背景材质；文档声称的"双主题 token"与代码实际不符。

---

## 1. 用 windows-reactor 如何构建页面 / 组件化程度

### 1.1 架构模式（最核心的发现）

- 应用根是 `src/app.rs` 的 `pub fn app(cx: &mut RenderCx) -> Element`（`app.rs:117`）。这是一个**巨型状态编排函数**：
  - `cx.use_state` / `use_ref` / `use_mutation` / `use_resource` 全部固定在函数头部声明（`app.rs:121–317`，约 200 行 hooks）；
  - 随后是一连串 `fire:` 闭包驱动网络（`app.rs:326–872`）：首页统一 fire 通道（`fire_feed` app.rs:326）、直播 fire 通道（`fire_live` app.rs:438）、搜索请求（app.rs:611）、我的页各子视图拉取（app.rs:710）、CDN 测速（app.rs:811）等；
  - 最后 `match route`（`app.rs:900`）选渲染哪个页面组件，套进 `NavigationView`（`app.rs:1451`）。
- **「固定 hook 序列」约束**：`app.rs:257–260` 注释明确——"任何页面组件内部都不得再调用 `cx.use_*`；hooks 必须全部在此声明，否则切路由时槽位类型错配 → reactor panic"。因此每个页面组件内部禁调 `use_*`（`ui/*.rs` 各文件头都有"纯渲染函数、无任何 hooks"的说明），所有 hook 态（首页/搜索 hover、搜索 keyword、登录 open、背景材质…）全在 app.rs 声明，再作为参数传给页面函数。
- 页面组件形如 `fn(&[数据], 一堆回调...) -> Element`，例：
  - `home_ui` 签名 `(cols, cover_height, items, break_at, ..., handlers, ...)`（`home.rs:84`，28 参数，`#[allow(clippy::too_many_arguments)]`）；
  - `search_ui`（`search.rs:61`）、`live_list_ui`（`live.rs:75`）、`me_ui`（`me.rs:65`）、`settings_ui`（`settings.rs:58`）。
- **渲染结果 = 单个 `grid(...).with_key("page:xxx")`**（`app.rs:1019/1186/1295/1379/1428`）。导航条 5 项：首页/搜索/直播/我的/设置（`app.rs:1432–1440`）。

### 1.2 组件化程度评估

✅ **页面内有私有子组件**（按页）：

| 页面 | 私有子组件 | 位置 |
|---|---|---|
| 首页 | `feed_card`·`break_marker`·`virtual_masonry`·`spacer` | home.rs:533 / 485 / 403 / 390 |
| 搜索 | `category_row`·`video_cards_grid`·`search_video_card`·`history_chip`·`hot_board`·`pager_bar` | search.rs:699 / 544 / 595 / 1116 / 1172 / 271 |
| 直播页 | `live_card`·`live_tab_bar`·`live_tab_button`·`virtual_live_grid` | live.rs:364 / 150 / 173 / 291 |
| 我的 | `video_card`·`card_page`·`sub_page`·`feature_card`·`folder_row` | me.rs:574 / 491 / 443 / 392 / 737 |
| 设置 | `decode_option_row`·`backdrop_option_row` | settings.rs:182 / 201 |
| UP 窗口 | `up_video_card` | up_window.rs:342 |
| 直播窗口 | 无独立卡片（弹幕行内联 live_window.rs:997） | — |

⚠️ **没有跨文件的公共组件库**，以下高度重复：
- 竖版视频卡片**4 处各自手写**：`feed_card`(home.rs:533)、`search_video_card`(search.rs:595)、`video_card`(me.rs:574)、`up_video_card`(up_window.rs:342)——封面灰度占位 + 时长角标 + 标题(2行截断) + UP名 + 元信息，结构几乎一致。
- 颜色常量 **9 个文件各重复定义**完全相同：`BILI_PINK`/`TEXT_PRIMARY`/`TEXT_SECONDARY`/`CARD_BG`/`CARD_BORDER`（home.rs:17–49、search.rs:16–55、live.rs:20–52、me.rs:15–47、settings.rs:17–55、login.rs:18–50、live_window.rs:21–56、up_window.rs:13–42、player_window.rs）。
- 虚拟化网格算法 `MasonryLayout`/`visible_range`/`spacer`/`build_*_layout` 在首页（home.rs:329–395）与直播（live.rs:225–286）**整块复制**（直播等高卡片注释承认"与首页 virtual_masonry 完全一致/同构"）。

---

## 2. 每个页面/窗口的功能清单

| 页面/窗口 | 文件 | 功能清单 | 关键行号 |
|---|---|---|---|
| **首页**（瀑布流） | `src/ui/home.rs` | 瀑布流（Masonry）虚拟化网格；"上次看到这里"刷新分隔卡；下拉刷新（RefreshContainer+滚轮贴顶）；无限滚动触底分页；悬浮"正在刷新"浮窗；卡片 hover 变粉+播放浮层；点击开播放窗口；首屏/失败态 | home.rs:84 主函数；`virtual_masonry` 403；`break_marker` 485；刷新 296/207；触底 240；浮窗 254；卡片 533 |
| **搜索** | `src/ui/search.rs` | 非受控 AutoSuggestBox 输入（防打断 IME）；6 分类 tab（视频/番剧/影视/直播/用户/专栏）；视频结果=4 列卡片网格 / 其余=横版行；空关键词搜索首页（最近搜索 chips+热搜榜）；分页栏（页码窗口±2+省略号）；滚动触底追加；视频/直播可点击 | search.rs:61 主函数；输入 391–403；tab 453；卡片网格 544；行 699；搜索首页 1009；历史 chips 1045；热搜榜 1172；分页栏 271 |
| **登录** | `src/ui/login.rs` | overlay 遮罩弹窗；扫码登录状态机 Phase(Generating→Show→Scanned→Success/Expired/Error)+QR use_mutation+2s 轮询+过期手动刷新；短信登录（发码/登录/验证码，非受控输入）；成功经 on_logged_in 回调+自动关窗 | login.rs:88 主函数；Phase 53；QR 104–174；轮询 timer 188；短信 203–271；弹窗 419–486 |
| **我的**（个人中心） | `src/ui/me.rs` | 未登录引导；概览 Views：头像+身份+退出登录+3 功能卡(历史/收藏/稍后再看)+设置入口；子视图枚举 MeView(Overview/History/Favorites/FavDetail/ToView)；历史列表(游标分页+加载更多+进度条)；收藏夹列表/收藏夹内视频；稍后再看 | me.rs:65 主函数；MeView 51；概览 307；功能卡 392；我的卡片 574；子页 443；卡片网格 491 |
| **直播**（页） | `src/ui/live.rs` | 顶部父分区 tab 栏（推荐+分区）+ 虚拟化直播网格（16:9 在线角标+分区tag+标题/UP名）；点击卡片开直播弹窗；卡片等高→最短列分配=轮转 | live.rs:75 主函数；tab 栏 150；网格 291；卡片 364 |
| **设置** | `src/ui/settings.rs` | CDN 列表+选中+测速；解码模式(硬件/软件)；背景材质 4 选(Mica/MicaAlt/Acrylic/无) | settings.rs:58 主函数；CDN 70/157；解码 116；材质 132 |
| **直播窗口** | `src/live_window.rs` | 独立 ReactorWindow(专用 UI 线程)；直播间详情拉取(标题/主播/流地址)；Player(Erika)+SwapChainPanel 播放；实时弹幕(后台 WS+250ms drain)+历史弹幕合并+发送弹幕(需登录)；断流检测(500ms 轮询)+自动重连(最多3次)+手动重连；播放/暂停/音量滑杆；弹幕面板透明度滑杆(持久化)；弹幕面板显隐；自定义标题栏 | live_window.rs:249 根组件；弹幕流 301–362；详情 397–445；发送 449–486；open 490–544；断流/重连 601–666；overlay 897–983；弹幕面板 988–1051；控制条 1058 |
| **UP 空间窗口** | `src/up_window.rs` | 独立 ReactorWindow；UP 主信息(头像/昵称/Lv/签名)+投稿视频卡片网格(随窗口宽自适应列数)+"加载更多"分页+点击开播放窗口 | up_window.rs:84 根组件；初始加载 103–139；加载更多 142–176；头部 193–256；卡片网格 258–333；卡片 342 |

---

## 3. 页面间导航与数据传递方式

### 3.1 导航

- **主窗口**：`NavigationView` + 枚举 `Route { Home, Search(String), Live, Me, Settings }`（`app.rs:101`）。`on_selection_changed` 回调写 `route.1`（setter）（`app.rs:1453–1474`）。Search 携带 keyword；"我的"进入时重置回概览（app.rs:1466）。
- **详情/播放不进主窗口路由**——视频播放、直播、UP 空间全部走**独立 `ReactorWindow`**（`App` vs `ReactorWindow`，见 main.rs:108 / live_window.rs:224 / up_window.rs:59）：
  - 视频：`player_window::open_player_window(bvid)`（app.rs:957、up_window.rs:427）
  - 直播：`crate::live_window::open_live_window(room_id)`（app.rs:1133、1221）
  - UP：`crate::up_window::open_up_window(mid)`
  - 单窗口约束：用 UI 线程 `thread_local` 存 `WindowHandle`（`!Send`），开新窗先 `close()` 旧窗（live_window.rs:208–246、up_window.rs:44–81）。

### 3.2 数据传递

两种模式：

1. **主窗口内页面之间**：全部经 app.rs 单一持有的 hook 状态 + 回调参数下传/上报。
   - 数据用 `Arc<Mutex<...>>` 共享（fire 后台闭包要求 `Send`，如 `feed` app.rs:168、`search_items` app.rs:205）。
   - 触发器用 `use_mutation` 的 `fire`（`feed_trigger` app.rs:180 等）。
   - 回调链示例：登录成功 `login_dialog(... on_logged_in)` → 回调内 `set_logged.call(true)`（app.rs:1556-1558）；`me_acct` 用 `use_resource` 自动随 logged_in 重拉（app.rs:276）。

2. **主窗口 → 独立窗口**：仅传 id（构造实参 bvid/room_id/mid），窗口内自行 `use_mutation` 拉数据。**主窗口与独立窗口之间无共享状态、无回传**（例：直播窗口自己查 `is_logged_in()` 决定能否发弹幕，live_window.rs:797）。

3. **跨启动持久化**：静态单例 + 写盘到 `%TEMP%/bili-rs/*.json` —— 搜索历史（app.rs:1596–1649）、CDN/解码/背景(backdrop)（cdn.rs:86–111）、弹幕透明度(danmaku_alpha.json)（live_window.rs:168–196）。

---

## 4. 主题（浅色/深色）适配

- **没有浅色主题**，是**写死的"深色亚克力"单主题**。
  - 文字色 `TEXT_PRIMARY = #EFEFF3`（浅色，假设深底）、`TEXT_SECONDARY = #A2A7B0`；卡片背景 `CARD_BG` alpha=0 全透明透出亚克力；描边 `CARD_BORDER` 半透明白（home.rs:24–49 等，9 处相同定义）。
- **能切换的只有"背景材质"（backdrop），不是明暗主题**：
  - 设置页 4 选 Mica/MicaAlt/Acrylic/无（settings.rs:132–149）；
  - 经 `windows_reactor::set_backdrop`（app.rs:1408）+ 持久化 `cdn::select_backdrop`（cdn.rs:108）；
  - 应用启动 main.rs:107–127，及各独立窗口（live_window.rs:223–238、up_window.rs:58–73、player_window.rs:136–152）都读取持久化材质恢复。
- **结论：主题 = 固定深色 + 可换亚克力材质**。无 `RequestedTheme` / `ThemeResource` / Theme 切换逻辑，UI 层不考虑浅色适配。
- ⚠️ **文档与代码偏差**：`docs/`（ui-blueprint.md / CONTEXT.md）声称"双主题完整适配 / ThemeResource token"为设计意图，但实际代码硬编码深色常量，无任何主题切换——此为文档后置或代码欠账。

---

## 5. 代码质量

### 5.1 巨型/重复问题

| 问题 | 证据 |
|---|---|
| **单函数过重** | `app.rs` 达 1649 行，`app()` 单函数含 ~200 行 hooks + 6 个 fire 闭包 + 巨型 match。所有页面的数据逻辑集中于此，不内聚在各自页面，可维护性差。 |
| **卡片 4 处重复** | `feed_card`(home.rs:533)、`search_video_card`(search.rs:595)、`video_card`(me.rs:574)、`up_video_card`(up_window.rs:342) |
| **颜色常量 9 处重复** | 见 1.2 |
| **虚拟化算法 2 处复制** | 首页 home.rs:329–395 / 直播 live.rs:225–286 |
| **too_many_arguments 泛滥** | home.rs:83、live.rs:74、me.rs:64、settings.rs:57、search.rs:60、login.rs:87 等多处 |

### 5.2 硬编码样式

- 所有颜色/尺寸散落常量或内联 `Color { a, r, g, b }`：
  - 大量内联实例如 home.rs:201（透明内容底）、home.rs:272（浮窗底）、feed_card 内联 #1F1F24 灰底占位（home.rs:557）、#FB7299 粉等。
  - 封面比例 16:10（首页）、16:9（直播）、列宽 256/260/300、spacing 12/16 各页硬编码。
- 无集中 theme / design-token 模块。

### 5.3 状态更新模式一致性

✅ **主窗口内高度一致**：`use_state`（引用/UI 态）+ `Arc<Mutex>`（后台共享数据）+ `use_mutation().fire`（后台线程做网络，结果回 UI 重渲染）+ `use_effect(deps, ...)`（副作用/数据拉取）。全 app.rs 统一。
✅ **独立窗口同一套模式**（up_window.rs:91–176、live_window.rs:249–680）；因窗口内组件可自持 hooks（无多页切换槽位约束），各自拥有一套 `use_ref`+`use_mutation`。
✅ 常见良好实践：
- 非受控输入（搜索 / 弹幕发送）写全局 pending cell，`on_text_changed` 用 `thread_local` 稳定 `Callback`（防 reconcile 反复 detach/attach 打断 IME/TSF 组合，search.rs:391–403、live_window.rs:142–147）；
- 回调按 key（bvid / room_id）缓存稳定 `Callback` → `Callback` PartialEq 为 Arc::ptr_eq → `can_skip_update` 命中、滚动/拖拽跳过 diff（home.rs:946、live.rs:1211）；
- 内存上限截断（`FEED_PAGE_CAP=90` app.rs:31、SEARCH_CAP search.rs:685）；
- 请求序号丢弃过期响应（SEARCH_REQ_SEQ search.rs:633/673）；
- 后台线程 `std::panic::catch_unwind`（防跨 FFI panic 以 stowed exception 崩进程，search.rs:640）。
⚠️ 小瑕疵：`player_window.rs` 与 `live_window.rs` 各写一套播放/断流/重连逻辑；`live.rs` 未抽公共"等高卡+虚拟化"（直接从 home 复制）。

### 5.4 综合评价

模式统一、注释极详尽（几乎每处中文说明 + 事故背景，如 IME 崩溃 88000fa8、Grid 子元素默认叠 (0,0)、ReactorW 标题栏叠加层等）、性能意识强。主要技术债在**重复代码（卡片/颜色/虚拟化）与 app.rs 单函数过重**；重构方向 = 抽公共组件库 + 把各页数据逻辑从 app.rs 下沉（或采用多窗口/每页独立 RenderCx，突破 hook 固定序列限制）。

---

*代码规模统计（实际行数）：home.rs 676 / search.rs 1239 / login.rs 512 / me.rs 786 / live.rs 464 / settings.rs 218 / mod.rs 9 / live_window.rs 1161 / up_window.rs 432 / app.rs 1649 / main.rs 129。*
