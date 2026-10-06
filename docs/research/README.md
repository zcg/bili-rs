# 调查报告索引

本目录是 2026-09-14 那轮"播放体验 + 界面重构"工作的调查底稿。每份文档都标注了证据来源
（`文件:行号`、commit、或运行日志实测），可以单独阅读；本页只做导航与**结论位置**索引。

> 阅读顺序建议：先看**与本轮改动直接相关**的 ①②③④，需要查证时再翻其它。

## 一、播放体验（源 / 缓冲 / 卡顿）

| 文档 | 一句话 | 关键结论在哪 |
|---|---|---|
| `piliplus-cdn-playbook.md` | PiliPlus / PiliNara 的 CDN 与测速**全链路**（测速时机、方法、记忆、播放中行为、设置项），末尾给了 bili-rs 的落地设计 | §1 触发时机（**结论：两家都没有自动测速**）、§4 播放中（**从不换源**）、§8 落地设计 |
| `bili-rs-source-paths-audit.md` | bili-rs **所有会新开连接/重开流的 12 条路径** + 611KB 运行日志的实测统计 | §"路径清单"、§"日志实测"、§"无效劳动" |
| `playback-starvation-rootcause.md` | "一卡一顿"的根因排序（需求码率估算失真、饥饿判据死区、内核为救音频丢视频帧、UI 线程负担…） | §"卡顿根因排序" |
| `piliplus-playback-strategy.md` | PiliPlus 的内核参数（mpv 配置逐项取值）、失败恢复、与 bili-rs 的对照 | §1 内核与参数、§4 可搬清单 |
| `research_report_cdn_switch_vs_piliplus.md`（仓库根目录） | 更早一轮的 CDN 对照研究：**Erika 每 256KB 一个 Range 请求 = 对 CDN 而言像"下载器"**，而 mpv 是一个 GET 顺序读到尾 | 执行摘要、§4 |

## 二、界面与交互

| 文档 | 一句话 | 关键结论在哪 |
|---|---|---|
| `ui-redesign-spec.md` | 设置页的**评审 + 新设计规格 + 实施记录 + 验收清单**（含外部产品调研结论） | "评审结论"、"设计规格" |
| `bili-rs-settings-search-audit.md` | 设置页的**逐项盘点**（21 个设置项、控件类型、持久化字段）与搜索页两个缺陷 | A 节（设置页）、B 节（搜索页） |
| `bili-rs-player-defects.md` | 播放页用户反馈的**五个现象逐个定位到行**（圆角不一致、分享弹窗飞走、控制条被破坏、弹幕开关失效、横条卡住） | 五个现象各一节 |
| `piliplus-player-ui.md` | PiliPlus 播放页控制条的结构、响应式、面板形态、操作栏、可吸收细节 | §1 控制条、§2 响应式、§6 可吸收细节 |
| `settings-ia-external-research.md` | 设置页信息架构的**外部取证**（Windows 官方规范 / Community Toolkit / VS Code / JetBrains / PowerToys，带 URL） | 各产品一节 |
| `reactor-capability-audit.md` | windows-reactor 的**控件能力与缺口**：什么能做、什么不能做、缺的怎么补库 | §1 圆角、§3 弹层定位、§4 布局响应式、§6 缺口表 |

## 三、PiliNara（PiliPlus 的第三方 fork）

| 文档 | 一句话 |
|---|---|
| `pilinara-absorption-plan.md` | **30 项可吸收清单**（含可行性 ✅宿主侧/🟡需内核/⛔不适合、成本、优先级）+ 已落地的两项 + 接线点 |
| `pilinara-deltas.md` | 早期一轮差异调查（457 个 fork 独有提交、lib 下 +27614/−3905、约 110 个新设置键） |
| `pilinara-danmaku-merge-spec.md` | 弹幕合并算法的**规格与逐条行号**（归一化、字符距离、2-gram 余弦、时间窗聚类、代表取值、字号放大） |

## 三点五、pakku.js（原实现，PiliNara 的上游）

| 文档 | 一句话 | 关键结论在哪 |
|---|---|---|
| `pakku-port-spec.md` | pakku.js **原实现**的完整复刻规格（6 阶段全貌）+ **与 `src/core/danmaku_merge.rs` 的 38 项差异表** + Rust 落地方案 + 需补单测清单 | **§2 差异表**（38 项，尤其 D1 条数标记格式、D2 放大门槛、D4-D6、D25）、**§1.9 条数标记**、**§1.10 放大曲线**、§3.1 增量 vs 重写结论、§5 待定夺的三个设计问题 |

## 三点七、BiliDesk 对照轮（2026-10-06）

> 调研对象：`D:\Projects\BiliDesk`（WPF/.NET 8 + LibVLC）。四个子代理各出一份报告，
> 全部为**只读调研**，未改动任何源码（bili-rs / BiliDesk / windows-rs 三库均只读）。

| 文档 | 一句话 | 关键结论在哪 |
|---|---|---|
| `bilidesk-api-delta.md` | **API 端点全量对比**（12 组能力 + 私有消息/动态流等）。bpi-rs 是 path 依赖，源码可逐行复核，**无"未知"降级项** | §2 工程机制对比（WBI / UA / buvid / 风控 / 错误码对账）、§3 吸收项（3 条 P0）、§4 不该抄 |
| `bilidesk-cdn-playurl-delta.md` | **取流 / CDN 线路 / 播放中恢复**对比 | §3「三条 BiliDesk 结论在 256KB 分段模型下必须重新实测」、§5 吸收项（A1/A2/A7）、**并指出 §8.0 基线已漂移三条** |
| `bilidesk-acrylic-delta.md` | **亚克力视觉差异根因**，查到 windows-reactor 实现层 | §「是不是真亚克力」判定、§P0 F1/F2/F3（宿主侧 S 级）+ F6（库侧 L 级） |
| `bilidesk-feature-gap.md` | **功能面盘点**：缺口 6 项 / 优势 9 项 / 两边都有但一方弱 5 项 / 该搬 4 项 / 不该搬 7 项 | §1 缺口、§2 优势、§5 不该搬、§7 落地顺序 |

### 四份报告的交叉结论（先看这个）

| 主题 | 结论 |
|---|---|
| **风控** | **bili-rs 压倒性更强**，`risk_control.rs` 有分级判定 / 退避阶梯 / 单飞 / gaia 换票 / 极验 / vtoken 跨会话持久化 / 12 个单测；BiliDesk 只有"遇 -403 换密钥重试"。**但 `guarded` 全仓只有 2 个调用点**（`video.rs:864`/`:2278`），而 `risk_control.rs:46-48` 自述规范是"所有调用点都应经 guarded"——fav/up/comment/live/article/pgc/auth 全裸调 |
| **CDN** | BiliDesk 的 9 家镜像表不如 bili-rs 的 25 地区/362 节点表；但 BiliDesk 的**「测速即校验」「可换 host 模板判定」「PCDN 双判」「每层兜底」四条原则**是 bili-rs 缺的 |
| **取流** | bili-rs 缺**免登录提档四件套**（`try_look=1` + `dm_img_*`），匿名只能拿 360P/480P——BiliDesk 实测（`ApiClient.cs:1300-1308` 的 2×2 矩阵）四件套成组才生效。bpi-rs **已有** `dm_img_query_pairs()` 却从未调用 |
| **亚克力** | 是 **DWM 层级真亚克力**（`DWMSBT_ACRYLIC=3`），但 `apply_window_backdrop`（`windows-rs .../winui/mod.rs:1282-1355`）**只对 `Solid` 读 `WindowBackdropTuning`**，Acrylic/Mica 全不读 → 整套装填参数的 lerp 曲线与两个滑块**对渲染零影响**。且 `IDesktopAcrylicBackdrop_Vtbl`（`bindings.rs:10200-10202`）是**空 vtable**，而能力齐全的 `IDesktopAcrylicController_Vtbl`（含 `SetKind`/`SetTintColor`/`SetTintOpacity`/`SetLuminosityOpacity`/`SetFallbackColor`）就在同一文件 |
| **弹幕** | bili-rs 走 **XML**（`x/v1/dm/list.so`），BiliDesk 走 **protobuf 分段**（`x/v2/dm/web/seg`）。这不是"多一个数据源"——XML 的 `p[9]` 不是发送者等级，导致 `[用户名]`/`level:` 屏蔽规则**在点播恒不命中**（已记在 §五.4） |
| **不该抄** | 三份报告一致：① BiliDesk 删 APP 推荐流不能照做（bili-rs 是 web/APP 双通道给用户选；且 BiliDesk 只有一条路才做的取舍）② WPF `WS_CAPTION`/`WS_SYSMENU` 全套是 WPF 特有，WinUI 3 下不适用 ③ 4000 行单文件 ApiClient 不能抄 |

### ⚠️ 三条已确认的现存缺陷（不是"可吸收项"，是 bug）

| 编号 | 缺陷 | 位置 |
|---|---|---|
| B1 | `11201`/`11202`（已收藏/已取消收藏）被当成失败 → 用户点收藏时若已在该夹，UI 弹"收藏失败"，**而状态其实早已达成** | `api\video.rs::favorite_video:3139`（`unfavorite_video:3166` 同理） |
| B2 | buvid3/4 不落盘 + 登出时主动丢弃 → **每次开机都是"新设备"**（`ensure_buvid_cookies` 只种 jar，`has_buvid_cookies()` 快路径仅单进程内有效；`AUTH_COOKIE_NAMES` 含 `buvid3`） | `api\mod.rs:154` builder、`api\auth.rs:407-411` |
| B3 | `app_feed_items` 把 `view`/`danmaku` 硬编码为 0，所有 APP 源卡片的播放数与弹幕数都显示 0 | `api\video.rs:184-185`（**注意：这是 `:149` 注释记载的有意设计**——播放量以文本放 `reason`。是否算 bug 取决于卡片是否在 `view==0` 时隐藏该字段，**待核对**） |

---

## 四、本轮落地的代码在哪

- 播放策略中枢：`src/playback/policy.rs`（阈值常量、`decide()`、单测）
- 播放页：`src/window/player.rs`（两行控制条、操作栏、分享 Flyout、自愈阶梯、单调缓冲前沿、按需渲染、诊断浮层）
- 源与节点：`src/api/cdn.rs`、`src/api/cdn_nodes.rs`、`src/api/video.rs`
- 弹幕合并（pakku 规格）：`src/core/danmaku_merge.rs`（`₍N₎` 前缀标记 / 放大门槛 5·底 5 / `mode_elevation` / 拼音级）
- 弹幕屏蔽规则引擎：`D:\Projects\Erika` `crates/erika/src/danmaku/rules.rs` + 设置页「屏蔽规则」编辑区 + 诊断浮窗三行（命中/规则数/规则错误）
- 排布性能：`D:\Projects\Erika` `crates/erika/src/danmaku/dfm_core/retainer.rs`（compact 队首前缀弹出、`placement_report()`）
- 瞬时断流宽限：`D:\Projects\Erika` `crates/erika/src/source.rs`（`read_range_with_transient_wait`）
- 形状 token：**元素级**，**不用** `App::theme_resources`——那条全局注入实测会启动即崩（`0x80040111`），库侧保留能力但已标注禁用
- 设置页 / 搜索页：`src/ui/page/settings.rs`、`src/ui/page/search.rs`
- UI 库侧改动：`D:\Projects\windows-rs`（元素级圆角 7 控件 / `resource_overrides` 10 控件、`LocalSender::is_alive`、`AutoSuggestBox::QuerySubmitted`、窗口位置与居中、动画能力）

## 五、已知的"下一步"（本轮仍未做）

1. **播放卡顿的 CDN 请求画像**：内核顺序预取是"一请求一段"（段大小自适应，上限 256KB），1080P 下等效每秒约一个 Range 请求；mpv/PiliPlus 走顺序长读，整片只有个位数请求。**这是"是否被 CDN 限速"这一假设唯一的实测入口**——需要给 `Erika/crates/erika/src/source.rs` 的 `SourceDiagSnapshot` 加"累计 HTTP 请求数"，并在诊断浮窗显示"请求 N 次 · 均 X KB"。有它才能用真实数据判定卡顿根因。
2. **URL 签名过期（`deadline`）主动刷新**：`src/playback/url_ttl.rs` 的判定函数已就绪但**仍未接进 500ms 轮询**，长视频（>2h）到期靠"403 → 自愈链 → 重拉"兜底。模块头部已如实记录：主动刷新需要一条"后台重拉 + 原位续播"的新路径，**无法离线验证**（要真播满 2 小时），因此没有在未验证的情况下上线。
3. **mode 7 高级弹幕**：Erika 目前在解析与准备两处丢弃、`dfm.rs` 无 Special 分支。调研结论、3 处精确改动点与 14 项载荷字段格式见 `docs/research/danmaku-factory-absorption.md` §3。
4. **`[用户名]` / `level:` 屏蔽规则在点播恒不命中**：点播走 XML，只提供 `user_hash`（`<用户标识>` 规则已可用），不提供用户名与等级——实测 `p` 第 9 段不是发送者属性（同一 hash 多条该值互不相同，取值 1~10 超出 Lv0–6）。设置页语法说明已如实标注；要真正可用需接入 protobuf 弹幕通道。
5. **候选测速口径**：仍是"64KB / 2s、从发起计时"，可改为 PiliNara 的"首包后计时 + 2MB / 5s"，并把缓存 key 从"含签名的完整 URL"改成 host 粒度。
6. **系统集成（SMTC）**：Windows 媒体键 / 系统播放浮层，PiliNara 已有，bili-rs 完全缺失。
7. **需 Erika 配合的 5 项**：色彩滤镜、音频延迟、音量 >100%、副字幕轨、缓冲滞后阈值可配。

### 5.1 BiliDesk 对照轮新增的"下一步"

> 全部来自 §三点七的 4 份报告。**每条都带可复核的落地位置**，不是"建议调研"而是"照做"。
>
> **进度**：✅ 7 项已完成 · ⬜ 7 项未做 · 🚫 1 项明确不做

| 序 | 项 | 落地位置 | 量 | 状态 | commit |
|---|---|---|---|---|---|
| 1 | **B1** `11201`/`11202` 按成功处理 | `api\mod.rs::is_already_done` + `swallow_already_done`；`api\video.rs` 两条收藏链路接入 | XS | ✅ | `b5854db` |
| 2 | **PCDN 双判**（域名 + `os=mcdn`） | `api\video.rs::is_pcdn_host` 第 6 条 | — | ✅ **本已满足**，补了交叉验证文档 | `076f747` |
| 3 | **免登录 1080P** | `bpi-rs` 加 `VideoPlayUrlParams::dm_img()` + 六个 PiliPlus 参数；`prefs\playback.rs::no_login_1080p`；`api\video.rs::playable_ceiling` | S | ✅ **已真机验证** | `1156a56` → 真凶在 `ebea6be` |
| 4 | **F1/F2/F3 亚克力宿主侧** | `app.rs` 内容底 `0x4D`+中性色；`ui\kit.rs::card_bg` 按材质分叉；`appearance.rs::diag_material_support` + 外观页提示；`AcrylicThin` 下线 + 加载时迁移 | S | ✅ | `0aa5756` |
| 5 | **补「铺满窗口」中间态** | `player.rs` 新增 `panel_collapsed` + `panel_is_hidden()`；控制栏加按钮 | S | ✅ | `62390cf` |
| 6 | **B2** buvid 落盘持久化 | bpi-rs 加 `buvid_pair()`/`set_buvid_cookies()`；`api\auth.rs::buvid.json`；`api\mod.rs` builder 前注入；登出复用同一对 | M | ✅ | `b5854db` |
| 7 | **B3** APP 卡片播放数恒 0 | `api\video.rs::parse_cn_count`（+7 个单测） | S | ✅ | `b5854db` |
| 8 | **`guarded` 覆盖面** | `api\risk_control.rs` 只有 2 个调用点，fav/up/comment/live/article/pgc/auth 全裸调 | M | ⬜ | — |
| 9 | **三态主题 + 表面色深浅两套 α** | `prefs\appearance.rs` 加 `ThemeMode`；`kit.rs` 跟着分叉 | M | ⬜ | — |
| 10 | **托盘常驻 + 自动检查更新** | 新增（`rg 'Shell_NotifyIcon\|NOTIFYICONDATA'` 与 `check_?update` 均**零命中**） | M | ⬜ | — |
| 11 | **分区浏览** | `ui\page\home.rs` + `api\video.rs` 加 `region_feed(rid, page)` | S | ⬜ | — |
| 12 | **F6 材质参数真正下发** | `windows-rs` 的 `apply_window_backdrop` 改用 composition controller | **L** | ⬜ ⚠️ | — |
| 13 | **弹幕 protobuf 分段** | `api\video.rs::danmaku_raw`；需先给 bpi-rs 的 `danmaku/web.rs` 接解码 | **L** | ⬜ ⚠️ | — |
| 14 | **私信消息** | 新增 `api\message.rs` | **L** | ⬜ ⚠️ | — |
| 15 | **短视频本地合流** | — | L | 🚫 **不做** | — |

#### 三个 ⚠️ 的共同前提（做之前必须先解决）

| 项 | 卡在哪 |
|---|---|
| **F6** | 需**推翻 `windows-rs/.../winui/mod.rs:1289-1299` 的既有决策**——那段注释明说手搓 composition controller 曾导致"深色下平板一块、浅色下亮板"，并列举了要自己扛的三处（主题传播 / input-activation 状态 / 材质自身 opacity 默认值）。**不是"接上死代码"那么简单**，方案必须先回答那三处 |
| **弹幕 protobuf** | 会动 `core\danmaku_merge.rs`（100KB）的输入假设。**但它顺带能解决 §五.4**（`[用户名]`/`level:` 屏蔽规则恒不命中）—— 那是 XML 通道的字段天花板，不是规则引擎的 bug |
| **私信** | `gaia-vgate` voucher 与 `risk_control.rs` 已有的 `grisk_id` **不是一回事**，不能复用。第三方客户端获取链路无稳定公开方案；BiliDesk 能跑通但没在文档里写清细节 |

#### 仍未实测、会推翻现有结论的一件事

**可换 host 的模板边界**。BiliDesk 实测 `*.mcdn.bilivideo.cn` 换 9 家镜像 **36/36 全 403**（签名与该 host 绑死）；本项目 `replace_mirror_host` 只看 `/upgcxcode/` 路径、**不看模板 host**，代码注释还断言"mirror 对 mcdn 同样 200"（无探针记录）。

- 该结论在 256KB 分段模型下**必须重新实测**（BiliDesk 数字来自 256KB/3s/连续 GET，本项目 64KB/2s/含建连）
- 矩阵未出结果前**不要**删掉 `PCDN_FALLBACK_MIRROR` 兜底替换
- 已记在 `api\video.rs::is_pcdn_url` 的文档注释里

### 5.2 免登录 1080P：真凶不在参数侧（2026-10-06 已实机验证）

**结论**：这一项最终生效靠的是 `ebea6be`，而真凶既不在 `try_look`/`dm_img_*`，
也不在 `gaia`/`fnval`，而在**客户端自己的选流天花板**。

#### `data.quality` / `accept_quality` / `dash.video[]` 三者不可混用

同一个坑的两面。实测（免登录、请求 `qn=120`）：

```text
data.quality    = 64                                ← 声称"本次生效 720P"
accept_quality  = [112, 80, 64, 32, 16]            ← 声称"支持到 1080P+"
dash.video[]    = id 80 / 64 / 32 / 16 各三条        ← 实际最高只到 80
```

| 字段 | 语义 | 能否当作可用档位 |
|---|---|---|
| `data.quality` | 声称本次实际生效档 | ❌ 会**报低**（64，而实际给了 80） |
| `accept_quality` | 声称该视频支持哪些档 | ❌ 会**列高**（112，而实际没给流） |
| `dash.video[]` 中 `base_url` 非空的 `id` | 实际给了带地址的流 | ✅ **唯一可信** |

`api::video::playable_ceiling()` 用的就是第三行。**后果**：
- 1080P+（`qn=112`）匿名**拿不到** —— 它只在 `accept_quality` 里，`dash.video[]` 里没有带地址的 112 流。
- 服务端哪天真给匿名下发 1080P+，客户端**自动会用**，不需要改代码。
- **不要**改成读 `accept_quality` —— 那会重犯"菜单显示 1080P+、点了失败回落"。

BiliDesk 侧独立记录过 `data.quality` 那一面（`docs/技术-B站API清单.md` §4：
「判断清晰度必须看 `dash.video[].id`，不能看它」），但没提 `accept_quality` 那一面。

#### 三轮修法为什么全错

| 轮次 | 做法 | 结果 |
|---|---|---|
| 1 | 读 BiliDesk 的「2×2 必要性矩阵」→ 改 `dm_img` 值形状 | ❌ |
| 2 | 读 PiliPlus 源码 → 补 `gaia_source` / `isGaiaAvoided` | ❌ |
| 3 | 读 PiliPlus 源码 → 改 `fnval` 16→4048 | ❌ |

真正解决问题的是**加一条诊断把服务端响应结构打出来**（`17d7cbf`），一次运行就切开了
两种可能：响应里有 `id=80` 但 `base_url` 空（服务端压档 → 改参数）vs `base_url` 满
（参数已够 → 改选流逻辑）。

**教训**：排查"服务端返回了什么"类问题时，**先测量再改代码**。别的项目的实现只能当
"这个方向有人试过"的线索，不能当答案 —— 尤其当那份实现也只测了参数组合、没测完整
请求集时。

> 副作用提示：`fnval` 已全局改为 4048（对齐 PiliPlus），所以 1080P+/4K/HDR 会进入
> `accept_quality`。**播放仍按请求的 `qn` 选流**，拉得到 ≠ 会自动升上去。

### 5.3 视频编码切换（AVC / HEVC / AV1）（2026-10-06 落地）

#### 三处入口

| 位置 | 作用范围 | 写什么 |
|---|---|---|
| 控制栏「编码」按钮 | **当前这一支视频**，立即生效 | `prefs::playback::set_codec()` |
| 设置页「默认编码」 | 之后打开的视频 | 同上（**同一份**） |

两者刻意写同一份偏好：用户不需要维护"临时选择"和"默认选择"两套状态。
点完控制栏，下次打开默认也是它 —— 这是有意的，不是副作用。

#### 选流规则：**天花板 → 画质 → 编码**

判据抽成
`api::video::stream_sort_key(id, codecs, prefer, ceiling) -> (bool, u64, bool, u8)`，
`max_by_key` 取最大，四个键依次是 **不超天花板 / 画质 / 命中编码偏好 / 兼容序**。
两处调用点（UGC 主路径、bangumi 兜底）共用它。

> ⚠️ 本节写于 `d18dfad`，当时还没有天花板键；`50836ec` / `2dc4bfc` 补上了。
> 键序变更后的完整说明在 `stream_sort_key` 的 rustdoc 里，以代码为准。

**第一键 `id <= ceiling` 是 2026-10-06 的真机回归**：`ceiling` 按请求 qn 封顶了，
选流却不管，于是请求 4K(120) 仍挑到 `id=126` 杜比视界
（`hvc1.2.4.`**`H`**`150.90` 的 `H` 是 HDR 标记）→ 按钮写 4K、画面是 HDR，
**整屏过曝**。加上第一键后标签与画面共用一把尺子。

**唯一真源**：`stream.actual_qn` 直接等于**真正选中那条流的 id**（`2dc4bfc`）。
三种取法的取舍：取天花板 = 过曝 bug；取请求 qn = 服务端降档时说谎；取选中 id =
三者同源、结构上不可能不一致。`ceiling` 因此退化为**纯选流约束**。

**顺序不能反**，而这件事**在常见视频上看不出来**：1080P × 三条编码齐全时，
键序怎么排，选出来的都是 1080P 里偏好的那条。只有**老视频 / 单编码视频**、
以及**天花板之上的特殊格式（杜比/HDR）**才暴露差别：

```
1080P: hvc1, av01          ← 没有 avc1
 720P: avc1                ← 用户偏好 avc1

编码前置 → 选 720P/avc1  ❌
画质前置 → 选 1080P/hevc1 ✅
```

编码前置会让 `playable_ceiling()` 白算 —— 它刚算出"能放 1080P"，选流逻辑
又自己丢掉，**症状与本轮修掉的免登录 1080P bug 一模一样**（菜单写着 1080P、
实际放 720P）。已用 9 条单测钉住键序（`stream_sort_key` 相关），含「请求 4K 绝不能选到 126 杜比」「显式请求杜比要照常给」「天花板之外全被挡时退化不筛空」。

#### 记录「实际选中」而不是「请求的」

`PlayStream` 新增 `codec` / `codec_name` / `video_bandwidth`，回填进
`VideoDetailModel.current_codec` / `current_codec_name` / `current_bandwidth`。

**必须记实际值**：请求的 `qn` 只说明要了哪一档画质，完全推不出拿到的是哪种编码
—— 同一档位下三条流都由服务端下发，选哪条是客户端决定的。而"这条流到底是
HEVC 还是 AVC"除了这几个字段无处可查（URL 里没有、内核也不回报）。

**切失败要如实说**：老视频常常只给 AVC，用户选了 HEVC 也会退回 AVC。此时
控制栏按钮显示**实际在播的 AVC**（不显示撒谎的标签），日志记
`[codec] 请求 Hevc，服务端没给该编码，实际取到 Avc`。

#### 内核不需要新能力

| 操作 | 字节是否相同 | 内核支持 |
|---|---|---|
| 换 CDN host | ✅ 相同 | ✅ 零缓存丢失（已支持） |
| 换编码 / 换画质 | ❌ 不同 | 走画质切换那条路（已支持） |

编码切换复用 `switch_qn_request` 的流程：重拉 playurl（**画质沿用当前实际档**，
换编码不该顺带改画质）→ 记位置 → 重建流 → Ready 后 seek 回位。物理上必然有
一次重缓冲（解码器要重新初始化），躲不掉。

#### 诊断窗：声明码率 ≠ 实测吞吐

用户问过"码率和网速是不是一回事"——**不是**，必须分开摆：

| 显示项 | 来源 | 会不会变 | 含义 |
|---|---|---|---|
| 编码 | `dash.video[].codecs` | 一个视频固定 | 这条流是 AVC/HEVC/AV1 哪条 |
| **声明码率** | `dash.video[].bandwidth` | 一个视频固定 | 服务端说"这档**应该**多少码率" |
| **实测吞吐** | 内核 `est_bps`（2s EMA） | 实时波动 | 你**实际**能收到多少 |

**播放时的实测吞吐天然低于下载速度** —— 播放器只按需拉、不跑满带宽，多出来的
进缓冲。所以判据不是"实测 < 下载速度 = 有问题"，而是「**实测 ≥ 声明码率 = 够播**」。
诊断窗直接把余量算出来（"够播，余量 42%" / "实测只有 61% —— 不够播，该换编码或降档"），
否则用户得自己拿两行数字做除法。

⚠️ 早期这里写过"Erika 每 256KB 一个 Range 请求，省码率 = 请求数等比减少，收益被
放大数倍"—— **那是旧状态，写错了**。Erika 现在是**顺序长读**（单条持续读的长
连接，生产默认），旧分段路径只作兜底。所以选 HEVC 的收益就是朴素的"省一半带宽"。