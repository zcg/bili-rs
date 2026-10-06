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

### 5.1 BiliDesk 对照轮新增的"下一步"（按投入产出比排序）

> 全部来自 §三点七的 4 份报告。**每条都带可复核的落地位置**，不是"建议调研"而是"照做"。

| 序 | 项 | 落地位置 | 量 | 备注 |
|---|---|---|---|---|
| 1 | **B1** `11201`/`11202` 按成功处理 | `api\mod.rs:267` 旁加 `is_already_done()`；`api\video.rs:3139`/`:3166` 改判定 | **XS** | 纯 bug 修复，改动最小收益最直接 |
| 2 | **PCDN 双判**（域名 + `os=mcdn` query） | `api\video.rs::is_pcdn_url:2837` | **S** | BiliDesk 实测过伪装域名（`edge.mountaintoys.cn`），只看域名会静默失效 |
| 3 | **免登录提档四件套** | `api\video.rs:2270` 的 `VideoPlayUrlParams`；复用 bpi-rs `dm_img_query_pairs()` | **S** | 现在匿名只有 360P/480P，四件套成组才生效（BiliDesk 有 2×2 必要性矩阵） |
| 4 | **F1/F2 亚克力宿主侧** | `app.rs:2931-2941` 内容底 `a:0`→`0x4D`；`diag!` 打 `backdrop_is_supported()` | **S** | F1 是"不改库就能看到效果"的那条；⚠️ 与 `kit.rs::card_bg` 深色 `a:0` 的有意设计**冲突，必须一起改**（否则底色变实、卡片更看不见） |
| 5 | **补「铺满窗口」中间态** | `player.rs:3400`（`WindowPresenter::FullScreen`）与 `:9901`（侧栏缩到 0）拆成两个状态 | **S** | BiliDesk 的「铺满窗口」= 收起侧栏但仍是窗口；bili-rs 把两件事绑在 `fullscreen` 一个变量上 |
| 6 | **B2** buvid 落盘持久化 | `api\auth.rs` 加 `buvid_path()`/`save_buvid()`；`api\mod.rs:154` builder 前注入 | **M** | 登出后补种同一对 buvid，别每次开机都是新设备 |
| 7 | **F3/F6 材质参数真正下发** | 宿主侧 F3（`AcrylicThin` 降级/隐藏）；库侧 F6（`apply_window_backdrop` 改用 composition controller） | S / **L** | ⚠️ F6 需**推翻 `mod.rs:1289-1299` 的既有决策**（那段注释明说手搓 controller 曾导致"深色下平板一块、浅色下亮板"，并列举了主题传播 / input-activation 状态 / 材质自身 opacity 默认值三处要自己扛）。**不是"接上死代码"那么简单**，方案必须先回答"那三处怎么解决" |
| 8 | **托盘常驻 + 自动检查更新** | 新增（`rg 'Shell_NotifyIcon\|NOTIFYICONDATA'` 与 `check_?update` 均**零命中**） | **M** | BiliDesk 有但无文档，需自己设计；纯宿主侧、**无接口不确定性**，投入产出比最高的一块 |
| 9 | **B3** APP 卡片播放数/弹幕数恒 0 | `api\video.rs:184-185` | **S** | ⚠️ 先核对卡片是否在 `view==0` 时隐藏该字段；`:149` 注释记载这是有意设计（播放量以文本进 `reason`），若 UI 已兼容则不是 bug |
| 10 | **`guarded` 覆盖面** | `api\risk_control.rs` 只有 2 个调用点，fav/up/comment/live/article/pgc/auth 全裸调 | **M** | 与 §5.1 之外的独立项；补齐后风控文案才会统一 |
| 11 | **三态主题 + 表面色深浅两套 α** | `prefs\appearance.rs` 加 `ThemeMode`；`kit.rs` 的 `card_bg`/`content_should_be_transparent` 跟着分叉 | **M** | 与 F1/F4 绑定做。也是"亚克力看起来不一样"的候选成因之一 |
| 12 | **弹幕 protobuf 分段** | `api\video.rs::danmaku_raw:1883`；需先给 bpi-rs 的 `danmaku/web.rs` 接上解码 | **L** | 这是 §五.4 那条屏蔽规则问题的**根因**，一并解决；但会动 `danmaku_merge.rs`（100KB）的输入假设 |
| 13 | **分区浏览** | `ui\page\home.rs` + `api\video.rs` 加 `region_feed(rid, page)` | **S** | 接口简单，风险低 |
| 14 | **私信消息** | 新增 `api\message.rs` | **L** | ⚠️ **排最后**：`gaia-vgate` voucher 与现有 `risk_control.rs` 的 `grisk_id` 不是一回事，第三方客户端获取链路无稳定公开方案 |
| 15 | **短视频本地合流** | — | **L** | **不建议做**：动机在 Erika 双流合成下不成立（那是 LibVLC 的开销），且纯手写 MP4 muxer 工程量远超收益 |
