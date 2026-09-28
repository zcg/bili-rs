# windows-reactor 控件能力审计报告

> 面向宿主 `bili-rs` 的四类用户抱怨：**按钮圆角不一致 / 控制条窄窗口崩坏 / 弹窗定位乱飞 / 缺少图标化控件**。
> 每条结论都给出库内 `文件:行号` 证据，并回答「现在能不能做 / 不能做怎么改库」。

## 0. 审计基准与方法

| 项 | 值 |
| --- | --- |
| 被审计库 | `D:\Projects\windows-rs`（`crates/libs/reactor/` + `crates/tools/reactor/`） |
| 库版本状态 | 工作区**有未提交改动**（`git status`：`crates/libs/reactor/src/{element,generated}.rs`、`crates/tools/reactor/src/winui.toml` 等 12 个文件 M）。本报告全部行号基于**当前磁盘状态**。 |
| 上游 WinUI | `%USERPROFILE%\.nuget\packages\microsoft.windowsappsdk.winui\2.3.6\lib\net6.0-windows10.0.17763.0\Microsoft.WinUI\Themes\generic.xaml`（`crates/tools/reactor/src/winui.toml:98-111` 的注释把这一版钉为 workspace 基准） |
| 代码生成链 | `crates/tools/reactor/src/winui.toml`（控件/属性/事件声明）→ `cargo run -p tool-reactor` → `crates/libs/reactor/src/generated.rs`（声明侧）+ `src/native/winui/generated.rs`（原生侧）+ `src/native/winui/bindings.rs` |
| 生成器输入 | `winui.toml`(2021 行) / `control_bindings.txt`(控件属性绑定) / `bindings.txt`(WinRT 方法绑定) / `extras.rdl` |

### ⚠️ 关于 `crates/libs/reactor/public-api.txt` 的时效性

`public-api.txt` 是**已提交的旧快照**，与当前磁盘源码不一致，**不可作为"能力存在性"的判据**。反例：

- `public-api.txt` 没有 `Slider::is_thumb_tool_tip_enabled` / `Slider::on_size_changed`，但 `crates/libs/reactor/src/generated.rs:2066` / `:2079` 明确生成了它们，且宿主 `src/window/player.rs:6990` 正在用 `on_size_changed`。
- `public-api.txt` 没有 `AnimatedIcon`，但 `crates/libs/reactor/src/generated.rs:6723` 有 `pub struct AnimatedIcon`。

**本报告一律以 `src/generated.rs`、`src/element.rs`、`src/native/winui/*.rs` 为准**；`public-api.txt` 仅用于交叉检索。

### 判定口径

- 「有」= `src/generated.rs` 里存在 `pub fn`，或 `src/element.rs` 里存在 `pub trait` 方法。
- 「无」= 在 `src/element.rs`、`src/generated.rs`、`src/native/winui/{mod,generated,bindings}.rs`、`crates/tools/reactor/src/{winui.toml,bindings.txt,control_bindings.txt}` 全部零命中。**每节末尾列出实际搜索词**，便于复核，避免误报。

---

## 1. Button 与形状（圆角）

### 1.1 Button 默认圆角来自哪里

**结论：不是库设置的，是 WinUI 控件模板从主题资源 `ControlCornerRadius` 取的默认值。库对 Button 的圆角默认值不做任何干预。**

| 证据 | 位置 | 内容 |
| --- | --- | --- |
| 资源定义 | `generic.xaml:2345`（另 `:5142`、`:7957` 各一份主题字典） | `<CornerRadius x:Key="ControlCornerRadius">4,4,4,4</CornerRadius>` |
| 资源定义 | `generic.xaml:2346` / `:5143` / `:7958` | `<CornerRadius x:Key="OverlayCornerRadius">8,8,8,8</CornerRadius>` |
| Button 默认样式 | `generic.xaml:27637`（`DefaultButtonStyle` 的 `CornerRadius` setter）；隐式样式在 `generic.xaml:8519`：`<Style TargetType="Button" BasedOn="{StaticResource DefaultButtonStyle}" />` | `<Setter Property="CornerRadius" Value="{ThemeResource ControlCornerRadius}" />` |

⇒ **Button 默认圆角 = 4px**。

### 1.2 reactor 的 Button 是否暴露圆角属性

**结论：暴露了。`Button::corner_radius(impl Into<CornerRadius>)`，另有 `_optional` 变体。**

| 控件 | 声明（生成器输入） | 生成代码 |
| --- | --- | --- |
| `Button` | `crates/tools/reactor/src/winui.toml:58-60` | `crates/libs/reactor/src/generated.rs:565`（struct）、`:618-640`（`corner_radius` / `corner_radius_optional`，带 `finite_non_negative` 断言） |
| `Border` | `crates/tools/reactor/src/winui.toml:172-174` | `crates/libs/reactor/src/generated.rs:866`（struct）、`:952-961` |
| `ToggleButton` | `crates/tools/reactor/src/winui.toml:848-850` | `crates/libs/reactor/src/generated.rs:2771`（struct）、`:2804-2813` |
| `HyperlinkButton` | `crates/tools/reactor/src/winui.toml:124-136`（**无** CornerRadius） | `crates/libs/reactor/src/generated.rs:741`，方法表里**没有** `corner_radius` |
| `RepeatButton` | `crates/tools/reactor/src/winui.toml:138-152`（**无** CornerRadius） | `crates/libs/reactor/src/generated.rs:812`，方法表里**没有** `corner_radius` |

`CornerRadius` 类型本身：`crates/libs/reactor/src/element.rs:1588-1651`
（`uniform(f64)` / `new(tl,tr,br,bl)` / `From<f64>`；`Default` = 全 0）。

派生给 3 个控件的完整方法清单（来自 `src/generated.rs` 扫描）：

```
Button         new, content, on_click, on_tapped, is_enabled, padding, corner_radius,
               background, foreground, style, resource_overrides, key_accelerators,
               horizontal_content_alignment, vertical_content_alignment, element_ref
ToggleButton   new, content, is_checked, on_is_checked_changed, is_enabled, corner_radius,
               resource_overrides, element_ref
Border         new, content, corner_radius, background, border_brush, border_thickness,
               padding, is_tab_stop, scale, translation, on_pointer_*, on_tapped, ...
HyperlinkButton new, content, on_click, is_enabled, navigate_uri, element_ref      ← 无圆角
RepeatButton   new, content, on_click, delay, interval, is_enabled                 ← 无圆角
```

**⇒ 这是第一个不一致源：同一个横排里，`Button` 能设圆角，`HyperlinkButton` / `RepeatButton` 不能。**

### 1.3 `CornerRadius` 属性 vs `resource_overrides`：两条互不相同的路径

reactor 有**两套**改圆角的手段，语义和可靠性不同：

1. **`corner_radius()`** → 直接写 WinUI 依赖属性 `Control.CornerRadius`。
   生成于 `src/generated.rs:618`，字段 `corner_radius: Property<CornerRadius>`（`src/generated.rs:568`），运行时经 `PropertyTarget::resolve`（`src/native/winui/mod.rs:58-105`）走 `Self::Generated` 分支 → `set_property`（`:112`）。
   **每拍重新下发**，声明即生效。

2. **`resource_overrides()`** → 往**元素自己的 `Resources` 字典**塞主题资源键。
   API：`crates/libs/reactor/src/element.rs:1679-1721`（`ResourceOverrides` / `ResourceValue`）。
   实现：`src/native/winui/mod.rs:1783-1810`（写入 `IFrameworkElement::Resources()`，并做增量增删）。
   **只对 3 个控件可用**（`winui.toml` 里声明了 `Resources` 属性的控件）：
   `Button`（声明 `winui.toml:86-88` → 生成 `src/generated.rs:684`）、
   `NavigationView`（声明 `winui.toml:612-616` → 生成 `src/generated.rs:2234`）、
   `ToggleButton`（声明 `winui.toml:843-846` → 生成 `src/generated.rs:2799`）。
   **`Border`、`TextBlock`、`ComboBox`、`TextBox`、`ContentDialog`、`Flyout` 都无法用。**

**注意**：`resource_overrides` 对"模板已解析过的主题资源"不可靠——宿主自己已经踩过并记录在案：
`D:\Projects\bili-rs\src\ui\kit.rs:337-344`（"模板的主题资源只解析一次并缓存……第一颗被选中的胶囊的粉色填充永远不消失"）。库侧的 `set_resource_style` 注释（`src/native/winui/mod.rs:489-514`）也说明样式类操作是"装饰"，失败只打日志不回滚。

**⇒ 结论：要"每拍都正确"的圆角，只有 `corner_radius()` 一条路；而它只存在于 `Button`/`ToggleButton`/`Border`。**

### 1.4 各控件圆角默认值对照表

数据源：`generic.xaml`（2.3.6）各 `Default*Style` 的 `CornerRadius` setter。

| 控件 | reactor 能否设圆角 | WinUI 默认 | 证据（generic.xaml 行） |
| --- | --- | --- | --- |
| `Button` | ✅ `corner_radius` | **4**（ControlCornerRadius） | `27637`（经 `8519` 的隐式样式） |
| `Button`（Accent 样式） | ✅ | 4 | `8893` |
| `Button`（Subtle 样式） | ✅ | 4 | `27731` |
| `ToggleButton` | ✅ | 4 | `27825`（`DefaultToggleButtonStyle`） |
| `RepeatButton` | ❌ | 4 | `28516`（`DefaultRepeatButtonStyle`） |
| `HyperlinkButton` | ❌ | 4 | `24924`（`DefaultHyperlinkButtonStyle`） |
| `Border` | ✅ `corner_radius` | 无默认（=0 直角） | — |
| `TextBox` | ❌ | **4** | `23826` |
| `ComboBox` | ❌ | **4** | `34610` |
| `AutoSuggestBox` | ❌ | 4 | `34512` |
| `ToolTip` | ❌（`ToolTip` 无属性入口） | 4 | `32274` |
| `CheckBox` | ❌ | 4 | `29334` |
| `RadioButton` | ❌ | 4 | `25008` |
| `ToggleSwitch` | ❌ | 4 | `26169` |
| `AppBarButton` | ❌ | 4 | `25262` |
| `DropDownButton` | ❌ | 4 | `19743` |
| `SplitButton` | ❌ | 4 | `19471` |
| `Slider`（轨道/滑块） | ❌ | 轨道 2 / 滑块 10 | `31936` / `31917` / `31918` |
| **`Flyout` presenter** | ❌ | **8**（OverlayCornerRadius） | `27598`（`DefaultFlyoutPresenterStyle`）/ `28072`（`FlyoutStyle`） |
| **`MenuFlyout` presenter** | ❌ | **8** | `17222` |
| **`ContentDialog`** | ❌ | **8**（OverlayCornerRadius） | `29699` |
| **`TeachingTip`** | ❌ | **8** | `19888` |
| `ProgressBar` / `NumberBox` / `InfoBar` | ❌ | 无 CornerRadius setter（模板自绘） | `DefaultProgressBarStyle` / `DefaultNumberBoxStyle` / `DefaultInfoBarStyle` |

**⇒ 弹出层（Flyout/MenuFlyout/ContentDialog/TeachingTip）统一 8px，普通控件统一 4px。这就是"卡片/浮层 8px、控件 4px"的割裂来源，也是宿主 `player.rs:6823-6831` 那段注释描述的用户观感。**

### 1.5 关键问题：为什么同一个操作栏里"有的圆角、有的直角"

**先看宿主实际用了什么元素**（`D:\Projects\bili-rs\src\window\player.rs`）：

| 界面位置 | 元素 | 圆角 | 证据（宿主） |
| --- | --- | --- | --- |
| 歌操作栏：点赞/投币/收藏/分享/稍后再看 | 裸 `Button::new()`（`style(Accent/Default)`） | **无 `corner_radius` → 4px** | `player.rs:8319-8407` |
| 控制条：播放/暂停 | `Button` + `.corner_radius(6.0)` + `resource_overrides(control_corner())` | **6px** | `player.rs:7109-7135` |
| 控制条：弹幕开关 | `ToggleButton` + `.corner_radius(6.0)` + 同上 | **6px** | `player.rs:7176-7183` |
| 控制条：发弹幕/样式/弹幕样式/全屏 | `Button` + `.corner_radius(6.0)` + 同上 | **6px** | `player.rs:7191-7204`、`7222-7236`、`7249-7257` |
| 控制条：**画质** | `Button::new().content(..).menu(..)`（`quality_combo`） | **无 → 4px** | `player.rs:7300-7303`、`7340-7353` |
| 控制条：**字幕** | `ComboBox`（库不支持圆角） | **4px** | `player.rs:7369-7381` |
| 控制条：**倍速** | `ComboBox`（库不支持圆角） | **4px** | `player.rs:7158-7168` |
| 控制条：音量 | `Slider` | 轨道 2 / 滑块 10 | `player.rs:7209-7215` |
| 评论排序 chip | `Border` + `.corner_radius(5.0)` | **5px** | `player.rs:9897-9911` |
| 字幕颜色预设 | `Border` + `.corner_radius(6.0)` | **6px** | `player.rs:7486-7507` |
| 分享/收藏浮窗遮罩 | `Border::new()`（无圆角） | **0（直角）** | `player.rs:8236-8253` |
| 封面播放按钮 | `Button` + `.resource_overrides(ControlCornerRadius=24)` | **24px** | `player.rs:6533-6556` |
| 全站卡片/胶囊 | `Border`/`kit::chip` | **8px** | `ui/kit.rs:382`、`437` |

宿主自报的圆角值分布（全仓 `corner_radius(` 统计）：`0, 1, 2, 3, 4, 5, 6, 8, 10, 12, 14, 16, 18, 24, 28.5, 32, 36` 共 **17 档**。

**差异的三个来源，按责任排序：**

1. **库侧（主因）**：`ComboBox` / `TextBox` / `Slider` 在 reactor 里**完全没有圆角入口**（`crates/tools/reactor/src/winui.toml:391-433`、`:1217-1244`、`:525-571` 都未声明 `CornerRadius`），也**没有 `resource_overrides`**（只有 3 个控件有）。
   ⇒ 控制条上 Button 被宿主调到 6px，而紧邻的 ComboBox 永远是 4px，**同一排必然不一致，宿主无解**。

2. **库侧（次因）**：`HyperlinkButton` / `RepeatButton` 也没有 `corner_radius`，从库侧看无法与 `Button` 对齐。

3. **宿主侧**：17 档硬编码圆角（1.5 节的分布表），没有 token 收敛；`kit::chip` 用 8、`sort_chip` 用 5、控制条用 6，同屏出现三种"圆角按钮"。

**宿主已经打过的补丁**（可作为"问题真实性"的旁证）：

```rust
// D:\Projects\bili-rs\src\window\player.rs:6823-6831
/// 控制条按钮的统一样式资源：圆角 8px。
///
/// WinUI 默认 `ControlCornerRadius` 只有 4px，控制条上一整排按钮看起来接近
/// 直角，与卡片/浮层（8-24px 圆角）风格割裂（用户反馈"这些控件怎么都变成
/// 直角了，而其他的控件则是圆角"）。
fn control_corner() -> ResourceOverrides {
    ResourceOverrides::new().set("ControlCornerRadius", CornerRadius::uniform(6.0))
}
```

注意它只覆盖了控制条上的 **Button**，`ComboBox`（画质/字幕/倍速）仍是 4px——**这条注释描述的抱怨在打了补丁之后依然成立**。

### 1.6 现在能不能做 / 怎么改库

**能做（宿主侧，今天即可）**：给所有 `Button` 显式 `.corner_radius(6.0)`，并把 `ComboBox` 换掉（见 5.2 的替代法）。**做不到根治**，因为 `ComboBox` 无入口。

**要做（库侧）— 新增"统一的形状 token"，三处改动：**

| 步骤 | 文件 | 具体改动 | 规模 |
| --- | --- | --- | --- |
| ① 给缺失控件补 `CornerRadius` 属性 | `crates/tools/reactor/src/winui.toml`：`ComboBox`（`:1217-1244` 块内）、`TextBox`（`:391-433`）、`AutoSuggestBox`（`:439-468`）、`PasswordBox`（`:470-493`）、`NumberBox`（`:495-523`）、`Slider`（`:525-571`）、`AppBarButton`（`:1440-1454`）、`DropDownButton`（`:1416-1424`）、`SplitButton`（`:1494-1502`）、`HyperlinkButton`（`:124-136`）、`RepeatButton`（`:138-152`） | 每处加 3 行：`[[control.property]]` + `name = "CornerRadius"` + `validation = "finite_non_negative"` | 小（纯声明，重新生成即可） |
| ② 给更多控件开放 `resource_overrides` | 同上，在 `resources` 相关 capability 上放开；参考 `Button` 的 `winui.toml:86-88`（`name = "Resources"` / `field = "resource_overrides"` / `adapter = "resource_overrides"`） | 每控件加 3 行 | 小 |
| ③ 全局形状 token（真正的根治） | `crates/libs/reactor/src/native/winui/app_shim.rs:60-67`（`install_xaml_controls_resources` 已经在往 `Application.Resources` 合并字典）+ `crates/libs/reactor/src/app/mod.rs`（`App::run` / `run_component` / `run_windows` 三个入口附近）新增公开 API，如 `App::theme_resources(ResourceOverrides)` | 在 `install_xaml_controls_resources` 之后追加一份用户字典（`Application.Resources().MergedDictionaries().Append(&dict)`），键写入 `ControlCornerRadius` / `OverlayCornerRadius` / `ControlStrokeThickness` 等 | 中 |

**③ 的价值**：一次把 `ControlCornerRadius` 从 4 改成 6，**全站所有控件**（Button/ComboBox/TextBox/Slider/CheckBox…）同步生效，宿主那 17 档硬编码可以全部删掉。这是唯一能"改库解决、不在客户端绕"的方案。

**是否涉及生成器输入**：①②**是**（改 `winui.toml`，跑 `tool-reactor` 重新生成）；③**否**（纯手写 Rust + 已有 WinRT 绑定，`bindings.txt` 里 `Microsoft::UI::Xaml::Application` 已在第 25 行）。

### 搜索词记录（第 1 节）

在 `crates/libs/reactor/src/{element,generated,reference}.rs`、`src/native/winui/{mod,generated,bindings}.rs`、`crates/tools/reactor/src/{winui.toml,bindings.txt,control_bindings.txt}` 中检索：
`corner_radius`、`CornerRadius`、`ControlCornerRadius`、`OverlayCornerRadius`、`ResourceOverrides`、`resource_overrides`、`ResourceValue`。
`ControlCornerRadius` / `OverlayCornerRadius` 在**库源码中合计只命中 1 次**，且是测试用例的键名（`crates/libs/reactor/src/core/pump/tests/resource_overrides.rs:10`），**不在任何实现或生成代码里** ⇒ **库自身不定义圆角默认值**，全部来自 WinUI 上游；库只提供"把某个键塞进元素 `Resources`"的通道。该测试同时固化了 `resource_overrides` 的语义：每次 update **整体替换**（`resource_overrides.rs:5-31`），去掉 `.resource_overrides(..)` 会真的清空键（`:33-40`）。

---

## 2. 图标能力

### 2.1 reactor 有没有图标元素

**结论：有 5 种，全部已生成可用。**

| 元素 | 声明 | 生成（struct / 方法） | 可用方法 |
| --- | --- | --- | --- |
| `SymbolIcon` | `crates/tools/reactor/src/winui.toml:1119-1123`（`capabilities=["layout"]`，属性 `Symbol`） | `src/generated.rs:3736` / `:3744` | `new`, `symbol(Symbol)`, `width/height/margin/opacity/alignment` |
| `FontIcon` | `winui.toml:1134-1139`（属性仅 `Glyph`） | `src/generated.rs:3812` / `:3820-3827` | `new`, `glyph(String)`, `glyph_optional` |
| `ImageIcon` | `winui.toml:1125-1131`（`Source`，`adapter="image_uri"`） | `src/generated.rs`（`pub fn source` @ `:3771`） | `new`, `source`, `source_file`, `source_data`, `source_optional` |
| `BitmapIcon` | `winui.toml:1141-1150`（`UriSource`, `ShowAsMonochrome`） | `src/generated.rs`（`uri_source` @ `:3854`，`show_as_monochrome` @ `:3874`） | `new`, `uri_source`, `show_as_monochrome` |
| `PathIcon` | `winui.toml:1152-1158`（`Data`，`adapter="path_data"`） | `src/generated.rs`（`data` @ `:3901`） | `new`, `data(String)` |
| `AnimatedIcon` | `winui.toml:2011-2013`（`capabilities=["layout"]`，无属性） | `src/generated.rs:6723` | **只有 `new()`** —— ⚠️ 不能设 `Source`/`FallbackIconSource`，**实际不可用** |

### 2.2 能否在 Button 里放纯图标内容？支持 `Symbol` 吗？

**结论：能，而且有现成便捷 API。**

- 通用做法：`Button::new().content(SymbolIcon::new().symbol(Symbol::Share))`。
  `Button::content(impl Into<View>)`（`src/generated.rs`，见 1.2 方法表），`SymbolIcon` 经 `impl From<SymbolIcon> for View` 转换。
- 专用做法：`CommandBarCommand::button_with_icon(key, label, Symbol)`
  → `crates/libs/reactor/src/element.rs:839-847`（`pub fn button_with_icon(key, label, icon: Symbol)`），
  字段 `icon: Option<Symbol>` 见 `element.rs:815-825` 的 `CommandBarCommand::Button`。
  渲染于 `src/native/winui/mod.rs:540-596`（`build_command_bar_element`）。
- `AppBarButton` 自带图标槽：`AppBarButton::icon(impl Into<View>)` + `AppBarButton::label(String)`
  （`src/generated.rs:4807`（icon）/ `:4787`（label），struct @ `:4776`）。

**`Symbol` 枚举**：`crates/libs/reactor/src/generated.rs:211-408`，`#[non_exhaustive]`，共 **197 个变体**。
对本宿主有用的映射（已逐个核对存在于枚举中）：

| 宿主需求 | 可用 Symbol |
| --- | --- |
| 分享 | `Symbol::Share` |
| 复制链接 / 精确分享 | `Symbol::Copy`、`Symbol::Link` |
| 点赞 / 取消赞 | `Symbol::Like`、`Symbol::Dislike`、`Symbol::LikeDislike` |
| 收藏 / 取消收藏 | `Symbol::Favorite`、`Symbol::UnFavorite` |
| 稍后再看 | `Symbol::Clock`、`Symbol::Bookmarks`、`Symbol::Tag` |
| 全屏 | `Symbol::FullScreen`、`Symbol::BackToWindow` |
| 播放 / 暂停 / 停止 | `Symbol::Play`、`Symbol::Pause`、`Symbol::Stop` |
| 音量 / 静音 | `Symbol::Volume`、`Symbol::Mute`、`Symbol::Audio` |
| 设置 | `Symbol::Setting`（注意是 `Setting` 不是 `Settings`） |
| 评论 | `Symbol::Comment` |
| 更多 | `Symbol::More` |
| 下载 | `Symbol::Download` |
| 刷新 | `Symbol::Refresh` |
| 删除 | `Symbol::Delete` |
| 编辑 | `Symbol::Edit` |
| 上一/下一个 | `Symbol::Previous`、`Symbol::Next` |
| 投币 | **无对应**（枚举里没有货币语义，需 `FontIcon` glyph 或 `Symbol::Calculator` 凑） |

### 2.3 系统图标字体是否可见/可用

**结论：可用，且是 `SymbolIcon`/`FontIcon` 的默认字体。**

- 资源定义：`generic.xaml:23`（另 `:3653`、`:5632`）
  `<FontFamily x:Key="SymbolThemeFontFamily">Segoe Fluent Icons,Segoe MDL2 Assets</FontFamily>`
- reactor 侧通过 `FontIcon` 模板的 `{ThemeResource SymbolThemeFontFamily}` 取用；`generic.xaml:8790/8797/8804` 有 `FontIcon ... FontFamily="{ThemeResource SymbolThemeFontFamily}"` 的实例（WinUI 自身用法）。

**推荐 API 示例（本宿主可直接用）：**

```rust
use windows_reactor::*;

// 纯图标按钮（分享）
Button::new()
    .content(SymbolIcon::new().symbol(Symbol::Share))
    .corner_radius(6.0)
    .on_click(cx.message(PlayerMsg::SetShareOpen(true)));

// 自定义图标字体 glyph（投币等枚举里没有的）
FontIcon::new().glyph("\u{E8C7}");   // 具体码位查 https://learn.microsoft.com/windows/apps/design/style/segoe-fluent-icons-font

// 路径图标（矢量，任意形状）
PathIcon::new().data("M 0,0 L 10,10");
```

### 2.4 有没有只有图标的按钮控件 / ToolTip

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| `AppBarButton` | ✅ 有，`.icon(..)` + `.label(..)`，可只给 icon | `src/generated.rs:4776`（struct）、`:4807`、`:4787`；`winui.toml:1440-1454`。可放进 `CommandBar::primary_commands` / `secondary_commands`（`element.rs` 的 `CommandBar` / `CommandBarCommand`） |
| `CommandBarCommand::button_with_icon` | ✅ 有 | `src/element.rs:839` |
| **`IconButton`** | ❌ **不存在**（WinUI 也没有这个控件名） | 搜索 `IconButton` 零命中 |
| `ToolTip` / `ToolTipService` | ✅ 有（声明式封装） | `src/element.rs:563-616`：`TooltipPlacement{Top,Bottom,Left,Right,Mouse}`（`:564-572`，`Default=Top`）、`Tooltip::text/rich/placement`、`TooltipExt::tooltip/tooltip_with`。原生实现 `src/native/winui/mod.rs:3016-3042`（走 `ToolTipService::SetToolTip` + `SetPlacement`）。`winui.toml:1599-1602`（`placement = "tooltip_attachment"`） |
| `Tooltip` + `Flyout` 同时挂同一个按钮 | ❌ **不支持** | `src/core/pump/tests/flyouts.rs:249-258`：`Button.flyout("Inner").tooltip("Outer")` → `PumpError::StructureUnsupported`（"nested owned attachments"） |
| `CanDrag` / `AllowFocusOnInteraction` 等 ToolTipService 附加属性 | ❌ 未暴露 | 搜索 `ToolTipService` 在 `element.rs` 只出现在原生实现侧 |
| `AutomationProperties.Name`（图标按钮无障碍必需） | ✅ 有 | `src/element.rs:3246-3274`：`AutomationExt::automation_name/automation_id/automation_heading_level`。⚠️ 宿主 `ui/kit.rs:346-349` 的注释说"reactor 没有暴露 AutomationProperties.Name"**已过时**，该能力现已存在 |

### 2.5 结论：用纯图标按钮替换中文文案按钮，现在能做到吗

**能，但缺三样东西，缺的都不是硬阻塞：**

| 缺口 | 影响 | 库内证据 | 改法 |
| --- | --- | --- | --- |
| **① 图标尺寸/颜色不可控** | `FontIcon` 只能设 `glyph`，`SymbolIcon` 只能设 `symbol`；两者都**没有** `font_size` / `font_family` / `foreground`。图标只能拿到默认大小（外层 `width/height` 只裁剪不会缩放），无法做"14px 小图标 / 20px 大图标 / 换色"。 | `winui.toml:1119-1139`（两个块都只有一个属性）；`src/generated.rs:3744`（symbol）、`:3820`（glyph）是全部方法 | **小改**：`winui.toml` 的 `FontIcon`(1134-1139) 与 `SymbolIcon`(1119-1123) 块各加 `FontFamily`(adapter 已存在，见 `schema.rs:143`)、`FontSize`(validation `finite_positive`)、`Foreground`(`theme_style = true`)。**涉及生成器输入：是** |
| **② `AnimatedIcon` 只有 `new()`** | 不能做动效图标（如 WinUI 官方的播放/暂停 morph 动画） | `src/generated.rs:6723-6742`；`winui.toml:2011-2013` 无属性 | 小改（加 `Source` / `FallbackIconSource` 属性声明），但依赖 `AnimatedVisualSource` 的构造，实际收益低。**建议本轮不做** |
| **③ `Symbol` 无货币/硬币语义** | "投币"找不到贴切图标 | `src/generated.rs:212-408` 全枚举里无 Coin/Currency 语义 | 用 `FontIcon::glyph` 打码位，或用 `PathIcon::data` 自绘。**无需改库** |

**给宿主的落地路径**：`Button::new().content(SymbolIcon::new().symbol(Symbol::Share)).automation_name("分享")` 替代 `"🔗 {count}"`。emoji（👍/⭐/🔗）目前靠 `est_btn_w`（`player.rs:9990-10004`）按 `>= 0x1F000` 判 20px 宽来估算——换成 `SymbolIcon` 后估算表必须同步改，否则浮窗锚点误差会变大（见第 3 节）。

### 搜索词记录（第 2 节）

`FontIcon`、`SymbolIcon`、`ImageIcon`、`BitmapIcon`、`PathIcon`、`AnimatedIcon`、`Glyph`、`Symbol`、`FontFamily`、`FontSize`、`Segoe`、`IconButton`、`ToolTip`、`ToolTipService`、`AutomationName`、`AutomationProperties`。
- `Segoe` 在库源码 0 命中（字体名只在上游 `generic.xaml` 里）；`IconButton` 全链 0 命中；`AnimatedIcon` 只在 `winui.toml`/`control_bindings.txt`/`generated.rs` 各 1 处出现。

---

## 3. 弹出层与定位

### 3.1 reactor 的弹层 API 全景

| 类型 | 归属 | API | 证据 |
| --- | --- | --- | --- |
| `Flyout`（普通浮出层） | `element.rs` 手写封装（**不是**生成的控件结构体） | `Flyout::text(String)` / `Flyout::rich(View)` / `Flyout::placement(FlyoutPlacement)`；`FlyoutExt::flyout(String)` / `flyout_with(Flyout)` | `src/element.rs:638-680` |
| `Menu`（MenuFlyout） | 同上 | `Menu::new(items, on_label_clicked)`；`MenuExt::menu(Menu)` | `src/element.rs:682-808`（`MenuItem` 683-709，`MenuExt` 804） |
| `CommandBarFlyout` | 同上 | `CommandBarFlyout::new(primary, secondary, on_label_clicked)`；`CommandBarFlyoutExt::command_bar_flyout(..)` | `src/element.rs:910-942` |
| `ContentDialog` | 生成控件 | `ContentDialog::new().title().content().primary_button_text().is_open(bool).on_closed(..)` | `src/generated.rs:5304`；`winui.toml:1604-1631`；原生 `src/native/winui/content_dialog.rs` |
| `TeachingTip` | 生成控件 | `TeachingTip::new().title().subtitle().preferred_placement(TeachingTipPlacementMode).is_open(..).on_closed(..)` | `src/generated.rs:4579`；`winui.toml:1382-1413` |
| `ToolTip` | 手写封装 | 见 2.4 | `src/element.rs:563-616` |
| `ViewKind::ContentDialog { dialog, open }` | 引擎内部 | 关闭走 `is_open(bool)` 受控属性 | `src/element.rs:532-535` |

### 3.2 能不能把弹层锚定到具体元素？支持哪些 `FlyoutPlacementMode`？

**结论：可以，但「锚定目标」被硬性限制为 `Button` / `SplitButton` 两类元素。其他元素一律运行时报错。**

`FlyoutPlacement` 共 **14 个变体**（`src/element.rs:618-636`），`default = Top`（`:621`）：

```
Top(默认), Bottom, Left, Right, Full,
TopEdgeAlignedLeft, TopEdgeAlignedRight,
BottomEdgeAlignedLeft, BottomEdgeAlignedRight,
LeftEdgeAlignedTop, LeftEdgeAlignedBottom,
RightEdgeAlignedTop, RightEdgeAlignedBottom,
Auto
```

映射到 WinUI `FlyoutPlacementMode` 的实现在 `src/native/winui/mod.rs:3084-3115`（1:1 全量映射，无丢失）。

**是相对元素还是相对鼠标？——相对元素。**
挂载方式是 `Button.SetFlyout(&flyout)` / `SplitButton.SetFlyout(&flyout)`：

```rust
// crates/libs/reactor/src/native/winui/mod.rs:3071-3079
let flyout = bindings::Flyout::new().map_err(native_error)?;
match &target_handle {
    Handle::Button(target) => target.SetFlyout(&flyout),
    Handle::SplitButton(target) => target.SetFlyout(&flyout),
    _ => return Err(RuntimeError::UnsupportedKind),      // ← 关键
}
```

WinUI 的 `Button.Flyout` 语义就是"锚定到该按钮"（打开时按钮即 anchor，`Placement` 相对按钮边界，含 `EdgeAligned*` 对齐变体）。**reactor 没有暴露 `FlyoutBase::ShowAt(element)`，所以没有"相对鼠标"或"相对任意元素"的路径。**（`bindings.txt` 只有 `Microsoft::UI::Xaml::Controls::Flyout::CreateInstance` @ `:33` 与 `IButton::put_Flyout` @ `:35`；搜索 `ShowAt` 在 `bindings.txt` 零命中。）

**测试固化的事实**（`src/core/pump/tests/flyouts.rs`，这是最硬的行为契约）：

| 测试 | 行号 | 断言 |
| --- | --- | --- |
| `mounts_and_updates_text_without_target_or_attachment_churn` | `:21-58` | 默认 placement 是 `FlyoutPlacement::Top`（`:33`） |
| `applies_bottom_placement_and_replaces_or_removes_attachment` | `:60-93` | 去掉 `.flyout(..)` 会真的卸载 |
| `rejects_non_button_and_nested_owned_attachments` | `:241-259` | `TextBlock::new().flyout("Content")` → **`Err(PumpError::StructureUnsupported)`**（`:243-247`） |
| 同上 | `:249-258` | `Button.flyout(..).tooltip(..)` → `StructureUnsupported`（一个元素只能挂**一个** owned 附件） |
| `split_button_supports_rich_flyout_content` | `:261-284` | `SplitButton` 支持富内容 flyout（内容根是 `Button`） |

**`Menu`（MenuFlyout）的锚定目标**（`src/native/winui/mod.rs:3134-3206`）：
`Button` → `OwnedMenuKind::ButtonFlyout`（`:3143`）；`DropDownButton` → `DropDownButtonFlyout`（`:3146-3149`）；`MenuBarItem` → `MenuBarItem`（`:3152-3161`）。

**`CommandBarFlyout` 的锚定目标**（`:3211-3253`）：只接受 `IButton`（`.cast::<IButton>()`）。

### 3.3 宿主"分享"弹窗为什么会飞到很远的位置

**先看宿主的真实实现**（不是 `Flyout`，是手搓 overlay）：

| 关键点 | 宿主位置 | 内容 |
| --- | --- | --- |
| 锚点状态 | `player.rs:987`、`:1316` | `popup_anchor_x: Rc<Cell<(f64, f64)>>` —— 一个手工缓存 `(fav_x, share_x)` 的二元组 |
| 写入锚点 | `player.rs:8366-8378`（收藏）、`:8384-8396`（分享） | **只在 `on_click` 里写**，且写的是 `cur_fav_x` / `cur_share_x` |
| 锚点值怎么来 | `player.rs:8258-8263` | `like_w + coin_w + 16.0` / `+ fav_w + 24.0`，其中每个 `*_w` 都来自 `est_btn_w(label)` |
| `est_btn_w` | `player.rs:9986-10004` | **按字符宽度估算**：emoji(>=0x1F000) 记 20px、CJK(>=0x2E80) 记 14px、其他 8px，再加固定 `PAD = 26.0`。自带注释"误差 ~10px" |
| 定位方式 | `player.rs:8290-8303` | `Border::new().vertical_alignment(Bottom).horizontal_alignment(Left).margin(Thickness::new(anchor_x, 0, 0, INFO_AREA_H - 40.0))` —— **相对左列的左边缘 + 底部的一个绝对偏移** |
| 承载结构 | `player.rs:8444-8458` | `popup_layer` 是一个单格 `Grid`，`grid_row_span(2)` 覆盖左列（视频 + 操作栏） |
| 放进网格 | `player.rs:5826` | `positioned(popup_layer, 0, None, Some(0), Some(2))`（宿主自定义 helper，`player.rs:9776-9797`） |
| 遮罩 | `player.rs:8236-8253` | `Border` + 半透明黑 + `on_pointer_released` |

**库侧归因（为什么"落错"）——三条，都在库的能力边界上：**

1. **无法把 flyout 锚到按钮之外的锚点，也无法把 flyout 从声明树里"外提"到浮层 Grid。**
   reactor 的 `FlyoutExt` 一旦用上就**必须挂在 `Button`/`SplitButton` 自身**（`:3072-3076`），而宿主需要的是"弹层出现在操作栏上方的一整个自定义面板（多行、可滚动、带标题）"，并且点击遮罩关闭、与另一个面板互斥。
   ⇒ 宿主选择手搓 overlay 是**在现有 API 下的合理退路**，不是偷懒。

2. **没有任何"读取元素实际布局位置"的能力。** 库只暴露了一个尺寸观测点：`Slider::on_size_changed`（`src/generated.rs:2079`；声明在 `winui.toml:561-568`，注释专门写"宿主要在进度条轨道上叠自绘 tooltip / 缓存条，必须知道控件的真实宽度"）。
   `Border` / `Button` / `Grid` **都没有 `on_size_changed`，更没有 `on_position_changed` / `ActualOffset` / `TransformToVisual`**。
   ⇒ 宿主只能 `est_btn_w` 猜。锚点 x 是**渲染前的旧快照**：按钮文案会变（`"⭐ 789"` ↔ `"★ 已收藏 123"` ↔ `"操作中…"` ↔ `"失败: …"`，见 `action_btn_label` 实现 `player.rs:9852-9864`），锚点却只在点击那一次写入。窗口缩放、竖排折行、字体变化后**锚点永不刷新**。

3. **没有响应式布局机制兜住窄窗口**（详见第 4 节）。窗口变窄时横向 `StackPanel`（`player.rs:8314-8316`，`spacing 8.0`）不换行、被挤出的按钮不可见，而估算出的 x 仍指向旧位置 ⇒ **视觉上就是"弹窗飞到很远的地方"**。

**补充：宿主自己记录过另一条相关坑**（`player.rs:812-816`、`7287-7296`）：`Menu` 的相等性依赖 `Callback` 的 `Rc::ptr_eq`，渲染期现造闭包会让 `engine` 无条件 `revision += 1` → 原生侧 `SetFlyout(None)` 后**重建 MenuFlyout** → "菜单刚弹出就被自己关掉"。这是**库侧 API 形状**导致的陷阱（`Menu` 的相等性依赖回调身份），宿主踩过一次。

### 3.4 有没有 `Popup` / `Canvas.ZIndex` / 绝对定位叠加层

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| **`Popup`** | ❌ **不存在** | 搜索 `Popup` 在 `element.rs` / `generated.rs` / `winui.toml` / `bindings.txt` / `control_bindings.txt` 全部零命中。WinUI 的 `Popup`/`Popup`+`PopupThemeTransition` 未纳入 |
| **`Canvas.ZIndex` / `ZIndex`** | ❌ **不存在** | 全链零命中。堆叠顺序只能靠 **children 顺序**（后画的在上面）——宿主正是这么做的：`player.rs:8439-8448` 注释"z：浮窗 > 遮罩 > 视频/操作栏" |
| **`Canvas` 绝对定位** | ✅ **存在** | `Canvas` 控件：`winui.toml:1752-1754`（`capabilities=["layout","children"]`），`src/generated.rs:5766`（struct，children 由 `ChildrenControl` 提供，`element.rs:3050-3067`）。附加属性：`CanvasChildExt::canvas_left(f64)` / `canvas_top(f64)`（`src/element.rs:3221-3244`）。绑定：`bindings.txt:28`（`Canvas::{LeftProperty, SetLeft, SetTop, TopProperty}`）。原生写入：`src/native/winui/grid.rs:49`、`:122` |
| **`RelativePanel` 相对定位** | ⚠️ **半残** | `RelativePanelChildExt` 只有 6 个**对齐**方法：`relative_align_{left,top,right,bottom,horizontal_center,vertical_center}`（`element.rs:3163-3219`）。**没有** `SetRightOf` / `SetBelow` / `SetAlignLeftWith` 等"相对兄弟元素"的附加属性。`RelativePanel` 结构体本身只有 `new()`（`src/generated.rs:5732`） |
| **`GridChildExt`** | ✅ | `grid_row` / `grid_column` / `grid_row_span` / `grid_column_span`（`element.rs:3093-3133`），要求 `T: LayoutControl`。⚠️ **`View` 不实现 `LayoutControl`** —— 这是宿主必须写 `positioned()` 包装函数的原因（`player.rs:9767-9775`） |
| `AutomationExt` | ✅ | `element.rs:3246-3274` |

**⇒ 现在做"绝对定位叠加层"是可行的**：`Canvas` + `canvas_left/canvas_top`（以 Canvas 左上角为原点）+ children 顺序控制 z。宿主目前用的是 `Border::margin` + `HorizontalAlignment::Left` 近似，等价但可读性/精度更差，且没有 z 控制。

### 3.5 修复方案

**宿主侧（今天可做，不依赖库变更）：**

1. **把 x 锚点从"估算"改成"真测量"**：库唯一能报尺寸的是 `Slider`。变通办法是用一个 `width(0.0)` 的隐形 `Slider` 当"尺子"贴在按钮旁边（丑，不推荐），或
2. **改成不与按钮水平对齐**：把面板改为相对**操作栏整体**定位（例如整条操作栏上方居中，或固定在左列左侧 0 处），彻底放弃"贴着分享按钮"的诉求。这是不改库前提下唯一稳的做法。

**库侧（推荐，用户明确要求"能改库就改库"）：**

| 方案 | 改动点 | 规模 | 涉及生成器输入 |
| --- | --- | --- | --- |
| **A. 让 `Flyout` 支持任意锚点元素** | ① `bindings.txt` 增行：`Microsoft::UI::Xaml::Controls::Primitives::FlyoutBase::{ShowAt, Hide, add_Opened, add_Closed, SetPlacement}` 与 `Controls::Primitives::FlyoutBase::CreateInstance`；② `src/native/winui/mod.rs:3071-3079` 的 `match` 增 `_ => FlyoutBase::ShowAt(elem)` 分支（需要一个"显式开关"状态，而不是仅靠 `Button.Flyout`）；③ `src/element.rs:667-680` 的 `FlyoutExt` 增加 `into_tree` 语义（脱离按钮） | **中** | **是** |
| **B. 新增通用元素几何观测**（更通用，一次解决"锚点"和"响应式"两个问题） | ① `winui.toml` 给 `Border`/`Grid`/`StackPanel`/`Button` 等加 `SizeChanged` 事件（照抄 `Slider` 的 `winui.toml:561-568`：`property="NewSize"`, `value_field="width"`，**再加 `value_field="height"` 的第二个事件**或改成一次给整对）；② 新增 `PositionChanged`（WinUI 有 `UIElement.TransformToVisual`，但更简单的是 `LayoutUpdated`）；③ 在 `element.rs` 增加 `LayoutChildExt::on_size_changed(...)` blanket impl（`LayoutControl` 已存在，`element.rs:2842`） | **中** | **是** |
| **C. 新增 `ZIndex`** | ① `bindings.txt` 加 `Canvas::{ZIndexProperty, SetZIndex, GetZIndex}`；② `element.rs:2241-2260` 的 `ElementState` 加 `z_index: Option<i32>`；③ 新 `pub trait`（照 `GridChildExt` 的写法，`element.rs:3093-3133`）；④ `element.rs:3352-3424` 的 visit 链加一条；⑤ `src/generated.rs:17434` 的 `PropertyId` 是生成的——`ZIndex` 需在 `winui.toml` 以附加属性形式声明；⑥ `src/native/winui/mod.rs:64-104` 的 `resolve` 加 `PropertyId::ZIndex => Self::Attached(...)`；⑦ `src/native/winui/grid.rs:49` 的 `set_attached` 加分支 | **中** | **是** |
| **D. `TeachingTip` 补 `Target`** | `winui.toml:1382-1413` 加 `[[control.property]] name = "Target"`（`adapter = "inspectable_element"` 之类，需在 `schema.rs:112-155` 的 `PropertyAdapter` 枚举新增变体）+ 原生 setter | **小-中** | **是** |

**排序建议**：**B > A > C > D**。
B 的投入产出比最高——它同时解决"弹窗锚点"和"响应式布局"两个用户抱怨，而且 `Slider` 已经跑通了 `SizeChanged` 的完整链路（声明 → 生成 → 事件派发），照抄即可。

### 搜索词记录（第 3 节）

`Flyout`、`MenuFlyout`、`Popup`、`ContentDialog`、`TeachingTip`、`Placement`、`show_at`、`ShowAt`、`anchor`、`ZIndex`、`z_index`、`CanvasLeft`、`canvas_left`、`TransformToVisual`、`ActualOffset`、`LayoutUpdated`、`SizeChanged`。
- `Popup` / `ShowAt` / `ZIndex` / `TransformToVisual` / `ActualOffset` / `LayoutUpdated` 全链 0 命中。
- `SizeChanged` 仅在 `winui.toml:561-568`（Slider）出现 1 次。

---

## 4. 布局与响应式

### 4.1 `Grid` 的 `ColumnDefinitions` 支持哪些尺寸模式

**结论：只有 3 种：`Auto` / `Pixel(f64)` / `Star(f64)`。没有 `MinWidth` / `MinHeight` 模式。**

- 类型：`pub enum GridLength { Auto, Pixel(f64), Star(f64) }` + `const GridLength::STAR`
  → `public-api.txt:121-127`；定义在 `src/element.rs`/`src/generated.rs`（`ElementState` 附近）。
- API：`Grid::rows(impl IntoIterator<Item = GridLength>)` / `Grid::columns(..)` + `_optional` 变体
  → 生成自 `winui.toml:361-363`（`capabilities = ["layout","children","grid_definitions","reference"]`）；
  宿主用法示例 `player.rs:5814`（`[GridLength::Star(1.0), GridLength::Pixel(400.0)]`）、`:5807`（`Pixel(0.0)` 折叠列）。
- 空间：`Grid::row_spacing(f64)` / `column_spacing(f64)` → `winui.toml:364-368`。
- 附加强制：`GridChildExt`（`element.rs:3093-3133`）。
- **WinUI 的 `RowDefinition.MinHeight` / `ColumnDefinition.MinWidth` 未暴露**：`winui.toml` 的 `Grid` 块（`:361-387`）只有 `RowSpacing` / `ColumnSpacing` / `KeyboardAccelerators` / `Background` / `IsHitTestVisible`；搜索 `MinWidth` / `MinHeight` 在 `Grid` 声明块零命中（`bindings.txt` 里也没有 `RowDefinition`/`ColumnDefinition` 的 Min 属性，只有 `ColumnDefinition::{get_Width, put_Width}` @ `:37`）。

⇒ **星列可以被压到 0**，这是宿主 `col1`（进度条）在窄窗口消失的直接机制（`player.rs:7269-7272` 的三列 `[Auto, Star, Auto]`）。

### 4.2 `AdaptiveTrigger` / `VisualStateManager`

**结论：完全不存在。这是本审计中最彻底的"零命中"。**

| 关键词 | `src/*.rs` | `winui.toml` | `bindings.txt` | `control_bindings.txt` |
| --- | --- | --- | --- | --- |
| `AdaptiveTrigger` | **0** | 0 | 0 | 0 |
| `VisualStateManager` | **0** | 0 | 0 | 0 |
| `VisualState` | **0** | 0 | 0 | 0 |
| `StateTrigger` | **0** | 0 | 0 | 0 |
| `SetStateTriggers` | **0** | 0 | 0 | 0 |

（检索文件：`src/element.rs`、`src/generated.rs`、`src/reference.rs`、`src/native/winui/mod.rs`、`src/core/pump/planner/{view,element}.rs` + 三个生成器输入。）

### 4.3 现有的"响应式"手段

**结论：有，但不是 `VisualStateManager`，而是"窗口尺寸事件 + 条件渲染"。**

| 手段 | API | 证据 |
| --- | --- | --- |
| **窗口客户区尺寸观测** | `ViewContext::on_window_size(impl IntoPayloadCallback<WindowSize>)` | `src/core/component/mod.rs:1182-1186`（文档注释："Declares a queued client-size observation for the owning window."）；字段 `window_size_observation` @ `:1170`。`WindowSize { width: f64, height: f64 }`（DIP） |
| 窗口外观声明 | `ViewContext::window_visuals(WindowVisuals)` | `src/core/component/mod.rs:1206-1208` |
| 窗口约束 | `WindowVisuals::constraints(WindowConstraints { min_width, min_height, max_width, max_height })` | `public-api.txt:2961-2981` |
| 标题栏/框架 | `ViewContext::window_frame(title, content)` | `src/core/component/mod.rs:1193-1204`（`Grid` Auto 行 `TitleBar` + STAR 行内容） |
| 单元素尺寸观测 | **仅 `Slider`**：`on_size_changed(Callback<f64>)` | `src/generated.rs:2079`；声明 `winui.toml:561-568` |
| 指针/滚轮 | `Border::on_pointer_*`、`Grid::on_pointer_wheel_changed` | `winui.toml:247-278`（Border）、`:385-387`（Grid） |

⚠️ **一个宿主已知的硬约束**（`src/window/up.rs:1183-1189` 注释）：**同一窗口的 `on_window_size` 只允许注册一次**，重复注册会 `DuplicateWindowSizeObservation` 并**直接终止进程**。这是使用该 API 时必须注意的（多窗口/根组件 vs 子组件分工）。

**宿主现状**：`src/app.rs:1098` 注册了 `cx.on_window_size(...)`（用于主窗口），但 **`src/window/player.rs` 没有任何窗口尺寸分支**——播放页对窗口宽度完全无感。

### 4.4 `StackPanel` / `WrapPanel` / `ScrollViewer`

| 控件 | 状态 | API | 证据 |
| --- | --- | --- | --- |
| `StackPanel` | ✅ | `orientation(Orientation)`、`spacing(f64)`、`padding(Thickness)`、`is_hit_test_visible(bool)`、`on_tapped`、`children`/`keyed_children` | `winui.toml:322-339`；`src/generated.rs`（方法表见 1.2） |
| **`WrapPanel`** | ❌ **不存在** | 全链 0 命中 | — |
| `VariableSizedWrapGrid` | ✅（**最接近 WrapPanel 的替代**） | `item_width(f64)`（`validation=finite_positive`）、`item_height(f64)`、`maximum_rows_or_columns`、`orientation`；`WrapGridChildExt::wrap_grid_{row,column}_span` | `winui.toml:342-357`；`src/generated.rs:1370`；`element.rs:3137-3160` |
| **`ItemsWrapGrid`** | ❌ 不存在 | 搜索 `ItemsWrapGrid` 零命中（`ItemsRepeater` 有，但没有 wrap layout 适配器） | — |
| `ScrollViewer` | ✅ | `horizontal_scroll_bar_visibility(ScrollBarVisibility)`、`vertical_scroll_bar_visibility(..)`、`on_view_changed`、`element_ref` | `winui.toml:940-951`；`src/generated.rs:3180` |
| `ScrollView`（新控件） | ✅ | 同上（`winui.toml:954-962`） | `src/generated.rs` |

**⇒ 横向滚动是暴露的**（`ScrollViewer::horizontal_scroll_bar_visibility`），可用于"控制条放不下就横向滚"的兜底方案。

`VariableSizedWrapGrid` 的限制：**单元格尺寸是固定值**（`item_width` / `item_height` 是单个 f64，全网格统一），所以适合"等宽卡片折行"，**不适合"宽度不一的按钮折行"**。这是它不能直接当 `WrapPanel` 用的原因。

### 4.5 一个"控件太多、窄窗口放不下"的控制条该怎么做

宿主控制条现状（`player.rs:7269-7272` + `7138-7258`）：
`Grid` 三列 `[Auto, Star(1.0), Auto]`，col0 = 播放/暂停按钮，col1 = 进度条（`Slider` + 自绘 tooltip + 缓存条叠层），col2 = 一个横向 `StackPanel`，里面依次是：时间文本、倍速 `ComboBox`、弹幕 `ToggleButton`、发弹幕 `Button`、音量 `Slider(width(100))`、画质 `Button`(菜单)、字幕 `ComboBox`、样式 `Button`、弹幕样式 `Button`、全屏 `Button`。

**可行方案清单（按"现在能不能做"分组）：**

| # | 方案 | reactor 现有能力够吗 | 需要补的库能力 | 说明 |
| --- | --- | --- | --- | --- |
| **① 分级隐藏（宽窗口全显，窄窗口隐藏低优先项）** | ✅ **能** | 只需 `cx.on_window_size`（`component/mod.rs:1182`）+ 状态字段 + `if` 分支（不渲染 vs 渲染）。⚠️ 注意注册唯一性约束（4.3） | 无 | **最推荐**。低优先项：弹幕样式、字幕样式、画质文字档位；高优先：播放/暂停、进度、音量、全屏 |
| **② 折叠进"更多"菜单** | ✅ **能** | `Menu` + `MenuExt::menu`（`element.rs:804`）挂在 `Button` 上；菜单项点击回 `label`（宿主已踩过 label/key 的坑，`player.rs:7283-7296`） | 无（但 `Menu` 不支持图标，见下） | ⚠️ `MenuItem` 只有 `label: String`（`element.rs:683-709`），**没有图标字段**，所以"更多"菜单里只能放文字 |
| **③ 横向滚动兜底** | ✅ **能** | `ScrollViewer::horizontal_scroll_bar_visibility(Auto)`（`winui.toml:943-944`）包住控制条 | 无 | 可用，但小窗口下体验一般（滚轮被音量 Slider 吞掉） |
| **④ 折行（按钮换到第二行）** | ⚠️ **半能** | `VariableSizedWrapGrid`（固定单元格尺寸，见 4.4）——**宽度不一的按钮会互相挤压**；或手动按窗口宽度把同一组 `View` 拆成两个 `StackPanel` 放进两行 | **「按容器宽度自适应」缺一个元素级尺寸观测**（B 方案，见 3.5） | 用 `on_window_size` 近似可行（窗口宽 ≠ 容器宽，但控制条宽度 ≈ 窗口宽 − padding，足够） |
| **⑤ 用 `Canvas` 绝对摆放** | ✅ 能但不推荐 | `CanvasChildExt::canvas_left/canvas_top`（`element.rs:3221-3244`） | 无 | 失去自动布局的所有好处 |
| **⑥ `VisualStateManager` + `AdaptiveTrigger`** | ❌ **不能** | — | 需在 `winui.toml` 声明 `VisualStateManager`/`VisualStateGroup`/`VisualState`/`AdaptiveTrigger`/`StateTriggerBase`，并在 `bindings.txt` 加 `VisualStateManager::{SetState, GoToState, add_CurrentStateChanged}` 等；还要一套"状态名 → 属性改写"的声明式绑定层（reactor 目前只有"视图 diff"这一种状态机制，VSM 是与其正交的第二套机制） | **大**。reactor 的心智模型是"状态驱动重建视图"，VSM 是"状态驱动的属性集合切换"。**建议不做**，用 `on_window_size` + 条件渲染达到同样效果 |

### 4.6 结论

- **`Grid` 的尺寸模式只有 `Auto`/`Pixel`/`Star`，星列能被压到 0，没有 `MinWidth` 保护** —— 这是宿主控制条进度条在窄窗口消失的机制（`player.rs:7269-7272`）。
- **`AdaptiveTrigger` / `VisualStateManager` 完全不存在**（0 命中，5 个关键词）。
- **但"响应式"本身是可做的**：`cx.on_window_size`（`component/mod.rs:1182-1186`）+ 条件渲染，宿主主窗口已经在用（`app.rs:1098`），**播放页没有用**。
- **缺的是"元素级尺寸观测"**（除 `Slider` 外所有控件都没有 `on_size_changed`）—— 这决定了"折行"方案是近似可行（用窗口宽）还是精确可行（用容器宽）。补这一项即为 3.5 的 B 方案。

### 搜索词记录（第 4 节）

`AdaptiveTrigger`、`VisualStateManager`、`VisualState`、`StateTrigger`、`SetStateTriggers`、`WrapPanel`、`ItemsWrapGrid`、`GridLength`、`MinWidth`、`ColumnDefinition`、`RowDefinition`、`on_size_changed`、`SizeChanged`、`on_window_size`、`WindowSize`、`WindowConstraints`、`horizontal_scroll_bar_visibility`、`Orientation`、`Spacing`、`MaximumRowsOrColumns`。
- `AdaptiveTrigger` / `VisualStateManager` / `VisualState` / `StateTrigger` / `WrapPanel` / `ItemsWrapGrid` 全部 0 命中。
- `SizeChanged` 只有 `Slider` 一处（`winui.toml:562`）。

---

## 5. 其它控件可用性盘点

> 下表"API 名"列取自 `crates/libs/reactor/src/generated.rs` 的实际 `pub fn` 扫描（非 `public-api.txt`，后者已过期，见 §0）。
> 「缺口」列指**宿主实际会用到但库没有**的能力。

### 5.1 投影/进度/状态类

| 控件 | 有？ | struct 行 | API（关键项） | 缺口 |
| --- | --- | --- | --- | --- |
| `Slider` | ✅ | `generated.rs:2009` | `new` / `value` / `minimum` / `maximum` / `step_frequency` / `orientation` / `is_enabled` / `is_thumb_tool_tip_enabled` / `on_value_changed(f64)` / `on_size_changed(f64)` / `header(View)` / `element_ref` | **无 `tick_frequency`**（刻度）、**无 `snaps_to`**（吸附模式）、**无 `thumb_tool_tip_value_converter`**、**无 `on_pointer_*`**（宿主只能用外层 `Border` 转发，见 `player.rs:7100-7103`）。方向：`orientation(Orientation)` 有 |
| `ProgressBar` | ✅ | `generated.rs` | `new` / `value` / `minimum` / `maximum` / `is_indeterminate` / `show_error` / `show_paused` / `foreground` / `is_enabled` | 无 `show_only_during_determinate` 等细粒度开关；**无圆角入口** |
| `ProgressRing` | ✅ | `generated.rs` | `new` / `value` / `minimum` / `maximum` / `is_indeterminate` / `is_active` / `foreground` / `is_enabled` | 无 `IsActive` 之外的尺寸/粗细控制 |
| `InfoBar` | ✅ | `generated.rs` | `new` / `title` / `message` / `severity(InfoBarSeverity)` / `is_open` / `is_closable` / `on_closed` | **无 `action_button`**（InfoBar 的"重试"按钮槽位缺失）—— 宿主目前自己在 `kit::inline_error`（`ui/kit.rs:432-471`）里手搓了带重试按钮的错误条，正是因为这个缺口 |
| `InfoBadge` | ✅ | `generated.rs` | `new` / `value` | 无 `icon` / `severity` |

### 5.2 输入/选择类

| 控件 | 有？ | API（关键项） | 缺口 |
| --- | --- | --- | --- |
| `ToggleSwitch` | ✅ | `new` / `is_on` / `on_toggled` / `header` / `on_content` / `off_content` / `is_enabled` / `element_ref` | 无 `toggle_switch_width` 等模板参数 |
| `CheckBox` | ✅ | `new` / `content` / `is_checked` / `on_is_checked_changed` / `is_enabled` / `element_ref` | 无 `is_three_state` |
| `RadioButton` | ✅ | `new` / `content` / `group_name` / `is_checked` / `on_checked` | 无 `is_three_state` |
| `RadioButtons`（组） | ✅ | `new` / `items_source` / `selected_index` / `max_columns` / `on_selection_changed` / `header` | 无 `item_template`（只能用字符串项） |
| `ComboBox` | ✅ | `new` / `items_source` / `selected_index` / `on_selection_changed` / `placeholder_text` / `is_editable` / `is_enabled` / `header` / `element_ref` | **无 `CornerRadius`**（§1.6 ①）；**无 `item_template`**（只能字符串项）；无 `is_drop_down_open`；无 `max_drop_down_height` |
| `TextBox` | ✅ | `new` / `text` / `on_text_changed(String)` / `placeholder_text` / `header` / `accepts_return` / `text_wrapping` / `font_size` / `padding` / `background` / `border_brush` / `border_thickness` / `is_enabled` / `element_ref` | 见 5.4（键盘事件） |
| `PasswordBox` | ✅ | `new` / `password` / `on_password_changed` / `password_reveal_mode` / `placeholder_text` / `header` | — |
| `NumberBox` | ✅ | `new` / `value(f64)` / `on_value_changed` / `minimum` / `maximum` / `header` | 无 `spin_button_placement` / `number_formatter` |
| `AutoSuggestBox` | ✅ | `new` / `text` / `items_source` / `on_text_changed` / `on_suggestion_chosen(String)` / `placeholder_text` / `header` | **无 `QuerySubmitted`**（见 5.4） |
| `ColorPicker` | ✅ | `new` / `color(Color)` / `on_color_changed` / `is_alpha_enabled` / `is_hex_input_visible` / `is_color_slider_visible` / `is_color_channel_text_input_visible` / `is_enabled` | 无 `is_more_button_visible` / `color_spectrum_*` 等定制 |
| `DatePicker` / `TimePicker` / `CalendarDatePicker` / `CalendarView` | ✅ | 见 `winui.toml:1532-1686` | 未细审（宿主未用） |

### 5.3 菜单/命令类

| 控件 | 有？ | API | 缺口 |
| --- | --- | --- | --- |
| `MenuFlyout`（`Menu`） | ✅ | `Menu::new(items, on_label)` + `MenuExt::menu`，`MenuItem::{item,disabled,Radio,Toggle,Separator,Submenu}` | **`MenuItem` 无图标**（`element.rs:683-709` 只有 `key`/`label`/`enabled`/`checked`/`group`）；**回调只给 `label` 不给 `key`**（宿主 `player.rs:7283-7332` 被迫用零宽空格把下标编进 label）；**相等性依赖 `Callback` 身份**（渲染期现造闭包会导致菜单自关，`player.rs:7287-7296`） |
| `MenuBar` / `MenuBarItem` | ✅ | `MenuBar::items`、`MenuBarItem::title` | — |
| `CommandBar` | ✅ | `new` / `primary_commands` / `secondary_commands` / `owned_commands(..)` | — |
| `AppBarButton` | ✅ | `new` / `icon(View)` / `label(String)` / `on_click` / `is_enabled` | **无 `CornerRadius`**；无 `keyboard_accelerators` |
| `DropDownButton` / `SplitButton` | ✅ | `new` / `content` / `on_click` / `is_enabled` | 均**无 `CornerRadius`**；无 `keyboard_accelerators` |
| `AppBarToggleButton` | ⚠️ | 只注册了 `Handle` 变体（`native/winui/generated.rs:61`），无声明侧构造 | 不可直接使用 |

### 5.4 TextBox 的键盘事件（重点核查）

**结论：`TextBox` 拿不到任何键盘事件；回车只能靠 `accepts_return` 把文本变成多行，拿不到"用户按了回车"这个动作。**

| 需求 | 状态 | 证据 |
| --- | --- | --- |
| `on_key_down` | ❌ **不存在** | 搜索 `on_key_down`：全链 0 命中 |
| `TextBox::on_key_down` | ❌ | `TextBox` 的事件只有 `TextChanged`：`winui.toml:431-433`；`src/generated.rs:1585` 的 `TextBox` 块内 `pub fn` 只有 `on_text_changed` |
| `KeyDown`（事件名本身） | ❌ | `winui.toml` 里只有 `PreviewKeyDown`(`:285-288`) 和 `KeyUp`(`:290-293`)，**且都挂 `Border`**（`winui.toml:284-306` 是 `Border` 块内） |
| `PreviewKeyDown` | ⚠️ **只在 `Border` 上** | `Border::on_preview_key_down(RoutedCallback<KeyEventInfo>)`：`src/generated.rs` 的 `Border` 方法表；声明 `winui.toml:285-288`（`routed = true`） |
| `KeyUp` | ⚠️ 只在 `Border` 上 | `winui.toml:290-293` |
| `CharacterReceived` | ⚠️ 只在 `Border` 上 | `winui.toml:295-298`，adapter `character_event` |
| `QuerySubmitted`（AutoSuggestBox） | ❌ **不存在** | 搜索 `QuerySubmitted`：全链 0 命中。`AutoSuggestBox` 只有 `on_text_changed` / `on_suggestion_chosen`（`winui.toml:439-468`） |
| `VirtualKey` 类型 | ✅ 存在 | `public-api.txt`：`pub struct windows_reactor::VirtualKey(pub u32)` |
| `KeyEventInfo` 类型 | ✅ 存在 | `public-api.txt`：`pub struct windows_reactor::KeyEventInfo`；`PhysicalKeyStatus` 也在 |
| 全局/窗口级键盘 | ✅ | `bindings.txt:10`：`Microsoft::UI::Input::InputKeyboardSource::{add_KeyDown, remove_KeyDown, GetForIsland}` |
| 快捷键（组合键） | ⚠️ 受限 | `KeyAccelerators` / `AcceleratorKey` 枚举**只有 28 个键**（`public-api.txt:5-31`）：`Add, Decimal, Divide, Down, Enter, Left, Multiply, N, NumberPad0-9, P, R, Right, Space, Subtract, Up`。宿主已在 `player.rs:7238-7248` 记录："**没有 F / M / Escape**，因此全屏（F）、退出全屏（Esc）、静音（M）三个快捷键无法注册" |

**宿主绕道方案（现状）**：把 `Border::on_preview_key_down` 挂在**外层容器**上（`Border` 有该事件），靠路由冒泡拿到按键。但①焦点必须在 `Border` 子树内；②`TextBox` 会吃掉大部分按键。宿主 `player.rs:7911-7914` 记录了这一点。

**改库方案**：
- `winui.toml` 的 `TextBox` 块（`:391-433`）加 `[[control.event]] name = "KeyDown" adapter = "key_event" routed = true`（adapter `key_event` 已存在，见 `schema.rs:127`）；
- `AutoSuggestBox` 块（`:439-468`）加 `QuerySubmitted`（需要一个新 `EventAdapter` 变体把 `AutoSuggestBoxQuerySubmittedEventArgs::QueryText` 投影成 `String`，照 `Slider::SizeChanged` 的 `value_field` 做法，`winui.toml:566-568`）；
- **规模：小**；**涉及生成器输入：是**。

### 5.5 其它

| 控件 | 有？ | 备注 |
| --- | --- | --- |
| `ToolTip` | ✅ | 见 2.4；`Tooltip::rich(View)` 支持富内容 |
| `Expander` | ✅ | `new` / `header` / `content` / `is_expanded` / `on_is_expanded_changed` |
| `TabView` | ✅ | `tab_items` / `selected_index` / `can_reorder_tabs` / `is_add_tab_button_visible` / `on_close_requested` |
| `TreeView` | ✅ | `new` / `selection_mode` / `on_item_invoked`；⚠️ 无 `root_nodes`（`TreeNode` 通过 `TreeViewExt`，`element.rs:1126`） |
| `NavigationView` | ✅ | 最完整的一个（含 `menu_items` / `footer_menu_items` / `pane_display_mode` / `resource_overrides`） |
| `SplitView` / `Viewbox` / `ScrollViewer` | ✅ | — |
| `ItemsRepeater` | ✅ | `items` / `item` / `virtual_source` |
| `PersonPicture` / `RatingControl` / `PipsPager` / `SelectorBar` / `BreadcrumbBar` / `AnnotatedScrollBar` / `SwipeControl` | ✅ | 声明在 `winui.toml`，未逐一细审 |
| **`MediaTransportControls`** | ⚠️ 声明了但只有 `layout` capability | `winui.toml:2015-2017`；`src/generated.rs:6744` 全块只有 `new()` ⇒ **不可用** |
| `MediaPlayerElement` | ⚠️ **部分可用** | `winui.toml:1883-1897`（`capabilities = ["layout","reference"]`，属性 `Source`(adapter `media_source`) / `AreTransportControlsEnabled` / `AutoPlay` / `Stretch`）→ `src/generated.rs:6216`：`new / source / are_transport_controls_enabled / auto_play / stretch`。**缺** `MediaSource` / `MediaPlayer` / `TransportControls` 对象本身，因此播放态/位置/音量无法从声明侧驱动。宿主用 `SwapChainPanel` + windows-canvas 自绘播放（`winui.toml:1822-1824`），未走这条路 |
| `WebView2` / `SwapChainPanel` | ✅ | `winui.toml:1819-1826` |

### 搜索词记录（第 5 节）

`on_key_down`、`KeyDown`、`KeyUp`、`PreviewKeyDown`、`CharacterReceived`、`QuerySubmitted`、`VirtualKey`、`KeyEventInfo`、`AcceleratorKey`、`tick_frequency`、`snaps_to`、`action_button`、`item_template`、`CornerRadius`。

---

## 6. 缺口清单与改库建议

### 6.1 汇总表

> 「改动规模」：小 = 只改 `winui.toml` 声明 + 重新生成（< 10 行）；中 = 需同时改生成器/原生实现/新公开 trait（30-150 行）；大 = 新机制（> 200 行）。

| # | 缺口 | 影响宿主哪个现象 | 需要改库的哪个文件 | 规模 | 涉及生成器输入 | 投入产出比 |
| --- | --- | --- | --- | --- | --- | --- |
| **1** | **元素级尺寸/位置观测缺失**：除 `Slider` 外所有控件都没有 `on_size_changed`，没有 `TransformToVisual`/`ActualOffset`/`LayoutUpdated` | ① 分享/收藏浮窗靠 `est_btn_w` 猜 x（`player.rs:9990`），文案一变就偏；② 控制条无法按容器宽度折行 | `crates/tools/reactor/src/winui.toml`（给 `Border`/`Grid`/`StackPanel`/`Button` 加 `SizeChanged`，照 `:561-568` 的 Slider 写法）＋ `crates/libs/reactor/src/element.rs`（`LayoutControl` 附近加 blanket ext trait，参考 `GridChildExt` @ `:3093`）＋ `src/native/winui/mod.rs`（事件派发） | 中 | **是** | ⭐⭐⭐⭐⭐ **最高**。一次解决两个用户抱怨，且 `Slider` 已跑通全链路，可照抄 |
| **2** | **`ComboBox`/`TextBox`/`Slider`/`AppBar*` 无圆角入口，也无 `resource_overrides`** | "同一个操作栏里有的圆角有的直角"——控制条 `Button`=6px 紧邻 `ComboBox`=4px，无法对齐 | `crates/tools/reactor/src/winui.toml`：`ComboBox`(`:1217-1244`)、`TextBox`(`:391-433`)、`AutoSuggestBox`(`:439-468`)、`NumberBox`(`:495-523`)、`Slider`(`:525-571`)、`AppBarButton`(`:1440-1454`)、`DropDownButton`(`:1416-1424`)、`SplitButton`(`:1494-1502`)、`HyperlinkButton`(`:124-136`)、`RepeatButton`(`:138-152`)，各加 3 行 `CornerRadius` | 小 | **是** | ⭐⭐⭐⭐⭐ **最高**。改动最小、直接命中用户可见症状 |
| **3** | **没有全局形状/主题 token 注入入口** | 全站 17 档硬编码圆角（`bili-rs` 全仓统计），改一处不可能全站一致 | `crates/libs/reactor/src/native/winui/app_shim.rs:60-67`（`install_xaml_controls_resources` 已在合并 `Application.Resources`，紧随其后追加用户字典）＋ `crates/libs/reactor/src/app/mod.rs`（`App::run*` 附近加公开 API） | 中 | **否**（`bindings.txt:25` 已有 `Microsoft::UI::Xaml::Application`） | ⭐⭐⭐⭐⭐ 与 #2 互补：#2 让每个控件"能被设"，#3 让宿主"只设一次" |
| **4** | **`FontIcon`/`SymbolIcon` 只有 `glyph`/`symbol`，无 `font_size`/`font_family`/`foreground`** | "缺少图标化控件"——图标按钮能做，但尺寸/颜色不可控，只能一种字号 | `crates/tools/reactor/src/winui.toml:1119-1123`（SymbolIcon）、`:1134-1139`（FontIcon）各加 `FontSize`/`FontFamily`/`Foreground` | 小 | **是** | ⭐⭐⭐⭐ 高 |
| **5** | **`MenuItem` 无图标 + 回调只给 `label` 不给 `key` + 相等性依赖回调身份** | "更多"菜单只能放文字；宿主被迫用零宽空格把下标编进 label（`player.rs:7328-7332`）并缓存 `Rc` 防菜单自关（`player.rs:7287-7296`） | `crates/libs/reactor/src/element.rs:683-709`（`MenuItem` 加 `icon: Option<View>`）＋ `src/native/winui/mod.rs:599-700`（`MenuFlyoutItem` 的 `Icon` 属性）＋ 回调改派发 `key` 而不是 `label` | 中 | 否 | ⭐⭐⭐⭐ 高（同时消掉一个已踩过的崩溃级坑） |
| **6** | **`TextBox`/`AutoSuggestBox` 无键盘事件** | 发弹幕输入框无法"回车发送"；搜索框无 `QuerySubmitted` | `crates/tools/reactor/src/winui.toml:391-433`（加 `KeyDown`，adapter `key_event` 已存在 @ `schema.rs:127`）、`:439-468`（加 `QuerySubmitted`，需新 adapter） | 小 | **是** | ⭐⭐⭐ 中高 |
| **7** | **`Flyout` 只能挂 `Button`/`SplitButton`**（其他元素 `UnsupportedKind`/`StructureUnsupported`） | 弹层无法锚定到任意元素；`Flyout`+`Tooltip` 不能共存 | `crates/tools/reactor/src/bindings.txt`（加 `FlyoutBase::{ShowAt, Hide, SetPlacement, add_Opened, add_Closed}`）＋ `src/native/winui/mod.rs:3071-3079` 的 match | 中 | **是** | ⭐⭐⭐ 中（若 #1 落地，宿主可改用手搓 overlay + 真锚点，此需求下降） |
| **8** | **`Grid` 星列可被压到 0，无 `MinWidth`**；**无 `WrapPanel`**（`VariableSizedWrapGrid` 只支持固定单元格） | 窄窗口下进度条被挤没、控制条溢出被裁 | `crates/tools/reactor/src/winui.toml:361-387`（`Grid` 块加 `ColumnDefinition`/`RowDefinition` 的 `MinWidth`/`MinHeight` 附加属性，需 `schema.rs` 新 adapter） | 中 | **是** | ⭐⭐⭐ 中 |
| **9** | **无 `ZIndex`** | 叠加层只能靠 children 顺序排队（宿主 `player.rs:8439-8448` 靠注释维持约定） | `crates/tools/reactor/src/bindings.txt`（`Canvas::{ZIndexProperty, SetZIndex, GetZIndex}`）＋ `element.rs:2241-2260`(ElementState) + `:3352-3424`(visit) ＋ `native/winui/mod.rs:64-104`(resolve) ＋ `native/winui/grid.rs:49`(set_attached) | 中 | **是** | ⭐⭐⭐ 中 |
| **10** | **`InfoBar` 无 `ActionButton`** | 宿主手搓 `kit::inline_error`（`ui/kit.rs:432-471`）当错误条，含重试按钮 | `crates/tools/reactor/src/winui.toml:908-928`（加 `ActionButton` slot） | 小 | **是** | ⭐⭐ 中 |
| **11** | **`TeachingTip` 无 `Target`** | 无法把教学提示锚到具体按钮 | `winui.toml:1382-1413` + `schema.rs:112-155`（新 adapter）＋ 原生 setter | 中 | **是** | ⭐⭐ 低（宿主未用） |
| **12** | **`AdaptiveTrigger`/`VisualStateManager` 完全缺失** | 无法用 WinUI 惯用方式做响应式 | 需 `winui.toml` + `bindings.txt` + 一整套"状态名→属性改写"的声明式绑定层 | **大** | **是** | ⭐ **不建议做**（用 `on_window_size` + 条件渲染等效） |
| **13** | `AnimatedIcon` 只有 `new()` | 无法做 morph 动画图标 | `winui.toml:2011-2013` | 小 | **是** | ⭐ 低 |
| **14** | `AcceleratorKey` 只有 28 个键（无 F/M/Escape） | 全屏 F、Esc 退出、静音 M 无法注册（宿主 `player.rs:7238-7242` 已记录） | `crates/libs/reactor/src/element.rs`（`AcceleratorKey` 枚举）＋ 原生键映射表 | 小 | 否（枚举手写） | ⭐⭐ 中（用户可感知的快捷键缺失） |

### 6.2 按投入产出比排序的建议实施顺序

1. **#2（控件补 `CornerRadius`）** — 纯声明，一天内可完成，直接解决"圆角不一致"的机械原因。
2. **#3（全局 token 注入）** — 紧随 #2，让宿主删掉 17 档硬编码。
3. **#1（元素级尺寸/位置观测）** — 解决"弹窗定位乱飞" + 为"控制条折行"铺路，可照 `Slider` 抄。
4. **#4（图标尺寸/颜色）** — 解锁"图标化控件"。
5. **#6（TextBox 键盘事件）** — 小改动，直击"发弹幕回车发送"。
6. **#5（MenuItem 图标 + key 派发）** — 顺带消掉菜单自关的坑。
7. 其余（#7-#11）按宿主实际排期。

### 6.3 关于"改库"的边界提醒

- **改动 #2/#4/#6/#8/#10/#11/#13 必须走 `winui.toml` + `tool-reactor` 重新生成**，不要手改 `src/generated.rs` / `src/native/winui/generated.rs`（文件头明确写着 `// Generated by \`tool-reactor\`. Do not edit.`，见 `src/generated.rs:1`、`src/native/winui/generated.rs:1`）。
- **`crates/libs/reactor/public-api.txt` 需要在生成后同步刷新**，否则下一次审计会继续被过期快照误导（见 §0）。
- **生成器只认识 11 个 capability**（`crates/tools/reactor/src/schema.rs:70-84`：`Layout, TextStyle, Enabled, Content, Children, ControlledText, Items, Focus, Reference, GridDefinitions, WindowTitleBar`）。新增能力若不属于这 11 类（如"形状"、"图标源"），需要先在 `schema.rs` 扩展枚举，再在 `generate_winui.rs` / `generate.rs` 里处理。
- **库侧不需要改的三件宿主抱怨**：①控制条折行（`on_window_size` + 条件渲染够用，宿主 `player.rs` 未用）；②窗口最小尺寸保护（`WindowConstraints::min_width` 已存在，宿主未声明）；③浮窗"点遮罩关闭"（`Border::on_pointer_released` 已够）。

---

*审计完成时间：本会话。所有行号对应当前磁盘状态（含未提交改动）。若库随后重新生成，请以文件内容为准复核行号。*
