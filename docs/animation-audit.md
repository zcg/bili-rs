# windows-reactor 动画能力审计 + bili-rs 落地记录

调查对象：`D:\Projects\windows-rs\crates\libs\reactor`（bili-rs 的 path 依赖）。
本文档只记录**读源码确认过**的机制，推测处会显式标注。

---

## 一、reactor 到底暴露了哪些动画能力

### 1.1 有（可用）

| 能力 | API | 声明层 | native 实现 |
| --- | --- | --- | --- |
| 隐式透明度过渡 | `Border::opacity_transition(impl Into<Option<Duration>>)` | `src/generated.rs:997` | `native/winui/generated.rs:1509`（`IUIElement::SetOpacityTransition`，用 `ScalarTransition`） |
| 隐式缩放过渡 | `Border::scale(f64)` + `Border::scale_transition(..)` | `src/generated.rs:1002/1013` | `native/winui/generated.rs:1524/1545`（`SetCenterPoint` + `SetScale` + `SetScaleTransition(Vector3Transition)`） |
| 隐式位移动画 | `Border::translation(Vector3)` + `Border::translation_transition(..)` | `src/generated.rs:1018/1023` | `native/winui/generated.rs:1560/1567` |
| 位移便捷构造 | `translation_y(f64) -> Vector3` | `src/element.rs:17` | — |
| 移除时淡出 | `ExitTransition::fade(Duration)` + `LayoutControl::exit_transition(..)`（**所有**控件都有） | `src/element.rs:2793` / `3034` | `native/winui/mod.rs:5081 start_retirement`：`SetOpacityTransition` + 一拍 `DispatcherQueueTimer`，到点才真正摘子树 |
| 拿到合成器 | `ElementRef<Grid>::observe_composition_host(..)` / `request_set_child_visual(..)`，事件 `CompositionHostEvent::Ready { compositor: IUnknown, .. }` | `public-api.txt:1051/1052`；`src/lib.rs:30` | `native/winui/mod.rs:2632/2782`（内部用 `ElementCompositionPreview::GetElementVisual` / `SetElementChildVisual`） |
| 定时器 / 帧循环 | `ComponentContext::set_timeout` / `set_timeout_checked` / `DispatcherTimer` / `SwapChainPanelEvent::Rendering` | `core/component/mod.rs:1053/1072` | — |
| GPU 绘制循环 | `windows-canvas` 的 `animated_canvas` | 另一个 crate | — |

**关键限制：`scale` / `translation` / `opacity_transition` 只挂在 `Border` 上。** 生成器是按控件类型出属性的，`Button` / `Grid` / `StackPanel` 上**没有**这三个方法。native 那边本来就是 `IUIElement` 的方法（对所有元素都可用），所以这是**声明层的缺口**，不是 WinUI 的限制。

### 1.2 缺（reactor 里没有）

| 能力 | 缺在哪 | 证据 |
| --- | --- | --- |
| `ThemeTransition` 全家：`EntranceThemeTransition` / `RepositionThemeTransition` / `ContentThemeTransition` / `AddDeleteThemeTransition` / `NavigationThemeTransition` / `TransitionCollection` | **声明层 + 未生成绑定**。整个 windows-rs 仓库对这些符号零命中 | 全仓 `grep`（`*.rs`）零结果 |
| `ImplicitAnimations`（Composition Visual 层） | 声明层。`crates/libs/composition/src/visual.rs:152` 有 `Visual::SetImplicitAnimations`，reactor 没透出来 | 同上 |
| XAML `Storyboard` | 完全没有（`crates/libs/animation` 是 Win32 **UIAnimation**，不是 XAML Storyboard） | `crates/libs/animation/src/storyboard.rs` |
| `ConnectedAnimation` | 完全没有 | 零命中 |
| **缓动曲线可配置** | **native 就没有**。`IScalarTransition_Vtbl` 与 `IVector3Transition_Vtbl` 的成员**只有 `Duration`**（一个属性槽 + `SetDuration`），没有任何 easing 入口 | `native/winui/bindings.rs:18402` / `24913` |
| PointerOver / Pressed 自定义视觉状态 | 由控件模板提供（见第二节），reactor 没有暴露 VisualState 改写 | — |

**"缓动能不能调"的直接答案**：不能。`UIElement.OpacityTransition/ScaleTransition/TranslationTransition` 这一整套隐式过渡在 WinUI 层面就只接受时长，曲线是系统内置的。要拿到 `cubic-bezier(0.33,0,0.67,1)` 这类自定义曲线，必须换一条路：`ElementCompositionPreview::GetElementVisual` + `Compositor::CreateCubicBezierEasingFunction` + `KeyFrameAnimation`（reactor 内部在 `native/winui/mod.rs:2645` 已经用过 `GetElementVisual`，但没有对外暴露"取任意元素的 Visual"）。

---

## 二、WinUI 3 自带、不用写代码就有的动画

### 2.1 已经免费享受到的（bili-rs 现状）

* **控件模板的 PointerOver / Pressed / Disabled 过渡**：`Button`、`ToggleButton`、`CheckBox`、`TextBox`、`Slider` 全部自带，且是**渐变式**的（模板里的 brush transition），不是硬切。bili-rs 的 `kit::chip` 正是靠这个拿到水洗效果（`ui/kit.rs:362` 注释已记录）。
* **NavigationView**：选中项指示器（pill）的滑动、Pane 展开/折叠、顶部导航的切换，全部默认开。
* **ScrollViewer 惯性滚动与边缘回弹**：默认开。
* **ToggleSwitch 滑块、Slider 拖拽、ProgressBar/ProgressRing**：默认开。
* **Flyout / MenuFlyout / ToolTip / ComboBox 下拉**：默认开（bili-rs 播放窗口的分享面板用的是原生 `Flyout`，已享受到）。
* **ContentDialog 的入场**（缩放 + 淡入）：默认开——**但 bili-rs 的登录弹窗与播放窗口浮层都是自绘 overlay（`Grid` 叠遮罩 + `Border` 卡片），没吃到这一份**，这也是它们此前看起来"啪"地出现的原因。

### 2.2 需要显式开启的

* **ListView / GridView 的条目增删动画**（`AddDeleteThemeTransition`）：WinUI 3 默认**不开**（UWP 时代默认开）。要开得给 `ItemsStackPanel.ItemContainerTransitions` 塞 `TransitionCollection`。
* **页面/导航切换过渡**（`NavigationThemeTransition` / `EntranceThemeTransition`）：默认**没有**，必须显式加 `Frame.ContentTransitions` 或元素的 `Transitions`。

上面这两类恰好都在 reactor 的缺口清单里——**它没有暴露任何 `Transitions` 入口**，所以现阶段在 bili-rs 里做不到，只能用自己的隐式过渡模拟（本次落地就是这么做的）。

---

## 三、bili-rs 实际落地了什么

所有时长都从**动画档位真源**取，不再写死在调用点。

### 3.1 动画档位真源（可配置）

* `prefs/appearance.rs:158` — `enum Motion { Off, Fast, Standard, Relaxed }`，`scale()` 给缩放系数（0 / 0.6 / 1.0 / 1.7）。
* `prefs/appearance.rs:225` — `Appearance.motion` 字段，默认 `Standard`；结构体带 `#[serde(default)]`，老 `appearance.json` 反序列化取默认值（与 `debug_overlay` 同一套后向兼容）。
* `ui/kit.rs:508/543` — `MotionRole { Hover, Page, Overlay }` + `pub fn motion(role) -> Option<Duration>`。基准时长 Hover 150 / Page 150 / Overlay 180（蓝图 `ui-blueprint.md` 的数值）× 档位系数；`Off` 返回 `None`。
* `ui/appearance_window.rs:153-165` — 「外观」窗口新增**动画**一栏，四颗胶囊（关闭 / 快速 / 标准 / 舒缓）。设置页 722 行本来就有进「外观」窗口的入口，所以用户可以直接改。

**`None` 的语义不是"0ms 动画"，而是"不挂过渡属性、直接渲染终值"**：WinUI 的 `ScalarTransition` / `Vector3Transition` 只接受正时长，reactor 的 `ExitTransition::fade` 更是对 0 直接 `assert!`。

### 3.2 页面切换淡入

* `app.rs:279` — `route_tag()`（新）：路由 → 导航 tag，导航选中态 / keyed fragment key / 换页判定三处同源。
* `app.rs:2917 begin_page_fade()` — 换页那一拍把 `page_fade` 复位到 0 + `set_timeout(16ms, PageFadeIn)`；档位为「关闭」时不复位（保持 1，硬切）。
* `app.rs:777` — `RootMsg::PageFadeIn` 处理：`page_fade = 1.0`。
* `app.rs:2529-2540` — 页面内容外面包一层 `Border`，`.opacity(page_fade)` + `.opacity_transition(kit::motion(Page))`。key 变化 → 这层 Border 连页面一起重建 → 以 opacity=0 挂载 → 下一拍改成 1 → 组合层补间出淡入。同 tag 内重渲染不会重放。

### 3.3 登录弹窗开合

* `login.rs:179 begin_fade_in()`（在 `on_open` 里调用，`create` 的补开路径也走它）。
* `login.rs:470` — `LoginMsg::FadeIn` 处理。
* `login.rs:683-707` — 遮罩 `.opacity(fade) + opacity_transition`，卡片额外 `.translation(translation_y((1-fade)*12)) + translation_transition`（从下方 12px 落位）。

**刻意没用 `scale` 做"展开"**：`Border::scale` 在 native 侧按 `ActualWidth/Height` 反算中心点，而挂载首帧元素还没测量（读到 0），缩放会从左上角展开。`translation` 没有这个问题。

### 3.4 卡片 hover

* `ui/card.rs:35` — `pub const CARD_HOVER_LIFT_DIP`（上浮量唯一真源）。
* `ui/card.rs:192-197` — 「我的」页 / 历史 / 收藏 / 稍后再看 / UP 空间的卡片：hover 上浮 4px。
* `ui/page/search.rs:731-736`（竖版结果卡）、`813-818`（分类结果行）：同一套。
* `ui/page/search.rs:707` — hover 播放浮层由瞬时切换改为 `opacity_transition` 淡入淡出；顺手**修正了该处过时注释**（原注释写"新版 Border 无 with_opacity_transition"，实际 reactor 早已暴露）。

`translation` 与 `translation_transition` **每拍都声明**（未 hover 给 0.0），不用 `None` 清除：清除路径会连过渡属性一起摘掉，鼠标离开那一刻位移会瞬跳。

**首页 / 直播页的卡片刻意没加**：那两处是虚拟化瀑布流（`ui/virtual_grid.rs`），而 `ui/page/home.rs:749` 明确记录过一条既有结论——"opacity+transition 在虚拟化滚动时视觉状态不跟着重渲染走（所有卡都显示 hover 态的根因）"。位移与 brush 走的是同一条属性下发路径，在定位那个 bug 之前不该往上加。

---

## 四、接线点（需要库侧或其它文件配合）

| 想做的事 | 需要什么 | 位置 |
| --- | --- | --- |
| 缓动曲线（轻微 / 标准 / 强烈） | reactor 暴露"取任意元素的 Composition Visual"（`ElementCompositionPreview::GetElementVisual`）+ `Compositor` 的 `CreateCubicBezierEasingFunction` / `KeyFrameAnimation` | 库侧新增；内部实现已在 `native/winui/mod.rs:2645` |
| `chip` 选中态平滑过渡 | 把 `opacity_transition` / `scale_transition` / `translation_transition` 从 `Border` 推广到所有元素（native 侧本来就是 `IUIElement` 方法） | 生成器 `crates/tools/reactor/src/generate_winui.rs` + `src/generated.rs` |
| 首页 / 直播页卡片 hover 位移 | 先查清虚拟化滚动时属性更新为何不可靠 | `ui/page/home.rs:749` 的既有结论 |
| 页面内的子视图切换淡入（「我的」页 Overview/历史/收藏、搜索首页 ↔ 结果页） | 细化 `keyed_fragment` 的 key（不是导航 tag 而是子视图身份） | `app.rs:2529`；副作用：子树重建，输入框焦点与滚动位置会重置，需要产品决策 |
| 列表项增删动画 | 需要 `TransitionCollection` / `AddDeleteThemeTransition` | 库侧未暴露（见 1.2） |
| 尊重系统「减少动画」 | 读 `SPI_GETCLIENTAREAANIMATION`（`SystemParametersInfoW`）作为档位默认值 | 需要在 `windows` crate 上启用 `Win32_UI_WindowsAndMessaging` feature |

---

## 五、待真机确认

1. 换页淡入的首帧是否真的落在 `opacity = 0`（16ms 两拍在真机上的时序余量）。
2. 登录弹窗卡片 12px 落位的观感（幅度是否太大 / 太小）。
3. 卡片 hover 上浮 4px 在密集网格里是否显得抖动。
4. 「外观」窗口四档切换后，已挂在元素上的过渡是否如预期地被重建 / 清除。
5. 首页 / 直播页在没有任何新增动画的情况下，切页淡入是否仍保持流畅（虚拟化列表整体位移到合成层）。
