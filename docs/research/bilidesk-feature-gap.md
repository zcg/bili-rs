# BiliDesk 功能面差异盘点（对照报告）

> **对照项目**：`D:\Projects\BiliDesk`（WPF / .NET 8 / LibVLC）
> **本项目**：`D:\Projects\bili-rs`（Rust / WinUI 3 + windows-reactor / **Erika 内核**）
> **定位**：本文只盘点**产品功能面**的差异（有没有、体验如何），**不重复** API 端点级对比
> （见 `bilidesk-api-delta.md`）与取流 / CDN 策略对比（见 `bilidesk-cdn-playurl-delta.md`）。
>
> **证据标注**：【事实】= 有 `文件:行号` 可复核；【推断】= 推理得出；【待实测】= 需真机验证。
>
> **本次未修改任何源码**（两个仓库均只读）。

---

## 0. 结论速览

| 维度 | 判定 |
|---|---|
| **BiliDesk 独有、bili-rs 缺失** | **6 项**（见 §1），其中 **2 项是真缺口**（弹幕 protobuf 分段、私信） |
| **bili-rs 独有、BiliDesk 缺失** | **9 项**（见 §2），bili-rs 在**播放策略 / 弹幕算法 / 材质粒度**上明显更强 |
| **两边都有但一方更弱** | **5 项**（见 §3） |
| **BiliDesk 值得直接搬的** | **4 项**（见 §4） |
| **明确不该搬的** | **5 项**（见 §5） |

**一句话**：BiliDesk 是一个**功能横向铺得比较全**的客户端（尤其在"内容浏览的边角"上），
但它的**播放内核能力明显弱于 bili-rs**。可搬的主要是**弹幕数据源**、**私信模块**、
**系统集成（托盘 / 更新）**这三块；CDN / 取流 / 播放策略那块 BiliDesk 只有浅一层，
已有两份专门报告在跟。

---

## 1. BiliDesk 有、bili-rs 完全没有（功能缺口）

### G1 · 弹幕走 protobuf 分段接口（★ P0）

| 项 | 内容 |
|---|---|
| BiliDesk | `ApiClient.cs:1714` `FetchDanmakuSegmentAsync` → `GET /x/v2/dm/web/seg`（protobuf，按 6 分钟分段），`:1660` 有 `segCount = Math.Min(segCount, 120)` 上限保护 |
| bili-rs | **XML**：`video.rs:1890` 走 `api.bilibili.com/x/v1/dm/list.so`（`DanmakuXmlListParams`）。`video.rs:1876-1880` 注释自认：「来源是点播 XML，**不是 protobuf**……bpi-rs 另有 protobuf 分段接口（`danmaku/web.rs` 的 `seg.so`），但它们在 bpi-rs 里**只返回未解码的字节**，宿主这条链路没有接入」 |
| 影响 | **不只是"多一个数据源"**。XML 通道的字段缺失是**已知的功能天花板**：<br>① XML 的 `p` 属性第 9 段被 bpi-rs 解析成 `block_level`（`video.rs:1909-1911`），**不是发送者等级** —— 实测同一 `user_hash` 的多条弹幕该值互不相同，取值 1~10 超出 Lv0–6。<br>② 因此 `[用户名]` / `level:` 两类屏蔽规则**在点播恒不命中**，只有 `<用户标识>` 规则可用。这条已记在 `docs/research/README.md` §5.第 4 条。<br>③ 没有 `first_class`（滚动 / 固定 / 彩色 / 高级）分类 → 弹幕样式面板拿不到服务端给的权威分类。 |
| 落地位置 | `src\api\video.rs::danmaku_raw`（`:1883`）/ `danmaku_fetch`（`:1860`）。bpi-rs 侧需要把 `danmaku/web.rs` 的未解码字节接上解码（protobuf schema 在 `DmSegMobileReply`） |
| 改动量 | **L**（要碰 bpi-rs 库侧 + 宿主解析层 + 内核条目映射） |
| 风险 | 中。protobuf 分段的 `first_class` / `mode` 语义要逐字段对齐，且**会影响 `danmaku_merge.rs`（100KB 的合并算法）的输入假设** |

> 【待实测】切到 protobuf 段后，`docs/research/README.md` §5.第 3 条「mode 7 高级弹幕」的现状可能一起改善
> ——现在那条是"Erika 在解析与准备两处丢弃"，但根本原因是**宿主根本没给过 mode 7 数据**。这条值得连带验证。

### G2 · 私信消息模块（★ P1）

| 项 | 内容 |
|---|---|
| BiliDesk | 5 个方法 / 6 个接口（`技术-B站API清单.md` §10）：会话列表 `get_sessions`、批量补资料 `account/v1/user/cards`、拉历史 `svr_sync/fetch_session_msgs`、发消息 `web_im/send_msg`、已读 `update_ack`、**gaia 风控凭据** `/x/gaia-vgate/v1/register` |
| bili-rs | **零命中**（`rg 'session_svr\|web_im\|svr_sync\|gaia-vgate\|vc\.bilibili' src` → 0） |
| 难点 | **gaia 凭据是整条链路的前置**。bili-rs 的 `risk_control.rs` 已经有一套完整的极验验证 + vtoken 持久化机制（`restore_vtoken` / `save_vtoken` / `load_vtoken`），**但那是 gaia 的 `grisk_id`，与 `gaia-vgate` 的 voucher 不是一回事**，不能直接复用。 |
| 落地位置 | 新增 `src\api\message.rs`（结构对齐现有 `fav.rs` / `comment.rs` 的薄封装风格）+ 新页面（对齐 `src\ui\page\` 下现有页的写法） |
| 改动量 | **L** |
| 风险 | 高。gaia voucher 的获取链路在第三方客户端里没有稳定公开方案，BiliDesk 能跑通说明有解，但**未在文档里写清获取细节**（只写了 `:3146` 这一个调用点） |

> 【建议】**先不要做**。这是唯一一个"投入大、收益小、且技术不确定性最高"的功能。
> 优先级排在托盘 / 更新 / 弹幕 protobuf 之后。

### G3 · 分区浏览（★ P2）

| 项 | 内容 |
|---|---|
| BiliDesk | 首页 / 榜单 / 分区三类入口（`技术-B站API清单.md` §1，`GetRankingAsync` / `GetRegionRankAsync(rid)` / `GetPopularAsync`） |
| bili-rs | `rg 'region_id\|rid='` → 仅 `sprite.rs` / `virtual_grid.rs` 的无关命中，**无分区概念** |
| 落地位置 | 首页加分区入口（`src\ui\page\home.rs`）+ `src\api\video.rs` 加 `region_feed(rid, page)` |
| 改动量 | **S**（接口简单，`/x/web-interface/newlist` 或 ranking/v2 带 rid） |
| 风险 | 低 |

### G4 · 三态主题（★ P2）

| 项 | 内容 |
|---|---|
| BiliDesk | `技术-亚克力窗口实现.md` §5 记录三态：亮色 / 暗色 / **跟随系统**；且**每种材质都要准备深浅两套 α 值**（`ThemeService.ApplyAcrylicSurfaces`，`:469-543`） |
| bili-rs | **只跟随系统**，无手动覆盖。`src\ui\page\settings.rs:2672` 自述"深浅色主题跟随系统"；`rg 'RequestedTheme\|ElementTheme\|Theme::' src/app.rs src/main.rs` → **零命中** |
| 附带缺口 | 因为只有"跟随系统"一种态，**材质相关的表面色也只有一套**。这正是亚克力子代理要查的"看起来不一样"的一个强嫌疑（详见 `bilidesk-acrylic-delta.md`） |
| 落地位置 | 新增 `Material` 同级的 `ThemeMode { Light, Dark, System }` 偏好项（`src\prefs\appearance.rs`）+ reactor 侧的 `RequestedTheme` 声明 |
| 改动量 | **M**（偏好层 S，但所有页面的硬编码色都要跟着分叉） |
| 风险 | **中偏高**：WinUI 3 的 `RequestedTheme` 是**元素级**属性，reactor 侧是否已暴露需要先确认 |

### G5 · 短视频本地合流（DASH → MP4）（★ P2，且**内核不同要重新评估**）

| 项 | 内容 |
|---|---|
| BiliDesk | `Helpers/DashRemuxer.cs`：**纯字节拷贝、不重编码、不依赖 ffmpeg**。≤3 分钟的视频下载 1080P DASH 后在后台合流成 MP4 缓存播放（`技术-B站API清单.md` §4 的 `ShortVideoRemuxThresholdMs` 分支，`ApiClient.cs:1189-1207`） |
| bili-rs | **零命中**（`rg 'remux\|faststart\|moov'` → 0） |
| **关键前提** | ⚠️ **这个功能的动机在 bili-rs 侧基本不成立**。BiliDesk 做它是因为 LibVLC 对 DASH 双流处理有额外开销（要挂两个 input）。bili-rs 的 Erika 是**wav 合成器直接吃双流**，没有这个开销。 |
| 落地位置 | 不建议落地。若要做，收益只在"反复重看同一个小视频时省起播时间" |
| 改动量 | **L** |
| 风险 | **高**。BiliDesk 文档明确警告产出必须是"完整样本表"的普通 MP4，分片版会**跳转花屏 + 音画不同步**，且列了六个不能改错的点。在 Rust 里手写 MP4 muxer 是完全另一个工程 |
| 结论 | **不建议抄**（理由见 §5） |

### G6 · 搜索历史（★ 存疑，需确认）

| 项 | 内容 |
|---|---|
| BiliDesk | `AppPaths.Init()` 下有 `search_history.json`，`SearchHistory.Load` 在启动序列里 |
| bili-rs | `rg 'search_history\|SearchHistory'` → **48 命中**，集中在 `src\app.rs` |
| 判定 | **bili-rs 已有**，且实现规模比 BiliDesk 大。这条**不是缺口**——列在这里只是为了说明"已核对" |

---

## 2. bili-rs 有、BiliDesk 完全没有（bili-rs 的优势，不要被"抄"覆盖掉）

| # | 能力 | bili-rs 证据 | 为什么 BiliDesk 没有 / 做不了 |
|---|---|---|---|
| A1 | **播放策略中枢**（四级自愈阶梯 L0~L4 + 纯函数决策 + 阈值可测） | `src\playback\policy.rs`（115KB）、`docs\research\piliplus-cdn-playbook.md` §8.2 | BiliDesk **没有播放中换线**：`PlayerWindow.xaml.cs` 的 `backups` 只在 main 为空时取 `[0]`（`:1025`、`:2274`），`EncounteredError` 只弹遮罩（`:463-473`） |
| A2 | **内核零缓存丢失换 host**（双流对照判据） | `policy.rs:74-76,356-363` | LibVLC 做不到（换流 = 重建 input） |
| A3 | **弹幕合并算法**（pakku 规格：2-gram 余弦 + 时间窗聚类 + 代表取值 + 字号放大） | `src\core\danmaku_merge.rs`（100KB）+ `docs\research\pakku-port-spec.md` 的 38 项差异表 | BiliDesk 只有"滚动/顶部/底部渲染"，无合并 |
| A4 | **弹幕屏蔽规则引擎** | `prefs\danmaku.rs`（35KB）+ 设置页「屏蔽规则」编辑区 + 诊断浮窗命中统计 | BiliDesk 只有关键词黑名单 + 智能屏蔽开关 |
| A5 | **材质粒度**：6 种材质 + 浓度滑块 + 透明度滑块 + 3 档圆角 | `prefs\appearance.rs` `Material`（`:54`）、`uses_intensity`（`:92`）、`uses_opacity`（`:98`）、`WindowCorner`（`:130+`） | BiliDesk 只有一个 `bool AcrylicBackground` 开关（`SettingsStore.cs:36`） |
| A6 | **SponsorBlock** | `prefs\sponsorblock.rs` + `player.rs` 11 处接入 | BiliDesk 有（README 提到，默认关闭）—— **两边都有**，但 bili-rs 是设置页一级入口 |
| A7 | **字幕 / 副字幕轨** | `prefs\subtitle.rs`、`api\video.rs::subtitle_tracks`（`:1571`）、`subtitle_vtt`（`:1660`）、`player.rs` 265 处接入 | BiliDesk **零字幕支持** |
| A8 | **专栏文章阅读** | `api\article.rs`（43KB）、`window\article.rs`（61KB）、opus ops 解析（`:414`） | BiliDesk 零 |
| A9 | **封面雪碧图合批** | `core\sprite.rs`（52KB）、`player.rs` 130 处接入 | BiliDesk 零（每张封面单请求） |
| A10 | **风控协调器**（分级恢复 + 极验弹窗 + vtoken 跨会话持久化） | `api\risk_control.rs`（35KB）、`window\risk_verify.rs` | BiliDesk 只有 `allowRetry` 二次兜底 + `App.ReportError` |
| A11 | **PGC / 番剧 + 追番** | `api\pgc.rs`、`window\pgc.rs`、`api\pgc.rs::set_pgc_follow` | BiliDesk 零 |
| A12 | **动态流** | `api\up.rs::up_dynamics`（`:317`）+ `window\up.rs`（166KB） | BiliDesk 有（`/x/polymer/web-dynamic/v1/feed/nav`，`:868`）—— **两边都有** |

---

## 3. 两边都有，但一方更弱

| # | 能力 | BiliDesk | bili-rs | 谁更好 |
|---|---|---|---|---|
| C1 | **铺满 / 全屏** | 两个**独立**状态：①「铺满窗口」= 收起右侧信息栏但**仍是窗口**；②「全屏」= F / 双击（README §「播放器视图」） | **只有一个 `fullscreen` 状态**，它同时做了两件事：`player.rs:3400` 发 `WindowPresenter::FullScreen`（去边框/铺显示器）+ `player.rs:9901-9905` 把简介/侧栏行列尺寸缩到 0 | **BiliDesk**。bili-rs 缺了"窗口态但收起侧栏"这个中间档，而这恰好是桌面端最常用的姿态（一边看视频一边瞄评论） |
| C2 | **主题色 / 强调色** | 单一（B 站粉） | 6 预设 + WinUI ColorPicker 自定义（`prefs\theme.rs:PRESETS`） | **bili-rs** |
| C3 | **弹幕发送** | `GetDanmakuSend`（`技术-B站API清单.md` 未单列，但有 `SendDanmakuAsync` 同族） | `api\video.rs::send_danmaku`（`:3072`）+ `player.rs` 8 处 + `api\live.rs::send_live_danmaku`（`:273`） | **bili-rs** |
| C4 | **搜索历史** | `search_history.json`，启动时 Load | `search_history` 48 处命中 | **bili-rs** |
| C5 | **CDN 节点表** | 硬编码 9 家镜像（`CdnOption.cs:51-76`） | 25 地区 / 362 host，含白名单校验（`api\cdn_nodes.rs::is_valid_node_host:192`）+ 在线刷新 | **bili-rs**（但**注意**：bili-rs 的 UI 入口还没接线，`api\mod.rs:33-36` 有 `#[allow(dead_code)]` 自认） |

---

## 4. BiliDesk 值得直接搬的四项

### V1 · PCDN 检测必须**双判**（域名 + `os=mcdn` query）· P0

- **BiliDesk**：`CdnService.cs:414-444`。实测拿到过 `mv0bz14m.edge.mountaintoys.cn` —— **域名完全看不出 PCDN 特征**，但 query 里带 `os=mcdn`。只看域名会漏掉。
- **bili-rs**：`api\video.rs::is_pcdn_url`（`:2837`）
- **动作**：核对 `is_pcdn_url` 是否同时查了 query 的 `os=mcdn`。这是**纯逻辑修补，S 级改动**，但漏了会让"屏蔽 PCDN"这个开关静默失效。
- 详见 `bilidesk-cdn-playurl-delta.md` 的 P0 清单

### V2 · 「浮在图片上的控件」vs「浮在文字上的面板」必须区分处理 · P0

- **BiliDesk**：`技术-亚克力窗口实现.md` §5 的决策 ③。`OverlaySurfaceBrush`（合集面板，浮在文字列表上）**刻意保持不透明**；`FloatingFillBrush`（工具列，浮在卡片封面上）用半透明。
- **踩过的坑**：早期两者共用一个键，一开亚克力就一起变透 —— 用户报"**亚克力下合集页背景几乎透明**"，根因就是这个（`Colors.Light.xaml:53-60` / `Colors.Dark.xaml:34-41` 为此专门拆出了独立键）。
- **bili-rs**：需要核 `prefs\appearance.rs` 的表面色覆盖逻辑是否有同样的分层
- **动作**：这条**很可能就是"亚克力看起来不一样"的一个真实成因**（详见 `bilidesk-acrylic-delta.md`）

### V3 · 手绘窗口过渡动画一律不要 · 抄这条警告

- **BiliDesk**：`技术-亚克力窗口实现.md` §9 记着——项目里曾有一整套 WPF 自绘窗口过渡动画（整窗 Scale + 淡入 + 动画期间 `BitmapCache` 栅格化整棵树），2026-10-02 **整体删除**改用 Windows 自带动画。
- **连带删掉的 4 个机制都被列为"别复活"**：`SuppressStateTransition` / `ConvergeVisibleThenHold` / `Cover.SuspendVisualUpdates` / **`DisableWindowTransitions`**（写 `DWMWA_TRANSITIONS_FORCEDISABLED=3`）。
- **`DisableWindowTransitions` 的复活最阴险**：系统动画会**静默消失**（窗口照常最大化，只是没有过渡），表现为"改了没用 / 又变成硬切"。
- **动作**：在 bili-rs 的亚克力相关代码里 grep 这 4 个名字，确认没有同类实现。纯文档级吸收，成本几乎为零，但能省掉一次极难排查的坑。

### V4 · 表面色要深浅两套 α 值，不能只压暗一套 · P1

- **BiliDesk**：`技术-亚克力窗口实现.md` §5 决策 ②——直接把色板值压暗会**破坏纯色模式的层次**（纯色模式页面底 236，卡片必须比它亮才像"浮起来"；压到 226 就比页面底还暗，层次反了）。所以纯色用色板原值，亚克力用另一套覆盖值。
- **bili-rs 现状**：只跟随系统一种明暗态，所以可能只有一套
- **动作**：与 G4（三态主题）绑定做

---

## 5. 明确**不该**搬的（BiliDesk 的做法在 bili-rs 语境下是错的）

| # | BiliDesk 的做法 | 为什么不该搬 |
|---|---|---|
| N1 | **单文件 4000 行的 `ApiClient.cs`** | bili-rs 已按 `video / up / comment / fav / live / article / pgc / cdn` 分模块（12 个文件），且底层是 bpi-rs 维护 WBI 签名。手写 = 把 B 站的加密表维护责任接回自己 |
| N2 | **删掉 APP 端推荐流**（`ApiClient.cs:281` 起：实测 `app.bilibili.com/x/v2/feed/index` 对第三方客户端不提供个性化，100 条里命中关注的 UP 只有 1~2 个） | ⚠️ **这条不能照做**。bili-rs 的 `prefs\feed_mode.rs` 明确提供了 **web / APP 双通道**，且 `api\video.rs::feed_index_app_raw`（`:129`）已接好。BiliDesk 是因为**只有 web 一条路**才做了这个取舍（它没别的选择），bili-rs 是**两条路都给用户选**。<br>但 BiliDesk 的实测结论**值得记下来**：APP 通道的内容源确实与 web 不同（"内容源不同"是 `feed_mode.rs:10` 的原话），个性化程度低。用户若反馈 APP 推荐不相关，可考虑加提示。**这需要实测，不接受单方面结论。** |
| N3 | **WS_CAPTION 的三向纠缠全套**（`技术-亚克力窗口实现.md` §6：补回动画 / 摘掉盖任务栏 / 摘 `WS_SYSMENU` 防重复按钮 + `SWP_FRAMECHANGED`） | 这是 **WPF `WindowStyle=None + WindowChrome` 自绘标题栏**的产物。bili-rs 走 **WinUI 3 + windows-reactor**，`WindowVisuals` / `WindowPresenter` 已经是声明式的（`app.rs:3398-3406`），自绘标题栏与系统动画的耦合由库处理。**整套 `SetWindowLongPtr` 玩法不该搬。** |
| N4 | **`fingerprint=false`（刻意关设备指纹取评论）**（`ApiClient.cs:2407-2408`） | 文档没写清理由（"见 :2408 起的说明"）。在 bili-rs 侧关掉设备指纹有**明确已知的代价**：`api\mod.rs:158-162` 记着"缺 buvid 会被 B 站风控 -352 拒绝"，启动时专门调 `ensure_buvid_cookies()` 补齐。**除非能复现 BiliDesk 的具体症状，否则不动。** |
| N5 | **手动重写 WBI 签名 + `PostFormAsync`** | 同 N1。bpi-rs 已在库内处理 |
| N6 | **`GetDownloadUrlAsync`（离线下载）** | bili-rs 没有下载功能。这不是"该抄的"，是**另一个产品线**（下载器要处理磁盘管理、断点续传、版权提示）。建议**单独立项**，不要塞进客户端 |
| N7 | **短视频本地合流**（G5） | 内核不同导致动机不成立；纯手写 MP4 muxer 工程量与风险都远超收益 |

---

## 6. 已核对但**不是**缺口的项（避免下次重复调研）

| 项 | 结论 |
|---|---|
| 弹幕合并 | bili-rs 有且更完整（`core\danmaku_merge.rs`，pakku 规格 + 38 项差异表） |
| SponsorBlock | 两边都有 |
| 雪碧图 / 合批封面 | 只有 bili-rs 有 |
| 动态流 | 两边都有 |
| 搜索历史 | 两边都有，bili-rs 更大 |
| 弹幕发送（含直播） | bili-rs 有且覆盖更全 |
| 字幕 | 只有 bili-rs 有 |
| 专栏 / 番剧 | 只有 bili-rs 有 |
| APP 推荐流 | bili-rs 有双通道（见 N2 的注意） |

---

## 7. 建议的落地顺序

| 序 | 项 | 依据 |
|---|---|---|
| 1 | **V1** PCDN 双判 | S 级改动，漏了是静默失效 |
| 2 | **G1** 弹幕 protobuf 分段 | 唯一的**功能性天花板**（屏蔽规则恒不命中、拿不到 `first_class`）；但要碰库侧，M~L |
| 3 | **C1** 补「铺满窗口」中间态 | S 级改动，纯布局，用户高频姿态 |
| 4 | **V2 + V4 + G4** 表面色分层 + 三态主题 | 三者绑定做；也是亚克力观感差异的主要候选成因 |
| 5 | **系统集成：托盘常驻 + 自动检查更新** | bili-rs **两项都零命中**（`rg 'Shell_NotifyIcon\|NOTIFYICONDATA'` → 0；`rg 'check_?update\|UpdatePrompt'` → 0）。BiliDesk 有（README §「亮色/暗色/跟随系统三态主题，托盘常驻，自动检查更新」）。M 级，纯宿主侧，**无接口不确定性**，是"投入产出比最高"的一块，但 BiliDesk 没写文档，需自己设计 |
| 6 | **G3** 分区浏览 | S 级，接口简单 |
| 7 | **G2** 私信 | **排最后**（技术不确定性最高） |

---

## 附：本报告未覆盖的维度

- **API 端点级差异** → `bilidesk-api-delta.md`（API 端点全量对比子代理）
- **取流参数 / CDN 线路 / 播放中恢复** → `bilidesk-cdn-playurl-delta.md`（CDN 策略对比子代理）
- **亚克力视觉差异根因** → `bilidesk-acrylic-delta.md`（材质对比子代理）
- **UI 细节 / 交互设计** → 未做。`docs\research\piliplus-player-ui.md` 已覆盖 PiliPlus 侧的播放器 UI，BiliDesk 的 `PlayerWindow.xaml{,.cs}`（112KB XAML + 267KB code-behind）是一个独立课题，需要单独立项