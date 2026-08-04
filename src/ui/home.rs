//! 首页：瀑布流（Masonry）网格 + "上次看到这里"分隔卡 + 滚动分页
//!
//! 数据流在 app.rs（hooks 固定序列），本模块为纯渲染函数。
//! 列数由 app.rs 按窗口宽度连续自适应计算传入，封面 16:10 随列宽变化。
//! 刷新（PiliPlus 式）：新推荐整体置顶、旧内容续尾，交界处插"上次看到这里"
//! 分隔卡（点击刷新）——新拼旧、首尾拼接成连续流，滚轮上下滚动浏览。
//! 瀑布效果：每张卡插入当前最矮列，标题行数不同 → 列底参差错落。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_reactor::*;

use crate::model::{FeedItem, fmt_count, fmt_duration};

/// B站品牌粉
const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
/// 卡片文字（浮在深色亚克力背景上 → 浅色）
const TEXT_PRIMARY: Color = Color {
    a: 255,
    r: 0xEF,
    g: 0xEF,
    b: 0xF3,
};
const TEXT_SECONDARY: Color = Color {
    a: 255,
    r: 0xA2,
    g: 0xA7,
    b: 0xB0,
};
/// 卡片背景：完全透明（亚克力透出，"卡片"靠浅色文字 + 描边界定）
const CARD_BG: Color = Color {
    a: 0,
    r: 0xF6,
    g: 0xF7,
    b: 0xFB,
};
/// 卡片描边（半透明白）
const CARD_BORDER: Color = Color {
    a: 0x80,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};

/// 单张卡片的三类事件回调：点击打开、指针进入（hover 变粉）、指针退出。
/// 由 app.rs 按 bvid 缓存为稳定 `Callback`（Arc 指针相等）：卡片渲染重用时
/// 三个闭包跨渲染保持同一 Arc → reconciler `can_skip_update` 命中，未变化
/// 的卡片跳过 diff 与事件重挂（拖拽/滚动时 FPS 卡顿的根因消除）。
pub type CardHandlers = (Callback<()>, Callback<PointerEventInfo>, Callback<()>);

/// 瀑布流虚拟化：列内卡间距（与 vstack spacing 一致，估算累积高度用）。
const CARD_SPACING: f64 = 12.0;
/// "上次看到这里"分隔卡的估算高度（虚拟化定位旧内容瀑布区顶用）。
const BREAK_MARKER_HEIGHT: f64 = 44.0;
/// 等高化文本区高度（PiliPlus 借鉴）：封面下播放量/标签/标题(截断2行)/UP名固定区域。
/// 容器固定高 → 卡片高度 = cover_height + spacing + 该值，完全确定，不依赖文本测量，
/// 虚拟化估算精确、缩放中布局稳定。按各元素行高 + 间距 + 内边距余量取 140。
const TEXT_AREA_HEIGHT: f64 = 140.0;
/// 虚拟化可见卡数统计（app.rs 每秒打印，验证虚拟窗口大小与缓冲是否过大）。
pub static VIRTUAL_VISIBLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 首页渲染：规则多列网格 + 时间轴分隔标记 + 滚动分页。
///
/// 纯渲染函数：无任何 hooks（hover 状态由 app.rs 固定 hook 序列持有），
/// 保证路由切换时组件内部不新增 hook 槽位（reactor 全局 hook 序列约束）。
/// `cols` 列数、`cover_height` 封面高（16:10 随列宽）均由 app.rs 计算传入；
/// `break_at` 是"上次看到这里"分隔标记的全局索引（刷新后新内容条数）；
/// `break_time` 是该次刷新发生的时间（显示在分隔线中间）。
///
/// `is_loading` 是 app.rs 持有的共享状态（Arc<Mutex>）：reactor 的
/// on_view_changed 事件只在 ScrollViewer 首次 mount 时注册一次，闭包须每次
/// 读取共享值，否则捕获 bool 快照会导致分页判断失效。
///
/// `hover` 是当前 hover 的卡片 bvid（Option<String>，非全局索引——索引随列表
/// 刷新/滑窗变化会失效，bvid 稳定）。`handlers` 按 bvid 返回稳定的卡片事件
/// 回调（app.rs 缓存构建，首次构建后续复用）。
#[allow(clippy::too_many_arguments)]
pub fn home_ui(
    cols: usize,
    cover_height: f64,
    items: &[FeedItem],
    break_at: Option<usize>,
    break_time: Option<String>,
    error: Option<String>,
    load_more: impl Fn() + Clone + 'static,
    on_refresh: impl Fn() + Clone + 'static,
    // 下拉刷新（RefreshContainer）：共享槽位存 deferral，app 异步刷新完成后 complete()
    pull_deferral: Arc<Mutex<Option<RefreshDeferral>>>,
    is_loading: Arc<Mutex<bool>>,
    // 当前滚动 offset（on_view_changed 写入、on_pointer_wheel 判断"贴顶"）。
    // 事件回调只首次 mount 注册，须读共享 Arc 而非捕获快照。
    offset_shared: Arc<Mutex<f64>>,
    // 虚拟化：当前滚动 offset（state 值，驱动虚拟窗口）与滚动回调（更新 state
    // 触发重渲染）。on_view_changed 只在 ScrollViewer mount 时注册一次，回调须
    // 捕获稳定 setter（use_state 的 setter 跨渲染稳定）。
    scroll_offset: f64,
    on_scroll: impl Fn(f64) + Clone + 'static,
    // 视口高度估算（DIP）：虚拟窗口 = [offset - viewport, offset + 2*viewport]，
    // 只挂载该范围内的卡片，其余用占位 spacer 撑高（缩放/滚动帧率个位数根因）。
    viewport_h: f64,
    // 顶部"正在刷新"指示条可见性（app.rs 触发刷新时置 true，异步完成置 false）
    pull_visible: bool,
    hover: Option<String>,
    handlers: impl Fn(&str) -> CardHandlers + Clone + 'static,
) -> Element {

    // 首屏加载
    if items.is_empty() && error.is_none() {
        return vstack((
            ProgressRing::indeterminate().width(48.0).height(48.0),
            text_block("正在加载推荐…").foreground(TEXT_SECONDARY),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into();
    }

    // 首屏失败
    if items.is_empty() && let Some(err) = &error {
        return vstack((
            text_block("加载失败").font_size(18.0).bold(),
            text_block(err).foreground(TEXT_SECONDARY).wrap(),
            button("重新加载").on_click({
                let load_more = load_more.clone();
                move || load_more()
            }),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into();
    }

    // 瀑布流（Masonry）虚拟化：新内容置顶 + 时间轴分隔标记 + 旧内容续尾。
    // 只挂载可见窗口内的卡片，上下用估算 spacer 撑高——卡片从全量 60-90 张
    // 降到 1~3 屏（缩放时 WinUI 布局只碰可见十几张，根治斜角缩放个位数帧率）。
    // 未刷新（break_at 为 None）时整块一个瀑布；分隔标记越界则忽略。
    let content: Element = match break_at.filter(|b| *b < items.len()) {
        Some(b) => {
            let (new_part, old_part) = items.split_at(b);
            // 新内容瀑布（区顶 = 滚动内容顶部）
            let (new_el, new_total) = virtual_masonry(
                cols,
                cover_height,
                new_part,
                handlers.clone(),
                hover.clone(),
                scroll_offset,
                viewport_h,
            );
            let break_el = break_marker(break_time.clone(), on_refresh.clone());
            // 旧内容瀑布的区顶：新瀑布底 + 间距 + 分隔卡高 + 间距
            let old_top = new_total + CARD_SPACING + BREAK_MARKER_HEIGHT + CARD_SPACING;
            let (old_el, _old_total) = virtual_masonry(
                cols,
                cover_height,
                old_part,
                handlers.clone(),
                hover.clone(),
                scroll_offset - old_top,
                viewport_h,
            );
            vstack((new_el, break_el, old_el))
                .spacing(CARD_SPACING)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
        }
        None => virtual_masonry(
            cols,
            cover_height,
            items,
            handlers.clone(),
            hover.clone(),
            scroll_offset,
            viewport_h,
        )
        .0,
    };

    // 下拉刷新浮窗构造在下方 sv 之后（grid 叠放、悬浮于内容上方）。
    // 无限滚动：接近底部加载下一页。加载中（is_loading）忽略防连发。
    // is_loading 用共享 Arc<Mutex> 动态读取：on_view_changed 事件只在
    // ScrollViewer 首次 mount 注册一次，闭包若捕获 bool 快照会永久拦截分页。
    // 刷新不监听滚轮（滚轮只负责上下平滑浏览）；刷新仅两种方式：
    // 1. RefreshContainer 手势下拉  2. 主窗口右下角浮动刷新按钮。
    // （追加）3. 滚轮贴顶向上滚（on_pointer_wheel，鼠标用户可触发）。
    //
    // on_pointer_wheel 挂在内容 vstack 上而非 ScrollViewer：ScrollViewer 处理
    // 滚轮滚动时会标记路由事件 Handled，普通注册（handledEventsToo=false）在
    // ScrollViewer 层收不到；内容层在冒泡路径中先于 ScrollViewer，可正常收到。
    // 透明背景确保整个内容区命中指针测试（否则空白处事件穿透，滚轮收不到）。
    let inner = vstack((content,))
        .spacing(0.0)
        .background(Color {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        })
        .on_pointer_wheel({
            let on_refresh = on_refresh.clone();
            let loading = is_loading.clone();
            let offset_sh = offset_shared.clone();
            move |info: PointerEventInfo| {
                // 贴顶（offset≈0）且滚轮向上滚（下拉方向）→ 触发下拉刷新
                let loading_now = *loading.lock().unwrap();
                if loading_now {
                    return;
                }
                let offset = *offset_sh.lock().unwrap();
                if offset <= 0.5 && info.mouse_wheel_delta > 0 {
                    on_refresh();
                }
            }
        });
    let sv = scroll_viewer(inner)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(16.0)
        .on_view_changed({
            let load_more = load_more.clone();
            let loading = is_loading.clone();
            let offset_sh = offset_shared.clone();
            let on_scroll = on_scroll.clone();
            move |offset, scrollable| {
                // 写回共享 offset：on_pointer_wheel 需要判断"贴顶"触发下拉刷新，
                // 而 ViewChanged 是唯一能拿到 offset 的地方
                *offset_sh.lock().unwrap() = offset;
                // 触发重渲染：虚拟窗口（可见卡片范围）随滚动位置移动
                on_scroll(offset);
                if *loading.lock().unwrap() {
                    return;
                }
                if offset > 0.0 && scrollable > 0.0 && offset + 800.0 >= scrollable {
                    load_more();
                }
            }
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch);

    // 悬浮刷新浮窗：不占位、悬浮于内容上方（grid 叠放同 cell）。平时
    // opacity=0 + is_hit_test_visible(false) → 完全隐形且指针穿透（不挡滚轮
    // 滚动与贴顶刷新）；触发刷新时 opacity 淡入 + ProgressRing 转圈动画；
    // 刷新完成（app.rs 置 pull_visible=false）淡出收回。只在触发刷新时出现。
    // ProgressRing::indeterminate 是常驻动画（每帧合成），常态 pull_visible=false
    // 也空转——改为仅刷新时挂载（否则 Empty），杜绝背景动画消耗 GPU。
    let pull_content: Element = if pull_visible {
        hstack((
            ProgressRing::indeterminate()
                .width(20.0)
                .height(20.0)
                .foreground(BILI_PINK),
            text_block("正在刷新…")
                .font_size(13.0)
                .foreground(TEXT_SECONDARY),
        ))
        .spacing(10.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else {
        Element::Empty
    };
    let pull_floating: Element = border(pull_content)
    .background(Color {
        a: 200,
        r: 0x16,
        g: 0x16,
        b: 0x1C,
    })
    .corner_radius(20.0)
    .height(40.0)
    .margin(Thickness {
        left: 0.0,
        top: 16.0,
        right: 0.0,
        bottom: 0.0,
    })
    .opacity(if pull_visible { 1.0 } else { 0.0 })
    .with_opacity_transition(Duration::from_millis(180))
    .is_hit_test_visible(false)
    .horizontal_alignment(HorizontalAlignment::Center)
    .vertical_alignment(VerticalAlignment::Top)
    .into();

    // 真·下拉刷新（RefreshContainer，Windows App SDK 原生手势）：手势下拉触发
    // 回调——先存 deferral 保持"刷新中"指示器，再触发 on_refresh()；app 异步
    // 拉完数据后 complete() 收回指示器。保留原有滚轮贴顶刷新（鼠标无触摸屏）。
    let pull_scroll: Element = RefreshContainer::new(sv)
        .pull_direction(RefreshPullDirection::TopToBottom)
        .on_refresh_requested({
            let on_refresh = on_refresh.clone();
            let deferral = pull_deferral.clone();
            move |req: RefreshRequest| {
                if let Some(d) = req.deferral() {
                    *deferral.lock().unwrap() = Some(d);
                }
                on_refresh();
            }
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into();

    // 浮窗叠放在滚动区之上（同 grid cell）：内容照常滚动，浮窗悬浮固定不随动。
    grid((
        pull_scroll.grid_column(0).grid_row(0),
        pull_floating.grid_column(0).grid_row(0),
    ))
    .columns([GridLength::STAR])
    .rows([GridLength::STAR])
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into()
}

/// 瀑布流（Masonry）虚拟化布局：每张卡插入当前"最矮"的列（估算高度），
/// 标题行数不同的卡使各列底部参差错落，形成上下瀑布效果（PiliPlus 规则
/// 网格 → 错落瀑布）。虚拟化后只挂载可见窗口内的卡片，其余位置用占位
/// spacer 撑高——ScrollViewer 内容总高不变、滚动条长度不变，但 WinUI 布局
/// 只碰可见的十几张卡（缩放斜角时不再 60-90 卡全量 Measure/Arrange）。
struct MasonryLayout {
    /// 每列的 item 索引（按列内顺序）
    col_indices: Vec<Vec<usize>>,
    /// col_cum[c][k] = 该列第 k 张卡**底边**的累积估算高度（含卡高 + 卡间
    /// spacing），严格单调递增 → 二分查找可见范围。
    col_cum: Vec<Vec<f64>>,
    /// 各列总高（估算，去掉末尾 spacing）
    col_totals: Vec<f64>,
    /// 整个瀑布区总高（估算 = max 列底）
    total: f64,
}

/// 计算瀑布布局（最矮列插入，与 feed_card 实际布局同源的估算高度）。
fn build_masonry_layout(cols: usize, cover_height: f64, items: &[FeedItem]) -> MasonryLayout {
    let mut col_indices: Vec<Vec<usize>> = vec![Vec::new(); cols];
    // 各列当前底（估算卡片高度，找最矮列插入）
    let mut col_heights: Vec<f64> = vec![0.0; cols];
    let card_h: Vec<f64> = items
        .iter()
        .map(|i| estimate_card_height(i, cover_height))
        .collect();
    for (i, h) in card_h.iter().enumerate() {
        let col = col_heights
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(c, _)| c)
            .unwrap_or(0);
        col_indices[col].push(i);
        col_heights[col] += h + CARD_SPACING;
    }
    let mut col_cum: Vec<Vec<f64>> = vec![Vec::new(); cols];
    for c in 0..cols {
        let mut cum = 0.0;
        for &i in &col_indices[c] {
            cum += card_h[i] + CARD_SPACING;
            col_cum[c].push(cum);
        }
    }
    // 去掉末尾 spacing 得列总高
    let col_totals: Vec<f64> = (0..cols)
        .map(|c| col_cum[c].last().map_or(0.0, |x| *x - CARD_SPACING))
        .collect();
    let total = col_totals.iter().cloned().fold(0.0, f64::max);
    MasonryLayout {
        col_indices,
        col_cum,
        col_totals,
        total,
    }
}

/// 该列可见卡片索引范围 [start, end)：cum 单调递增（卡底位置），
/// 底边 ≤ top 的卡在窗口上方、底边 > bottom 的卡在窗口下方，均不可见。
fn visible_range(cum: &[f64], top: f64, bottom: f64) -> (usize, usize) {
    let start = cum.partition_point(|&b| b <= top);
    let end = cum.partition_point(|&b| b <= bottom);
    (start, end)
}

/// 占位 spacer（虚拟化撑高用）：固定高度空白 Border，布局成本极低。
fn spacer(h: f64) -> Element {
    border(Element::Empty)
        .height(h)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into()
}

/// 瀑布流虚拟化渲染：返回 (虚拟瀑布 Element, 估算总高)。只挂载
/// [offset - viewport, offset + 2*viewport] 窗口内的卡片（上下各扩展一屏
/// buffer，掩盖估算高度误差导致的边缘提前/延后出现），窗口外上下用占位
/// spacer 撑到该列估算总高。可见窗口内卡片真实 vstack 堆叠（无错位）。
/// `handlers` 按 bvid 取稳定卡片回调（app.rs 缓存）；`hover` 是当前 hover 的
/// bvid——比较用 bvid 而非全局索引（索引随刷新/滑窗变化会失效）。
fn virtual_masonry<F>(
    cols: usize,
    cover_height: f64,
    items: &[FeedItem],
    handlers: F,
    hover: Option<String>,
    offset: f64,
    viewport_h: f64,
) -> (Element, f64)
where
    F: Fn(&str) -> CardHandlers + Clone + 'static,
{
    if items.is_empty() {
        return (Element::Empty, 0.0);
    }
    let layout = build_masonry_layout(cols, cover_height, items);
    // 可见窗口：视口上下各扩展 0.25 屏 buffer（掩盖估算高度误差导致的边缘
    // 提前/延后出现；滚动惯性下 ViewChanged 每帧触发重渲染，能跟上）。buffer
    // 过大 → 挂载更多卡（Debug 布局 ~2ms/卡，12-20 卡即 24-40ms/帧 = 卡顿）。
    let top = (offset - viewport_h * 0.25).max(0.0);
    let bottom = offset + 1.25 * viewport_h;
    let mut visible = 0usize;
    let mut col_elems: Vec<Element> = Vec::with_capacity(cols);
    for c in 0..cols {
        let cum = &layout.col_cum[c];
        let idxs = &layout.col_indices[c];
        let (start, end) = visible_range(cum, top, bottom);
        visible += end.saturating_sub(start);
        let mut children: Vec<Element> = Vec::new();
        // 顶部占位：该列可见区之前的累积估算高度
        let top_h = if start > 0 { cum[start - 1] } else { 0.0 };
        if top_h > 0.5 {
            children.push(spacer(top_h).with_key(format!("col{c}_top")));
        }
        // 可见卡片（真实布局堆叠，卡间 spacing 精确、无错位）
        for &i in &idxs[start..end] {
            let item = &items[i];
            let hovered = hover.as_deref() == Some(item.bvid.as_str());
            // 稳定的卡片事件回调（同 bvid 跨渲染复用同一 Arc，can_skip_update 命中）
            let (tapped, entered, exited) = handlers(&item.bvid);
            children.push(feed_card(item, cover_height, hovered, tapped, entered, exited));
        }
        // 底部占位：使该列底对齐估算总高（后面还有卡时才有）
        let bottom_h = if end == 0 {
            layout.col_totals[c] // 整列在可见窗口下方，占位撑满
        } else if end < idxs.len() {
            (layout.col_totals[c] - cum[end - 1]).max(0.0)
        } else {
            0.0 // 已到列底
        };
        if bottom_h > 0.5 {
            children.push(spacer(bottom_h).with_key(format!("col{c}_bottom")));
        }
        col_elems.push(
            vstack(children)
                .spacing(CARD_SPACING)
                .grid_column(c as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into(),
        );
    }
    // STAR 列宽：卡片随窗口等比缩放（用户否决固定列宽，缩放中卡片应实时跟随
    // 窗口拉伸）。列宽 = 视口/列数，窗口变化时由 WinUI 自动重排（虚拟化后只
    // 涉及可见的十几张卡）。
    let grid_el: Element = grid(col_elems)
        .columns(std::iter::repeat_n(GridLength::STAR, cols))
        .column_spacing(16.0)
        .into();
    // 累加（break_at 时 new/old 两段各调用一次，store 会被后段覆盖为 0）
    VIRTUAL_VISIBLE.fetch_add(visible, std::sync::atomic::Ordering::Relaxed);
    (grid_el, layout.total)
}

/// 单张卡片高度（Masonry 列分配用，PiliPlus 等高化后为精确值而非估算）：
/// 封面 cover_height（16:10）+ spacing + 文本区固定高 + 上下内边距。
/// 与 feed_card 实际渲染一致，保证虚拟化 spacer 零误差、缩放中布局稳定。
fn estimate_card_height(_item: &FeedItem, cover_height: f64) -> f64 {
    cover_height + CARD_SPACING + TEXT_AREA_HEIGHT + 24.0
}

/// "上次看到这里"横向分隔线：左右细线横跨全宽 + 中间文字 + 刷新时间，
/// 提示"上方是新的、下方是旧的"，点击刷新（回到最新）。
fn break_marker(break_time: Option<String>, on_refresh: impl Fn() + Clone + 'static) -> Element {
    // 左右细横线（1px，Stretch 撑满各自列）
    let line = || {
        border(Element::Empty)
            .height(1.0)
            .background(Color {
                a: 120,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Center)
    };
    // 中间：文字 + 刷新时间
    let mut label_items: Vec<Element> = vec![
        text_block("上次看到这里")
            .font_size(13.0)
            .foreground(TEXT_SECONDARY)
            .into(),
    ];
    if let Some(t) = break_time {
        label_items.push(
            text_block(t)
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        );
    }
    let label = hstack(label_items)
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center);
    grid((
        line().grid_column(0),
        label.grid_column(1),
        line().grid_column(2),
    ))
    .columns([GridLength::STAR, GridLength::Auto, GridLength::STAR])
    .vertical_alignment(VerticalAlignment::Center)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .on_tapped(move || on_refresh())
    .into()
}

/// 单张视频卡片（点击打开详情；hover 显示播放浮层 + 变粉反馈）。
/// `tapped`/`entered`/`exited` 是 app.rs 按 bvid 缓存的稳定回调（直接透传给
/// builder，不改包闭包——包一层就会新建 Arc，破坏 can_skip_update）。
fn feed_card(
    item: &FeedItem,
    cover_height: f64,
    hovered: bool,
    tapped: Callback<()>,
    entered: Callback<PointerEventInfo>,
    exited: Callback<()>,
) -> Element {
    let reason = item.reason.as_deref().unwrap_or("推荐");
    let duration = fmt_duration(item.duration_secs);
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };

    // 封面（grid 叠放：灰底占位 + 图片 + 时长角标 + 播放浮层）
    // 优先读本地磁盘缓存（首次渲染后由 ensure_cached 落盘），避免重复走网络。
    let cover_uri = crate::img_cache::local_uri(&item.cover)
        .unwrap_or_else(|| item.cover.clone());
    let cover: Element = grid((
        // 灰底占位（PiliPlus placeholder 借鉴）：图片异步解码完成前显示灰底，
        // 避免封面空白闪烁；Image 解码后 UniformToFill 盖满。
        border(Element::Empty)
            .background(Color {
                a: 255,
                r: 0x1F,
                g: 0x1F,
                b: 0x24,
            })
            .height(cover_height)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        Image::new_with_uri(cover_uri)
            .decode_width(480)
            .stretch(Stretch::UniformToFill)
            .height(cover_height)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        // 时长角标（封面右下角，黑色半透明）
        border(
            text_block(&duration)
                .font_size(11.0)
                .foreground(white),
        )
        .background(Color {
            a: 150,
            r: 0,
            g: 0,
            b: 0,
        })
        .corner_radius(4.0)
        .padding(4.0)
        .margin(6.0)
        .horizontal_alignment(HorizontalAlignment::Right)
        .vertical_alignment(VerticalAlignment::Bottom),
        // 播放浮层（hover 显示：粉色圆环 + 白三角，居中）
        border(
            text_block("▶")
                .font_size(16.0)
                .foreground(white)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center),
        )
        .background(Color {
            a: 110,
            r: 0xFB,
            g: 0x72,
            b: 0x99,
        })
        .border_brush(BILI_PINK)
        .border_thickness(Thickness::uniform(2.0))
        .corner_radius(24.0)
        .width(48.0)
        .height(48.0)
        .opacity(if hovered { 1.0 } else { 0.0 })
        .with_opacity_transition(Duration::from_millis(150))
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center),
    ))
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into();
    let cover = border(cover).corner_radius(8.0);

    border(
        vstack((
            cover,
            // 文本区：固定高容器（PiliPlus 等高化，mainAxisExtent 等价）。
            // 高度 TEXT_AREA_HEIGHT 确定 → 卡片总高 = cover + spacing + 该值，
            // 与 estimate_card_height 精确一致，虚拟化零误差、缩放中不抖动。
            vstack((
                // 播放量
                caption(format!("{}播放", fmt_count(item.view)))
                    .foreground(TEXT_SECONDARY)
                    .font_size(12.0),
                // 分区/推荐理由标签（灰色圆角，hover 变粉）
                border(
                    text_block(reason)
                        .font_size(11.0)
                        .foreground(if hovered { BILI_PINK } else { TEXT_SECONDARY }),
                )
                .background(Color {
                    a: 40,
                    r: 0xFB,
                    g: 0x72,
                    b: 0x99,
                })
                .corner_radius(4.0)
                .padding(4.0)
                .horizontal_alignment(HorizontalAlignment::Left),
                // 标题（hover 变粉提示可点；max_lines(2) 截断到 2 行 + 省略号，
                // 保证文本区不溢出——PiliPlus `overflow: .ellipsis` 等价）
                text_block(&item.title)
                    .font_size(15.0)
                    .bold()
                    .wrap()
                    .max_lines(2)
                    .text_trimming(1)
                    .foreground(if hovered { BILI_PINK } else { TEXT_PRIMARY }),
                // UP主
                text_block(&item.up_name)
                    .font_size(13.0)
                    .foreground(TEXT_SECONDARY)
                    .wrap(),
            ))
            .spacing(10.0)
            .height(TEXT_AREA_HEIGHT)
            .vertical_alignment(VerticalAlignment::Top),
        ))
        .spacing(CARD_SPACING)
        .padding(12.0),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(tapped)
    .on_pointer_entered(entered)
    .on_pointer_exited(exited)
    // 稳定 key（bvid）：滚动时虚拟窗口平移、顶部 spacer 出现/消失会让每列
    // children 整体平移一位，positional 匹配错位 → 所有卡片 cover 被
    // unmount/mount 重新解码 → 封面统一闪烁。bvid key 让 reconciler 走
    // keyed 匹配，卡片 native 控件按 key 复用，只有进出窗口边缘的卡才挂载。
    .with_key(item.bvid.clone())
    .into()
}
