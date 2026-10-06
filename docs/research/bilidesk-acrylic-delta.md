# BiliDesk ↔ bili-rs：窗口背景材质（亚克力 / Mica / MicaAlt）视觉差异根因调查

> 调查日期：2026-10-06
> 对照方（A）：`D:\Projects\BiliDesk` —— WPF / .NET 8
> 我方（B）：`D:\Projects\bili-rs` —— Rust + windows-reactor（WinUI 3 声明式 UI）
> 库侧（C）：`D:\Projects\windows-rs` —— windows-reactor monorepo
>
> **纪律**：本次调查全程只读，未修改 A / B / C 任一文件。唯一的写入是本报告。
> **每条结论标注**：`【代码事实】`（可在代码里逐行核对）/ `【实测像素】`（对仓内现成截图做了客观采样）/ `【推断】`（由前两者推出，未直接观测）/ `【待实测】`（需要真机跑一遍才能定性）。

---

## 0. 结论摘要（TL;DR）

| # | 结论 | 等级 |
|---|---|---|
| 1 | **bili-rs 的整套材质参数（tint / luminosity / fallback / 两个滑块）根本没有送到 DWM。** windows-reactor 的 `apply_window_backdrop` 只用 XAML 的 `DesktopAcrylicBackdrop` / `MicaBackdrop`，这两个 XAML 类在绑定里是**空 vtable**，一个属性都设不了；`WindowBackdropTuning` 只在 `WindowBackdrop::Solid` 分支被读。 | 【代码事实】 |
| 2 | **「轻薄亚克力」根本不是 Thin。** reactor 把 `Acrylic` 与 `AcrylicThin` 映射到**同一个** XAML 类，没有 `Kind = Thin`。两个 XAML 类上的绑定表（`IDesktopAcrylicBackdrop_Vtbl`）是空的，说明库里**从未**请求过 Thin 预设。 | 【代码事实】 |
| 3 | **在我方仓内现成的探针截图上，Mica 与「无」逐像素完全相同，且窗口底噪点能量恒为 0.00** —— 客户区里没有任何 DWM 材质层在合成。同一批截图显示那台机器的桌面是一块纯色 `#404040`（无壁纸）。 | 【实测像素】 |
| 4 | 判定：**bili-rs 现在的「亚克力」是「WinUI 3 默认参数的 Desktop Acrylic」** —— 是 DWM 层级的**真亚克力**（不是 Mica、不是纯半透明），但**不可调、无降级、在能力探测失败的机器上完全不可见**。 | 【推断】 |
| 5 | BiliDesk 那套「三要素铁律」里，只有第 ①（材质类型）成立；第 ②（`GlassFrameThickness`）和第 ③（底色透明）在 WinUI 3 下**要么不适用、要么已由 reactor 代劳**。真正的差异不在三要素，而在 **tint/luminosity 控制权** 与 **表面色板的层次设计**。 | 【代码事实】+【推断】 |
| 6 | 有一条**不需要改库、只改 bili-rs 就能立刻看到效果**的路线（见 §4.3 路线 A）：把内容区覆写值从全透明改成低 α 中性底 + 调低卡片底 α + 给其余 6 个窗口补内容透明处理。 | 【推断】 |

---

## 步骤 1：两边「材质管线」并排时序对照表

### 1.1 BiliDesk（WPF / .NET 8）

| # | 步骤 | 文件:行号 |
|---|---|---|
| 1 | `FluentWindow()` 构造，订阅 `SourceInitialized` | `D:\Projects\BiliDesk\BiliDesk\Views\FluentWindow.cs:24-29` |
| 2 | `SetRoundCorners` → `DwmSetWindowAttribute(33, DWMWCP_ROUND=2)` | `FluentWindow.cs:35` → `Helpers\DwmInterop.cs:118-119`（常量 `:17,:20`） |
| 3 | `RestoreCaptionForDwmAnimation` → `SetWindowLongPtr(GWL_STYLE, \|WS_CAPTION)` + `SetWindowPos(SWP_FRAMECHANGED)` | `FluentWindow.cs:43` → `DwmInterop.cs:79-99`（`:91` 补位、`:92` 读回核对） |
| 4 | 挂 `WM_GETMINMAXINFO` 钩子（最大化限制在工作区） | `FluentWindow.cs:54-62`，实现 `FluentWindow.cs:334-387` |
| 5 | 订阅 `ThemeChanged` + `Settings.AcrylicChanged` | `FluentWindow.cs:67-68` |
| 6 | **`ApplyChrome()`（唯一决策入口）** | `FluentWindow.cs:70` → 定义 `:79-118` |
| 7 | `SetDarkTitleBar` → `DwmSetWindowAttribute(20, 0/1)` | `FluentWindow.cs:84` → `DwmInterop.cs:114-115` |
| 8 | `SetAcrylicBackdrop(this, true)` | `FluentWindow.cs:95` → `DwmInterop.cs:262-312` |
| 8a | Win11 判定 `Build >= 22000`，否则 `return false` | `DwmInterop.cs:266`（`:50`） |
| 8b | **★ `WindowChrome.GetWindowChrome(w).GlassFrameThickness = new Thickness(-1)`** —— 由 WPF `WindowChromeWorker` 代调 `DwmExtendFrameIntoClientArea(-1,-1,-1,-1)` | `DwmInterop.cs:278-283` |
| 8c | 无 `WindowChrome` → **直接拒绝**（返回 false） | `DwmInterop.cs:284-295` |
| 8d | `SyncCaptionForAcrylic` → 摘 `WS_SYSMENU` + `SetWindowPos(SWP_FRAMECHANGED)`（**保留** `WS_CAPTION` 以保住系统动画） | `DwmInterop.cs:305` → `:184-211` → `:222-239` |
| 8e | **★ `DwmSetWindowAttribute(hwnd, 38 /*DWMWA_SYSTEMBACKDROP_TYPE*/, 3 /*DWMSBT_ACRYLIC*/, 4)`** | `DwmInterop.cs:306`（常量 `:12,:142`，`:101-111`） |
| 9 | **先看返回值再决定底色**：成功 → `Background = Brushes.Transparent`；失败 → `SetAcrylicBackdrop(false)` + `DisableMica(=1)` + 实色 brush | `FluentWindow.cs:97-112`（理由注释 `:89-93`） |
| 10 | 表面色板覆盖 `ApplyAcrylicSurfaces()`：往 `Application.Resources` 注入 10 个直接项（优先级高于 `Colors.*.xaml` 字典项） | `Helpers\ThemeService.cs:469-543`；键清单 `:481-488`；取值 `:499-542`；关掉时 `Resources.Remove(k)` 自动回落 `:490-495` |
| 10a | 页面基底：`AppBackgroundBrush` = `0x4D` α + `#202020`/`#ECEDEF`；侧栏 `0x33` α | `ThemeService.cs:499-504` |
| 10b | 卡片/提示条 `#262626`/`#E9EAEC`；输入/浮层/Toast `#2A2A2A`/`#ECEDEF` | `ThemeService.cs:507-523` |
| 10c | 工具列 `FloatingFill*` 半透明（常态/悬停/按下 α 递增） | `ThemeService.cs:534-542` |
| 10d | **刻意不含 `OverlaySurfaceBrush`**（浮在文字上的面板必须不透明） | `ThemeService.cs:474-478` + 文档 §5① |
| 11 | 开关落盘 + 广播：`SetAcrylic(on)` → `Save()` + `AcrylicChanged?.Invoke()` | `Models\SettingsStore.cs:468-474`；字段 `:36`；事件 `:155` |
| 12 | 订阅者 A：每个 `FluentWindow` → `ApplyChrome()` | `FluentWindow.cs:68, 76`；退订 `:123` |
| 13 | 订阅者 B：`ApplyAcrylicSurfaces()` + **`Settle()`**（强制所有窗口重解析 `DynamicResource`） | `ThemeService.cs:239-243`；`Settle()` 定义 `:110` |
| 14 | 深浅主题切换时也重算表面色（α 是按当前深浅给的） | `ThemeService.cs:97, 374` |
| 15 | 设置页 UI（"实验性"胶囊 + 跟随状态的提示文案） | `Views\Pages\Settings\SettingsTabs.xaml:113-139`；文案 `ViewModels\SettingsViewModel.cs:275-277` |

### 1.2 bili-rs（Rust + windows-reactor）

| # | 步骤 | 文件:行号 |
|---|---|---|
| 1 | `Appearance` 默认值：`material: Mica, intensity: 0.66, opacity: 0.58, corner: Medium` | `D:\Projects\bili-rs\src\prefs\appearance.rs:244-258` |
| 2 | `Material` 枚举：`AcrylicThin / Acrylic / Mica / MicaAlt / Solid / None` | `prefs\appearance.rs:54-67`；`ALL` `:70-77`；`label` `:79-88` |
| 3 | 材质 → `WindowBackdrop` 的**唯一**映射函数（声明与可用性判断共用） | `prefs\appearance.rs:107-116` |
| 4 | 主窗口每帧重新发布声明：`visuals_from_saved(client_size)` → `get().apply(WindowVisuals::new()...)` | `src\app.rs:309-333`；调用点 `src\app.rs:1345` |
| 5 | `Appearance::apply(visuals)`：`.backdrop()` + `.backdrop_tuning()` + `.corner()` | `prefs\appearance.rs:900-916` |
| 5a | `Surface` 计算（两条 lerp 曲线 × 明暗分支 × `surface_strength`） | `prefs\appearance.rs:797-879`；`content_tint` `:926-928`；`mica_fallback` `:931-938`；`solid_surface` `:941-943` |
| 6 | reactor 侧接单：`Command::SetWindowVisuals` → `apply_window_visuals` | `D:\Projects\windows-rs\crates\libs\reactor\src\native\winui\mod.rs:2578` → `:1826` |
| 7 | 差异比对 `window_visual_changes()`：`backdrop` 变 或 `backdrop_tuning` 变 → 都要重建 | `mod.rs:1213-1230`（`:1218-1220`）；分发 `:1858-1868` |
| 8 | **`apply_window_backdrop(...)`** | `mod.rs:1282-1355` |
| 8a | `None` → `SetSystemBackdrop(None)` + `apply_solid_backdrop(use_tuning=false)` | `mod.rs:1303-1311` |
| 8b | `Mica` / `MicaAlt` → `MicaBackdrop::new()` + `SetKind(Base / BaseAlt)` → `IWindow2::SetSystemBackdrop` | `mod.rs:1312-1323` |
| 8c | **`Acrylic` \| `AcrylicThin` → 同一个 `DesktopAcrylicBackdrop::new()`**（注释明说「thin 没有独立预设」） | `mod.rs:1324-1334` |
| 8d | `Solid` → `SetSystemBackdrop(None)` + `apply_solid_backdrop(use_tuning=true)` | `mod.rs:1335-1342` |
| 8e | 非 `None`/`Solid` → `clear_content_backdrop()`，把**窗口内容根 Panel 的 Background 置 None（透明）** | `mod.rs:1345-1352` → `:1403-1405` → `:1407-1432` |
| 9 | `apply_window_frame()` → `DwmSetWindowAttribute(DWMWA_WINDOW_CORNER_PREFERENCE)` / `DWMWA_BORDER_COLOR` | `mod.rs:1870-1872` → `:1482-1538`（DWM 调用点 `:1512, 1525`） |
| 10 | 标题栏：`IAppWindowTitleBar3::SetPreferredTheme(UseDefaultAppMode)` | `mod.rs:1874-1886` |
| 11 | 存在 `TitleBar` 控件 → `SetExtendsContentIntoTitleBar(true)` + `SetTitleBar(el)` | `mod.rs:2081-2082`（`:2052-2053` 是关闭分支） |
| 12 | 内容底：主窗口读 `content_should_be_transparent()`，为真时把 `NavigationViewContentBackground` 覆写成**全透明** | `src\app.rs:2911` → `:2931-2941`；判据 `prefs\appearance.rs:893-895` |
| 13 | 卡片底：`kit::card_bg()`（深色 `a=0`，浅色 `a=0xB3`） | `src\ui\kit.rs:168-184` |
| 14 | 实底面板：`kit::panel_bg()`（**不透明**，两套值） | `src\ui\kit.rs:295-311`（分工说明 `:291-294`） |
| 15 | 广播：`appearance::set()` → `REVISION += 1` + `request_save()` + `notify_subscribers()` | `prefs\appearance.rs:359-364`、`:427-429`；订阅 `subscribe_checked` `:423-425` |
| 16 | 每个窗口收到后重跑 `view()`，重新发布 `window_visuals`（例：外观窗） | `src\ui\appearance_window.rs:47-53`、`:79`；主窗 `src\app.rs:1345` |

### 1.3 并排差异（一眼可见的部分）

| 环节 | BiliDesk | bili-rs | reactor |
|---|---|---|---|
| 材质落地 | `DwmSetWindowAttribute(38, 3)` | 不自己调 | `IWindow2::SetSystemBackdrop(XAML 类)`，由 WinUI 3 内部落到 DWM |
| 客户区玻璃扩展 | `WindowChrome.GlassFrameThickness = -1` | — | 不做（WinUI 3 整窗即客户区） |
| `DwmExtendFrameIntoClientArea` | 由 WPF `WindowChromeWorker` 调 | **全仓 0 处** | **全仓 0 处** |
| `WS_CAPTION` / `WS_SYSMENU` 增删 | 有（`DwmInterop.cs:79-99, 222-259, 344-381`） | — | **全仓 0 处** |
| `WS_EX_LAYERED` / `SetLayeredWindowAttributes` | — | — | 仅 `src\app\transient_menu.rs:69-74`（弹出菜单），**主窗口不参与** |
| tint / luminosity | 不设（走 DWM 默认） | **算了但送不出去** | **从不读**（`Solid` 之外） |
| tint 颜色 | 不设（系统从壁纸推导） | `content_tint()` 算 `#212327`/`#FFFFFF` | **从不读** |
| 材质不可用时的回落色 | `DisableMica(1)` + 实色 brush | 算了 `fallback_color` | **从不读**（只在 `mod.rs:1360` 的文档注释里出现） |
| 内容底透明 | `Background = Brushes.Transparent`（且**先验材质成功**） | `clear_content_backdrop()`（库做）+ `NavigationViewContentBackground` 覆写（自己做，仅主窗） | `mod.rs:1351` |
| 表面色板"跟着开关换一套 α" | 有（`ApplyAcrylicSurfaces()` 10 键 + `Settle()`） | **无**（`kit.rs` 每次按 `system_is_dark()` 现算，不看材质开关） | — |

---

## 步骤 2：视觉差异的候选成因逐条判定

> 图例：`✅ 已满足` / `❌ 未做` / `⚠️ 有问题` / `— WinUI 3 下不适用`

| # | 可能成因 | BiliDesk 怎么做 | bili-rs 怎么做 | 会不会造成用户看到的差异 | 验证方法 | 判定 |
|---|---|---|---|---|---|---|
| 1 | **材质类型选错（Thin vs Base vs MicaAlt）** | 只设 `3 = Acrylic`，无 Thin 概念 | `AcrylicThin` 与 `Acrylic` 落**同一个** XAML 类 | **会**。「轻薄亚克力」不是 Thin，且两者除 tint 外无差别 —— 而 tint 又被忽略 ⇒ **两档实际像素相同** | 同时选两档，用 §5 的采样脚本比窗口底色 | ❌ **`AcrylicThin` 是空档**（`mod.rs:1324-1334`）。`IDesktopAcrylicBackdrop_Vtbl` 为空表（`bindings.rs:10200-10202`）证明库里连 Kind 的 setter 都没接 |
| 2 | **窗口底色不透明度（根容器不透明 ⇒ 材质被盖住）** | `Background = Brushes.Transparent`，且**先验材质成功**（`FluentWindow.cs:94-102`） | 主窗口：把 `NavigationViewContentBackground` 覆写成全透明（`app.rs:2931-2941`）；根 Grid 无背景 | **不会（反而更透明）**。宿主侧做得比 BiliDesk 更彻底 | — | ✅ 已满足，且优于对照方。**但**：`content_should_be_transparent()` 依赖 `backdrop_is_supported()`，一旦它返回 false 就回落成不透明（见 #11） |
| 3 | **表面色板是否半透明** | 有整套 `ApplyAcrylicSurfaces()`（`ThemeService.cs:469-543`） | `card_bg` 深色 `a=0` / 浅色 `a=0xB3`（`kit.rs:168-184`）；`panel_bg` 不透明（`kit.rs:295-311`） | **会**。深色下卡片**完全没有填充**，只有描边 —— 观感是「黑板 + 描边」；BiliDesk 深色亚克力下卡片是**不透明 `#262626` 实块**。这是最直观的"层次感缺失"来源 | 两边各截一张深色首页，比卡片内部与底色的明度差 | ❌ **未做"跟着材质开关换一套 α"**。深色卡片应给不透明实色（对照 BiliDesk），而不是 `a=0` |
| 4 | **tint / luminosity / 统一 attenuated backdrop** | 不设 tint，走 DWM 默认（系统从壁纸推导） | 算了但**送不出去** | **会，且这是最大的一条**。DWM/WinUI 的默认 luminosity 层由系统决定，我方无法调；BiliDesk 同样无法调，但 BiliDesk 的底色是**近透明**（`0x4D`）所以默认层的效果直接透出来，我方是**全透明**底 + 自己的卡片层，观感结构完全不同 | 见步骤 3 的实测方法 | ❌ **`backdrop_tuning` 整组未被消费**（`mod.rs:1282-1355` 全程无 `tint_opacity`/`luminosity_opacity`/`tint_color` 读取；只有 `apply_solid_backdrop` `:1390/:1395` 读 `tint_color`/`tint_opacity`） |
| 5 | **深浅主题各一套 α** | 明确两套（`ThemeService.cs:499-542`） | 每个取色函数都 `dark()` 分支（`kit.rs:113-115` + 各函数） | 不会 | — | ✅ 已满足 |
| 6 | **圆角是否裁到 backdrop** | `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`（`DwmInterop.cs:118-119`） | `WindowCorner::Round/RoundSmall/DoNotRound` → 同属性（`appearance.rs:911-915` → `mod.rs:1482-1488`） | 不会 | — | ✅ 已满足（同一条 DWM 属性、同一套取值） |
| 7 | **「浮在图片上的控件」vs「浮在文字上的面板」区分** | 明确区分且写进注释（`ThemeService.cs:474-478`，刻意不含 `OverlaySurfaceBrush`） | `card_bg` 半透明 / `panel_bg` 不透明，注释写明分工（`kit.rs:162-167`、`:291-294`） | 不会（设计意图一致） | — | ✅ 已满足 |
| 8 | **WinUI 3 `SystemBackdrop` 自动设内容底透明，宿主又画不透明底色 ⇒ 材质被盖** | — | reactor 已 `clear_content_backdrop()`（`mod.rs:1351`）；宿主没再画不透明底 | 不会 | — | ✅ 不存在该问题（已排查） |
| 9 | **hue 二次调色（半透明底叠在材质上导致偏色）** | 页面底 `0x4D` + `#202020`/`#ECEDEF`（中性，不掺主题色） | 想要的是 `content_tint()`（`#212327` 冷调近黑 / `#FFFFFF`）—— **但送不出去** | **会**，方向相反：实际生效的是 **WinUI 默认 tint**（从壁纸推导），不是应用想要的 `#212327` 冷调近黑。深色下这会让"毛玻璃底盘"偏成壁纸色而不是设计色 | 同一台机器、同一张壁纸，对比我方与 BiliDesk 的窗口底色色相 | ❌ **未做**（`content_tint()` 是死代码路径） |
| 10 | **bili-rs 自己没声明窗口主题** | `SetDarkTitleBar` 显式设（`FluentWindow.cs:84`） | `apply()` **从不调** `.theme(...)` ⇒ `WindowTheme::System` | 潜在。若系统深浅与应用色板判断不同步（两者都读 `AppsUseLightTheme`，实际同源），影响有限 | — | ⚠️ 可忽略（同源判据） |
| 11 | **`backdrop_is_supported()` 门槛导致材质整体不可见** | 无此机制（靠 `Build >= 22000` + 有无 `WindowChrome`） | `content_should_be_transparent()` 直接依赖它（`appearance.rs:893-895`）；为 false 时页面底**保持不透明**，材质被完全盖住且用户毫无提示 | **极可能是"看起来不一样"的主因** | 见步骤 3 的实测像素证据 + §5 复现脚本 | ⚠️ **【实测像素】强指向这条**：`_probe_mica.png` 与 `_probe_none.png` 逐像素相同 |
| 12 | **只有主窗口处理了内容透明，其余窗口全漏** | 所有 `FluentWindow` 子类统一走 `ApplyChrome()` | `content_should_be_transparent()` 在**全仓只被用过一次**（`app.rs:2911`）。播放/直播/UP/合集/文章/外观/取色窗口都没有对应处理 | **会**（播放窗是与 BiliDesk `PlayerWindow` 最直接的对照面） | 逐个窗口开，看背景 | ❌ **未做**（`grep -rn "content_should_be_transparent\|NavigationViewContentBackground" src` 只有 `app.rs` 一处调用点） |
| 13 | **拖滑块时重建 backdrop（性能，非视觉）** | 不适用（改的是资源字典） | `window_visual_changes` 把 `backdrop_tuning` 变化也算成要重建（`mod.rs:1219-1220, 1858`），而 tuning 根本没被用 ⇒ **每次拖动都是一次纯浪费的 `SetSystemBackdrop` 重建** | 不造成视觉差异，但造成拖动卡顿（`appearance.rs:353-358` 自己也承认） | 拖浓度滑块，看帧率 | ❌ 性能问题（`appearance.rs:962-991` 的两个测试因此在测一个没有效果的量） |
| 14 | **WS_CAPTION / WS_SYSMENU 纠缠** | 有完整一套（`DwmInterop.cs:79-99, 222-259, 344-381`） | 全仓无 | 不影响材质观感 | — | — **WinUI 3 下不适用**（WinUI 3 不自绘标题栏样式位，也不会出现 DWM 系统按钮与自绘按钮叠加） |

---

## 步骤 3：代码级定性 —— bili-rs 现在到底是「真亚克力」还是别的

### 3.1 落到了哪个 Win32 / WinUI API

| 问题 | 答案 | 证据 |
|---|---|---|
| 设的 `DWMWA_SYSTEMBACKDROP_TYPE` 是哪个值？ | **没有直接设。** reactor 走 `IWindow2::SetSystemBackdrop(&DesktopAcrylicBackdrop)`，由 WinUI 3 内部落到 `DWMSBT_ACRYLIC (3)`。整个 reactor 库唯一直接调 `DwmSetWindowAttribute` 的函数是 `apply_window_frame`，只写 `DWMWA_WINDOW_CORNER_PREFERENCE` 与 `DWMWA_BORDER_COLOR` | `mod.rs:1327-1334`（SetSystemBackdrop）、`mod.rs:1506-1536`（DWM 调用） |
| 有没有传 tint 相关的伴随属性？ | **没有。** `apply_window_backdrop` 的 `match visuals.backdrop` 四条分支里，只有 `Solid` 分支经 `apply_solid_backdrop` 读了 `tint_color` / `tint_opacity`；`luminosity_opacity` 与 `fallback_color` 在整个 native 层**一次都没被读过** | `mod.rs:1302-1343`（match 全貌）、`mod.rs:1385-1400`（唯一消费者）、`mod.rs:1360`（`fallback_color` 只出现在文档注释） |
| 客户区玻璃扩展在 WinUI 3 里对应什么？ | **不需要，也确实没有。** WinUI 3 窗口创建时整个窗口就是客户区；reactor 在有 `TitleBar` 控件时调 `SetExtendsContentIntoTitleBar(true)` + `SetTitleBar(el)`。**全仓 0 处 `DwmExtendFrameIntoClientArea`** | `mod.rs:2081-2082`；`grep DwmExtendFrameIntoClientArea` 在 `windows-rs\crates\libs\reactor\src` 下 0 命中 |
| 有没有 `WS_EX_LAYERED` / `SetLayeredWindowAttributes`？ | **主窗口没有。** 只在弹出菜单的瞬态窗口上用（`SetWindowLongW(GWL_EXSTYLE, \|WS_EX_LAYERED)` + `SetLayeredWindowAttributes(..., LWA_ALPHA)`） | `D:\Projects\windows-rs\crates\libs\reactor\src\app\transient_menu.rs:69-74` |

### 3.2 「Thin 缺失」的绑定层铁证

```
IDesktopAcrylicBackdrop_Vtbl            // bindings.rs:10200-10202
{
    base__: IInspectable_Vtbl,          // ← 空表，一个方法都没有
}

IDesktopAcrylicController_Vtbl          // bindings.rs:10270-10312
{
    base__, FallbackColor/SetFallbackColor,
    LuminosityOpacity/SetLuminosityOpacity,
    TintColor/SetTintColor,
    TintOpacity/SetTintOpacity,
    Kind/SetKind(DesktopAcrylicKind),   // ← Thin/Base 在这里
}
```

即：**能力齐全的接口（`IDesktopAcrylicController`）在绑定里存在，但 `apply_window_backdrop` 用的是没有成员的 XAML 类。** 这不是"WinUI 3 不支持"，是库侧没接。

### 3.3 实测像素证据（客观采样，非目测描述）

仓内已有探针脚本 `.scratch\_mat_probe.ps1`（它本来会打印采样值，但输出没落盘）。我对它产出的 6 张截图重新做了采样，脚本放在临时目录（未写入任何仓库）。

**采样方法**：12×12 像素块取均值（记 `mean`），同时算**相邻像素差的均值** `hf`（高频能量）。DWM 的 Mica / Acrylic **一律自带噪声纹理**（仓内 `msix\staging\Microsoft.UI.Xaml\Assets\NoiseAsset_256x256_PNG.png` 就是那份噪声资产），所以 `hf` 是判断"材质层到底有没有在合成"最直接的指标。

| 截图 | 窗口内采样点（9 列 × 3 行 = 27 点） | `hf` |
|---|---|---|
| `_probe_mica.png` | `#1B1B1C` / `#151517` | **全部 0.00** |
| `_probe_mica_alt.png` | `#1B1B1C` / `#151517` / `#212225` / `#222325` | **全部 0.00** |
| `_probe_none.png` | `#1B1B1C` / `#151517` | **全部 0.00** |
| `_probe_solid.png` | `#121417` / `#111316` | **全部 0.00**（正确，纯色本就无噪声） |
| `_probe_acrylic.png` | 内容丰富，窗口底出现 `#7C6E63`（暖棕）等非中性色 | 0.00 ~ 55.87（多数落在图片/卡片上，难分离） |
| `_probe_acrylic_thin.png` | 窗口底出现 `#3C413E` / `#3D423F` / `#3B403D` / `#363B39` / `#2E3230` 等**带轻微抖动的非均匀**色 | 0.06 ~ 0.27（低但非零） |

**三条硬结论**：

1. **`Mica` 与 `None` 逐像素完全相同。** 在同一窗口几何下，两张截图在 `y=530` 的等值区间边界与颜色**完全一致**（`[494..912]=#1B1B1C`、`[914..1207]=#151517`、`[1208..1706]=#1B1B1C`），`y=1015` 同样一致（`[494..912]=#1B1B1C`、`[914..1706]=#151517`）。
   ⇒ **在这台机器上，Mica 材质没有任何可见贡献。**

2. **窗口底噪点能量恒为 0.00。** 27 个采样点无一例外。DWM 材质必然带噪声，`hf = 0.00` ⇒ **客户区里没有任何 DWM 材质层在合成**，看到的是一块被 XAML 不透明层画出来的平板。

3. **那台机器的桌面本身是一块纯色 `#404040`**（`_probe_mica_alt.png` 中 `x < 500` 区域，`hf = 0.00`）—— 典型的虚拟机 / 无壁纸环境。即便材质在合成，采样一块纯灰也只会得到一块灰。

**纯色路径是正确的对照组**：`_probe_solid.png` 窗口底实测 `#121417` / `#111316`，与 `solid_surface(dark=true, 0.58)` = `#1E2126` @ `a=148` 叠黑底的算术结果（`148/255 × (30,33,38) = (17,19,22) = #111316`）**吻合**。说明 `apply_solid_backdrop` 这条路走通了，问题不在窗口/内容根的 alpha 合成，而在**材质层本身没进来**。

### 3.4 判定

> **bili-rs 现在的"亚克力"是「WinUI 3 默认参数的 Desktop Acrylic」。**

拆开说：

| 问 | 答 |
|---|---|
| 是 DWM 层级的**真亚克力**（而非 Mica / 非纯半透明）吗？ | **是**，只要 `SetSystemBackdrop` 真的装上且 `backdrop_is_supported()` 为真。落点是 `DWMSBT_ACRYLIC = 3`。 |
| 是「**真·亚克力**」这个观感吗？ | **不是。** 缺三样：① **噪声**（在支持的机器上由 DWM/WinUI 提供，但在不支持时会整层消失）；② **tint 颜色控制**（`content_tint()` 是死代码）；③ **浓淡/通透度控制**（两个滑块都是空操作）。 |
| 「轻薄亚克力」是 Thin 吗？ | **不是。** 库里从未设过 `Kind = Thin`（`mod.rs:1324-1334` + `bindings.rs:10200-10202`）。它与「标准亚克力」的**唯一**差别在宿主侧算出的 tint，而 tint 又不被消费 ⇒ **两档几乎必然像素相同**。 |
| 在能力探测失败的机器上呢？ | **完全不可见**，而且宿主侧会把内容底退回不透明（`appearance.rs:893-895`）。用户看到的是"选了什么材质都一样"。这是 §3.3 里 Mica ≡ None 的**首选解释**（推断）：`MicaController::IsSupported()` 返回 false → `content_should_be_transparent()` false → `NavigationViewContentBackground` 不被覆写 → WinUI 自己的 `LayerFillColorDefault` 不透明层（`#151517` / `#1B1B1C`，与实测值吻合）盖住整个客户区。 |

---

## 步骤 4：可落地的修复方案

### 4.1 方案总表

| 编号 | 改什么 | bili-rs 现状 | 建议改法（具体到文件 / 函数 / API） | 侧 | 量 | 需真机验证 | 风险 | 优先级 |
|---|---|---|---|---|---|---|---|---|
| **F1** | **给内容区一层低 α 中性底，取代"全透明"** | `NavigationViewContentBackground` 被覆写成 `a=0`（`app.rs:2931-2941`） | 在 `app.rs:2911-2941` 把覆写值从 `Color{a:0,…}` 改成按 `system_is_dark()` 取 `0x4D` α + `#202020` / `#ECEDEF`（与 BiliDesk `ThemeService.cs:499-501` 同值同源）。**这是"能立刻看出变化"的最小改动** | 只改 bili-rs | **S** | 是 | 低：只是多一层半透明底，材质仍在下面；若觉得偏灰就把 α 往下调到 `0x33` | **P0** |
| **F2** | **把"材质不可用"变成用户可见的信息** | `backdrop_is_supported()` 为 false 时静默回落成不透明（`appearance.rs:893-895`） | 在 `Appearance::content_should_be_transparent()` 旁边加一个 `pub fn unsupported_reason(self) -> Option<&'static str>`；`ui\appearance_window.rs:98-109` 的材质区下方，已选中的那一档旁显示"当前系统/驱动不支持，已回落到纯色"。同时在 `Appearance::apply()` 走一次 `diag!("[appearance] backdrop={:?} supported={}", …)`（`crate::core::diag::diag` 已在 `appearance.rs:32` 引入）—— 这一条诊断日志是后续所有验证的前提 | 只改 bili-rs | **S** | 是 | 无 | **P0** |
| **F3** | **`AcrylicThin` 降级为"标准亚克力"或直接隐藏** | `Material::AcrylicThin`（`appearance.rs:56`）映射到与 `Acrylic` 同一个 XAML 类 | 二选一：<br>(a) **诚实降级**：`Material::ALL`（`:70-77`）去掉 `AcrylicThin`，`migrate_legacy_backdrop`（`:641-649`）把它迁到 `Acrylic`，`appearance_window.rs` 的两行三列改成两行三列的另一排布；<br>(b) **先只改文案**：`label()`（`:79-88`）改成「标准亚克力（轻）」并在 UI 上注明"与标准亚克力同材质"。<br>真实 Thin 需要 **F6** | 只改 bili-rs | **S** | 是（改完两档应像素一致） | 低，但要处理老配置迁移 | **P0** |
| **F4** | **深色主题的卡片补上实底** | `kit::card_bg()` 深色 `a=0`（`kit.rs:169-175`），只有 1px 描边 | 深色改成**不透明** `#262626`（对齐 BiliDesk `ThemeService.cs:507-509` 的深色值）；浅色从 `0xB3`（70%）下调到 `0x4D`（30%）左右，让卡片之间的缝能看见材质 | 只改 bili-rs | **S** | 是 | 中：会改变深色首页的整体观感（从"黑板"变成"黑板 + 卡片"），需与用户确认 | **P1** |
| **F5** | **其余 6+ 个窗口补内容透明处理** | `content_should_be_transparent()` 全仓只被 `app.rs:2911` 用过一次 | 对 `window\player.rs`、`window\live.rs`、`window\up.rs`、`window\pgc.rs`、`window\article.rs`、`ui\appearance_window.rs`、`ui\color_picker_window.rs` 逐个核对根容器有没有铺不透明底；铺了的改成读 `get().content_should_be_transparent()`。注意 `window\player.rs:10169` 的根 `Grid::new()` 目前没有 background，这部分已经是好的 | 只改 bili-rs | **M** | 是 | 低 | **P1** |
| **F6** | **让 `backdrop_tuning` 真正生效（含 Thin / fallback）** | `apply_window_backdrop` 用的是**空 vtable** 的 XAML 类；`tint_opacity`/`luminosity_opacity`/`tint_color`/`fallback_color` 全部不被消费 | 库侧 `D:\Projects\windows-rs\crates\libs\reactor\src\native\winui\mod.rs`：<br>① 把 `apply_window_backdrop`（`:1282`）从 XAML `MicaBackdrop`/`DesktopAcrylicBackdrop` 改回 **composition controller**（`MicaController` / `DesktopAcrylicController` + `SystemBackdropConfiguration`），并在 `WindowBackdrop::AcrylicThin` 分支调 `SetKind(DesktopAcrylicKind::Thin)`；<br>② 装之前调 `SetTintColor` / `SetTintOpacity` / `SetLuminosityOpacity` / `SetFallbackColor`（全部在 `IDesktopAcrylicController_Vtbl` `bindings.rs:10270-10284` 里已绑好）；<br>③ 把已经写好但没人用的 `BackdropHost`（`mod.rs:1238-1276`，含 `controller`/`targets`/`configuration` 三个字段）真正接回去。<br>**注意**：`mod.rs:1289-1296` 的注释记录了"上一版走 composition 时每个手搓件都是错误观感的来源"。要接回去，必须让 WinUI 的主题传播 / 输入激活状态 / 默认不透明度由 `SystemBackdropConfiguration` 承担，而不是自己写。 | **改库** | **L** | 是 | **高**：这是把一个已知的"曾经做错"的路子重新做对；建议先用独立的 `WindowBackdrop::AcrylicTuned` 变体并行灰度，不动现有四档 | **P0**（唯一能让"真亚克力"名副其实的路） |
| **F7** | **修 fallback 缺失导致的"整块看不见东西"** | `fallback_color` 完全未被消费；`content_should_be_transparent()` 是宿主侧的唯一兜底 | 随 F6 一起在库侧接 `SetFallbackColor`；或宿主侧在 `appearance.rs:893-895` 的判据里改成"材质可用 **或** 至少能画出 fallback" | 改库 / 只改 bili-rs | S（宿主侧）/ M（库侧） | 是 | 低 | **P1** |
| **F8** | **拖滑块不再重建 backdrop** | `backdrop_tuning` 变化被算作需重建（`mod.rs:1219-1220, 1858`） | F6 落地后，`backdrop_tuning` 变化应走"更新已装控制器"而不是"重建"；`mod.rs:1219-1220` 的比对粒度需要细化 | 改库 | **M** | 是 | 低 | **P2** |
| **F9** | **删掉/改造那两个在测无效量的测试** | `slider_travel_is_never_degenerate`（`appearance.rs:962-991`）、`acrylic_thin_is_lighter_than_base`（`:993-1007`）断言的是 `Surface` 的算术，而 `Surface` 对 Mica/Acrylic 不产生任何渲染影响 | F6 落地后加一个"tuning 真的被下发"的断言（需要库侧暴露一个"最后一次下发的 tuning"测试钩子）；F6 之前，把这两个测试的注释改成"这是纯算术测试，不反映渲染结果" | 只改 bili-rs（+ 库侧钩子） | **S** | 否（但会误导后来人） | 无 | **P2** |

### 4.2 F6 的库侧改动点（精确定位）

```
D:\Projects\windows-rs\crates\libs\reactor\src\native\winui\mod.rs

  :1282-1355  fn apply_window_backdrop(...)        ← 主改点
      :1312-1323  Mica | MicaAlt    → MicaBackdrop（XAML）
      :1324-1334  Acrylic | AcrylicThin → DesktopAcrylicBackdrop（XAML，vtable 为空）★ 问题在这里
  :1238-1276  struct BackdropHost                  ← 已经写好、但永远拿到 None 的死结构
  :1364-1375  pub fn backdrop_is_supported(...)    ← 只调 IsSupported，不做别的
  :1385-1400  fn apply_solid_backdrop(...)         ← 唯一读 tuning 的地方

D:\Projects\windows-rs\crates\libs\reactor\src\native\winui\bindings.rs
  :10200-10202  IDesktopAcrylicBackdrop_Vtbl   ← 空表（证明 XAML 类无成员）
  :10270-10312  IDesktopAcrylicController_Vtbl ← FallbackColor / LuminosityOpacity /
                                                     TintColor / TintOpacity / Kind
  :14875-14998  MicaController 的 SetKind / SetTintOpacity
  :29420-29459  MicaBackdrop（XAML）
```

宿主侧对应要跟着改的地方：`D:\Projects\bili-rs\src\prefs\appearance.rs:797-879`（`Surface` 计算）与 `:900-916`（`apply`）—— 一旦 tuning 生效，这两段从"死代码"变成"真正的设计"，`appearance.rs:962-1007` 的测试也才有意义。

### 4.3 ⭐「不需要改库、只改宿主就能显著改善」的路线

**路线 A（推荐先做，半天量级）**：

1. **F1** —— `app.rs:2931-2941`，`NavigationViewContentBackground` 的覆写值从 `a=0` 改成 `0x4D` α + 中性色。
   *为什么有效*：WinUI 3 的 `SystemBackdrop` 默认 tint/luminosity 往往偏亮偏灰，零底色会让内容直接骑在模糊影像上，文字对比度不稳、整体"发灰"。加一层 30% 的中性底之后，DWM 的材质采样仍然透得上来（30% 不挡），但界面立刻回到"有底"的稳定状态 —— 这正是 BiliDesk 反复调了两轮才落到的位置（`ThemeService.cs:497-501`，注释里明确写着"页面底压到很低的透明度(让亚克力质感透出来)"）。
2. **F4** —— `kit.rs:168-184`，浅色卡片 α 从 `0xB3` 下调、深色卡片给不透明实色。
   *为什么有效*：深色下 `a=0` 意味着卡片内部与窗口底色**完全同色**，观感是"黑板 + 描边"；给实色后卡片才"浮起来"，同时卡片**之间**的缝仍透材质 —— 这正是 BiliDesk 深色亚克力的做法。
3. **F2** —— 加一行 `diag!` 把 `backdrop_is_supported()` 的结果打出来。
   *为什么必要*：这是**唯一**能一次性确认 §3.3 那条"Mica ≡ None"的手段，也是后续所有判断的地基。
4. **F5** —— 给播放窗等其余窗口补内容透明处理。

**肉眼验证方法（每一条都写清怎么验）**：

| 目的 | 怎么做 | 期望 |
|---|---|---|
| 材质到底有没有在合成 | 把窗口**缩小**、放在一张**高饱和**壁纸（或一个纯色 `#FF00FF` 的窗口）前面；对窗口内一块 12×12 区域算相邻像素差均值（脚本见 §5） | `hf > 0.3` ⇒ 材质在合成；`hf == 0` ⇒ 没有 |
| 亚克力有没有真的"透" | 桌面铺纯色 `#FF00FF`，看窗口空白处（卡片之间的缝、侧栏空白） | 应能看到偏紫的模糊色；看不到就是被不透明层盖住 |
| 调 F1 前后 | 同一壁纸、同一窗口位置，只改 `NavigationViewContentBackground` 的 α | 空白处从"发灰无底"变成"有色但稳" |
| 调 F4 前后 | 深色主题首页，比对"卡片内部"与"卡片之间缝隙"的明度 | 卡片应比缝隙**亮一档**（浮起来），而不是完全同色 |
| Mica vs 无 | 两种材质各截一张同位置图，跑 §5 脚本 diff | 不应逐像素相同 |
| AgX / 色彩 | 两边同机器同壁纸截窗口内同一坐标，比 RGB | 应能看到 `content_tint()` 生效后的偏冷近黑 vs 现在跟随壁纸的色相 |

---

## 步骤 5：附 —— 跨项目移植检查清单（BiliDesk 文档 §8 逐条对照）

| # | BiliDesk §8 清单项 | bili-rs 状态 | 依据 |
|---|---|---|---|
| 1 | 窗口是 `WindowStyle=None` **且**挂了 `<shell:WindowChrome>`（否则实现返回 `false`） | — **不适用** | WinUI 3 用 XAML `Window`，没有 `WindowChrome` 概念。等价物是 reactor 的 `SetExtendsContentIntoTitleBar(true)`（`mod.rs:2081`），bili-rs 每个窗口都挂了 `TitleBar`（`app.rs:2918`、`live.rs:1720`、`player.rs:10177`） |
| 2 | `GlassFrameThickness = -1`，**不要**自己调 `DwmExtendFrameIntoClientArea` | ✅ **满足（天然满足）** | `grep DwmExtendFrameIntoClientArea` 在 `D:\Projects\windows-rs\crates\libs\reactor\src` 与 `D:\Projects\bili-rs\src` 下均 **0 命中**。WinUI 3 整窗即客户区，不需要扩展 |
| 3 | 材质类型设成 `3`，且在 `SourceInitialized` 里 | ⚠️ **部分满足** | 值对（XAML `DesktopAcrylicBackdrop` → WinUI 内部落 `DWMSBT_ACRYLIC=3`，`mod.rs:1327-1334`）；但时机不同 —— bili-rs 是在 `Root::view()` **每帧**重新声明（`app.rs:1345`），不是"窗口显示之前一次"。WinUI 的 `SystemBackdrop` 支持运行时切换，所以能工作，但也意味着每帧有机会重建 |
| 4 | `Background` 设成透明，**且必须确认材质真的设成功了**再设 | ✅ **满足，且优于对照方** | `Appearance::content_should_be_transparent()`（`appearance.rs:893-895`）就是"先确认能力再决定透明"；reactor 另外把内容根 Panel 的 Background 清成透明（`mod.rs:1351`）。BiliDesk 靠"看 `SetAcrylicBackdrop` 的返回值"（`FluentWindow.cs:94-102`），我方靠 `backdrop_is_supported()`，等价 |
| 5 | 页面基底笔刷准备**半透明**版本 | ❌ **部分未做** | 主窗口做到了（`app.rs:2931-2941`，全透明比 BiliDesk 的 `0x4D` 还透）；但 `content_should_be_transparent()` **全仓只被用过一次**，播放/直播/UP/合集/文章/外观/取色窗口都没有对应处理 |
| 6 | 区分"浮在图片上的控件"（可半透明）与"浮在文字上的面板"（必须不透明） | ✅ **满足** | `kit::card_bg()` 半透明（`kit.rs:168-184`，注释 `:162-167` 明确写了"卡片若铺成不透明，会把背景材质整块盖住"）vs `kit::panel_bg()` 不透明（`kit.rs:295-311`，注释 `:291-294`） |
| 7 | 处理 `WS_CAPTION`：要动画就补、要全屏盖任务栏就摘，两者时机不同 | — **不适用** | reactor 与 bili-rs 全仓无 `SetWindowLongPtr` 改 `GWL_STYLE`。WinUI 3 自绘标题栏不摘样式位 |
| 8 | 亚克力时摘 `WS_SYSMENU` 而不是 `WS_CAPTION` | — **不适用** | 同上；WinUI 3 不会出现 DWM 系统按钮与自绘按钮叠加 |
| 9 | 开关变化后广播给**所有已开窗口** + 强制 `Settle()` 刷 `DynamicResource` | ✅ **满足（机制不同但等价）** | `appearance::set()` → `notify_subscribers()`（`appearance.rs:359-364, 427-429`）；死订阅有回收（`retain_live_subscribers` `:456-494` + `prune_dead_subscribers` `:446-448`）；reactor 每帧比对 `window_visual_changes`（`mod.rs:1213-1230`），不需要 WPF 的 `Settle()` |
| 10 | 深浅主题各准备一套 α 值 | ✅ **满足** | `kit.rs:113-115` 的 `dark()` 是全站唯一判据，每个取色函数都分两支 |
| **11** | **（清单外，我方额外发现）材质参数根本没下发到 DWM** | ❌ **未做 —— 这是最大缺口** | `mod.rs:1302-1343` 的四条分支全程不读 `backdrop_tuning`；`luminosity_opacity` 与 `fallback_color` 在 native 层 0 读点；`IDesktopAcrylicBackdrop_Vtbl` 为空表（`bindings.rs:10200-10202`） |
| **12** | **（清单外）`AcrylicThin` 不是 Thin** | ❌ **未做** | `mod.rs:1324-1334` 两档映射同一个 XAML 类；`SetKind` 只在未被使用的 `IDesktopAcrylicController` 上（`bindings.rs:10309-10312`） |

---

## 步骤 6：本次调查的诚实边界（哪些是看到的，哪些是推的）

### 看到的（截图）

| 图 | 我实际看到的 |
|---|---|
| `D:\Projects\BiliDesk\docs\screenshot-home.jpg` | 浅色主题，窗口坐在蓝青色渐变壁纸上。**左侧导航栏（≈x170-280）明显有一层自上而下的蓝→白渐变**（壁纸透出）；主内容卡片区基本是不透明浅灰；右下角工具列胶囊半透明可见底下的封面。**整体接近"不透明的浅色 UI + 边缘轻微通透"，不是强毛玻璃。** |
| `D:\Projects\BiliDesk\docs\screenshot-player.jpg` | 浅色主题。左侧视频区纯黑（不透明）；右侧信息栏浅灰，右上角有极轻微蓝调；标题栏带一点渐变。同样偏不透明。 |
| `D:\Projects\bili-rs\.scratch\palette\light_home.png` | 浅色主题，最大化。**整窗底是一块平坦的中灰**（目测 ≈`#7E8082`），卡片是更亮的近白。**没有可见的噪声纹理、模糊边缘或壁纸色相。** |
| `D:\Projects\bili-rs\.scratch\_ck8_focus.png` | 深色主题，最大化。整窗是**均匀的近黑板**（≈`#1B1B1F`），卡片靠 1px 描边界定，卡片内部与底色同色（对应 `card_bg` 深色 `a=0`）。 |
| `D:\Projects\bili-rs\.scratch\_probe_acrylic.png` | 深色，窗口未最大化，身后是 PiliPlus。**窗口左半部能看到一块模糊的暖色/奶油色区域**（≈ x430-790, y235-730），说明 Acrylic 在采样身后内容；窗口右半部偏暗。**这个左右不均是【待实测】项**（窗口边界/背后窗口边界无法从压缩图可靠区分）。 |
| `D:\Projects\bili-rs\.scratch\_ck8_sheet.png` | 四种材质（深色、外观对话框裁切）的并排。四行底色**只在中间偏右有一处极淡的明暗差别**，其余完全一致；都看不出噪声或模糊。 |

### 客观测到的（像素采样，非目测）

见 §3.3：Mica ≡ None 逐像素相同；窗口底 `hf = 0.00`；桌面为纯色 `#404040`；`Solid` 与算术预期吻合。

### 推的（无直接观测）

- §3.4 最后一行"`MicaController::IsSupported()` 返回 false ⇒ `content_should_be_transparent()` false ⇒ WinUI 自己的 `LayerFillColorDefault` 不透明层（`#151517`/`#1B1B1C` 与实测吻合）盖住客户区" —— 这是**首选假设**，但我**没有**在那台机器上跑过 `IsSupported()`。
- §2 第 3、4、9 行的"会造成差异" —— 基于"tint 不被消费"这个代码事实 + BiliDesk 文档对 tint/luminosity 的描述，**未经我方真机 A/B 验证**。

### 待实测（我没有条件做，需要真机）

1. 在**有壁纸**的 Win11 机器上，选「标准亚克力」，把窗口缩到 800×600 放在纯色 `#FF00FF` 窗口前面 → 空白处应见到偏紫的模糊色；并跑 §5 脚本确认 `hf > 0.3`。
2. 打开 stderr，确认 F2 打的 `backdrop_is_supported()` 结果。
3. 我方 vs BiliDesk **同机器同壁纸**的并排截图（同一坐标采样比 RGB），这是判定"色相差异"唯一可靠的办法 —— 我手上两张 BiliDesk 截图与四张我方截图**不是同机器同壁纸同窗口尺寸**，不能直接做差分。

---

## 步骤 7：复现与验证脚本（放在临时目录，**未写入任何仓库**）

```powershell
# C:\Users\zcg\AppData\Local\Temp\opencode\probe_noise.ps1
# 用途：对一张整屏截图，在 12x12 像素块上算均值 + 相邻像素差均值(hf)。
#   hf > 0.3  => 该区域有纹理（噪声 / 图片 / 渐变）=> 材质层很可能在合成
#   hf == 0   => 纯色平板 => 没有 DWM 材质在合成
# 用法：把 $dir 改成截图目录，pwsh -NoProfile -File probe_noise.ps1
```

仓内已有的两个探针脚本（**只读参考，未改动**）：
- `D:\Projects\bili-rs\.scratch\_mat_probe.ps1` —— 逐材质启动 + 多点采样 + 抓 `[reactor][backdrop]` 诊断。它本来就把采样值打到 stdout，**但那次运行的输出没落盘**，所以 §3.3 的数字是我重新采样得到的。
- `D:\Projects\bili-rs\.scratch\_shot_materials.ps1` —— 早期版本，单点采样，会把用户的 `appearance.json` 留在最后一项（`_mat_probe.ps1` 的注释 `:4-5` 提到过这个坑）。

**注意**：`winapp ui list-windows -a <pid> --json` 是这些脚本依赖的 UI Automation 通道；`target\debug\bili-rs.exe` 必须已构建。

---

## 参考文件索引

**对照方 A（BiliDesk）**
- `D:\Projects\BiliDesk\docs\技术-亚克力窗口实现.md`（426 行，本文主要依据）
- `D:\Projects\BiliDesk\BiliDesk\Helpers\DwmInterop.cs`（382 行）
- `D:\Projects\BiliDesk\BiliDesk\Views\FluentWindow.cs`（388 行）
- `D:\Projects\BiliDesk\BiliDesk\Helpers\ThemeService.cs:469-543`
- `D:\Projects\BiliDesk\BiliDesk\Themes\Colors.Light.xaml:7-15`
- `D:\Projects\BiliDesk\BiliDesk\Models\SettingsStore.cs:36, 155, 180, 292, 468-474`
- `D:\Projects\BiliDesk\BiliDesk\Views\Pages\Settings\SettingsTabs.xaml:113-139`
- `D:\Projects\BiliDesk\docs\screenshot-home.jpg`、`screenshot-player.jpg`

**我方 B（bili-rs）**
- `D:\Projects\bili-rs\src\prefs\appearance.rs`（1051 行 —— 材质唯一真源）
- `D:\Projects\bili-rs\src\app.rs:309-333, 1345, 2904-2941`
- `D:\Projects\bili-rs\src\main.rs:260-263`
- `D:\Projects\bili-rs\src\ui\kit.rs:108-311`
- `D:\Projects\bili-rs\src\ui\appearance_window.rs:40-152`
- `D:\Projects\bili-rs\src\window\player.rs:3393-3401, 10169-10199`
- `D:\Projects\bili-rs\.scratch\_mat_probe.ps1`、`_shot_materials.ps1`、`_probe_*.png`、`_ck8_sheet.png`、`palette\light_home.png`

**库侧 C（windows-reactor）**
- `D:\Projects\windows-rs\crates\libs\reactor\src\native\winui\mod.rs:1213-1230, 1238-1276, 1282-1450, 1482-1538, 1826-1910, 2052-2082`
- `D:\Projects\windows-rs\crates\libs\reactor\src\native\winui\bindings.rs:3618-3667, 10196-10312, 14875-14998, 29420-29459`
- `D:\Projects\windows-rs\crates\libs\reactor\src\element.rs:1923-1975`（`WindowBackdrop` / `WindowBackdropTuning` 声明，含"库刻意不重新缩放这些值"的说明 `:1945-1948`）
- `D:\Projects\windows-rs\crates\libs\reactor\src\app\transient_menu.rs:69-74`
- `D:\Projects\windows-rs\crates\libs\reactor\src\core\pump\tests\window_visuals.rs`、`window_title_bars.rs:247-262`
