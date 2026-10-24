//! 直播页：顶部分区 tab 栏 + 虚拟化直播网格
//!
//! 纯渲染函数（无任何 hooks，满足 reactor hook 固定序列约束）。
//! 数据流在 app.rs 持有（live_rooms 共享槽 + fire 通道），
//! 本模块只负责把数据渲染成 View。
//!
//! 虚拟化机制与首页瀑布流**共用同一套实现**（[`crate::ui::virtual_grid`]：列分配 +
//! 可见区间 + 占位 spacer）：只挂载 [offset - 0.25*viewport, offset + 1.25*viewport]
//! 窗口内的卡片，其余用占位 spacer 撑高。直播卡片全部等高（封面 16:9 + 固定高
//! 文本区），因此最短列分配 ≡ 规则轮转（i%cols），与旧网格布局一致。
//!
//! 直播间详情已迁移到独立窗口（`src/window/live.rs::LiveWindow`，窗口内后台
//! 拉取），主窗口不再渲染详情页——避免主窗口卡死。

use windows_reactor::*;

use crate::model::{LiveAreaTab, LiveRoomItem, fmt_count};
use crate::ui::card::CardHover;
use crate::ui::kit;
use crate::ui::virtual_grid;
use crate::core::image_cache::display_uri;
use std::iter::repeat_n;

// 品牌色 / 文字 / 卡片色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。

/// 单张卡片的三类事件回调：点击打开直播间、指针进入（hover 变粉）、指针退出。
/// 由 app.rs 按 room_id 缓存为稳定 `Callback`：卡片渲染重用时三个闭包跨渲染仍是
/// 同一个 `Rc`（`Callback` 内部是 `Rc<dyn Fn(T) -> bool>`，`PartialEq` =
/// `Rc::ptr_eq` 或两侧 identity 相等；`Callback::new` 的 identity 是 `None`）→
/// planner 判定 `callback_changed` 为假，省掉每张卡的闭包构造 + 一次
/// `SetRoutedCallback`（native 侧 `routed_callbacks` 表项插入/替换）。
/// ⚠️ 省掉的**只有这两项**，不是"跳过 diff"：reactor 里**没有** `can_skip_update`
/// / "未变化子树跳过 reconcile" 这类机制（全源码检索零命中），组件收到消息一律
/// 重跑 `view()` 并全量 reconcile（口径同 `crate::ui::card::CardHandlers`）。
pub type LiveHandlers = (Callback<()>, Callback<PointerEventInfo>, Callback<()>);

/// 虚拟化行间距（列内上下卡片间距，估算累积高度用，与卡片内部 cover→文本
/// 间距一致，保证 estimate 与实际渲染精确对齐）。
const ROW_SPACING: f64 = 12.0;
/// 等高化文本区高度：分区 tag + 标题(截断2行) + UP名 的固定区域。容器固定高
/// → 卡片高度 = cover_height + spacing + 该值，完全确定，不依赖文本测量，
/// 虚拟化估算精确、缩放中布局稳定。
const LIVE_TEXT_AREA_HEIGHT: f64 = 110.0;

/// 直播页渲染：顶部 tab 栏（固定）+ 虚拟化直播网格（滚动区）。
///
/// `tabs` 为父分区列表、`cur_tab` 当前选中（0 = 推荐，>0 = 父分区 id）。
/// `handlers` 按 room_id 取稳定卡片回调（app.rs 缓存）；`hover` 是当前 hover
/// 的 room_id（Option<u64>，索引随滑窗变化会失效）。
///
/// `viewer` 是 app.rs 持有的 `ElementRef<ScrollViewer>`：`Root::view` 的
/// `use_effect` 用它注册 `observe_scroll_offsets`，滚动偏移 / 内容高 / 视口高经
/// `RootMsg::LiveScroll` 回到 `Root::update`——同时驱动虚拟窗口（`scroll_offset`）
/// 与触底分页（分区 tab 追加下一页）。本函数只负责把 ref 绑到列表 ScrollViewer。
///
/// `busy` / `requested` 是"列表还没内容"时的三态判据（app.rs 渲染期读一次
/// `live_busy` / `live_init` 快照传进来），同 `home.rs::home_ui`：
///   * `busy`（请求进行中）或 `!requested`（首屏请求还没发起：组件首帧 / 刚切到
///     本路由那一帧，启动 effect 还没跑）→ 转圈"正在加载直播…"；
///   * 请求已结束、没错误、也没内容 → 中性引导 + 刷新入口；
///   * 有错误 → 错误块（列表为空）/ tab 栏下方的紧凑错误条（列表已有内容）。
#[allow(clippy::too_many_arguments)]
pub fn live_list_ui(
    cols: usize,
    cover_height: f64,
    items: &[LiveRoomItem],
    error: Option<String>,
    // 忙态 / 首屏请求是否已发起（见上方三态判据说明）
    busy: bool,
    requested: bool,
    tabs: &[LiveAreaTab],
    cur_tab: i32,
    on_tab: impl Fn(i32) + Clone + 'static,
    hover: Option<u64>,
    handlers: impl Fn(u64) -> LiveHandlers + Clone + 'static,
    // ⚠️ 死参数已删（2026-10-24）：原为 `&ElementRef<ScrollViewer>`，理由同
    // `home.rs::home_ui`——界面库移除 `observe_scroll_offsets` 且无替代，
    // 该参数已无任何读取方（见 `app.rs` 里"首页滚动观察 —— 已移除"的记录）。
    scroll_offset: f64,
    viewport_h: f64,
    on_retry: impl Fn() + Clone + 'static,
) -> View {

    // 顶部 tab 栏固定（不随列表滚动）
    let tab_bar = live_tab_bar(tabs, cur_tab, on_tab);

    // 列表已有内容时的失败（分区翻页失败）：旧实现只在"列表为空"分支渲染错误,
    // 于是翻页失败**完全不可见**——列表停在原地、既不报错也不来新内容，用户只
    // 会觉得"卡住了"。→ 在列表上方（tab 栏下方）插一条紧凑错误条（文案 + 重试）。
    // 重试复用本页的 `on_retry`（`fire_live`）：失败时 `live_page` 不前进，重试
    // 就是重拉失败的那一页，不需要新通道。
    // 注意：这里必须**先**算错误条——下面 `content` 的错误块会把 `on_retry`
    // move 进去，算晚了就用不上了。
    let error_bar: View = if !items.is_empty() && let Some(err) = &error {
        kit::inline_error(
            format!("加载失败：{err}"),
            {
                let fire = on_retry.clone();
                Some(move || fire())
            },
        )
    } else {
        StackPanel::new().into()
    };

    // 内容区（滚动虚拟网格）
    let content: View = if items.is_empty() && error.is_none() && (busy || !requested) {
        // 首屏加载 / 切换分区加载中。
        // `|| !requested` 不能省：本路由首帧（含刚切过来那一帧）跑在
        // `live-first-load` effect 之前，`busy` 还是 false —— 只看 busy 会把
        // 刚进直播页的第一帧判成"暂时没有直播内容"。
        StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(48.0)
                    .height(48.0),
                kit::text_block("正在加载直播…").foreground(kit::text_secondary()),
            )).into()
    } else if items.is_empty() && let Some(err) = &error {
        // 首屏失败（如分区直播未登录）；数据侧把"分区真 0 条"也写成错误文案
        //（`spawn_live` 的首屏空表分支），所以空分区也落在这一档。
        StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                kit::text_block("加载失败")
                    .font_size(18.0)
                    .font_weight(FontWeight::BOLD),
                kit::text_block(err)
                    .foreground(kit::text_secondary())
                    .text_wrapping(TextWrapping::Wrap),
                // 三个分支（错误块 / 中性态 / 错误条）都要用 `on_retry`：一律 clone
                // 出闭包再交给按钮，谁都不 move 走原值，顺序改动不会互相牵制。
                Button::new()
                    .on_click({
                        let fire = on_retry.clone();
                        move || fire()
                    })
                    .content("重新加载"),
            )).into()
    } else if items.is_empty() {
        // 请求已结束（不忙）、没有错误、也没有内容：中性引导 + 刷新入口。
        // 旧实现把这一档并进了上面的"加载中"分支（判据 `items.is_empty() &&
        // error.is_none()` 不看忙态）→ 后台任务**被拒绝**
        //（`spawn_background_with_rejection` 只投完成消息、根本不填 error），或
        // 列表被清空后没接上请求时，页面永远转圈：用户分不清"卡住了"还是"真没
        // 内容"。刷新入口复用本页 `on_retry`（`fire_live`）。
        StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                kit::text_block("暂时没有直播内容")
                    .font_size(18.0)
                    .font_weight(FontWeight::BOLD),
                kit::text_block("稍后再试，或点下方「刷新」按钮").foreground(kit::text_secondary()),
                Button::new()
                    .on_click({
                        let fire = on_retry.clone();
                        move || fire()
                    })
                    .content("刷新"),
            )).into()
    } else {
        virtual_live_grid(
            cols,
            cover_height,
            items,
            handlers,
            hover,
            scroll_offset,
            viewport_h,
        )
    };

    // 滚动区：透明背景确保整个内容区命中指针测试。
    // （ScrollViewer 自身没有 padding，内边距由外层 Border 提供，效果一致。）
    let inner = Border::new()
        .background(Color {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        })
        .padding(16.0)
        .content(
            StackPanel::new()
                .spacing(0.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Stretch)
                .children((content,)),
        );
    let sv = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        // 滚动观察锚点（`Root` 侧注册 observe_scroll_offsets）
            // ⚠️ 新版 `ScrollViewer` 不支持 `element_ref`（滚动观察已移除）。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(inner);

    // 根用 grid [Auto, Auto, STAR]：vstack（StackPanel）主轴不拉伸，scroll_viewer
    // 高度=内容 → 永不滚动（用户反馈直播页滚不动）；STAR 行给有界高度。
    // 行 1（Auto）= 「已有内容时失败」的紧凑错误条：只在列表非空且失败时有高度
    //（插在 tab 栏下方、列表**上方**——翻页失败时用户正停在列表底部，插进滚动
    // 内容顶部的提示他根本看不到），其余时候是 `StackPanel::new().into()`，整行高度为 0。
    Grid::new()
        .rows([
            GridLength::Auto,
            GridLength::Auto,
            GridLength::STAR,
        ])
        .columns([GridLength::STAR])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .children((
            Border::new().grid_row(0).grid_column(0).content(tab_bar),
            Border::new().grid_row(1).grid_column(0).content(error_bar),
            Border::new().grid_row(2).grid_column(0).content(sv),
        )).into()
}

/// 顶部父分区 tab 栏：横向滚动（13 个 tab 窄窗口一行放不下）。选中 tab 粉色
/// 高亮，其余次要色。点击回调携带分区 id（0 = 推荐）。
fn live_tab_bar(
    tabs: &[LiveAreaTab],
    cur: i32,
    on_tab: impl Fn(i32) + Clone + 'static,
) -> View {
    // 动态长度列表只能走 keyed_children（children() 只吃静态元组/数组）。
    let mut children: Vec<KeyedView> = Vec::new();
    children.push(KeyedView::new(
        "tab-rec",
        live_tab_button("推荐", 0, cur == 0, on_tab.clone()),
    ));
    for (i, t) in tabs.iter().enumerate() {
        children.push(KeyedView::new(
            // key 必须唯一：数据侧 `live_area_list` 无去重（直接整表替换），接口
            // 偶发返回重复 id 时裸 id 会撞 reactor 的唯一约束（`DuplicateKey`：
            // 关掉整个窗口 / 退出 UI 线程，不是"丢一帧"）；另外父分区 id 理论上有
            // 可能是 0，会与"推荐"的
            // 哨兵（`live_cur <= 0`）语义撞车 —— 带上序号后两者都不冲突。
            format!("tab-{}-{i}", t.id),
            live_tab_button(&t.name, t.id, cur == t.id, on_tab.clone()),
        ));
    }
    ScrollViewer::new()
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Hidden)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        .height(46.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            // 内边距由 StackPanel 自身承担（旧实现在 hstack 上 `.padding(..)`，
            // 数值不变：左 16 / 上 10 / 右 16 / 下 6）。
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .margin(Thickness::new(16.0, 10.0, 16.0, 6.0))
                .keyed_children(children),
        ).into()
}

/// 单个分区 tab（选中态 accent 实心胶囊）。
///
/// 形制统一走 `kit::chip`——原先这里手拼 `Border + on_tapped`（半透明粉底 + 粉描边
/// + 15px 圆角），与材质档/搜索 tab 是另外两套写法，且没有任何 hover / 焦点反馈。
fn live_tab_button(
    name: &str,
    id: i32,
    selected: bool,
    on_tab: impl Fn(i32) + Clone + 'static,
) -> View {
    kit::chip(name, selected, move || on_tab(id))
}

// ===================== 虚拟化网格（列分配 / 可见区间走 ui::virtual_grid） =====================

/// 直播网格虚拟化渲染：只挂载 [`virtual_grid::visible_bounds`] 窗口内的卡片，
/// 窗口外上下用占位 spacer 撑到该列估算总高。
///
/// 列分配、可见区间二分、spacer 生成顺序全部由 [`crate::ui::virtual_grid`] 提供
/// （与首页瀑布流共用同一套实现）；本函数只提供两样页面特有的东西：估算高度
/// （[`estimate_live_card_height`]，等高卡片 → 最矮列插入恒等于规则轮转 `i % cols`）
/// 与卡片 builder。`handlers` 按 room_id 取稳定卡片回调；`hover` 是当前 hover 的
/// room_id。
fn virtual_live_grid<F>(
    cols: usize,
    cover_height: f64,
    items: &[LiveRoomItem],
    handlers: F,
    hover: Option<u64>,
    offset: f64,
    viewport_h: f64,
) -> View
where
    F: Fn(u64) -> LiveHandlers + Clone + 'static,
{
    if items.is_empty() {
        return StackPanel::new().into();
    }
    let layout = virtual_grid::build_layout(cols, ROW_SPACING, items.len(), |_| {
        estimate_live_card_height(cover_height)
    });
    let (top, bottom) = virtual_grid::visible_bounds(offset, viewport_h);
    let mut col_elems: Vec<KeyedView> = Vec::with_capacity(cols);
    for c in 0..cols {
        // 本列：顶部 spacer + 可见卡片 + 底部 spacer（顺序与高度算法在
        // virtual_grid 里，key 用 `live-{room_id}-{全局下标}`，理由见下）
        let (children, _visible) =
            virtual_grid::column_children(&layout, c, top, bottom, |i| {
                let item = &items[i];
                let hovered = hover == Some(item.room_id);
                // 稳定的卡片事件回调（同 room_id 跨渲染复用同一 Rc）：省的是闭包构造与
                // `SetRoutedCallback` 表替换，**不**省本次 reconcile（见 `LiveHandlers`）
                let (tapped, entered, exited) = handlers(item.room_id);
                (
                    // key 既要**稳定**又要**唯一**：
                    //  · 稳定（room_id）：虚拟窗口平移、顶部 spacer 出现/消失会让每列
                    //    children 整体平移一位，positional 匹配错位 → 所有卡片被
                    //    unmount/mount 重新解码 → 封面统一闪烁。room_id key 让
                    //    reconciler 走 keyed 匹配，控件按 key 复用。
                    //  · 唯一：数据侧（app.rs `spawn_live`）追加分支只用**旧表**建
                    //    `known` 去重、不会把本页已通过的项加回 `known`，page == 1
                    //    更是整表替换零去重 → 同一页内的重复 room_id 会直接进列表，
                    //    裸 room_id 当 key 就撞 reactor 的唯一约束（`DuplicateKey`：
                    //    关掉整个窗口 / 退出 UI 线程，不是"丢一帧"）。补上序号兜底唯一。
                    //    序号取 `i`＝items 里的**全局**下标（不是可见窗口内的槽位号）：
                    //    直播列表只追加、不从头丢弃（整表替换只发生在切分区 page == 1），
                    //    全局下标对同一张卡跨渲染恒定 → 稳定性不受影响。
                    format!("live-{}-{i}", item.room_id),
                    live_card(item, cover_height, hovered, tapped, entered, exited),
                )
            });
        // keyed_children 直接返回 View，无法再链式挂 grid_column，因此列由
        // Border 承载列号，内部再放卡片 StackPanel。
        col_elems.push(KeyedView::new(
            format!("col{c}"),
            Border::new()
                .grid_column(c as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    StackPanel::new()
                        .spacing(ROW_SPACING)
                        .keyed_children(children),
                ),
        ));
    }
    Grid::new()
        .columns(repeat_n(GridLength::STAR, cols))
        .column_spacing(16.0)
        .keyed_children(col_elems).into()
}

/// 单张直播卡片高度（虚拟化行分配用）：封面 cover_height（16:9）+ 间距 +
/// 文本区固定高 + 上下内边距。与 live_card 实际渲染一致，保证虚拟化 spacer
/// 零误差、缩放中布局稳定。
fn estimate_live_card_height(cover_height: f64) -> f64 {
    cover_height + ROW_SPACING + LIVE_TEXT_AREA_HEIGHT + 24.0
}

/// 单张直播卡片：封面（16:9 + 在线角标）+ 固定高文本区（分区 tag + 标题
/// 截断 2 行 + UP名 单行省略）。`tapped`/`entered`/`exited` 是 app.rs 按
/// room_id 缓存的稳定回调：**直接透传**给 builder 才保住回调身份（包一层闭包
/// 就是新 `Rc`，白丢 `SetRoutedCallback` 表替换那一项省法，见 `LiveHandlers`）。
fn live_card(
    item: &LiveRoomItem,
    cover_height: f64,
    hovered: bool,
    tapped: Callback<()>,
    entered: Callback<PointerEventInfo>,
    exited: Callback<()>,
) -> View {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let cover_uri = display_uri(&item.cover);

    // 封面（grid 叠放：灰底占位 + 图片 + 在线角标右上角）
    // `Image::source` 返回 Result：URI 不合法时不渲染图片，灰底占位与角标仍在。
    // `decode_width(320)` 限制解码宽度（卡片显示宽约 300 DIP），省内存与解码开销。
    let cover_img: View = match Image::new().source(cover_uri) {
        Ok(img) => img
            .decode_width(320)
            .stretch(Stretch::UniformToFill)
            .height(cover_height)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
        Err(_) => StackPanel::new().into(),
    };
    let cover: View = Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0x1F,
                    g: 0x1F,
                    b: 0x24,
                })
                .height(cover_height)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(StackPanel::new()),
            cover_img,
            Border::new()
                .background(kit::accent())
                .corner_radius(4.0)
                .padding(4.0)
                .margin(6.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Top)
                .content(
                    kit::text_block(format!("{}人", fmt_count(item.online)))
                        .font_size(11.0)
                        .foreground(white),
                ),
        )).into();
    let cover = Border::new().corner_radius(8.0).content(cover);

    Border::new()
        .corner_radius(8.0)
        .background(kit::card_bg())
        .border_brush(if hovered { kit::accent() } else { kit::card_border() })
        .border_thickness(Thickness::uniform(1.0))
        // hover「激活动画」：与首页/我的/历史收藏同一套（同源见
        // [`CardHover::hover_lift`]：上浮量、缩放倍率、补间时长都出自 ui/card.rs）。
        // 本页是虚拟化网格——滚动只会增删卡片（key 集合变化），同 key 元素不会被
        // 重新 mount，属性按值下发即可。
        .hover_lift(hovered)
        // 卡片点击 = Tapped 路由事件（按下与抬起都在卡内才触发），且回调
        // **原样透传** `tapped`：`Callback<()>` 命中 `IntoUnitCallback` 的原样
        // 返回分支，不再包一层闭包 → 同 room_id 跨渲染仍是同一 `Rc`，省掉一次
        // `SetRoutedCallback` 表替换（见 LiveHandlers 注释；这里省的**不是** diff）。
        .on_tapped(tapped)
        .on_pointer_entered(entered)
        // 退出事件仍需包一层转发闭包：`on_pointer_exited` 收
        // `Callback<PointerEventInfo>`，而 `LiveHandlers` 里退出回调是
        // `Callback<()>`（类型别名与 app.rs 共享，签名不动）。代价如实记：这层
        // 包装每次渲染都是新 `Rc`（`Callback::new` 的 identity 恒为 None），于是
        // **每次渲染、每张可见卡**都会为 pointer_exited 重发一次
        // `SetRoutedCallback`（表项替换，见 planner/element.rs 的 `callback_changed`
        // 与 native/winui 的 `routed_callbacks`）。量级不大，但确实存在——它不会
        // 因为"卡片没变"而被跳过（reactor 无"未变化子树跳过 reconcile"机制）。
        .on_pointer_exited(move |_: PointerEventInfo| {
            exited.call(());
        })
        // 内边距 12 由 StackPanel 自身承担（旧实现即 vstack 上的 `.padding(12.0)`）；
        // 卡片高度估算 estimate_live_card_height 的 +24 与此对应，数值不变。
        .content(
            StackPanel::new()
                .spacing(ROW_SPACING)
                .margin(12.0)
                .children((
                    cover,
                    // 文本区：固定高容器（与首页 feed_card 等高化一致）。高度
                    // LIVE_TEXT_AREA_HEIGHT 确定 → 卡片总高 = cover + spacing + 该值，
                    // 与 estimate_live_card_height 精确一致，虚拟化零误差。
                    StackPanel::new()
                        .spacing(8.0)
                        .height(LIVE_TEXT_AREA_HEIGHT)
                        .vertical_alignment(VerticalAlignment::Top)
                        .children((
                            // 分区 tag（灰色圆角，hover 变粉）
                            Border::new()
                                .background(Color {
                                    a: 40,
                                    r: 0xFB,
                                    g: 0x72,
                                    b: 0x99,
                                })
                                .corner_radius(4.0)
                                .padding(4.0)
                                .horizontal_alignment(HorizontalAlignment::Left)
                                .content(
                                    kit::text_block(if item.area.is_empty() {
                                        "直播"
                                    } else {
                                        &item.area
                                    })
                                    .font_size(11.0)
                                    .foreground(if hovered {
                                        kit::accent()
                                    } else {
                                        kit::text_secondary()
                                    }),
                                ),
                            // 标题（hover 变粉提示可点；max_lines(2) + 省略号保证文本区不溢出）
                            kit::text_block(&item.title)
                                .font_size(15.0)
                                .font_weight(FontWeight::BOLD)
                                .text_wrapping(TextWrapping::Wrap)
                                .max_lines(2)
                                .text_trimming(TextTrimming::CharacterEllipsis)
                                .foreground(if hovered { kit::accent() } else { kit::text_primary() }),
                            // UP名（APP 分区接口无头像字段，只显示昵称；单行省略）
                            kit::text_block(&item.up_name)
                                .font_size(13.0)
                                .foreground(kit::text_secondary())
                                .text_trimming(TextTrimming::CharacterEllipsis)
                                .text_wrapping(TextWrapping::Wrap),
                        )),
                )),
        ).into()
}
