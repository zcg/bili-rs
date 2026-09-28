# bili-rs 设置页 / 搜索页审计（静态代码审计，只读）

- 审计快照：当前工作树（`git rev-parse --short HEAD` = `573a29c`，工作树含大量未提交改动，**本文所有行号以当前工作树为准**）；日期 2026-09-14。
- 范围：`src/ui/page/settings.rs`、`src/ui/appearance_window.rs`、`src/ui/page/search.rs`、`src/app.rs`、`src/prefs/*`、`src/ui/kit.rs`、`src/api/cdn.rs`；对照库 `D:\Projects\windows-rs\crates\libs\reactor`。
- 方法：全仓 grep + 定点阅读；行号均已当日复核。**未做运行时实测**（见 §5 待实测项），未修改任何源代码。
- 已有资料：`.scratch/reports/_LEDGER.md`（I-021 / I-027 / I-034 / I-045 / I-051 / S-007 / S-013 / S-014 / W-073 等条目）已读过并按当前代码复核，§4 列出"已过时/已修"的差异。

---

## 0. 结论速览

| 项 | 结论（一行） |
|---|---|
| A 设置页区块 | 单页垂直滚动渲染 **8 个区块 + 1 个页尾内层滚动列表**，21 个可交互设置项，控件类型 5 种（ComboBox / ToggleSwitch / CheckBox / Button / 色块 Button） |
| A 主要病根 | ①同类设置被拆散（主题色与外观之间夹着空降助手与推荐算法）；②技术内部信息外露（20 个 CDN 主机名与内部代号、`bsbsb.top`、`user_id` 哈希、`WBI`）；③双层嵌套滚动（`settings.rs:559` 外层 + `:576` 内层 440 高）；④标题有 2 套形态、间距 8 档、字号 12 档；⑤`chip_grid` 有 `assert_eq!(len % per_row, 0)` 硬约束（`appearance_window.rs:191-195`），加一项材质就 panic |
| A 方案 | 6 个分类 + "行"形态（icon + 标题 + 摘要 + 右侧控件/当前值）+ 顶部"搜索设置"（对照 PiliPlus 的 8 类左栏 + `settings_search`）；技术字段全部下沉到"关于与诊断 → 诊断信息"折叠区。§1.5 给完整映射表 |
| B1 历史 × | `history_chip` = 内层 Grid[STAR, Auto]：`kit::chip`（8px 圆角、padding 12/5） + 独立 `Button.width(28).height(28).content("✕")`（`search.rs:1247-1264`）。**28px 外框 − 按钮模板默认 Padding（左右各 8）= 12px 内容宽，小于 14px 字号下 `✕` 字形宽度 → 被裁**；根因是"写死 28 + 模板 padding 未清零 + 沿用默认字号"三者叠加，次因是 4 列等宽 `GridLength::STAR` 网格（`search.rs:1156,1201-1206`）没有文本省略保护 |
| B2 回车 | **当前完全没有绑定任何 Enter / KeyDown / QuerySubmitted**：`search_bar_ui`（`search.rs:426-464`）的 `AutoSuggestBox` 只绑了 `on_text_changed`（`:443`），提交只靠右侧按钮 `on_click`（`:450-457`）。reactor 未给 `AutoSuggestBox`/`TextBox` 暴露任何键事件（只有 `AutoSuggestBoxTextChanged` / `AutoSuggestBoxSuggestionChosen`，`generated.rs:11625-11628`），但**仓库内已有现成范式**：`Grid::key_accelerators(KeyAccelerators::new([KeyAccelerator::new(AcceleratorKey::Enter, …)]))`（`player.rs:7887-7896` 弹幕发送框），而搜索栏那一行本来就已经是 `Grid` → 3 行改动即可修好 |
| C 圆角 | 全仓 **20 档** `corner_radius`（0/1/2/3/4/5/6/8/10/12/14/16/18/24/28.5/32/36…），8px 30 处、4px 14 处、6px 13 处、10px 12 处混杂；卡片类 8↔10↔12↔16↔24，按钮类 2↔3↔4↔5↔6↔8↔10↔14 |
| C 色板 | 唯一真源是 `src/ui/kit.rs`（13 个 `pub fn` + `TRANSPARENT`），但内联字面量仍重复：**纯白 22 处 / `0x1F1F24` 缩略图底 7 处 / 品牌粉 `40,FB,72,99` 6 处 / `110,FB,72,99` 3 处 / 28-40 的白色浮层底 3 处**（清单见 §3.3） |

---

## 1. A · 设置页盘点（渲染顺序）

### 1.1 完整区块表（按实际渲染顺序）

容器结构：`sections: Vec<View>`（`settings.rs:145-552`）整体先渲染，`rows`（CDN 复选框 20 行，`:66-142`）**作为容器的第二个子项排在最后**（`:559-590`）。

| # | 区块标题（原文案） | 代码位置 | 设置项（原文案） | 控件类型 | 真源 / 持久化字段 |
|---|---|---|---|---|---|
| 0 | `设置`（18px 页码标题） | `settings.rs:147` | — | TextBlock | — |
| 1 | `偏好画质` | `:149` | 打开视频优先使用所选画质（片源/权限不足时自动取最接近档）… | `ComboBox`（9 项，`Stretch`）`:158-178` | `prefs/playback.rs:31-41 OPTIONS`（`QN_AUTO…QN_360P`）；写盘 `app.rs:2406 playback::save` |
| 2 | `音质偏好` | `:182` | 打开视频优先使用所选音质（片源不支持时自动取最接近档） | `ComboBox`（`Stretch`）`:191-213` | `prefs/audio.rs:37/53`；写盘 `app.rs:2428` |
| 3 | `主题色` | `:215` | 6 个预设色块 | 6 × `Button`(8px 圆角 + 40×24 色块 + 标签) `:216-263` | `prefs/theme.rs:66 PRESETS`、`accent_argb()`；写盘 `app.rs:2417 theme::set_accent` |
| 3b | （同上） | `:265` | 🎨 自定义颜色… | `Button`（**未覆写圆角** → 模板 4px）`:266-273` | 打开 `ui/color_picker_window.rs:102` |
| 4 | `空降助手（跳过赞助/广告片段）` | `:275` | 隐私披露段落（含 `bsbsb.top`、BV 号、分 P） | `caption` 多行 `:279-288` | `prefs/sponsorblock.rs:1-13` |
| 4a | ↑ | `:290` | 启用空降助手（播放时自动跳过片段） | `ToggleSwitch`（Left）`:292-303` | `sb.enabled`；写盘 `app.rs:2438` |
| 4b | ↑ | `:312-370` | 最短片段时长（忽略短于此时长的片段） | `ComboBox`（4 项，**未设 Stretch**）`:319-343` | `sb.min_duration` |
| 4c | ↑ | 同上（一行三列，`spacing 24`） | 跳过 Toast | `ToggleSwitch` `:347-355` | `sb.show_toast` |
| 4d | ↑ | 同上 | 跳过统计上报（把跳过记录发到社区服务器） | `ToggleSwitch` `:359-367` | `sb.track_stats` |
| 4e | ↑ | `:372-377` | `各类别动作`（12px 说明） | caption | — |
| 4f | ↑ | `:427-449` | 10 个类别 × 下拉（2 列 × 5 行，`spacing 24`） | `ComboBox`（4 档，`Stretch`）`:392-424` | `sb.actions`（`SegmentAction`）+ `prefs/sponsorblock.rs:34-45 CATEGORIES` |
| 4g | ↑ | `:450-460` | `用户 ID：<uuid> · 服务器：https://www.bsbsb.top` | 11px caption | `sb.user_id`（匿名标识） |
| 5 | `首页推荐算法` | `:462` | 切换首页推荐流数据源（web=WBI 签名网页接口；APP=移动端接口…） | `ComboBox`（`Stretch`）`:467-484` | `prefs/feed_mode.rs:58 options()`；写盘 `app.rs:2448` |
| 6 | `外观` | `:490` | 外观摘要 + `外观设置` 按钮 | `Grid[STAR,Auto]` + `Button` `:492-509` | `prefs/appearance.rs::get()`；窗口 `ui/appearance_window.rs` |
| 6b | ↑ | `:521` | 显示性能诊断浮层（播放器左上角流诊断、右上角 FPS） | `ToggleSwitch`（Left）`:523-536` | `Appearance.debug_overlay`；写盘 `app.rs:2395 appearance::set` |
| 7 | `CDN 加速（可多选，最多 3 个）` | `:539` | 说明（勾选多个源后播放将按快→慢自动择优…缓存零丢失） | caption `:540-545` | `api/cdn.rs:74 MAX_CDN` |
| 7b | ↑ | `:547` | `重新测速` / `测速中…` | `Button.is_enabled(!testing)` `:548-552` | `cdn_test_request`；`app.rs:2366` |
| 8 | **（无标题，页尾）** | `:576-587` | CDN 列表 20 行：勾选框 + 名称 + 主机名 + `视 x / 音 y` | 整行 `CheckBox`（内容 = 名称/主机/测速）`:95-141` | `cdn::current_names()`（`cdn.json`）；写盘 `app.rs:2360 cdn::select_multi` |

> 注意：区块 7 的标题/说明/测速按钮在 `sections` 里，而它对应的**列表**在容器末尾（`:569-587`）。视觉顺序因此是"CDN 标题 → 说明 → 重测速 → 一个 440px 高的内层滚动条"。

### 1.2 第二处"设置"：外观窗口（`src/ui/appearance_window.rs`）

| 项 | 控件 | 位置 | 真源 |
|---|---|---|---|
| 背景材质（6 种） | `kit::chip` × 6，`chip_grid(chips, 3)` 两行三列 | `:84-95` | `prefs/appearance.rs:54 Material::ALL`（6 项） |
| 材质浓度（滑块，条件显示） | `Slider` | `:103-113` | `Appearance.intensity`（`uses_intensity()` 决定是否出现） |
| 背景透明度（滑块，条件显示） | `Slider` | `:114-124` | `Appearance.opacity` |
| 窗口圆角（3 档） | `kit::chip` × 3，`chip_grid(corners, 3)` | `:127-138` | `prefs/appearance.rs:131 Corner::ALL`（3 项） |
| 说明（含"圆角只有 4px 与 8px 两档"等） | 多行 caption | `:140-150` | — |

`chip_grid` 的硬约束（用户提到的"数量必须整除列数"）：

- `src/ui/appearance_window.rs:186-195`：`assert_eq!(chips.len() % per_row, 0, "chip_grid 要求 per_row 整除胶囊数，否则末行占位与列下标 key 都会失效")`
- 当前 `Material::ALL = 6`（`prefs/appearance.rs:54`）、`Corner::ALL = 3`（`:131`），`per_row = 3`（`appearance_window.rs:95,138`）恰好整除 → **一旦给材质/圆角加一项，release 构建也会直接 panic 掉整个进程**（这是断言而非警告）。
- 根因在注释里已经说明：`chip_grid` 用"列下标当 key"（`:210-215`）+ 末行 `View::empty()` 占位（`:198-201`），两者都要求整除。修法是把 key 换成胶囊语义值（如 `material.label()`），末行不必补占位。

### 1.3 信息架构问题

**（1）技术内部信息不该给用户看**（原文案与会出现的值）

| # | 位置 | 用户会看到什么 | 问题 |
|---|---|---|---|
| 1 | `settings.rs:132`（`kit::caption(cdn.host)`） | `upos-sz-mirrorali.bilivideo.com`、`upos-hz-mirrorakam.akamaized.net` 等 **20 个 CDN 主机名** | 纯运维信息；用户无法据此做任何判断 |
| 2 | `settings.rs:131`（`cdn.desc`，数据源 `api/cdn.rs:36-55`） | `ali（阿里云）`、`08c（华为云融合CDN）`、`tf_hw（华为云）`、`aliov（阿里云海外）`、`cosb（腾讯云 VOD）` | 内部 node 代号（08c/08h/08ct/tf_*）不是用户语言，且同一家云有 8 个看不出区别的条目 |
| 3 | `settings.rs:281-283` | `bsbsb.top`、`BilibiliSponsorBlock 社区服务器`、`把当前视频的 BV 号与分 P 发过去` | 隐私说明本身有价值，但**技术实现细节不该压在设置页正文**；用户需要的是"会把你看的视频信息发给第三方社区服务器，详见隐私说明" |
| 4 | `settings.rs:450-460` | `用户 ID：3f2c…`（匿名 uuid） + 完整服务器 URL | 诊断信息；应放"诊断/关于"折叠区 |
| 5 | `settings.rs:466` | `web=WBI 签名网页接口；APP=移动端接口，内容源不同` | `WBI 签名` 是接口术语 |
| 6 | `settings.rs:522` | `播放器左上角流诊断、右上角 FPS` | `流诊断 / FPS` 是开发者术语（且该浮层默认已关，`appearance.rs` 默认 false） |
| 7 | `settings.rs:541` | `按快→慢自动择优…（缓存零丢失）`、`测速结果仅供参考（模拟加载视频流）` | 实现细节写进用户说明 |
| 8 | `settings.rs:159` | `片源/权限不足时自动取最接近档` | 可接受但偏内部；用户语言是"没有该清晰度时自动降一档" |

**（2）同类设置被拆到不相关的分组**

- 主题色（`:215`）→ **空降助手（`:275`，10 个下拉 + 3 个开关 + 2 段说明，占全页一半）** → 首页推荐算法（`:462`）→ 外观（`:490`）：同一族"外观/个性化"被隔开 ~250 行代码、约 2 屏内容（旧报告 I-021 已指出，**当前代码仍未修**）。
- 外观（材质/浓度/透明度/圆角）在**独立窗口**（`appearance_window.rs:84-138`），而 `debug_overlay` 却在设置页（`settings.rs:521`）→ 同一"外观"概念两处入口。
- 画质/音质在设置页（`:149/:182`），而**画质档、倍速、字幕**在播放器控制条（`window/player.rs:6949-7013`）另有一套等价控件（旧报告 I-036）。
- **弹幕样式与字幕样式的设置页入口完全缺失**：`prefs/danmaku.rs`（字号/透明度/描边/阴影）与 `prefs/subtitle.rs`（字号/颜色/描边/粗体/阴影/位置）只被播放器窗口读写（`window/player.rs:1255-1259` 读取、`:2571-2589` 保存、`:7406-7713` 面板）；设置页没有任何入口。
- CDN 多选在设置页（`:539-587`），而 CDN 测速结果在播放器诊断（`window/player.rs` 的流诊断浮层）→ 一处改、一处看。
- "关于"在主导航一级项（`app.rs:2591` 的 `"about" => Route::About`），设置页内没有入口（`Route::About` 注释在 `app.rs:271-272` 写"从设置底部进入"，与当前实现不符——**注释过时**）。

**（3）命名让用户看不懂**

| 现行文案 | 位置 | 问题 | 建议 |
|---|---|---|---|
| `空降助手（跳过赞助/广告片段）` | `:275` | "空降"是社区黑话 | `自动跳过赞助片段（SponsorBlock）` |
| `跳过 Toast` | `:346` | 中英混 + 术语 | `跳过时显示提示` |
| `各类别动作` | `:373` | "动作"含义不明 | `按片段类型分别设置` |
| `最短片段时长（忽略短于此时长的片段）` | `:318` | "最短时长"像在设时长上限 | `忽略过短的片段（短于 N 秒不跳过）` |
| `首页推荐算法` | `:462` | 用户没有"算法"可调，实际是**数据源** | `首页推荐内容来源` |
| `偏好画质` / `音质偏好` | `:149/:182` | "偏好"重复且在两处用不同语序 | `默认画质` / `默认音质`（并排成两行） |
| `CDN 加速（可多选，最多 3 个）` | `:539` | CDN 是术语 | `视频线路（可多选，最多 3 条，自动择优）` |
| `显示性能诊断浮层（播放器左上角流诊断、右上角 FPS）` | `:522` | 术语堆叠 | `显示性能诊断信息（开发者选项）` |
| `跳过一次` | `:378` 档位 | 含义不明（是"本视频只跳一次"还是"只跳一次下次不再提问"） | `仅本视频跳过一次` |
| `自动（按网速自适应升降档）` | `prefs/playback.rs:32` | 可接受 | 保留 |

**（4）分组缺少"能一眼扫到的骨架"**

- 设置页只有 7 处 `section_title`（`:599-605`，15px BOLD），另有 `labeled()` 引入的"小字标题在上、控件在下"形态（`:23-32`，12px caption）。两者是**两套并存的标题层级**：区块标题 15px、项标题 12px caption，且项没有摘要行、当前值藏在控件里。
- 全文件**没有任何分隔线、也没有卡片包边**（`settings.rs` 中 `border_thickness` 只出现在 `:240` 色板描边与 `:629/:663` 关于页卡片）→ 视觉上 8 个区块黏成一片，只能靠 12px 的 row 间距区分。

### 1.4 布局 / 交互问题

| # | 问题 | 位置 | 说明 |
|---|---|---|---|
| A1 | **嵌套滚动** | `:559`（外层 `ScrollViewer`）内嵌 `:576-587`（内层 `ScrollViewer().height(440.0)`） | 一条页面里出现两条垂直滚动条；鼠标滚轮在 CDN 区滚动的是内层，滚到底后要"逃逸"到外层，是典型的滚动陷阱（旧报告 I-021 已指出，未修） |
| A2 | 内层列表与外层标题相隔太远 | `:539` vs `:576` | CDN 标题、说明、测速按钮都在 `sections`，列表在容器末尾；未来若再往 `sections` 末尾加项，会插到"CDN 列表"上方，进一步错位 |
| A3 | 控件宽度不统一 | `ComboBox` `Stretch`：`:177/:212/:424/:484`；`ComboBox` 未设：`:319/:343`；`ToggleSwitch` Left：`:303/:536`；色块 Button 固定 40×24：`:236-237`；`外观设置` 按钮内容宽：`:505-508` | 同一页里"下拉占满整行 / 下拉只占内容宽 / 开关只管自己 / 色块固定尺寸"四种宽度策略并存 |
| A4 | 一行三列 / 两列**无响应式** | `:312-370`（三列，间距 24）、`:427-449`（两列，间距 24）、`:253-263`（6 色块横向，间距 10） | 横向 `StackPanel` 主轴不拉伸、不换行；窗口收窄时列内容被压/溢出，没有断点也没有 `wrap_panel`（关于页倒是有一个 `wrap_panel`，`:762-782`，`PER_ROW = 3` 同样写死） |
| A5 | 测速结果"右对齐"实际不生效 | `:134-138`（`kit::text_block(speed)…horizontal_alignment(Right)`） | 它处在横向 `StackPanel` 里，主轴不参与 Stretch，右对齐没有可分配空间 → 20 行的测速列不会对齐成列 |
| A6 | 标题/正文/说明的字号与间距档位过多 | 见 §3.2 | 设置页内字号 10/11/11.5/12/13/13.5/14/15/17/18/28/32（12 档），`spacing` 2/4/8/10/12/14/16/24（8 档），`padding` 8/14/16/24 |
| A7 | 说明文字过长且无宽度约束 | `:159`、`:281-283`、`:540-545`、`:522` | 最长一句 ~120 字，`text_wrapping(Wrap)` 但没有 `max_width`/`max_lines`，窄窗口下整页被一段文字撑高 |
| A8 | `chip_grid` 硬断言 | `appearance_window.rs:191-195` | 见 §1.2；加一项即 panic |
| A9 | 相邻按钮圆角不一致 | `:222-224`（色板 8px） vs `:266-272`（自定义颜色按钮 → 模板 4px） | 同一区块里两个按钮两种圆角 |
| A10 | 受控控件的"值未变"守卫已补全 | `:163-176`、`:196-210`、`:322-342`、`:398-422`、`:470-482`、`:525-535` | 旧报告 I-027 记的"三个下拉缺守卫 → 挂载即写盘"**已修**：6 处回调都有等值判断（见 §4） |

### 1.5 新信息架构方案（只出方案，不改代码）

#### （1）目标

"用户能一眼找到自己要改的东西"——即：**一级分类 ≤ 6 个、每个分类 ≤ 4 屏、每项一行且行内有摘要与当前值、全页可搜**。

#### （2）两种落地形态

**形态 1（推荐终态）：左栏分类 + 右栏详情**（PiliPlus 同款，§1.6 有对照）

```
设置
├─ [搜索设置……]              ← 跨分类模糊搜索（PiliPlus settings_search/view.dart 同款）
├─ 🎬 播放与画质      默认画质、默认音质、解码策略说明、ABR 说明
├─ 💬 播放辅助        空降助手（4 项 + 类型细表）、弹幕样式、字幕样式
├─ 🎨 外观与个性化    主题色、窗口材质/浓度/圆角（内联或子页）、性能诊断浮层
├─ 🏠 首页与推荐      推荐内容来源（web/APP）
├─ 🌐 网络与线路      视频线路（多选 + 测速 + 自动择优）、诊断信息（折叠）
└─ ℹ️ 关于与诊断      版本、技术栈、开源许可、日志目录、匿名 ID / 服务器（折叠）、支持与交流
```

**形态 2（最小改动，可先做）**：保持单页，但把 8 个区块重排为 6 组 + 加分组容器（卡片 `Border(corner_radius 8, card_bg, padding 16)` + 组间 24px），并给每组一个"组标题 + 一句摘要"。

#### （3）分组与设置项映射（含新增项）

| 新分组 | 组摘要（行内副标题） | 现有设置项（代码位置） | 新增/搬迁 | 建议控件 |
|---|---|---|---|---|
| **播放与画质** | 打开视频时的默认清晰度与声音 | 偏好画质（`:149`）、音质偏好（`:182`） | 把"解码策略"从注释变成一行只读说明（`settings.rs:179-180` 目前只在注释里） | 两行 `ComboBox`，行形态统一（标题在左、下拉在右，宽度固定 220） |
| **播放辅助** | 自动跳过、弹幕与字幕样式 | 空降助手 4 项（`:290-368`）、10 类型细表（`:427-449`） | **搬迁**：弹幕样式（`prefs/danmaku.rs`）与字幕样式（`prefs/subtitle.rs`）从播放器面板搬入（或提供"打开样式设置"子页）；类型细表收进"高级"折叠区 | 组内 4 个 `ToggleSwitch`/`ComboBox` 行 + 1 个"片段类型…"子页入口 |
| **外观与个性化** | 主题色与窗口质感 | 主题色（`:215-273`）、外观摘要+入口（`:490-510`）、性能诊断浮层（`:521-537`） | 建议把外观窗口的三项（材质/浓度/透明度/圆角）改造成设置页内联分组，独立窗口保留"实时预览" | 色板行（6 色 + 自定义）、材质胶囊行、2 个 `Slider`、圆角胶囊行、1 个 `ToggleSwitch` |
| **首页与推荐** | 首页推荐内容来自哪里 | 首页推荐算法（`:462-485`） | 文案改"网页版 / 手机版" | 1 行 `ComboBox` |
| **网络与线路** | 播放线路选择与测速 | CDN 标题/说明/重测速（`:539-552`）、CDN 20 行多选（`:66-142`） | **主机名与内部代号下沉**：行内只显示"阿里云 / 腾讯云 / 华为云 / 海外节点"+ 测速值；主机名与 node 代号移入 tooltip 或诊断区 | 线路以"云厂商 + 节点"两级折叠，或保留复选行但内容改为"名称 + 测速"+ 右对齐测速列（用 `Grid[STAR, Auto]`） |
| **关于与诊断** | 版本、诊断与隐私 | 匿名 ID / 服务器（`:450-460`）、隐私长说明（`:281-288`） | **搬迁**：从主导航 `about` 进来的关于页（`app.rs:2456`）与该组互通；日志目录、CDN 主机名、协议细节 | 折叠区（`Expander`）或子页：文本 + "打开数据目录"按钮 |

排序理由：**用户改得最勤的前两项（画质、音质）+ 最常被投诉的"看视频时到底发生什么"（跳过/弹幕/字幕）放最前；账号与隐私类放最后；技术字段全部进折叠区。**

#### （4）行形态规范（统一后即可消除 §1.4 的 A3/A6/A9）

```
┌──────────────────────────────────────────────────────────────┐
│ 标题（14px, text_primary）                    [ 控件 / 当前值 ] │
│ 摘要（12px, text_secondary, 最多 1 行省略号）                  │
└──────────────────────────────────────────────────────────────┘
行高 56–64px；行间 1px 分隔线（card_border, alpha 0x40）或卡片包边；组间 24px
```
- 控件列宽统一：`ComboBox` 固定 220（不再 `Stretch` 满行）；`ToggleSwitch` 右对齐（不再 Left）；图标按钮统一 32×32 + 8px 圆角 + `padding(0)`。
- 当前值进摘要（如"默认画质：1080P 高清"），而不是只藏在下拉里——这样"扫一眼就知道现在是什么"。
- 危险/隐私类开关（空降助手、统计上报）沿用二次确认或"打开时显示说明"（PiliPlus 的 `switch_item.dart:64-71` 是同类做法）。

### 1.6 与 PiliPlus 的对照

| 维度 | PiliPlus 做法 | 位置 | bili-rs 现状 | 建议 |
|---|---|---|---|---|
| 组织骨架 | 8 个一级分类（隐私/推荐流/音视频/播放器/外观/其它/WebDAV/关于），宽屏左栏导航 + 右栏详情，竖屏列表跳转 | `lib/pages/setting/view.dart:45-84,95-136` | 单页长滚动 8 区块 | 采用"左栏分类 + 右栏详情"或至少 6 组卡片 |
| 分类摘要 | 每个分类有 subtitle 摘要（如"画质、音质、解码、缓冲、音频输出等"） | `view.dart:47-75` | 无 | 每组加一句摘要 |
| 行形态 | `ListTile`：leading icon + title + subtitle 摘要 + trailing 控件/当前值 | `widgets/switch_item.dart:103-134`、`widgets/normal_item.dart` | 小字标题在上、控件在下（`settings.rs:23-32`） | 统一为行形态 |
| 当前值可见 | `PopupListTile` 把当前值显示在行上 | `models/model.dart:95-105` | 只有下拉内部可见 | 摘要里带当前值 |
| 需要重启提示 | `needReboot` → Toast「重启生效」 | `switch_item.dart:76` | 无（部分改动需重进播放页才生效，见 `prefs/playback.rs:1-13`） | 增加"需重进播放页生效"角标 |
| 危险操作确认 | 关闭/开启 SSL 校验前弹确认框 | `switch_item.dart:64-71` | 隐私开关只有一段说明文字 | 隐私/危险开关加确认 |
| 设置搜索 | 独立页跨全部设置项模糊搜索 title + subtitle | `lib/pages/settings_search/view.dart:31-54` | 无 | 增加"搜索设置"入口（bili-rs 有 21 项 + 未来更多，收益大） |
| 二级设置 | 摘要显示"点击设置"，打开子弹窗（如空降助手配置、字体设置） | `extra_settings.dart`（`subtitle: '点击设置'`） | 空降助手 10 个下拉直接铺开 | 细表收进子页/折叠 |
| 关于 | 与其它分类并列，标题 + icon | `view.dart:80-83` | 在主导航（`app.rs:2591`） | 保持，但设置页内也应有一处入口（`app.rs:271-272` 注释就是这么写的） |

---

## 2. B · 搜索页两个问题

### 2.1 问题 1：历史记录的删除叉 `✕` 显示不完整

**（1）这段代码在哪**

| 关注点 | 位置 |
|---|---|
| 历史区块（标题行 + 网格） | `src/ui/page/search.rs:1148-1217`（`history_block`） |
| 单个条目（chip + ×） | `src/ui/page/search.rs:1228-1265`（`history_chip`） |
| 标题行"最近搜索 / ▾ / 全部清除" | `:1157-1177`（`Grid[STAR,Auto,Auto]`，两个 28 高 `Button`） |
| chip 本体样式 | `src/ui/kit.rs:366-389`（`chip`：`corner_radius(8)`、`padding(12,5,12,5)`） |
| 4 列网格 | `:1156`（`const COLS: usize = 4`）、`:1201-1206`（`columns(vec![GridLength::STAR; COLS])`） |
| 删除的历史数据 | `app.rs:2771-2780 search_history_remove`、`:2781+ search_history_clear` |

**（2）每个条目是什么控件组合**

```
外层 4 列 Grid（cell：grid_row = i/4, grid_column = i%4）        search.rs:1201-1206
└─ history_chip                                                   :1228-1264
   └─ 内层 Grid[STAR, Auto], column_spacing 4                      :1247-1252
      ├─ col 0: Border(Stretch) → kit::chip(word)                   :1240-1246   （Button：8px 圆角、padding 12/5、MinHeight 32、默认字号 14）
      └─ col 1: Button.width(28).height(28).content("✕")            :1255-1263   （**未覆写 padding / 字号 / 圆角**）
```

**（3）为什么 `✕` 会被裁 / 显示不全**（按可能性排序，均为静态几何推算）

1. **主因：按钮外框写死 28px，而模板内边距没清零 → 内容区只有 ~12px，小于字形宽度。**
   - `search.rs:1260-1261`：`.width(28.0).height(28.0)`；
   - 同一处**没有** `.padding(0)`：WinUI `Button` 的默认样式带左右各 8px 内边距（默认 `ButtonPadding`），内容区 = 28 − 8 − 8 = **12px**；
   - 内容 `"✕"`（U+2715）走 `content(String)`，字号取按钮默认（14px）；该字形在常见字体回退下接近满 em 宽（约 13–14px）；
   - 12px < 13–14px → `ContentPresenter` 把字形右侧（或两侧）裁掉，表现为"叉缺一块/只露出一半"。
   - 对照：同一 crate 里所有好看的图标按钮都不是"28 + 默认 padding"——例如热搜行按钮显式设了 `padding(8.0)`（`:1313`）、chip 显式设了 `padding(12,5,12,5)`（`kit.rs:385`）。**只有这一处同时对 28px 外框与默认 padding 下手**。
   - 反向印证：`kit.rs:383` 的注释说明作者观测到"按钮模板自带 `MinHeight = 32`"，但全仓从未记录过 `MinWidth` 的影响（`grep min_width src/` 无命中）；若模板 `MinWidth`（120）生效，按钮实测宽会是 120px、`✕` 居中且离条目很远（另一种症状）。因此"内容区被 padding 吃掉"是更符合用户描述"显示不完整"的机制。

2. **次因：4 列等宽 STAR 网格没有文本省略保护，条目会被压/溢出。**
   - `:1156` 固定 4 列、`:1201-1206` 每列 `GridLength::STAR` → 列宽 = (内容宽 − 3×8) / 4；
   - `kit::chip` 的宽度由文本决定（`Button` 默认 `HorizontalAlignment=Left`），`content(String)` 没有 `TextTrimming`；
   - 一个长历史词（用户搜索词可以任意长）会让 chip 需要"文本宽 + 24"，超过"列宽 − 28 − 4"时，chip 文本被裁；同时整行视觉被挤满，`✕` 紧贴列边界，观感就是"叉被切了/挤没了"。
   - 同一文件里其它卡片早就用了省略号（`search.rs:710-711` `max_lines(2)` + `TextTrimming::CharacterEllipsis`），**只有历史 chip 没做**。

3. **诱因（同类不一致，会让"显示不全"看起来更明显）**：`:1255-1263` 的 `✕` 按钮未设 `corner_radius` → 模板 4px，而相邻 chip 是 8px；`h` 高 28 与 chip 的 32（`MinHeight`）不同高，同一行上下不齐。

**（4）修复方向（任选其一，建议 1+2 组合）**

1. **改按钮自身（最小、最直接）**：`Button::new().width(32.0).height(32.0).padding(Thickness::uniform(0.0))`（可选 `.min_width(0.0)`、`.corner_radius(8.0)`、`.style(ButtonStyle::Subtle)`），内容改 `SymbolIcon`/`FontIcon` 或保留 `"✕"` + 显式 `font_size(12.0)`；这样内容区 = 32px，字形有余量。
2. **统一到 `kit` helper**：在 `src/ui/kit.rs` 增加 `pub fn icon_button(glyph: &str, size: f64, on_click: …) -> View`（内部 `corner_radius(8)`、`padding(0)`、`min_width(0)`、`foreground(text_secondary)`），把 `search.rs:1263`、`search.rs:1171/1176`（`▾`/`全部清除`）、`me.rs` 的 `‹`、`player.rs` 的 `✕/↻` 等符号按钮一次性收敛——顺带消掉 §3.1 的按钮圆角不一致。
3. **网格层**：把 `history_block` 的固定 4 列改为 `wrap_panel` 式流式（按内容宽换行），或保留 4 列但给 chip 内容加 `TextTrimming::CharacterEllipsis` + `max_width`（需把 `kit::chip` 的 `content(String)` 换成 `TextBlock`，并新增一个带 `max_width` 的重载）。
4. **布局取舍**：把"删除"从常驻按钮改成 **chip hover 时出现的覆盖按钮**（`on_pointer_entered` 已有先例 `search.rs:763`），可回收每列 32px 预算，长词不再被挤压。

### 2.2 问题 2：搜索框输入后按回车不能搜索

**（1）搜索框构造代码**

- 构造：`src/ui/page/search.rs:426-464 search_bar_ui(...)`；调用点只有一处：`search.rs:89`（`search_ui` 内，首页与搜索页共用同一栏）。
- 输入框：`AutoSuggestBox::new().placeholder_text("搜索视频 / UP主 / 分区……")`（`:441-449`）。
- 提交按钮：`Button::new().on_click(...).height(44.0).grid_column(1).content("搜索")`（`:450-460`），回调体是"读 pending cell → `on_submit(cur)`"（`:451-457`）。

**（2）当前有没有绑定回车 / Enter / KeyDown？——没有**

| 检查项 | 结果 |
|---|---|
| `search.rs` 里 `on_key_up` / `key_down` / `KeyDown` / `PreviewKeyDown` | **0 处**（`grep` 全文件无命中） |
| `search.rs` 里 `on_query_submitted` / `QuerySubmitted` | **0 处** |
| `search.rs` 里"回车 / Enter / ENTER" | 只在误报命中（`:1223` 注释里的"回车空格激活"） |
| `AutoSuggestBox` 上挂的事件 | 只有 `.on_text_changed(...)`（`:443`，写全局 `SEARCH_INPUT_PENDING`，`search.rs:384-394`）与 `.text(input)`（`:447`） |
| 输入回调参数 | `search_bar_ui` 的 `_on_input`（`:428`）**是死参数**（下划线前缀，函数体内未使用）；真正的输入写进 `SEARCH_INPUT_PENDING`（thread_local `Callback`，`:388-394`） |
| 全仓 `on_key_up` 使用情况 | **0 处**（bili-rs 从未用过 `Border` 的键盘路由事件） |

机制：WinUI 的 `AutoSuggestBox` 在按下 Enter 时会触发原生 `QuerySubmitted`，但 **reactor 没有为 `AutoSuggestBox` 生成该事件** → 事件没有接收方 → 什么也不发生 → 用户只能点按钮。

**（3）reactor 到底提供什么键盘能力（已核对的 API 面）**

| 能力 | 是否可用 | 证据 |
|---|---|---|
| `TextBox` / `AutoSuggestBox` 的 `KeyDown` / `KeyUp` / `QuerySubmitted` | ❌ 无 | `generated.rs` 中 `AutoSuggestBox` 只登记 `AutoSuggestBoxTextChanged`、`AutoSuggestBoxSuggestionChosen`（`generated.rs:11625-11628`、`:14619-14622`、`:17784-17785`、`:19519-19530`）；`TextBox` 同理（`grep TextBox,*` 无事件项） |
| `Border` 的键盘路由事件（WinUI `PreviewKeyDown`，隧道） | ✅ 有 | `generated.rs:27`（字段 `on_key_up`）、`:1181-1186`（builder `Border::on_key_up(RoutedCallback<KeyEventInfo>)`）、事件名 `"PreviewKeyDown"`（`:19114-19123`）；原生挂载 `native/winui/generated.rs:6545-6577`，并把回调返回的 `handled` 写回 `args.SetHandled(handled)`（`:6556-6557`）；回调由 `ViewContext::routed_callback(|info: KeyEventInfo| RoutedMessage::handled(_) / bubble(_))` 构造（`core/component/mod.rs:1224-1229`、`element.rs:2406-2444`、`element.rs:2539` `VirtualKey::ENTER`） |
| `KeyboardAccelerator`（`KeyAccelerators`） | ✅ 有，但**只能挂 `Grid` 或 `Button`** | 属性 id 只有 `ButtonKeyboardAccelerators` / `GridKeyboardAccelerators`（`generated.rs:17484/17517`、`native/winui/mod.rs:2812/2911`）；`KeyAccelerator::new(key, modifiers, cb)` 接受任意 `impl Fn()`（`element.rs:2706-2719` `IntoUnitCallback`）；`AcceleratorKey::Enter` 已映射（`native/winui/mod.rs:2021`） |
| 仓库内既有范式 | ✅ **已有可用样例** | `window/player.rs:7887-7896`（弹幕发送框）：把面板包进单格 `Grid` 后 `.key_accelerators(KeyAccelerators::new([KeyAccelerator::new(AcceleratorKey::Enter, AcceleratorModifiers::None, cx.message(PlayerMsg::SendDanmaku))]))`；同文件 `:7814-7821` 有对照说明 |

**（4）正确的绑定方式与代码位置（按推荐度排序）**

**方案 A（推荐：仓库内范式 + 零 reactor 改动，3 行）** — 位置 `src/ui/page/search.rs:436-461`：

```rust
// 搜索栏那一行本来就是 Grid（:436），而 key_accelerators 支持 Grid，直接挂即可。
let submit_now = {
    let on_submit = on_submit.clone();
    Callback::new(move || {                                  // Callback::new 已在本文件用过（:391）
        let cur = SEARCH_INPUT_PENDING.lock().unwrap().trim().to_string();
        if !cur.is_empty() {
            on_submit(cur);                                  // 与按钮同一条提交路径
        }
    })
};
let row = Grid::new()
    .columns([GridLength::STAR, GridLength::Auto])
    .column_spacing(8.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .key_accelerators(KeyAccelerators::new([KeyAccelerator::new(
        AcceleratorKey::Enter,
        AcceleratorModifiers::None,
        submit_now.clone(),                                   // 回车
    )]))
    .children((/* AutoSuggestBox */, /* Button::new().on_click(submit_now) */));
```
要点：
- 加速键作用域 = 该 `Grid` 及其后代 → 只有焦点在搜索栏内时 Enter 才提交，不影响结果列表；
- 按钮与回车复用同一个回调 → 两条路径行为完全一致（包括 `set_pending_input` 包装，见 `search.rs:72-78`）；
- 中文输入法组字时按 Enter 是"确认候选"，该按键被 TSF 吃掉，一般不会误触发（**需实测确认**，见 §5）；
- 建议同时把 `_on_input`（`:428`）删掉或改名为 `_`，它是死参数（当前输入只经 `SEARCH_INPUT_PENDING`）。

**方案 B（最正统，但要改 reactor 生成器）**：给 `AutoSuggestBox` 增加 `QuerySubmitted` 事件（`generated.rs` 的 event 表 + `native/winui/generated.rs` 的订阅分支 + builder `on_query_submitted`），bili-rs 侧 `.on_query_submitted(|args| ...)`。这是 Windows 原生语义（Enter 提交 + 下拉建议），但要动 `D:\Projects\windows-rs`，不在本仓库范围内。

**方案 C（次选）**：`Border::new().on_key_up(cx.routed_callback(...))` 把搜索行包一层（隧道事件，祖先先收到），返回 `RoutedMessage::handled(..)` 阻止继续传递。缺点是：`search_bar_ui` 是纯渲染函数、没有 `cx`，需要把 `RoutedCallback` 作为新形参一路从 `app.rs:1926` 传入；且 `on_key_up` 这个字段名与它真实绑定的事件 `PreviewKeyDown` 不一致，容易误用。

**（5）"搜索"按钮的点击处理函数名（复用同一条路径）**

- 按钮回调（`search.rs:450-457`）→ `on_submit(String)` 形参（`search.rs:35`，`search_ui` 的入参）→ 在 `search_ui` 内被包装成"先 `set_pending_input(&word)` 再转发"（`search.rs:72-78`）→ 调用方传进来的实参定义在 `src/app.rs:1948-1967`（`RootMsg` 侧闭包，函数体做四件事：`crate::core::diag::diag("[search] submit …")` → `search_history_push(&kw)` → `set_keyword` → `set_page(1)` → `set_route(Route::Search(kw))`）。
- 词条点击路径：热词/历史 → `on_search_word`（`search.rs:79-85`，同样先写 pending）→ `app.rs:2044-2054`。
- 所以回车只需接到 **`on_submit`** 这同一个 `impl Fn(String)`，不要再写第二套提交逻辑。

---

## 3. C · 系统性视觉盘点

### 3.1 圆角不一致（`corner_radius` 全仓分布）

统计命令：`grep -o 'corner_radius([0-9.]+)'`（当前工作树），共 **20 档、~97 处**：

| 圆角 | 次数 | 代表位置 |
|---|---|---|
| 0.0 / 1.0 / 2.0 | 1 / 1 / 1 | `window/live.rs:1485`、`window/up.rs:2154`、`window/player.rs:7068` |
| 3.0 | 3 | `ui/page/search.rs:882,932,1038`（结果卡片内部小元素） |
| 4.0 | 14 | `ui/card.rs:127`、`ui/page/home.rs:737`、`ui/page/live.rs:410,469`、`ui/page/search.rs:655,819`、`ui/page/settings.rs:242`（色块）、`window/player.rs:5883,6941,8927`、`window/up.rs:2306,2411,2594`、`window/live.rs:1351` |
| 5.0 / 6.0 | 1 / 13 | `window/player.rs:5943,6602,7487,7884,8668,8798`（控制条/面板）；`ui/page/search.rs:1312`（热搜行）、`ui/page/home.rs:660` |
| 8.0 | **30** | `ui/kit.rs:382`（chip 真源）、`:437`（错误条）、`ui/page/settings.rs:223,626,660,673`、`ui/page/search.rs:683,686`、`window/player.rs` 多处 |
| 10.0 | 12 | `ui/card.rs:165`、`ui/private_tabs.rs:169`、`ui/page/me.rs:471,694`、`ui/page/search.rs:759`、`window/player.rs:6331,7641,7673,7807`、`window/up.rs:2324,2430,2743` |
| 12.0 / 14.0 / 16.0 | 4 / 1 / 2 | `ui/page/me.rs:407`、`ui/page/search.rs:506,1210,1346`（历史卡片 12）；`ui/page/login.rs:615`（14）；`ui/page/me.rs:503`、`window/live.rs:1326`（16） |
| 18.0 / 24.0 / 28.5 / 32.0 / 36.0 | 3 / 3 / 1 / 2 / 2 | `window/player.rs:7965,7971`、`window/up.rs:2533`（18）；`app.rs:2640`、`ui/page/home.rs:760`、`ui/page/search.rs:668`（24，圆形浮层/头像）；`ui/page/home.rs:455`（28.5）；`ui/page/me.rs:346,365`（32）；`window/up.rs:1267,1273`（36） |

**"同类元素两种圆角"的具体实例**

| 实例 | 位置 | 冲突 |
|---|---|---|
| 设置页主题色区块 | `settings.rs:222-224`（8px 色板按钮） vs `:266-272`（"自定义颜色…"按钮 → 模板 4px） | 同区块两档 |
| 搜索页历史区 | `search.rs:1263`（`✕` 按钮 → 4px） vs `search.rs:506/1210`（卡片/chip 8–12px） | 同区块三档（4/8/12） |
| 搜索页头部与热搜 | 搜索按钮/`▾`/`全部清除`（无圆角 → 4px，`:450-460,1167-1176`） vs `kit::chip` 8px（`:475`） vs 热搜行 6px（`:1312`） vs 结果卡 8px（`:683-686`） | 一屏六档 |
| home / me / player（"整个界面设计垃圾"的采样） | home：卡片 8px（`ui/page/home.rs:776,779`）、缩略图 4px（`:737`）、圆形浮层 24px（`:760`）、超大圆角 28.5px（`:455`）；me：卡片 10px（`me.rs:471,694`）、圆形头像 32px（`:346,365`）、12px（`:407`）、16px（`:503`）；player：控制条面板 6px（`player.rs:5943`）、弹层 8px（`:5985`）、浮层 10px（`:6331`）、小按钮 4px（`:6941`）、面板 18px（`:7965,7971`） | 页面之间无统一档位表 |

**结论**：全仓缺少"圆角档位表"（例如：容器 8 / 卡片 10 / 浮层 12 / 圆形 999 / 小控件 4）。`kit::chip` 的注释（`kit.rs:379-381`）已经写明"8px 与全站卡片/浮层同一档"，但实际卡片有 8/10/12/16/24 五档，说明该约定只在 `kit` 内部成立。

### 3.2 间距与字号不一致

`font_size`（全仓 `src/**/*.rs`，~211 处）：**18 档**
`10(7) 11(20) 11.5(1) 12(52) 12.5(4) 13(40) 13.5(3) 14(18) 15(23) 16(12) 17(1) 18(19) 20(6) 22(1) 24(1) 28(2) 32(1) 44(1)`

`spacing`（~242 处）：**16 档**
`0(3) 1(2) 2(7) 3(1) 4(20) 6(27) 8(65) 8(2, 整数写法) 10(31) 12(41) 14(21) 16(22) 18(1) 24(2) 28(1) 120(1)`

设置页自身（`settings.rs`）：字号 `10/11/11.5/12/12.5(关于页)/13/13.5/14/15/17/18/28/32`；`spacing` `2/4/8/10/12/14/16/24`；`padding` `8/14/16/24`。
建议档位（4/8/12/16/24 间距；11/12/14/16/18/24 字号）并落到 `kit` 的语义 token（`kit::caption/text_block/title` 已有，缺 `spacing` 常量）。

### 3.3 色板常量重复（唯一真源已存在，但仍有重复字面量）

- **真源**：`src/ui/kit.rs`（`text_primary():87`、`text_secondary():109`、`card_bg():133`、`card_border():153`、`card_bg_hover():173`、`card_bg_pressed():192`、`card_border_hover():211`、`card_border_pressed():230`、`accent():252`（转发 `prefs/theme::accent`）、`panel_bg():260`、`panel_bg_hover():279`、`panel_bg_pressed():298`、`TRANSPARENT:317`、`tint():325`、`inline_error_bg():393`、`inline_error_border():415`）。页面文件顶部注释已声明"不要再复制回来"（`settings.rs:19-20`、`search.rs:18-19`、`appearance_window.rs:14-15`）——说明旧报告 S-007 的"10 份调色板"**已大部分收敛**；但下面这些等价字面量仍是散落的拷贝：

| 重复值 | 次数 | 文件:行号 |
|---|---|---|
| **纯白 `(255, 0xFF,0xFF,0xFF)`** | **22** | `app.rs:2622`；`ui/card.rs:82`；`ui/page/home.rs:692`；`ui/page/live.rs:374`；`ui/page/login.rs:699`；`ui/page/me.rs:320`；`ui/page/search.rs:21`；`window/live.rs:26`；`window/player.rs:5956,6197,6448,6515,6958,7111,7474,8872,9916`；`window/up.rs:1164,1381,2313,2376,2513` |
| 缩略图/角标底 `(255, 0x1F,0x1F,0x24)` | 7 | `ui/card.rs:100`；`ui/page/home.rs:719`；`ui/page/live.rs:398`；`ui/page/search.rs:629`；`window/up.rs:2281,2387,2572` |
| 品牌粉 `(40, 0xFB,0x72,0x99)` | 6 | `ui/private_tabs.rs:196`；`ui/page/live.rs:463`；`ui/page/me.rs:712`；`window/player.rs:8670,9902`；`window/up.rs:1493` |
| 品牌粉 `(110, 0xFB,0x72,0x99)` | 3 | `ui/page/home.rs:752`；`ui/page/search.rs:660`；`window/player.rs:6534` |
| 白浮层底 `(28, 0xFF,0xFF,0xFF)` | 3 | `ui/private_tabs.rs:377`；`window/player.rs:9391`；`window/up.rs:1905` |
| 品牌粉不透明 `(255, 0xFB,0x72,0x99)` | 3 | `app.rs:2634`；`window/player.rs:7488,7491` |
| 播放器深色系 `0x10,0x10,0x14` / `0x10,0x12,0x16` / `0x0B,0x0B,0x0F` / `0x1A,0x1C,0x21` 等 | 各 2–6 | `window/player.rs:5683,5877,5919,5935,5977,6596,6696,6935,9011`；`window/live.rs:1506` |
| 半透明黑遮罩 `(150, 0,0,0)` | 6+ | `ui/card.rs:121`；`ui/page/home.rs:731`；`ui/page/search.rs:649,813`；`window/player.rs:8921`；`window/up.rs:2300,2405,2588` |
| 灰色占位 `(120, 0xA2,0xA7,0xB0)` | 2 | `ui/page/me.rs:359`；`window/up.rs:1261` |

- 具体问题：①`(255,0x1F,0x1F,0x24)`、`(110,0xFB,0x72,0x99)`、`(120,0xA2,0xA7,0xB0)` 都是 `kit` 真源值的**手工近似**（如 `card_bg()/panel_bg()` 的 alpha 不同），改真源不会同步；②品牌粉不透明 3 处没走 `kit::accent()`，用户换主题色时这三处不会跟着变（与 `kit.rs:412-414` 记录的同类事故同因）；③`ui/page/search.rs:21` 的 `const WHITE` 与 `window/live.rs:26`、`ui/card.rs:82`、`ui/page/home.rs:692` 等重复。
- 建议：`kit` 增加 `pub const WHITE`、`pub fn overlay_black(alpha)`、`pub fn thumb_bg()`、`pub fn list_row_bg*()`，把上表逐处替换；播放器深色系可作为 `kit::player_*` 独立分组（它是有意的另一套色系）。

---

## 4. 与已有报告（`.scratch/reports/`）的差异

| 旧条目 | 旧结论 | 当前代码事实 |
|---|---|---|
| I-021 设置页信息架构 | 同类设置拆三处 + 嵌套滚动 + 内部信息外露 | **仍未修**（`settings.rs:215-521` 交叉分组、`:559-587` 双层滚动、`:132/:281-283/:452` 内部信息） |
| I-027 三个下拉缺等值守卫 | 挂载/重建即回调 → 写盘 + 全页重渲染 | **已修**：`:163-176`、`:196-210`、`:322-342`、`:398-422`、`:470-482` 全都有等值判断，注释也写了理由 |
| I-034 / I-068 `on_pointer_released` 误判 | CDN 行、主题色块用 `PointerReleased` | **已修**：CDN 行改为整行 `CheckBox`（`:95-121`），色板改为 `Button.on_click`（`:225-229`） |
| I-045 无 ToolTip / 无语义名 / 图标按钮不可聚焦 | `ui/search.rs:1251-1259`（`✕`）等 | 部分改善（`✕` 已是真 `Button`），但**仍无 ToolTip / AutomationProperties**（`grep ToolTip src/` 无命中），`✕` 的命中区/裁切问题即本文 §2.1 |
| I-051 / S-007 调色板 10 份 | 10 个文件各存一份 `TEXT_PRIMARY/CARD_BG/BILI_PINK` | **已收敛**到 `kit.rs`；剩余的是"内联等价字面量"（本文 §3.3），性质不同（不是常量漂移，而是绕过真源） |
| I-036 控件形态不一 | CDN 用 `☑/☐` 字符冒充复选框 | **已修**：改真 `CheckBox`（`settings.rs:79-95` 注释记录了理由） |
| S-014 字体子系统死代码 | `prefs/theme.rs` 字体子系统无调用方 | **已删**（`prefs/theme.rs:8-15` 明确记录删除了 `load_font/set_font/font/font_cell/font_path/FONT`），残留 `system_fonts()`（`prefs/theme.rs:87`）仍是死代码 |
| W-073 `cdn_version` 命名误导 | 实为"设置页通用刷新版本号" | **仍未修**（`app.rs:2358-2451` 仍有 6 处 `set_version.call(cdn_version + 1)`，名字未变） |
| `app.rs:271-272` 注释"关于页从设置底部进入" | — | **注释过时**：入口在主导航 `app.rs:2591`，设置页内无入口 |

---

## 5. 待实测项（静态审计无法定论，建议一次运行确认）

1. **`✕` 裁切的最终确认**：把 `search.rs:1260-1261` 临时改成 `.padding(0)`（或把宽度改 40）后截图对比；若字完整出现，则 §2.1 主因成立。
2. **`AcceleratorKey::Enter` 与中文输入法的交互**：在搜狗/微信输入法组字状态下按 Enter（确认候选）是否会误提交。若会，需要在回调里判 `SEARCH_INPUT_PENDING` 是否变化或改用方案 C（PreviewKeyDown 在 IME 之前到达，也可能同样受影响，需实测）。
3. **`Button` 模板 `MinWidth` 是否生效**：实测 `.width(28)` 按钮的实际像素宽度（若为 120 则说明模板 `MinWidth` 起作用，§2.1 主因需要改写为"按钮过宽导致视觉错位"）。
4. **CDN 双层滚动的滚轮逃逸行为**：内层滚到底后滚轮能否驱动外层（WinUI `ScrollViewer` 默认有链式滚动，但内层 `ScrollBarVisibility::Visible` + 固定高 440 经常吸住滚轮）。
5. **键盘可达性**：设置页 `Tab` 顺序是否穿过 20 个 CDN `CheckBox`（设置页第 8 区块在最后，Tab 要先走完所有控件）。

---

## 6. 附：可立即落地的最小改动清单（按性价比排序，供后续任务拆分）

| 优先级 | 改动 | 位置 | 预估 |
|---|---|---|---|
| P0 | 搜索框回车提交（方案 A，3 行） | `search.rs:436-461` | 极小 |
| P0 | 历史 `✕` 按钮加 `.padding(0)` + 尺寸 32 + 圆角 8（或走新 `kit::icon_button`） | `search.rs:1255-1263`、`kit.rs` 新增 helper | 小 |
| P1 | 去掉 CDN 内层滚动（`:576-587` 的 `ScrollViewer` 换成普通 `StackPanel`），或至少把列表挪到 CDN 标题下方 | `settings.rs:559-590` | 小 |
| P1 | 设置页重排为 6 组（形态 2）+ 统一 `labeled` 为行形态；主题色与外观合并相邻 | `settings.rs:145-552` | 中 |
| P1 | 技术字段（`cdn.host`、`user_id`、`bsbsb.top`、`WBI`、`FPS`）移到"关于与诊断"折叠区 | `settings.rs:132,281-288,450-460,466,522` | 小 |
| P2 | `chip_grid` 去掉整除断言（key 改语义值） | `appearance_window.rs:186-215` | 小 |
| P2 | `kit` 补 `WHITE` / `overlay_black` / `thumb_bg` / `spacing` 常量，替换 §3.3 的表 | `kit.rs`、各页 | 中 |
| P2 | 弹幕样式 / 字幕样式在设置页新增入口（或提供"打开样式设置"子页） | `settings.rs` 新增，复用 `player.rs:7406-7713` 的面板 | 中 |
| P3 | 全仓圆角档位表（容器 8 / 卡片 10 / 浮层 12 / 小控件 4 / 圆形）并逐处对齐 | 全仓 | 中 |
| P3 | 设置页搜索（对照 `PiliPlus/lib/pages/settings_search/view.dart`） | 新增 | 大 |
