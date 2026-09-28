# PiliNara 相对 PiliPlus 的差异研究与可吸收清单

> 调查对象：第三方 fork **PiliNara**（`D:\Projects\PiliNara`，github.com/Starfallan/PiliNara）
> 上游基线：**PiliPlus**（`D:\Projects\PiliPlus`，github.com/bggRGjQaUbCoE/PiliPlus）
> 目标项目：**bili-rs**（`D:\Projects\bili-rs`，Rust + windows-reactor/WinUI 3 + Erika 播放内核）
> 调查时间：本次会话；证据以"文件:行号"或"commit hash + 提交主题"给出，全部为只读操作。

---

## 0. TL;DR（结论摘要）

1. **PiliNara 不是"纯 fork 无差异"**：它是一个活跃的二次开发分支。以 fork 点 `32538c4d7` 为基准，PiliNara `main` 上有 **457 个 fork 独有提交**（非 merge），作者以 `Starfallan`(363) / `Starfallen`(78) 为主，跨 2026-02-11 ~ 2026-09-12；`main` 相对 fork 点 **260 个文件、+27614/-3905 行**，其中 **61 个新增文件、1 个删除文件**（`lib/pages/download/detail/view.dart` 被重构掉）。它还自带 PiliPlus 没有的 `CHANGELOG.md`（53 KB，按语义化版本记录，并把"上游改动/社区改动"逐条标注）。
2. **PiliNara 的最大自研资产是四块**：①应用内小窗（In-App PiP，1058+858 行新服务 + 过渡协调器，并自带一份 191 行的 `docs/inapp_pip_implementation.md` 实现文档）；②弹幕合并引擎（`lib/utils/danmaku_merge/` 8 个新文件，本质是 **pakku.js 的 Dart 移植 + 工程化**：worker isolate、Protobuf 二进制 IPC、预计算热路径、有界预取，另有 300 行本地高斯核高能曲线）；③离线缓存/下载体系重构（文件夹双视图、集合服务、播放元数据持久化）；④过滤体系（推荐/动态/评论三处一致的 **黑名单 > 白名单 > 豁免 > 常规过滤** 优先级 + 通用列表编辑器）。另有 CDN 区域节点选择器、AI 字幕分析、字体池重构、双语字幕等。
3. **对 bili-rs 而言，"能直接吸收"的是设计而非代码**：PiliNara 是 Flutter/Dart，bili-rs 是 Rust/WinUI；但**交互模型、参数取值、算法公式、默认值、边界处理、数据结构**几乎全部可移植。本文件逐条给出"能否吸收"的判断与前置条件（尤其是需要 **Erika 内核配合** 的项）。
4. **需要内核配合的高价值项**：视频参数面板（亮度/对比度/饱和度/伽马/色相 + 音频延迟）、双语字幕、音量增强 >100%。Erika 现有 C API（`D:\Projects\Erika\docs\capi_reference.zh.md:271-277`）只有 `set_playback_rate / set_volume / set_upscaler / set_subtitle_scale|font|style / set_output_headroom`，**没有**色彩滤镜与音频延迟属性，这些不是 bili-rs 单方面能落地的。
5. **明确不适合 bili-rs 的**：Android/iOS 专有（预测性返回动画、系统 PiP、音频焦点、HyperOS 小窗兼容、SAF 导出、通知栏）、移动端手势（双指缩放/旋转、垂直手势）、Flutter 生态专有（GetX、hive_ce、material_ui fork、vendored `canvas_danmaku`、Flutter SDK 补丁）。
6. **注意时间差**：PiliNara 最后同步上游是 `32538c4d7`，上游此后又走了 21 个提交（2.1.4、search all、search esports、收藏夹顺序保持等）。吸收 PiliNara 时不要漏掉这段上游增量（见 §7）。

---

## 1. 调查方法学（可复现）

| 步骤 | 命令 / 手段 | 结论 |
|---|---|---|
| 判定 fork 关系 | `git -C D:\Projects\PiliNara remote -v` | `origin=Starfallan/PiliNara`，**`upstream=bggRGjQaUbCoE/PiliPlus`**（存在，可直接做差集） |
| 找分叉点 | `git -C D:\Projects\PiliNara merge-base upstream/main main` | `32538c4d705c9f5c74747cd00bacdd061d4aed99`（=PiliNara 最后一次同步上游的提交，即 `ef74a67e8` 的第二父） |
| 列出 fork 独有提交 | `git -C D:\Projects\PiliNara log --no-merges --format="%h %ad %s" --date=short upstream/main..main` | **457 条**（已存 `%TEMP%\pilinara_own.txt` 供复核） |
| 列出上游领先提交 | `git -C D:\Projects\PiliNara log --no-merges main..upstream/main` | **21 条**（2.1.4 等，PiliNara 尚未同步） |
| 量化改动面 | `git diff --numstat 32538c4d7..main -- lib` | 260 文件 / +27614 −3905；新增 61 / 删除 1 |
| 定位新增模块 | `git diff --name-status 32538c4d7..main -- lib \| Where-Object {$_ -match '^[AD]'}` | 见 §2.3 新增文件清单 |
| 判定"PiliPlus 有没有" | `Test-Path D:\Projects\PiliPlus\<同一路径>` + `Select-String` 关键词 | 61 个新文件在 PiliPlus 中**全部不存在**（含 `CHANGELOG.md`） |
| 逐文件归因 | `git -C D:\Projects\PiliNara log --oneline 32538c4d7..main -- <file>` | 用于给每个特性打 commit 证据 |
| 找"未做完的方向" | 对 `refs/remotes/origin/*` 逐个 `git rev-list --count main..<branch>` | 58 个分支仍有独有提交，见 §6 |
| 目标项目现状 | `Select-String` 扫 `D:\Projects\bili-rs\src\**\*.rs` + `.investigation/summary.md` | 用于给"能否吸收"定基线，见 §5 |

**口径说明**：本文件的"457 个 fork 独有提交 / 260 文件 / +27614 −3905"是**排除 merge 提交、仅统计 `lib/`** 的数字；若**包含 merge 提交并统计全仓**（含 `assets/`、`pubspec.yaml`、`lib/scripts/` 等），同一区间的数字是 **535 提交 / 312 文件 / +37515 −4245**。两套数字都对，取决于是否把"合并上游"与"非 Dart 资产"计入。

**局限**：`git diff 32538c4d7..main` 是"整棵 fork 树 vs 上游同步点"，因此**包含** PiliNara 合并进来的上游早期内容（这部分不是它自研）；本文件在每条目上另用 `git log -- <file>` 与 commit 主题做归因，并在"PiliPlus 有没有"列单独核验，避免把上游成果算成 fork 成果。PiliNara 自己的 `CHANGELOG.md` 也用「（上游改动）」「（社区改动）」标注了非自研条目，本文件沿用该标注。

---

## 2. PiliNara 是什么

### 2.1 定位（README 原文）

- `README.md:22`：「基于PiliPlus做了一些自用修改」；`README.md:26-30`：保留 PiliPlus 全部功能、支持与 PiliPlus 互相导入设置与数据、定期同步上游、目前只打包安卓版。
- `README.md:36-127` 有一节 **「改动说明(未来计划？)」**，按"基础适配与界面 / 字体系统 / 播放、小窗与画质 / 字幕、AI 与离线缓存 / 弹幕与屏蔽 / 推荐、动态与评论过滤 / 动态、搜索与用户信息 / 直播增强 / 系统集成与桌面增强"九组列出全部 fork 特性，**勾选状态全部为 `[x]`**（唯一未完成项是 `README.md:308` 的 `- [ ] 等等` 和 `README.md:139` 的 `- [ ] gRPC [wip]`）。
- PiliPlus 侧**没有 CHANGELOG.md**；PiliNara 的 `CHANGELOG.md` 是 fork 独有的产品化资产（版本代号 Remielle / Nihilux / Snezhnaya / Himeko…），每版有「本版重点」导语 + Added/Changed/Fixed 三段，并逐条标注「（上游改动）」「（社区改动）」。**这份文档本身就是"用户想要什么"的高质量需求池**。

### 2.2 改动统计

| 维度 | 数据 |
|---|---|
| fork 独有提交 | 457（2026-02-11 ~ 2026-09-12） |
| 相对 fork 点改动 | 260 文件，+27614 / −3905 行 |
| 新增文件 | 61 个（`lib/` 下），另有 `lib/scripts/predictive_back_page_transitions_builder.patch` |
| 删除文件 | 1 个（`lib/pages/download/detail/view.dart`，被 `detail/widgets/item.dart` 取代） |
| 新增设置项 | `lib/utils/storage_key.dart` 新增 **约 110 个 SettingBoxKey**（`git diff 32538c4d7..main -- lib/utils/storage_key.dart` 为 +98/−4），`lib/utils/storage_pref.dart` 新增对应 `Pref` 访问器（+642/−2） |
| 改动最大的文件 | `lib/pages/video/view.dart`(+1225/−163)、`lib/plugin/pl_player/controller.dart`(+1181/−63)、`lib/plugin/pl_player/view/view.dart`(+680/−218)、`lib/pages/video/widgets/header_control.dart`(+498/−322)、`lib/common/widgets/video_popup_menu.dart`(+504/−277) |

### 2.3 fork 新增文件清单（按模块，均为 PiliPlus 中不存在的文件）

```
应用内小窗   lib/services/pip_overlay_service.dart (1058行) / live_pip_overlay_service.dart (858行)
            lib/services/pip_transition_coordinator.dart / lib/common/widgets/pip_control_button.dart
            lib/common/widgets/pip_mini_video_content.dart
弹幕        lib/utils/danmaku_merge/{clusterer,normalizer,pinyin_encoder,similarity_matcher,
            worker_client,worker_entry,worker_models,models}.dart
            lib/pages/setting/pages/danmaku_merge_setting.dart / lib/utils/danmaku_density_trend.dart
字体        lib/utils/font_name_parser.dart
CDN         lib/utils/cdn_node_store.dart / lib/pages/setting/widgets/{cdn_node_dialog,cdn_select_dialog}.dart
过滤        lib/utils/user_whitelist.dart / lib/models/common/rcmd_mode.dart
            lib/pages/setting/{dynamics_setting.dart,reply_setting.dart,models/{dynamics_settings,reply_settings}.dart}
            lib/pages/setting/widgets/list_editor_dialog.dart
下载/离线   lib/services/download/download_collection_service.dart
            lib/models_new/download/{download_collection,playback_meta}.dart
            lib/pages/download/{folder/,folder_manage/,sort/,utils/{cache_export,cache_delete_confirm,open_download_entry}.dart,widgets/{folder_card,folder_dialog}.dart}
AI          lib/services/ai_chat/ai_chat_service.dart / lib/pages/ai_chat/{controller,models,view}.dart
            lib/pages/setting/ai_setting/{controller,view}.dart
直播        lib/pages/live_room/fans_medal/view.dart / lib/models_new/live/live_fans_medal/{data,item,medal}.dart
播放器       lib/plugin/pl_player/models/{auto_audio_only_state,speed_lock_hint}.dart
            lib/plugin/pl_player/widgets/speed_lock_arrows.dart / lib/pages/video/widgets/keyboard_scrollable.dart
我的页      lib/pages/mine/widgets/{history_card_item,to_view_card_item}.dart / lib/models/common/mine_card_type.dart
            lib/pages/home/home_preview_scope.dart
登录        lib/pages/login/web_login_view.dart
枚举/模型   lib/models/common/{list_order,dm_chart_source,super_chat_time_type}.dart
            lib/models/common/danmaku/danmaku_font_sync_mode.dart / lib/models_new/download/playback_meta.dart
数据资产     assets/cdn_nodes.json（CDN 区域节点表）
            assets/danmaku_merge/pinyin_dict.txt（139KB / 6763 行）+ assets/danmaku_merge/NOTICE.pakku（源自 pakku.js，GPL-3.0）
工具        tool/danmaku_merge_debug.dart（合并算法对拍 CLI，纯 Dart 无 Flutter 依赖）
脚本        lib/scripts/predictive_back_page_transitions_builder.patch（Android 预测性返回，见 §8 排除项）
```

---

## 3. 可吸收清单 · A. 播放体验（本次重点）

> 判定口径：**能否吸收** = bili-rs 侧是否需要改造 + 是否依赖 Erika 内核新增能力。
> 优先级：P0 立刻做 / P1 高 / P2 中 / P3 低或暂缓。

| 项目 | PiliNara 做了什么 | 证据 | PiliPlus 有没有 | bili-rs 能否吸收 | 优先级 |
|---|---|---|---|---|---|
| **应用内小窗（In-App PiP）** | 播放器缩为可拖动浮窗叠在应用之上继续播放；含页面栈计数（`VideoStackManager`）、相位机（hidden/entering/active/restoring）、位置与缩放档位**会话级记忆**、按窗口短边分三档默认尺寸（<600:200 / <840:260 / ≥840:300，长宽比 200:112）、连续缩放上下限按视频方向分流（竖屏屏 0.8、横屏屏 0.95，下限保长边 ≥140dp）、双击缩放、桌面端滚轮缩放 + 控制栏 hover 显示、直播小窗独立实现（含底部控制栏可"自救"重开）、恢复时与目标页做握手动画 | `lib/services/pip_overlay_service.dart:21,52,62,94,104`；`lib/services/pip_transition_coordinator.dart:12,17,25,31-38,48-62`；`lib/common/widgets/pip_control_button.dart`；`lib/common/widgets/pip_mini_video_content.dart`；commit `28183a690`(初版) `c6a89278c`(记住位置/档位) `fb6e8d57d`(收起展开动画) `20799257d`(捏合/滚轮缩放) `6ca900749`(桌面 hover) `3abfceb26`(竖屏上限分流) `2d7f39d19`(直播小窗控制栏) | **无**（`lib/services/pip_overlay_service.dart` 在 PiliPlus 不存在；上游只有系统级 PiP 与"PIP"列表项） | **可以**：bili-rs 已有独立播放窗口（`src/window/player.rs`）与窗口总线（`src/core/window_bus.rs`），等价做法 = 无边框 topmost 浮层窗口承接同一 Erika presenter（或复用 `SwapChainPanel` 重挂），并复刻"位置/档位记忆 + 边界钳制 + 恢复握手"。**风险**：Erika 的 surface detach/attach 与 `open()` 重开代价（参见 `research_report_cdn_switch_vs_piliplus.md`：换源可用，重开不可无感），小窗↔主窗切换应避免整流重开 | **P1** |
| **后台自动只听音频** | 进入后台/息屏 10 秒后自动切开视频轨只留声音，回前台恢复画面；独立开关（默认关，父开关是后台播放）；手动标记纯音频视频不触发；PiP 中不切入；回前台按进度重开源恢复画面 | `lib/plugin/pl_player/models/auto_audio_only_state.dart:5-19`（idle/arm/pipHold/autoAudioOnly/manualAudioOnly 五态）；`lib/plugin/pl_player/controller.dart:214-215,1229-1236,922-924,2136`；设置键 `autoAudioOnlyInBackground`（`lib/utils/storage_pref.dart`）；commit `5369f6e76`(实现) `270202688`(回前台重开源) `eab6c57a2`(状态机简化) `078c5eec4`(恢复优化) | **无** | **可以**：bili-rs 播放会话已有"按需重开 + 时钟重建"路径（`src/playback/mod.rs`、`src/window/player.rs` 的 500ms 轮询与 self-heal），把"后台 N 秒 → 切成音频 only + 暂停渲染"做成状态机即可；**建议保留 PiliNara 的三个护栏**：手动 only-audio 不触发、PiP/小窗中不触发、回前台必须重开源以便重建视频时钟 | **P1** |
| **视频参数面板（画面五项 + 音频延迟）** | 播放器三点菜单进入「视频参数」面板：亮度 / 对比度 / 饱和度 / 伽马（中间调）/ 色相，各带数值与复位；2.1.3 后新增音频延迟 ±1000ms（步进 10ms）用于补偿蓝牙耳机音画不同步；参数防抖持久化，是否跨视频保留跟随"播放器设置仅对当前生效" | `lib/pages/video/widgets/header_mixin.dart:466-473`(参数表) `:494-528`(滑杆+复位) `:530-566`(音频延迟滑杆) `:575-577`(全默认判据)；`lib/plugin/pl_player/controller.dart:438-439`(min/max ±1000) `:792-806`(setAudioDelay) `:821-841`(六项 setProperty) `:843-859`(防抖落盘)；commit `9a7a3dcc2` `9a82203ff` `f3f67ab34` | **无** | **需内核配合**：PiliNara 走 mpv `setProperty('brightness'\|'contrast'\|'saturation'\|'gamma'\|'hue'\|'audio-delay')`（`controller.dart:834-839`）；Erika 现有 API 无这些属性（`Erika/docs/capi_reference.zh.md:271-277`）。**拆分**：音频延迟可先做（音频时钟偏移，独立于滤镜）；五项画面参数需 Erika 增加滤镜/属性通道（或 `invoke_json` 扩展）后再做 | **P2**（音频延迟单列 **P1**） |
| **自定义 CDN 域名 + 区域节点选择 + 测速** | 视频设置新增 CDN 节点选择器：①自定义视频 CDN 域名（输入后归一化校验，可一键清除）；②按地区（25 个固定地区顺序）挑选节点，节点表来自 CCB 项目 `cdn.json`，内置 `jsdelivr/gh-proxy/raw` 三源回退刷新 + assets 快照保底 + 校验后落缓存；③测速：**从首包到达开始计时**（剔除建连与首字节），下载 2MB 或 5s 即出结果，支持取消与错误分类 | `lib/utils/cdn_node_store.dart:9-45`（数据源与地区顺序）`:57-71`（缓存/快照加载）`:73-110`（多源回退刷新）`:113+`（校验丢弃非法条目）；`lib/pages/setting/widgets/cdn_select_dialog.dart:47-57`（自定义 host 存取）`:63-174`（CdnSpeedTester：2MB/5s、首包计时、CancelToken、错误描述）`:355,460`（输入与归一化）；`lib/pages/setting/widgets/cdn_node_dialog.dart:30,78`；commit `278d05f81` `8e0a15460` `929a49def` `5b3729e37` | **部分**：上游已有固定枚举 + 测速开关（`lib/pages/setting/models/video_settings.dart:75` 的 `SettingBoxKey.cdnSpeedTest`、`lib/pages/setting/widgets/select_dialog.dart:89-94`）；PiliNara 新增的是**自定义域名**（`customCDNUrl`）与**区域节点表**（`cdn_node_store.dart`），这两项上游确无 | **可以，且与现状衔接良好**：bili-rs 已有 CDN 枚举（`src/api/cdn.rs:36-40` 的 `Cdn{name,desc,host}`）、测速与策略中枢（`src/playback/policy.rs`）。吸收点：**区域→节点目录的数据模型**、**自定义域名归一化/校验**、**首包计时测速口径（2MB/5s）**、以及"节点列表可刷新 + 快照保底"的降级策略 | **P1** |
| **半屏/全屏独立默认画质** | 新增"半屏默认画质"设置，与全屏默认画质分开；并修正：全屏改画质不再误写半屏默认；半屏实际画质 = min(半屏默认, 当前网络全屏画质) | 设置键 `defaultVideoQaHalfScreen`（`lib/utils/storage_key.dart` 新增）；commit `d5b706182`(功能) `e1ab00472`(修正 min 逻辑与误写) | **无** | **可以**：bili-rs 目前只有单一"偏好画质"（`src/prefs/playback.rs` 的 `OPTIONS`/`QN_AUTO`）。新增"全屏档"偏好 + 起播档 = min(窗口态档, 兜底档) 的取值规则即可；注意与现有 `QN_AUTO`(ABR) 语义互斥关系，避免两套决策打架 | **P2** |
| **倍速锁定（长按上滑锁定）** | 长按倍速后**上滑越线锁定**，松手保持该倍速；滑动返回取消；阈值按播放器实际高度自适应（比例 0.22，clamp 到 48~112px），带 10px 迟滞防抖；锁定态提示"下滑解锁"；手动调速会先解锁 | `lib/plugin/pl_player/controller.dart:136-143`（状态字段）`:1770-1776`（阈值常量与迟滞）`:1781-1813`（越线/回退判定）`:1816-1835`（手动调速/解锁）；`lib/plugin/pl_player/models/speed_lock_hint.dart:7`；`lib/plugin/pl_player/widgets/speed_lock_arrows.dart`；commit `dd209e6cb` `39a0fe366` `c389f8cd3` `fb50d345f` | **无锁定**（上游只有长按 2 倍速） | **部分可以（需重设计交互）**：桌面端无"上滑"，等价物是"按住加速键 + 一键锁定（如 Ctrl+Shift+S 或按住加速后双击）"。**建议吸收的是机制**：锁定态/预备态/迟滞/解除后恢复原速的状态机与"手动调速先解锁"的规则 | **P2** |
| **应用内音量与 200% 增强** | 播放器内音量控制，可开启"音量增强"至 200%（需两步手势确认解锁）；桌面端上限独立设置（`maxVolume`），移动端未增强时上限 1.0；音量写入播放器 `volume-max` | `lib/plugin/pl_player/controller.dart:1540-1557`（maxVolume/解锁上限）`:1060-1073`（volume-max 传递）；设置键 `enableAppVolume/appVolume/enableVolumeBoost/maxVolume`；commit `d8a7de0cd` `2c5526ebd` | **部分**：上游有 `maxVolume` 概念（`lib/pages/audio/controller.dart:27`），但 `enableAppVolume` / `appVolume` / `enableVolumeBoost` 三个键均为新增 | **可以（受内核限制）**：Erika `set_volume` 文档标注 0.0–1.0，>1.0 的增益需内核确认/支持（若内核内部做了 clamp，则只能靠内核改）。**桌面端"音量上限可配"这一交互**可先做 | **P2** |
| **桌面进度条悬停预览** | 桌面端进度条 hover 出现预览（时间/缩略图）与反馈；多次修正锚点、高度偏移、悬停区过高问题 | `lib/common/widgets/progress_bar/audio_video_progress_bar.dart:37-39,124-130`（onHoverStart/Update/End）；commit `18729e779` `a861cf11c` `4a9fc2338` `16a8ab086` `e4b60b0e8`（含一次 Revert）`b17ec29d6` | **无**（新增 hover 回调） | **可以**：bili-rs 进度条是 WinUI 控件；桌面 hover 预览 + 缩略图是 Windows 客户端的标配体验。**注意** PiliNara 在此处反复踩坑（悬停区覆盖、锚点偏移），可把"悬停区=进度条本体高度、预览锚点跟随 thumb"的结论直接抄走 | **P2** |
| **播放列表三态（正序/倒序/随机）** | 收藏夹/分P/合集支持顺序→倒序→随机三态轮转；随机模式下分页加载按打乱序列推进，随机模式播完不循环 | `lib/models/common/list_order.dart`（新枚举 asc/desc/shuffle + `next` 轮转 + `isShuffle/isDesc`）；`lib/pages/video/controller.dart:119-123`（`_listOrder/_shuffledPages/_shufflePageIdx`）`:499,522-557`（随机的分页推进）；commit `89a68a27d` `8b88131bc` `a23195e80`（越界修复）`ad0cca237`（滚动静默加载更多） | **无三态**（上游有倒序播放） | **可以**：bili-rs 已有分P选集与合集数据（`src/window/player.rs`），加三态枚举 + 打乱序列游标即可；**注意**"随机分页 + 边看边加载"的推进逻辑与越界修复是最容易出 bug 的部分 | **P2** |
| **章节/分段进度条 + 持久化** | 显示视频分段（章节）信息与白点标记，多次打磨视觉与命中；"分段进度条开关"状态持久化（跟随临时播放器设置）；离线播放可持久化元数据以恢复章节与跳过片段 | commit `bffa3935b` `a49652aa8` `f97296f87` `8207dcd41`；`22af2c2c3`（持久化分段开关）；`fb77c00a9`（离线元数据恢复章节/SponsorBlock）；`lib/models_new/download/playback_meta.dart` | 部分（上游有分段信息） | **可以**：bili-rs 有 SponsorBlock（`src/prefs/sponsorblock.rs`，含 `poi_highlight` 分类），把章节标记叠加到进度条并复用同一套"分段"数据模型，属于低成本高观感项 | **P1** |
| **进度条拖拽语义细节** | 拖动时底部左侧时间显示**真实播放位置**而非拖动目标（后 Revert）、`update position on seek` 等 | commit `f1db4772e` → `977906b20`(Revert)；`879679fc6`（add seek position）；`d7c6263c8`（update position on seek） | — | **可参考**：这类"改动后又回滚"的记录本身就是需求证据（说明用户对拖拽期间的时间显示有强预期）。bili-rs 可自测后二选一并写清语义 | **P3** |
| **桌面/平板键盘控制** | ESC 全平台返回（外接键盘可返回上一页）；视频页方向键/PgUp/PgDn 滚动页面，长按连续滚动；悬停播放器时滚轮不再连带滚页面 | `lib/pages/video/widgets/keyboard_scrollable.dart`（新文件）；commit `1a6477b03` `debeab9b2` `b8dd1be79`（方向键改滚轮路径 + 支持播放列表）`5d24189c3`（悬停时滚轮归属） | **无** | **可以（桌面端反而更重要）**：bili-rs 已有播放窗口快捷键（`src/window/player.rs:6015`），但**页面级**键盘导航（方向键滚动列表、Esc 返回、焦点区域判定）值得补齐；"悬停播放器时滚轮归属播放器而非页面"是桌面端常见冲突点 | **P1** |

### 3.1 应用内小窗的实现陷阱（可直接抄的结论）

PiliNara 自留了一份实现说明 `docs/inapp_pip_implementation.md`（2026-06-12，v2.2）。其中"踩坑结论"对 bili-rs 价值极高——**这些坑与语言/框架无关，任何"播放器跨页面迁移"的实现都会遇到**：

1. **双服务互斥**：视频小窗与直播小窗是两个独立服务（`PipOverlayService` / `LivePipOverlayService`），**开启任一个前先销毁另一个**，保证全应用只有一个浮层（`docs/inapp_pip_implementation.md:9-14`）。bili-rs 对应规则：全局唯一小窗句柄，切换视频/直播小窗时先做"非销毁式关闭"。
2. **"延迟销毁"标志的语义必须写清**：`isEnteringPip` 不是"正在小窗"，而是"延迟 onClose 直到 PiP 结局确定"；进入小窗前置 true → 页面被销毁时的清理逻辑跳过；两条出口：**恢复**（置 false + 重置生命周期 + `stopPip(callOnClose:false, immediate:true, targetContextKey:...)`）与**丢弃**（置 false + 补调完整清零）。语义含糊就会出现"资源没释放、对象却已标记销毁"的僵尸态（`docs/inapp_pip_implementation.md:60-109`）。
3. **丢弃路径必须完整清理的清单**（缺一项就会污染下一个视频）：SponsorBlock 监听器、高能进度条/分段加载任务、弹幕数据流、字幕数据、页面内部 controller、**本地播放进度落盘**（`docs/inapp_pip_implementation.md:94-100`）。对应修复 commit：`7a45e6241`（同步清除旧 controller 的 SponsorBlock 监听器）、`e77601714`（小窗恢复后分段/高能进度条/SponsorBlock 失效）。
4. **用"上下文 key"而不是"controller 实例"做身份判断**：`90bcbc846` 用视频上下文 key 替代实例比较修复 PiP 生命周期问题；`7d8a18731` 统一 heroTag 作用域；`fa35a3418` 让小窗与视频页**不共享播放器 GlobalKey**。bili-rs 等价做法：为每个播放会话分配稳定 session key（bvid+cid+分P），小窗/主窗/恢复三方都以它对齐，**不做指针比较**。
5. **恢复握手**：归位动画播完 **且** 恢复页面就绪（上报目标矩形）两个条件同时满足才执行最终关闭（`lib/services/pip_transition_coordinator.dart:65-70`、`lib/services/pip_overlay_service.dart:61-75`）。这是避免"动画中黑屏/闪断"的关键。
6. **已知边缘情况**（原文档 §6）：连续快速切换视频导致 `stopPip` 重入（用 `if (!isInPipMode && _overlayEntry == null) return;` 兜底）；播放器被外部销毁时重新获取单例；旧 controller 监听器污染新视频。对应修复：`9e504d662` `d980695ad` `8c9f8c57c` `a11707b55`（持有直播小窗时点视频导致后台继续播放）。
7. **恢复时必须强制刷新视图**：`setState` + `controller.update()` + `rx.refresh()` 三件套（`docs/inapp_pip_implementation.md:130-137`）。Rust/WinUI 等价物是"reducer 状态重算 + 显式失效通知"，只改数据不触发重绘同样会踩坑。

---

## 4. 可吸收清单 · B. 性能

| 项目 | PiliNara 做了什么 | 证据 | PiliPlus 有没有 | bili-rs 能否吸收 | 优先级 |
|---|---|---|---|---|---|
| 弹幕合并引擎的性能工程 | 独立 worker isolate + Protobuf 二进制 IPC + 预计算词频/gram 自点积 + 同步热路径（拼音字典启动期解析）+ 有界预取 + O(1) 精确匹配 + 按模式分区缩小搜索空间 | 见 **§5.1**（弹幕与字体专章） | **有朴素基础**：上游仅按 `content` 字符串计数（`lib/pages/danmaku/controller.dart:73-81`），无时间窗/相似度/算子 | 见 §5.1 | **P1** |
| 高能进度条本地计算（数据缺失可用） | 弹幕密度改用**高斯核**算法，本地按弹幕分布算出高能曲线，服务端数据缺失时仍可用 | 见 **§5.1**（`lib/utils/danmaku_density_trend.dart`） | **有服务端来源**（`showDmChart`），无本地计算 | 见 §5.1 | **P1** |
| 耗时任务的边界治理 | 弹幕下载并发限制（防 OOM）、弹幕消息条数上限与截断、直播弹幕列表 bound | 上游/社区改动（`CHANGELOG.md:83,85`「（上游改动）直播弹幕消息数量限制与截断，避免 OOM」；`315068bbe` bound danmaku download concurrency） | 有（上游） | **可以，但注意来源是上游**：bili-rs 的弹幕下载/直播弹幕 WS 也应设并发与队列上限 | **P2** |
| 图片长按/右键"复制图片" | 图片上下文菜单增加复制 | commit `320bcc5c9` | 无 | **可以**：Windows 右键菜单复制图片/另存为，成本极低 | **P2** |
| 列表/预览性能 | 首页预览卡（历史/稍后再看）复用与刷新键去重；避免重复 refresh key | commit `994151f97` `6ca38077a` `83be465c8` | 无 | **可参考**：列表 key 去重与局部刷新是通用问题 | **P3** |

---

## 5. 可吸收清单 · C. UI / 交互 / 功能（分专章）

> 以下三节分别由独立取证流程产出，均为"文件:行号 + commit"级证据。

### 5.1 弹幕系统与字体系统

> 前提修正：**PiliPlus 已有"合并弹幕"的基础实现**，但极其朴素——`lib/pages/danmaku/controller.dart:73-81` 只是按 `element.content` 字符串建 `HashMap` 计数（`uniques[element.content] ++`），一个 6 分钟分段内同文本即合并，无时间窗、无相似度、无字号变化；设置项也只是一个布尔开关（`lib/pages/setting/models/extra_settings.dart:268-274`，`SettingBoxKey.mergeDanmaku`）。PiliNara 把它换成了**完整引擎**。

| 项目 | PiliNara 做了什么（关键参数/算法） | 证据 | PiliPlus 有没有 | bili-rs 能否吸收 | 优先级 |
|---|---|---|---|---|---|
| 弹幕合并引擎（8 文件） | 独立纯 Dart 模块，声明改编自 **pakku.js**（`combine_worker.ts`/`scheduler.ts`/`repo-cpp/src/main.cpp`） | `lib/utils/danmaku_merge/{clusterer,normalizer,pinyin_encoder,similarity_matcher,worker_client,worker_entry,worker_models,models}.dart`（官方目录不存在） | **无** | **可以（算法层直接 Rust 化）** | **P1** |
| 文本归一化 | 去 `\r\n\t`+trim → 剥尾部标点（22 符号集，含 `♂♀` 与空格；全剥空则回退原串）→ 全角折半角（`_widthTable` ~96 项）→ 压缩连续空白 → 删 CJK 之间空格 → `^23{2,}$`→`23333`、`^6{3,}$`→`66666` | `normalizer.dart:5-28,37-133,135-168` | 无 | **最容易移植**：纯字符串/正则，零框架依赖 | **P1** |
| 拼音编码 | 资产 `assets/danmaku_merge/pinyin_dict.txt`（6763 行/139 KB，格式 `{0x554a, {1, 0}},`）+ `NOTICE.pakku`（源自 pakku.js，**GPL-3.0**）；Hanzi → 私用区 token `0xE000+primary`，多音字追加 secondary；ASCII 转小写；结果缓存使热循环同步 | `pinyin_encoder.dart:21-27,29-48,50-70`；`assets/danmaku_merge/*`；`pubspec.yaml:289-290` | 无 | 词典是纯数据可随包搬；**注意 GPL-3.0 许可传染性**（bili-rs 若引入该词典需评估许可） | **P2** |
| 相似度四级判定 | 顺序：exact → 字符 bag 距离 → 拼音 bag 距离（可选）→ 2-gram 余弦；先做 `\|Δlen\| ≤ maxDistance` 长度快筛 | `similarity_matcher.dart:16-80`（阈值判定在 35-36、47-48） | 无 | 可以：**用频次差 O(n) 近似替代编辑距离**（`:126-137`），无 DP 表 | **P1** |
| 距离阈值语义 | `minDanmakuSize = max(1, 2*maxDistance)`；短句按比例放宽：`distance < maxDistance*lenSum/minDanmakuSize`，否则 `distance ≤ maxDistance` | `similarity_matcher.dart:119-124` | 无 | 可以；**短句不再被固定阈值误拒**是关键修正 | **P1** |
| 2-gram 余弦 | `hashMod=1007`，`gram = prev*1007 + cur`，首尾环绕（从 `runes.last` 起手）；相似度返回整数百分 `floor(100*x*x/(y*z))`；仅当阈值 ≤100 时启用；复用已算 charDist 实现"无公共字符"短路 | `similarity_matcher.dart:10,64-77,82-96,139-169` | 无 | 可以：纯整数运算；预计算 gram 自点积 | **P1** |
| 聚类与时间窗 | 活动簇 `ListQueue` + `flushExpired`（`currentProgress - first.progress > windowMs` 才输出）；`crossMode=false` 时按 `mode` 分桶；exact-match HashMap 把精确重复降到 O(1) | `clusterer.dart:69-103,115-144`；commit `21dd17028` `1f3b3fb72` | 无 | 可以：分桶 + 哈希索引是通用优化 | **P1** |
| 段边界窥视 | 把下一段中 `progress < 本段 lastProgress + windowMs` 的弹幕作为 prefix 一起参与匹配（pakku next-chunk 的简化版） | `clusterer.dart:147-175` | 无 | 可以；**代价**：跨段刷屏仍可能漏并 | **P2** |
| 代表弹幕取值 | `count = peers.length`；时间取 `floor(len*percent/100)` 位（默认 20%）；文本取簇内最高频（同频取长度中位数）；`deepCopy()` 防污染 | `clusterer.dart:219-233,235-256`；commit `77f9850e2` | 无 | 可以；避免"总是取簇首导致弹幕提前" | **P1** |
| 合并白名单/例外 | `_isMergeable`：跳过自己、mode 8/9、`pool==1` 字幕、mode 7 高级、mode 4 底部 | `clusterer.dart:192-209` | 无 | 可以；字段来自 B 站 dm protobuf，语义通用 | **P1** |
| worker 与 IPC | 常驻单例 isolate（惰性启动 + `warmUp()` 与首个弹幕请求并行）；taskId→Completer；**IPC 用 Protobuf 二进制**（复用 `DmSegMobileReply().writeToBuffer()/fromBuffer()`，commit `2499084a4` 把逐 elem 的 15 字段 Map 序列化删掉 73 行） | `worker_client.dart:27-28,41-43,51-61,67-146,174`；`worker_entry.dart:65-68,81`；`worker_models.dart:20-21,84,99` | 无 | Rust 等价物 = 线程 + channel（协议可照搬）；注意 Dart 侧 `Uint8List` **仍是拷贝**，收益来自对象数/编解码而非零拷贝 | **P1** |
| 热路径性能 | 文本级 `preparedTextCache` + 预计算词频/gram 自点积（每唯一文本一次）；worker 启动时一次性同步解析拼音字典；worker 预热；in-flight 去重 | `models.dart:52-60`；`clusterer.dart:28-51`；`worker_entry.dart:27-28,58-61`；commit `93fbb3d5f` `860719546` | 无 | 可以；预计算 bag 是标准做法 | **P1** |
| 弹幕调度/预取重写 | **取消"链式下载整视频"**，改为播放头驱动的 +1/+2 段有界预取：`_prefetchLeadMs=30000`、段长 6 分钟、下载并发 2、current 插队头/prefetch 入队尾、预取失败 5s 冷却、连续 5 次标 missing 永久跳过、`_maxSegmentIndex` 由时长推出 | `controller.dart:61-65,358-378,385-406,413-494,471-486`（官方对应 `controller.dart:93-99` 直接请求） | **无** | 可以；**这是首屏延迟的主要来源，移植合并时必须一起搬** | **P1** |
| 合并调度与降级 | 段级 in-flight 去重；空段直接标记已合并；后继段未就绪则推迟；后继永久缺失时以空前缀合并；worker 抛错时上报并回落"存原始段" | `controller.dart:204-232,235-262,289-331` | 无 | 可以；**降级路径设计**是重点 | **P1** |
| 字号随数量放大 | `rate = (enlarge && count > threshold) ? log(count)/log(logBase) : 1.0`，`fontsize = round(15 * rate)`（15 为基准），视图侧再乘用户缩放后作为**单条 fontSize** 下发；`count > markThreshold` 才显示计数，位置 0=隐藏/2=尾部/其他=头部 | `controller.dart:69,341-346`；`view.dart:154-173,186-188`；`docs/danmaku_font_scaling.md:29-41`（含示例：10 条=1.43×、100 条=2.86×） | 无（官方 `view.dart:144` 只有 `count: e.count > 1 ? e.count : null`） | 可以（需渲染侧支持逐条 fontSize）；**改 logBase 比改门槛对曲线影响更大** | **P1** |
| 合并设置页与默认值 | 独立页 513 行：时间窗 5-40s、距离预设 0/3/5/8、cosine 预设 101/60/45/30、代表百分位 0-100、拼音/跨模式/跳过字幕/高级/底部开关、标记位置与门槛 1-20、字号放大开关+门槛 2-20+对数底 3-10、15 项重置。**默认值**：window=20s、maxDistance=5、maxCosine=45、representativePercent=20、usePinyin=true、crossMode=false、skipSubtitle=true、skipAdvanced=true、skipBottom=false、markPosition=2(尾部)、markThreshold=1、enlarge=true、enlargeThreshold=7、enlargeLogBase=7 | `lib/pages/setting/pages/danmaku_merge_setting.dart:15-27,88-372,396-441`；入口 `extra_settings.dart:279-300`；默认值 `storage_pref.dart:741-786` | 官方仅一个布尔开关（`extra_settings.dart:268-274`） | 可以：**默认值可直接照搬**，UI 只取参数语义 | **P1** |
| 高能进度条（本地高斯核） | 目标 400 采样点、最小步长 1000ms；6 分钟/段、并发 2 拉取 worker + 协作取消；`sigma = window/3`、截断 ±3σ；`window = 8000ms / sqrt(max(1,density/10))` clamp [2000,20000] 再 clamp 到 `duration*0.12`；权重 `sqrt(字符数)*(fontsize/25 clamp 0.7..2.5)^1.5`；归一化 `pow(value,0.8)`；[0.25,0.5,0.25] 卷积平滑（密度>50/min 两轮、>20/min 一轮）；排除 mode 8/9 | `lib/utils/danmaku_density_trend.dart:10-20,29-34,60-70,93-99,104-115,125-144,147-180` | 无（官方只有服务端 pbp 单一来源，`lib/pages/video/controller.dart:1313-1347`） | **可以（纯数学，直接 Rust 化）**：好处是**服务端数据缺失时仍可用** | **P1** |
| 高能条来源与回退 | 新增枚举 `DmChartSource`（禁用/官方优先/仅弹幕密度/只用官方）；官方失败且允许本地时回退；非法 cid/duration、全部请求失败、无有效弹幕、曲线全 0 一律返回 null | `lib/models/common/dm_chart_source.dart:4-32`；`danmaku_density_trend.dart:27,72-76,91`；`lib/pages/video/controller.dart:1798-1833` | 无 | 可以；编排逻辑（来源选择 + 全失败降级）可移植 | **P1** |
| 弹幕屏蔽列表导入/导出 | AppBar 增加导入/导出：导出扁平 JSON `[{id,type,filter,opened:true}]`；导入按 `(type,filter)` 做**双向对称同步**（官方多出的删、缺的加），提示"新增 N 条，删除 M 条" | `lib/pages/danmaku_block/view.dart:56-71`；`controller.dart:83-141` | 无（官方该 controller 仅 81 行） | 可以；**注意** `showImportExportDialog` 本身是上游既有能力，fork 只加了弹幕屏蔽的对接 | **P2** |
| 屏蔽正则校验 / 失效规则提示 | **本项不成立**：该目录 fork 改动只有 controller +60 / view +19，无正则校验、无失效规则跳过提示（`git diff 32538c4d7..main --stat lib/pages/danmaku_block/`；grep `RegExp\|失效\|校验` 无命中） | — | 官方 `danmaku_block/view.dart:164` 有同款提示文案 | 无需吸收（已消除一个伪需求） | — |
| 直播弹幕屏蔽 | 仅 1 行语义变更：`updateBlockRules(keywordList.rawValue)` → `keywordList`（适配 canvas_danmaku fork 新签名） | `lib/pages/live_dm_block/controller.dart:49`（diff 4 行） | 官方为 `keywordList.rawValue` | 无算法可吸收 | — |
| 字体导入池 | `customFonts = Pref.customAppFont`（`Map<族名,绝对路径>`），显示名单独存 `customAppFontNames`；`pickFonts()` 多选、逐个落盘（不并发）、只索引不装载；只装载"在用 appFont + 独立弹幕字体"；并发装载合并、失败不留脏记录 | `lib/utils/font_utils.dart:28-47,53-56,85-119,126-179`；`storage_pref.dart:1672-1686` | 无（官方 `font_utils.dart:56` 是单文件 `customFont.otf`，`pickFonts` 返回 `Map<族名,bytes>` 并立即装载，`:90-113`） | **可以（思路）**：bili-rs 的"字体池"可迁到 DirectWrite/WinUI FontFamily 注册；**注意 bili-rs 曾移除字体设置**（见 git `2b698f5`），若重做可直接照抄此结构 | **P2** |
| 内容哈希去重 | 族名 = `custom_font_<sha1 前16位>`；同内容重复导入复用旧条目并删临时文件；扩展名白名单 ttf/ttc/otf；先写 `.importing-<ts>` 再 rename | `font_utils.dart:43,28,183-246` | 无（官方族名 `<时间戳>/<文件名>`，无去重） | 可以（sha1 → Rust `sha1`/`blake3` 任选） | **P2** |
| ttc / 字体内部名解析 | 支持 ttc 集合（`_kFontExts` 含 ttc，改用 `dart:ui loadFontFromList`，`FontNameParser` 显式处理 `ttcf` 头并把表偏移当绝对偏移）；按需只读表目录 + `name` 表（不整文件入内存）；nameID 4>16>1 分档 300/200/100，语言同档加权（Win 0x0804 +50 / 0x0404 等 +40 / 0x0409 +30；Mac 33 +45 / 19 +35 / 0 +25）→ 中文名优先；Mac Roman 仅接受 ASCII；族名剔除 `/` 与控制字符、限长 64 | `font_utils.dart:28,116,219-246`；`lib/utils/font_name_parser.dart:9-30,41-47,95-160,162-194`；commit `2d94f95f5` `17519bba5` | 无（官方 `font_utils.dart:26` 已含 ttc 但无 name 表解析；无 `font_name_parser.dart`） | **`font_name_parser.dart` 是纯字节解析，可 1:1 Rust 化**（读 sfnt 表目录 + name 表）；Windows 上还可直接用 DirectWrite 拿字体名，两种方案可选 | **P2** |
| 字体迁移白屏（根因） | 族名必须纯 ASCII 且**显示名与族名解耦**：曾用 `<哈希>/<显示名>`，`/` 与 Flutter `packages/<包名>/<族名>` 约定冲突，迁移后选中即白屏 | commit `69305d644`（message 含复现路径与根因）；`font_utils.dart:43` | 无 | **警示价值 > 移植价值**：Windows/WinUI 侧同样需要"显示名/内部名/文件路径"三者解耦 | **P2** |
| 启动与迁移健壮性 | `init()` 外层 10s 超时吞异常（注释："init 在 main 的 Future.wait 里，抛错会白屏"）+ 装载 2s 超时（超时不取消、后台继续）；迁移旧键进池、改写选中项、删旧键与旧目录；启动剔除丢失条目、清理孤儿文件、移除在用字体立即回落 | `font_utils.dart:53-82,278-309,312-324,335-435`；`main.dart:106-111`（官方为 `?FontUtils.init()`） | 无 | 可以；**"启动期初始化不要阻断主流程"是通用教训** | **P2** |
| 弹幕字体与应用字体共用池 | 两个导入按钮共用 `FontUtils.pickFonts()`，只决定把"应用字体/弹幕字体"哪一项指向新字体；新增三态枚举 `DanmakuFontSyncMode{global,system,custom}` 并把实际 `fontFamily` 注入弹幕渲染选项 | `lib/pages/setting/pages/font_setting.dart:146-160,397-444`；`lib/models/common/danmaku/danmaku_font_sync_mode.dart:1-10`；`danmaku_options.dart:31-38,51`；commit `6957e3b34` | 无 | 可以：Erika 已有 `erika_presenter_set_danmaku_font(family, file_path)`，宿主只需决定传哪个 family | **P2** |
| 调试工具（可直接复用） | `tool/danmaku_merge_debug.dart`（207 行纯 Dart CLI，无 Flutter import）：`compare <句A> <句B>` 打印归一化/距离/命中原因；`merge <文件>` 对本地弹幕文件跑完整合并 | `tool/danmaku_merge_debug.dart:13-59`；commit `484becd4f` | 无 | **可以**：Rust 化合并算法时先照此写一个 CLI 对拍工具，是低成本高收益的验证路径 | **P1**（作为验证手段） |

**§5.1 移植优先级**：`normalizer` / `similarity_matcher` / `clusterer` / `density_trend` / `font_name_parser` 五块是**纯算法，可直接 Rust 化并可对拍**；`worker isolate`（→ 线程+channel）、`dart:ui loadFontFromList`（→ DirectWrite/GDI 注册）、FFI 系统字体枚举属平台层，需要在 windows-reactor 侧另找等价物。

### 5.2 离线缓存 / AI / 直播 / 系统媒体控制 / 登录

| 项目 | PiliNara 做了什么（关键参数/默认值） | 证据 | PiliPlus 有没有 | bili-rs 能否吸收 | 优先级 |
|---|---|---|---|---|---|
| **Windows 系统媒体控制（SMTC）** | 引入 `audio_service_win`（Starfallan fork）实现 Windows SMTC：播放/暂停、上一集/下一集、快进/快退；封面**本地文件优先**；系统媒体弹窗不加载 WebP → 封面 URL 换 `.jpg` 变体；上下集按钮**按可用性动态显示** | 依赖声明 `pubspec.yaml:45-47`（另 `audio_service_mpris: 1.0.0-beta.2` 供 Linux）；接线 `lib/main.dart:122,132,134,144` → `lib/services/service_locator.dart:7-11`（`initAudioService()`）；handler `lib/services/audio_handler.dart:43`（`VideoPlayerServiceHandler extends BaseAudioHandler with SeekHandler`）、`:92,119`（skipToNext/Previous）、`:171`（setMediaItem）、`:233,248,279,282`（`if (!isLive && hasEpisodes) MediaControl.skipToPrevious/skipToNext`）、`:321-325`（`.webp`→`.jpg`）、`:331-408`（多分支构造 MediaItem）；commit `a8ae6a7e6` `a24dc44b4` `0c7f02c2a` `651c9be86` `ce1b29f3b` | **无**（`audio_service_win` 为新增依赖；上游 README 未声称 Windows SMTC） | **可以且高价值（Windows 专有）**：等价物是 WinRT `Windows.Media.SystemMediaTransportControls` + `SystemMediaTransportControlsDisplayUpdater`（windows-rs 可用）。**三个可抄的坑**：①封面必须用系统支持的格式（B 站 WebP 要换 jpg）；②上一集/下一集按钮必须按"是否真有下一集"动态启停（多P/合集/播放列表）；③封面本地缓存优先（避免每次拉网） | **P1** |
| **离线缓存体系重构** | 新增 `DownloadCollectionService`（502 行）：文件夹 CRUD（创建/重命名/删除/排序）、视频批量归类/移出、全局与文件夹内手动排序、**"继续播放上次播放的视频"**（`updateLastLocalPlayed` / `clearLastLocalPlayedIfCid` + `_isContinueProgress`）、季/合集自动分组（`ensureAutoFolder`）、自定义标题修复 | `lib/services/download/download_collection_service.dart:12,87,114,117,306,353,366,373,381,389,398,410,438,452`；`lib/models_new/download/download_collection.dart`(163 行)、`playback_meta.dart`(194 行)；页面 `lib/pages/download/folder/view.dart`(310 行)、`folder/controller.dart`(61)、`folder_manage/view.dart`(122)、`sort/view.dart`(91)、`utils/cache_export.dart`(93)、`utils/cache_delete_confirm.dart`(326)、`widgets/folder_card.dart`(134)、`folder_dialog.dart`(141)；commit `1b13a6a43` `e37b6ea9c` `66cf9457f` `1f531b674` `e3bef668b` | 无（文件全部不存在） | **不是"优化吸收"而是"新功能"**：bili-rs 目前**没有任何视频下载/离线缓存**（`grep download` 只命中图片缓存）。若要吸收，建议先做最小闭环（下载 → 离线播放 → 进度记忆），再叠加文件夹/排序/导出 | **P2** |
| 离线播放元数据持久化 | 缓存离线播放元数据以恢复**章节进度条**与 **SponsorBlock 跳过片段** | `lib/models_new/download/playback_meta.dart`；commit `fb77c00a9` | 无 | 可以：bili-rs 已有 SponsorBlock 与章节概念，离线场景同样需要"元数据随文件存" | **P2** |
| CC 字幕下载与离线播放 | 离线缓存视频支持下载 CC 字幕并在离线播放时加载 | commit `23576439b` | 无 | 可以：Erika 支持外部字幕轨，离线加载 VTT 即可 | **P2** |
| 导出缓存到公共目录 / 删除确认 | 导出单个或批量多选到公共 Download 目录（**仅 Android**）；文件夹级缓存删除确认对话框 | commit `e1b5eb175` `e37b6ea9c`；`utils/cache_export.dart`、`utils/cache_delete_confirm.dart` | 无 | **部分排除**：Android SAF 导出路径不适用；但"批量删除前确认 + 显示占用"的交互对 Windows 同样适用 | **P3** |
| **AI 字幕分析（OpenAI 兼容）** | 自定义 API 地址/Key/模型；**地址语义"所见即所得"**（不再自动拼 `/v1`，只补 `/models` 与 `/chat/completions`）；模型列表拉取与缓存；系统提示词 + 对话状态机；时间戳解析（自定义 InlineSyntax）与**点击跳转播放**；无字幕**柔性降级**；对话持久化与模板预设；总开关控制视频页 AI 按钮显示；请求失败显示实际 URL 并写错误日志 | `lib/services/ai_chat/ai_chat_service.dart:24,36,38-49,125-129,158-173`；页面 `lib/pages/ai_chat/{controller,models,view}.dart`；设置 `lib/pages/setting/ai_setting/{controller,view}.dart`；依赖 `pubspec.yaml`（`markdown` / `flutter_markdown_plus` / `flutter_markdown_plus_latex`）；commit `b3d92efc6` `90ebb066f` `596c6470c` `4f31c1a9f` `c94bcc1bd` `a1eb1bd29` `767cccac0` `66b6f71b1` `8524b5d5b` | 无 | **可以（但依赖产品取舍）**：需要 ①HTTP 客户端（有）②Markdown 渲染（WinUI `RichTextBlock`/WebView2）③字幕全文（Erika 字幕轨可读）。**最值得抄的是三个设计**：地址"所见即所得"、无字幕时的柔性降级、时间戳点击跳转 | **P2** |
| 直播：粉丝勋章佩戴 | 直播输入面板新增勋章按钮，MD3E 面板展示勋章列表（自动分页），支持佩戴/取消佩戴 | `lib/pages/live_room/fans_medal/view.dart`(422 行)；`lib/models_new/live/live_fans_medal/{data,item,medal}.dart`；commit `9f80e5c40` | 无（上游只有勋章展示，`fans_medal/view.dart` 不存在） | 可以：bili-rs 有直播窗口与登录态，接口层（bpi-rs）需确认是否有勋章接口 | **P2** |
| 直播心跳（粉丝团亲密度） | 新增直播心跳定时器（对齐 `Constants.appKey`、30s 间隔修正），用于粉丝团亲密度积累；定时器移入 `LiveHttp` 静态字段以修复 PiP 关闭后残留 | commit `3e6ac7fc0` `f7eddb53f` `aa7807e80` `b3ffd504d`（UA 对齐平板端） | 无（上游只有观看心跳 `/x/click-interface/web/heartbeat`，`lib/http/api.dart:274`） | 可以：注意"定时器归属"——放全局静态会让 PiP/后台残留，bili-rs 应随播放会话生命周期管理 | **P2** |
| 直播 SC 卡片时间显示 | 超级聊天（SuperChat）卡片显示发送时间，按 SC 显示模式控制（默认仅常驻模式显示）；倒计时与时间戳合并居右 | `lib/models/common/super_chat_time_type.dart`；commit `87531bd46` `7bb198a90` | 无 | 可以 | **P3** |
| 直播 DLNA 投屏 + HLS 优先 | 直播页新增 DLNA 投屏入口，**优先使用 HLS 播放源**提升兼容性 | commit `f072245d7` `c7b7ea44c` | 上游有 DLNA 页面（`lib/pages/dlna/view.dart`），直播投屏为新增 | 可以但优先级低（Windows 桌面投屏需求弱） | **P3** |
| 直播弹幕细节 | 输入框回车改为发送而非换行；弹幕列表自动滚动异常与后台切回停更修复；特殊表情按类分类显示；弹幕列表消息数量上限 | commit `5dca4c614` `f87992b17` `b3df7f782` `05cfb595d` | 部分（消息上限为上游改动） | 可以：bili-rs 有直播弹幕 WS（`src/api/live.rs`），"回车发送 + 列表自动滚动 + 消息上限"都是必须处理的 | **P2** |
| 第三方 Web 登录 + 写操作 fallback | 新增 `web_login_view.dart`（第三方网页登录）；手动 cookie 导入与 web 登录校验**分离**；点赞/投币在仅有 Cookie 时增加 fallback 路径 | `lib/pages/login/web_login_view.dart`(263 行)；`lib/pages/login/controller.dart`(+167/−31)；commit `4532dfba9` `f87e53e7e` `6ddf0b12b` `cef0e79a3` | 无 | **部分可以**：bili-rs 用 TV 扫码 + 短信登录，且**无 cookie 自动刷新**（`.investigation/summary.md` 已标风险）；可吸收的是"写操作在缺 access_token 时退回 cookie-only 请求"的降级思路 | **P2** |
| 电量/充电状态显示 | 播放器顶部显示电池充电状态并随系统更新 | `lib/pages/video/widgets/header_control.dart`；commit `d089b638c` | 无 | 可做但价值低（笔记本场景）；Windows 用 `GetSystemPowerStatus` 成本很低 | **P3** |
| 多账号下的进度/番剧隔离修复 | 多账号配置下"回到上次观看位置"、番剧缓存误报"需要大会员"等修复 | commit `97884a6e2` `8abb8fb3b` `93d6efbcb` `c8a1249a4` | 无（上游有多账号但无这些修复） | 可以：bili-rs 已有多账号（`src/app.rs:345`），**进度与缓存必须按账号隔离**是同类坑 | **P2** |
| 更新检查体验 | 支持检测预发布版本；"不再提醒"改为**按版本跳过**（`skipVersion`）；安卓端更新支持架构自动识别与精准下载 | commit `72e1f6e50` `746774a4b`；设置键 `preReleaseUpdate` `skipVersion` | 无 | 可以（"按版本跳过"比"永远不再提醒"更合理） | **P3** |
| 分享增强 | 桌面端视频/音频分享对话框也显示"分享视频"选项（复制标题+UP主+链接） | commit `03305822f` | 无 | 可以 | **P3** |

#### 5.2.1 专项取证补充（下载 / AI / 直播 / 媒体控制 / 登录的细部）

> 以下为第二轮专项取证结果，用于修正与加深上表：**更正一处**——SMTC 的接线点不是 `service_locator.dart`（该文件自 fork 起未改，仅 11 行），真正的新增是 `lib/main.dart:124-132` 的 **Windows 分支新增 `await setupServiceLocator()`**（上游 Windows 分支只初始化 WebViewEnvironment）；`setupServiceLocator()` 内部依旧只是 `initAudioService()` + `AudioSessionHandler()`。

**（1）离线缓存 / 下载 —— 细部**

| 细项 | 结论（含参数/阈值） | 证据 |
|---|---|---|
| 文件夹 = **关联**而非归属 | `DownloadFolder.videoCids` 只存 cid 列表，同一 cid 可属多个文件夹；删除文件夹/移出都**只删关联**，缓存文件独立存在（UI 文案反复强调这点） | `lib/models_new/download/download_collection.dart:5-41`；`lib/pages/download/folder/view.dart:135`；`utils/cache_delete_confirm.dart:40,106` |
| 排序存"差异最小集" | `allVideoOrder` 只存被判过序的 cid；`_orderEntries(missingFirst: true)` 让**新下载项永远排最前**；缓存失效在 `_syncWithDownloads` 中裁剪 | `services/download/download_collection_service.dart:206-241,373-408,489-501` |
| 继续播放 = **可失效状态** | `resolveLastLocalPlayed()` 三重校验：条目存在且 `isCompleted`、目录存在、`watchProgress > 5000ms` 且 `< 时长-400ms`；任一失败**静默删记录**。FAB 仅在"全部视频"页且非多选时显示，打开后 400ms 延后刷新 | `collection_service.dart:16-17,82-173`；`pages/download/view.dart:182-207,379-413`；`pages/video/controller.dart:345-381` |
| 自动归类（UGC 合集季） | `sourceKey='ugc-season:$seasonId'`、title=合集标题；下载完成回调 → `ensureAutoFolder`；**排队中的下载也保留季关联** | `pages/video/download_panel/view.dart:72-83,301-322`；`download_service.dart:47-50,181-182,728`；`collection_service.dart:62-77,313-331` |
| 自定义标题保护 | `_markExistingCustomTitles()`：源标题集合不含当前标题 → 标 `isCustomTitle=true`，用户改名后自动同步不再覆盖 | `collection_service.dart:175-204,353-364` |
| 双向清理语义 | "移出文件夹" vs "同时删缓存"双选项；删缓存前提示**还被其他几个文件夹引用**；失败项保留并 toast 计数 | `utils/cache_delete_confirm.dart:13-124` |
| 按文件夹顺序播放 | `DownloadVideoPlayContext{scope(all/folder), folderId}` 经**路由参数**透传；播放列表解析：folder=文件夹内手动序 / all=全局序 / 无 context=缓存时间倒序 | `download_collection.dart:48-91`；`utils/open_download_entry.dart:6-26`；`pages/video/introduction/local/controller.dart:62-79` |
| 离线元数据 = "下载时预取、播放时回填" | `playback_meta.json`(version 1) 含 `chapters`（`viewPoints` 且 `first.type==2`，秒→毫秒）、`sponsor_block`、`clip_info`（各带 `fetched_at`）；**空 meta 文件会被删除**；播放时章节 end 归一到 duration，PGC 优先 clipInfo | `models_new/download/playback_meta.dart:1-194`；`download_service.dart:469-568,604`；`pages/video/controller.dart:1321-1390` |
| 离线字幕 | 下载完成后 `unawaited(_downloadSubtitles)` → 写 `subtitles/{lan}.vtt` + `index.json`（AI 字幕 `type=1` 且 lan_doc 去掉尾部"（AI）"）；播放时 `_loadFileSubtitles()` 直接喂本地 vtt 路径（不下载），沿用四态字幕偏好；切 P/换视频先清副字幕残留 | `download_service.dart:368-444,614`；`utils/path_utils.dart:21-25`；`pages/video/controller.dart:1392-1444,1000-1004` |
| 弹幕下载加锁 | 新增 `_danmakuLock = Lock()`，`downloadDanmaku` 整体 synchronized，避免批量 `Future.wait` 打爆并发上限 | `download_service.dart:47,324` |
| **可改进点（反向吸收）** | ①字幕下载是**无条件副作用**（无用户开关）；②`Future.wait` 对全部字幕并发拉取**无上限**。bili-rs 若做离线字幕应加开关 + 并发上限 | 同上 |
| 导出（Android 专有） | `_exportBasePath='/storage/emulated/0/Download/PiliNara'`、`_sanitizeDirName` 过滤 `[\\/:*?"<>\|]` 并拼 `_$avid`、保留 `c_{cid}` 子层、写 `.nomedia`、增量拷贝（大小差 >1024B 或目标更旧才重拷）、批量导出带 `(i/total)` 进度；UI 由 `Platform.isAndroid` 门控 | `download_service.dart:814-908`；`utils/cache_export.dart:9-41`；`detail/widgets/item.dart:523-543`；`view.dart:475,486` |

**（2）AI 字幕分析 —— 细部**

| 细项 | 结论（含参数/阈值） | 证据 |
|---|---|---|
| 地址与鉴权 | base url 由用户填到**版本路径为止**（`/v1`、`/v1beta/openai`、`/api/v3` 不自动补），代码只补 `/models`、`/chat/completions`；`Authorization: Bearer <key>`（key 空则不发）；超时：模型列表 30s、聊天流 10min、默认 60s | `services/ai_chat/ai_chat_service.dart:37-56,125-181` |
| 流式解析与失败诊断 | 逐行 SSE：只处理 `data:`、`[DONE]` 结束、取 `choices[0].delta.content`；记录 `sawData`，**200 但非 SSE**（地址填错返回 HTML）时抛带 `content-type` + 前 300 字符的异常，避免静默空回复 | `ai_chat_service.dart:183-226` |
| 错误可读化 | `AiApiException(url,statusCode,detail)` → `请求 $url 出错（HTTP xxx）：…`；优先取 OpenAI 风格 `error.message`；Dio 异常分类翻译（连接超时/证书校验失败/已取消）；统一落错误日志 | `ai_chat_service.dart:9-123` |
| 双系统提示词 | A=无视频上下文（涉及视频内容时提示点"载入上下文"）；B=已关联上下文（中文+Markdown；时间点**必须** `[mm:ss]`/`[hh:mm:ss]` 且前后留空格；禁止反引号包裹；超出范围的概念要主动补通用知识并前置声明；无字幕时必须前置 ⚠️ 提示且不得捏造） | `pages/ai_chat/controller.dart:23-41,187-197` |
| 上下文注入方式 | 上下文（标题+简介+字幕）作为**独立第二条 system 消息**注入，历史从 `_contextLoadIndex` 截断 → 目的是**命中上游前缀缓存**；字幕预处理：逐条加时间前缀、正则剔除填充词（嗯/啊/额/那个/就是说/反正就是/说实话…）、塌缩 3+ 连续空行；`isTooLong = text.length > 20000` | `controller.dart:112-123,199-214`；`lib/http/video.dart:906-943` |
| 无字幕柔性降级（3 层） | ①无字幕时注入 `## 字幕内容 【警告：当前视频未提供字幕数据】`（**保留缺失信号**而非省略整段）；②本地气泡提示分析深度受限；③系统提示词硬约束不得捏造；字幕拉取失败则 abort 且不置 `hasVideoContext` | `controller.dart:83-105,115-121,38-41` |
| 时间戳正则（可直接复用） | `(?<![.\d])(?:\[\|［\|【\|\()?(\d{1,2})[：:](\d{2})(?:[：:](\d{2}))?(?:\]\|］\|】\|\))?(?![.\d])`；**前后否定环防误匹配 IP/URL**（`192.168.1.1:80`）；支持全角冒号/括号；分秒 >59 直接放弃匹配；渲染为主题色可点文本 → `seekTo`，超时长先 toast | `pages/ai_chat/view.dart:709-766`，跳转 `:644-659` |
| 模板预设 | 内置"概貌总结"（核心主旨/高光时刻/时间线速览，条目 `[mm:ss]` 开头）与"详细分析"（章节 `[开始] - [结束]`、深度提取、全程时间戳锚定）；`getTemplates()` 每次读取**强制同步内置文本**、删除废弃模板、补缺失项；用户可增删改 + 拖拽排序 + 恢复默认 | `ai_chat_service.dart:231-291`；`pages/setting/ai_setting/controller.dart:83-113` |
| 持久化范围 | **只有模板**持久化（`aiPromptTemplates` JSON）+ 模型列表缓存（1 小时 TTL）；**对话消息纯内存**，清空页面即丢 | `storage_pref.dart`；`ai_setting/controller.dart:42-49`；`ai_chat/controller.dart:12,239-246` |
| 总开关 | `Pref.enableAiChat` **默认 false**；详情页操作栏 `if (Pref.enableAiChat)` 才渲染 AI 按钮；设置副标题"关闭后视频详情页不再显示 AI 按钮" | `storage_pref.dart:1582-1586`；`pages/video/introduction/ugc/view.dart:546-553`；`extra_settings.dart:108-111` |

**（3）直播增强 —— 细部**

| 细项 | 结论（含参数） | 证据 |
|---|---|---|
| 心跳实现 | 静态 `Timer.periodic(60s)`；会话级 UUIDv4 + `click_id`，`seq_id` 自增；随机串长度/大小写固定（`buvid` 37 位大写、`gu_id` 43 位小写、`visit_id` 32 位小写）；固定参数 platform=android / parent_id=6 / area_id=283 / secret_key=`axoaadsffcazxksectbbb` / watch_time=60 / up_level=40 / jump_from=30000；`client_sign` 是**五段哈希链** = SHA-512→SHA3-512→SHA-384→SHA3-384→BLAKE2b-512；再叠 AppSign + access_key；`onClose` **无条件取消**（小窗不清理其他资源但必须停心跳，否则 PiP 关闭后残留） | `lib/http/live.dart:781-905`；`pages/live_room/controller.dart:322-324,676-681`；commit `3e6ac7fc0` `f7eddb53f` `aa7807e80` |
| 粉丝勋章分页防御 | 5 条停止条件：`hasMore != true`、`nextPage` 不回退、已加载 ≥ `total_number`、页码上限 20、空页终止；另有 `medalId` 去重、不满屏主动补页、`wearingStatus==1` 判佩戴；底部 MD3 面板（宽 450，竖屏 0.5 屏高/横屏 1.0） | `lib/http/live.dart:939-1015`；`pages/live_room/controller.dart:142-159,979-1140`；`fans_medal/view.dart:11-250` |
| SC 时间显示 | `SuperChatTimeType{whenPersist, always, disable}` **默认 whenPersist**；倒计时与时间戳合并居右；`HH:mm:ss`；颜色 `backgroundPriceColor` alpha 0.6、字号 11 | `lib/models/common/super_chat_time_type.dart:1-9`；`superchat/superchat_card.dart:30-37,146-160`；`storage_pref.dart:1471-1474` |
| DLNA 打分（含"为什么"） | **只接受 HLS**（协议含 hls 或 URL 含 .m3u8）；打分：ts +40 / fmp4 +20 / avc,h264 +30 / hevc −20 / av1 −30 / 当前 qn +10 / 当前线路 +5；注释给出根因：「实测 http_stream 协议投屏会报版权问题，HLS 无此问题」 | `pages/live_room/controller.dart:412-486,500-515` |
| 弹幕滚动/后台停更修复 | ①`scrollToBottom()` 开头加 `if (!scrollController.hasClients) return;`——小窗期间无 clients 仍进 500ms 节流会**污染全局节流冷却**；②`resumed` 时 `startLiveTimer()..closeLiveMsg()..startLiveMsg()`——后台断 WS 后内部 inactive 但引用非 null，`startLiveMsg` 会跳过重连 | `controller.dart:546-552`；`view.dart:404-410`；commit `f87992b17` |
| 特殊表情三类 | `BaseEmote` 增加 `isUpower`(`upower_*`)/`isRoom`(`room_*`)；渲染：upower 固定 162px/dpr、official 原始尺寸 ×1.25、其余原始尺寸/dpr | `models_new/live/live_danmaku/live_emote.dart:6-8`；`widgets/chat_panel.dart:237-252` |
| 直播搜索签名 | 改用 `'${Api.liveSearch}?${AppSign.makeQuery(params)}'` 拼 URL，绕过 Dio 把空格编码成 `+` 的问题（签名用 `%20`，必须一致） | `lib/http/live.dart:487-495` |

**（4）系统媒体控制 —— 细部**

| 细项 | 结论 | 证据 |
|---|---|---|
| 上/下一集能力探测 | `_hasEpisodes()` **四级 try 探测**（AudioController → Ugc → Pgc → Local）：Audio 看 `playlist` 非空、Ugc 看 `ugcSeason!=null \|\| pages.length>1 \|\| isPlayAll`、Pgc 恒 true、Local 看 `list.length>1`；`controls`/`systemActions`/`androidCompactActionIndices` **三处同步**按 `!isLive && hasEpisodes` 插入；compact 以 play/pause 为中心取 ±1，越界回落 `[0,1,2]`；`skipToNext/Previous` 也是四级 fallback 链 | `audio_handler.dart:182-206,230-285,91-143` |
| 会话清理三件套 | `_clearCallbacks()`（5 回调置 null）、`_emitIdleState()`（若已 idle 先补发 `completed` 再发 `idle`，用于让系统停止）、`_clearCurrentSession({clearItems})`（`mediaItem.add(null)` + 可选清 items + 清 heroTag + 清回调 + 发 idle）；`onVideoDetailDispose(herotag)` 只清本 tag 且 `clearItems:false` | `audio_handler.dart:54-89,405-424`；调用点 `pages/video/introduction/local/controller.dart:52`、`pages/video/view.dart:812,3026`、`plugin/pl_player/controller.dart:2549`；commit `444b581e5` |
| 平台面收窄（正面范例） | 全部媒体控制逻辑中只有两处平台判断：`main.dart` 的 Windows/Linux 分支 + `audio_handler.getUri()` 的 webp→jpg；controls 组装与会话清理**完全平台无关** | `lib/main.dart:124-144`；`audio_handler.dart:320-328,386-399` |
| 依赖替换 | `media_kit*` 全家从 `My-Responsitories` 换到 `Starfallan` fork（含 `libs/windows/media_kit_libs_windows_video`） | `pubspec.yaml:45-49,204-237` |

**（5）登录 —— 细部**

| 细项 | 结论 | 证据 |
|---|---|---|
| Web 登录本质 | 加载 `passport.bilibili.com/h5-app/passport/login` + 注入**桌面 Chrome 120 完整指纹脚本**（Navigator.userAgent/platform/vendor/maxTouchPoints/webdriver/userAgentData 含 `getHighEntropyValues`）+ 外部 scheme 白名单 `{mqqapi,wtloginmqq,weixin,wechat,sinaweibo}` 弹确认；三重检测（`onLoadStop` / `onUpdateVisitedHistory` / `resumed`）+ 手动"检测登录"按钮。**仅 Android**，其余平台显示"网页登录仅支持 Android APK" | `pages/login/web_login_view.dart:12-263`（指纹脚本 43-101、scheme 103-109,193-203） |
| 必需 Cookie 白名单 | `_requiredWebLoginCookies = {'SESSDATA','DedeUserID','bili_jct'}`，缺任一项即失败；CookieManager 依次查 `www.bilibili.com`/`passport.bilibili.com`/`api.bilibili.com` 按 name 合并去重 | `pages/login/controller.dart:56-60,253-303` |
| 两条可复用设计 | ①"手动导入"与"Web 自动检测"共用同一套步骤（`_cookieMapFromText` → `_verifyCookieAccount` → `_persistCookieAccount`），并把**"登录失效"与"请求失败"两类 toast 分离**，避免网络错误被误报为登录失效；②`_isImportingWebLogin` 重入保护 | `controller.dart:171-252,759-775`；commit `6ddf0b12b` |
| Cookie-only fallback 的坑 | 有 `access_key` 走 App 接口，否则回退 Web 接口（附 `origin`/`referer`/`user-agent: BrowserUa.pc`）。**点赞语义反转**：App `like` 0=已赞/1=取消；Web `like` **1=赞、2=取消**——只换 URL 不换参数值会导致"取消点赞变点赞"。`csrf` 仅在无 access_key 时携带 | `lib/http/video.dart:381-405,473-495`；`lib/http/api.dart:51,83`；commit `cef0e79a3` |

**§5.2 设计要点速记（追加）**

7. **文件夹是"关联"不是"归属"**：`folder.videoCids` 只存 cid，删除文件夹/移出只删关联，缓存文件独立——移植时必须保持这个解耦，否则"文件夹删了文件也没了"。
8. **顺序表只存差异**：`allVideoOrder` 只存判过序的 cid，新下载项 `missingFirst` 排最前，失效项在同步时裁剪——避免"顺序表无限增长 + 新项乱插"的腐化。
9. **"继续播放"是可失效状态**：三重校验（条目完成/目录存在/进度 >5000ms 且距结尾 >400ms）任一失败就删记录；宁可没有按钮，也不给错误入口。
10. **离线元数据"下载时预取、播放时回填"**：章节/SponsorBlock 在下载阶段落盘，播放期**零网络请求**；空 meta 文件主动删除，避免空壳污染恢复逻辑。
11. **AI 上下文隔离**：视频上下文作为**独立第二条 system 消息**、历史在载入点截断——为命中上游前缀缓存；防御幻觉用"缺失标记"（`【警告：当前视频未提供字幕数据】`）而非省略整段。
12. **时间戳正则的否定环是必要防护**：`(?<![.\d])…(?![.\d])` 防 IP/URL 误匹配，分秒 >59 放弃匹配；这段正则可直接用于任何"播放器内 Markdown"。
13. **心跳/定时器必须绑定会话生命周期**：PiliNara 的心跳是静态 Timer + `onClose` 无条件取消（小窗可以不做其他清理，但心跳必须停）——bili-rs 的播放/直播会话应沿用同一原则。
14. **不可信后端的分页要有冗余停止条件**：勋章面板 5 条停止（hasMore / 页码不回退 / 总数达成 / 页码上限 / 空页）+ id 去重，值得原样照搬。
15. **媒体控制能力探测要"探测不到就不显示按钮"**：同一会话在不同播放模式下属于不同类型（Audio/Ugc/Pgc/Local），逐类型 try 探测并降级，而不是提前判空或维护注册表。
16. **Cookie-only 写操作要注意语义反转**（点赞 App 0/1 vs Web 1/2），照搬"降级路径"时必须同步核对参数取值。

1. **SMTC 是 Windows 端最高性价比的"系统集成"**：接上就能在系统媒体弹窗/键盘媒体键/耳机按键控制播放，PiliNara 的三条经验（封面格式、上下集按钮动态启停、本地封面优先）直接可用。
2. **离线缓存是"新产品面"而非"优化"**：PiliNara 用 502 行集合服务把"下载条目"升级为"可编排的媒体库"（文件夹 + 排序 + 归类 + 上次播放），bili-rs 若做，建议先做最小闭环再做编排层。
3. **离线元数据要随文件持久化**（章节/SponsorBlock/进度），否则离线播放会退化成"无标记的裸视频"。
4. **AI 的三条关键设计**：API 地址"所见即所得"（不擅自拼 `/v1`）、无字幕时柔性降级（不要直接报错）、时间戳可点击跳转（把"总结"变成"可导航"）。
5. **直播心跳/定时器的归属**是易错点：PiliNara 把心跳 Timer 从实例挪到静态字段、又修了"PiP 关闭后残留"，说明定时器必须绑定播放会话生命周期（bili-rs 同理）。
6. **写操作降级**：只有 Cookie 没有 access_token 时，点赞/投币仍可走 fallback 路径——bili-rs 的登录态设计（TV access_token）反而更容易缺 token，值得抄这条降级。

### 5.3 过滤体系 / 备注 / 搜索 / 我的页 / 设置页信息架构 / UI 风格

| 项目 | PiliNara 做了什么（关键规则/默认值） | 证据 | PiliPlus 有没有 | bili-rs 能否吸收 | 优先级 |
|---|---|---|---|---|---|
| **推荐过滤条件全集** | 标题关键词、UP 名称关键词、分区关键词、时长(0/30/60/90/120s)、播放量(0/50/100/500/1000)、点赞率(0-4%)、屏蔽用户(带名)、已关注豁免、屏蔽无权查看 | `lib/pages/setting/models/recommend_settings.dart:57-163` | 部分：上游仅时长/播放量/点赞率/已关注豁免（`PiliPlus/lib/utils/recommend_filter.dart:1-39`） | 可以：纯数据层逻辑，预设档位可照搬 | **P1** |
| **屏蔽优先级（三处统一）** | **黑名单 > 白名单 > 已关注豁免 > 常规过滤**；`filterAll` 不含 isFollowed 判断 | `lib/utils/recommend_filter.dart:31-44,72-92` | 无（上游无黑白名单概念） | 可以：这是全篇最值得抄的"规则可预期"设计 | **P1** |
| 过滤器作用域开关 | 各自独立开关，默认：相关视频=true、热门=false、分区=false、搜索=false（搜索只跑标题+用户） | `lib/pages/setting/models/recommend_settings.dart:164-195`；`storage_pref.dart:1128-1145` | 仅 `applyFilterToRelatedVideos` | 可以 | **P2** |
| 推荐/动态/评论共享白名单 | 单一 `Map<int,String> whitelistMids` 三处共用；空名回落 `UID:$mid` | `lib/utils/user_whitelist.dart:4-22`；`storage_pref.dart:111-154`；`recommend_settings.dart:100-110`；`dynamics_settings.dart:30-40`；`reply_settings.dart:27-35` | 无 | 可以；桌面端建议做成可导入导出 JSON 的白名单管理器 | **P1** |
| 一键屏蔽 / 一键加白（右键菜单） | 视频右键菜单→"本地屏蔽"对话框：屏蔽 UP主 / 标题（自动 `RegExp.escape` 后加入标题关键词）/ 频道；动态作者面板"加入白名单" | `lib/common/widgets/video_popup_menu.dart:58-116,195-256,309-311`（频道名取 `:118-126`）；`lib/pages/dynamics/widgets/author_panel.dart:450-463` | 无 | **可以且高价值**：桌面端右键菜单是主交互；"看到内容时立即决定豁免/屏蔽"是核心体验 | **P1** |
| 动态流过滤 | 顺序：屏蔽用户 → 白名单 → 无权查看(仅充电专属 + MAJOR_TYPE_BLOCKED) → 充电专属视频动态 → 带货动态(ADDITIONAL_TYPE_GOODS) → 关键词（含转发原文）；UP 标签页不套用黑名单 | `lib/models/dynamics/result.dart:43-110` | 无（上游仅 antiGoodsDyn + 关键词） | 可以：解析层过滤，与 UI 解耦 | **P2** |
| 动态流设置独立分组 | 新增 `SettingType.dynamicsSetting('动态流设置')` 侧栏分组 + 设置搜索索引 | `lib/models/common/setting_type.dart:10-27`；`lib/pages/setting/view.dart:45-89,121-164`；`lib/pages/setting/dynamics_setting.dart:1-76` | 无该分组 | 可以 | **P2** |
| 评论过滤：UP 主豁免 4 项 | 保留 UP 主本人评论=true、置顶评论=true、UP主点赞=false、UP主参与回复=false；黑名单与带货屏蔽仍优先 | `lib/pages/setting/models/reply_settings.dart:44-75`；`storage_pref.dart:880-890` | 无 | 可以 | **P2** |
| 评论过滤：低等级用户 | Slider Lv0–Lv6，0=关闭（"屏蔽 Lv{n-1} 及以下"） | `lib/pages/setting/reply_setting.dart:82-119`；`storage_pref.dart:874-878` | 无 | 可以 | **P2** |
| 评论过滤优先级 | `needRemoveGrpc`：屏蔽用户 → **白名单直接放行** → 带货 → UP 豁免 → (等级 OR 关键词) | `lib/grpc/reply.dart:46-63` | 无（上游仅两行 OR） | 可以；注意"白名单先于带货生效"这一边界 | **P2** |
| **过滤列表编辑器（通用组件）** | `ListEditorDialog`：加/删/行内改；重复项拦截；`allowEdit=false` 时 UID 用 SelectableText；`onTapOutside` 提交；**未修正编辑项阻断保存**；UID 仅数字 + 校验 | `lib/pages/setting/widgets/list_editor_dialog.dart:59-134,186-239,252-268`；`lib/pages/setting/models/model.dart:294-477` | 无（上游为纯文本对话框） | 可以：关键词/UID/包含词/排除词四场景共用的"列表型偏好"范式；桌面端建议加 Enter 提交/Esc 取消/上下选行 | **P1** |
| 关键词存储格式迁移 | 由 `\|` 分隔升级为**换行分隔**（才真正支持含 `\|` 的复杂正则），带旧格式启发式迁移；含 `\|` 且未分组自动包成 `(...)` | `lib/utils/storage_pref.dart:1047-1108`；`model.dart:245-292` | 无 | 可以：bili-rs 若做过滤，存储格式一开始就用换行分隔可免迁移 | **P1** |
| 失效正则处理 | **无"跳过并提示"**：校验只在 UI 层（搜索过滤对话框提示"无效的正则表达式"），设置内 `RegExp(pattern)` 裸调用，非法模式直接抛 | `lib/pages/search_panel/controller.dart:213-221`；`model.dart:321-332`；`storage_pref.dart:1099-1107` | 无 | **反向吸收**：bili-rs 构造前 try/catch + 提示，避免设置页崩溃（PiliNara 这里反而是缺陷） | **P1** |
| 搜索本地关键词过滤 | 每 tab 独立 `includeKeywords`/`excludeKeywords`；包含=命中任一即保留，排除=命中即剔除；支持正则（含 `\|` 自动分组）；顶部 InputChip（+绿/−红）可单删、一键清空 | `lib/pages/search_panel/controller.dart:48-77,79-196`；`lib/pages/search_panel/video/view.dart:88-101` | 无 | 可以：桌面端可做成"过滤规则侧栏" | **P1** |
| 继续加载 + 冷却防抖 | 过滤后为空 → 整页提示 + "继续加载"；结果 ≤5 条 → 列表内联"继续加载"；controller 1200ms 防抖 + UI 按钮追加 600ms | `lib/pages/search_panel/view.dart:67-103,105-188`；`controller.dart:306-321` | 无 | 可以（桌面端风力限制较宽，可放宽 1200ms） | **P2** |
| b23.tv 短链搜索跳转 | `b23\.tv/[A-Za-z0-9]{7}$` → `UrlUtils.parseRedirectUrl` → `IdUtils.matchAvorBv` → 直接 push 播放页；av/bv 直接跳 | `lib/pages/search_panel/video/controller.dart:72-98`；`lib/pages/search_panel/all/controller.dart:65-91`（commit `783564421`） | 部分（`parseRedirectUrl` 上游已有） | 可以；bili-rs 已有 `aid_to_bvid` 等工具 | **P2** |
| 搜索结果点击后标题变灰 | `RxSet<String> clickedBvids` 记录已点开的 bvid/aid，标题改 `colorScheme.outline`（富文本与纯文本两条路径都改） | `lib/common/widgets/video_card/video_card_h.dart:21,94,200-217,231-242`；commit `fc80c5244` | 无 | **谨慎吸收**：实现是**会话内**、刷新即丢，且全局所有卡片共用（不限搜索页）。桌面端应改成"已看历史持久化 + 设置可关" | **P3** |
| 备注（remark） | `remarkedName(mid, rawName)`：开关关/无备注 → 原名；开 → 备注**首行**（`remarkOf` 保留换行）；`remarkVersion` RxInt 触发全量 Obx 刷新；备注 `Map<int,String>` 存 localCache，空串=删除 | `lib/utils/global_data.dart:43-61`；`lib/pages/setting/models/style_settings.dart:406-416`；`storage_pref.dart:252-278,1392-1393` | 无 | 可以：**"显示名唯一入口 + 版本号触发刷新"**是干净做法；覆盖 13 处名字位（14 次调用，见原报告清单） | **P2** |
| 楼中楼默认排序独立 | `reply2SortType` 独立默认 **time**（主楼默认 hot），设置页相邻两项 | `storage_pref.dart:1250-1254`；`lib/pages/setting/models/extra_settings.dart:601-609`；`lib/pages/video/reply_reply/controller.dart:56` | 无 | 可以。**注意**：README:110 称"未设置时回退主楼设置"，代码实际是固定默认 time（文档与实现不一致） | **P2** |
| 「我的」页卡片自定义 | `MineCardType{history,fav,toView}`；顺序与显隐读 `mineCardSort`，**未设置时写回默认 [history,fav]**；保存提示"下次启动生效" | `lib/models/common/mine_card_type.dart:3-12`；`lib/pages/mine/view.dart:47-63,115-129`；`style_settings.dart:393-405` | 无 | 可以；复用上游"条设置"页面模式（`bar_set.dart:17-67`） | **P2** |
| 历史 / 稍后再看卡片预览 | 180×110 横向卡（封面+角标+进度）；历史按 business 分发 article/live/pgc/cheese/video；稍后再看分 pugv/pgc/video；进度角标"已看完"/`mm:ss/mm:ss`；数据 `historyList(type:'all')`、`seeYouLater(page:1)` **各 take(20)** | `lib/pages/mine/widgets/history_card_item.dart:18-81,150-158`；`to_view_card_item.dart:16-46,91-101`；`lib/pages/mine/view.dart:484-523,591-704` | 无 | 可以。**注意**：README:43 称"显示数量可自定义"，代码里 20 是硬编码 | **P2** |
| 首页预览的多 tab 滚动去重 | `HomePreviewScope`（InheritedWidget）传播 `preview` 标志，被首页内嵌的 5 个 tab 用它把 `RefreshIndicator.key` 置 null | `lib/pages/home/home_preview_scope.dart:3-19`；`lib/pages/home/view.dart:86-87`；消费方 `hot/view.dart:64` 等 5 处 | 无 | 可以：桌面端多 tab 嵌套滚动的通用解法 | **P2** |
| 推荐模式三态（app / web / merged） | `RcmdMode{app,web,merged}`；merged = 双源并行请求 + **交错排列 + 按 aid 去重** + 单源失败静默降级；`Pref.rcmdMode` 带旧值回落 | `lib/models/common/rcmd_mode.dart:3-12`；`lib/pages/rcmd/controller.dart:14,36-70`；`storage_pref.dart:522-528` | 无（上游仅 app/web） | 可以：bili-rs 已有 `src/prefs/feed_mode.rs`（web/APP 切换），加"合并 + 交错 + 去重"即可 | **P2** |
| 设置页信息架构 | 6+2 侧栏分组（宽屏 flex 4:6 左列表右详情，竖屏 push）；新增 dynamicsSetting 分组；字幕/弹幕合并/AI 等新条目散入既有分组 | `lib/pages/setting/view.dart:45-89,101-142`；`lib/models/common/setting_type.dart:10-27` | 布局框架上游已有（`PiliPlus/lib/pages/setting/view.dart:91-122`），新分组无 | 可以：bili-rs 设置页（`src/ui/page/settings.rs`）分区已成型（偏好画质/音质/主题色/空降助手/推荐算法/外观/CDN），新增项按此归组即可 | **P2** |
| 设置对话框重构去向 | `select_dialog.dart` 被压成 59 行 `RadioGroup` 薄封装（−211）；新增 `cdn_node_dialog.dart`(302) 与 `cdn_select_dialog.dart`(502) 承担"自定义 CDN host + 区域节点 + 测速"；新增 `list_editor_dialog.dart`(272) | `lib/pages/setting/widgets/select_dialog.dart:1-59`；`cdn_select_dialog.dart:19-60,278-344`；`lib/pages/setting/models/video_settings.dart:221-265`；commit `278d05f81` `249eafd80` | `select_dialog` 上游有（244 行），两个 CDN 对话框与 list_editor 无 | 可以；**`assets/cdn_nodes.json` 是新增资产，需一并搬** | **P1**（CDN 部分） |
| storage_pref 膨胀 | +642/−2 行，新增 `whitelistMids`(111)、`recommendBlockedMids`(157)、`replyBlockedMids`(210)、`remarkMids`(252)、`banWordForRecommendUpName`(509)、`rcmdMode`(522)、`removeBlockedRcmd`(531)、`removeBlockedDyn`(865)、`removeOnlyFansVideoDyn`(868)、`replyMinLevel`(874)、`keepUp*`(880-890)、`applyFilterTo*`(1128-1145)、`reply2SortType`(1250)、`remarkReplaceName`(1392) | `lib/utils/storage_pref.dart` 行号如上 | 均无 | **架构提醒**：bili-rs 宜用 `AppSettings` struct + JSON（现行 `src/prefs/*.rs` 已如此），不要走"200 个静态 getter"路线 | **P1** |
| MD3E 菜单视觉规范 | 菜单容器圆角 16 / 菜单项圆角 12；hover 0.08、focus/highlight/splash 0.1；选中底色 `secondaryContainer`（暗色 `0x40CCCCCC`/亮色 `0x66BCBCBC`）；新增 `showStaticPositionMenu`（相对触发控件静态定位、`requestFocus:false`）与分隔线 outline 0.2 | `lib/common/widgets/flutter/popup_menu.dart:11-13,15-85,236-375`（关键 327-348、463） | 无（上游该文件仅 123 行） | 可以：桌面右键/下拉菜单的圆角、状态层不透明度、**静态定位（不抢焦点）**是直接可用的桌面规范 | **P1** |
| 桌面端交互三件套 | ①右键菜单坐标按 `PlatformUtils.isDesktop` 分支（桌面用点击位置）；②视频页内容区键盘滚动：方向键/PgUp/PgDn + 长按连续滚动 + 切 tab 自动获焦，点/悬停视频区把焦点**归还播放器** | `lib/pages/setting/widgets/popup_item.dart:55-71`；`lib/pages/video/widgets/keyboard_scrollable.dart:6-26`；`lib/pages/video/view.dart:2002` | 菜单坐标上游同款；键盘滚动无 | **可以且高价值**：hover / 右键 / 键盘焦点归属是桌面体验核心 | **P1** |
| material_ui 全量迁移 | 519 文件改用 `package:material_ui/material_ui.dart`（上游 495） | commit `0e1306232` | 上游已在迁移 | **不需吸收**（渐进式上游改动） | — |

**§5.3 设计要点速记**

1. **屏蔽优先级是全篇最有价值的设计**：黑名单 > 白名单 > 已关注/UP主豁免 > 常规过滤，在推荐（`recommend_filter.dart:31-44`）、动态（`result.dart:71-105`）、评论（`reply.dart:46-63`）三处**一致实现**，并在 UI 文案里显式告知用户（`dynamics_setting.dart:62-66`、`reply_setting.dart:66-71`）——规则可预期。
2. **过滤器 = 一组开关 + 一个独立服务**：同一份条件按开关投射到相关视频/热门/分区/搜索四个场景，默认只开相关视频，避免误伤。
3. **关键词存储换行分隔**才真正支持含 `|` 的复杂正则；bili-rs 一开始就用换行分隔可免迁移。
4. **列表编辑器抽象**（加/删/改/去重/校验/未修正阻断保存）是"列表型偏好"的通用范式，四种场景共用。
5. **白名单是跨模块单一事实源**，并在视频右键菜单与动态作者面板各留"一键加白"入口。
6. **备注用"显示名唯一入口 + 版本号触发刷新"**，13 处名字位统一调用，避免逐处监听。
7. **搜索包含/排除双列表 + Chip 可视化 + 继续加载按钮**：把"客户端过滤会吃掉结果"显式化，并给出继续拉取的出口。
8. **首页预览用 InheritedWidget 关闭内嵌 tab 的 RefreshIndicator**，解决多 tab 嵌套滚动冲突。
9. **MD3E 菜单规范 + 静态定位菜单 API**（不抢焦点）是桌面右键菜单视觉一致性的低成本方案。
10. **桌面三件套**：`isDesktop` 分支的右键菜单坐标、菜单项 hover/focus 色层、内容区键盘滚动（方向键/PgUp/PgDn + 切 tab 自动获焦 + 点视频区归还焦点）——可直接照搬。

---

## 6. 待办与"想做但没做完"清单（路线参考）

PiliNara 仓库保留了 58 个 origin 分支仍未并入 `main`（`git rev-list --count main..<branch>` > 0），它们是**未完成/被替代的开发线**，对 bili-rs 而言是"功能路线参考"：

| 分支 | 独有提交 | 最后活动 | 内容（提交主题） | 对 bili-rs 的参考价值 |
|---|---|---|---|---|
| `pr_dynamic_font` | 231 | 2026-03-08 | 自定义字体/字体目录清理/动态字体、预测性返回、canvas_danmaku 升级 | 字体系统早期完整线（已被 main 的字体池重构取代，可对比取舍） |
| `merge_upstream` | 88 | 2026-02-11 | 「添加小窗管理逻辑，确保在进入听视频页面时关闭小窗」、日志结构优化 | **小窗与"听视频"互斥规则**值得吸收 |
| `inapp_pip` | 83 | 2026-02-09 | 应用内小窗早期实现 | 小窗设计演进史（对比 main 的最终形态） |
| `copilot/add-trial-high-quality-support` | 53 | 2025-12-14 | 「treat all acceptQuality entries as accessible VIP qualities」「forcing try_look=1」→ **试看/试用高清画质支持** | 未合并的**会员试用画质**方案；bili-rs 已做"会员档置灰"，此分支提供另一条产品路径 |
| `srtsub_export` | 46 | 2026-02-07 | 字幕格式选择（JSON/SRT）、听视频页定时退出 | 字幕导出（main 已含，可作历史参考） |
| `audio_jump` | 5 | 2026-03-19 | 「跳转时优先匹配 AudioController」「support timestamp seek in audio mode」 | **听视频模式下的时间戳跳转**（main 已吸收，见 `5af5ca41a`） |
| `dual_subtitle_new` | 3 | 2026-03-01 | 新副字幕设置与代码格式 | 双语字幕的另一条实现线 |
| `appearance-refresh` | 2 | 2026-07-04 | 「优化路由切换时播放器状态恢复逻辑」 | 路由返回后的播放状态恢复 |
| `bak/font_update` | 2 | 2026-08-29 | 字体 Map 存储迁移 + 多字体导入 | 字体系统迁移方案（白屏修复前身） |
| `rec_self` | 3 | 2026-05-12 | 「适配首页竖屏视频(vertical_av)的点击跳转、三点菜单和UP主显示」 | **竖屏视频（vertical_av）支持** |
| `test/aspect-ratio-4-3` | 1 | 2026-06-25 | 首页直播推荐卡 4:3、其他页面 16:9 | 卡片比例规范 |
| `enhance_reply_block` / `enhance_download` / `enhance_mine_view` / `enhance_block*` | 1~5 | 2026-04 ~ 05 | 评论屏蔽、下载、我的页增强 | 增强项的中间态 |

**PiliNara 自己标注的未完成项**（README）：
- `README.md:139` `- [ ] gRPC [wip]`（与上游一致，长期未完成）
- `README.md:308` `- [ ] 等等`（无具体条目）
- 无独立 TODO 文件；`lib/` 内没有 PiliNara 自留的 TODO 注释线索（其风格是"做完就写进 CHANGELOG"）。

---

## 7. 必须同时关注：上游 2.1.4 增量（PiliNara 尚未同步）

`git -C D:\Projects\PiliNara log --no-merges main..upstream/main` = **21 条**，全部在 2026-09-09~09-13：

| commit | 主题 | 对 bili-rs 的价值 |
|---|---|---|
| `1a4bb7ba9` | feat: search all | 搜索页"全部"聚合（bili-rs `src/ui/page/search.rs` 已有 6 类搜索，可对照补齐聚合入口） |
| `7f1792f64` / `51a041a5b` | show search esports / opt search esports | 搜索结果里的电竞赛事条目 |
| `21a0fc069` | show search trending showName instead | 热搜展示用 showName |
| `152547941` | refa load previous video | "返回上一个视频"重构 |
| `04fe7be29` | only inner scroll if is locating video | 定位视频时的内滚动约束（列表 ↔ 播放页联动） |
| `3e030b202` | keep fav resources order on copy/cut | 收藏夹复制/移动保持顺序（bili-rs `src/api/fav.rs` 有收藏夹功能） |
| `b8eeeb78c` | improve emote tooltip | 表情 tooltip |
| `8795d0628` / `861ab3f91` | opt ui | UI 细节 |
| `ce17223a8` / `d07da9861` / `84a3b5ff2` / `827ee5d66` / `47e94b33b` | Release 2.1.4 / Flutter 3.47.4 / 依赖升级 / proto 更新 | 版本与依赖（与 Rust 端无关，但说明 PiliNara 主线的"上游合并"节奏是每 1~2 周） |

---

## 8. 明确排除项（不适合 bili-rs）

| 排除项 | 具体内容 | 证据 | 理由 |
|---|---|---|---|
| Android 预测性返回动画 | Predictive Back、PopScope 注册、Flutter 补丁 `lib/scripts/predictive_back_page_transitions_builder.patch`、`enablePredictiveBack` 设置键 | `README.md:44`；commit `438ece9d0` `4fa68e07c` `07290b171` `ea3fab141`；新文件 `lib/scripts/predictive_back_page_transitions_builder.patch` | Android 平台专有；Windows 无此机制 |
| 系统画中画（OS PiP）与自动进入 | `isNativePip`、`_setSystemAutoPipEnabled`、`enterPip(autoEnter)`、Android 12+ 转场策略 | `lib/services/pip_overlay_service.dart:57-59,104-120`；commit `1957fb1df` `17ddaff8a` `bbbf0c2e7` `1cb518e88` | Android/iOS 系统能力；**但"应用内小窗"可吸收（见 §3）** |
| 移动端手势体系 | 双指捏合缩放/旋转吸附、垂直滑动调亮度/音量、上滑全屏、双击快进快退、竖屏旋转锁定 | `README.md:267-281`（功能清单）；commit `b5366a615`(旋转吸附) `aaee3df1a`(竖屏锁定) `c65735547` | 触摸屏语义；Windows 对应物是滚轮/右键/键盘，**只保留"桌面滚轮缩放 + 静音阈值"这类可迁移部分** |
| 音频焦点与会话管理（移动） | `audio_session` 音频焦点、允许与其他应用同时播放（`mixWithOthers`）、audio duck 抑制音量指示 | commit `3a8fbf1c4` `83be465c8` `509b2fd80` `6b06266c1`；`lib/services/audio_session.dart` | Android/iOS 音频焦点模型；Windows 用 WASAPI 会话，语义不同 |
| HyperOS/澎湃小窗兼容与 iOS 专有修复 | 澎湃小窗 padding 修复、iOS 亮度/构建修复、平板上半部分黑边 | `README.md:41`；commit `c65735547` `2d94f95f5`；分支 `temp_fix_ios_brightess` `temp_fix_macos` | 平台专有 |
| Android 文档提供器 / SAF 导出 / 通知栏 | DocumentProvider、导出到公共 Download 目录（仅 Android）、通知栏上下集按钮 | commit `e1b5eb175` `014306bfa` `e23f...`；`CHANGELOG.md` 2.1.2「支持了Android 文档提供器」 | Android 专有；**Windows 对应物是"另存为对话框 + SMTC"** |
| Flutter/Dart 生态专有 | GetX 自定义 fork、hive_ce、material_ui fork、vendored `packages/canvas_danmaku`（为弹幕字号放大而改包）、Flutter SDK 补丁（`lib/scripts/patch.ps1`） | `D:\Projects\PiliPlus\AGENTS.md:23,29-31`；`docs/danmaku_font_scaling.md:19-23,71-74` | 框架专有；bili-rs 用 Rust/WinUI，需按"平台无关等价做法"重写 |
| PiliNara 品牌/打包专有 | 包名 piliplus→pilinara、独立 AppId 避免与 PiliPlus 安装冲突、CI/发布工作流（gh-release、portable zip 路径） | commit `1ba5f74fa` `b4b20511f` `0bf86b3c1` `e0ec36735` `102d07165` | 与功能无关 |
| 聊天/私信、动态发布、投票、互动视频等**PiliPlus 原有**功能 | 这些是上游既有能力，不是 fork 增量 | `README.md:144-216`（原样继承上游 README 的 feat 列表） | 不属本次差异范围（但可作为 bili-rs 功能路线参考，需另做上游调研） |

---

## 9. 吸收优先级建议（给 bili-rs 的分批路线）

**第 1 批（P0/P1，低风险、与现有架构顺接）**
1. CDN：区域节点目录 + 自定义域名 + 首包计时测速口径（`§3`、`§5.3`）
2. 桌面三件套：右键菜单坐标分支 + 菜单 hover/focus 色层 + 内容区键盘滚动与焦点归还（`§3`、`§5.3`）
3. 章节/分段进度条 + 开关持久化（`§3`）
4. 音频延迟（±1000ms / 步进 10ms）（`§3`，可与内核并行）
5. 后台自动只听音频状态机（`§3`，三个护栏照抄）
6. 应用内小窗（`§3`，工作量最大但用户价值最高；先做"位置记忆 + 边界钳制 + 恢复握手"，并按 §3.1 的七条陷阱逐项设防）
7. 弹幕：合并引擎（纯算法部分先 Rust 化 + CLI 对拍）+ 高能曲线本地计算（`§5.1`）
8. 过滤体系基础：黑名单/白名单/关键词 + 通用列表编辑器 + 屏蔽优先级规范（`§5.3`）
9. 搜索页本地关键词过滤（包含/排除）+ 失效正则保护（`§5.3`）
10. **Windows SMTC 系统媒体控制**（`§5.2`，Windows 专有、感知强、成本低）

**第 2 批（P2）**
11. 半屏/全屏独立画质、三态播放列表、倍速锁定机制、进度条 hover 预览、音量上限可配（`§3`）
12. 过滤体系增强：过滤器作用域开关、动态流过滤、评论豁免/等级过滤、备注（`§5.3`）
13. 直播增强：粉丝勋章、心跳（注意定时器归属）、SC 时间、弹幕回车发送与列表滚动（`§5.2`）
14. 离线缓存**最小闭环**（下载 → 离线播放 → 进度记忆 → 元数据），再到文件夹/排序/导出（`§5.2`）
15. 弹幕合并引擎的完整化（拼音、跨模式、段边界窥视）（`§5.1`）

**第 3 批（P3 / 按需）**
16. AI 字幕分析、DLNA 直播投屏、更新检查体验、分享增强、电池状态（`§5.2`）

**需先做内核评估**
17. 视频参数五项滤镜、双语字幕、音量 >100%（均需 Erika 新增能力，见 §0-4、`§5.2`）

---

## 附录 A：证据命令速查

```powershell
# fork 关系与分叉点
git -C D:\Projects\PiliNara remote -v
git -C D:\Projects\PiliNara merge-base upstream/main main     # -> 32538c4d7...

# fork 独有提交（457）/ 上游领先提交（21）
git -C D:\Projects\PiliNara log --no-merges --format="%h %ad %s" --date=short upstream/main..main
git -C D:\Projects\PiliNara log --no-merges --format="%h %ad %s" --date=short main..upstream/main

# 新增/删除文件
git -C D:\Projects\PiliNara diff --name-status 32538c4d7..main -- lib | Select-String '^[AD]'

# 改动量排行
git -C D:\Projects\PiliNara diff --numstat 32538c4d7..main -- lib

# 某文件的 fork 归因
git -C D:\Projects\PiliNara log --oneline 32538c4d7..main -- <path>

# 未合并分支
git -C D:\Projects\PiliNara rev-list --count main..origin/<branch>

# "PiliPlus 有没有" 判定
Test-Path D:\Projects\PiliPlus\<同一路径>
```

## 附录 B：本文件未覆盖、但值得后续补做的调研

1. **PiliPlus 上游自身的功能全量清单**（bili-rs 的功能路线不能只看 fork 增量）——建议做一次"上游 README `## feat/## opt` 列表 × bili-rs 现状"的覆盖度矩阵。本文件只覆盖"fork 相对上游的增量"，上游既有能力（动态/私信/投票/互动视频/收藏夹管理/番剧三连等）不在范围内。
2. **Erika 内核能力缺口清单**：本文件只核了"色彩滤镜 / 音频延迟 / 副字幕轨 / 音量 >100%"四项，建议系统梳理 `Erika/docs/capi_reference.zh.md` 的全部 API 与 bili-rs 需求做差值表（现有 API 面见 `capi_reference.zh.md:271-277`、`:548-564`）。
3. **PiliNara 的 `docs/` 设计文档已在本文件引用**：`inapp_pip_implementation.md`（191 行，小窗实现与陷阱——做小窗时应逐条对照）、`danmaku_font_scaling.md`（80 行，字号放大公式与示例）、`pip_overlay_service.dart`/`live_pip_overlay_service.dart`（文档版快照）。
4. **58 个未合并分支只做了主题级归纳**（§6）：若要吸收其中某项（如 `copilot/add-trial-high-quality-support` 的会员试用画质、`rec_self` 的竖屏视频支持），需单独拉分支做一次差异对比。
5. **资产许可**：`assets/danmaku_merge/pinyin_dict.txt` 与 `NOTICE.pakku` 来自 pakku.js（**GPL-3.0**），`assets/cdn_nodes.json` 来自 CCB 项目（`Kanda-Akihito-Kun/ccb`）；bili-rs 若要引入这两份数据，需先做许可与来源标注评估。
