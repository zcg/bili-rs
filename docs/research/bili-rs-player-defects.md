# 播放页五个缺陷的代码定位与根因分析

- **调查对象**：`src/window/player.rs`（当前 10020 行 / 约 520 KB，含大量未提交改动）
- **代码基线**：git `573a29c`（`fix(play): 画质切换点了没反应`）+ 工作区未提交改动（`player.rs` +1687/−932，`playback/mod.rs` 有改动）
- **UI 库基线**：`D:\Projects\windows-rs\crates\libs\reactor`（`public-api.txt` 与 `generated.rs` 均于 2026-09-12/14 更新）
- **内核基线**：`D:\Projects\Erika\crates\erika`（Erika player kernel）
- **方法**：全部行号由本次 grep 定位后**读局部原文确认**，未采信旧报告行号；旧报告仅用于交叉验证
- **证据分级**：
  - `[事实]` = 已在当前代码中直接读到并验证
  - `[推断]` = 由代码结构推导，未在真机复现验证
  - `[待验证]` = 需真机/日志才能定论的假设

> 本文只读不改。所有"修法"均为建议，未落代码。

---

## 现象 1：操作栏按钮圆角不一致（分享/收藏圆角，其余直角）

### 事实

1. 五个按钮**在同一行、同一容器、同一个控件类型**，都是 reactor 的 `Button`：
   - 容器：`StackPanel::new().orientation(Horizontal).spacing(8.0)`
     → `src/window/player.rs:8314-8316`
   - 点赞 `Button`：`src/window/player.rs:8320-8337`
   - 投币 `Button`：`src/window/player.rs:8341-8356`
   - 收藏 `Button`：`src/window/player.rs:8367-8379`
   - 分享 `Button`：`src/window/player.rs:8386-8396`
   - 稍后再看 `Button`：`src/window/player.rs:8399-8407`
2. **这五个按钮没有任何一个显式设置圆角**（无 `.corner_radius(..)`、无 `.resource_overrides(..)`）。
   所以它们的圆角**全部来自 WinUI 模板默认的 `ControlCornerRadius`**，而 WinUI 的默认值只有 **4px**。
   `[事实]`（本轮 grep `corner_radius` 在 `player.rs` 命中 36 处，`8317-8407` 区间一处都没有）
3. 对照同页其它按钮——**控制条上每一个按钮都显式设了 6px 圆角 + 资源覆写**：
   - 统一样式资源：`Self::control_corner()` → `ResourceOverrides::new().set("ControlCornerRadius", CornerRadius::uniform(6.0))`
     → `src/window/player.rs:6829-6831`
   - 播放/暂停 `7118-7119`、`ToggleButton 弹幕` `7181-7182`、发弹幕 `7202-7203`、样式 `7226-7227`、弹幕样式 `7234-7235`、全屏 `7251-7252`（都是 `.corner_radius(6.0)` + `.resource_overrides(...)`）
   - 该 helper 的文档注释**就是用户的原话**：
     > "WinUI 默认 `ControlCornerRadius` 只有 4px，控制条上一整排按钮看起来接近直角，与卡片/浮层（8-24px 圆角）风格割裂（用户反馈"这些控件怎么都变成直角了，而其他的控件则是圆角"）"
     → `src/window/player.rs:6826-6828`
4. 同一屏其它圆角：操作栏上方的 UP 头像/占位圆 `18.0`（`7965`、`7971`）、简介卡片 `8.0`（`8413`）、收藏/分享浮窗底板 `8.0`（`8152`、`8202`）、控制条底板 `CornerRadius::new(6,6,0,0)`（`6704`）、卡片 `8.0`（`8578`、`8619`）。
   → 整个播放页**唯一还是 4px 圆角的一排控件就是操作栏这五个按钮**。

### 推断的根因

`[推断]` 这五个按钮是"迁移遗漏"，不是设计差异：控制条那一批按钮在重构时被逐个补上了 `corner_radius(6.0) + control_corner()`（注释与 helper 都还在），而 `info_section` 里这一批（点赞/投币/收藏/分享/稍后再看，以及 `8054-8065` 的关注按钮）从未补过。

`[待验证]` 用户看到"分享/收藏是圆角、其它是直角"而**不是**"五个都接近直角"，可能是以下两种放大效应之一：

- 点赞 `"👍 {count}"`、投币 `"投币 {count}"`、稍后再看 `"📌 稍后再看"` 的首字符是**彩色 emoji**；`est_btn_w`（`9988-10004`）本身就按 20px 估算 emoji 宽度——emoji 字形自带视觉扩散，会让 4px 圆角看起来更"方"；
- 点赞/投币/收藏在已激活时用 `ButtonStyle::Accent`（`8320-8324`、`8341-8345`、`8367-8371`），而 Accent 走 WinUI `AccentButtonStyle` 模板；`TextLink/Subtle` 两种样式在 reactor 里根本不设 `ControlCornerRadius`（`native/winui/generated.rs:1311-1316`），若某按钮落到该路径会出现**有边框/无边框**级的差异，被用户读成"圆角 vs 直角"。

两种都需要真机截图逐像素确认。**但要注意不要把这一点当成分歧**：无论视觉差异由 emoji/字号还是由 `ButtonStyle` 引起，操作栏这一排"没设圆角、吃 WinUI 默认 4px"都是当前代码里**可确认的事实**，也是与同页其它按钮（6/8/18px）唯一的系统性差异来源；修法都落在"给这排按钮统一圆角"上（若确认是 Accent 模板差异，则改完后还需再核一次视觉）。

### 修法

**（a）库侧（用户明确要求"能在 UI 库里解决的直接改库"）——推荐**
在 reactor 给 `Button` 加一个统一的默认圆角，而不是让每个调用点各自 `corner_radius`：

- 现成落点：`generated.rs` 里 `Button` 的字段与 build 方法已经齐全（`pub fn corner_radius` → `generated.rs:618-626`；原生应用 → `native/winui/generated.rs:1150-1166`；清零 → `4217-4219`）。
- 两种可行形态（择一，需与库作者确认语义）：
  1. **应用级控件圆角资源**：在 `Button` 构造/挂载时，若未显式设置 `corner_radius`，则写入 `resource_overrides("ControlCornerRadius", DEFAULT)`。这样"不写=库的默认圆角"，且**显式设置仍然优先**，向后兼容。
  2. **`Button::new()` 带默认 `corner_radius(4.0 → 6.0 或 8.0)`**：最简单，但会改变整个 reactor 生态所有按钮的默认外观，属于破坏性视觉变更，需同步 `reactor_samples` / `reactor_gallery`。
- **注意**：`resource_overrides` 会**覆盖模板所有状态**（PointerOver/Pressed/Disabled 也读同一个 key），所以用方案 1 时"悬停/按下圆角"也会一起统一——这正是控制条那边已经验证过的做法（`7118-7119` 等），不是新风险。

**（b）应用侧兜底（库改不了时）**
抽一个 `kit::action_button()`（或 `PlayerWindow::action_btn()`），把 `corner_radius(6.0) + resource_overrides(Self::control_corner())` 收进去，替换 `8320-8407`、`8054-8065` 六处 `Button::new()`。
**不要再新增"每个按钮各写一遍圆角"的写法**——这正是本 bug 的成因。

---

## 现象 2：分享弹窗飞到很远的地方（不贴分享按钮）

### 事实

1. 这个"弹窗"**不是** `Flyout`、也不是 `ContentDialog`，而是**手写绝对定位的 `Border` 叠加层**：
   - 内容：`share_popup_content` → `src/window/player.rs:8170-8217`（`Border{corner_radius:8, width:240}` + `StackPanel` 里 1 个标题 + 4 个 `Button`：`📋 复制链接` / `🕐 精确分享（当前时间）` / `📄 复制标题+链接` / `🌐 浏览器打开`，`8179-8183`）
   - 浮层：`share_floating` → `src/window/player.rs:8290-8303`
   - 承载层：`popup_layer`（`Grid` 单格）→ `src/window/player.rs:8444-8456`
   - 定位：`src/window/player.rs:5826` —— `positioned(popup_layer, 0, None, Some(0), Some(2))`，即**盖在整个左列上（行 0 + 跨 2 行）**
2. 锚点只有两个数字，**没有测量任何真实几何**：

   ```
   src/window/player.rs:8270:  let popup_anchor_bottom = INFO_AREA_H - 40.0;   // 垂直：恒为 200px
   src/window/player.rs:8294-8299: .margin(Thickness::new(self.popup_anchor_x.get().1, 0.0, 0.0, popup_anchor_bottom))
   ```
   - 垂直：`VerticalAlignment::Bottom` + `margin_bottom = 200`，即"浮窗底 = 左列底边往上 200px"
   - 水平：`popup_anchor_x`（`Rc<Cell<(f64,f64)>>`，字段声明 `985`，注释 `7956-7959`）在按钮 `on_click` 里写入**估算 x**：
     - 收藏：`8373-8377` 写 `cur_fav_x`
     - 分享：`8387-8390` 写 `cur_share_x`
     - 估算式：`8259-8263`
       `like_w + coin_w + 16.0` / `like_w + coin_w + fav_w + 24.0`
       三个宽度由 `est_btn_w` 按"emoji 20px / CJK 14px / ASCII 8px + 26px padding"猜（`9988-10004`），其文档自认"误差 ~10px"。
3. **垂直锚点的推导已经和实际布局不一致**（这是"很远"的根因）：

   代码注释 `8265-8269` 的推导是"按钮距左列底 = `INFO_AREA_H - 48`"→ 即假设**按钮行距底部只有约 48px**。但实际链路是：

   ```
   左列底 (= L)
     ↑ 正文下方留白 40px          ← 因为 up_row+按钮行 ≈ 88px，而 info 区 240px、简介卡 96px 贴顶
     ↑ 按钮行 (Button ~32px 高)
     ↑ StackPanel spacing 12px
     ↑ up_row 真实高度 ≈ 49~56px  ← 只有 4 行文字（正文/播放·弹幕/发布·在看/AV号），
     ↑                             不含任何 100px 级元素（8014-8041）
   ```

   → 按钮行**顶边到左列底实际约 133px**，而浮窗底边只被抬到 **200px**，两者差 **≈67px**；
   若按 win10 常用 1120×820 窗口（播放区 = W−448 × H−316，见旧报告 `interaction-experience.md#9`）换算，浮窗底边在窗口内约 y≈520 / 812，用户描述"画面中间偏上"与此吻合。

   `[推断]` 关键点：`up_row` 的内容高度**不受任何显式约束**（它随 UP 名/`AV.. · BV..` 文案、字体、DPI 变化，也随主题字号变化），而 `popup_anchor_bottom` 是常量。**两者一旦不等，浮窗就按常量漂走**——后续只要有人改文案/字号/行数，偏移会继续变大。

4. 水平方向同样不稳：`est_btn_w` 对"中文字宽 14px / emoji 20px"的假设与实际字体（WinUI 默认 Segoe UI Variable + 中文回退字体）不一致，且按钮实际 `Padding` 与估算常量 `PAD=26` 不一定相符 → `[待验证]` 还可能有 10~30px 的横向错位（用户截图若显示浮窗偏左/偏右，可确认）。

### 修法

**（a）用 reactor 现成的锚定机制：`Flyout`（首选）**

reactor **已有**完整的 flyout 支持，只是播放页没用：

| 能力 | 位置 |
| --- | --- |
| `Flyout::rich(View)` / `Flyout::text` / `.placement(FlyoutPlacement)` | `crates/libs/reactor/src/element.rs:638-664` |
| `FlyoutExt::flyout_with(Flyout)`（把 flyout 挂到任意 `View` 上） | `element.rs:666-680` |
| `FlyoutPlacement::{Top,Bottom,BottomEdgeAlignedLeft,…}` 共 13 档 | `element.rs:618-636` |
| 原生侧：给 `Button`/`SplitButton` 调 `SetFlyout` + `SetPlacement` | `native/winui/mod.rs:3071-3117` |
| 内容原地更新（不会重建 flyout） | `native/winui/mod.rs:3062-3080`（命中已有 flyout 时只 `SetContent`） |
| 只有 target/content/placement 变化才重发指令 | `core/pump/planner/topology.rs:587-626` |

因为"内容原地更新、不重建"，**播放页每 500ms 的重渲染不会把打开的 flyout 关掉**（这点与 `quality_combo` 的 `Menu` 重建坑不同，见 `7287-7296` 的教训）。

代价：`ViewKind::Flyout` 是**二元的**（挂上去就由原生按钮自己开合），宿主**没有** `IsOpen` 读数/事件，也没有程序化开关。因此改造要连带去掉 `share_open` 状态与遮罩联动（`8225-8256` 的 `popup_mask` + `8390` 的 `SetShareOpen(!share_open)`），并把 `share_feedback`（"已复制"文案，`8193-8200`）改为写进 flyout 内容后靠重渲染刷新。

**（b）保留现有声明式面板，改"实测几何"（不依赖库改）**

- reactor 的**通用**元素几何只有 `Slider::on_size_changed` 一处（`element.rs`/`generated.rs:2079-2085`；bili-rs 已在 `6988-6992` 用它拿真实宽度）。
- 可行做法：在按钮行**下方**放一个 8px 高的固定 `Slider`（或把按钮行包进 `Slider` 的 header/slot），用 `on_size_changed` 把宽度回传，再反推……但**只能拿尺寸、拿不到坐标**，误差会转成"必然有残差"。
- `ElementRef<T>` 目前只暴露 `observe_surface / observe_rasterization_scale / observe_composition_host / observe_scroll_offsets`（`public-api.txt:1049-1062`），**没有 bounds/position 观察器**。

→ 所以 **(a) 是唯一不需要改库、且能一次到位的方案**。

**（c）库侧补齐（真正的通用解，建议提给 windows-rs）**
给 reactor 加一个通用 `ElementRef<T>::observe_bounds(|ElementBounds{ x, y, w, h }|)`（原生侧用 `TransformToVisual(root).TransformPoint` 即可），或提供 `element_bounds` handler。
有了它，`popup_anchor_x`/`popup_anchor_bottom` 两个估算量可以全部删掉，任何按钮上都能贴浮层——这是"以后不会再犯"的修法。

**（d）临时缓解（不推荐单独使用）**
把 `8270` 改成实测值（约 `INFO_AREA_H - 108.0`）。**但这只是把常量挪到当前布局上**，UP 名换行/字号/主题一变又会漂——与它现在的问题同源。

---

## 现象 3：窄窗口下控制条被破坏（进度条消失、右侧按钮被裁）

### 事实

1. 控制条结构是**三层嵌套、单行不换行**：

   ```
   Border（底板：半透明黑、上圆角、padding 10、opacity 显隐、指针热点）  src/window/player.rs:6695-6720
     └ StackPanel(vstack, spacing 8)                                   6717-6719
         └ Grid(columns = [Auto, Star(1.0), Auto], column_spacing 10)  7269-7272
             ├ col0  播放/暂停 Button                                    7109-7135
             ├ col1  进度条 cell（Slider + 缓存条 + 拖拽 tooltip）        6979-7103 → slider_slot 7262-7265
             └ col2  right_group：StackPanel(Horizontal, spacing 10)
                     = 10 个子控件                                      7138-7258
   ```
2. **进度条为什么消失**：它在 `GridLength::Star(1.0)` 列（`7270`）。WinUI 的 Grid 先量 `Auto` 列、Star 列拿剩余；剩余为负时 Star 列被压到 **0 宽** → `Slider` 布局宽度 0 → 轨道/thumb 全部不可见。
   旁证：`Slider::on_size_changed` 的回传值有首帧兜底 `SLIDER_W_EST = 520.0`（`6372`），而 `control_bar` 里阈值是 `if w > 1.0` 才算有效（`6913-6916`）——**作者已预期"宽度可能小于 1px"**。
   `[推断]` 用户看到的"整个进度条看不见"正是 Star 列塌成 0，不是 `visible` 条件问题（`control_bar` 只有 `detail` 缺失时整体返回空，`6859-6862`；显隐只由 `opacity` 控制，`6706`）。
3. **右侧按钮为什么溢出**：`right_group` 是 `Auto` 列，**永远不会被压缩**；估算总宽（按 14px CJK / 8px ASCII / 20px emoji / 按钮水平 padding 合计 26px）：

   | 控件 | 代码行 | 估算宽 |
   | --- | --- | ---: |
   | 时间文本 `00:00 / 12:34` | 7143-7145 | 104 |
   | 倍速 `ComboBox`（表头"倍速" + `1.00x` + 下拉箭头） | 7158-7168 | ~106+ |
   | `ToggleButton "弹幕"` | 7176-7183 | 54 |
   | `Button "发弹幕"` | 7191-7204 | 68 |
   | 音量 `Slider`（**`.width(100.0)` 固定**） | 7209-7215 | 100 |
   | 画质 `Button`（`"画质 自动(1080P)"` 最长） | 7300-7350 | 94+（长档位名可到 150+） |
   | 字幕 `ComboBox` | 7219 | ~94+ |
   | `Button "⚙ 样式"` | 7222-7228 | 70 |
   | `Button "弹幕样式"` | 7230-7236 | 82 |
   | `Button "⛶ 全屏"` / `"⤢ 退出全屏"` | 7249-7257 | 70~98 |
   | **spacing 10 × 9** | 7140 | 90 |
   | **合计** | | **≈ 932+** |

   再加上播放按钮（`"⏸ 暂停"`，约 94px）与两处列间距（20px）→ 单行需要 **≈1050px+**。
   而可用宽度（左列 − Border padding 20）：

   | 窗口宽 | 播放区宽（W−448） | 控制条内容可用宽 |
   | ---: | ---: | ---: |
   | 1120 | 672 | 652 |
   | 1280 | 832 | 812 |
   | 1440 | 992 | 972 |
   | 1920 | 1472 | 1452 |

   → **1120/1280 窗口下超宽 300~400px**，`Grid` 内容向右溢出窗口，右缘被窗口裁掉（`StackPanel`/`Grid` 主轴没有折行能力）；
   即便 1440 也只剩 200px 级余量。

   `[待验证]` 上述宽度是**字体度量估算**（未包含 `ComboBox` 模板的额外内边距、主题字号、显示缩放）；真机取 `Slider::on_size_changed` 回传的 `slider_w`（已有 diag：`[dragtip] … slider_w=…`，`6928-6931`）即可直接读出"Star 列还剩多少"。

4. 文案的"长度"贡献（可直接优化项）：
   - `"画质 自动(1080P)"`（`7341-7349`）——最长时可到 20+ 字符
   - `"弹幕样式"`（`7236`）、`"发弹幕"`（`7191-7204`）、`"⚙ 样式"`（`7228`）
   - `"⤢ 退出全屏"`（`7254-7256`）比 `"⛶ 全屏"` 宽 28px
   - `"00:00 / 12:34"`（`6877-6881`）随时长增长到 `"02:15:30 / 02:15:30"`（再 +40px）
   - `"1.00x"` 倍速文本：可缩成 `"1x"`

### 修法

**（a）控制条改两行（最有效）**
第一行：进度条铺满（`Star`）；第二行：播放按钮 + 时间 + 右侧控件组。
只需把 `7269-7272` 的 `Grid(3 列)` 换成两行 `Grid`，播放区至少多出约 100px 余量，且进度条永远拿得到宽度。

**（b）按宽度条件隐藏低优先级控件 + 溢出菜单**
`overflow` 常用的优先级：**全屏 > 画质 > 播放/进度 > 字幕 > 倍速 > 音量 > 样式面板 > 弹幕样式**。
`if window_w < X { 不渲染/合并进 "⋯" }`；`window_w` 可以用现成的 `Slider::on_size_changed`（`slider_width` 字段已在维护，`975-979`）反推。

**（c）缩文案**
`"画质 自动(1080P)"` → `"1080P"`（自动档用图标区分）；`"弹幕样式"` → `"弹幕"` 图标；`"⤢ 退出全屏"` → `"⤢"`；时间文本去空格。
按上表，仅文案就能省 80~120px。

**（d）库侧（可选，优先级低）**
reactor 目前没有"自适应/断点"概念（`WrapPanel` 类控件未在 `public-api.txt` 出现）。
真要做的话，给 `StackPanel`/`Grid` 加一个 `WrapPanel` 或"空间不足时按 `Priority` 折叠子项"的容器——但每个页面都自己排布，**先把 (a)(b) 做掉收益更大**。

**顺带**：`Border`（`6695`）与内层 `StackPanel`（`6717-6719`）是 1 子元素 + 8px spacing 的冗余嵌套，可一并简化。

---

## 现象 4：弹幕开关按钮完全失效（按钮亮灰在变、弹幕不变）

### 事实（链路已完整走通，断点唯一）

1. 按钮与回调：
   ```
   src/window/player.rs:7176-7183   ToggleButton::new()
                                      .is_checked(danmaku_on)
                                      .on_is_checked_changed(cx.callback(|on| PlayerMsg::SetDanmakuOn(on)))
   ```
   `danmaku_on` 取自渲染快照 `let danmaku_on = self.play_state.danmaku_on;` → `6838`
2. **消息处理（断点就在这里）**：
   ```
   src/window/player.rs:1392-1395
       PlayerMsg::SetDanmakuOn(on) => {
           self.danmaku_enabled.set(on);
           self.play_state.danmaku_on = on;
       }
   ```
   → **只写了两份宿主侧状态，完全没有碰内核**。没有 `p.set_danmaku_enabled(on)`，也没有任何其它副作用。

   对比同文件"必须同时写内核"的既有范式（音量，`1372-1379`）：
   ```
   PlayerMsg::SetVolume(volume) => {
       if let Ok(mut guard) = self.player.try_borrow_mut() && let Some(p) = guard.as_mut() { p.set_volume(volume); }
       self.play_state.volume = volume;
   }
   ```
   弹幕这条**缺了前半段**。
3. 全仓 `set_danmaku_enabled` 的调用点只有 3 处，**全都不在开关路径上**：
   - `src/window/player.rs:1957` —— `ensure_player` 挂载面板后补喂时间线时同步一次
   - `src/window/player.rs:2281` —— `feed_danmaku` 喂入新时间线后再同步一次（注释：喂入可能重置内核 enabled）
   - 两者读的都是 `self.danmaku_enabled.get()`（用户偏好初值），**此刻它仍是 `true`**
4. 轮询不会"帮忙拨回"，也不会把它拨回来：
   - `poll_tick` 重建 `PlayState` 时 `danmaku_on: self.danmaku_enabled.get()` → `5485`
   - `src/playback/mod.rs:736-742` 的 `apply_danmaku_style` 明确**保留当前 enabled**：
     > "**保留当前 enabled 开关**：`to_erika` 用 default() 重建 config 会把 `enabled` 重置为 true… 不保留的话，轮询兜底重设样式会把用户关闭的弹幕每 500ms 强制打开（视觉上"点了没反应"）。"
   - 而轮询里每 tick 会调 `p.apply_danmaku_style(&self.danmaku_style_ref.borrow())` → `4446`
   → 结论：**即使宿主补上调用，样式兜底这条路也已经写对了**（设计意图是"开关由 `set_danmaku_enabled` 单独管理"）。
5. 按钮"会亮会灰"的解释：`ToggleButtonIsChecked` 在 reactor 里是**受控属性**（`native/winui/generated.rs:5740-5741` 注册 `FeedbackExpectation::Normalized`），`1394` 已同步写 `play_state.danmaku_on`，下一次 reconcile 把 `is_checked` 设为新值 → 视觉正常翻转。**这说明消息确实到达了 `update`，只是 update 里少做了一件事**。
6. 内核侧能力是好的（不是 Erika 的锅）：
   - `Player::set_danmaku_enabled` → `src/playback/mod.rs:745-747` → Erika `presenter.rs:1339-1343`（改 `config.enabled`）
   - 关闭时会有真实效果：`presenter.rs:2481-2486` 的 `refresh_current_danmaku_plan_from_prepared` 首行就是 `if !self.danmaku.config().enabled { self.current_danmaku = None; … }`；Erika 自带测试也覆盖了 disable/enable 往返（`presenter.rs:5333/5343/5382`）

### 根因（一句话）

`PlayerMsg::SetDanmakuOn` **只改宿主声明值，没写内核**；Erika 的 `enabled` 从挂载起就一直是 `true`（`1957`/`2281` 每次都写 `true`），所以画面上的弹幕从头到尾没被关过。**"声明值被 reconciler 拨回"的猜测不成立** —— 拨回的前提是宿主没写状态，而这里写了。

### 修法

```rust
// src/window/player.rs:1392-1395
PlayerMsg::SetDanmakuOn(on) => {
    self.danmaku_enabled.set(on);
    self.play_state.danmaku_on = on;
    if let Ok(mut guard) = self.player.try_borrow_mut()
        && let Some(p) = guard.as_mut()
    {
        p.set_danmaku_enabled(on);     // ← 缺的就是这一句
    }
}
```

补强建议（按需）：
- **借用失败时不能静默丢**：`maybe_open` 等路径可能正持 `RefMut`（`3539-3549` 明确提到借用冲突）。可仿照 `feed_danmaku`（`2268-2277`）的做法——冲突时把"待同步的 enabled"存进一个 `Cell`/标记，由 `poll_tick` 兜底补写；
- 弹幕开关的**持久化**：目前没有写进 `prefs`（`set_danmaku_enabled` 只改 config）。若希望重启保持，需另加偏好项；
- 顺手检查"发送自己弹幕"的 `inject_self_danmaku`（`src/playback/mod.rs:757-788`）——它是独立 `Manual` 轨，`enabled=false` 时同样会被 `current_danmaku=None` 一并隐藏，语义需确认是否符合预期。

### 真机验证脚本（30 秒）

看 diag 日志（`crate::core::diag`）：切换按钮后不应出现任何 `[danmaku]` 相关行；补丁后应能观察到内核路径生效（可在 `SetDanmakuOn` 分支临时加一条 diag 确认）。另外确认 `danmaku_items`（诊断浮窗读数）从非 0 变 0。

---

## 现象 5：播放中自己暂停 + 提示横条卡住

### 事实

1. **横条是什么**：`self.switch_notice: Option<String>`（字段 `600`）渲染出的悬浮 Border——**不是 Erika/Toast/InfoBar**：
   ```
   src/window/player.rs:6594-6619
     if let Some(notice) = switch_notice.as_deref() {
         Border{ bg a=200 #101014, corner_radius 6, padding 12/6, margin_bottom 56,
                 HorizontalAlignment::Center, VerticalAlignment::Bottom,
                 is_hit_test_visible(false) }   ← 不吃点击
             .content(text_block(notice).font_size(13).fg #E8E8EC)
     }
   ```
   → 它是**纯展示**的，没有任何坐标、没有按钮、**没有自动消失计时器**。唯一消失方式是把 `switch_notice` 置回 `None`。
2. 用户看到的那条文案就在自愈链里：
   ```
   src/window/player.rs:3573-3589   （poll_tick，heal_exhausted 且距上次重拉 ≥ 30s）
       self.heal_reload_at.store(now);
       let downgrade = crate::api::cdn::current_name() != "default";
       let notice = downgrade.then(|| "所选镜像多次失败，本视频已临时改用官方源播放".to_string());
       cx.spawn_background(move |_| { … play_stream_for_qn_with_cdn(.., Some("default")) … })
   ```
   → 文案完全对得上"切换源 / 退回官方源"。
3. **卡住的确切位置**：
   ```
   src/window/player.rs:1399-1409            PlayerMsg::HealReload(result) => match result {
                                               Ok(notice) => { if let Some(text) = notice { self.switch_notice = Some(text); } self.maybe_open(cx); }
                                               Err(e) => crate::core::diag::diag(format!("[open] 降级重拉 play_url 失败: {e}")),
   ```
   **`Err` 分支只有一行 diag，既不清 `switch_notice`、也不清 `switch_playing`、也不重置任何重试锚点** → 横条内容永久留在 `Some(..)`，浮层**永久挂在画面上**。
   （对比：`PlayerMsg::StreamFailed`（`1410-1423`）明确清 `switch_notice` + `switch_playing`，注释还专门写了"不清就**永久挂屏**"；`open_settled` 的每个分支也都清（`3886/3911/3922/3926/3938`）；`reset_for_new_bvid` 清（`1983`）。**唯独 `HealReload` 的 Err 漏了**。）
   `Err` 在慢网/风控下完全可能（`3580-3583` 注释自己说"慢网数秒"，`api::video` 段落多处提到 87008/-352 风控）。
4. **"卡住"的第二重含义**：横条显示期间，`3588-3593` 的判定是每 30 秒一次（`HEAL_RELOAD_INTERVAL_MS`），且 `heal_exhausted` 已经是 `true`（`4576`）；若这次重拉再失败，下一轮要等 30 秒，且**没有任何 UI 反馈说"还在重试"**——用户视角就是"提示卡住了、播放死了"。
5. **自动暂停的来源（三条，按可能性排序）**：
   - ① `PlayerMsg::StreamFailed` → `src/window/player.rs:1410-1415`：
     `let mut prev = self.play_state.clone(); prev.is_playing = false; prev.buffering = false; self.play_state = prev;`
     （发送点：`2496`、`2557` 的画质/分P 切换失败路径）
   - ② `poll_tick` 自愈耗尽分支 → `4575-4585`：
     `self.heal_exhausted.store(true); … self.play_state.is_playing = false; self.play_state.buffering = false;`
   - ③ `open_settled` 的 `Error`/`Opening` 分支 → `3884-3908`：`is_playing = false`（`Opening` 时置 `buffering = true`）
   - **自动续播只在 `wants_play`（用户点过播放）时才发生**：`4547`（`if wants_play { … resume_after_heal … }`）、`4690`（`&& wants_play && p_state == Ready`）。
     `wants_play = self.play_req_atomic.load(..) > 0` → `4452`；`reset_for_new_bvid` 会把它置 1（`1973`），所以正常路径下它应为真。
   - `[推断]` 因此**最可能的组合**是：内核进 `Error` → 自愈换源重开 → 新源仍失败/`open` 提交被拒（`4544-4546` 只记日志）→ `heal_exhausted=true` 后画面停在暂停帧 + 横条长挂。这三步与用户描述"偶尔自动暂停 + 提示横条 + 卡住"完全同构。
   - `[待验证]` 另外两条需要真机排除：
     - Erika 在内核读错误/fatal 时**是否自置 `Error`**（bili-rs 用 `p.state() == Error` 判定换源，`4479`；`Error` 之外还有 `Paused`/`Stopped`，但那条路径不走自愈，横条就不会出现）；
     - 是否存在"指针/键盘事件被吞"造成的真暂停（`SetDanmakuOn`、`TogglePlay` 都是唯一入口；`TogglePlay` 在 `1682-1684` 的 `p.pause()` 只在用户显式点击/空格时触发）。
   - **不要**把 `is_playing()` 的语义误解成缓冲：Erika 的 `begin_buffering_at`（`core.rs` 调用、`playback.rs:4833-4855`）只 `clock.pause`，**不改 `state`**，所以"缓冲中"不会让 `is_playing` 变假、UI 不会因此显示成暂停。也就是说"自动暂停"必然是上面 ①②③ 之一真实发生。

### 修法

1. **补清横条（根治"卡住"，1 行）**：`1399-1409` 的 `Err` 分支加 `self.switch_notice = None;`，并考虑同时 `self.resume_after_heal.store(false, ..)` / 复位 `heal_reload_at`。
2. **让"重试中"有感知**：`Err` 分支把文案换成"重拉失败，N 秒后重试"（或复用 `NotifySlow` 的语义），而不是静默 `diag`。
3. **横条加超时**：`switch_notice` 是纯展示状态，给它加一条"设置后 N 秒自动清"的 `set_timeout`（文件里已有 `cx.set_timeout` 的成熟用法，`5354-5364` 的 `one_shot_timers` 注册表可复用），避免任何遗漏写入点都把提示永久留在屏幕上。
4. **自愈失败要可见**：`4575-4585`（候选链耗尽）目前只写 diag + 把状态打成"未播放"。应给 `open_error`/`play_error` 写一条用户可读文案（错误横幅，旧报告 `interaction-experience.md#2` 已提过同类问题），并在横幅上提供"重新加载"按钮（清 `heal_exhausted` 再 `RequestPlay`）。
5. **收窄"自动暂停"的猜测**：在真机抓一段 diag（已有 `[perf][KERNEL]` 状态转换打点，`4454-4476`；`[self-heal]`/`[open]`/`[policy]` 日志齐全），按 `state=Error → 换源 #idx → 全部失败` 的序列确认是①②③中的哪一条；若确认是"重拉失败后无人续播"，在 `HealReload(Err)` 里补 `self.resume_after_heal` 的处置（当前它会**原样留着 true**，与 `4579` 的清理语义冲突）。

---

## 汇总：优先级、改动量与风险

| # | 现象 | 根因（一句话） | 关键行 | 改动量 | 风险 |
| --- | --- | --- | --- | --- | --- |
| 4 | 弹幕开关失效 | `SetDanmakuOn` 没写内核 | `player.rs:1392-1395`（对照 `1372-1379`） | **1 行** | 极低（补一次借用） |
| 5 | 横条卡住 | `HealReload(Err)` 不清 `switch_notice` | `player.rs:1399-1409`（对照 `1410-1423`） | **1 行 + 可选超时** | 极低 |
| 2 | 分享浮窗飞远 | 锚点是常量估算（`INFO_AREA_H-40`）+ 宽度估算，未测真实几何 | `8270`、`8387-8390`、`8259-8263`、`8444-8456`、`5826` | 中（改 Flyout）~ 大（改库加 bounds 观察） | 中（要动 `share_open`/遮罩语义） |
| 3 | 窄窗控制条毁掉 | 单行 `[Auto, Star, Auto]`，右侧 10 控件 ≈932px 不可压缩；Star 塌 0 → 进度条不可见，超宽 → 右溢被裁 | `7269-7272`、`6695-6720`、`7138-7258` | 中（两行布局 + 断点） | 低—中 |
| 1 | 按钮圆角不一致 | 操作栏这排 `Button` 没设圆角（吃 WinUI 默认 4px），控制条那排都设了 6px | `8314-8407` vs `6829-6831`、`7118-7252` | 小（应用侧）~ 中（库侧默认值） | 低（库侧属于全生态视觉变更） |

**建议顺序**：4 → 5 → 1（应用侧兜底）→ 3 → 2。
前两项是"1 行改完就恢复"的确定性缺陷，先落地；1 和 3 是纯布局/样式收敛；2 需要选型（Flyout vs 库侧 bounds 观察），且要同步改开合状态机，单独排队。

## 仍待真机验证的假设清单

1. `[待验证]` 现象 1：用户截图中"圆角 vs 直角"的**具体两个按钮**是哪两个；若是 `ButtonStyle::Accent` 造成的模板差异（`native/winui/generated.rs:1311-1316`），库侧修法与"统一 `ControlCornerRadius`"不同。
2. `[待验证]` 现象 2：真机截图量一下浮窗底边与按钮顶边的实际像素差（预期 ≈67px，随窗口高度/DPI 变化）。
3. `[待验证]` 现象 3：读 diag `[dragtip] … slider_w=…`（`6928-6931`）拿窄窗口下 Star 列的真实宽度（预期 ≈0）。
4. `[待验证]` 现象 5：抓 `[perf][KERNEL]` 状态转换 + `[self-heal]` 序列，确认自动暂停是 `StreamFailed`、自愈耗尽还是 `open_settled` 的 `Error` 分支；以及 `HealReload(Err)` 在用户现场是否真的发生过（需要日志）。
5. `[待验证]` 现象 3：`ComboBox`（倍速/字幕）的真实渲染宽度——本次是字体度量估算，未含模板内边距。
