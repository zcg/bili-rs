# bili-rs → windows-reactor 新版迁移手册

## 0. 背景与铁律

UI 库 `D:\Projects\windows-rs` 已把 `windows-reactor` 从「hooks + 自由函数」模型重写为
「Component + Message + View + 类型化 builder」模型。旧 API **全部删除、无兼容层**：

`RenderCx` / `Element` / `use_state` / `use_ref` / `use_reducer` / `use_resource` / `use_memo` /
`MutationState` / `SetState` / `HookRef` / `DispatcherTimer` / `ReactorWindow` / `WindowHandle` /
`Backdrop` / `Resource` / `RefreshContainer` / `RefreshDeferral` / `RefreshRequest` /
`KeyboardAccelerator` / `VirtualKey` / `NavViewItem` / `PresenterKind` / `ColorArgb` / `Updater` /
`MenuFlyout` / `on_rendering` / `set_backdrop` / `set_default_font_family` / `send_app_notification`
以及全部自由构建函数 `vstack()` `hstack()` `grid()` `border()` `text_block()` `caption()` `title()`
`button()` `scroll_viewer()` `text_box()` `toggle_button()` `auto_suggest_box()` `color_picker()`
`swap_chain_panel()` `menu_item()` `menu_item_disabled()` `fragment()`。

**铁律（用户明确要求）**：冲突一律 **以 UI 库为基准**。客户端的旧写法（含大量魔改与 bug 修复）
只能作参考，必要时该改就改。禁止为了让旧代码不动而在客户端里造 hooks 兼容层。

## 1. API 真值来源（每次动手前先查）

- **唯一真值**：`D:\Projects\windows-rs\crates\libs\reactor\public-api.txt`（完整公开 API 快照）。
  查某控件有哪些方法：
  ```powershell
  Select-String -Path D:\Projects\windows-rs\crates\libs\reactor\public-api.txt `
    -Pattern "pub fn windows_reactor::控件名::" | ForEach-Object { $_.Line }
  ```
- 官方指南：`D:\Projects\windows-rs\docs\crates\windows-reactor.md`（最新、可信）。
- 示例代码：`D:\Projects\windows-rs\crates\samples\reactor\`（`samples/examples/`、`apps/examples/`）。
- **不要采信** `skills\windows-reactor-rs\references\*.md` —— 那是旧版残留（仍在讲
  `RenderCx`/`DispatcherTimer`/`use_reducer`）。**磁盘胜文档**。

## 2. 新核心模型

```rust
use windows_reactor::*;

struct Counter { count: i32 }              // 组件状态 = 普通 struct 字段

#[derive(Clone)]
enum Msg { Inc, Reset }                     // 消息；若要 spawn_background 则必须 Send

impl Component for Counter {
    type Input = ();                        // 父层传入：Clone + PartialEq + 'static
    type Message = Msg;                     // 'static

    fn create(_input: &(), _cx: &ComponentContext<Self>) -> Self { Self { count: 0 } }

    fn input_changed(&mut self, _input: &(), _cx: &ComponentContext<Self>) {}   // 可选

    fn update(&mut self, m: Msg, _cx: &ComponentContext<Self>) {
        match m { Msg::Inc => self.count += 1, Msg::Reset => self.count = 0 }
    }

    fn view(&self, _input: &(), cx: &mut ViewContext<Self>) -> View {
        cx.window_title("Counter");
        StackPanel::new().children((
            format!("Count: {}", self.count),
            Button::new().on_click(cx.message(Msg::Inc)).content("Increment"),
        ))
    }
}

fn main() { App::run_component::<Counter>(()).unwrap(); }
```

要点：
- 事件回调**不能直接改状态**，只能排队消息；`update` 改状态；改完自动重新 `view`。
- `view` 里可用的上下文方法：`cx.window_title(s)`、`cx.window_visuals(WindowVisuals)`、
  `cx.on_color_scheme(cb)`、`cx.on_window_size(cb)`、`cx.sender()`、
  `cx.message(m) -> Callback<()>`、`cx.callback(|v| Msg::..) -> Callback<T>`、
  `cx.forward() -> Callback<Msg>`、`cx.use_context(&ctx)`、`cx.use_effect(key, dep, setup)`。
- `ComponentContext`（`create`/`update` 拿到）：`cx.sender()`、`cx.open_window(View) -> bool`、
  `cx.spawn_background(|cancel| -> Msg)`、`cx.window() -> WindowRef`。
- 同一次发布里 `window_title` / `window_visuals` / `on_*` **只能声明一次**（重复即报错）。

## 3. hooks → 组件状态 映射

| 旧写法 | 新写法 |
| --- | --- |
| `cx.use_state(v)` → `state.0` / `set_state.call(x)` | struct 字段 `v: T`；`update` 里 `Msg::SetV(x) => self.v = x`；回调用 `cx.callback(Msg::SetV)` |
| `cx.use_ref(v)` → 跨渲染存活的句柄 | struct 字段（`Arc<Mutex<T>>` / `Arc<AtomicX>` 原样照搬） |
| `cx.use_reducer(init)` → `st.0` / `dispatch.call(a)` | struct 字段 + `Msg::Action(a)`；`update` 里做原 reducer 的逻辑 |
| `cx.use_effect(dep, { ... })` | `cx.use_effect("唯一key", dep, \|\| { ...; None })`；要清理就 `Some(Box::new(cleanup))` |
| `MutationState` | 删除。改成 `Msg`，或把共享状态放 `Arc<Mutex<T>>` 字段 |
| `SetState<T>` / `Updater` | `LocalSender<Msg>` 或 `Callback<T>`（都 `Clone`，**不是 `Copy`**） |
| `Callback::<()>::new(move \|\| ...)` | 仍可用：`Callback::new(move \|\| ...)`；但优先 `cx.sender().callback(..)`（可保持回调身份、避免重建） |

**重要**：`use_effect` 的 setup 必须 `'static`，因此闭包捕获的东西要么 move 进去，要么先 `clone()`。
要触发重渲染必须走消息——`Arc<AtomicBool>` 之类的共享格子本身不会触发刷新。

## 4. 定时器：`DispatcherTimer` → `spawn_background` 自唤醒链

新库**没有任何定时器**。唯一能从后台回到 UI 线程并触发重渲染的通道是
`spawn_background`（Windows 线程池）→ 返回一个 `Msg`。因此周期 tick 用**自唤醒链**：

```rust
enum Msg { Tick, /* .. */ }

impl PlayerWindow {
    /// 启动/续接周期轮询：任务睡一觉后投递 Msg::Tick，update 收到后再起下一个。
    fn arm_tick(&self, cx: &ComponentContext<Self>) {
        let period = self.tick_period;               // Duration
        cx.spawn_background(move |_cancel| { std::thread::sleep(period); Msg::Tick });
    }
}

fn update(&mut self, m: Msg, cx: &ComponentContext<Self>) {
    match m {
        Msg::Tick => {
            self.poll_player_state();                // 原来的 timer tick 逻辑
            if self.tick_running { self.arm_tick(cx); }
        }
        /* .. */
    }
}
```

约束：`spawn_background` 要求 `Self::Message: Send`，闭包 `Send + 'static`。
**所以凡是需要定时器的组件，其 `Message` 枚举必须整体 `Send`**（不要用 `Rc`，用 `Arc`）。
链式休眠会占用一个线程池线程，周期 ≤ 500ms、每窗口一条链是可接受的；
**不要**为同一窗口开多条链。

一次性延时（原来的 one_shot_timers）同理：`spawn_background(move |_| { sleep(d); Msg::X })`。

## 5. 元素构建映射表

| 旧 | 新 |
| --- | --- |
| `Element` | `View` |
| `vstack((a, b))` | `StackPanel::new().children((a, b))` |
| `hstack((a, b))` | `StackPanel::new().orientation(Orientation::Horizontal).children((a, b))` |
| `grid((a, b))` | `Grid::new().children((a, b))` |
| `border(child)` | `Border::new().content(child)` |
| `button("x")` | `Button::new().content("x")` |
| `scroll_viewer(child)` | `ScrollViewer::new().content(child)` |
| `text_box(..)` / `toggle_button(..)` / `auto_suggest_box(..)` / `color_picker(..)` / `swap_chain_panel()` | 同名 `Xxx::new()` + 链式属性 |
| `fragment(vec![...])`（动态长度） | `View::keyed_fragment(items.into_iter().map(\|(k,v)\| KeyedView::new(k, v)))` |
| `fragment((a, b))`（静态） | `View::fragment((a, b))` |
| `Image::new_with_uri(u)` | `Image::new().source(u)`（返回 `Result`，`?` 或在调用点 `unwrap_or_else` 降级） |
| `ProgressRing::indeterminate()` | `ProgressRing::new().is_active(true).is_indeterminate(true)` |
| `menu_item(k, label)` / `menu_item_disabled(k, label)` | `MenuItem::item(k, label)` / `MenuItem::disabled(k, label)`（配 `Menu::new(items, cb)` + `.menu(menu)`） |
| `MenuFlyout` | `Menu::new(..)` + `.menu(..)`；或 `Flyout::rich(..)` + `.flyout_with(..)` |
| `.with_key(k)` | 放进 `keyed_children` / `keyed_fragment`，用 `KeyedView::new(k, view)` |
| `.on_rendering(cb)`（渲染循环） | `SwapChainPanel::new().element_ref(&self.panel_ref)` + `panel_ref.observe_surface(move \|ev\| {...})`，事件为 `SwapChainPanelEvent::Rendering` / `::Metrics{width,height,scale_x,scale_y}` |
| `swap_chain_panel` 上交换链 | `ElementRef::<SwapChainPanel>::request_set_swap_chain(IUnknown, cb)` / `request_clear_swap_chain(cb)` |
| `KeyboardAccelerator` / `VirtualKey` | `KeyAccelerator::new(AcceleratorKey, AcceleratorModifiers, cb)` 组成 `KeyAccelerators::new([..])`，挂到 `.key_accelerators(..)`（仅 `Grid`、`Button` 等少数控件支持） |
| `NavViewItem` | `NavigationViewItem::new()`（配 `NavigationView` 的 `NavigationViewSlot::MenuItems` 槽） |
| `ColorArgb` | `Color::argb(a,r,g,b)` / `Color::rgb(r,g,b)` |
| `Backdrop::Mica` | `WindowVisuals::new().backdrop(WindowBackdrop::Mica)`，经 `cx.window_visuals(..)` 声明 |
| `set_default_font_family(..)` | **已移除**，直接删掉调用 |
| `send_app_notification(..)` | **已移除**，直接删掉调用 |
| `RefreshContainer` / `RefreshDeferral` / `RefreshRequest` | **已移除**；下拉刷新改为显式「刷新」按钮 |
| `Resource<T>` | **已移除**；直接传 `T` |

### 5.1 排版字号（旧 type-ramp 的精确语义，见 `kit.rs`）

| 旧 | 新（`crate::ui::kit`） |
| --- | --- |
| `text_block(s)` | `kit::text_block(s)` = `TextBlock::new().text(s)`（14px Normal） |
| `title(s)` | `kit::title(s)` = 28px Semibold |
| `subtitle(s)` | `kit::subtitle(s)` = 20px Semibold |
| `body_large(s)` | `kit::body_large(s)` = 18px Normal |
| `body_strong(s)` | `kit::body_strong(s)` = 14px Semibold |
| `body(s)` | `kit::body(s)` = 14px Normal |
| `caption(s)` | `kit::caption(s)` = 12px Normal |

`TextBlock::new().bold()` 等旧便捷方法也已移除 → 用 `.font_weight(FontWeight::BOLD)`。

### 5.2 Thickness / Brush

- 旧 `Thickness { left, top, right, bottom }` 字面量 → `Thickness::new(left, top, right, bottom)`。
  四边相等用 `Thickness::uniform(v)`，左右/上下用 `Thickness::xy(h, v)`；`Thickness::from(f64)` 也可。
  读边值现在是方法 `.left()` `.top()` `.right()` `.bottom()`（不再是字段）。
- 旧 `Thickness::new(..)` 若已是「左、上、右、下」顺序则原样保留。
- `Brush::Solid(Color::rgb(..))` / `Brush::Theme(ThemeBrush::CardBackground)`；
  `ThemeBrush` 只有 `Accent / AccentText / PrimaryText / SolidBackground / CardBackground /
  CardStroke / SystemCritical / SystemCriticalBackground` 八个变体。

### 5.3 动态列表（重要）

`children()` 只接受**静态形状**：`()`、元组、固定长度数组。
**`Vec` 和迭代器不能传给 `children()`**（编译期就会失败）。动态集合一律：

```rust
StackPanel::new().spacing(8.0)
    .keyed_children(items.iter().map(|it| (stable_key, row_view(it))))
// 或 View::keyed_fragment(iter.map(|(k,v)| KeyedView::new(k, v)))
```

key 必须是**逻辑稳定**标识（bvid / aid / room_id / 索引仅在顺序固定时才用）。

## 6. 窗口与 App 启动

| 旧 | 新 |
| --- | --- |
| `App::new().title(t).icon(p).inner_size_ratio(w,h).backdrop(Backdrop::X).render(app::app)` | `App::run_component::<Root>(())`；标题/图标/尺寸/背景在 `Root::view` 里用 `cx.window_title(t)` + `cx.window_visuals(WindowVisuals::new().client_size(w,h).icon(p).backdrop(WindowBackdrop::X).theme(..))` 声明 |
| `ReactorWindow::new()...render(f)` + `WindowHandle` 静态量 | `ComponentContext::open_window(View::component::<SomeWindow>(input))` |
| 多窗口 | `App::run_windows([View, View])` 或运行时 `cx.open_window(..)` |

`open_window` **只能在组件生命周期调用中**（`update` / `view` 之外更稳的是 `update`）。
从深层回调（卡片点击）开窗，走 `crate::window_bus::request(..)` 入队，由组件的 tick 消费。

## 7. 本项目约定

### 7.1 `crate::ui::kit`（`src/ui/kit.rs`）
字号/卡片等视觉辅助函数集中在此，**不要**在各文件里各写一份。

### 7.2 `crate::window_bus`（`src/window_bus.rs`）
开窗请求队列：`request(WindowRequest)` 入队，`drain() -> Vec<WindowRequest>` 出队。
需要开窗的组件在自己的 `Msg::Tick` 里 drain 并调 `cx.open_window`。

### 7.3 回调参数类型
页面级无状态函数（如 `home_ui`、`search_ui`）**保持**现有的
`impl Fn(X) + Clone + 'static` 参数风格，不要改成别的；它们传给新 API 的
`.on_click(f)` / `.on_tapped(f)` 依然成立。

### 7.4 编译校验
改完后在 `d:\Projects\bili-rs` 下跑（**必须设 LIBCLANG_PATH**，否则 soundtouch-ffi 的
build.rs 会因 MSVC 14.51 的 `vcruntime_typeinfo.h` 解析失败而 panic）：
```powershell
$env:LIBCLANG_PATH="D:\Applications\Scoop\apps\llvm\current\bin"
cargo check --message-format short 2>&1 | Select-String "error" | Select-Object -First 40
```
不要跑 `cargo build`（链接 6~7 分钟）。

## 8. 纪律

1. **只改 UI 层**：业务逻辑、网络调用、缓存、播放器策略、常量与「为什么」注释**一律原样保留**。
2. **禁止**为兼容旧代码造 shim（hooks 模拟层、自由函数包装层等）。
3. **禁止**顺手重构、重命名、调数值。
4. 不确定的新 API 名字，**先 grep `public-api.txt`**，不要猜。
5. 一个文件改完就自查：该文件里不应再出现第 0 节列出的任何旧符号。

## 9. 组件窗口（播放 / 直播 / UP / 动态评论）

旧：`ReactorWindow::new()…render(f)` + `WindowHandle`（thread_local 存句柄）。
新：每个窗口 = 一个 `struct XxxWindow` + `impl Component`，开窗经 `window_bus`。

```rust
pub struct LiveWindow { room_id: u64, /* …状态字段… */ }
pub enum LiveMsg { Tick, /* … */ }

impl Component for LiveWindow {
    type Input = u64;                 // 开窗参数；须 Clone + PartialEq + 'static
    type Message = LiveMsg;           // 'static；要 spawn_background/set_timeout 则必须 Send

    fn create(input: &u64, cx: &ComponentContext<Self>) -> Self { /* 等价 use_ref(…)*/ }

    fn update(&mut self, m: LiveMsg, cx: &ComponentContext<Self>) {
        // 原 reducer 逻辑 + tick 自唤醒 + drain window_bus
    }

    fn view(&self, input: &u64, cx: &mut ViewContext<Self>) -> View {
        cx.window_title("Bili-rs 直播");
        cx.window_visuals(WindowVisuals::new()
            .client_size(1120.0, 720.0)
            .backdrop(crate::theme::saved_window_backdrop()));
        // …构建 View…
    }
}
```

- 开窗点（无 ctx 的深层回调）：`crate::window_bus::request(WindowRequest::Live { room_id })`；
  由 **app.rs 根组件**的 tick 在 `update` 里 `drain()` 后
  `cx.open_window(View::component::<LiveWindow>(room_id))`。
- 组件内部若要再开窗（如 UP 空间里点视频 → 播放窗），同样走 `window_bus::request(..)`，
  **不要**在组件里直接 `open_window`（可以，但统一走总线更稳）。
- 关闭自身窗口：`cx.window().request_close()`（`WindowRef::request_close() -> bool`）。
- `open_*` 系列公开函数签名保持不变，内部改为入队：
  ```rust
  pub fn open_live_window(room_id: u64) { crate::window_bus::request(WindowRequest::Live { room_id }); }
  ```
- 每个组件 `view` 里 `window_title` / `window_visuals` / `on_color_scheme` / `on_window_size`
  **每次发布最多声明一次**。

## 10. 定时器：`DispatcherTimer` → `ComponentContext::set_timeout`

新库**有**官方定时器（比自唤醒链更好）：

```rust
struct XxxWindow { timer: Option<ComponentTimer>, /* … */ }

fn arm(&mut self, cx: &ComponentContext<Self>) {
    if let Some(t) = self.timer.take() { t.cancel(); }
    self.timer = cx.set_timeout(Duration::from_millis(250), Msg::Tick).ok();
}
// update 的 Msg::Tick 末尾：self.arm(cx);   → 周期 tick
```

- `set_timeout` 返回 `Result<ComponentTimer>`；`ComponentTimer::cancel()`（Drop 是否自动取消按需验证，
  保险起见显式 cancel）。
- 一次性延时同样 `set_timeout(d, Msg::X)`，不要在 update 里再 arm。
- 需要"后台干完活回 UI 线程"才用 `cx.spawn_background(|cancel| -> Msg { … })`。
- **注意**：`set_timeout` 只在 `ComponentContext`（`create`/`update`）上有；`view` 里拿不到，
  因此在 `update` 里 arm。

## 11. SwapChainPanel（Erika 渲染表面）

```rust
struct PlayerWindow {
    surface: ElementRef<SwapChainPanel>,     // create() 里 ElementRef::new()
    /* … */
}

fn view(&self, _in: &In, cx: &mut ViewContext<Self>) -> View {
    let surface = self.surface.clone();
    let sender = cx.sender();
    // 每个 mount 注册一次；返回值(ElementObservation)挂 guard，卸载即退订
    cx.use_effect_guard("player-surface", (), move || {
        surface.observe_surface(move |ev| sender.send(Msg::Surface(ev)))
    });
    SwapChainPanel::new().element_ref(&self.surface).into()
}
```

- `SwapChainPanelEvent::Metrics { width, height, scale_x, scale_y }` / `::Rendering`。
  回调是 `Fn`（非 FnMut）且 `'static`：要改状态一律 `sender.send(Msg::…)`（`LocalSender<Msg>` 是 Clone）。
- 挂交换链：`self.surface.request_set_swap_chain(swap_chain_iunknown, |r| {})`;
  摘除：`self.surface.request_clear_swap_chain(|r| {})`。
  两者返回 `bool`（false = 面板当前未 mount）。
- **铁律不变**：卸载/重开前必须 `request_clear_swap_chain`，且不能在 `Metrics` 回调里同步重建交换链
  （沿用原 DispatcherTimer 去抖 → 改成 `set_timeout` 去抖）。
- `Rendering` 事件替代旧的 `on_rendering` 回调（每帧渲染）。

## 12. 快捷键

```rust
let accs = [
    (AcceleratorKey::Space, Msg::TogglePlay),
    (AcceleratorKey::F,     Msg::ToggleFullscreen),
    (AcceleratorKey::Escape, Msg::ExitFullscreen),
].map(|(k, m)| KeyAccelerator::new(k, AcceleratorModifiers::None, cx.message(m)));
Grid::new().key_accelerators(KeyAccelerators::new(accs))
```

`VirtualKey` / `VirtualKeyModifiers` / `KeyboardAccelerator` 均已删除。

## 13. 控件/事件映射补充（实测）

- `ProgressRing::indeterminate()` → `ProgressRing::new().is_active(true).is_indeterminate(true)`。
- `Image::new_with_uri(u)` → `Image::new().source(u)`（返回 `Result`，`?`/`unwrap_or_else` 降级）；
  可为空时 `source_optional(opt)`。
- `TextBlock::bold()` → `.font_weight(FontWeight::BOLD)`。
- `Slider::range(a,b)` → `.minimum(a).maximum(b)`；`Slider::on_value_changed(f64)`。
- `ComboBox::on_selection_changed(Option<usize>)`；`TextBox/AutoSuggestBox::on_text_changed(String)`。
- **`on_tapped` 已整体移除**（无 Tapped 路由事件）→ 卡片点击用 `on_pointer_released(|info: PointerEventInfo| …)`。
- **`ScrollViewer::on_view_changed` / `on_pointer_wheel` 已移除，且无替代 API** →
  滚动分页、滚动虚拟化 offset、滚轮贴顶刷新在本版**不可实现**（home.rs 已按"降级保留参数表"处理）。
  其它窗口遇到同类滚动需求，一律按"降级 + 注释说明"处理，不要自造。
- `TitleBar::new()` **无参**；`back_button_visible` → `is_back_button_visible(bool)`；事件 `on_back_requested(..)`。
- `NavigationView::selected_tag` 不存在 → 用 `on_selected_tag_changed(cb)` + 逐项 `.is_selected(bool)`；
  `NavViewItem` → `NavigationViewItem::new().tag(k).slot(Slot::Content/Icon, view)`，
  父容器 `.collection_slot(NavigationViewSlot::MenuItems, [items])`。
- 动态集合：`StackPanel::keyed_children(iter.map(|(k,v)| (k, v)))` 或
  `View::keyed_fragment(iter.map(|(k,v)| KeyedView::new(k, v)))`；
  静态元组 `View::fragment((a, b))`；**`Vec`/迭代器不能直接传 `children()`**。
- `.with_key(k)` 不存在 → `KeyedView::new(k, view)`。
- `Thickness` 字段读取 → `.left() .top() .right() .bottom()`；构造 `Thickness::new(l,t,r,b)` /
  `Thickness::uniform(v)` / `Thickness::xy(h,v)` / `Thickness::from(f64)`。
- **`.margin/.width/.height/.horizontal_alignment/.vertical_alignment/.opacity/…` 全部来自 trait
  `LayoutControl`**；`.grid_row/.grid_column` 来自 `GridChildExt`。
  文件若只做了局部 import（不是 `use windows_reactor::*`），必须显式 `use windows_reactor::{LayoutControl, GridChildExt, ...}`，
  否则报 "no method named margin"。
- `Resource<T>` / `ResourceValue` 已删除 → 直接传值。
- `ColorArgb` → `Color::argb(a,r,g,b)` / `Color::rgb(r,g,b)`。
- `Backdrop::Mica` → `WindowBackdrop::Mica`（经 `WindowVisuals`）。
- `set_backdrop` / `set_default_font_family` / `send_app_notification` / `PresenterKind` 已删除 → 删调用。
- `Callback<T>`：`.call(v)` 仍在；`Callback` 不实现 `Fn`，`SetState` 亦然（旧）。新的
  `LocalSender<Msg>::send(msg)` / `Callback<()>` 才是事件类型。

## 14. 并行迁移纪律（多 agent）

- **一个 agent 只改自己负责的文件**；公共 API（`open_*` 签名、`window_bus::WindowRequest` 变体、
  `ui::kit`、`theme::saved_window_backdrop`）**只读不改**，需要扩展时先说明。
- 校验命令（只跑 check，不跑 build；必须设 LIBCLANG_PATH）：
  ```powershell
  $env:LIBCLANG_PATH="D:\Applications\Scoop\apps\llvm\current\bin"
  cargo check --message-format short 2>&1 | Select-String "error" |
    Select-String "src\\你的文件\.rs" | Select-Object -First 60
  ```
  其它文件的报错忽略（并行迁移中尚在修复）。
- 迁移完成后，自己文件里不得再出现第 0 节任何旧符号。
