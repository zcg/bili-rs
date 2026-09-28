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
