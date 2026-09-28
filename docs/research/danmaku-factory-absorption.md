# DanmakuFactory 能力盘点 与 Rust 移植方案（Erika / bili-rs）

> 调研对象：`D:\Projects\DanmakuFactory`（C 语言主体 `src/` + 31 个 `.h`，另有 Dart/VB 的 `gui/`）
> 落地方：`D:\Projects\Erika`（播放内核，纯 Rust）+ `D:\Projects\bili-rs`（桌面宿主，纯 Rust）
> 本文件只记录**核实过**的结论，每条都带 `文件:行号`。调研副产品（全量清单）另见 DanmakuFactory 仓库根目录的
> `danmakufactory-cli-filtering-inventory.md` 与 `DANMAKU-LAYOUT-ANALYSIS.md`。

## 0. 一句话结论

DanmakuFactory 是**弹幕文件转换器**（XML/JSON/ASS 互转 + 特殊弹幕 + 直播消息 + 模板导入），
它的**排布算法值得学**（逐像素区间占用 + 双时间戳碰撞预测），**去重比我们弱**（只有 strcmp 屏蔽，
没有 pakku 式合并），**过滤面比 B 站客户端窄**（缺等级/长度/时间区间/白名单）。
本轮**已移植**过滤体系（内核 `danmaku/rules.rs`），排布与特殊弹幕只给方案不落地。

---

## 1. 真实能力清单（核实后）

### 1.1 格式与 I/O

| 能力 | 是否支持 | 证据 |
| --- | --- | --- |
| 读/写 B 站 XML（`<d p="...">`），普通弹幕 | 是 | `src/XmlFile.c:241-259`（`p` 字段解析）、`:453-486`（类型换算）、`:586-594`（尾指针追加） |
| 读/写 XML 特殊弹幕（mode 7） | 是 | `src/XmlFile.c:541-583`（`SPPART` 解析）、`:696-724`（写回） |
| 读/写 JSON（B 站旧版 `dmSeg` 裸数组） | 是，但**不支持特殊弹幕** | 写 `src/JsonFile.c:302-355`；读 `:108-165`；类型分支只到普通四类 `:202-224`；README.md:53-54 |
| 读/写 ASS（含第三方 ASS 回读） | 是 | 读 `src/AssFile/AssFile.c:78-348`；弹幕还原 `:358-1061`；写 `:1111-1241` |
| 自定义输入模板（把任意时间轴文本读成弹幕） | 是 | `src/TemplateFile/TemplateFile.c:32`（入口）、`:180-259`（占位符）、`:550-815`（执行） |
| 多文件合并 | 是，靠 `"a"` 追加模式入池 | `src/main.c:1108`、`:1162`、`:1215` |
| 直播消息（礼物 / SC / 舰长） | 是 | `src/XmlFile.c:221-389`；消息框输出 `src/AssFile/AssFile.c:2485-2564` |
| 统计模式（表格 + 直方图） | 是 | `--statmode`，`src/AssFile/AssFile.c:1204-1209`、`:3011-3148` |

### 1.2 过滤（**本轮已吸收**）

| 能力 | 语义与实现 | 证据 |
| --- | --- | --- |
| 类型屏蔽 | 位掩码 `BLK_R2L/L2R/TOP/BOTTOM/SPECIAL` | `src/Define/DanmakuDef.h:59-65`；实现 `src/List/DanmakuFactoryList.c:185-404` |
| 彩色弹幕屏蔽（`COLOR`） | 颜色 `!= 0xFFFFFF` 即屏蔽，豁免特殊弹幕 | `src/List/DanmakuFactoryList.c:235` |
| 关键词屏蔽 | `strstr` 子串，**大小写敏感**，无分隔符语法 | `src/List/DanmakuFactoryList.c:373` |
| 用户屏蔽：`<uid>` | 完整匹配 uid；**用 `atoi` 截成 int**（>2^31 的 uid 永远匹配不上） | `src/List/DanmakuFactoryList.c:327-348`、`:336` 与 `DanmakuDef.h:106` |
| 用户名屏蔽：`[用户名]` | 子串匹配 | `src/List/DanmakuFactoryList.c:350-371` |
| 正则屏蔽 | **外部 PCRE2**（不是自研引擎），只带 `PCRE2_UTF`，无 CASELESS/UCP | `src/List/DanmakuFactoryList.c:23,27`（头）、`:202-203`（编译）、`:286-288`（匹配） |
| 黑名单文件 | 每行一条，上限 4096 条 | `src/main.c:696-720` |
| 同屏重复屏蔽（`REPEAT`） | `strcmp` 原始字节，**零归一化**；只在 ASS 写出阶段生效 | `src/AssFile/AssFile.c:2014-2025`（`BLK_REPEAT` 在 `blockByType` 里没有分支） |
| 密度上限（`-d >0`） | 同屏条数硬上限，超出的丢；**特殊弹幕也占配额** | `src/AssFile/AssFile.c:2000-2045` |
| 不重叠（`-d -1`） | 找不到空行时丢弃而不是重叠 | `src/AssFile/AssFile.c:2111-2122` |

**它没有的过滤维度**（明确 not found）：用户等级 / 舰长 / VIP / 勋章（`DanmakuDef.h:105-111`
的 `level` / `medalLevel` 字段从不赋值）、文本长度上下限、时间区间、白名单、用户 hash。
见 `danmakufactory-cli-filtering-inventory.md` §6。

### 1.3 去重与合并（**不值得吸收**）

- 只有 `strcmp` 屏蔽（`src/AssFile/AssFile.c:2014-2025`），**没有** pakku 式 `[xN]` 合并。
  全文唯一的 `x%d` 是礼物计数（`:3449-3452`）。
- 对比：我们 `bili-rs/src/core/danmaku_merge.rs` 已是 pakku 思路的 Rust 实现
  （归一化 + 字符距离 + 2-gram 余弦 + 拼音级 + 簇代表 + 放大），**明显强于它**。
  结论：**不吸收**。

### 1.4 排布算法（值得学，但与本轮目标不同）

- 垂直方向**没有轨道**，是**逐像素**的：5 个 `int` 数组下标 = y 像素、值 = 毫秒时间戳
  （`src/AssFile/AssFile.c:1900-1959`）。因此两条弹幕只要 y 区间不重叠就能共存，天然支持错半行。
- 滚动避让是**碰撞预测**（不是固定轨道）：速度全局统一 `s = (resX + textLen)/rollTime`，
  所以每个像素行只需两个时间戳就能表达整段占用区间
  （`rightTime = t0 + rollTime*textLen/(resX+textLen)`、`leftTime = t0 + rollTime`，`src/AssFile/AssFile.c:2126-2131`），
  判据 `t0 >= rightTime[y] && t0 + rollTime*resX/(resX+textLen) >= leftTime[y]`（`:2098-2099`）。
- 顶部/底部共用一张 `fixEndTime[]` 从两端向中间生长（`:2242-2376`），**不阻挡滚动弹幕**（两套数组隔离）。
- 行高 = `config.fontsize + (字号 - 25)`（`src/String/DanmakuFactoryString.c:44`），直接以 `\fs` 覆盖样式
  —— 占位高度与渲染字号是同一个数。
- **没有**任何宽高比 / 分辨率自适应规则（"0.8 × 高度"那类说法全仓不存在）；
  宽度估算 = `码点数 × 字号 / 1.2`（`DanmakuFactoryString.c:95`），**CJK 与 ASCII 同宽**。

### 1.5 我们在 Erika 里**明显缺**的（核实结论）

| 缺口 | 位置与后果 |
| --- | --- |
| mode 7 高级弹幕整条链路 | 解析丢弃 `crates/erika/src/danmaku.rs:2610-2614`；准备阶段再丢一次 `danmaku.rs:2474`；轨道分配无 Special 分支 `crates/erika/src/danmaku/dfm.rs:217`。**即使数据到了也画不出来。** |
| mode 8（代码弹幕）/ mode 9（BAS） | `DanmakuMode::from_bilibili_mode` 把 7/8/9 之外一律归滚动（`danmaku.rs:92-100`）→ 8/9 会被当**普通文字**滚出来（乱码）。DanmakuFactory 同样不支持（`:2481-2484` 只写一行占位注释、mode 9 落 `unknow type`），所以这不是"落后于它"，是两边都缺。 |
| 用户屏蔽 | 本轮补齐前：`FilterSystem::blocked_users` 是**死字段**（声明 `filters.rs:41`，从不赋值也从不读取）；XML 的 `p[6]` 发送者 hash 整段丢弃。 |
| 特殊弹幕的 `LinePath` 渲染 | `dfm_core/types.rs:60-79` 有插值公式但只算 X、Y 从不参与；`model.rs:344-387` 同样。 |
| 逐像素区间占用 | Erika 是"轨道 + retainer 碰撞检测"（`dfm_core/retainer.rs`），比逐像素粗。**本轮不动**（不是缺陷，且该文件归其他子代理）。 |

---

## 2. Rust 移植方案（按「桌面播放器价值 ÷ 成本」排序）

| # | 项目 | 结论 | 落点 | 关键数据结构 |
| --- | --- | --- | --- | --- |
| 1 | **过滤体系** | **本轮已落地** | Erika `danmaku/rules.rs` + `dfm_core/filters.rs` | `AhoCorasick`（关键词/用户名）+ `RegexSet`（正则一次扫描）+ `FxHashSet`（用户） |
| 2 | 特殊弹幕 mode 7 渲染 | **待办**（方案见 §3） | Erika `danmaku.rs` + `dfm.rs` | 复用已有 `LinePath` / `begin_alpha` / `alpha_duration_ms` |
| 3 | mode 8/9 识别 | **待办（小）** | `DanmakuMode` 增辨识位或按 `Special` 归类 | —— |
| 4 | 逐像素占用表替代轨道 | 待评估 | `dfm_core/retainer.rs`（**他人占用**） | 行索引 + BTree 区间，避免 DanmakuFactory 的 `int[resY]` |
| 5 | 桶排序 + 已排序快速路径 | 不吸收 | —— | 我们已经是 `Vec` + 排序；D 厂链表桶排序在时间聚集时退化 O(n²) |
| 6 | pakku 式合并 | 不吸收（我们更强） | —— | —— |
| 7 | 模板引擎 / ASS / 直播消息 | 不吸收 | —— | 播放器场景无价值 |
| 8 | PCRE2 正则 | 不吸收（换 `regex` crate） | 已用于 `rules.rs` | Rust `regex` 无反引用/环视，但线性时间、无灾难回溯 |

---

## 3. mode 7（高级弹幕）调研结论与精确改动点（本轮**不做**，下一轮用）

### 3.1 数据格式（已从 C 实现逐字段核实）

B 站 mode 7 的文本体是一个 14 项数组（`src/XmlFile.c:552` 的注释即样例）：

```
[起点X, 起点Y, "淡入-淡出", 生存时间, "正文", 旋转Z, 旋转Y, 终点X, 终点Y, 移动时间, 暂停时间, true, "字体名", 1]
```

逐字段读取位置：`src/XmlFile.c:554-580`。要点：

- 起点/终点 X/Y 是 **0-1 比例**（`DanmakuDef.h:128-131`），不是像素。
- 第 3 项 `"a-b"` 的两个数是**不透明度 0-1**；C 侧存成 `(1 - v) * 255` 的"越大越透明"
  （`XmlFile.c:556-559` 与 `DanmakuDef.h:132-133`）。
- 生存时间单位是**秒**（`XmlFile.c:560-561` 再乘 1000）；移动/暂停时间单位是**毫秒**（`atoi`）。
- 正文里的 `/n` 是远古换行转义，要换成 `\n`（`XmlFile.c:566`）。

### 3.2 需要改的三处（行号已核实）

1. `crates/erika/src/danmaku.rs:2610-2614` —— `parse_bilibili_xml` 里 `if mode == DanmakuMode::Special { continue; }`
   整条丢弃。改为：解析上面那个数组，把正文写进 `text`，路径/透明度写进新的高级弹幕字段。
2. `crates/erika/src/danmaku.rs:2474` —— `prepare_layout` 里
   `if source.mode == DanmakuMode::Special || rejected_items.contains(&source.id) { continue; }`。
   高级弹幕**不该进轨道分配**，但必须进 prepared 输出（它的位置来自路径，不是轨道）。
3. `crates/erika/src/danmaku/dfm.rs:217` —— 类型分派里 `DanmakuType::Special => {}`（不分配轨道），
   以及 `dfm.rs:353-362` 的 `for_each_frame_item`：目前非滚动一律用 `centered_x` + `y_position`，
   高级弹幕需要按 `progress` 在 `LinePath` 上插值出 **x 与 y 两个分量**。

### 3.3 已有的可复用件（不用重写）

- `dfm_core/model.rs:134-141` 的 `LinePath { begin_x, begin_y, end_x, end_y, begin_time, end_time }`
- `dfm_core/model.rs:182-185` 的 `line_paths` / `begin_alpha` / `end_alpha` / `alpha_duration_ms`
- `dfm_core/types.rs:60-79` 的 `get_special_x`（按路径长度比例插值）与 `:106-115` 的 `get_special_alpha`

**缺的只有**：比例 → 像素的换算、Y 分量插值、以及把结果接到 `DanmakuPlacedItem`。

---

## 4. 本轮实际改动清单

### 4.1 Erika（内核）

| 文件:行 | 改动 |
| --- | --- |
| `crates/erika/src/danmaku/rules.rs`（新） | `DanmakuRuleSet`（:153）、`parse`（:190）、`matches`（:323）、`Bound`（:119）、`strip_prefix_ci`（:414）、`parse_bound`（:495） |
| `crates/erika/src/danmaku/dfm_core/filters.rs` | `filter_param` 诊断码（:36，新增 `REGEX`/`USER`/`COLOR` 等）；`FilterSystem.rules`（:93）与 `rule_errors`（:99）；`set_block_words` 改为解析规则集（:286）；`filter_primary` 接入规则判定 |
| `crates/erika/src/danmaku/dfm_core/model.rs` | `DanmakuItem` 新增 `user_id` / `user_name` / `user_level` |
| `crates/erika/src/danmaku/dfm.rs` | `PrepareItem` 携带发送者元数据；`PreparedLayout` 带出 `rule_errors` + `filter_breakdown`；屏蔽统计在轨道分配之后汇总 |
| `crates/erika/src/danmaku.rs` | `mod rules` + 公开导出（:10/:13）；公开 `DanmakuItem` 三个元数据字段（:161/:166/:170）；`DfmPreparedLayout::rule_errors`/`rule_error_count`（:838/:843）；`DanmakuFilterBreakdown`（:998）+ `add_filter_param`（:1032）+ `DanmakuPreparedStats::filter_summary`（:1120）；XML 补 `p[6]` 发送者 hash（:2783） |
| `crates/erika/src/presenter.rs` | `PresenterRuntimeSnapshot::current_danmaku_rule_error_count`（:296，赋值 :2449） |

### 4.2 bili-rs（宿主）

| 文件:行 | 改动 |
| --- | --- |
| `src/prefs/danmaku.rs` | `DanmakuStyle::block_words`（:38，持久化 + `#[serde(default)]`）；`to_erika()` 下发规则（:66）；`rule_summary()`（:73/:83）；`RULE_MAX` 与去空/去重/限长（:155/:190） |
| `src/api/video.rs` | `raw_to_item` / `merged_to_item` 补元数据字段（含接线点说明） |
| `src/playback/mod.rs` | `inject_self_danmaku` 补元数据字段 |
| `src/window/player.rs` | `DiagSnapshot` 带内核准备结果（:2945/:2947）；采样赋值（:3675/:3676）；诊断浮窗三行（:7039/:7043/:7050） |

### 4.3 用户能当场看到的那一行

播放器 → 诊断浮窗 → **「弹幕」栏**，现在有三行（`src/window/player.rs:7037-7057`）：

```
屏蔽命中    屏蔽 37 / 12000（类型 12 · 关键词 20 · 正则 5）
屏蔽规则    3 条（关键词 1 · 正则 1 · 用户 1）
规则错误    1 条未生效（正则语法错误或类型名不认识）      ← 只在真出错时出现
```

- 「屏蔽命中」数字来自**内核真实准备结果**（`PresenterRuntimeSnapshot.current_danmaku_prepared`
  → `DanmakuFilterBreakdown`），每秒随 `fps_tick` 采样刷新；`prepare` 传的是**整条活动时间轴**
  （`crates/erika/src/danmaku.rs:2499`），所以分子分母是整部视频的量，不是某一帧。
- 一条都没屏蔽时显示 `屏蔽 0 / N`，**不会让那一行消失**（`filter_summary` 的 0 分支，
  `crates/erika/src/danmaku.rs:1120`）；没加载弹幕才显示 `—`。
- 「规则错误」这一行解决"配了写错的规则、不生效也不报错"的静默失败：内核把编译诊断
  带出来（`DfmPreparedLayout::rule_errors`），宿主只显示条数。

---

## 5. 仍需要别人接线的点

1. **`Danmaku` 结构加发送者 hash**（`src/core/danmaku_merge.rs:60-68`，归其他子代理）——
   这是用户级屏蔽在**点播**来源上生效的唯一前提。上游已有数据：
   `bpi-rs/src/danmaku/danmaku_xml.rs:22` 的 `pub user_hash: String`。接线：
   `danmaku_raw`（`src/api/video.rs:1400` 附近）→ `Danmaku` 加字段 → `raw_to_item`（`video.rs:1492`）
   与 `merged_to_item`（`video.rs:1533`）填 `user_id`。
2. **屏蔽规则的设置界面**（`src/ui/page/settings.rs`，归 0b322f04）——
   `prefs::danmaku::DanmakuStyle.block_words`（`src/prefs/danmaku.rs:38`）已经是可读写字段，
   界面只需给一个多行文本框；保存后走已有的 `apply_danmaku_style` 链路
   （`player.rs:2796`）即可实时生效，不需要新的下发通道。
3. **mode 7 渲染**（下一轮，改动点见 §3.2）。

## 6. 性能取舍（"性能要做强"的落点）

| 维度 | DanmakuFactory | 本实现 |
| --- | --- | --- |
| 关键词匹配 | 每条弹幕 × 每个词 `strstr`（O(n·m)） | 单次 Aho-Corasick 扫描；大小写不敏感另建一个自动机（自动机级开关，无法合并） |
| 正则匹配 | 每条弹幕 × 每个 pattern **新建 `pcre2_match_data`**（`DanmakuFactoryList.c:286`） | `RegexSet` 一次扫描判定全部表达式；逐条 `Regex::new` 预校验只为拿到**单条**诊断 |
| 用户名匹配 | 每条 × 每个名字 `strstr` + 命中时 `malloc`/`free`（`DanmakuFactoryList.c:331,354`） | 同样走 Aho-Corasick，无逐条分配 |
| 用户标识 | `atoi` 截成 `int` 再与 `unsigned long long` 比（大 uid 永远不匹配） | 原样字符串哈希比较 |
| 空规则集 | 仍然逐条进循环 | `matches` 首行短路（`rules.rs:323`），只多一次分支 |
| 正则编译失败 | 跳过 pattern → `regCodes[i]` 与 `keyStrings[i]` **索引错位**（更难查的错） | 单条隔离 + `RuleError` 上报 + 浮窗显示条数 |

