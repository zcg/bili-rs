# PiliPlus 播放页 UI 设计规格（面向 bili-rs 的照做说明书）

- 调查对象（上游）：`D:\Projects\PiliPlus`（Flutter/Dart，B 站第三方客户端）
- 对照对象（第三方 fork）：`D:\Projects\PiliNara`（同结构，含桌面端进度条增强）
- 目标读者：bili-rs（Rust + windows-reactor / WinUI 3 + Erika 内核）播放页控制条重做
- 证据约定：所有结论都带 `相对 D:\Projects\PiliPlus 的路径:行号`；引用 PiliNara 时路径带 `PiliNara/` 前缀
- 本文**只读调查**，未修改任何源码；所有行号可在本地逐行复核
- 写法约定：本文是**平台无关设计规格**，不复述 Dart 代码，只描述「控件顺序 / 尺寸 / 行为 / 状态 / 断点 / 交互」

---

## 0. TL;DR —— 十条最关键结论

| # | 结论 | 证据 |
|---|---|---|
| 1 | 底部控制条是**两簇布局**：左簇贴左（播放键 / 时间 / 上一集 / 下一集），右簇贴右（高能进度 / 超分 / 分段 / 选集 / 画面比例 / 翻译 / 字幕 / 倍速 / 画质 / 全屏），中间整段留空 | `lib/plugin/pl_player/view/view.dart:881-912` |
| 2 | **弹幕开关不在底部控制条上**，它和「发弹幕 / 弹幕设置」一起放在**顶部栏右侧**；底部条上跟弹幕相关的只有「高能进度条」开关 | `lib/pages/video/widgets/header_control.dart:1861-1925`、`lib/plugin/pl_player/view/view.dart:889-900` |
| 3 | 控制条超宽时**不裁切右簇，而是整体等比缩放**（自研 RenderObject 里做 Matrix4 缩放，含命中测试同步） | `lib/common/widgets/player_bar.dart:76-118` |
| 4 | 有**两条进度条**：抽屉里那条（跟着控制条一起出现，拇指带辉光）+ 贴播放器底边的**常驻细条**（拇指半径 2.5），后者由「进度条行为」四态枚举控制 | `lib/plugin/pl_player/widgets/bottom_control.dart:61-119`、`lib/plugin/pl_player/view/view.dart:1683-1727`、`lib/plugin/pl_player/models/bottom_progress_behavior.dart:3-8` |
| 5 | 自动隐藏时长 **3 秒**（开启「长时间显示控制条」后 **30 秒**）；桌面端由 `MouseRegion` 的 hover/exit 驱动，全屏且隐藏时**鼠标指针也一起隐藏** | `lib/plugin/pl_player/controller.dart:316-318,1135-1143`、`lib/plugin/pl_player/view/view.dart:1977-1989` |
| 6 | 明确的宽度断点只有两个：**`maxWidth >= 500`**（放开「画面比例 / 画质」两项）与 **宽高比 `>= 1.2`**（切横屏布局）；图标按钮宽度 **全屏横屏 42 / 其他 35** | `view.dart:888,894,898,402`、`lib/plugin/pl_player/models/fullscreen_mode.dart:1` |
| 7 | 面板统一走 `showVideoBottomSheet`：**竖屏=底部抽屉（宽 100% / 高 70%），横屏/宽屏=贴右边缘栏（宽 50% / 高 100%，最大宽 500~512）**，滑入方向随之一致（下→上 / 右→左） | `lib/utils/page_utils.dart:461-505`、`lib/pages/video/widgets/header_mixin.dart:23-39` |
| 8 | 弹幕开关的**真实链路只到渲染层**：`enableShowDanmaku`(RxBool) → 弹幕层 `AnimatedOpacity` 100ms 渐变到 0 + 位置回调提前 return；**完全不下发播放内核**，也不等于「不透明度 0」（不透明度是另一根独立滑杆） | `lib/pages/danmaku/view.dart:54-62,90-98,168-189`、`lib/pages/video/view.dart:1415-1435` |
| 9 | 详情页操作栏是**六等分图标+数字**（赞/踩/币/藏/稍后再看/分享），图标 18px、下方 11px 小字数字，长按点赞=**环形进度三连**（1.2s 正放 / 0.4s 倒放） | `lib/pages/video/introduction/ugc/view.dart:463-545`、`lib/pages/video/introduction/ugc/widgets/action_item.dart:43-111`、`lib/pages/video/introduction/ugc/widgets/triple_mixin.dart:67-117` |
| 10 | 分享是**居中对话框 + 列表项**（不是底部抽屉）；投币/收藏/下载/画质/字幕/弹幕设置才走底部抽屉 | `lib/pages/video/introduction/ugc/controller.dart:285-396`、`lib/utils/page_utils.dart:150-182` |

---

## 1. 底部播放控制条的完整结构

### 1.1 整体骨架（从下往上三层）

| 层 | 内容 | 关键参数 | 证据 |
|---|---|---|---|
| 外框 | 控制条总 Padding | 左右 10 / 上下 12（PiliNara 桌面端改为 上0/下12） | `lib/plugin/pl_player/widgets/bottom_control.dart:56-57`；`PiliNara/lib/plugin/pl_player/widgets/bottom_control.dart:62-63` |
| 进度条区（占一行） | `Padding(10,0,10,7)` → 仅在 `showControls=true` 时可见（`Offstage`） | 上距 0 / 左右 10 / 下距 7 | `bottom_control.dart:61-65` |
| 按钮行 | `buildBottomControl()` 返回的两簇行；**自己不占进度条空间**，与进度条同列上下排布 | 按钮高 30、图标 22/24 | `bottom_control.dart:120`、`view.dart:404-877` |

> **为什么更好**：进度条独占一行 + 按钮独占一行，两者互不争夺水平空间，所以按钮再多也**不会把进度条挤没**；相反 bili-rs 现在把进度条和一堆中文按钮塞同一行，窗口一窄进度条就第一个被牺牲。

### 1.2 从左到右的完整控件顺序

顺序由两个硬编码列表决定（无可配置项，两个项目都没有做「控制条自定义」）。

**左簇**（`view.dart:881-885`）

| 序 | 控件 | 呈现形式 | 备注 |
|---|---|---|---|
| 1 | 播放/暂停 | 纯图标（动画图标，播放↔暂停 200ms 过渡），42×34 命中区 | `widgets/play_pause_btn.dart:52-68` |
| 2 | 时间 | **纯文字、竖排两行**（上行当前时间白色、下行总时长灰 `0xFFD0D0D0`），等宽字体 10px、行高 1.4、表格数字 | `view/widgets.dart:378-501` |
| 3 | 上一集 | 图标 `skip_previous` 22px + 悬浮 tooltip「上一集」 | `view.dart:413-427` |
| 4 | 下一集 | 图标 `skip_next` 22px + tooltip「下一集」 | `view.dart:430-444` |

> 3/4 两项只在「非本地文件」或「有合集」时出现（`view.dart:884`）。

**右簇**（`view.dart:889-900`，顺序：高能进度 → 超分 → 分段 → 选集 → 画面比例 → 翻译 → 字幕 → 倍速 → 画质 → 全屏）

| 序 | 控件 | 呈现形式 | 出现条件 | 证据 |
|---|---|---|---|---|
| 1 | 高能进度条（dmChart） | 图标 `show_chart` 22px，关闭态用 `DisabledIcon` 灰显 | 在线视频且设置开启 | `view.dart:459-481` |
| 2 | 超分辨率 | **纯文字**（枚举 label，如 `Anime4K`）13px + 两侧 8px 内边距 | 仅番剧/`isAnim` | `view.dart:484-520` |
| 3 | 分段信息（viewPoints） | 图标（旋转 90° 的 view_headline），禁用态灰显；**长按=切换显隐，右键=切换显隐** | 在线且有分段 | `view.dart:523-550` |
| 4 | 选集 | 图标 `list` 22px + tooltip「选集」 | 有合集/分P/PGC | `view.dart:553-605` |
| 5 | 画面比例 | **纯文字**（当前比例描述）13px | 仅当 `全屏 ∥ 桌面PIP ∥ maxWidth>=500` | `view.dart:608-644`、`view.dart:894` |
| 6 | 翻译 | 图标 `translate` 18px | 有 AI 字幕语言列表 | `view.dart:646-689` |
| 7 | 字幕 | 图标 `closed_caption_off_outlined` / `_rounded`（开/关两态）22px | 有字幕轨 | `view.dart:692-749` |
| 8 | 倍速 | **纯文字** `1.25X` 13px + 两侧 8px 内边距 | 恒有 | `view.dart:752-784` |
| 9 | 画质 | **纯文字**（短描述，如 `1080P`）13px；菜单项为完整描述，不可选画质用 38% 白 `0x62FFFFFF` | 在线且 `全屏 ∥ PIP ∥ maxWidth>=500` | `view.dart:786-860`、`view.dart:898` |
| 10 | 全屏 | 图标 `fullscreen` / `fullscreen_exit` 24px；**右键=窗口内全屏** | 非桌面 PIP | `view.dart:863-876`、`view.dart:899` |

**关键判断（务必照做）**

- 底部条上「图标 vs 文字」的分工是清晰的：**可枚举的离散值用文字（倍速、画质、画面比例、超分）**，**动作/开关用图标**（播放、选集、字幕、全屏、图表、分段）。
- 底部条上**没有一个中文长文案**：中文只出现在 tooltip（悬浮提示）里（如 `tooltip:'上一集'` `view.dart:415`）。这是 bili-rs 现在最大的问题——把「上一集 / 下一集 / 全屏」这些字直接画在按钮上。

### 1.3 图标来源与尺寸

| 项 | 取值 | 证据 |
|---|---|---|
| 图标库 | Material Icons（`Icons.*`）+ Font Awesome（`FontAwesomeIcons.*`）+ 自研 `CustomIcons.*`（弹幕开关、弹幕设置、旋转图标等） | `view.dart:417,533,863`；`lib/pages/video/widgets/header_control.dart:1743,1899,1921` |
| 底部条图标尺寸 | 22（选集/上一集/下一集/字幕/分段/图表）、24（全屏）、18（翻译） | `view.dart:419,435,533,558,680,736-742,868,868` |
| 顶部栏图标尺寸 | 15（返回/主页）、19（置顶/听音频/投屏/片段/PIP/更多）、20（发弹幕/弹幕开关/弹幕设置） | `header_control.dart:1744,1762,1783,1806,1821,1849,1869,1898,1920,1945,1959` |
| 按钮命中区尺寸 | **宽 35（非全屏横屏 / 非全屏竖屏）/ 42（全屏横屏），高 30**；播放键独立 42×34 | `view.dart:402`、`view.dart:414,431,466,528,555,865`、`play_pause_btn.dart:52-54` |
| 按钮实现 | `SizedBox(宽,30)` + `GestureDetector(behavior: opaque)` + `Tooltip`；**无背景色、无边框、无 hover 底色** | `lib/plugin/pl_player/widgets/common_btn.dart:24-40` |
| 文字按钮的内边距 | 左右各 8 | `view.dart:511-517,635-641,775-782,851-857` |
| 右簇按钮间距 | 每个按钮自身 35/42 宽即含间距，**没有额外 spacing** | `player_bar.dart:55-91`（两簇只按各自宽度排布） |
| 两簇之间的间距 | 左簇贴左边缘、右簇贴右边缘，中间是任意留白（不是固定间距） | `player_bar.dart:75-80` |

> **为什么更好**：35~42 × 30 的命中区在桌面端偏小但可接受，因为它靠**贴边 + 无背景**换来极低的视觉重量；控制条整条几乎「隐入视频」，只在需要时露出来。bili-rs 那种带底色带文字的长条在窗口变窄时必然裁切。

### 1.4 进度条的两种形态与位置

| 形态 | 位置 | 尺寸 | 何时可见 | 证据 |
|---|---|---|---|---|
| A. 控制条内进度条 | 在控制条内部的独立一行（按钮行上方），左右各留 10 | 条高 3.5；拇指半径 7；**拇指辉光半径 25**；底色 `0x33FFFFFF`；缓冲色 = 主色 40% 透明 | 与控制条同生共死（`Offstage` 同步） | `bottom_control.dart:61-87` |
| B. 贴边常驻细条 | `bottom:-2.2`、左右贴满播放器（**在控制条之外，绝对定位到播放器底边**） | 条高 3.5；**拇指半径仅 2.5**（几乎看不见，不挡画面） | 由四态枚举决定（见下） | `view.dart:1683-1727` |

进度条行为四态（默认「始终展示」）：

| 枚举 | 中文 | 语义（隐藏条件） | 证据 |
|---|---|---|---|
| `alwaysShow` | 始终展示 | 控制条可见时隐藏这条细条（避免与 A 重复），控制条隐藏时常驻显示 | `view.dart:1692-1694`、`lib/utils/storage_pref.dart:210-212`（默认值） |
| `alwaysHide` | 始终隐藏 | 平时完全不渲染；只有**正在拖动进度**时才出现 | `view.dart:1695-1699` |
| `onlyShowFullScreen` | 仅全屏时展示 | 非全屏且非拖动时不显示 | `view.dart:1700-1703` |
| `onlyHideFullScreen` | 仅全屏时隐藏 | 全屏且非拖动时不显示 | `view.dart:1704-1707` |

**这是解决「窗口变小时进度条消失」的核心机制**：形态 B 是**不参与布局的绝对定位细条**，它永远不会被按钮挤掉；只要把默认值设为 `alwaysShow`，用户在任何窗口宽度下都至少能拖动进度。

### 1.5 自动隐藏：判定、时长、动画

| 项 | 规格 | 证据 |
|---|---|---|
| 隐藏延时 | 默认 **3 秒**；设置项「长时间显示控制条」开启后 **30 秒** | `lib/plugin/pl_player/controller.dart:316-318` |
| 计时起点 | 每次「显示控制条」时启动计时（`set controls(true)` → `hideTaskControls()`） | `controller.dart:1219-1225` |
| 隐藏推迟 | 正在拖动进度（`isSeeking`）或在**长按三连**（`tripling`）期间到点也不隐藏 | `controller.dart:1135-1143` |
| 播放即隐藏 | `play()` 内部直接 `controls = false`，控制条**不常驻** | `controller.dart:1103-1106` |
| 显示/隐藏动画 | 100ms；上/下栏各自从屏幕外滑入：下栏位移 = 自身高度 × 1.2，上栏位移 = −1×自身高度；同时叠一层从透明到 `0xBF000000` 的渐变遮罩 | `view.dart:263-266`、`lib/plugin/pl_player/widgets/app_bar_ani.dart:20-48`、`view.dart:52-53` |
| 桌面端显示触发 | `MouseRegion.onEnter / onHover` → 显示；`onExit` → 隐藏 | `view.dart:1983-1986` |
| 桌面端光标 | 全屏且控制条隐藏时 **鼠标指针也隐藏**（`SystemMouseCursors.none`） | `view.dart:1979-1982` |
| 点击切换 | 非鼠标设备单击视频空白处 = 切换控制条；**桌面鼠标单击 = 播放/暂停**（不切换控制条） | `view.dart:1146-1159` |
| 控制条显示时联动 | 字幕下边距临时抬到 70（避免字幕被控制条压住），隐藏时还原 | `view.dart:230-249` |
| 控制锁定 | 全屏可「锁定控制条」：锁定后控制条永久隐藏，需先解锁才能操作 | `view.dart:1780-1823`、`controller.dart:1322-1326` |

> **为什么更好**：隐藏规则只有「时间到」+「鼠标离开」两条，且被拖动/三连两个交互显式推迟；实现上是一个 `RxBool` 驱动整条栏的滑出。bili-rs 现在的问题是「谁在什么时候把控制条藏起来」没有单一真相源。

### 1.6 非全屏 / 全屏 / 窗口宽窄 三态差异

| 维度 | 非全屏（页面内嵌 / 窗口模式） | 全屏 | 桌面 PIP |
|---|---|---|---|
| 按钮宽 | 35 | 横屏 42 | 跟随非全屏 |
| 画面比例、画质两项 | **收起**（除非 `maxWidth>=500`） | 展示 | 展示 |
| 全屏按钮 | 展示 | 展示（图标换 `fullscreen_exit`） | **不展示** |
| 左侧锁定按钮 | 不展示 | 展示（可配开关），半透明圆角底 `0x45000000` 半径 8 | 展示 |
| 右侧截图按钮 | 不展示 | 展示（可配开关），半透明圆角底 `0x45000000` 半径 8；长按=保存动态 WebP | `view.dart:1825-1860,2047-2100` |
| 安全区 | 不套 | 左右套安全区（可配置去掉「去除安全区」） | — |
| 顶部栏标题 | 竖屏不显示；非全屏时仅在「未开启横屏模式 或 PIP」且非竖屏时显示 | 全屏一律显示（跑马灯滚动 + 「N人正在看」副行） | 展示 |
| 顶部栏第二行操作项 | 不展示 | 展示（赞/踩/币/藏/分享，**只有图标无数字**） | 展示 |
| 顶部栏按钮 | 非全屏时多「听音频 / 投屏 / 画中画」等 | 全屏时隐藏「听音频/投屏」（`!isFSOrPip` 判定） | — |

证据：`view.dart:402,863-876,888-900,1780-1860`；`header_control.dart:1660-1730,1751-1765,1795-1826,1926-1949,1966-2071`。

---

## 2. 响应式适配策略（重点）

### 2.1 断点常量清单

| 常量 / 判定 | 值 | 语义 | 证据 |
|---|---|---|---|
| `kScreenRatio` | **1.2** | `宽/高 >= 1.2` → 采用横屏（Landscape）布局分支 | `lib/plugin/pl_player/models/fullscreen_mode.dart:1`；用法 `lib/pages/video/view.dart:1262,1651` |
| `isPortrait` | `width < 600` **或** `height >= width` | 面板呈现的形态开关（底部抽屉 vs 右侧栏） | `lib/utils/extension/size_ext.dart:4` |
| 控制条宽度阈值 | **`maxWidth >= 500`** | 放开「画面比例 + 画质」两项（`flag = 全屏 ∥ 桌面PIP ∥ maxWidth>=500`） | `view.dart:887-888,894,898` |
| 按钮宽分档 | `isLandscape && isFullScreen ? 42 : 35` | 全屏横屏加大命中区 | `view.dart:402` |
| 面板最大宽 | 底部条内的抽屉 **500**；更多设置/弹幕设置/字幕设置 **512**；发弹幕 **450**；收藏/下载 **min(640, 最短边)** | — | `page_utils.dart:465`、`header_mixin.dart:30`、`send_danmaku/view.dart:143`、`page_utils.dart:158-160`、`controller.dart:1484-1486` |
| 播放器高度自适应 | `minVideoHeight = 最短边/ (16/9)`；`maxVideoHeight = max(最长边*0.65, 最短边)` | 视频区域高度 | `view.dart:467-476` |
| 横屏判定（详情页） | `width/height >= kScreenRatio(1.2)` | 决定简介区是否走横屏双栏 | `view.dart:1651` |
| 安全间距 | `Style.safeSpace = 12` | 页面左右留白 | `lib/common/style.dart:6` |

### 2.2 控件「收起 / 折进更多」的完整策略

**在控制条内部收起的只有两项**（画面比例、画质），判定是宽度 500：

- `flag = isFullScreen || isDesktopPip || maxWidth >= 500`（`view.dart:887-888`）
- `if (flag) .fit`（`view.dart:894`）
- `if (isNotFileSource && flag) .qa`（`view.dart:898`）

**其余所有次要功能不放在控制条上，而是统一收进顶部栏右侧的「更多设置」底部抽屉**（`header_control.dart:1950-1963` 按钮 → `header_control.dart:366-804` 面板），内容包括：加入稍后再看、查看笔记、离线缓存、保存封面、定时关闭、播放地址、重载视频、超分辨率、播放器音量/最高音量、CDN 设置、镜像翻转/上下翻转、听视频、后台播放、选择画质、选择音质、解码格式、播放顺序、弹幕列表、弹幕设置、字幕设置、加载/保存字幕、播放信息、举报。

**没有任何「悬浮 more 按钮折叠成一条」的逻辑**——PiliPlus 的选择是「少量恒显 + 一个更多入口」，而不是「溢出折叠」。

### 2.3 小窗/窄窗口下进度条如何保证可见

三重保底，按优先级：

1. **结构保底**：进度条独占一行（`bottom_control.dart:58-120`），不与按钮争宽。
2. **绝对定位保底**：贴边细条（形态 B）不参与布局，`bottom:-2.2` 永远贴在播放器底边（`view.dart:1683-1687`），且默认行为就是「始终展示」（`storage_pref.dart:210-212`）。
3. **整体缩放保底**：当左右两簇总宽超过可用宽时，`PlayerBar` **把两簇整体等比缩小**，而不是截断右簇：

   - `scale = maxWidth / totalWidth`，然后对整个渲染层下 `Matrix4` 缩放（`player_bar.dart:81-90`）
   - 命中测试用 `addWithPaintTransform` 同步缩放矩阵，缩放后按钮**仍然可点击**（`player_bar.dart:109-118`）
   - `applyPaintTransform` 也做了同步，保证语义树/变换正确（`player_bar.dart:120-131`）

> **为什么更好**：这是 PiliPlus 最值得照抄的一条。bili-rs 现在「右侧按钮被裁到窗口外」的根因是**布局用固定宽度顺序排列、溢出即裁切**；PiliPlus 用「整体缩放」把「能不能显示」这个二值问题变成了「小一点也显示」的连续问题。Rust/WinUI 侧等价做法：对右簇做 `ScaleTransform`（或按 `available/total` 计算统一缩放因子再渲染），或至少保证右簇的可用宽度占位不被左簇侵占。

### 2.4 面板的响应式形态（横竖屏切换抽屉方向）

`showVideoBottomSheet` 一个函数同时实现两种形态（`page_utils.dart:461-505`）：

| 形态 | 尺寸 | 对齐 | 滑入方向 | 动画时长 |
|---|---|---|---|---|
| 竖屏/窄屏 | 宽 100%、高 70% | 底部居中 | 从下往上 | 350ms + easeInOut |
| 横屏/宽屏 | 宽 50%、高 100%、最大宽 500 | **贴右边缘垂直居中** | 从右往左 | 350ms + easeInOut |

**为什么更好**：桌面端横屏时底部抽屉会非常扁（内容挤成一坨），贴右侧栏能吃满高度、信息密度正常；同一套内容两处复用，不需要为桌面写第二份面板。

---

## 3. 弹幕开关的真实链路（重点）

### 3.1 完整调用链

```
用户点击「弹幕开关」图标（3 个入口之一）
  → plPlayerController.enableShowDanmaku.value = !value        [RxBool，唯一状态源]
  → 若 !tempPlayerConf（未开「临时配置」）→ 写入本地设置库 SettingBoxKey.enableShowDanmaku
  ↓（响应式传播，无任何命令式调用）
  ├─ 弹幕渲染层 PlDanmaku.build：
  │     AnimatedOpacity(opacity = enableShowDanmaku ? danmakuOpacity : 0, 100ms)
  ├─ 位置回调 videoPositionListen：
  │     if (!enableShowDanmaku) return;   // 不再向渲染引擎灌入新弹幕
  ├─ 弹幕初始化：initState 里 if (!enableShowDanmaku) 就不发请求
  └─ 弹幕点按互动：监听 enableShowDanmaku，关闭时拆除点击手势并移除悬浮卡片
```

| 环节 | 文件:行号 | 说明 |
|---|---|---|
| 状态变量声明 | `lib/plugin/pl_player/controller.dart:194` | `enableShowDanmaku = Pref.enableShowDanmaku.obs`（RxBool，默认 true） |
| 默认值与持久化读取 | `lib/utils/storage_pref.dart:721-722` | `defaultValue: true` |
| 持久化键名 | `lib/utils/storage_key.dart:194` | `'enableShowDanmaku'` |
| 入口 1：顶部栏图标 | `lib/pages/video/widgets/header_control.dart:1876-1910` | tooltip 文案随状态切换（`关闭弹幕` / `开启弹幕`），图标切换 `dm_on`/`dm_off` |
| 入口 2：详情页 Tab 行 | `lib/pages/video/view.dart:1409-1438` | 38×38 命中区，选中态用 `colorScheme.secondary`，关闭态用 `colorScheme.outline` |
| 入口 3：键盘 `D` | `lib/pages/video/widgets/player_focus.dart:173-184` | 走 `enableShowDanmakuAdaptive`（直播时自动切到直播弹幕开关） |
| 渲染层生效点 | `lib/pages/danmaku/view.dart:174-188` | `AnimatedOpacity`，关闭时透明度 0（**不是 remove widget**） |
| 数据闸门 | `lib/pages/danmaku/view.dart:90-98` | `if (_controller == null \|\| !enableShowDanmaku.value) return;` |
| 初始化闸门 | `lib/pages/danmaku/view.dart:54-62` | 关闭状态下连弹幕分段请求都不发 |
| 点按互动联动 | `lib/plugin/pl_player/view/view.dart:298-313`、`view.dart:1365-1377` | 关闭时移除点击手势、清掉悬浮的弹幕操作卡 |
| 直播独立开关 | `lib/plugin/pl_player/controller.dart:196-198` | `enableShowLiveDanmaku`，用 `isLive` 自适应选择 |

### 3.2 关键结论

1. **它只是「隐藏弹幕渲染层」**，不下发任何播放器内核 API（不调用 mpv / media_kit 的 danmaku 相关属性，因为内核根本不管弹幕）。
2. **弹幕数据仍会被拉取**（分段数据已缓存），只是不再喂给渲染引擎；重新打开是**瞬时**的（不需要重新请求），并有 100ms 淡入。
3. **状态在内存里是 RxBool，跨会话持久化在设置库**；「临时配置」模式下不落盘（`header_control.dart:1889-1894`、`video/view.dart:1419-1424`）。
4. **「关闭弹幕」与「不透明度 = 0」是两件事**：
   - `enableShowDanmaku`：布尔开关，落到 `AnimatedOpacity` 的**系数**上（关闭时直接乘 0）。
   - `danmakuOpacity`：0.0~1.0 的**独立滑杆**（默认 100%，100 档位），只影响透明度，不影响是否请求/是否灌弹幕，与开关是乘法关系（`lib/pages/danmaku/view.dart:176-177`）。
   - 两个值各自持久化：开关走 `SettingBoxKey.enableShowDanmaku`，不透明度走 `SettingBoxKey.danmakuOpacity`（`lib/plugin/pl_player/utils/danmaku_options.dart:49-65`）。
5. **还有一个容易混淆的第三态** `showDanmaku`（非 Rx 的裸 bool，`controller.dart:305`）：它只在**应用前后台切换**时用于暂停弹幕灌注（`lib/pages/video/view.dart:188-201`），跟用户开关无关。

> **为什么更好 / 对 bili-rs 的直接启示**：bili-rs「点了不生效」的最可能原因是把「开关状态」写在了某一个 widget 的局部状态里，或者写到了内核属性上却没有回读。PiliPlus 的做法是**单一状态源 + 纯响应式下游 + 渲染层最末端的 opacity 乘法**，任何一处读错都不会「不生效」，只会「不显示」。照做要点：
> - 开关状态放在播放器上层的一个共享状态里（不是按钮组件内部）；
> - 生效点选在**渲染层的 alpha/可见性**，而不是内核；
> - 关闭时同时切断「新弹幕灌入」这条数据流（否则后台仍在做无谓工作）；
> - 状态变更立刻持久化（除非处于临时配置模式）。

---

## 4. 各面板/弹窗的入口与呈现形式

### 4.1 总览表（呈现形式是本次调研最需要照抄的部分）

| 功能 | 入口位置 | 呈现形式 | 面板规格 | 证据 |
|---|---|---|---|---|
| 画质选择 | ①底部条文字按钮（快速）②更多设置→选择画质（完整） | ①**弹出菜单**（深色 0.8 透明底，项高 35，文字 13px）②**底部抽屉/右侧栏**列表 | 抽屉：标题行 45 高（居中「选择画质」+ 信息图标，点击弹提示）；列表项 `ListTile(dense)`，选中项尾随 `done` 图标，未选中显示封装格式文字；不可用项 `enabled:false` | `view.dart:786-860`；`header_control.dart:906-1006` |
| 音质选择 | 更多设置→选择音质 | 同上抽屉 | 同上（副标题显示当前音质） | `header_control.dart:1008-1087,633-646` |
| 解码格式 | 更多设置→解码格式 | 同上抽屉 | 副标题显示当前格式 | `header_control.dart:1088-1156,647-659` |
| 倍速 | 底部条文字按钮 | **弹出菜单** | 项高 35，左侧内边距 30，文字 `1.25X` 13px | `view.dart:752-784` |
| 倍速列表管理 | 设置页→倍速设置（**独立整页**） | 整页 | 默认列表 `[0.5,0.75,1.0,1.25,1.5,1.75,2.0,3.0]`；胶囊按钮 `FilledButton.tonal` + 换行流式布局；长按项可在弹窗里「设为默认 / 设为长按倍速 / 删除」 | `lib/utils/storage_pref.dart:113`、`lib/pages/setting/pages/play_speed_set.dart:182-280` |
| 字幕轨道选择 | 底部条图标按钮 | **弹出菜单** | 第一项固定「关闭字幕」；项高 35；文字 13px | `view.dart:692-749` |
| 字幕样式设置 | 更多设置→字幕设置 | 底部抽屉/右侧栏 | **滑块面板**：字体大小 / 全屏字体大小 / 字体粗细 / 描边粗细 / 左右边距 / 底部边距 / 背景不透明度；每项标题行右侧带「默认值: X」的重置按钮（刷新图标） | `header_control.dart:1293-1519` |
| 弹幕轨道/发送样式 | 顶部栏「发弹幕」 | **整页路由**（底部对齐的输入面板，最大宽 450） | 字号二选一（小 18 / 标准 25，默认 25）；样式三选一（滚动 1 / 顶部 5 / 底部 4，默认滚动）；14 个预设色 + 自定义取色器（VIP 多一个「彩色」透明色块）；输入框右侧「样式」按钮可展开/收起样式面板 | `lib/pages/video/controller.dart:608-644`、`lib/pages/video/send_danmaku/view.dart:74-79,138-227` |
| 弹幕设置 | 顶部栏弹幕设置图标 / 更多设置→弹幕设置 | 底部抽屉/右侧栏 | **滑块 + 胶囊开关混排**：智能云屏蔽等级(0-11，默认 0)、按类型屏蔽（滚动/顶部/底部/彩色/高级，**胶囊按钮多选**，默认全不屏蔽）、其他（海量弹幕/固定转滚动/滚动弹幕固定速度）、显示区域(10%-100%，默认 50%)、不透明度(0-100%，默认 100%)、字体粗细(0-8，默认 移动5 / 桌面6)、描边粗细(0-5，默认 移动1.5 / 桌面2.5)、字体大小(50%-250%，默认 移动100% / 桌面140%)、全屏字体大小(50%-250%，默认 移动120% / 桌面170%)、滚动时长(1-50s，默认 7)、静态时长(1-50s，默认 4)、行高(1.0-3.0，默认 1.6)；**关闭面板时统一落盘** | `lib/pages/video/widgets/header_mixin.dart:53-463`、`lib/plugin/pl_player/utils/danmaku_options.dart:49-66`、`lib/utils/storage_pref.dart:357-358,416-417,788-818` |
| 弹幕列表 | 更多设置→弹幕列表 | 底部抽屉/右侧栏 | 弹幕池（可发弹幕/查看） | `header_control.dart:1521-1660,678-695` |
| 弹幕屏蔽词管理 | 弹幕设置面板内「屏蔽管理(N)」 | **整页**（先关抽屉再跳） | 规则数在按钮文案里 | `header_mixin.dart:188-202` |
| 画面比例 / 超分辨率 / 翻译 | ①底部条（比例、超分为文字按钮，翻译为图标）②更多设置 | **弹出菜单**（比例、超分）；翻译也是弹出菜单 | 项高 35，超分/比例预留左内边距 30 让出勾选位 | `view.dart:484-520,608-644,646-689` |
| 投屏 | 顶部栏图标（**仅非全屏非 PIP**） | **跳转到独立页面**（DLNA） | 先请求 TV 端播放地址，失败 toast「不支持投屏」 | `header_control.dart:1812-1825`、`lib/pages/video/controller.dart:1570-1613` |
| 下载 / 离线缓存 | 更多设置→离线缓存；详情页「更多」→缓存视频 | **模态底部抽屉**（可拖拽） | `DraggableScrollableSheet`：初始/最大 0.7（移动端横屏 1.0），最大宽 `min(640, 最短边)`；按分P/合集选，已下载项标记 | `header_control.dart:399-411`、`lib/utils/page_utils.dart` 同构用法、`controller.dart:1480-1500` |
| 收藏（选文件夹） | 详情页操作栏「收藏」长按 / 未开快速收藏时点按 | **模态底部抽屉**（可拖拽，`snap: true`） | 同上规格；支持「快速收藏到默认文件夹」（点按直接收藏，`SmartDialog.showLoading` + toast） | `lib/pages/common/common_intro_controller.dart:206-223`、`lib/utils/page_utils.dart:150-182` |
| 分享 | 详情页操作栏「分享」 | **居中对话框（SimpleDialog）** | 竖向列表项（dense，文字 14）：复制链接（尾随「精确分享」图标按钮，只在播放进度非空时出现）、其它 app 打开、分享视频（仅移动端）、分享至动态、分享至消息 | `lib/pages/video/introduction/ugc/controller.dart:285-396` |
| 播放器设置（更多设置） | 顶部栏 `more_vert` | 底部抽屉/右侧栏 | 卡片式（12 圆角 + surface 底 + 内边距 12），列表项 `ListTile(dense)`，**图标 20 + 标题 14px**；含二级弹出项（超分、播放顺序）与横向滚动的胶囊开关行（左右/上下翻转、听视频、后台播放） | `header_control.dart:366-804,536-618` |
| 播放信息 | 更多设置→播放信息 | **AlertDialog** | 一列可点击复制的小项（分辨率/视频参数/音频参数/媒体/轨道/码率/音量/hwdec） | `header_control.dart:806-904` |
| CDN 设置 | 更多设置→CDN 设置 | **对话框** | 选完 toast + 重载视频 | `header_control.dart:511-535` |

### 4.2 打开与关闭规则

| 形式 | 打开 | 关闭方式 | 证据 |
|---|---|---|---|
| 弹出菜单（`PopupMenuButton`） | 点按钮 | 点外部 / 选中项 / 再点按钮 | `view.dart:753-784` |
| 自定义抽屉（`showVideoBottomSheet`） | 点按钮 | 返回键 / 点抽屉外部 / 手势侧滑 | `page_utils.dart:470-504` |
| 模态底部抽屉（`showModalBottomSheet`） | 点按钮 | 返回键 / 点击遮罩 / 向下拖拽 | `page_utils.dart:154-181` |
| 居中对话框 | 点按钮 | 返回键 / 点外部 / 点选项 | `ugc/controller.dart:289-395` |
| 整页路由 | 点按钮 | 返回键 / 关闭按钮 | `send_danmaku/view.dart:139-157` |

**统一约定（值得照抄）**：从抽屉进入二级页面前，**先把抽屉关掉**（`Get.back()` 之后再跳转），避免返回时叠着两层（`header_control.dart:382-384,392-394,402-405,450-453,649-651,680-682,698-700,707-708,771-772,787-792`）。

**弹幕设置/字幕设置的「离开即保存」**：面板关闭时用 `whenComplete` 统一落盘（弹幕设置 `header_mixin.dart:460-462`，字幕设置 `header_control.dart:1518`）——面板里改的是内存态，关闭才写盘，避免滑动过程中疯狂写存储。

---

## 5. 视频详情页顶部操作栏（点赞/投币/收藏/分享/下载）

### 5.1 布局顺序与结构

**顺序（左→右，固定六项）**：`点赞 → 点踩 → 投币 → 收藏 → 稍后再看 → 分享`

- 证据：`lib/pages/video/introduction/ugc/view.dart:463-545`
- 容器：`SizedBox(height: 48)` + `Row(crossAxisAlignment: start)`，**每项 `Expanded` 等分**（`action_item.dart:87`）——即六项平均瓜分整行宽度，左对齐排布（`ugc/view.dart:469-473`）
- PGC 分支只有三项（赞/币/藏），布局同构：`lib/pages/video/introduction/pgc/view.dart:399-433`

### 5.2 按钮形态规格（`action_item.dart`）

| 属性 | 规格 | 证据 |
|---|---|---|
| 图标尺寸 | **18px** | `action_item.dart:43-48` |
| 图标尺寸容器 | `SizedBox.square(28)`（无动画时）；有动画时替换为 28 直径的环形进度 | `action_item.dart:50-65` |
| 图标风格 | **Font Awesome 线性 ↔ 实心成对**：`thumbsUp / solidThumbsUp`、`thumbsDown / solidThumbsDown`、`star / solidStar`、`clock / solidClock`；投币用字母 `b`；分享用 `shareFromSquare` | `ugc/view.dart:477-478,488-489,501-502,512-513,526-527,536` |
| 文字/数字 | 图标下方一行，**字号取主题 `labelSmall`（约 11px）**；赞/币/藏/分享显示格式化数字（`NumUtils.numFormat`），点踩/再看显示中文短词（「点踩」「再看」） | `action_item.dart:90-111`；`ugc/view.dart:481,495,506,521,532,540` |
| 数字缺失态 | 显示 `-`（占位保持布局稳定） | `action_item.dart:92-94` |
| 按钮形状 | **不是胶囊、不是圆角矩形，是「无背景的图标+文字块」**；只有水波纹的圆角是 6px | `action_item.dart:67-70` |
| 间距 | 由 `Expanded` 均分决定，无显式 gap；整行高 48 | `ugc/view.dart:469-473` |
| 选中色 | 选中 → `colorScheme.primary`（浅色模式下若在播放器内非展开态则用 `inversePrimary`）；未选中 → `colorScheme.outline` | `action_item.dart:40-48,96-99` |
| hover / 按压效果 | 无水波纹底色，只有 `InkWell` 的默认水波纹（`Material(type: transparency)`）；另有**右键 = 长按**（桌面端把 `onLongPress` 接到 `onSecondaryTap`） | `action_item.dart:67-78` |
| 无障碍 | 每项都有 `semanticsLabel`（点赞/点踩/投币/收藏/再看/分享） | `ugc/view.dart:480,494,504,520,531,539` |
| 禁用态 | 点赞项在长按三连期间 `onTap/onLongPress` 置空，改为 `onTapDown/onTapUp/onTapCancel` 三件套驱动环形进度 | `action_item.dart:71-78` |
| 全屏内的同款按钮 | 右上角一排，**只显示图标（42×34 命中区），不显示文字数字** | `header_control.dart:1966-2071` |

### 5.3 每个按钮点击后的反馈

| 按钮 | 交互 | 反馈 | 证据 |
|---|---|---|---|
| 点赞 | 点击 = 点赞/取消；**长按 = 一键三连** | 长按 200ms（移动）/255ms（桌面）后触发；环形进度围绕图标绘制（直径 28、描边 2、从 −90° 起顺时针，1.2s 正放 / 0.4s 倒放，easeInOut）；完成后 toast（`三连成功` / `已三连` / `投币失败`）；提前松手 = 普通点赞 | `triple_mixin.dart:67-117`、`lib/common/widgets/custom_arc.dart:88-106` |
| 点赞成功 | — | Toast：服务端返回的文案 或 `取消赞`；**数字 ±1 原地更新**（`stat.like += newVal ? 1 : -1`） | `ugc/controller.dart:236-242` |
| 点踩 | 点击切换 | Toast `点踩成功` / `取消踩`；点踩会**同时取消点赞并让赞数 −1** | `ugc/controller.dart:253-272` |
| 投币 | 点击 → 弹出投币页 | Toast `达到投币上限啦~` / `硬币不足`；投币成功后 coin += 2（一键三连路径） | `triple_mixin.dart:37-61`、`ugc/controller.dart:204-208` |
| 收藏 | 点按 = 快速收藏到默认文件夹；**长按 = 打开文件夹选择抽屉**；未开「快速收藏」时点按也打开抽屉 | 快速收藏：`SmartDialog.showLoading('请求中')` → toast `收藏成功`/`取消收藏成功`，数字 ±1；长按抽屉内是逐文件夹勾选，点确定后一次性提交 | `common_intro_controller.dart:206-223,227-253`、`page_utils.dart:150-182` |
| 再看（稍后再看） | 点击切换 | 图形切换实心/线性时钟 | `ugc/view.dart:524-534` |
| 分享 | 点击 → 居中对话框 | 见 §4.1「分享」行 | `ugc/controller.dart:285-396` |
| 数字变化动画 | — | `AnimatedSwitcher` 300ms + `ScaleTransition`（缩放淡入） | `action_item.dart:102-110` |
| 未登录 | 任意操作 | 统一 `SmartDialog.showToast('账号未登录')` 并中断 | `ugc/controller.dart:188-190,227-229,249-251` |

### 5.4 分享面板的定位锚点

**结论：居中对话框，不是贴着按钮，也不是底部抽屉。**

- 实现是 `showDialog` + `SimpleDialog`（`ugc/controller.dart:289-294`），默认居中，`clipBehavior: hardEdge`，竖直内边距 12
- 「分享至动态」这一项**会再叠一层模态底部抽屉**（`showModalBottomSheet` + `RepostPanel`，`ugc/controller.dart:352-363`）——即二级动作换形态
- 对比：收藏面板是**底部抽屉**（`page_utils.dart:150-182`），下载面板也是底部抽屉（`controller.dart:1480-1500`）。**「同一层级的不同功能可以用不同形态，但同类功能必须一致」**——分享是「短列表 + 立即执行」，所以用居中对话框；收藏/下载是「长列表 + 需要滚动 + 需要多选」，所以用可拖拽底部抽屉。

> **为什么这样设计更好**：居中对话框的视觉重量高、必须被打断，适合「一次性选一个动作就结束」的分享；抽屉适合「要翻、要勾、可能要取消」的集合型选择。bili-rs 现在所有弹出都是一个样式，用户无法从形状预判交互代价。

---

## 6. 值得吸收的细节清单（按价值排序）

### 6.1 进度条相关（桌面端收益最大）

| # | 细节 | 规格 | 证据 |
|---|---|---|---|
| 1 | **整体等比缩放代替裁切** | 超宽时两簇一起按 `maxWidth/totalWidth` 缩放，命中测试同步 | `PiliPlus/lib/common/widgets/player_bar.dart:76-118` |
| 2 | **拖拽预览缩略图** | 拖动时在播放器**中央**显示雪碧图单帧；尺寸 = 27 × 4 倍（全屏桌面）或 ×3，且被 `maxHeight-140` 夹住 | `PiliPlus/lib/plugin/pl_player/view/widgets.dart:54-125` |
| 3 | **桌面 hover 预览 + 位置指示器**（PiliNara 自研） | hover 进度条时：①在条上绘制**上下两个小三角**标出 hover 位置（三角半宽 4.5、高 5、与条间距 4）②预览窗**吸附到 hover 点**（左右 12px 边距夹紧）③时间指示器显示 hover 时间而非当前时间；鼠标离开即全部消失 | `PiliNara/lib/plugin/pl_player/widgets/bottom_control.dart:172-188,201-258`；`PiliNara/lib/plugin/pl_player/view/widgets.dart:269-396`；`PiliNara/lib/plugin/pl_player/view/view.dart:1712-1793` |
| 4 | **加大桌面端进度条交互高度** | 视觉条高 3.5，但**可命中高度 = 10×2 + 3.5 = 23.5**（上下各留 10 的透明热区）；实现方式是给进度条传 `minHeight`，渲染时该高度直接成为 widget 布局高度且整条可命中（`_heightWhenNoLabels()` 取 `max(minHeight, 2×拇指半径, 条高)`）；相关常量集中在一处（缩略图基线、时间指示器基线、预览窗基线都在同一组常量里推导） | `PiliNara/lib/plugin/pl_player/view/widgets.dart:3-30`；`PiliNara/lib/common/widgets/progress_bar/audio_video_progress_bar.dart:717-721,796` |
| 5 | **拖动时的时间 HUD** | 顶部居中胶囊（`0x88000000`，圆角 64，内边距 10/8），内容「当前位置 / 总时长」，150ms 淡入淡出，只在拖动中出现 | `PiliPlus/lib/plugin/pl_player/view/view.dart:1418-1471` |
| 6 | **进度条上的分段/高能/章节叠加层** | 同一条进度条上叠三层：SponsorBlock 分段（跳过广告）、章节分段（viewPoints，可点击跳转）、高能进度曲线（12 高折线，主色 40% 填充） | `bottom_control.dart:88-114`；`view/widgets.dart:3-52` |
| 7 | **进度条键盘/无障碍** | 语义角色名「进度条」，按 5% 步进增减 | `lib/common/widgets/progress_bar/audio_video_progress_bar.dart:764-803` |
| 8 | **鼠标指针形态** | 进度条整体 `cursor: click` | `audio_video_progress_bar.dart:805-806` |

### 6.2 手势/播放相关

| # | 细节 | 规格 | 证据 |
|---|---|---|---|
| 9 | **双击分区快进/快退** | 把画面按宽度四等分：左 1/4 双击=快退、中 2/4 双击=播放暂停、右 1/4 双击=快进；**桌面端双击 = 切换全屏** | `view.dart:1129-1144,1184-1191` |
| 10 | **快进/快退视觉指示** | 左右各占 1/4 的**渐变遮罩**（从透明到 `0x88767676`，水平方向），内含方向图标 24px + 「快进 N 秒」12px；**连点累加**（400ms 内继续点会叠加秒数并重置计时）；500ms 淡入 | `widgets/forward_seek.dart:28-90`（快退同构 `widgets/backward_seek.dart`）；`view.dart:1918-1974` |
| 11 | **快进/快退秒数可配** | 默认 **10 秒** | `lib/utils/storage_pref.dart:599-600` |
| 12 | **长按倍速** | 长按画面 → 倍速切换（默认长按倍速独立可配；开「动态长按倍速」后=当前倍速×2）；有顶部胶囊提示「2.0倍速中」（150ms 淡入）；长按期间**推迟控制条自动隐藏** | `controller.dart:1233-1257,1132-1143`；`view.dart:1380-1416` |
| 13 | **长按倍速锁定**（PiliNara 自研，移动端为主） | 长按过程中**上滑超过阈值**（= 播放器高×0.22，夹在 48~112px，带 10px 迟滞）→ 松手后**锁定倍速**；锁定态下滑同样距离 → 松手解锁；六态提示文案（上滑锁定/松手锁定/已锁定/下滑解锁/松手解锁/已解锁） | `PiliNara/lib/plugin/pl_player/models/speed_lock_hint.dart:1-25`；`PiliNara/lib/plugin/pl_player/controller.dart:1726-1850` |
| 14 | **左右侧滑动调亮度/音量**（移动端） | 水平拖动 = 进度；垂直拖动（右侧）= 音量（`dy / (高×0.5)`，20ms 节流）；垂直拖动（左侧）= 亮度；**滑动类手势在距边缘 25px 的范围内不响应**（死区判定 `_kOffsetThreshold = 25`，只对该手势识别器生效） | `view.dart:1265-1304,1211-1220` |
| 15 | **鼠标滚轮调音量** | `volume += (-scrollDelta.dy)/4000`，夹在 `[0, maxVolume]`；桌面最大音量默认 200% | `view.dart:1313-1323`；`lib/utils/storage_pref.dart:1040-1041` |
| 16 | **音量/亮度 HUD** | 居中胶囊（`0x88000000`，圆角 64），图标随数值三档变化（0/低/高），旁边显示百分比；亮度独立 HUD；都 150ms 淡入淡出 | `view.dart:1473-1570` |
| 17 | **空格=播放暂停，方向键=快进快退，音量键长按连发** | 方向键上下按住会以 150ms 周期连发；`Shift+1/2` 快速切 1x/2x；`D` 切弹幕；`F` 全屏（`Shift+F` 窗口内全屏）；`P` 画中画；`M` 静音；`S` 截图；`L` 锁控制条；`W/E/T/V/G` 分别为投币/收藏/稍后再看/关注；`[/]` 切集；`Enter` 发弹幕；`Q/R` 长按三连 | `lib/pages/video/widgets/player_focus.dart:62-291` |
| 18 | **移动端缩放画面** | 双指缩放/旋转画面，缩放后右下角出现「还原屏幕」按钮（淡入到控制条上方 95px 处） | `view.dart:939-946,1633-1679,1977-1992` |

### 6.3 弹幕相关

| # | 细节 | 规格 | 证据 |
|---|---|---|---|
| 19 | **点按弹幕悬停互动** | 点击某条弹幕使其**原地冻结**并弹出操作卡（点赞/复制/举报），点空白恢复 | `view.dart:298-313,1161-1182` |
| 20 | **发弹幕面板** | 底部对齐卡片（最大宽 450，圆角 12）：输入框 + 「样式」按钮 + 发送按钮；样式区三项——字号（小18/标准25）、样式（滚动/顶部/底部）、**14 色板 + 自定义取色器**（VIP 多一个渐变「彩色」块代表高级弹幕色）；**发送成功后立刻把这条弹幕插进当前画面** | `send_danmaku/view.dart:92-135,138-227,229-278`；`lib/pages/video/controller.dart:626-630` |
| 21 | **发弹幕时自动暂停** | 打开面板前暂停播放，关闭后恢复播放 | `lib/pages/video/controller.dart:608-644` |
| 22 | **字号区分全屏/非全屏** | 弹幕有「字体大小」和「全屏字体大小」两个独立滑杆（默认：移动端 100%/120%，桌面端 140%/170%）；字幕同理（默认 100%/150%） | `header_mixin.dart:357-398`；`header_control.dart:1399-1419` |
| 23 | **弹幕速度随倍速自适应** | 弹幕滚动时长 = 设定值 / 播放倍速（倍速播时弹幕不会显得太慢） | `lib/plugin/pl_player/utils/danmaku_options.dart:26-47` |

### 6.4 状态与结构相关

| # | 细节 | 规格 | 证据 |
|---|---|---|---|
| 24 | **时间显示竖排两行、等宽字体 10px** | 上行当前（白）、下行总长（灰 `0xFFD0D0D0`），右侧对齐到总时长的宽度；**数字用表格数字（tabular figures）避免跳动** | `view/widgets.dart:378-501` |
| 25 | **图标按钮一律带 tooltip** | 每个 `ComBtn` / `IconButton` 都传 `tooltip`，桌面端悬浮即提示中文名 | `common_btn.dart:36-39`；`header_control.dart` 全文 |
| 26 | **播放/暂停用动画图标** | `AnimatedIcons.play_pause`，200ms；并带 `semanticLabel`（播放/暂停） | `play_pause_btn.dart:29-33,59-65` |
| 27 | **禁用态用「灰显」而不是隐藏** | 例如分段显隐开关：关闭时把图标整体降透明度，位置不跳 | `view.dart:466-476,530-537`（`DisabledIcon`） |
| 28 | **胶囊开关（多选）** | 圆角 30、内边距 `13/5.5/13/4.5`，选中时底色 `secondaryContainer` + 无边框，未选中时透明底 + `secondaryContainer` 描边；文字 13px | `lib/pages/video/introduction/ugc/widgets/menu_row.dart:21-75` |
| 29 | **控制条可锁定** | 全屏下锁住后控制条不再出现，需用解锁按钮或快捷键恢复 | `view.dart:1780-1823`；`controller.dart:1238-1240` |
| 30 | **三连环形进度围绕图标** | 直径 28、描边 2、从 −90° 起、`progress × 2π` | `lib/common/widgets/custom_arc.dart:5-12,88-106` |

---

## 7. 给 bili-rs 的落地建议（把上面的规格翻译成 WinUI/Erika 侧的任务）

> 本节是**建议**而非 PiliPlus 现状描述，供后续实现参考。

### 7.1 结构层面（对应本文 §1、§2）

1. **控制条拆成两行**：第 1 行进度条（独占，可单独隐藏），第 2 行按钮。不要试图把两者塞一行。
2. **按钮分两簇**：左簇 `[播放/暂停][时间][上一集][下一集]`，右簇 `[…][字幕][倍速][画质][全屏]`；中间用 `*`（星号列）吃掉剩余宽度，而不是给按钮设固定宽度后顺序排。WinUI 网格：`Auto | Auto | * | Auto...Auto`。
3. **右簇用 `HorizontalStackPanel` 右对齐 + 一层 `ScaleTransform`**：先按自然尺寸测宽，若 `总宽 > 可用宽` 则整体 `Scale = 可用宽/总宽`，并把缩放应用到**命中测试**（WinUI 里 `ScaleTransform` + `RenderTransform` 默认参与命中，但如果是自绘要注意坐标换算——这与 `player_bar.dart:109-118` 是同一件事）。
4. **进度条永远独立存在**：
   - 视觉细节：条高 3.5（≈3-4px）、圆头端点、底色 20% 白、缓冲色=主色 40%、已播放=主色；
   - 拇指：控制条内拇指半径 7 + 25 的辉光，拖拽时可见；贴边细条拇指半径 2.5（几乎不可见）；
   - **贴边细条绝对定位在播放器底缘**（不参与布局），默认行为「始终展示」，这样任何窗口尺寸下都能拖进度。
5. **弹幕开关挪出底部条**：按 §3 的模型，开关状态放共享状态层，生效点在渲染层；把「发弹幕 / 弹幕开关 / 弹幕设置」三个放顶部栏右侧。

### 7.2 交互层面

6. **自动隐藏**：`3s`（默认）/ `30s`（可选）；显示即重启计时；拖动进度、三连、打开面板期间**冻结计时**；桌面端 `PointerMoved` → 显示，`PointerExited` → 立即隐藏；隐藏时把鼠标指针也藏起来（全屏）。
7. **弹出形态二分法**：短列表 + 立即执行 → 居中/贴按钮的小弹窗；长列表 / 多选 / 要滚动 → 抽屉（横屏时改成贴右侧栏，宽 50% 内容宽、最大 500）。
8. **双轨时间显示**：当前时间与总时长**竖排两行、等宽/等宽数字字体、10px**，避免「03:21 / 12:45」这种横向长文案。
9. **悬浮提示**：所有纯图标按钮必须有 tooltip（中文名），桌面端是刚需。

### 7.3 需要内核或额外数据的前提条件

| 功能 | 依赖 | 备注 |
|---|---|---|
| 拖拽/hover 缩略图预览 | 需要**缩略图雪碧图**：B 站 `/x/player/videoshot` 接口返回分片图片 URL 列表 + 网格尺寸（`image[] / imgXLen / imgYLen / totalPerImage / imgXSize / imgYSize / index[]`） | `lib/http/api.dart:1002`、`lib/http/video.dart:1052-1079`、`lib/plugin/pl_player/controller.dart:1600-1631`；切片算法 `widgets.dart:80-98` |
| 高能进度条（弹幕密度曲线） | 需要 `dmTrend` 接口数据 | `view/widgets.dart:3-52` |
| 章节/分段跳转 | 需要 viewPoints / SponsorBlock 分段数据 | `bottom_control.dart:88-114` |
| 键盘全套快捷键 | 无内核依赖，纯宿主实现 | 规格见 §6.2#17 |
| 长按倍速 | 需要内核 `set_rate`（Erika 已有） | `controller.dart:1233-1257` |

---

## 8. 证据索引（按文件聚合，便于复核）

| 文件 | 承载内容 |
|---|---|
| `lib/plugin/pl_player/view/view.dart` | 控制条控件定义与顺序（404-912）、双击分区（1129-1191）、自动隐藏联动（206-250）、桌面 hover（1977-1992）、贴边细条（1683-1727）、全屏锁定/截图按钮（1780-1860）、快进指示器挂载（1918-1974） |
| `lib/plugin/pl_player/widgets/bottom_control.dart` | 控制条骨架（56-123）、控制条内进度条参数（61-87）、叠加层（88-114） |
| `lib/common/widgets/player_bar.dart` | 两簇布局与**超宽等比缩放**（41-131） |
| `lib/plugin/pl_player/controller.dart` | 状态与偏好（194-379）、自动隐藏定时（1135-1143）、controls setter（1219-1225）、长按倍速（1233-1257）、控制锁定（1322-1326） |
| `lib/plugin/pl_player/models/bottom_progress_behavior.dart` | 进度条四态枚举（1-13） |
| `lib/plugin/pl_player/models/bottom_control_type.dart` | 控件类型枚举（1-16） |
| `lib/plugin/pl_player/models/fullscreen_mode.dart` | `kScreenRatio = 1.2` |
| `lib/plugin/pl_player/widgets/app_bar_ani.dart` | 上下栏滑入/渐变遮罩（20-66） |
| `lib/plugin/pl_player/widgets/common_btn.dart` | 图标按钮规格（24-40） |
| `lib/plugin/pl_player/widgets/play_pause_btn.dart` | 播放按钮 42×34 与动画图标（52-68） |
| `lib/plugin/pl_player/view/widgets.dart` | 时间控件双行 10px（378-501）、缩略图预览（54-125）、高能曲线（3-52） |
| `lib/plugin/pl_player/utils/danmaku_options.dart` | 弹幕全套参数与持久化（1-66） |
| `lib/common/widgets/progress_bar/audio_video_progress_bar.dart` | 进度条渲染/拖拽/语义（326-443、684-803） |
| `lib/pages/video/widgets/header_control.dart` | 顶部栏完整结构与顺序（1660-2076）、更多设置抽屉（366-804）、画质/音质/解码/字幕设置抽屉（906-1519）、弹幕列表（1521-1660） |
| `lib/pages/video/widgets/header_mixin.dart` | 弹幕设置面板全文（53-463）、抽屉封装（23-39） |
| `lib/pages/video/widgets/player_focus.dart` | 全部键盘快捷键（36-291） |
| `lib/pages/video/view.dart` | 详情页布局与断点（455-481、1255-1288）、Tab 行弹幕开关（1409-1438）、操作栏挂载（173-182） |
| `lib/pages/video/introduction/ugc/view.dart` | 操作栏六项（463-545）、关注按钮（431-461） |
| `lib/pages/video/introduction/ugc/widgets/action_item.dart` | 操作项规格（43-111） |
| `lib/pages/video/introduction/ugc/widgets/triple_mixin.dart` | 一键三连动画与阈值（67-117） |
| `lib/pages/video/introduction/ugc/controller.dart` | 分享对话框（285-396）、点赞/点踩/三连（186-272） |
| `lib/pages/video/send_danmaku/view.dart` | 发弹幕面板（74-79、92-135、138-278） |
| `lib/pages/danmaku/view.dart` | 弹幕渲染层与开关生效点（54-62、90-98、168-189） |
| `lib/pages/common/common_intro_controller.dart` | 收藏快捷/长按语义（206-253） |
| `lib/utils/page_utils.dart` | 抽屉形态与响应式（461-505）、收藏抽屉（150-182） |
| `lib/utils/extension/size_ext.dart` | `isPortrait` 断点 600 |
| `lib/utils/storage_pref.dart` | 全部默认值（speedList 113、btmProgressBehavior 210-212、sliderDuration 222-223、showSeekPreview 503-504、fastForBackwardDuration 599-600、enableQuickDouble 773-774、enableLongShowControl 822-823、maxVolume 1040-1041） |
| `lib/common/widgets/custom_arc.dart` | 环形进度（88-106） |
| `lib/pages/video/introduction/ugc/widgets/menu_row.dart` | 胶囊开关规格（21-75） |
| `lib/http/api.dart` / `lib/http/video.dart` | 缩略图雪碧图接口 `/x/player/videoshot`（1002 / 1052-1079） |
| **PiliNara 专有** | |
| `PiliNara/lib/plugin/pl_player/widgets/bottom_control.dart` | 桌面 hover 进度条：热区高度、三角指示器（62-199、201-265） |
| `PiliNara/lib/plugin/pl_player/view/widgets.dart` | 桌面进度条常量组（3-30）、hover 预览吸附布局（269-396） |
| `PiliNara/lib/plugin/pl_player/controller.dart` | 桌面 hover 预览状态机（2575-2670） |
| `PiliNara/lib/plugin/pl_player/models/speed_lock_hint.dart` | 长按倍速锁定六态（1-25） |
| `PiliNara/lib/plugin/pl_player/controller.dart` | 长按倍速锁定实现（1726-1850） |
