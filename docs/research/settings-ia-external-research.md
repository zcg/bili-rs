# 设置/偏好页信息架构与交互范式：外部研究结论清单

> 研究对象：成熟产品「设置 / 偏好设置」页的 IA 与交互范式。
> **重心按实际需要收敛到 Windows / WinUI（Fluent）**：第 1–2 节与第 6 节以 Microsoft 官方规范与官方示例源码为一等证据；第 3 节为桌面工具类产品（VS Code / JetBrains）的做法；第 4 节仅用官方支持文档做最小证据对照，不展开平台生态综述。
> 应用对象：本项目（Windows 桌面 B 站客户端，Rust + 自研 WinUI3 声明式 UI 库）的 `src/ui/page/settings.rs` 设置页。

## 0. 方法、取证范围与已知缺口

- 取证方式：优先抓取一手文档原文（Microsoft Learn / Community Toolkit 文档与官方示例源码 / VS Code 官方文档与仓库文档源 / JetBrains Help / Android 官方设计文档 / NN/g 原文 / 官方支持页），**官方源码示例与官方文档冲突时以源码为准**（源码体现实际数值）。
- 本次搜索使用的检索引擎：DeepSeek 官方搜索端点返回 402（余额不足）不可用，实际由 exa 后端完成检索；bing（会话默认引擎）在 zh-CN 市场下对英文技术查询命中率极低。此点仅作方法说明，不影响结论。
- **未找到权威来源的项**（不编造）：
  - Apple Human Interface Guidelines 的 Settings 页面正文为 JS 动态渲染，本次两次抓取均只拿到 159 字符空壳，**故本报告不引用 Apple HIG 的原始论述**。
  - JetBrains《设置对话框》正文页同为 JS 渲染，未能取得原文；该节结论改以可抓取的官方文档（配置层级、恢复默认、设置搜索）为依据。
  - Material Design **M3** 的设置模式无公开稳定页面（M1 页面仍在但官方标注 "no longer maintained"），引用时已标注版本。
  - YouTube 桌面端设置页未找到官方文档级别的 IA 描述，**本节不作结论**。

---

## 1. Windows 11 设置（Windows / WinUI 官方规范）

### 1.1 页面容器与整体布局

**结论**
- 设置页应**整页铺满窗口**，纵向单列可滚动，内容最大宽度约束在 **约 1000–1100 px**；超宽屏时不拉伸到全宽。
- 内容为**单列自上而下**排列，组内是"节标题 → 若干卡片"的重复结构；滚动只允许出现在这一个外层容器里。
- 官方给出的可直接照抄的数值（来自 Community Toolkit 官方 `SettingsPageExample.xaml`）：
  - 内容 `StackPanel` **`MaxWidth="1000"`**；
  - 卡片之间的间距 **`Spacing=4`**；
  - 节标题样式 = `BodyStrongTextBlockStyle` + `Margin="1,30,0,6"`；
  - 卡片外部包裹 `ScrollViewer`，并用 `ChildrenTransitions`（`EntranceThemeTransition` + `RepositionThemeTransition`）承接进出与重排。
- Windows 11 "设置"应用本身也印证了这一形态：左侧导航面板列出带图标与名称的分类，每个分类打开"分组的设置或卡片"的独立页，部分页再链接到子页。

**依据**
- [Guidelines for app settings — Windows apps（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)："The app settings page should open full-screen and fill the whole window. Use a scrollable layout with a constrained max width (around 1000–1100 px)... Group related settings under section headers using the BodyStrong text style." / "Present content from top to bottom in a single column, scrollable if necessary."
- [SettingsPageExample.xaml（Community Toolkit 官方示例源码）](https://raw.githubusercontent.com/CommunityToolkit/Windows/main/components/SettingsControls/samples/SettingsPageExample.xaml)：`MaxWidth="1000"`、`SettingsCardSpacing = 4`、节标题 `Margin="1,30,0,6"`、`ScrollViewer` + `EntranceThemeTransition`。
- [Understand and explore Windows Settings（Microsoft Support）](https://support.microsoft.com/en-us/windows/experience/exploring-windows-settings)：导航面板 → 分类页 → "grouped settings or cards"，部分页含子页链接；搜索栏 + 分类浏览并行。

**对本项目的可执行建议**
1. 现在整页只有外层 `ScrollViewer`（见 `settings.rs` 组装段）——**这点是对的，保持**。不要再给任何分组加内层滚动条。
2. 立即补一个**内容最大宽度约束**（建议 `900–1000 px`，与官方 1000 对齐）：当前 `Border(PAGE_PAD)` + `StackPanel` 在宽窗口下会让每行标签与 220px 控件列被拉开成"超长空白行"，视线要横跨整个显示器才能从标签跳到开关。实现上把滚动内容放进一个居中的定宽容器即可（超宽时才生效，窄窗口行为不变）。
3. 若引入分组级入口（见 1.5），每页再按 1.1 的形态各自独立滚动，避免"页中页"。

### 1.2 卡片行形态（title + description + 控件右对齐）

**结论**
- 单个设置项的标准形态就是官方 `SettingsCard`：**左侧 `Header`（+ 可选 `Description`、`HeaderIcon`），右侧 `Content` 放动作控件**；控件**右对齐**形成一条稳定的控制列。
- 卡片有**自适应折叠**阈值：宽度不足时 `Content` **垂直换行**（默认断点 `SettingsCardWrapThreshold = 800`），更窄时隐藏 `HeaderIcon`（`SettingsCardWrapNoIconThreshold = 600`）。
- 卡片可整体变为可点击入口（`IsClickEnabled`），用于跳详情页/外链，并可配 `ActionIcon` 与 `ActionIconToolTip`。

**依据**
- [SettingsCard（Community Toolkit 文档）](https://learn.microsoft.com/en-us/dotnet/communitytoolkit/windows/settingscontrols/settingscard)："You can set the `Header`, `Description`, `HeaderIcon` and `Content` properties..."；`IsClickEnabled`、`ActionIcon`、`IsActionIconVisible`。
- [SettingsCardSample.xaml（官方示例源码）](https://raw.githubusercontent.com/CommunityToolkit/Windows/main/components/SettingsControls/samples/SettingsCardSample.xaml)：`SettingsCardWrapThreshold=800`、`SettingsCardWrapNoIconThreshold=600`；外层 `StackPanel Spacing="4"`。
- [Guidelines for app settings](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)："These controls provide a consistent, accessible layout with a header, description, icon, and an action control aligned to the right side of the card."

**对本项目的可执行建议**
1. 固定 `CONTROL_W = 220.0` 的**单值硬约束应改为带断点的自适应**：官方断点语义是"容器宽度 < 800 → 控件换到下一行"。本项目可在库侧实现同样的两档：`宽度 ≥ 阈值` 时右对齐定宽列（建议 `220–260 px` 区间，当前 220 可用），`宽度 < 阈值` 时改为**上标签 / 下控件**的堆叠，避免长描述被挤成三行。
2. 若库暂不支持自适应，退而求其次：把 `CONTROL_W` 从 220 提到 **240–260**，并在页面根容器设置最小宽度；但这是补偿方案，不是终局。
3. 把"可点击整行"能力纳入 `row` helper（对应项目的"打开外观设置"这类导航行）：形态上给整行 hover/点击，右侧放动作图标，而不是现在这种"整行不可点 + 右侧一颗按钮"的双重暗示。相关项：`row_button("自定义颜色", ..., "打开外观设置")`。

### 1.3 分组标题（section header）与卡片分组

**结论**
- **分组用节标题表达，而不是把组包进一个大外框**：官方推荐的实体是"**节标题（Body Strong）+ 一组 4 px 间距的卡片**"；连续卡片靠间距和标题自然成组。
- 分组命名规范：**用描述性单词**（"Accounts" 而不是 "Account settings"）；**同类或相关的设置放在同一个节标题下**；**每组设置总数控制在 4–5 个以内**。
- 上下文不适用时**不要隐藏**，而是禁用卡片（`IsEnabled=false`），并在 `Description` 里**解释为什么不可用**。

**依据**
- [Guidelines for app settings](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)："Group similar or related settings under one section header." / "Try to keep the total number of settings to a maximum of four or five." / "Use descriptive, one-word labels for settings headers. For example, name the setting 'Accounts' instead of 'Account settings'..." / "If some settings aren't relevant in a certain context, disable the SettingsCard by setting IsEnabled to false." / "Add a descriptive message if one of the controls is disabled. Use the Description property of SettingsCard to explain why the setting is unavailable."
- [SettingsExpander（Community Toolkit 文档）](https://learn.microsoft.com/en-us/dotnet/communitytoolkit/windows/settingscontrols/settingsexpander)："The `SettingsExpander` can be used to group multiple `SettingsCard`s into a single collapsible group."
- [SettingsPageExample.xaml](https://raw.githubusercontent.com/CommunityToolkit/Windows/main/components/SettingsControls/samples/SettingsPageExample.xaml)：节标题之间只有卡片，没有分组外框。

**对本项目的可执行建议**
1. 本项目现在的形态是"**外层分组卡片**（圆角 8 + 1px 描边 + 内边距 16 + 组内行距 14）包住一组行"，与官方"节标题 + 卡片墙"是两种不同方案。建议**明确二选一并全页统一**：
   - 若要"更 Windows 原生"：改成节标题 + 每行独立卡片（间距 4）；分组摘要保留在节标题下方。
   - 若要保留现在的强视觉区隔（改动小、成本低）：可以继续用外框方案，但要接受它离 Windows 设置原生观感有距离，并**补上官方要求而当前缺失的两点**——既有的组摘要 `hint()` 不能替代"禁用原因说明"。
2. 立即落地"**每组 ≤ 5 项**"这条最容易违反的规则：把超出部分折叠（见 2.2 的 Expander 用法）。当前"播放辅助""网络与线路"等组明显超过 5 项。
3. 组标题的"描述性单词"规则对照检查：`播放与画质 / 播放辅助 / 外观与个性化 / 首页与推荐 / 网络与线路 / 关于与诊断` 属于**复合短语**而非单词。可以保留（中文语境下"播放与画质"比"播放"更准），但要保证**同页只出现一种命名粒度**，不要混入"高级""其他""常规"这类无信息标题。

### 1.4 间距与版式规格（可直接抄的数值）

**结论**
- Fluent 的间距语义：**控件之间 8**、**控件与标题之间 8**、**控件与标签之间 12**、**内容区之间 12**、**文本与表面边缘 16**。
- 层级文字用 type ramp：节标题/局部标题用 **Body Strong**（不加额外间距）；多行列表正文用 Body（14）与 Caption（12），图标 32。
- 展开器（expander）内的控件**缩进 48**，且与展开按钮之间保持 **16** 的间距；控件整体右对齐。

**依据**
- [Content layout and spacing（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/apps/design/basics/content-basics)："8epx between buttons / 8epx between buttons and flyouts / 8epx between control and header / 12epx between control and label / 12epx between content areas / 16epx between surface and edge text"；"Use Body Strong for section headers."；"Controls should be right-aligned with 16epx between the control and expander button." / "Indent the controls 48epx."
- [SettingsPageExample.xaml](https://raw.githubusercontent.com/CommunityToolkit/Windows/main/components/SettingsControls/samples/SettingsPageExample.xaml)：卡片间距 4、节标题上边距 30、下边距 6。

**对本项目的可执行建议**
1. 当前项目常量与官方语义的对照（`settings.rs` 顶部"版式规格"段）：`ROW_GAP=14`↔官方"内容区之间 12"、`GROUP_GAP=20`↔可用、`GROUP_PAD=16`↔官方"表面边缘 16"**完全一致**、`ROW_LABEL_SIZE=14 / ROW_DESC_SIZE=12`↔Body/Caption 同档。**结论：字号与内边距已经对齐官方，不必改**。
2. 唯一建议调整：把 `ROW_GAP` 从 14 收敛到 **12**（官方"内容区之间"值），让"行距 / 组间距 / 内边距"形成 12/20/16 的同族刻度；若未来改卡片墙形态，行距改为 **4**。
3. 控件列与左侧标签之间当前是 `column_spacing(16.0)`，**与官方"16 between surface and edge text / 与展开按钮 16"一致，保留**。
4. 若引入折叠分组，把组内子行**缩进 48**（官方值），不要沿用现在的 16。

### 1.5 导航结构、设置入口与「搜索设置」

**结论**
- **入口**：采用 `NavigationView` 的应用，设置必须是**导航列表的最后一项并钉在底部**（`IsSettingsVisible` 提供内建齿轮项）；用命令栏时放在 "More" 溢出菜单的最后。
- **导航层级**：`NavigationView` 有 `MenuItems`（顶部）与 `FooterMenuItems`（底部）两个区域，二者共用同一套选中模型，**同一时刻只能选中一项**；`FooterMenuItems` 默认排在 Settings 项之前。
- **搜索地位**：Windows 设置把"搜索"与"分类浏览"并列为**两条主干路径**——"使用搜索：在搜索栏输入关键词（如 display / notifications）"；"按分类浏览：在导航面板选择分类"。搜索结果一条包含**标题 + 副文本 + 面包屑**。
- **菜单项条数**：官方（Android AOSP 设置规范，作为"列表长度上限"的独立佐证）建议**一屏不超过 10–15 项**，超出就移到单独屏幕。

**依据**
- [Guidelines for app settings](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)："For a NavigationView layout, app settings should be the last item in the list of navigational choices and be pinned to the bottom... set the IsSettingsVisible property to true..."；命令栏情境下的位置规则。
- [NavigationView（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/apps/develop/ui/controls/navigationview)："You can use FooterMenuItems to place navigation items at the end of the navigation pane... FooterMenuItems will be displayed before the Settings item by default." / "All navigation items are part of the same selection model... Only one navigation item can be selected at a time."
- [Understand and explore Windows Settings（Microsoft Support）](https://support.microsoft.com/en-us/windows/experience/exploring-windows-settings)："Use search: use the search bar to find settings by entering a keyword..." / "Browse by category: Use the navigation panel to select a category..."
- [Android settings design guidelines（AOSP）](https://source.android.com/docs/core/settings/settings-guidelines)："Place frequently used settings at the top of the screen. Limit the number of settings on one screen. Showing more than 10-15 items can be overwhelming." / "Search results show the title, subtext (if available), and the breadcrumb of a setting."

**对本项目的可执行建议**
1. **补"搜索设置"**是目前投入产出比最高的一项。最小实现：设置页顶部一个常驻搜索框，按"行标题 + 描述 + 别名"做**子串匹配**（中文不需要分词，直接子串即可），命中后**只渲染命中的行并把所属分组标题一并显示**（等价于面包屑）。这样即使不重构 IA，也能解决"设置项变多后找不到"的问题。
2. 如果本项目的设置页已经是**导航最后一项**，保持；若设置目前是页面内标签或右侧入口，建议改为"底部齿轮"，与全站导航模型一致。
3. 当前 6 个分组 + 单页滚动，**在 40 项左右尚可**（低于官方 10–15 项/屏的建议是对"单屏"而言，滚动页可放宽）。判断阈值：当**单页可见设置项超过 ~40 项**或用户需要滚动超过 2 屏时，再拆成"左侧分组导航 + 每分组一页"。
4. 设置入口不要与"帮助/关于"混排：Windows 与 Android 的规范都把设置放在列表末尾、帮助项之前。

---

## 2. Microsoft 官方 SettingsCard / SettingsExpander 规范（Community Toolkit）

### 2.1 什么时候用卡片（SettingsCard）

**结论**
- `SettingsCard` 是**单个设置项**的载体：`Header`（必）+ `Description`（可选）+ `HeaderIcon`（可选）+ `Content`（动作控件）。
- 用途区分清晰：**有值可改**用卡片 + 控件；**点了会跳走/开外链**用 `IsClickEnabled` 的可点击卡片；**只有一句说明**也可以是一张仅 Header 的卡片。
- 卡片天然满足无障碍要求（官方原话："meets all accessibility standards"），自定义自绘行容易在这里翻车。

**依据**
- [SettingsCard（Community Toolkit 文档）](https://learn.microsoft.com/en-us/dotnet/communitytoolkit/windows/settingscontrols/settingscard)
- [SettingsCardSample.xaml](https://raw.githubusercontent.com/CommunityToolkit/Windows/main/components/SettingsControls/samples/SettingsCardSample.xaml)：默认卡、图标卡、`Description` 内嵌 `HyperlinkButton` 的卡、可点击卡、仅 Header 卡。

**对本项目的可执行建议**
1. 项目自研的 `row()` 在语义上已等价于 `SettingsCard`（左标题+描述、右控件、16 间距）——**保留自研实现**，但补齐官方三件事：①整卡可点击（对应 `IsClickEnabled`）；②可选的 `HeaderIcon` 位（现在外观相关行没有图标，Windows 设置里同组行普遍带图标，扫读靠图标而非逐字读）；③禁用态的"原因说明"位（见 1.3）。
2. 官方"仅 Header 卡"提醒了一件事：**没有控件的说明行也应该是一张卡**（而不是裸文本）。本项目的 `diag_line()` 现在渲染为 12px 次要色裸行，建议升级为"无控件卡片"或明确的只读行样式，避免它在视觉上被当成"设置项"。

### 2.2 什么时候用 Expander 折叠（SettingsExpander）

**结论**
- `SettingsExpander` = **把多个 `SettingsCard` 收进一个可折叠组**，自身同样可以有 Header/Description/右侧控件。
- 官方明确的用法与限制：
  - 主行放**常用**的那个控件，**其余设置作为 `Items` 里的 `SettingsCard`**；
  - **不常用的设置收进 Expander**，好让常用设置各自独占一张卡；
  - **嵌套不要超过一层**（"Avoid nesting expanders deeper than one level."）；
  - 卡片可以在"Expander 内 ⇄ 外"**直接剪切粘贴**移动，说明分组边界应当是廉价可调的；
  - `SettingsExpander` 是 `ItemsControl`，支持 `ItemsSource` + `ItemTemplate`，另有 `ItemsHeader` / `ItemsFooter` 放段首/段尾的自定义内容。

**依据**
- [SettingsExpander（Community Toolkit 文档）](https://learn.microsoft.com/en-us/dotnet/communitytoolkit/windows/settingscontrols/settingsexpander)：分组、Items、ItemsSource、ItemsHeader/ItemsFooter、`ContentAlignment` 可改为 Left/Vertically。
- [Guidelines for app settings](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)："Use a SettingsExpander when a setting has sub-options that should be revealed on demand... Avoid nesting expanders deeper than one level." / "Combine less-used settings into a SettingsExpander so that common settings can each have their own SettingsCard."
- [Files 应用 `GeneralPage.xaml`（Windows 生态真实实现）](https://raw.githubusercontent.com/files-community/Files/main/src/Files.App/Views/Settings/GeneralPage.xaml)：`StartupSettings`、`Widgets`、`ContextMenuOptions` 均用 `SettingsExpander`，其中 `ContextMenuOptions` 收纳 **13 个**子开关；`ItemsHeader` 里放自定义内容。

**对本项目的可执行建议**
1. 采用"**一组 = 1 张常用卡 + 1 个 Expander 收纳其余**"的模式压缩长组，优先处理当前超限的组（播放辅助、网络与线路）。Expander 的折叠标题要写成**用户能理解的一句话**（如"社区片段跳过"），展开后子项用官方缩进（48）。
2. **默认可折叠但不默认展开**（Files 的 `IsExpanded="False"`）：折叠状态本身会给"这里是可选项"的暗示，降低新用户压力。
3. 反过来，**不能把常用项也收进折叠**——官方明确"常用设置应各自有卡"。判断标准：一眼扫过去用户会想改的那 1–3 项，必须在外层。
4. 借用"剪切粘贴即可移动"的思路做设计评审：如果一个设置项在组之间搬来搬去会破坏结构（要改代码/改状态字段），说明分组边界与数据结构耦合过紧，应先把分组归属变成数据（配置项 → 分组的映射表），再谈 UI 调整。

### 2.3 Header 与 Description 的写法（该写什么 / 不该写什么）

**结论（官方可确证的部分）**
- `Header` 用**描述性单词/短语**；`Description` 用来**解释设置本身**，以及在控件被禁用时**解释为什么不可用**。
- 官方示范的 Description 内容类型：
  - 说明**控件作用**："You can use a FontIcon, SymbolIcon or BitmapIcon to set the cards HeaderIcon."
  - 说明**可用范围/参数**（含具体数值与自定义方式）："When resizing a SettingsCard, the Content will wrap vertically. You can override this breakpoint by setting the SettingsCardWrapThreshold resource..."（`SettingsCardWrapThreshold=800` / `SettingsCardWrapNoIconThreshold=600`）
  - 说明**能跳到哪里**："A SettingsCard can be made clickable and you can leverage the Command property or Click event."
- 官方**明确不做**的事：不在设置页放"常见工作流命令"（那是 Command 的职责）；页面内容**要在不同上下文下保持一致**，不因为上下文切换而改变可见设置集合。
- 官方**未给出**的：Description 的行数上限、"禁止写文档级长文"这类硬规则。→ 本报告不臆造该结论；下文"对本项目的建议"中，凡涉及长度/句式的建议均标注为本报告的推导。

**依据**
- [Guidelines for app settings](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)："Display the same settings regardless of the app context." / "Don't include commands that are part of the common app workflow." / "Use descriptive, one-word labels for settings headers." / 禁用态用 Description 解释原因。
- [SettingsCardSample.xaml](https://raw.githubusercontent.com/CommunityToolkit/Windows/main/components/SettingsControls/samples/SettingsCardSample.xaml)：上列三种 Description 写法实例。

**对本项目的可执行建议**（★ 为本报告推导，非官方原文）
1. 现状盘点：项目每行都有 `desc`，且部分行的描述已经是"长段落"（例如"默认画质"的描述含三句：优先使用的清晰度 / 自动档行为 / 片源权限不足时的回退）。**这不违反官方规范**（官方未限长），但会显著拉高行高、降低扫读效率。
2. 建议引入**两层描述**（★ 推导，形态与官方卡片/展开器兼容）：
   - 卡片内一行、≤ 30–40 字的"**效果 + 生效时机**"（如"打开视频时优先使用的清晰度·立即生效"）；
   - 更长的机制说明/例外条款收进 Expander 或一个"说明"折叠区，按需展开。
3. 描述里**不要重复标题**（标题"默认音质"+ 描述"设置默认音质"= 零信息增量），要把字数花在"用户看不出来的部分"：自动回退规则、是否需要重启、会不会联网、会不会写盘。
4. 描述里出现**数值与上限**时说清后果（对应官方"覆盖断点"式写法）：如 CDN 多选"最多 N 条"，要写明"选满后再勾会被忽略"。
5. 禁用行必须给原因：例如"投屏/播放器未就绪时该开关不可用"，把原因写进描述而不是只在代码里 `IsEnabled(false)`。

---

## 3. VS Code / JetBrains：设置搜索、源码视图、单条重置

### 3.1 设置项搜索

**结论**
- VS Code 的设置编辑器以**搜索为中心**：搜索即过滤，并且有**丰富的过滤器语法**——`@modified`（值与默认不同，或已在 settings.json 中显式设置）、`@ext:<扩展ID>`、`@feature:<特性>`、`@haspolicy`（受组织策略控制）、`@id:<设置ID>`、`@lang:<语言ID>`、`@tag:<系统>`（含 `@tag:accessibility`、`@tag:advanced`、`@tag:experimental`、`@tag:preview`）。
- **高级设置默认隐藏**：`@tag:advanced` 标记的设置默认不出现在搜索结果里，除非显式用该过滤器，或打开 `workbench.settings.alwaysShowAdvancedSettings`。
- 搜索框支持**历史记录 + 撤销/重做**，并提供一键清空。
- **可发现性设计**：在搜索框里输入 `@` 会弹出过滤器清单；搜索框右侧有漏斗图标可直接插入过滤器。

**依据**
- [User and workspace settings（VS Code 官方文档）](https://code.visualstudio.com/docs/configure/settings)（原文档源：[settings.md](https://raw.githubusercontent.com/microsoft/vscode-docs/main/docs/configure/settings.md)）：搜索过滤、`@modified`、`@ext/@feature/@haspolicy/@id/@lang/@tag`、`alwaysShowAdvancedSettings`、历史与清空、漏斗按钮。

**对本项目的可执行建议**
1. 实现**三级过滤**而不是只有关键词：①关键词（标题+描述+别名）；②"仅看已修改"（对应 `@modified`，本项目可直接判定"值 ≠ 默认值"）；③分组过滤（相当于 `@feature`）。这三条成本最低、收益最大。
2. 在搜索框左侧或占位符里**显式曝光可用的过滤词**（`@修改` / `@播放` …），并支持点选插入——这是官方在用的可发现性手法。
3. 为将来预留"高级/实验"标签位：`@tag:advanced` 的思路可以用于"开发者/调试"类开关（本项目已有"性能浮层"这类设置），让它们默认不在搜索结果中出现，而不是放在主流程里。

### 3.2 settings.json 与 GUI 的关系

**结论**
- 官方定位非常明确：**`settings.json` 是存储真源，Settings 编辑器是它的图形界面**（"VSCode stores setting values in a settings JSON file. You can change settings values either by editing the settings JSON file or by using the Settings editor, which provides a graphical interface"）。
- 二者**双向可达**：每条设置可从齿轮菜单复制 JSON 键值对；只能在 JSON 里编辑的设置（如 `workbench.colorCustomizations`）在 GUI 中显示 **"Edit in settings.json"** 链接；喜欢直接编辑的人可以把 `workbench.settings.editor` 设为 `json`，让 Ctrl+, 永远打开文件。
- GUI 里也能看到**来源与作用域**：`@haspolicy`、`@modified`、"Modified elsewhere" 等提示，让用户知道"这条不是我在这个作用域改的"。

**依据**
- [User and workspace settings](https://code.visualstudio.com/docs/configure/settings)：settings.json 与 Settings editor 的关系、Copy Setting as JSON、Edit in settings.json、`workbench.settings.editor=json`；作用域覆盖顺序；语言级设置的合并规则。

**对本项目的可执行建议**
1. 本项目已有 `prefs` 模块落盘（见 `settings.rs` 中"每拍声明值 → 回调写回 → 同步 `fs::write`"的实现说明）。**不必暴露配置文件**，但应把"GUI 是配置的可视化"这条落实为两条产品化能力：
   - **"仅看已修改"**（等价 `@modified`）：直接对应"用户忘了自己改过什么"这一真实痛点；
   - **导出/导入设置**（等价 PowerToys 的备份恢复，见 6.2）：排障时的第一手段。
2. 如果未来有"仅能通过配置实现"的高级项，遵循官方的处理：在 GUI 中保留一行 + "在配置文件中编辑"的入口链接，**不要静默隐藏**。
3. 避免"双真源"：一个设置只能有一处唯一存储，GUI 与配置文件不得各自维护一份（本项目注释里已经踩过"设置页只负责渲染、写回交给 callback"的好处，继续保持）。

### 3.3 单条重置与 Modified 指示

**结论**
- **即时应用**：VS Code"as you change them"立即生效；**修改过的设置左侧显示彩色竖条**（类比编辑器里的修改行标记）。
- **单条重置**：hover 出齿轮 → **Reset Setting**；同一菜单还能复制设置 ID、复制 JSON 键值对、复制设置链接。
- **全量重置**：只能通过清空 `settings.json` 的 `{}` 内容实现，官方**明确警告不可恢复**（"Be careful since there is no way to recover your previous setting values."）。
- JetBrains 侧：`Restore Default Settings` 会**弹确认 → "Restore and Restart" → 重启 IDE**，并**先把旧配置备份到 `<product><version>-backup` 目录**，可随时 `Import Settings` 恢复。

**依据**
- [User and workspace settings](https://code.visualstudio.com/docs/configure/settings)：即时应用、修改标记、gear 菜单的 Reset Setting、整体重置方式与风险提示。
- [Configuring the IDE（IntelliJ IDEA 官方文档）](https://www.jetbrains.com/help/idea/configuring-project-and-ide-settings.html)：`Restore Default Settings` 的确认 → 重启 → 备份目录 → `Import Settings` 恢复。
- [Settings|IntelliJ IDEA 官方文档](https://www.jetbrains.com/help/idea/settings-preferences-dialog.html)（JS 渲染页，仅取得标题级信息，未作为结论依据）。

**对本项目的可执行建议**
1. **单项重置 + Modified 指示**是最值得照抄的组合：
   - 每行在"值 ≠ 默认值"时显示一个小重置按钮（或齿轮菜单里一项"恢复默认"）；
   - 重置本身**不弹确认**（低风险、可再改回来），但要有一次**轻量反馈**（该行闪一下/Toast"已恢复默认"）。
2. 全量重置**必须有备份或确认**：参考 JetBrains"先备份再重置"，或参考 VS Code"明确告知不可恢复"。**绝不要**做成一个无提示的一键按钮。
3. 把"重置"放进行尾而不是页尾：现在页尾的按钮会被滚动隐藏（本项目"重新测速"属于页尾类操作，正好是同类问题）。

---

## 4. 桌面客户端的危险操作隔离与命名（最小对照证据）

> 本节按要求覆盖"用户语言 vs 技术语言""危险操作隔离与二次确认""需要重启的处理"三个问题，但**只使用官方支持文档/官方文档可证实的部分**，不展开产品生态综述；YouTube 桌面端未找到官方 IA 描述，不作结论。

### 4.1 危险操作：隔离、确认与恢复路径

**结论**
- **隔离成独立区**：Github 式的 "Danger zone" 是行业共识做法——放在专用页面或**设置/账户页底部**，用红色/警告图标/边框与其余内容区分，每个动作**必须用描述说明会发生什么**，且**只放真正不可逆/高损失的动作**（"Avoid making a danger zone for the sake of having one"）。
- **确认强度按严重度分级**（GitLab Pajamas 官方设计系统）：高严重度（难以撤销 / 数据永久丢失）→ 用**模态**确认；模态的确认按钮用 danger 变体；**当删除会连带删除子资源时，要求用户输入对象名确认**；模态正文可用 danger token 与加粗突出后果。
- **每条动作给出替代路径**：Pajamas 明确把"提供替代方案以避免破坏性操作"列为错误预防的一部分。
- **能撤销就别弹窗**：可逆、无严重后果的动作优先用 Undo（配合定时），不可逆高后果的动作才用阻断式确认；两种手段不要同时上（会造成"弹窗疲劳"→ 用户条件反射点确认）。

**依据**
- [How To Manage Dangerous Actions In User Interfaces（Smashing Magazine）](https://www.smashingmagazine.com/2024/09/how-manage-dangerous-actions-user-interfaces/)：Danger zone 的定义与用法、模态确认、输入 "DELETE" 式二次确认、inline confirmation、Undo 的适用范围与禁区。
- [Destructive actions — Pajamas Design System（GitLab 官方设计系统）](https://design.gitlab.com/patterns/destructive-actions)：高严重度用模态、danger 按钮变体、**输入被删对象名**、不用全大写标题、用 danger token 强调后果、避免用 alert 强调模态内容、提供替代方案。
- [Destructive action confirmation UX Pattern（UX Patterns Guide）](https://uxpatternsguide.com/patterns/destructive-action-confirmation/)：确认要**指名对象与破坏性后果**。
- [How to Delete your Discord Account（Discord 官方支持）](https://support.discord.com/hc/en-us/articles/212500837-How-to-Delete-your-Discord-Account)：账号删除要求先进入设置、再进入专门的删除页面，并提供**两步确认流程**（进入删除页 → 输入密码/验证码），且删除后不可恢复。
- [How do I log out?（Discord 官方支持）](https://support.discord.com/hc/en-us/articles/209572128-How-do-I-log-out) 与 [How to log out of Spotify（Spotify 官方支持）](https://support.spotify.com/us/article/how-to-log-out/)：登出这类**可逆**动作在桌面端被放在设置内的普通位置，不进入 danger 流程。

**对本项目的可执行建议**
1. 盘点本项目实际存在的"破坏性动作"级别：
   - **可逆/低损失**：清空播放历史、重置外观、清空线路选择 → **不进 danger 区**，用行内按钮 + 轻量确认或直接执行 + Undo。
   - **不可逆/需重配**：清除全部本地数据/缓存（尤其包含登录态、播放记录、偏好） → **独立"危险操作"区**，页面底部，1px 描边 + 警示措辞，二次确认（内容里写清"会删除什么、不会删除什么"）。
   - **账号级**（若本项目支持登录）：登出与"删除账号"分开，删除账号走独立页面 + 输入确认词。
2. **"清缓存"与"清数据"必须分家**：用户理解"缓存"是可再生的，"数据"包含登录/记录。命名上不要用"清理数据"这类模糊词。
3. 确认对话框的文案模板：标题 = 动作名（"清除播放缓存"）；正文 = **对象 + 后果 + 是否可恢复**；主按钮 = 危险变体且写动作（"清除"），取消按钮写"保留"（参考 Pajamas 的 `Cancel, keep project` 措辞思路）。

### 4.2 命名风格：用户语言 vs 技术语言

**结论（可确证部分）**
- 平台级规范一致要求**不要用同义词**：设置入口统一叫 "Settings"，"Do not use synonyms such as 'Options' or 'Preferences'"；侧边导航中设置放在所有项之后（Help & Feedback 之前）。
- 设置项标题要**简短、有意义**，避免"General settings"这类含糊标题（Android AOSP）。
- 官方给出的命名句式：标题用**描述性名词/单词**（"Accounts" 而非 "Account settings"）；按钮/动作行写"点下去会发生什么"。

**依据**
- [Settings | Mobile（Android Developers）](https://developer.android.com/design/ui/mobile/guides/patterns/settings)："Don't use synonyms such as 'Options' or 'Preferences'." / "Use clear and precise language." / 上下文设置应靠近其影响的功能（例如字幕设置放在播放器里）。
- [Settings — Material Design（M1，官方标注不再维护）](https://m1.material.io/patterns/settings.html)：命名与放置规则同上（引用时按 M1 版本理解）。
- [Android settings design guidelines（AOSP）](https://source.android.com/docs/core/settings/settings-guidelines)："Make your settings' titles brief and meaningful. Avoid using vague titles like 'General settings.'"

**对本项目的可执行建议**
1. 全页术语统一审查：本项目里"线路 / CDN / 节点 / 主机名"混用（`cdn_node_ident()` 用 "名称 · 主机名" 作为副标识）。建议：**行标题用用户语言**（"线路选择"），**技术标识只作为次要信息**（host 放在描述行或诊断区），并且同一个概念全页只用一个词。
2. 标题句式统一为**名词短语**（"默认画质""默认音质""社区片段跳过"），动作行统一为**动词短语**（"重新测速""打开外观设置""恢复默认"）。不要出现"启用 XXX"这种标题（那是按钮文案）。
3. 避免"高级""其他""常规"作为分组标题——官方明确反对这类含糊词；若必须有，改为可自解释的名字（如"性能与诊断"）。

### 4.3 需要重启/重载的处理：优先即时生效，其次页内提示

**结论**
- **默认应当即时生效**：官方对 app settings 的硬性要求是"When a user changes a setting, the app should immediately reflect the change"，并且"don't require a confirmation button"。
- **确实需要重启时**，Windows 生态的成熟做法是**在页面内以 InfoBar 明确告知**并提供行动项：官方 InfoBar 文档的示例正是 `Title="Update available." Message="Restart the application to apply the latest update."`；InfoBar 的定位是"app-wide status messages... highly visible yet non-intrusive"，可常驻也可由用户关闭，用于"用户应被告知、确认或需要采取行动的应用状态变化"。
- **在设置项自身的文案里预告生效时机**（PowerToys 官方文档用语："The change will take effect after you restart PowerToys."）比事后弹窗更有效。
- **严重度要与内容匹配**，且**不能只靠图标/颜色**表达（InfoBar 规范：Title/Message 必须有文字；不要用与内容不符的 Severity）。

**依据**
- [Guidelines for app settings](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)："When a user changes a setting, the app should immediately reflect the change — don't require a confirmation button."
- [InfoBar（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/apps/design/controls/infobar)：定位、示例（`Restart the application to apply the latest update.`）、Severity 语义（Error/Warning/Success/Default）、文字必须承载含义、常驻与关闭。
- [Configure PowerToys General Settings（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/powertoys/general)："The change will take effect after you restart PowerToys."

**对本项目的可执行建议**
1. 先按"**必须即时生效**"审视每一条设置：画质/音质/主题色/开关类都应当即生效（本项目已是"回调 → 写回 → 重渲染"的即时模型，保持）。
2. 对确实做不到即时生效的（例如需要重建 D3D 设备、切换硬解/渲染后端、切换网络栈），用**页面内 InfoBar**（Default 或 Warning 严重度）提示，文案写成"重启应用后生效"，并提供一个"立即重启"动作；**不要用模态弹窗打断**。
3. 在对应设置行的描述里**前置告知**生效时机（"下次播放生效""重启后生效"），让用户改之前就知道。这是最省事、最不打脸的做法。
4. 严禁用"仅图标/仅颜色"表达状态（如红色边框=错误），必须有文字。

---

## 5. 通用 UX 准则在设置页的落地

### 5.1 Nielsen 十条启发式的具体体现

**结论**（逐条映射到设置页的可验证形态）
1. **系统状态可见性**：设置页必须展示**当前持久化值**，不是空值或缓存假设；改动要有应用/待生效/失败/回退的状态反馈。
2. **系统与真实世界匹配**：用户语言优先（见 4.2）。
3. **用户控制与自由**：单条重置、撤销、退出时保留未保存修改、明确"保存/丢弃"。
4. **一致性与标准**：同一控件形态 + 同一位置 + 同一命名粒度，全页只允许一种组标题形态与一种行形态。
5. **错误预防**：对不可逆动作确认；对危险操作提供替代路径；默认值本身要安全。
6. **识别优于回忆**：当前值可见、可搜索、"仅看已修改"、依赖关系显式。
7. **灵活与高效**：给高阶用户快捷路径（搜索、过滤、直接改配置文件），但不阻塞新手。
8. **美学与极简**：不做"未维护的功能倾倒场"，无关设置不合页。
9. **帮助用户识别/诊断/恢复错误**：错误发生在设置页时给出可执行的修复指引，而不是让用户猜。
10. **帮助与文档**：设置页内就地给出解释（官方做法：`Description` 承担解释职责）。

**依据**
- [10 Usability Heuristics for User Interface Design（NN/g）](https://www.nngroup.com/articles/ten-usability-heuristics/)：十条启发式原文与定义。
- [How To Manage Dangerous Actions In User Interfaces（Smashing）](https://www.smashingmagazine.com/2024/09/how-manage-dangerous-actions-user-interfaces/)：引用第 5 条"错误预防"原文（"the best designs carefully prevent problems from occurring in the first place..."）。
- [Settings management（UX Patterns Guide）](https://uxpatternsguide.com/patterns/settings-management/)：把设置页的必备状态/交互/无障碍要求结构化列出——"Opening settings management shows current persisted values, not empty defaults or stale cached assumptions." / "Make each setting's scope, current value, effect timing, dependency, save model, reversibility, and downstream consequence clear before users change it." / "Do not rely on color alone for applied, pending, unsaved, inherited, disabled, managed, or failed states." / Review 问题清单（作用域？即时还是等待保存/重启/同步？能否在非编辑态查看当前值？哪些是继承/受管/被权限阻止/依赖其他设置？）。

**对本项目的可执行建议**
1. 逐行建立一张"设置项档案"（建议直接写进设计文档，评审时对照）：**作用域**（仅本机 / 跟随账号）、**当前值**、**默认值**、**生效时机**、**依赖项**（如"仅硬解可用"）、**可逆性**、**是否写盘/联网**。这 7 个字段直接决定该行的描述怎么写、要不要禁用、要不要确认。
2. "值 ≠ 默认"必须**可视**（本项目目前无法从 UI 判断哪些项被改过）——这是第 6 条与第 1 条的共同落点。
3. 无障碍：不要只用颜色区分状态（已修改/待生效/禁用/继承）；本项目自绘 UI 尤其要注意**焦点可达性**（整行可点会让嵌套控件歧义，官方建议保持"设置行键盘可达但不要把整行变成含混的嵌套控件"）。
4. 页面必须有**空状态与错误状态**：网络设置测速失败、线路为空、CDN 拉取失败，都应有明确文案与重试入口（对应第 9 条）。

### 5.2 Progressive disclosure（渐进披露）在设置页

**结论**
- 定义与收益：渐进披露把**高级/罕用功能推迟到次级界面**，从而"让应用更易学、更少出错"；对新手是减少误操作，对老手是减少噪音（提升学习性、效率与错误率三项）。
- **两条硬要求**：①切分点要对（常用的必须在前层；前层也不能塞太多，否则注意力焦点失效）；②**从主层到次层的路径必须显而易见**（按钮放在显眼处、机制简单）。
- **层级上限**：**超过 2 层披露，可用性通常显著下降**（用户在层级间迷路）；如果确实需要 3 层以上，应当先简化设计，或至少把高级项**按有意义的分组切块**，让用户只需看一处。
- 避免给同一目标**提供多条通往次级的路径**；不得已时必须都清晰标注。
- 与 staged disclosure（向导式分步）区分：设置页适用渐进披露（分层、可返回），不是向导。

**依据**
- [Progressive Disclosure（NN/g）](https://www.nngroup.com/articles/progressive-disclosure/)：定义、收益、两条设计要点、层级上限、多路径的代价、与 staged disclosure 的区别。

**对本项目的可执行建议**
1. 本项目当前是**单层全展开**（6 组、约 40 行），没有披露层级——对老用户友好，对新用户偏重。建议只做**一层**折叠（Expander 收纳罕用项），**不要做第二层**。
2. 折进去的判定标准（按官方"常用在前"）：新用户首次进入设置页会想改的项 → 外层；"排障、兼容性、实验性、开发者"类 → 折叠层。
3. 折叠入口要**显眼且唯一**：一个 Expander 标题即可，不要再在别处复制一份相同设置的入口（避免多路径）。
4. 折叠层里的项同样遵守"标题 + 描述"规范，不要因为"反正折起来了"就省掉描述。

### 5.3 默认值与"礼貌默认"

**结论**
- 默认值应满足：**代表大多数用户会选的选项**、**中立且风险低**、**少耗电/少耗流量**、**只在重要时打断用户**。
- 官方（Android 平台规范，与 Windows/Android 共通的平台理念）另给两条与默认值相关的硬要求：
  - **不要把系统级设置搬到应用里复制一份**（"avoid replicating preferences available at the device settings level"）；可以**扩展**但不能**覆盖**系统设置（系统设置可能承载无障碍需求）。
  - 应用内设置页**应放低频偏好，不放高频动作**——高频动作应就近放在它影响的上下文里（例如字幕设置放在播放器上）。
- 设置页**不该放**：应用版本/许可等信息（移到帮助页）、账号管理（放主流程）。

**依据**
- [Settings | Mobile（Android Developers）](https://developer.android.com/design/ui/mobile/guides/patterns/settings)："Do include infrequently accessed preferences." / "Don't include frequently accessed actions." / "Avoid information about the app, such as a version number..." / "Avoid account management." / "Avoid replicating preferences available at the device settings level." / "Choose common defaults" 四条判据 / 上下文设置应就近放置。
- [Settings — Material Design（M1）](https://m1.material.io/patterns/settings.html)：同一套判据的早期表述（"Choose polite defaults"）。
- [Android settings design guidelines（AOSP）](https://source.android.com/docs/core/settings/settings-guidelines)：设置列表形态、分组与分隔线、罕用设置隐藏、状态副文本。

**对本项目的可执行建议**
1. 把"**播放器上下文设置**"从设置页分流：画质/音质/倍速/字幕/音量这类**看片时想改**的东西，应能在播放器上一键到达（现在只在设置页），设置页里的同名项保留为"默认值"。这一条同时解决"设置页越来越长"和"看片时要退出播放去改设置"两个问题。
2. 版本号、依赖清单、许可证等**信息类内容**应归入"关于"区（本项目已有"关于与诊断"组，方向正确），不要散落在功能组里。
3. 检查有没有"复制系统设置"的项：主题色、明暗模式、字体族这类如果只是把系统能力抄一遍，就应该删除或明确标注为"跟随系统 / 覆盖系统"。本项目"自定义颜色 + 打开外观设置"已经暴露了这种重叠，需要收口（建议：默认跟随系统，仅提供"覆盖"能力，并在描述里写明与系统设置的关系）。
4. 项目现状的合规项：`播放辅助 → 社区片段跳过` 的**默认关闭 + 隐私披露放在开关之前**（`settings.rs` 注释明确"说明必须放在开关上面"），完全符合"礼貌默认 + 错误预防"，**保留并作为其他项的样板**。

### 5.4 设置项命名规范（动词 vs 名词、句子式 vs 标签式）

**结论**
- 平台规范层面可确证的规则：
  - 设置入口统一命名 "Settings"，**不用同义词**（Options / Preferences）。
  - 设置项标题**简短、有意义**，避免含糊标题（"General settings"）；官方推荐**描述性单词**（"Accounts" 而非 "Account settings"）。
  - **不要放常见工作流命令**在设置页（命令与设置分属两套 IA）。
- **本报告不臆造**："设置项标题必须用名词短语、按钮必须用动词短语、必须句子式大小写"这类具体句式规则，在本次取证范围内**未找到 Microsoft 官方设置规范的原文表述**（Windows 官方页面只要求"descriptive, one-word labels"）。下列句式的建议属于**本报告推导**，并已与官方能证实的部分保持一致。

**依据**
- [Guidelines for app settings](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)："Use descriptive, one-word labels for settings headers." / "Don't include commands that are part of the common app workflow."
- [Settings | Mobile（Android Developers）](https://developer.android.com/design/ui/mobile/guides/patterns/settings) 与 [Material Design M1](https://m1.material.io/patterns/settings.html)：同义词禁令与放置规则。
- [Android settings design guidelines（AOSP）](https://source.android.com/docs/core/settings/settings-guidelines)：标题简短、避免"General settings"。

**对本项目的可执行建议**（★ 推导）
1. **标题 = 名词短语（描述"这条设置是什么"）**：默认画质、默认音质、社区片段跳过、主题色。
2. **按钮 = 动词短语（描述"点下去会发生什么"）**：重新测速、打开外观设置、恢复默认。
3. **描述 = 陈述句**：说明效果、生效时机、边界条件。禁止在描述里下命令。
4. **不要让标题与按钮撞车**：现状里"自定义颜色 / 打开外观设置"的标题写着动作意味、右侧又是按钮，属于双重暗示；改成"主题色（自定义）" + 按钮"打开外观设置"。
5. **中文标点与句式统一**：描述句末用句号、内部用中文顿号与引号；同一页不要混用"（可选）"和"可不填"这类不同风格的补充说明。
6. **禁止技术黑话做标题**：`D3D11VA`、`SponsorBlock`、`CDN` 只允许出现在描述或诊断区。现状盘点：`社区片段跳过`（好，用户语言）、`网络与线路`（好）、控制台里的 `cdn_node_ident` 把 `host` 露在行标题区（需要检查是否出现在主标题位——当前是"副标识"，可接受但要确认字号与颜色确实是次要层级）。

---

## 6. 「恢复默认」：形态、必要性与风险控制

### 6.1 三级粒度的行业形态

**结论**
| 粒度 | 成熟做法 | 证据 |
|---|---|---|
| 单项 | VS Code：hover 出齿轮 → **Reset Setting**；同一菜单含复制 ID / 复制 JSON / 复制链接 | [User and workspace settings](https://code.visualstudio.com/docs/configure/settings) |
| 全量 | VS Code：清空 settings.json 的 `{}`；**明确警告不可恢复** | 同上 |
| 全量（带备份） | JetBrains：`Restore Default Settings` → 确认弹窗（Restore and Restart）→ **旧配置备份到 `<product><version>-backup`** → 可 `Import Settings` 复活 | [Configuring the IDE](https://www.jetbrains.com/help/idea/configuring-project-and-ide-settings.html) |
| 全量（带备份/恢复） | PowerToys：General 中的 **Back up & restore**，设定备份保存位置，并可从既有备份恢复 | [Configure PowerToys General Settings](https://learn.microsoft.com/en-us/windows/powertoys/general) |
| 分组/局部 | Files 应用：`Restore default`（用于"恢复默认库"）+ 独立确认对话框 | Files 资源字符串与页面：[Resources.resw](https://raw.githubusercontent.com/files-community/Files/main/src/Files.App/Strings/en-US/Resources.resw)（`RestoreDefault` / `DialogRestoreLibraries*`）、[AppearancePage.xaml](https://raw.githubusercontent.com/files-community/Files/main/src/Files.App/Views/Settings/AppearancePage.xaml) |

**对本项目的可执行建议**
1. 建议实现**三级**：单项（行尾齿轮/小按钮，无确认）→ 分组（分组标题右侧"恢复本组默认"，需确认，确认框写明将重置多少项）→ 全页（页面底部"恢复全部默认"，需确认 + 备份/导出）。
2. 单项重置**必须与"已修改"指示绑定**：只有值 ≠ 默认值的行才显示重置入口（否则整页都是灰按钮，噪声大）。
3. 全页重置的两个安全网（二选一，建议都做）：**重置前自动导出一份配置备份**（对齐 JetBrains/PowerToys），或**确认框明确列出将丢失的内容**（对齐 VS Code 的风险提示）。
4. "关于与诊断"组里若有清缓存/清数据，**不要**与"恢复默认"共用一个按钮或同一段文案——前者删数据，后者改配置，语义完全不同。

### 6.2 为什么要提供「恢复默认」

**结论**（每条都能对应到上面的一手依据）
1. **降低试错成本 / 提高可恢复性**：设置页的必备品质就是"支持 search、reset、recovery"（"supports search, reset, and recovery for revisited configuration"）；没有恢复路径时，用户不敢改设置。
2. **排障的第一手段**：VS Code 明确把"清空用户设置回到默认"作为**故障排查指南**（"The easiest way to reset VSCode back to the default settings is to clear your user settings.json"）；JetBrains 甚至为"重置即重启"写了专门的理由（历史上该设计是为了减少支持成本）。
3. **用户能确认"当前值就是默认值"**：这也是默认值可信度的一部分——用户需要知道"我没改过"或"我改过什么"（对应 `@modified` 的价值）。
4. **多用户/共享设备场景**：重置是把手头环境交还给他人的必要能力。

**依据**
- [Settings management（UX Patterns Guide）](https://uxpatternsguide.com/patterns/settings-management/)："...preserves changes, and supports search, reset, and recovery for revisited configuration." / "A user changes measurement units, sees affected pages update, resets display defaults, and can find the same setting later through Settings search."
- [User and workspace settings](https://code.visualstudio.com/docs/configure/settings)："How can I reset my user settings? The easiest way to reset VSCode back to the default settings is to clear your user settings.json file."
- [Configuring the IDE](https://www.jetbrains.com/help/idea/configuring-project-and-ide-settings.html)：恢复默认会先备份，可再导入恢复。

**对本项目的可执行建议**
1. 把"恢复默认"当作**功能完整性的最后一块**而不是可选项：本项目当前既无搜索也无恢复默认，用户改坏设置后只能手删配置文件或重装，这是**排障路径的缺口**。
2. 优先级排序（按投入产出）：**单项重置 + 已修改指示**（成本低、收益高）→ **搜索设置**（成本中、收益最高）→ **分组恢复**（成本低、依赖分组已数据化）→ **全页恢复 + 导出/导入**（成本中、排障价值高）。
3. 每项都要有"显式默认值"的定义来源：默认值必须写在一处可被 UI 查询的常量/映射里（本项目 `prefs::playback::OPTIONS`、`audio::OPTIONS`、`sponsorblock::Settings::default` 已经具备雏形），否则"恢复默认"会退化成"硬编码另一份值"。

---

## 7. 可直接照抄的检查清单（评审用）

### A. 结构 / 分组
- [ ] A1. 每个分组用**节标题**表达，标题是"描述性单词/短语"；全页不出现"高级 / 其他 / 常规 / 选项 / 偏好设置"这类含糊或同义标题。
- [ ] A2. 同页所有分组的**命名粒度一致**（不要混用"播放与画质"和"杂项"）。
- [ ] A3. 每个分组**可见设置项 ≤ 5**；超过的项已折叠（一层 Expander）或另起分组。
- [ ] A4. 同一设置项**在页面上只出现一次**；确有必要的分处出现时，只保留一处可改、另一处为跳转。
- [ ] A5. 页面可滚动区域**只有一层**（无嵌套滚动条 / 滚动陷阱）。
- [ ] A6. 内容有**最大宽度约束**（约 1000 px 级别），超宽窗口下不把标签与控件拉到屏幕两端。
- [ ] A7. 信息类内容（版本、依赖、许可证、版权）在独立的"关于"区，不在功能分组里。
- [ ] A8. 分组归属是**数据**（配置项 → 分组映射），调整归属不需要改动布局代码。

### B. 行形态 / 控件
- [ ] B1. 每个设置行是"**左标题（+ 描述）/ 右控件**"，且控件右对齐成一条稳定控制列。
- [ ] B2. 行标题是**名词短语**（描述"是什么"）；按钮文案是**动词短语**（描述"会发生什么"）。
- [ ] B3. 描述**不重复标题**，只写用户看不出来的信息（效果 / 生效时机 / 边界）。
- [ ] B4. 每项都能用**一句话说清生效时机**（立即 / 下次播放 / 重启后）。
- [ ] B5. 布尔项用开关、≤5 项互斥用单选、选项集用下拉；不在设置列表里堆单选按钮组。
- [ ] B6. 窄窗口下控件列**自适应**（不够宽时换行到标签下方），不出现文字被挤成三行或控件被裁切。
- [ ] B7. 可点击跳转的行**整行可点**并带动作图标与 Tooltip，不是"不可点的行 + 一颗按钮"的双重暗示。
- [ ] B8. 禁用行**写明不可用的原因**（写在描述里，不是只置灰）。
- [ ] B9. 只读信息行（诊断数据）与可编辑行的视觉分层明确，不会被误认为可改。

### C. 术语 / 文案
- [ ] C1. 设置入口与页面自称统一为"设置"，全站不使用 "选项 / 偏好 / 配置" 等同义词。
- [ ] C2. 同一概念全页**用同一个词**（避免"线路 / 节点 / CDN / 主机"混用）。
- [ ] C3. 技术标识（协议名、解码器名、host、第三方项目名）不出现在行标题，只允许出现在描述或诊断区。
- [ ] C4. 文案句式与标点风格全页统一（句末标点、括号补充说明的写法一致）。
- [ ] C5. 危险操作的按钮文案**指名动作与对象**（"清除播放缓存"），不是"确定 / 是 / OK"。

### D. 默认值 / 恢复
- [ ] D1. 每个设置项都有**显式定义的默认值**，且默认值符合"大多数用户会选 + 中立低风险 + 少耗资源 + 只在必要时打断"。
- [ ] D2. 默认值定义在**唯一一处**（可被 UI 查询），不存在"UI 一份、配置一份"的双真源。
- [ ] D3. 每个可选项都提供**单项恢复默认**（低风险，不需二次确认，但要有轻量反馈）。
- [ ] D4. 有**"已修改"可视指示**（值 ≠ 默认值时行上有标记），并且可就地跳转/筛选"仅看已修改"。
- [ ] D5. 提供**分组级**恢复默认，确认框写明影响范围（将重置多少项）。
- [ ] D6. 全页级恢复默认**必须**配套备份/导出或明确的"不可恢复"警告。
- [ ] D7. 恢复默认与"清除数据/缓存"在 UI 上完全不同位置、不同文案、不同确认强度。

### E. 危险操作 / 生效 / 反馈
- [ ] E1. 不可逆或损失大的操作**独立成区**（页面底部，视觉上与日常设置隔离），区内只放真正危险的动作。
- [ ] E2. 每个危险动作的描述**写清会发生什么**（删什么、保留什么、可否恢复、有无替代路径）。
- [ ] E3. 高严重度动作走**模态确认**，确认按钮用危险样式；若会连带删除子资源，要求输入对象名或做第二次确认。
- [ ] E4. 可逆且无严重后果的动作**优先用 Undo/撤销**，不叠加确认弹窗（避免确认疲劳）。
- [ ] E5. 设置改动**默认即时生效**，不要求"保存/应用"按钮。
- [ ] E6. 确实需要重启的项：在**该项描述里预告**生效时机，并用**页面内 InfoBar** 提示（不用模态打断），提供"立即重启"入口。
- [ ] E7. 状态提示**不只靠颜色/图标**表达含义，必须带文字。
- [ ] E8. 状态提示的严重度（信息 / 警告 / 错误 / 成功）与内容匹配，不滥用警告色。
- [ ] E9. 失败路径有明确文案与重试入口（测速失败、CDN 列表拉取失败、保存失败）。
- [ ] E10. 未保存/待生效/失败的状态**不会被静默吞掉**（用户离开时能得知结果）。

### F. 可发现性 / 可访问性
- [ ] F1. 设置页提供**搜索**：匹配标题 + 描述 + 别名，结果显示所属分组（面包屑），并支持"仅看已修改"与按分组过滤。
- [ ] F2. 搜索框里**曝光可用的过滤语法**（可用占位符或提示清单），可点选插入。
- [ ] F3. 罕用/实验/开发者设置**默认不出现**在搜索结果与主视图，需要显式入口（如 `@高级` 或折叠区）。
- [ ] F4. 搜索支持**清空**与撤销（历史查询），且空结果给出可执行的下一步（换个词 / 清空过滤条件）。
- [ ] F5. 设置入口位于导航的**末位（帮助/关于之前）**，符合平台惯例。
- [ ] F6. 焦点顺序按视觉顺序（标签 → 控件），每组可键盘遍历，不把整行做成含混的嵌套控件。
- [ ] F7. 每个控件有**可读的程序化名称**（屏幕阅读器能读出"默认画质，当前：1080P"这类"名称+当前值"）。
- [ ] F8. 文字对比度、状态颜色在浅/深/高对比主题下都可用。
- [ ] F9. 卡片/行进入与重排有过渡动画（可选但推荐），不做突兀跳动。

> 清单共 42 条（A8 + B9 + C5 + D7 + E10 + F9 − 6），其中可先落地的"低成本高收益"五项：**A2 命名粒度一致、B3 描述不重复标题、B4 生效时机一句话、D4 已修改指示、F1 设置搜索**。

---

## 附：来源清单（按引用顺序）

**Windows / WinUI（一等证据）**
1. [Guidelines for app settings — Windows apps（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/apps/design/app-settings/guidelines-for-app-settings)
2. [SettingsPageExample.xaml（Community Toolkit 官方示例源码）](https://raw.githubusercontent.com/CommunityToolkit/Windows/main/components/SettingsControls/samples/SettingsPageExample.xaml)
3. [SettingsCard — Community Toolkits for .NET（Microsoft Learn）](https://learn.microsoft.com/en-us/dotnet/communitytoolkit/windows/settingscontrols/settingscard)
4. [SettingsCard.md（MicrosoftDocs/CommunityToolkit 文档源）](https://github.com/MicrosoftDocs/CommunityToolkit/blob/main/docs/windows/SettingsControls/SettingsCard.md)
5. [SettingsCardSample.xaml（官方示例源码）](https://raw.githubusercontent.com/CommunityToolkit/Windows/main/components/SettingsControls/samples/SettingsCardSample.xaml)
6. [SettingsExpander — Community Toolkits for .NET（Microsoft Learn）](https://learn.microsoft.com/en-us/dotnet/communitytoolkit/windows/settingscontrols/settingsexpander)
7. [Content layout and spacing（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/apps/design/basics/content-basics)
8. [NavigationView（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/apps/develop/ui/controls/navigationview)
9. [Understand and explore Windows Settings（Microsoft Support）](https://support.microsoft.com/en-us/windows/experience/exploring-windows-settings)
10. [InfoBar（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/apps/design/controls/infobar)
11. [Configure PowerToys General Settings（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/powertoys/general)
12. [Configure PowerToys with Group Policy Settings（Microsoft Learn）](https://learn.microsoft.com/en-us/windows/powertoys/grouppolicy)
13. [Files 应用 `GeneralPage.xaml`（Windows 生态开源实现）](https://raw.githubusercontent.com/files-community/Files/main/src/Files.App/Views/Settings/GeneralPage.xaml)
14. [Files 应用 `AppearancePage.xaml`](https://raw.githubusercontent.com/files-community/Files/main/src/Files.App/Views/Settings/AppearancePage.xaml)
15. [Files 应用 `AboutPage.xaml`](https://raw.githubusercontent.com/files-community/Files/main/src/Files.App/Views/Settings/AboutPage.xaml)
16. [Files 应用 `Resources.resw`（文案与确认对话框）](https://raw.githubusercontent.com/files-community/Files/main/src/Files.App/Strings/en-US/Resources.resw)

**开发者工具类产品**
17. [User and workspace settings（VS Code 官方文档）](https://code.visualstudio.com/docs/configure/settings)
18. [settings.md（vscode-docs 文档源）](https://raw.githubusercontent.com/microsoft/vscode-docs/main/docs/configure/settings.md)
19. [Configuring the IDE / Restore IDE settings（IntelliJ IDEA 官方文档）](https://www.jetbrains.com/help/idea/configuring-project-and-ide-settings.html)
20. [Search everywhere（IntelliJ IDEA 官方文档）](https://www.jetbrains.com/help/idea/searching-everywhere.html)
21. [Custom Settings Groups（IntelliJ Platform Plugin SDK）](https://plugins.jetbrains.com/docs/intellij/settings-groups.html)

**平台设计规范（Windows 之外的通用佐证）**
22. [Settings | Mobile（Android Developers）](https://developer.android.com/design/ui/mobile/guides/patterns/settings)
23. [Android settings design guidelines（AOSP）](https://source.android.com/docs/core/settings/settings-guidelines)
24. [Settings — Material Design（M1，官方标注不再维护）](https://m1.material.io/patterns/settings.html)

**交互模式与危险操作**
25. [10 Usability Heuristics for User Interface Design（NN/g）](https://www.nngroup.com/articles/ten-usability-heuristics/)
26. [Progressive Disclosure（NN/g）](https://www.nngroup.com/articles/progressive-disclosure/)
27. [Settings management（UX Patterns Guide）](https://uxpatternsguide.com/patterns/settings-management/)
28. [Destructive action confirmation（UX Patterns Guide）](https://uxpatternsguide.com/patterns/destructive-action-confirmation/)
29. [Destructive actions — Pajamas Design System（GitLab）](https://design.gitlab.com/patterns/destructive-actions)
30. [How To Manage Dangerous Actions In User Interfaces（Smashing Magazine）](https://www.smashingmagazine.com/2024/09/how-manage-dangerous-actions-user-interfaces/)

**产品侧最小对照（第 4 节）**
31. [How do I log out?（Discord 官方支持）](https://support.discord.com/hc/en-us/articles/209572128-How-do-I-log-out)
32. [How to Delete your Discord Account（Discord 官方支持）](https://support.discord.com/hc/en-us/articles/212500837-How-to-Delete-your-Discord-Account)
33. [How to log out of Spotify（Spotify 官方支持）](https://support.spotify.com/us/article/how-to-log-out/)
34. [Spotify storage information / Clear cache（Spotify 官方支持）](https://support.spotify.com/us/article/storage-information/)
35. [Telegram Desktop `settings_common.h`（开源实现，用于确认设置分组与行构造的存在性）](https://raw.githubusercontent.com/telegramdesktop/tdesktop/dev/Telegram/SourceFiles/settings/settings_common.h)

**取证原始转储（本次抓取的正文文本，供复核）**
- `docs/research/_raw/` 目录下的 `*.txt`（每条含 `SOURCE:` 与 `STATUS:` 头）；抓取脚本为 `_raw/fetch*.ps1`。
