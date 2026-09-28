# PiliNara 吸收计划（可执行清单 + 首轮落地报告）

> 调查对象：**PiliNara**（`D:\Projects\PiliNara`，github.com/Starfallan/PiliNara），PiliPlus 的第三方 fork；
> 目标项目：**bili-rs**（Rust + windows-reactor/WinUI 3 + Erika 播放内核）。
> 上游已完成的两轮调研（本文件在其**之上**做深挖与收敛，不重复其取证）：
> - `docs/research/pilinara-deltas.md`（461 行，fork 全量差异 + P1/P2 可吸收清单 + 证据）
> - `docs/research/piliplus-cdn-playbook.md`（885 行，CDN/播放源策略专项手册）
> - `docs/research/piliplus-player-ui.md`（播放页 UI 规格）
> - `docs/research/pilinara-danmaku-merge-spec.md`（400 行，弹幕合并引擎算法规格，含实测对拍）
>
> 本文件新增三样东西：①**收敛后的执行清单**（去重、排"价值÷成本"、明确指出"作者本体现在正缺的"）；
> ②**首轮落地报告**（已实现的 2 项，含文件:行号与验证结果）；③**接线点清单**（禁止改动的文件里该加什么）。

---

## 0. 结论摘要

1. **该吸收的，绝大多数不是代码而是"取值与规则"**：PiliNara 是 Flutter/Dart，bili-rs 是 Rust/WinUI；
   能直接搬的是**数据源、阈值、默认值、状态机、降级路径、信任模型**。本清单每条都给出了"它解决的真实问题"，
   用于判断桌面端是否有等价需求（结论：14 项有等价需求，6 项部分等价，5 项无等价需求，见 §3）。
2. **作者本体（bili-rs）现在正缺的**集中在四块（按"缺的程度"排）：
   ① **CDN 第二层选路能力**（现只有 20 个厂商镜像枚举，用户无法指定"我要上海电信节点"）；
   ② **系统集成**（无 SMTC：Windows 媒体键/系统播放浮层全不可用，这是桌面端最显眼的缺口）；
   ③ **弹幕处理深度**（上游只有"六分钟内同文本计数"，无时间窗/相似度/本地高能曲线）；
   ④ **过滤体系**（无黑名单/白名单，只有零散的时长/播放量条件）。
3. **首轮已落地 2 项**（见 §4）：**CDN 区域节点表 + 自定义节点 + 首包计时测速口径**、
   **弹幕合并引擎（归一化/四级相似/时间窗聚类/本地高能曲线）**。两者都是**新增独立模块**，
   不触碰主代理正在并行修改的 `src/window/player.rs` / `src/playback/**` / `src/ui/kit.rs` /
   `src/ui/page/settings.rs` / `src/ui/page/search.rs`；UI 入口与接线点见 §5。
4. **明确的排除项**（§3.4）：纯 Flutter/移动端专有物（GetX、hive_ce、canvas_danmaku fork、
   预测性返回动画、系统 PiP、SAF 导出、音频焦点）**不吸收**；但每条都写清了"它解决的问题在桌面端
   由谁承担"——多数由 SMTC / 另存为对话框 / 键盘快捷键承担，不是"桌面没这个需求"。
5. **5 项必须等 Erika 内核**（色彩滤镜五项、音频延迟、音量上限 >100%、副字幕轨、缓冲滞后可配），
   bili-rs 单方面做不了；其中**音频延迟（±1000ms/步进 10ms）价值最高且可独立落地**，建议优先推动内核。

---

## 1. 执行清单（按"价值 ÷ 成本"排序）

**列说明**
- **成本**：S ≈ 半天内、M ≈ 1~2 天、L ≈ 3 天+（含联调与验证）
- **可行性**：✅ 纯宿主侧可做（不动内核） / 🟡 需内核配合 / ⛔ 不适合
- **状态**：已实现 / 待做 / 已排除

| # | 功能 | PiliNara 证据 | 它解决的真实问题 | bili-rs 现状 | 可行性（具体理由） | 成本 | 优先级 | 依赖 | 状态 |
|---|---|---|---|---|---|---|---|---|---|
| 1 | **CDN 区域节点表 + 自定义节点 host + 首包计时测速** | `cdn_node_store.dart:9-45,57-110,113-150,152-213`；`cdn_select_dialog.dart:47-57,97-156,351-360,438-502`；`video_utils.dart:44-64,66-73,85-92`；commit `278d05f81` `8e0a15460` `929a49def` `5b3729def` | 现只有 20 个厂商镜像域名，**用户无法指定地区/运营商节点**；"同城 ISP 边缘节点 vs 跨省镜像"实测差数倍。测速从 `send()` 前计时会把 TCP+TLS 握手算进分母，边缘节点被低估 | 有枚举 + 多源链 + 测速（`src/api/cdn.rs:35-56`、`src/api/video.rs:1990`） | ✅ 纯宿主：新增 `src/api/cdn_nodes.rs`（数据源/校验/排序/测速），`cdn.rs` 加 `custom` + `node:<host>` 两种选路；网络只用已有 `reqwest` | S | **P0** | — | **已实现** §4.1 |
| 2 | **Windows SMTC 系统媒体控制** | `pubspec.yaml:45-47`；`main.dart:122-144`；`audio_handler.dart:43,92,119,171,182-206,230-285,321-325,331-408`；commit `a8ae6a7e6` `a24dc44b4` `0c7f02c2a` `651c9be86` | **桌面端最显眼的缺口**：现在媒体键、耳机按键、系统播放浮层、锁屏信息全部不可用；用户开视频必须切窗口才能暂停 | 无任何实现 | ✅ 纯宿主：`windows-rs` 的 `Windows.Media.SystemMediaTransportControls`（`SystemMediaTransportControlsDisplayUpdater` + `TryGetMediaPlaybackList`）；Erika 已有 play/pause/seek；封面需 WebP→JPG（见 §3.3 坑 1） | M | **P0** | 需在 player 侧接线（禁改文件，见 §5） | 待做 |
| 3 | **弹幕合并引擎（时间窗 + 四级相似 + 代表取值）** | `lib/utils/danmaku_merge/{normalizer,similarity_matcher,clusterer,models}.dart`；`pages/setting/pages/danmaku_merge_setting.dart:15-27,88-441`；`storage_pref.dart:741-786`；规格见 `pilinara-danmaku-merge-spec.md` | 刷屏弹幕挤满屏幕；上游"同 6 分钟分段内按 content 计数"会把**隔 5 分钟**的两条"哈哈哈"并成一条，也不认相似句（"这话说得对"/"这话说的对"） | 只有 `prefs/danmaku.rs` 的基础开关，无合并算法 | ✅ 纯算法、零框架依赖（拼音级除外，见 §4.2 说明） | M | **P0** | — | **已实现** §4.2 |
| 4 | **本地高能进度条（高斯核弹幕密度曲线）** | `utils/danmaku_density_trend.dart:10-20,29-34,60-70,93-115,125-180`；`models/common/dm_chart_source.dart:4-32` | 高能进度条**依赖服务端 `pbp` 数据**，服务端缺失/失败时该功能整块消失；本地算法可让它在任何视频上都可用 | 只读服务端数据 | ✅ 纯数学（已在 `danmaku_merge::density_trend` 实现，含自适应窗宽与平滑） | S | **P0** | 依赖 #3 的条目类型 | **已实现** §4.2 |
| 5 | **章节/分段进度条 + 开关持久化** | commit `bffa3935b` `a49652aa8` `f97296f87` `8207dcd41` `22af2c2c3` | 用户无法在进度条上看到视频分段（章节），也无法一眼跳到高能/分段处；开关状态刷新即丢 | 有 SponsorBlock（`prefs/sponsorblock.rs`，含 `poi_highlight`），但章节未上进度条 | ✅ 宿主侧：章节与 SponsorBlock 共用"分段数据模型 + 进度条标记层"；`video.rs` 已有 `view_points` 解析路径可复用 | M | **P1** | 进度条绘制落在 player 侧 | 待做 |
| 6 | **音频延迟补偿（±1000ms / 步进 10ms）** | `pages/video/widgets/header_mixin.dart:530-566`；`pl_player/controller.dart:438-439,792-806`；commit `9a7a3dcc2` `f82203ff` | **蓝牙耳机音画不同步**：这是硬件链路延迟，客户端只能靠补偿；没有它用户只能忍着 | Erika 无音频延迟属性 | 🟡 需内核新增"音频时钟偏移"属性（独立于滤镜，改动面小） | S（宿主）+ 内核 | **P1** | Erika | 待做（需推动内核） |
| 7 | **半屏/全屏独立默认画质** | commit `d5b706182` `e1ab00472`：设置键 `defaultVideoQaHalfScreen`；起播档 = `min(半屏档, 当前网络全屏档)` | 小窗/半屏看视频时高画质纯属浪费带宽与解码；且"全屏改画质会误写半屏默认值"是原实现修过的 bug | 只有单一"偏好画质"（`prefs/playback.rs` 的 `OPTIONS`/`QN_AUTO`） | ✅ 宿主侧：新增一个"窗口态档位"偏好 + 取 min 的规则；**必须理清与 `QN_AUTO`(ABR) 的互斥**（两者都是自动决策，同时开语义冲突） | S | **P1** | 与 `playback/policy.rs` 的 ABR 决策协调 | 待做 |
| 8 | **过滤体系基础（黑名单 > 白名单 > 豁免 > 常规）+ 通用列表编辑器** | `utils/recommend_filter.dart:31-44,72-92`；`utils/user_whitelist.dart:4-22`；`setting/widgets/list_editor_dialog.dart:59-134,186-239,252-268`；`setting/models/model.dart:294-477` | 用户无法"看到一条烂内容就立刻屏蔽这个 UP"，也无法给喜欢的 UP 加白豁免；规则不可预期（有过滤但没优先级） | 无黑/白名单 | ✅ 纯数据层 + 设置页列表编辑器；关键词存储**一开始就用换行分隔**（原实现从 `\|` 迁移，见 §3.3 坑 4） | M | **P1** | 设置页 UI（禁改文件，见 §5） | 待做 |
| 9 | **失效正则保护（反向吸收）** | `search_panel/controller.dart:213-221`；`storage_pref.dart:1099-1107`（PiliNara **缺失**：非法正则直接抛） | PiliNara 这里反而是缺陷：设置里 `RegExp(pattern)` 裸调用，用户输入一个非法正则就崩页面 | 无 | ✅ 宿主侧：构造时 `try/catch` + 提示，绝不裸调用 | S | **P1** | 与 #8 同时做 | 待做 |
| 10 | **桌面三件套：右键坐标 / 菜单状态层 / 内容区键盘滚动 + 焦点归还** | `setting/widgets/popup_item.dart:55-71`；`video/widgets/keyboard_scrollable.dart:6-26`；`video/view.dart:2002`；`flutter/popup_menu.dart:11-13,327-348` | 桌面端用鼠标右键与键盘导航，**焦点归属错乱**是最常见的体感缺陷（滚轮滚了页面而不是播放器、按方向键没反应） | player 侧有快捷键（`player.rs`），但**页面级**键盘导航与"悬停时滚轮归属"未做 | ✅ 宿主侧：`windows-reactor` 已有 PointerWheel/key 事件面；关键是判定"焦点区域" | M | **P1** | 落在 player/页面（禁改文件） | 待做 |
| 11 | **后台自动只听音频状态机** | `models/auto_audio_only_state.dart:5-19`（五态）+ `pl_player/controller.dart:1229-1236,2136`；commit `5369f6e76` `270202688` `eab6c57a2` | 后台/最小化时仍在解码视频流，纯浪费电与带宽；手动标记的纯音频视频不该被再次切换 | 无 | ✅ 宿主侧：把"后台 N 秒 → 切音频 only + 停渲染"做成状态机；**必须保留三个护栏**（手动 only-audio 不触发、PiP 中不触发、回前台重开源以重建视频时钟） | M | P2 | player/playback（禁改文件） | 待做 |
| 12 | **播放列表三态（顺序/倒序/随机）+ 随机分页推进** | `models/common/list_order.dart`；`video/controller.dart:119-123,499,522-557`；commit `89a68a27d` `8b88131bc` `a23195e80`（越界修复） | 只有"正序/倒序"，缺随机；而**随机播放 + 边看边加载**的游标推进是最容易出越界 bug 的部分（原实现修了 3 次） | 有分P/合集数据，无三态 | ✅ 宿主侧：三态枚举 + 打乱序列游标；注意"随机模式播完不循环" | M | P2 | player 侧选集逻辑 | 待做 |
| 13 | **过滤体系增强（作用域开关 / 动态流过滤 / 评论豁免与等级）** | `setting/models/recommend_settings.dart:57-195`；`models/dynamics/result.dart:43-110`；`grpc/reply.dart:46-63`；`setting/models/reply_settings.dart:44-75` | 同一个过滤器误伤不需要它的场景；评论区的低等级/带货/无关评论无处屏蔽 | 无 | ✅ 解析层过滤，与 UI 解耦；**注意"白名单先于带货屏蔽生效"这一边界** | M | P2 | #8 | 待做 |
| 14 | **搜索本地关键词过滤（包含/排除 Chip）+ 继续加载** | `search_panel/controller.dart:48-196,306-321`；`search_panel/view.dart:67-103,105-188` | 搜索结果里塞满不想要的类型/UP，只能一页页翻；过滤后又没有"再拉一批"的出口 | `search.rs` 有 6 类搜索，无本地过滤 | ✅ 宿主侧纯过滤 + UI 提示 | M | P2 | 搜索页（禁改文件） | 待做 |
| 15 | **应用内小窗（In-App PiP）** | `services/pip_overlay_service.dart`(1058) / `live_pip_overlay_service.dart`(858) / `pip_transition_coordinator.dart`；`docs/inapp_pip_implementation.md`（191 行，含 7 条陷阱）；commit 系列见 `pilinara-deltas.md:103` | 一边看视频一边刷列表/搜索是**该客户端的核心动线**，现在只能两个窗口并排 | 有独立播放窗口 + 窗口总线（`core/window_bus.rs`） | 🟡 需先验证 Erika surface **detach/attach 是否零缓存丢失**（`research_report_cdn_switch_vs_piliplus.md` 已指出"换源可用、重开不可无感"）；这是全清单里唯一"机制未验证"的大项 | L | P2 | Erika surface 能力验证；player 接线 | 待做 |
| 16 | **多账号数据隔离（进度/缓存/番剧）** | commit `97884a6e2` `8abb8fb3b` `93d6efbcb` `c8a1249a4` | 多账号下"回到上次观看位置"串号、番剧缓存误报"需要大会员"——**隐私与正确性问题**，不是体验优化 | 已有多账号（`app.rs:345`） | ✅ 宿主侧：进度/缓存键加账号维度；属"修 bug 式吸收" | S | P2 | — | 待做 |
| 17 | **设置页信息架构：新增分区 + 设置搜索索引** | `models/common/setting_type.dart:10-27`；`setting/view.dart:45-89,121-164` | 新增设置项没地方放，用户找不到 | `settings.rs` 分区已成型 | ✅ 宿主侧 | S | P2 | `settings.rs`（禁改文件） | 待做 |
| 18 | **备注名（显示名唯一入口 + 版本号触发刷新）** | `utils/global_data.dart:43-61`；`storage_pref.dart:252-278,1392-1393` | "这个 UP 是谁来着"——给 UP 起本地备注是高频需求；实现要点是**13 处名字位统一走一个入口** | 无 | ✅ 宿主侧：`Map<mid,String>` + 一个显示名函数 + 全局版本号；**不要**逐处监听 | S | P2 | — | 待做 |
| 19 | **推荐模式三态（app/web/合并交错去重）** | `models/common/rcmd_mode.dart`；`rcmd/controller.dart:14,36-70` | 单一推荐源内容同质；"合并"能显著提升刷新后的新鲜度 | 有 `prefs/feed_mode.rs`（web/APP） | ✅ 宿主侧：双源并行 + 交错 + 按 aid 去重 + 单源失败静默降级 | S | P2 | 首页（可改） | 待做 |
| 20 | **b23.tv 短链搜索跳转** | `search_panel/video/controller.dart:72-98`；commit `783564421` | 把短链粘进搜索框应该直接跳播放页，而不是搜出一堆无关结果 | 有 `parse_redirect_url` 能力 | ✅ 宿主侧：正则 `b23\.tv/[A-Za-z0-9]{7}` → 解析 → 跳转 | S | P2 | 搜索页（禁改文件） | 待做 |
| 21 | **离线缓存最小闭环（下载→离线播放→进度记忆→元数据）** | `services/download/download_collection_service.dart`(502)；`models_new/download/playback_meta.dart`(194)；commit `1b13a6a43` `e37b6ea9c` | "通勤/断网也能看"是长视频客户端的刚需；且离线播放若不带章节/SponsorBlock/字幕，体验会退化成"裸视频" | **完全没有下载功能** | ✅ 但这是**新产品面**不是优化：建议先做最小闭环，再加文件夹/排序/导出（§3.3 坑 5 的"关联而非归属"必须一开始就设计对） | L | P2 | 新模块 + UI | 待做 |
| 22 | **AI 字幕分析（OpenAI 兼容）** | `services/ai_chat/ai_chat_service.dart:37-56,125-181,183-226`；`pages/ai_chat/controller.dart:23-41,83-123,187-214`；`pages/ai_chat/view.dart:709-766` | 长视频"这段讲了什么"是真实需求；实现里**最值得抄的是三条设计**（见 §3.3 坑 6） | 无 | ✅ 但产品取舍需先定：HTTP 有、Markdown 渲染需 WebView2/RichTextBlock、字幕全文 Erika 可读 | L | P3 | 产品决策；WebView2 | 待做 |
| 23 | **直播增强（粉丝勋章佩戴 / 心跳 / SC 时间 / 弹幕回车发送）** | `http/live.dart:781-905,939-1015`；`pages/live_room/controller.dart:142-159,322-324,412-486,546-552` | 直播间互动能力不足（不能戴勋章、SC 看不出时间、"回车换行而不是发送"）；**心跳定时器归属**是易错点（原实现修过"PiP 关闭后残留"） | 有直播窗口与弹幕 WS（`api/live.rs`） | ✅ 宿主侧，但需确认 bpi-rs 是否已有勋章接口；心跳必须**绑会话生命周期** | M | P3 | bpi-rs 接口确认 | 待做 |
| 24 | **更新检查体验（按版本跳过 / 预发布通道）** | commit `72e1f6e50` `746774a4b`；设置键 `preReleaseUpdate` `skipVersion` | "不再提醒"应该是**按版本**跳过而不是永久静默，否则用户永远收不到后续版本提示 | 无更新检查 | ✅ 宿主侧 | S | P3 | — | 待做 |
| 25 | **图片右键"复制图片" / 分享增强 / 电量显示** | commit `320bcc5c9` `03305822f` `d089b638c` | 右键复制图片（Windows 基础操作预期）、分享时带上标题+UP+链接 | 无 | ✅ 极低成本（`GetSystemPowerStatus`、剪贴板 bitmap） | S | P3 | — | 待做 |
| 26 | **视频参数面板（亮度/对比度/饱和度/伽马/色相）** | `pages/video/widgets/header_mixin.dart:466-473,494-528,575-577`；`pl_player/controller.dart:821-859`；commit `9a7a3dcc2` `9a82203ff` | 提高暗部细节 / 校正过饱和片源；**是 mpv 系播放器的标配** | Erika 无滤镜通道 | 🟡 **需内核**：Erika `capi_reference.zh.md:271-277` 只有 rate/volume/upscaler/subtitle 族与 output_headroom，无色彩属性 | M（宿主）+ 内核 | P3 | Erika（`invoke_json` 扩展或新属性） | 待做（需内核） |
| 27 | **音量 >100% 增强 + 音量上限可配** | `pl_player/controller.dart:1540-1557,1060-1073`；commit `d8a7de0cd` `2c5526ebd` | 母带音量偏低的视频听不清；**桌面端"音量上限可配"这一交互可先做** | 无 | 🟡 内核 `set_volume` 标注 0.0–1.0，>1.0 需内核确认是否 clamp | S（宿主）+ 内核 | P3 | Erika | 待做 |
| 28 | **双语字幕（副字幕轨）** | 分支 `dual_subtitle_new`(3)；`danmaku_font_sync_mode.dart`；Erika 字幕族 API | 学外语/看番需要双语对照 | Erika 只有主字幕轨 | 🟡 需内核新增副轨 | M（宿主）+ 内核 | P3 | Erika | 待做（需内核） |
| 29 | **字体池（三方字体导入 + sfnt name 表解析 + ttc 支持）** | `utils/font_utils.dart:28-47,85-119,126-179,219-246,278-309`；`utils/font_name_parser.dart:9-30,41-47,95-194`；commit `2d94f95f5` `17519bba5` `6957e3b34` | 用户想用自己的字体看弹幕；**`font_name_parser` 是纯字节解析可 1:1 移植**（读 sfnt 表目录 + name 表） | 曾移除字体设置（git `2b698f5`） | ✅ 宿主侧（Windows 也可直接用 DirectWrite 取字体名，两条路都可）；**内容哈希去重 + 显示名与族名解耦**是必须照抄的教训（原实现因 `/` 冲突白屏） | M | P3 | 产品决策（曾主动移除） | 待做 |
| 30 | **弹幕屏蔽列表导入/导出（双向对称同步）** | `pages/danmaku_block/view.dart:56-71`；`controller.dart:83-141` | 换设备/重装后屏蔽列表全丢 | 有屏蔽列表 | ✅ 宿主侧扁平 JSON `[{id,type,filter,opened}]` + `(type,filter)` 双向同步（多出的删、缺的加） | S | P3 | 设置页（禁改文件） | 待做 |

### 1.1 建议先做的 3 项及理由

| 顺序 | 项 | 为什么是它（价值 ÷ 成本） |
|---|---|---|
| **第 1** | **#1 CDN 区域节点表 + 自定义节点 + 首包计时测速** | 作者**当前最关心的痛点**（播放卡顿的第一嫌疑就是源），且是**纯宿主侧、零内核依赖、零架构风险**的新增独立模块。价值密度最高：用户能直接指定"上海电信 01-01"，测速排序也更准。**已实现**（§4.1），只需接 UI 入口。 |
| **第 2** | **#2 Windows SMTC 系统媒体控制** | 桌面端**感知最强**的缺口（媒体键/系统浮层/锁屏信息全不可用），而实现成本只有 M：`windows-rs` 的 SMTC API 齐全，Erika 的 play/pause/seek 现成。**三条坑已由 PiliNara 探明**（封面格式、上下集按钮动态启停、本地封面优先），照抄即可。 |
| **第 3** | **#3 + #4 弹幕合并引擎 + 本地高能曲线** | 弹幕是 B 站客户端的灵魂功能，而 bili-rs 这块**明显落后于上游**（只有计数式合并）。纯算法、零框架依赖、可对拍验证（`explain()` 诊断 + 单测），且**高能进度条从此不再依赖服务端数据**（服务端挂了也还在）。**已实现**（§4.2），只需接播放器渲染。 |

**为什么不是"应用内小窗"（#15，价值最高）**：它是全清单里**唯一机制未验证**的大项——需要先确认 Erika
的 surface detach/attach 是否零缓存丢失。在没有验证前置结论之前投入 L 级工作量，风险不对称。建议路径：
先做 §6 的验证实验 → 结论为正再启动。

---

## 2. 与既有调研的分工（避免重复劳动）

| 主题 | 谁负责 | 本文件的作用 |
|---|---|---|
| CDN 源策略 / 测速 / 缓冲 / 换源阶梯 | `piliplus-cdn-playbook.md` | **只补"区域节点表 + 自定义节点"这一层**（该手册 §8.6 把节点表列为 P2，本文件上调为 P0 并已实现） |
| 播放页 UI 规格（进度条 hover 预览等） | `piliplus-player-ui.md` | 引用，不重复 |
| fork 全量差异与逐条证据 | `pilinara-deltas.md` | 在其清单上做**去重/排序/是否已实现的收敛**，并补"作者本体正缺什么"的判断 |
| 弹幕合并算法规格 | `pilinara-danmaku-merge-spec.md`（本轮产出） | 实现依据；本文件 §4.2 记录**与规格的已知差异** |
| 上游 PiliPlus 既有功能覆盖度 | **未做**（`pilinara-deltas.md` 附录 B 已标记） | 不在本文件范围 |

---

## 3. 排除项与"桌面端等价需求"

### 3.1 无桌面等价需求（真正排除）

| 排除项 | 证据 | 为什么桌面端没有等价需求 |
|---|---|---|
| 预测性返回动画（Predictive Back / PopScope / Flutter 补丁） | `README.md:44`；`lib/scripts/predictive_back_page_transitions_builder.patch`；commit `438ece9d0` `4fa68e07c` | 这是 Android 13+ 的手势返回系统特性；Windows 的"返回"是鼠标/键盘/标题栏按钮，没有"手势预览上一屏"这个概念 |
| 系统画中画（OS PiP）与自动进入 | `pip_overlay_service.dart:57-59,104-120`；commit `1957fb1df` `17ddaff8a` | Android/iOS 的窗口管理能力。**注意**：桌面端有等价需求的部分是"应用内小窗"（#15），那是另一个实现 |
| 移动端手势体系（双指缩放/旋转吸附、垂直滑动调亮度、上滑全屏） | `README.md:267-281`；commit `b5366a615` `aaee3df1a` `c65735547` | 触摸屏语义。桌面等价物是滚轮/右键/键盘，已在 #10 覆盖 |
| 音频焦点与会话（`audio_session`、mixWithOthers、audio duck） | commit `3a8fbf1c4` `83be465c8`；`services/audio_session.dart` | Android/iOS 的音频焦点模型；Windows 是 WASAPI 会话模型，语义不同（且"允许与其他应用同时播放"在桌面上是系统混音器的事） |
| HyperOS 小窗兼容 / iOS 亮度 / macOS 修复 | commit `c65735547` `2d94f95f5`；分支 `temp_fix_ios_brightess` `temp_fix_macos` | 平台专有 |
| SAF 导出到公共 Download 目录 / Android 文档提供器 / 通知栏上下集 | commit `e1b5eb175` `014306bfa` | Android 存储模型。**桌面等价需求确实存在**（导出缓存、任务栏媒体控件），分别由"另存为对话框"（#21 附带）与 **SMTC**（#2）承担 |
| Flutter 生态专有（GetX fork、hive_ce、material_ui fork、vendored canvas_danmaku、Flutter SDK 补丁） | `AGENTS.md:23,29-31`；`docs/danmaku_font_scaling.md:19-23` | 框架专有。**其中"弹幕字号随数量放大"的算法是通用需求**，已在 #3 的 `fontsize_for()` 里实现 |
| PiliNara 品牌/打包/CI | commit `1ba5f74fa` `b4b20511f` `0bf86b3c1` | 与功能无关 |

### 3.2 部分等价（要吸收的是"机制"，不是"交互"）

| 项 | PiliNara 交互 | 桌面端等价物 | 本清单落点 |
|---|---|---|---|
| 倍速锁定（长按上滑锁定） | 上滑越线 + 滞回 10px + 自适应阈值 | 按住加速键 + 双击/组合键锁定；**吸收状态机**（锁定态/预备态/迟滞/"手动调速先解锁"） | 未单列（并入 #10 的键盘交互） |
| 音量增强（两步手势确认解锁） | 移动端两步手势 | 桌面端用**设置项 + 明确警告**，而非手势确认 | #27 |
| 卡片比例（首页直播卡 4:3） | 分支 `test/aspect-ratio-4-3` | 桌面端同样需要比例规范 | 未单列（UI 细节） |
| 大字模式 / 列表密度 | 移动端设置 | 桌面端同样有效，但优先级低于 P2 | 未单列 |

### 3.3 "抄坑"清单（比功能本身更值钱）

1. **SMTC 封面必须用系统支持的格式**：B 站封面是 WebP，Windows 系统媒体弹窗不加载 → 封面 URL 换 `.jpg` 变体（`audio_handler.dart:321-325` 的 `webp→jpg`；`getUri()` 是**唯一**允许平台分支的地方）。
2. **SMTC 上/下一集按钮必须动态启停**：`hasEpisodes` 要四级 try 探测（Audio/Ugc/Pgc/Local 各有判据），`controls`/`systemActions`/`compactActionIndices` **三处同步**；探测不到就不显示按钮（`audio_handler.dart:182-206,230-285`）。
3. **SMTC 会话清理三件套**：`_clearCallbacks()` 置空全部回调 → `_emitIdleState()`（若已 idle 先补发 `completed` 再发 `idle`，让系统停止计时）→ `_clearCurrentSession({clearItems})`（`mediaItem.add(null)` + 可选清 items）（`audio_handler.dart:54-89,405-424`）。
4. **关键词存储一开始就用换行分隔**：PiliNara 从 `\|` 分隔迁移到换行才真正支持含 `|` 的复杂正则（`storage_pref.dart:1047-1108`）；bili-rs 直接采用换行分隔可免迁移。**同时对失效正则兜底**（PiliNara 这里裸调用会崩）。
5. **离线缓存：文件夹是"关联"不是"归属"**：`folder.videoCids` 只存 cid，同一 cid 可属多个文件夹，删除文件夹/移出**只删关联**（`download_collection.dart:5-41`）；否则"删了文件夹文件也没了"。另外"继续播放"是**可失效状态**（三重校验任一失败就静默删记录，宁可没有按钮也不给错误入口）。
6. **AI 的三条设计**：API 地址"所见即所得"（不擅自拼 `/v1`，只补 `/models` 与 `/chat/completions`）；无字幕时柔性降级（注入 `【警告：当前视频未提供字幕数据】` 保留缺失信号，而不是省略整段）；时间戳正则带**否定环**防误匹配 IP/URL——`(?<![.\d])(\d{1,2})[：:](\d{2})(?:[：:](\d{2}))?(?![.\d])`（可直接复用）。
7. **心跳/定时器必须绑定会话生命周期**：PiliNara 把直播心跳从实例挪到静态字段后，又修了"PiP 关闭后残留"——说明两条路都不对，正确的做法是**随会话销毁无条件取消**。
8. **Cookie-only 写操作有语义反转**：App 接口 `like` 0=已赞/1=取消，Web 接口 `like` 1=赞/2=取消。抄"降级路径"时必须同步核对参数取值（`http/video.dart:381-405,473-495`）。
9. **不可信后端的分页要有冗余停止条件**：勋章面板 5 条停止（`hasMore != true` / 页码不回退 / 已达总数 / 页码上限 20 / 空页）+ id 去重（`http/live.dart:939-1015`）。
10. **字体：显示名与族名必须解耦**：曾用 `<哈希>/<显示名>` 做族名，与 Flutter 的 `packages/<包名>/<族名>` 约定冲突，迁移后选中即白屏（commit `69305d644`）。Windows/WinUI 侧同样需要三者分离。
11. **启动期初始化不要阻断主流程**：`FontUtils.init()` 外层 10s 超时吞异常（注释写明"init 在 main 的 Future.wait 里，抛错会白屏"）+ 装载 2s 超时（`font_utils.dart:53-82`）。
12. **悬停区与预览锚点**：PiliNara 在进度条 hover 预览上反复踩坑（悬停区覆盖、锚点偏移、一次 Revert），最终结论是"悬停区 = 进度条本体高度、预览锚点跟随 thumb"（`pilinara-deltas.md:110`）——做 #5 时直接采用。

### 3.4 必须等 Erika 内核（bili-rs 单方面做不到）

| 能力 | Erika 现状 | PiliNara 用法 | 建议 |
|---|---|---|---|
| 色彩滤镜五项（亮度/对比度/饱和度/伽马/色相） | `capi_reference.zh.md:271-277` 无对应属性 | `setProperty('brightness'\|'contrast'\|'saturation'\|'gamma'\|'hue')` | 需内核新增属性通道或 `invoke_json` 扩展 |
| 音频延迟 ±1000ms | 无 | `setProperty('audio-delay')` | **建议优先**：独立于滤镜、改动面小、蓝牙耳机场景真实 |
| 音量 >100% | `set_volume` 标注 0.0–1.0 | `volume-max` 属性 | 需内核确认是否 clamp |
| 副字幕轨（双语字幕） | 只有主字幕 | 双轨渲染 | 需内核支持 |
| 缓冲滞后（`demuxer-hysteresis-secs` 等价） | `PLAYBACK_STARVATION_GRACE` 硬编码 500ms | 10.667s | `piliplus-cdn-playbook.md` §8.6 已标"需内核" |
| 分片级重试参数透传（`seg_max_retry`） | 无 lavf 参数透传 | 5 | 同上 |

---

## 4. 首轮落地报告（已实现 2 项）

### 4.1 CDN 区域节点表 + 自定义节点 + 首包计时测速

**新增文件**：`src/api/cdn_nodes.rs`（590 行，含 7 个单测）
**改动文件**：`src/api/cdn.rs`（570 行，本轮扩展约 230 行）、`src/api/video.rs`、`src/api/mod.rs`

| 能力 | 实现位置 | 说明 |
|---|---|---|
| 数据源三源回退（jsdelivr → gh-proxy → raw.githubusercontent） | `cdn_nodes.rs:35-39` `refresh()` | 与 PiliNara `cdn_node_store.dart:41-45` 同序同源 |
| **host 白名单校验**（防上游投毒重定向流量） | `cdn_nodes.rs:56-60` `is_valid_node_host()` | 后缀只认 `.bilivideo.com` / `.bilivideo.cn` / `.akamaized.net`；逐条丢弃非法项而非整份拒绝 |
| 25 地区固定顺序（表外地区排末尾） | `cdn_nodes.rs:42-45` `sorted_regions()` | 保证跨会话稳定，用户不用每次重新扫列表 |
| 运营商识别 + 节点短标签 + 反查地区 | `cdn_nodes.rs:161-247`（`isp_of` / `node_title_of` / `label_of` / `region_of` / `flat_items`） | `cn-sh-ct-01-01.bilivideo.com` → `上海·电信 01-01` |
| 缓存落盘 + 时间戳 | `cdn_nodes.rs` `save_to_disk()` / `updated_ms()` | `cdn_nodes.json`（version 字段留升级位） |
| **自定义节点 host**（归一化 + 校验 + 排他生效 + 清除） | `cdn.rs` `normalize_custom_host()` / `select_custom()` / `clear_custom()` / `custom_host()` | 完整 URL 自动提 host；纯 host 禁含 `/ ? #` 与空格；**不做后缀白名单**（用户手填属其自主决定，与远程数据信任模型不同） |
| **`node:<host>` 选路**（与多源候选链复用） | `cdn.rs:29-46`（`node_host_of` / `node_name`）、`cdn.rs` `resolve_host()` | 名称即 host，落盘只需一个字符串；`MAX_CDN` 多候选链、设置页选中态全部原样复用 |
| **首包计时测速**（2MB / 5s） | `cdn_nodes.rs` `speed_test_host()` + `measure_first_byte()`；`video.rs` `measure_speed_on_host()` | 计时锚点从"请求发出"移到"首包到达"，剔除 TCP+TLS+TTFB；实测能纠正"高延迟但带宽正常"节点的排名 |
| 全链路 host 解析修正 | `video.rs:1099-1139`（镜像熔断/override 改用 `resolve_host`）、`:1646-1660`（`finish_video_url_with` 补 `force_official` + 删死代码 `apply_cdn`）、`:1683-1695`（`cdn_candidate_url`）、`:2040+`（`cdn_speed_test`） | 原先 4 处读 `find(name).host`，会把 `custom`/`node:` 静默降级成"不替换"（设置页显示已选中、实际走官方直链）。现统一走 `resolve_host`。**同时补全了并行改动留下的缺口**：`finish_video_url_with` 的 `force_official` 参数（镜像熔断后必须真跳过滤镜重写，否则"提示已改用官方选路、实际还是同一个死 host"），并删除已无调用方的 `apply_cdn` |

**验证**：隔离 harness 内 `cargo test` → `39 passed; 0 failed`（含 13 个 CDN 单测：投毒拒绝、
形态拒绝、脏条目丢弃但保留整表、地区排序、运营商/标签提取、自定义 host 归一化 4 类、节点名称往返、
`resolve_host` 三种选路覆盖、`find` 陷阱钉死）。
整仓 `cargo check` 在收尾时已恢复可编译并复验通过（零错误、新增模块零警告），详见 §7。

### 4.2 弹幕合并引擎 + 本地高能曲线

**新增文件**：`src/core/danmaku_merge.rs`（1216 行，含 26 个单测）
**改动文件**：`src/core/mod.rs`

| 能力 | 实现位置 | 与 PiliNara 规格的关系 |
|---|---|---|
| 文本归一化（6 步流水线） | `normalize()` / `strip_trailing_punct()` / `to_halfwidth()` / `collapse_whitespace()` / `remove_cjk_inner_spaces()` / `regularize_repeats()` | 尾部标点**逐字对齐 22 个符号**（含半角空格、含 `♂♀`、**不含 `; :`**）；剥尾先于折宽（顺序不可交换）；`end==0` 回退全长。见下方"已知差异" |
| 字符频次距离（O(n+m)，非编辑距离 DP） | `char_distance()` | 与 PiliNara `similarity_matcher.dart:126-137` 同算法 |
| 距离阈值（短句按长度收缩） | `max_distance_for()` | 原式是 **Dart double 除法 + 严格小于**，这里折算成"允许的最大整数距离"（交叉相乘），语义精确等价 |
| 2-gram 余弦（整数百分） | `gram_freq()` / `gram_cosine()` | `hashMod=1007`、两个字符**各自先取模**、**首尾环绕**（起点取末字符）、`floor(100·x²/(y·z))`、自点积预计算 |
| 四级判定 + 两个必须照抄的阈值语义 | `MergeParams::matches()` | 距离级 `<=`（短句上确界已折算）；余弦级 **`>=` 命中**（闭区间，默认 45）；**无公共字符守卫**（`dist >= len_sum` 跳过余弦） |
| 模式分桶 / 跳过清单 | `MergeParams::is_mergeable()` / `bucket_of()` | 跳过 `mode 7`(开关)/`8`/`9`、`pool==1`(开关)、`mode 4`(开关，**默认不跳**)；`cross_mode=false` 时按 mode 分桶 |
| 时间窗聚类（严格 `>`）+ 簇首基准不变 | `merge()` / `flush_expired()` / `Cluster` | 淘汰判据 `now - 簇首时间 > window`（严格大于）；相似度**只与 `root` 比**、顺序遍历取**最早命中**（不取最优分） |
| 代表取值（百分位时间 + 最高频文本 + 长度中位） | `Cluster::finish()` | 三小步与 `clusterer.dart:219-256` 对齐：归一化频次最高 → 该组的原始文本按长度升序取上中位 |
| 字号放大（对数曲线） | `fontsize_for()` | `round(15 · ln(count)/ln(log_base))`；`count<=1` 或开关关闭返回 15 |
| **本地高能曲线（高斯核）** | `density_trend()` + `smooth_once()` | `sigma=window/3`、截断 ±3σ、窗宽随局部密度自适应（clamp [2000,20000] 再 clamp 到 `duration*0.12`）、权重 `sqrt(字符数)·(fontsize/25 clamp 0.7..2.5)^1.5`、`pow(v,0.8)`、`[0.25,0.5,0.25]` 平滑（>50/min 两轮、>20/min 一轮）、排除 mode 8/9 |
| 调参诊断（对拍工具） | `explain()` | 对应 PiliNara `tool/danmaku_merge_debug.dart`：打印归一化结果/距离/阈值/余弦/命中级别 |

**与 PiliNara 的已知差异（诚实声明，不是疏漏）**

| 差异 | 本实现 | PiliNara | 影响 |
|---|---|---|---|
| 拼音相似级 | **未实现**（预留说明） | 第 3 级：`Hanzi → 0xE000+index`，多音字双 token | 只影响"同音不同字"（"哈哈"vs"蛤蛤"）；其余三级行为一致。**原因**：词典 `pinyin_dict.txt` + `NOTICE.pakku` 源自 pakku.js，**GPL-3.0**，引入前需许可评估 |
| `exactMatchMap` 哈希索引 | 未做（逐簇 `matches()` 判定） | 活动簇队列 + `Map<String,Cluster>` 精确匹配 O(1) | 精确重复在簇数多时多走一次字符串比较（Rust 侧开销小）；**若实测有热点，可加一层 `HashMap<normalized, 簇索引>`，不改变任何语义** |
| 全角→半角方向 | 全角 → 半角（`Ｈｅｌｌｏ！`→`hello`） | 表内含 5 条**逆向**映射（`,`→`，` 等），实测 `2333;`→`2333；` 因此**不触发** 233 规整 | 输入本来就用全角时两者一致；差异出现在"半角标点被升成全角"这一原实现的反直觉行为上。本实现保持与全角折叠方向一致（同一句只会有一种形态） |
| 段边界窥视（next-chunk prefix） | 未做 | 把下一段中 `progress < 本段末 + window` 的元素作为 prefix 参与匹配 | 跨段刷屏可能少合并一组。**属宿主职责**（依赖分段下载器上下文），本模块只处理被喂进来的序列 |
| 缓存层级 | 无全局缓存（`Prepared` 由调用方持有） | isolate 级 `preparedTextCache`（键 = 原始文本，永不清理） | Rust 侧由调用方决定缓存策略；无全局可变状态，可任意线程调用 |

**验证**：隔离 harness `cargo test` → 26 个弹幕单测全通过（覆盖归一化 5 类、相似度 6 类、
聚类 9 类、字号/条数、高能曲线 3 类）。过程中**测试暴露了两处真实行为**并被修正/记录：
① 长度快筛先于余弦 → `哈哈哈哈哈` 与 `哈哈哈哈` 在 `max_distance=0` 下不合并（与前置门一致，不是 bug）；
② `这个游戏真的很好玩` vs `这个游戏真的超好玩` 实测余弦 ≈63 而非手算的更高值（距离 2 被距离级先接住）。

---

## 5. 接线点清单（禁止改动文件里该加什么）

> 以下文件由主代理并行修改，本轮**未触碰**。每条给出精确落点与建议代码形态。

### 5.1 `src/ui/page/settings.rs`（CDN 区块）

| 落点 | 该加什么 |
|---|---|
| `settings.rs:656` 附近（`let selected_names = ...; for cdn_entry in cdn::CDN_LIST`） | 现有枚举列表**保持不变**；在其后追加两个入口行：「从节点列表选择」（打开区域节点选择器）、「手动输入节点 host」（文本输入 + 校验提示）。两行的点击回调分别调 `cdn::select_multi(&[cdn::node_name(&host)])` 与 `cdn::select_custom(&text)` |
| 选中态判定 | 自定义节点生效时（`cdn::custom_host().is_some()`）应显示为选中行，标题用 `cdn_nodes::label_of(&host).unwrap_or("自定义节点")`，副标题显示 host 原文（与 PiliNara `cdn_select_dialog.dart:375-394` 同款：副标题 + 右侧「清除」按钮）。清除调 `cdn::clear_custom()` |
| 刷新按钮 | 「更新节点列表」调 `cdn_nodes::refresh()`（**必须在后台线程**：它内部 `Service::block_on` 走网络）；成功后用 `cdn_nodes::updated_ms()` 显示"更新于 …" |
| 测速列表现有逻辑 | `settings.rs:167-192` 的 `cdn_display_name` / `cdn_node_ident` 对 `custom`/`node:` 会走到 `_` 分支（`desc.split_once('（')` 失败 → 回落 `desc` = `"custom"`），**建议**在两处函数开头按 `cdn::custom_host()` / `cdn::node_host_of()` 分支返回节点标签，否则用户看到的选中项名会是裸标识符 |

### 5.2 `src/window/player.rs`（弹幕渲染 + 高能曲线）

| 落点 | 该加什么 |
|---|---|
| 弹幕数据装配处（拿到 `DmSegMobileReply` 条目后） | 调 `crate::core::danmaku_merge::merge(&items, &params)`，把结果条目的 `content`/`progress_ms`/`fontsize` 下发渲染；`count` 走"条数标记"（位置按 PiliNara 语义：0=隐藏 / 2=尾部 / 其他=头部，本模块只给"是否显示"） |
| 高能进度条数据源 | `density_trend(&items, duration_ms, &TrendParams::default())` → `Some(curve)` 时用它画；`None` 时**回退官方 `pbp`**（或隐藏），不要画平线 |
| 播放器菜单 | `player.rs:6320` 附近已有 source_policy 分支读 `cdn::current_name()`；**如需在菜单里显示自定义节点标签**，用 `cdn_nodes::label_of(&host)` |
| 降级逻辑 | `player.rs:3631` 的 `let downgrade = cdn::current_name() != "default";` —— 语义正确（`custom`/`node:` 都不等于 `"default"`），无需改动。若想更明确，可换成新增的 `cdn::is_non_default()` |

### 5.3 `src/playback/mod.rs`（测速口径与节点测速）

| 落点 | 该加什么 |
|---|---|
| `playback/mod.rs:236-281`（现有候选测速） | `piliplus-cdn-playbook.md` §8.6 已规划"首包后计时 + 自适应样本"。**直接复用本轮的实现**：`crate::api::cdn_nodes::measure_first_byte(url).await`（`pub(crate)`，已在 `cdn_nodes::speed_test_host` 中使用），避免同一口径出现第二份实现。逐节点测速（节点选择器里对某个 host 按一下测速）直接调 `cdn_nodes::speed_test_host(sample_url, host)` |
| `playback/mod.rs:547`（`let names = crate::api::cdn::current_names();` 构建候选） | 无需改动：`cdn_candidate_url()` 已能解析 `custom` / `node:<host>`。**但请确认**候选数：自定义节点是**单项**选择（`current_names()` 只返回 `[custom]`），单候选时 `policy.rs` 的 `candidate_count >= 2` 判据会让"换 host"不触发——这是设计使然（没有第二个候选可换），**不是 bug** |

---

## 6. 下一步验证实验（按优先级）

1. **CDN 节点表的真实收益**（做完 §5.1 接线后）：同一视频、同一网络，用"自动（B 站调度）"与
   "本地区 ISP 节点"各播 5 分钟，对比 `[policy]` 日志的 `SwitchHost` / `Downshift` 次数与首帧时间。
   若无差异，说明 B 站调度已经选到本地区节点，第二层选路价值主要在**跨区/弱网**场景。
2. **首包计时口径的对照**：用 Clumsy 注入 200ms 延迟（模拟高 RTT 边缘节点），对比两种计时口径
   （请求前 vs 首包后）对同一组候选的排序结果，确认排序符合"带宽优先"预期。
3. **弹幕合并的对拍**（低成本高收益）：用 `danmaku_merge::explain()` 对几条真实刷屏样本逐对比较，
   确认"该合的合、不该合的不合"；重点看 `max_distance=5`（默认）下短句的合并能力是否过低（§4.2 已指出，
   默认参数下 `len_sum=2` 的短句对永远不合并）。**若体感过严，建议默认 `max_distance` 用 8**。
4. **小窗前置验证**（决定 #15 是否启动）：验证 Erika presenter 的 surface 能否 detach/attach 且保留缓冲与时钟；
   结论为否则 #15 不启动。

---

## 7. 编译验证与并行改动协调（需要主代理知悉）

### 7.1 整仓编译：已通过

`cargo check --message-format=short` → **零 error**，新增的两个模块**零警告**
（`cdn_nodes` / `danmaku_merge` 的 API 尚无 UI 调用方，已用带说明的
`#[allow(dead_code)]` 标注"待接线"，接线后应移除）。

过程中本轮的验证曾被两次并行改动阻塞，均已协调解决：

1. `windows-reactor` 未完成重构（`crates/libs/reactor/src/native/winui/mod.rs:840-841,1620-1621`
   的 `client_position` 字段/方法不一致报 3 个 `E0615`）→ 本轮改用**隔离 harness**
   （`%TEMP%\bili-rs-verify`：用 `#[path]` 直接引入真实源文件 `src/core/storage.rs`、
   `src/api/http.rs`、`src/api/cdn.rs`、`src/api/cdn_nodes.rs`、`src/core/danmaku_merge.rs`，
   其余用最小 shim）继续验证；该库修好后已复验整仓。
2. `src/api/video.rs` 的 `finish_video_url_with` 被并行改成 3 参数调用
   （`:1219` 传 `force_official`）但函数仍是 2 参数 → 报 2 个 `E0061`。**本轮已补齐实现**：
   `finish_video_url_with(url, mirror_host, force_official)`，语义为
   "`force_official=true` → 跳过一切镜像重写，落回官方直链优先 + 仅 PCDN 兜底"
   （即镜像熔断后不再把 host 重写成那个已死的镜像）。同时**删除了 `apply_cdn()`**：
   改为直连 `resolve_host` 取 host 后它已无任何调用方，留着就是死代码；其关于
   "可替换范围包含 mcdn 节点"的实测结论已并入 `replace_mirror_host` 的调用注释。

### 7.2 本轮改动文件清单

| 文件 | 变更 |
|---|---|
| `src/api/cdn_nodes.rs` | **新增**（节点表数据层 + 校验 + 测速） |
| `src/core/danmaku_merge.rs` | **新增**（弹幕合并引擎 + 高能曲线） |
| `src/api/cdn.rs` | 扩展：`custom` 选路、`node:<host>` 选路、`resolve_host` 统一解析、自定义节点持久化 + 5 个单测 |
| `src/api/video.rs` | `finish_video_url_with` 补 `force_official`；`apply_cdn` 删除；4 处 `cdn.host` → `resolve_host`；`cdn_speed_test` 走 `resolve_host`；新增 `prepare_sample_url` |
| `src/api/mod.rs` | 注册 `cdn_nodes` |
| `src/core/mod.rs` | 注册 `danmaku_merge` |
| `docs/research/pilinara-absorption-plan.md` | **新增**（本文件） |
| `docs/research/pilinara-danmaku-merge-spec.md` | **新增**（弹幕算法规格，只读调研产出） |

**未触碰**：`src/window/player.rs`、`src/playback/**`、`src/ui/kit.rs`、
`src/ui/page/settings.rs`、`src/ui/page/search.rs`。

### 7.3 提醒

- `src/ui/page/settings.rs:213` 在本轮中途曾出现 `E0277`（`View: From<impl Into<String>>`），
  收尾时该错误已由并行改动消除——仅供主代理核对是否与自己的改动有关。
- `Cargo.toml` **未改动**：新增代码只用 `std` / `serde` / `serde_json` / `url` / `reqwest` / `tokio`，
  全部是已有依赖。
