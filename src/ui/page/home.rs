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
use crate::ui::kit;

/// B站品牌粉
#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::prefs::theme::accent()
}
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
/// 卡片背景：完全透明（材质透出，"卡片"靠浅色文字 + 描边界定）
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
/// 虚拟化估算精确、缩放中布局稳定。推荐徽标移除后按 播放量+标题2行+UP主+间距 取 104。
const TEXT_AREA_HEIGHT: f64 = 104.0;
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
/// `viewer` 是 app.rs 持有的 `ElementRef<ScrollViewer>`：滚动观察（偏移/内容高/
/// 视口高）+ 触底分页都由它承载，注册在 `Root` 的 `use_effect` 里，本函数只负责
/// 把 ref 绑到 ScrollViewer 上。
///
/// `hover` 是当前 hover 的卡片 bvid（Option<String>，非全局索引——索引随列表
/// 刷新/滑窗变化会失效，bvid 稳定）。`handlers` 按 bvid 返回稳定的卡片事件
/// 回调（app.rs 缓存构建，首次构建后续复用）。
///
/// `busy` / `requested` 是"列表还没内容"时的三态判据（app.rs 渲染期读一次
/// `feed_busy` / `feed_init` 快照传进来）：
///   * `busy`（请求进行中）或 `!requested`（首屏请求还没发起：组件首帧跑在
///     启动 effect 之前）→ 转圈"正在加载推荐…"；
///   * 请求已结束、没有错误、也没有内容 → 中性引导 + 刷新入口；
///   * 有错误 → 错误块（列表为空）/ 顶部紧凑错误条（列表已有内容）。
#[allow(clippy::too_many_arguments)]
pub fn home_ui(
    cols: usize,
    cover_height: f64,
    items: &[FeedItem],
    break_at: Option<usize>,
    break_time: Option<String>,
    error: Option<String>,
    // 忙态 / 首屏请求是否已发起（见上方三态判据说明）
    busy: bool,
    requested: bool,
    load_more: impl Fn() + Clone + 'static,
    on_refresh: impl Fn() + Clone + 'static,
    // 下拉刷新的 deferral 槽：`RefreshContainer` 手势触发时把事件自带的 deferral
    // 存进来（系统据此保持"刷新中"指示器），app 异步拉完数据后在
    // `RootMsg::FeedDone` 里取出 `complete()` 收回指示器。
    pull_deferral: Arc<Mutex<Option<RefreshDeferral>>>,
    // 滚动观察锚点：ScrollViewer 的 ElementRef 由 app.rs 持有，并在 `Root::view`
    // 的 `use_effect` 里注册 `observe_scroll_offsets`（本函数是纯渲染函数、无
    // hooks）。观察回调把 `ScrollOffsets`（偏移 + 内容高 + 视口高）投给 `Root`，
    // 由 `Root::update` 同时驱动两件事：更新虚拟窗口 offset（`scroll_offset`）与
    // 触底分页（`vertical + viewport >= extent - 预取边距` 时拉下一页）。
    viewer: &ElementRef<ScrollViewer>,
    // 虚拟化：当前滚动 offset（`Root` 的 state，由滚动观察写入）驱动虚拟窗口，
    // 只挂载该范围内的卡片，其余用占位 spacer 撑高。
    scroll_offset: f64,
    // 视口高度估算（DIP）：虚拟窗口 = [offset - viewport, offset + 2*viewport]，
    // 只挂载该范围内的卡片，其余用占位 spacer 撑高（缩放/滚动帧率个位数根因）。
    viewport_h: f64,
    // 顶部"正在刷新"指示条可见性（app.rs 触发刷新时置 true，异步完成置 false）
    pull_visible: bool,
    hover: Option<String>,
    handlers: impl Fn(&str) -> CardHandlers + Clone + 'static,
) -> View {

    // 首屏加载中：请求进行中，或**首屏请求还没发起**。
    // 后半句不能省：组件首帧跑在启动 effect（`feed-first-load` 发 FeedFire）之前，
    // 那一帧 `busy` 还是 false —— 只看 busy 会把开屏第一帧判成"暂时没有内容"。
    if items.is_empty() && error.is_none() && (busy || !requested) {
        return StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(48.0)
                    .height(48.0),
                kit::text_block("正在加载推荐…").foreground(TEXT_SECONDARY),
            ));
    }

    // 首屏失败
    if items.is_empty() && let Some(err) = &error {
        return StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                kit::text_block("加载失败")
                    .font_size(18.0)
                    .font_weight(FontWeight::BOLD),
                kit::text_block(err.as_str())
                    .foreground(TEXT_SECONDARY)
                    .text_wrapping(TextWrapping::Wrap),
                Button::new()
                    .on_click({
                        let load_more = load_more.clone();
                        move || load_more()
                    })
                    .content("重新加载"),
            ));
    }

    // 请求已结束（不忙 = 有结果了）、没有任何错误、却一条内容都没有：中性引导。
    // 旧实现把这一档并进了上面的"加载中"分支（`items.is_empty() && error.is_none()`
    // 全归加载中）→ 接口返回空表、或后台任务**被拒绝**（`spawn_background_with_rejection`
    // 只投完成消息、根本不填 error）时，页面永远转圈：用户分不清"卡住了"还是
    // "真没有内容"。这里显式区分：中性文案 + 刷新入口（复用本页 `on_refresh`，
    // 不新造通道；它还会带出顶部"正在刷新…"浮窗作为点击反馈）。
    if items.is_empty() {
        return StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                kit::text_block("暂时没有内容")
                    .font_size(18.0)
                    .font_weight(FontWeight::BOLD),
                kit::text_block("稍后再试，或点下方「刷新」按钮").foreground(TEXT_SECONDARY),
                Button::new()
                    .on_click({
                        let refresh = on_refresh.clone();
                        move || refresh()
                    })
                    .content("刷新"),
            ));
    }

    // 列表已有内容时的失败（翻页 / 加载更多失败）：旧实现只在"列表为空"分支渲染
    // 错误，于是这种失败**完全不可见**——列表停在原地、既不报错也不来新内容，
    // 是典型的"看起来卡住了"。→ 在列表上方插一条紧凑错误条（文案 + 重试）。
    // 重试直接复用本页的 `load_more` 入口：失败时游标不前进，重试就是重拉失败的
    // 那一页，不需要新通道。列表为空的首屏失败仍走上面的完整错误块（形态分工）。
    let error_bar: View = match &error {
        Some(err) => kit::inline_error(
            format!("加载失败：{err}"),
            {
                let load_more = load_more.clone();
                move || load_more()
            },
        ),
        None => View::empty(),
    };

    // 瀑布流（Masonry）虚拟化：新内容置顶 + 时间轴分隔标记 + 旧内容续尾。
    // 只挂载可见窗口内的卡片，上下用估算 spacer 撑高——卡片从全量 60-90 张
    // 降到 1~3 屏（缩放时 WinUI 布局只碰可见十几张，根治斜角缩放个位数帧率）。
    // 未刷新（break_at 为 None）时整块一个瀑布；分隔标记越界则忽略。
    let content: View = match break_at.filter(|b| *b < items.len()) {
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
            StackPanel::new()
                .spacing(CARD_SPACING)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((new_el, break_el, old_el))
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
    // 无限滚动（触底分页）由 `viewer` 的滚动观察到驱动，判定与发请求都在
    // `Root::update` 的 `FeedScroll` 分支里（见 `Root::observe_home_scroll`）。
    // 刷新不监听滚轮（滚轮只负责上下平滑浏览）；刷新有两种方式：
    // 1. 分隔卡点击 / 右下角浮动刷新按钮  2. 滚轮贴顶向上滚（待 reactor 暴露
    //    `PointerWheelChanged` 后接回，见下方注释）。
    //
    // 内容层 wrapper 用 Grid 而非 StackPanel：Grid 有 background，可铺一块全透明
    // 背景让整个内容区命中指针测试（空白处不再穿透）。
    //
    // 滚轮贴顶向上滚 → 刷新（鼠标用户没有触摸屏，下拉手势不可用）。事件挂在内容
    // 层而不是 ScrollViewer：ScrollViewer 滚动时会把手柄标记为 Handled，普通注册
    // （handledEventsToo = false）在它那一层收不到；内容层在冒泡路径中先于它。
    let inner = Grid::new()
        .background(Color {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        })
        .on_pointer_wheel_changed({
            // 贴顶判定用本次渲染的虚拟窗口偏移（滚动观察每帧回写）。
            let at_top = scroll_offset <= 0.5;
            let refresh = on_refresh.clone();
            move |info: PointerEventInfo| {
                if at_top && info.mouse_wheel_delta < 0 {
                    refresh();
                }
            }
        })
        .children((content,));
    let sv = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        // 滚动观察锚点：`Root` 侧用同一个 `ElementRef` 注册
        // `observe_scroll_offsets`，拿到偏移 / 内容高 / 视口高。
        .element_ref(viewer)
        // ScrollViewer 自身没有 padding，内边距由内层 Border 承担（视觉与滚动条
        // 位置一致）。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .grid_column(0)
        .grid_row(0)
        .content(
            Border::new()
                .padding(Thickness::uniform(16.0))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(inner),
        );

    // 悬浮刷新浮窗：不占位、悬浮于内容上方（grid 叠放同 cell）。平时
    // opacity=0 + is_hit_test_visible(false) → 完全隐形且指针穿透（不挡滚轮
    // 滚动与贴顶刷新）；触发刷新时 opacity 淡入 + ProgressRing 转圈动画；
    // 刷新完成（app.rs 置 pull_visible=false）淡出收回。只在触发刷新时出现。
    // ProgressRing::indeterminate 是常驻动画（每帧合成），常态 pull_visible=false
    // 也空转——改为仅刷新时挂载（否则 Empty），杜绝背景动画消耗 GPU。
    let pull_content: View = if pull_visible {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(10.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(20.0)
                    .height(20.0)
                    .foreground(BILI_PINK()),
                kit::text_block("正在刷新…")
                    .font_size(13.0)
                    .foreground(TEXT_SECONDARY),
            ))
    } else {
        View::empty()
    };
    let pull_floating = Border::new()
        .background(Color {
            a: 200,
            r: 0x16,
            g: 0x16,
            b: 0x1C,
        })
        .corner_radius(20.0)
        .height(40.0)
        .margin(Thickness::new(0.0, 16.0, 0.0, 0.0))
        .opacity(if pull_visible { 1.0 } else { 0.0 })
        .opacity_transition(Duration::from_millis(180))
        // 未显示时整块浮窗不参与命中测试：否则它悬在内容区顶部中央，会挡住
        // 底下的卡片点击 / 滚轮。
        .is_hit_test_visible(pull_visible)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Top)
        .grid_column(0)
        // 行 1 = 滚动区所在行（行 0 被"已有内容时失败"的错误条占用）：浮窗必须
        // 叠在**内容区**顶部，而不是飘到错误条上面去。
        .grid_row(1)
        .content(pull_content);

    // 真·下拉刷新（`RefreshContainer`，Windows App SDK 原生手势）：手势下拉触发
    // `RefreshRequested`，回调把事件自带的 deferral 存槽（系统据此保持"刷新中"
    // 指示器）并触发 `on_refresh()`；app 异步拉完数据后在 `RootMsg::FeedDone` 里
    // `deferral.complete()` 收回指示器（未 complete 直接 drop 也会释放）。
    // 鼠标用户的刷新入口：分隔卡点击 / 主窗口右下角浮动按钮 / 内容区滚轮贴顶。
    let pull_scroll = RefreshContainer::new()
        .pull_direction(RefreshPullDirection::TopToBottom)
        .on_refresh_requested({
            let slot = pull_deferral.clone();
            let refresh = on_refresh.clone();
            move |deferral: RefreshDeferral| {
                *slot.lock().unwrap() = Some(deferral);
                refresh();
            }
        })
        // 行 1（行 0 是错误条），列 0：与浮窗同格叠放
        .grid_column(0)
        .grid_row(1)
        .content(sv);

    // 浮窗叠放在滚动区之上（同 grid cell）：内容照常滚动，浮窗悬浮固定不随动。
    // 行 0（Auto）= 错误条：只在"列表已有内容 + 失败"时有高度（错误条插在列表
    // **上方**而不是滚动内容里——分页失败时用户正停在列表底部，插在内容顶部的
    // 提示他根本看不到）；其余时候是 `View::empty()`，整行高度为 0。
    Grid::new()
        .columns([GridLength::Star(1.0)])
        .rows([GridLength::Auto, GridLength::Star(1.0)])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .children((
            // `View` 挂不了网格位置（builder 已被 `content()` 消费）→ 包一层
            // Border 承载行列号（与 live.rs 的 tab 栏 / 列表写法一致）。
            Border::new()
                .grid_row(0)
                .grid_column(0)
                .content(error_bar),
            pull_scroll,
            pull_floating,
        ))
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
fn spacer(h: f64) -> View {
    Border::new()
        .height(h)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(View::empty())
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
) -> (View, f64)
where
    F: Fn(&str) -> CardHandlers + Clone + 'static,
{
    if items.is_empty() {
        return (View::empty(), 0.0);
    }
    let layout = build_masonry_layout(cols, cover_height, items);
    // 可见窗口：视口上下各扩展 0.25 屏 buffer（掩盖估算高度误差导致的边缘
    // 提前/延后出现；滚动惯性下 ViewChanged 每帧触发重渲染，能跟上）。buffer
    // 过大 → 挂载更多卡（Debug 布局 ~2ms/卡，12-20 卡即 24-40ms/帧 = 卡顿）。
    let top = (offset - viewport_h * 0.25).max(0.0);
    let bottom = offset + 1.25 * viewport_h;
    let mut visible = 0usize;
    // ⚠️ 迁移：新版 `children()` 只接受静态形状（() / 元组 / 定长数组），Vec 与
    // 迭代器一律走 `keyed_children((key, view))`。key 仍取稳定标识（列号 / bvid），
    // 不用列表索引——索引随虚拟窗口平移而失效。
    let mut col_elems: Vec<(String, View)> = Vec::with_capacity(cols);
    for c in 0..cols {
        let cum = &layout.col_cum[c];
        let idxs = &layout.col_indices[c];
        let (start, end) = visible_range(cum, top, bottom);
        visible += end.saturating_sub(start);
        let mut children: Vec<(String, View)> = Vec::new();
        // 顶部占位：该列可见区之前的累积估算高度
        let top_h = if start > 0 { cum[start - 1] } else { 0.0 };
        if top_h > 0.5 {
            children.push((format!("col{c}_top"), spacer(top_h)));
        }
        // 可见卡片（真实布局堆叠，卡间 spacing 精确、无错位）
        for &i in &idxs[start..end] {
            let item = &items[i];
            let hovered = hover.as_deref() == Some(item.bvid.as_str());
            // 稳定的卡片事件回调（同 bvid 跨渲染复用同一 Arc，can_skip_update 命中）
            let (tapped, entered, exited) = handlers(&item.bvid);
            children.push((
                item.bvid.clone(),
                feed_card(item, cover_height, hovered, tapped, entered, exited),
            ));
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
            children.push((format!("col{c}_bottom"), spacer(bottom_h)));
        }
        col_elems.push((
            format!("col{c}"),
            StackPanel::new()
                .spacing(CARD_SPACING)
                .grid_column(c as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(children),
        ));
    }
    // STAR 列宽：卡片随窗口等比缩放（用户否决固定列宽，缩放中卡片应实时跟随
    // 窗口拉伸）。列宽 = 视口/列数，窗口变化时由 WinUI 自动重排（虚拟化后只
    // 涉及可见的十几张卡）。
    let grid_el: View = Grid::new()
        .columns(std::iter::repeat_n(GridLength::Star(1.0), cols))
        .column_spacing(16.0)
        .keyed_children(col_elems);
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
fn break_marker(break_time: Option<String>, on_refresh: impl Fn() + Clone + 'static) -> View {
    // 左右细横线（1px，Stretch 撑满各自列）
    let line = || {
        Border::new()
            .height(1.0)
            .background(Color {
                a: 120,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Center)
            .content(View::empty())
    };
    // 中间：文字 + 刷新时间
    let mut label_items: Vec<(String, View)> = vec![(
        "label".to_string(),
        kit::text_block("上次看到这里")
            .font_size(13.0)
            .foreground(TEXT_SECONDARY)
            .into(),
    )];
    if let Some(t) = break_time {
        label_items.push((
            "time".to_string(),
            kit::text_block(t)
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        ));
    }
    let label = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .grid_column(1)
        .keyed_children(label_items);
    let grid = Grid::new()
        .columns([
            GridLength::Star(1.0),
            GridLength::Auto,
            GridLength::Star(1.0),
        ])
        .vertical_alignment(VerticalAlignment::Center)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((line(), label, line()));
    // 分隔卡点击 → 刷新（Tapped 语义：按下与抬起在同一元素内才算点击，拖动
    // 后抬起不触发）。
    Border::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .on_tapped(move || on_refresh())
        .content(grid)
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
) -> View {
    let duration = fmt_duration(item.duration_secs);
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };

    // 封面（grid 叠放：灰底占位 + 图片 + 时长角标 + 播放浮层）
    // 优先读本地磁盘缓存（首次渲染后由 ensure_cached 落盘），避免重复走网络。
    // `Image::new().source(uri)` 返回 `Result`（URI 校验）；`decode_width` 限制解码
    // 宽度，避免按原始分辨率解码整张封面。
    let cover_uri = crate::core::image_cache::display_uri(&item.cover);
    let cover_image: View = match Image::new().source(cover_uri) {
        Ok(img) => img
            .decode_width(320)
            .stretch(Stretch::UniformToFill)
            .height(cover_height)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
        Err(_) => View::empty(),
    };
    let cover: View = Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            // 灰底占位（PiliPlus placeholder 借鉴）：图片异步解码完成前显示灰底，
            // 避免封面空白闪烁；Image 解码后 UniformToFill 盖满。
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0x1F,
                    g: 0x1F,
                    b: 0x24,
                })
                .height(cover_height)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(View::empty()),
            cover_image,
            // 时长角标（封面右下角，黑色半透明）
            Border::new()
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
                .vertical_alignment(VerticalAlignment::Bottom)
                .content(
                    kit::text_block(duration.as_str())
                        .font_size(11.0)
                        .foreground(white),
                ),
            // 播放浮层（hover 显示：粉色圆环 + 白三角，居中）
            // ⚠️ 用条件渲染而非 opacity 切换——opacity+transition 在虚拟化
            // 滚动时视觉状态不跟着重渲染走（所有卡都显示 hover 态的根因）
            if hovered {
                Border::new()
                    .background(Color {
                        a: 110,
                        r: 0xFB,
                        g: 0x72,
                        b: 0x99,
                    })
                    .border_brush(BILI_PINK())
                    .border_thickness(Thickness::uniform(2.0))
                    .corner_radius(24.0)
                    .width(48.0)
                    .height(48.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .content(
                        kit::text_block("▶")
                            .font_size(16.0)
                            .foreground(white)
                            .horizontal_alignment(HorizontalAlignment::Center)
                            .vertical_alignment(VerticalAlignment::Center),
                    )
            } else {
                View::empty()
            },
        ));
    let cover = Border::new().corner_radius(8.0).content(cover);

    Border::new()
        .corner_radius(8.0)
        .background(CARD_BG)
        // hover 效果只改标题色（border 固定色不做条件切换——reconciler
        // 对同 key 元素的 brush 更新在虚拟化滚动时不可靠）
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        // 卡片点击 → 打开详情（Tapped：按下/抬起同一元素内才算点击）
        .on_tapped(tapped)
        .on_pointer_entered(entered)
        // `on_pointer_exited` 的载荷是 `PointerEventInfo`，而 `CardHandlers` 的第三个
        // 回调按 app.rs 约定收 `Callback<()>`（只关心"离开了"）——派发时由本闭包
        // 丢掉坐标。`entered` 直接透传（载荷类型一致），保持同一份稳定 Callback。
        .on_pointer_exited(move |_info: PointerEventInfo| {
            exited.call(());
        })
        .content(
            // 卡片内边距：新版 StackPanel 没有 `padding`，用一层 Border 承担。
            Border::new().padding(12.0).content(
                StackPanel::new().spacing(CARD_SPACING).children((
                    cover,
                    // 文本区：固定高容器（PiliPlus 等高化，mainAxisExtent 等价）。
                    // 高度 TEXT_AREA_HEIGHT 确定 → 卡片总高 = cover + spacing + 该值，
                    // 与 estimate_card_height 精确一致，虚拟化零误差、缩放中不抖动。
                    // 推荐/分区理由徽标已移除（首页全是推荐，冗余占位——用户要求紧凑）
                    StackPanel::new()
                        .spacing(8.0)
                        .height(TEXT_AREA_HEIGHT)
                        .vertical_alignment(VerticalAlignment::Top)
                        .children((
                            // 播放量
                            kit::caption(format!("{}播放", fmt_count(item.view)))
                                .foreground(TEXT_SECONDARY)
                                .font_size(12.0),
                            // 标题（hover 变粉提示可点；max_lines(2) 截断到 2 行 + 省略号）
                            kit::text_block(item.title.as_str())
                                .font_size(15.0)
                                .font_weight(FontWeight::BOLD)
                                .text_wrapping(TextWrapping::Wrap)
                                .max_lines(2)
                                .text_trimming(TextTrimming::CharacterEllipsis)
                                .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
                            // UP主
                            kit::text_block(item.up_name.as_str())
                                .font_size(13.0)
                                .foreground(TEXT_SECONDARY)
                                .text_wrapping(TextWrapping::Wrap),
                        )),
                )),
            ),
        )
    // 稳定 key（bvid）：滚动时虚拟窗口平移、顶部 spacer 出现/消失会让每列
    // children 整体平移一位，positional 匹配错位 → 所有卡片 cover 被
    // unmount/mount 重新解码 → 封面统一闪烁。bvid key 让 reconciler 走
    // keyed 匹配，卡片 native 控件按 key 复用，只有进出窗口边缘的卡才挂载。
    // （新版 `with_key` 已移除 → 该 key 由 virtual_masonry 的 keyed_children 提供）
}
