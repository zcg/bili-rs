//! 首页：瀑布流（Masonry）网格 + "上次看到这里"分隔卡 + 滚动分页
//!
//! 数据流在 app.rs（hooks 固定序列），本模块为纯渲染函数。
//! 列数由 app.rs 按窗口宽度连续自适应计算传入，封面 16:10 随列宽变化。
//! 刷新（PiliPlus 式）：新推荐整体置顶、旧内容续尾，交界处插"上次看到这里"
//! 分隔卡（点击刷新）——新拼旧、首尾拼接成连续流，滚轮上下滚动浏览。
//! 瀑布效果：每张卡插入当前最矮列，标题行数不同 → 列底参差错落。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use windows_reactor::*;

use crate::model::{FeedItem, fmt_count, fmt_duration};
use crate::ui::kit;
use crate::ui::virtual_grid;

// 品牌色 / 文字 / 卡片色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。

// 卡片事件回调契约（`CardHandlers`）已移到 `crate::ui::card`：它其实是全站契约
// （app.rs 首页缓存 / 我的页 / UP 空间窗口三处共用），不该住在本页面模块里
// ——否则 window 层为了一个类型别名就得依赖某个页面（见 ui/card.rs 的模块说明）。
use crate::ui::card::{CardHandlers, CardHover};
use crate::core::image_cache::display_uri;
use std::iter::repeat_n;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

/// 瀑布流虚拟化：列内卡间距（与 vstack spacing 一致，估算累积高度用）。
const CARD_SPACING: f64 = 12.0;
/// "上次看到这里"分隔卡的估算高度（虚拟化定位旧内容瀑布区顶用）。
const BREAK_MARKER_HEIGHT: f64 = 44.0;
/// 下拉刷新的触发阈值（DIP）：拖动越过它、松手才刷新。
///
/// **松手时才判定**——拖到一半发现不对，往回拖就取消；这正是"不想要误触"时
/// 该有的手感。拖不到阈值松手只是弹回，不刷新。
const FEED_PULL_TRIGGER_PX: f64 = 64.0;
/// 下拉指示器的圆形直径（DIP）。与 `FEED_PULL_TRIGGER_PX` 一起决定指示器在
/// 拖动过程中的位置（见 [`pull_indicator_y`]）。对齐 PiliPlus 的 `kIndicatorSize`。
const PULL_INDICATOR_SIZE: f64 = 49.0;
/// 指示器停靠在内容区顶部下方多远（DIP）：拖动越过阈值时指示器就停在这里。
/// 对齐 PiliPlus 桌面端的 `refreshDisplacement` 默认值（40）。
const PULL_DISPLACEMENT: f64 = 40.0;
/// 拖动位移的最大倍率（相对阈值）：拖过头最多让指示器再往下走 50%，
/// 超出部分不再跟随——对齐 PiliPlus 的 `_kDragSizeFactorLimit`。
const PULL_MAX_FACTOR: f64 = 1.5;
/// 拖动距离上限（DIP）：内容最多被拉下这么多。
const PULL_MAX_DISTANCE: f64 = FEED_PULL_TRIGGER_PX * PULL_MAX_FACTOR;
/// 位置 / 透明度过渡时长（毫秒）：拖动中每次更新都由它插值过去（跟手且不抖），
/// 松手后的吸附与弹回也用它。对齐 PiliPlus 的 `_kIndicatorSnapDuration`。
const PULL_SNAP_MS: u64 = 150;
/// 拖动过程中进度环的满值（PiliPlus 的 `_threeQuarterTween`：0 → 0.75）：
/// 拖到阈值时环正好走满 3/4，一眼能看出"还差多少"。
const PULL_PROGRESS_SPAN: f64 = 0.75;
/// 等高化文本区高度（PiliPlus 借鉴）：封面下播放量/标签/标题(截断2行)/UP名固定区域。
/// 容器固定高 → 卡片高度 = cover_height + spacing + 该值，完全确定，不依赖文本测量，
/// 虚拟化估算精确、缩放中布局稳定。推荐徽标移除后按 播放量+标题2行+UP主+间距 取 104。
const TEXT_AREA_HEIGHT: f64 = 104.0;
/// 虚拟化可见卡数统计（app.rs 每秒打印，验证虚拟窗口大小与缓冲是否过大）。
pub static VIRTUAL_VISIBLE: AtomicUsize = AtomicUsize::new(0);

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
    // 滚动观察锚点：ScrollViewer 的 ElementRef 由 app.rs 持有，并在 `Root::view`
    // 的 `use_effect` 里注册 `observe_scroll_offsets`（本函数是纯渲染函数、无
    // hooks）。观察回调把 `ScrollOffsets`（偏移 + 内容高 + 视口高）投给 `Root`，
    // 由 `Root::update` 同时驱动两件事：更新虚拟窗口 offset（`scroll_offset`）与
    // 触底分页（`vertical + viewport >= extent - 预取边距` 时拉下一页）。
    viewer: &ElementRef<ScrollViewer>,
    // 虚拟化：当前滚动 offset（`Root` 的 state，由滚动观察写入）驱动虚拟窗口，
    // 只挂载该范围内的卡片，其余用占位 spacer 撑高。
    scroll_offset: f64,
    // 视口高度估算（DIP）：虚拟窗口 = [offset - 0.25*viewport, offset + 1.25*viewport]
    // （真源见 [`crate::ui::virtual_grid::visible_bounds`]；此前这里写的是
    // "[offset - viewport, offset + 2*viewport]"——与代码不符，已订正），
    // 只挂载该范围内的卡片，其余用占位 spacer 撑高（缩放/滚动帧率个位数根因）。
    viewport_h: f64,
    // 刷新中（app.rs 触发刷新时置 true，异步完成置 false）：指示器停在停靠位
    // 转圈。下面的下拉手势触发刷新时也走这条状态。
    pull_visible: bool,
    // 鼠标下拉手势的当前拖动距离（DIP）。0 = 没在下拉；刷新期间由 app.rs 钉在
    // `FEED_PULL_TRIGGER_PX`（指示器停靠、内容保持下移）。
    pull_distance: f64,
    // 拖动距离逐帧写回（app 侧 state）。之所以要写回而不是页面内部记一个
    // `Rc<Cell>`：列表要跟着手指下移，而"改 Rc"不会让组件重跑 `view()`。
    on_pull_move: impl Fn(f64) + Clone + 'static,
    // 下拉手势的起点（窗口坐标 y，`None` = 没在下拉）。**必须由 app.rs 持有**：
    // 这个函数每次重渲染都会重建闭包，而拖动中每一次写回距离都会触发重渲染——
    // 起点若在函数内新建，第二个移动事件读到的就是空的 `None`，手势在第一帧
    // 之后就自己断掉（松手也判不出距离，刷新永远不触发）。
    pull_start: &Rc<Cell<Option<f64>>>,
    hover: Option<String>,
    handlers: impl Fn(&str) -> CardHandlers + Clone + 'static,
    // 分区浏览：当前选中的 rid（`None` = 推荐流）+ 切换回调。
    //
    // `on_pick` 收 `Option<u32>` 而不是裸 `u32`：**推荐流本身也是一种"选择"**
    // （对应 `None` 而非某个 rid），所以"点回推荐"和"点某个区"必须能用同一个
    // 回调表达，否则调用点要准备两个回调、还要各自判断何时用哪个。
    current_region: Option<u32>,
    on_pick_region: impl Fn(Option<u32>) + Clone + 'static,
) -> View {

    // ★ 分区浏览 chip 行。
    //
    // 必须在下面那两段"列表为空"的 early-return **之前**画出来：切分区时列表会被
    // 立刻清空 → 走进"正在加载"分支 → 若 chip 行画在后面，用户在加载期间就
    // 看不到自己刚点的那个区还选着，也无法在加载中改主意。那种"点了之后入口整个
    // 消失"的反馈比慢更糟。
    let region_bar = region_chip_row(current_region, on_pick_region);

    // 首屏加载中：请求进行中，或**首屏请求还没发起**。
    // 后半句不能省：组件首帧跑在启动 effect（`feed-first-load` 发 FeedFire）之前，
    // 那一帧 `busy` 还是 false —— 只看 busy 会把开屏第一帧判成"暂时没有内容"。
    if items.is_empty() && error.is_none() && (busy || !requested) {
        return StackPanel::new()
            .spacing(12.0)
            .children((
                region_bar,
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
                        kit::text_block("正在加载…").foreground(kit::text_secondary()),
                    )),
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
                    .foreground(kit::text_secondary())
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
                kit::text_block("稍后再试，或点下方「刷新」按钮").foreground(kit::text_secondary()),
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

    // —— 鼠标下拉刷新（对齐 PiliPlus RefreshIndicator 的手感）——
    //
    // 只有两个量需要 state：`pull_distance`（拖动距离）与 `pull_visible`（刷新中），
    // 内容位移与指示器位置都由它们推出来：
    //
    //   • 拖动中：内容整体**跟着鼠标下移**（位移 = 拖动距离，见下方 `translation`）；
    //     指示器从内容区上边缘滑入，位置与拖动同步增长，环上进度随之走满 3/4；
    //   • 松手：越过 `FEED_PULL_TRIGGER_PX` 才刷新——app 侧把距离钉在阈值上，
    //     指示器停在 `PULL_DISPLACEMENT`、进度环转为转圈；没越过就归零弹回；
    //   • 刷新完成：距离归零，内容与指示器一起过渡回原位（时长见 `PULL_SNAP_MS`）。
    //
    // 无限滚动（触底分页）与这里无关：它由 `viewer` 的滚动观察驱动，判定与发请求
    // 都在 `Root::update` 的 `FeedScroll` 分支里（见 `Root::observe_home_scroll`）。
    //
    // **为什么用 `Border` 承载指针事件**：reactor 里只有 `Border` 有全套指针事件
    // （`Grid` 只有 `on_tapped` 与 `on_pointer_wheel_changed`，见 `BorderEvents`
    // vs `GridEvents`）。全透明背景让整块内容区参与命中测试（空白处不穿透）。
    //
    // **滚轮不参与刷新**（原先的"贴顶向上滚 → 刷新"已删除）：滚轮向上是把内容往
    // 上推，下拉刷新是把内容往下拉——方向正好相反，只想回看顶部就会误触发；加阈值
    // 也只是"变钝"，方向本身仍然别扭。刷新入口只剩四处，都要明确意图：
    // ① 下拉手势（本处，鼠标与触摸走同一套指针事件）；② 右下角浮动刷新球；
    // ③「上次看到这里」分隔卡；④ 列表为空时的空态引导按钮（见本函数开头的
    // `items.is_empty()` 分支）。
    //
    // 手势起点跨渲染存活（见参数 `pull_start` 的说明），这里只借用。
    //
    // **拖动距离一律用 `window_y`（窗口坐标）算，不能用 `y`（元素坐标）**：元素
    // 坐标是相对这个 Border 的，而 Border 自己正被 `translation` 往下推——鼠标每
    // 下移 1px，相对坐标只涨 1px 减去本次已经施加的位移，两下就把跟手性吃掉
    // （反馈回路：位移越大、读数越偏小）。窗口坐标不含元素自身的位移与滚动。
    let pull_start = pull_start.clone();
    // 结束一次下拉（松手 / 手势被打断都走这里）：越过阈值就把距离钉在阈值上并刷新，
    // 否则归零弹回。用 `Rc<dyn Fn>` 让 released 与"松开后兜底"两条路径共用同一份判定。
    let end_pull: Rc<dyn Fn(f64)> = {
        let moved = on_pull_move.clone();
        let refresh = on_refresh.clone();
        Rc::new(move |distance: f64| {
            if distance >= FEED_PULL_TRIGGER_PX {
                moved(FEED_PULL_TRIGGER_PX);
                refresh();
            } else {
                moved(0.0);
            }
        })
    };
    let inner = Border::new()
        .background(Color {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        })
        .on_pointer_pressed({
            let start = pull_start.clone();
            // 起手条件在按下这一帧就定死：只有"列表已在顶部"才算下拉的起点。
            // 不在顶部时向下拖本来也滚不动，把它解释成下拉只会误触发。
            // 刷新中同样不起手：那时指示器钉在停靠位，让内容再跟手下移只会
            // 让两者脱节（松手也会被 `on_refresh` 的忙态判定作废）。
            let at_top = scroll_offset <= 0.5 && !pull_visible;
            move |info: PointerEventInfo| {
                start.set((at_top && info.is_left_button_pressed).then_some(info.window_y));
            }
        })
        .on_pointer_moved({
            let start = pull_start.clone();
            let end = end_pull.clone();
            let moved = on_pull_move.clone();
            move |info: PointerEventInfo| {
                let Some(sy) = start.get() else {
                    return; // 没在下拉：提前返回，别让"每次鼠标移动"都变成一次重渲染
                };
                if !info.is_left_button_pressed {
                    // 兜底路径（不是主路径）：`on_pointer_released` 万一没送达
                    // ——被上层控件吃掉、或系统中途打断——松开后的第一次移动补一次
                    // 结束判定，免得指示器永久停在拖动位置。
                    start.set(None);
                    end((info.window_y - sy).clamp(0.0, PULL_MAX_DISTANCE));
                    return;
                }
                moved((info.window_y - sy).clamp(0.0, PULL_MAX_DISTANCE));
            }
        })
        // 主路径：松手就在这里收尾（越过阈值即刷新，否则弹回）。
        .on_pointer_released({
            let start = pull_start.clone();
            let end = end_pull.clone();
            move |info: PointerEventInfo| {
                let Some(sy) = start.take() else {
                    return;
                };
                end((info.window_y - sy).clamp(0.0, PULL_MAX_DISTANCE));
            }
        })
        // 手势被打断（指针被抢走 / 系统取消）也要收尾，否则列表会停在被拉下的位置。
        // 这两条是中断路径：一律弹回，不触发刷新。
        .on_pointer_capture_lost({
            let start = pull_start.clone();
            let moved = on_pull_move.clone();
            move || {
                if start.take().is_some() {
                    moved(0.0);
                }
            }
        })
        .on_pointer_canceled({
            let start = pull_start.clone();
            let moved = on_pull_move.clone();
            move || {
                if start.take().is_some() {
                    moved(0.0);
                }
            }
        })
        .content(content);
    // 内容位移：刷新期间 app 侧已把距离钉在阈值上，所以直接用它即可。
    let content_shift = pull_distance.clamp(0.0, PULL_MAX_DISTANCE);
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
        // 行 1 = `Star` 行（行 0 是 `Auto` 的错误条行）。**不能是行 0**：
        // `Auto` 行测量时给子元素的高度约束是无限的 → ScrollViewer 认为空间
        // 用不完、不产生滚动范围 → 滚轮与滚动条一起失效（内容也全量布局）。
        .grid_row(1)
        .content(
            Border::new()
                .padding(Thickness::new(16.0, 16.0, 16.0, 16.0))
                // 下拉期间内容整体下移（"拉下来了"的视觉）：用 `translation`
                // （合成器位移）而不是 padding / margin —— 后两者会改变布局尺寸，
                // 每帧拖动都触发一次瀑布流重排，还会扰动静态 spacer 的高度估算
                // （虚拟化的依据）。`translation_transition` 让每次更新都插值过去：
                // 拖动跟手而不抖，松手后的弹回/吸附也由它平滑完成。
                .translation(translation_y(content_shift))
                .translation_transition(Duration::from_millis(PULL_SNAP_MS))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(inner),
        );

    // —— 下拉指示器（PiliPlus 的 RefreshProgressIndicator 形态）——
    //
    // 位置用它的公式：指示器上边缘 y = (SIZE + DISPLACEMENT) × h − SIZE，
    // h = clamp(拖动距离 / 阈值, 0, PULL_MAX_FACTOR)。拖动距离 0 时整个牌面正好
    // 藏在内容区上边缘之外（y = −SIZE），拖到阈值（h = 1）时停在 `PULL_DISPLACEMENT`，
    // 再往下拖最多到 1.5 倍（PiliPlus 的过冲量）。刷新中不跟手：直接钉在停靠位。
    //
    // 全程 `is_hit_test_visible(false)`：指示器浮在内容之上，绝不能挡住底下的
    // 卡片点击，也不能挡住下拉手势本身。
    let pull_factor = (pull_distance / FEED_PULL_TRIGGER_PX).clamp(0.0, PULL_MAX_FACTOR);
    let indicator_y = if pull_visible {
        PULL_DISPLACEMENT
    } else {
        (PULL_INDICATOR_SIZE + PULL_DISPLACEMENT) * pull_factor - PULL_INDICATOR_SIZE
    };
    // 随下拉淡入（到阈值时完全可见）：圆牌不是"啪"地出现，而是跟手下拉浮现。
    let indicator_opacity = if pull_visible {
        1.0
    } else {
        pull_factor.min(1.0)
    };
    let pull_active = pull_visible || pull_distance > 0.0;
    // 圆牌里的进度环：拖动中显示确定进度（0 → 3/4 圈），刷新中转为转圈。
    // 不用时不挂载——`is_indeterminate` 是常驻动画，空转白费 GPU。
    let pull_ring: View = if pull_active {
        ProgressRing::new()
            .is_active(true)
            .is_indeterminate(pull_visible)
            .minimum(0.0)
            .maximum(1.0)
            .value(pull_factor.min(1.0) * PULL_PROGRESS_SPAN)
            .width(25.0)
            .height(25.0)
            .foreground(kit::accent())
            .into()
    } else {
        View::empty()
    };
    let pull_label = if pull_visible {
        "正在刷新…"
    } else if pull_distance >= FEED_PULL_TRIGGER_PX {
        // 越过阈值：明确告诉用户"可以松手了"。这条反馈是"松手才触发"的必要配套
        // ——没有它，用户不知道要拖多远才算数。
        "松手刷新"
    } else {
        "下拉刷新"
    };
    let indicator = Border::new()
        // 半透明深色底：指示器悬浮在卡片封面之上，文字要有稳定可读的底，
        // 同时底下的内容能透出来（不是一块实心板）。
        .background(Color {
            a: 200,
            r: 0x17,
            g: 0x17,
            b: 0x1D,
        })
        .corner_radius(28.5)
        .padding(Thickness::new(4.0, 4.0, 14.0, 4.0))
        .opacity(indicator_opacity)
        .opacity_transition(Duration::from_millis(PULL_SNAP_MS))
        .translation(translation_y(indicator_y))
        .translation_transition(Duration::from_millis(PULL_SNAP_MS))
        // 指示器浮在内容之上：绝不能挡住底下的卡片点击，也不能挡住下拉手势本身。
        .is_hit_test_visible(false)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Top)
        .grid_column(0)
        // 行 1 = 滚动区所在行（行 0 被"已有内容时失败"的错误条占用）：指示器必须
        // 叠在**内容区**顶部，而不是飘到错误条上面去。
        .grid_row(1)
        .content(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(10.0)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    // 圆形牌：指示器本体（圆底 + 进度弧 / 转圈）
                    Border::new()
                        .width(PULL_INDICATOR_SIZE)
                        .height(PULL_INDICATOR_SIZE)
                        .corner_radius(PULL_INDICATOR_SIZE / 2.0)
                        .background(kit::card_bg())
                        .content(pull_ring),
                    kit::text_block(pull_label)
                        .font_size(13.0)
                        .foreground(Color {
                            a: 255,
                            r: 0xE8,
                            g: 0xE8,
                            b: 0xEE,
                        }),
                )),
        );

    // 指示器叠放在滚动区之上（同 grid cell）：内容照常滚动，指示器由
    // `translation` 独立定位，不参与滚动内容的布局。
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
            sv,
            indicator,
        ))
}

/// 瀑布流（Masonry）虚拟化渲染：返回 (虚拟瀑布 Element, 估算总高)。
///
/// 列分配 / 可见窗口 / spacer 生成全部走 [`crate::ui::virtual_grid`]（与直播页
/// 规则网格共用同一套实现，见该模块的说明）；本函数只提供两样页面特有的东西：
/// [`estimate_card_height`] 与卡片 builder。可见窗口 =
/// [`virtual_grid::visible_bounds`]，窗口外上下用占位 spacer 撑到该列估算总高，
/// 可见窗口内卡片真实 vstack 堆叠（无错位）。
/// `handlers` 按 bvid 取稳定卡片回调（app.rs 缓存）；`hover` 是当前 hover 的
/// bvid——比较用 bvid 而非全局索引（索引随刷新/滑窗变化会失效）。
/// 分区浏览 chip 行：「推荐」+ [`crate::api::video::REGIONS`] 里除"全部分区"
/// 以外的各分区，横向可滚动（与 `ui/page/live.rs` 那条横滚胶囊条同款写法）。
///
/// **为什么把 `rid == 0`（全部分区）藏起来**：它和"推荐"是两个不同的东西 ——
/// 推荐是按个人口味排的个性化流，全部分区是按投稿时间排的**全部**内容。给它们
/// 并排两个胶囊会让用户以为"全部分区"是推荐的某种筛选，而它其实是另一个数据源。
/// 但 `rid == 0` 仍然是合法 API 入参（`region_feed(0, ..)` 能用），这里只是
/// **不在 UI 上给这个入口**。
///
/// 选中态完全由 `current` 决定、每拍重新声明（`kit::chip` 的胶囊本体是无状态
/// `Button`，没有"控件自己记住的选中态"可以跟 state 脱节）。
fn region_chip_row(
    current: Option<u32>,
    on_pick: impl Fn(Option<u32>) + Clone + 'static,
) -> View {
    // key 用**分区名**而不是下标：横滚容器里元素会随滚动被回收再用、位置会变，
    // 所以 key 必须是稳定身份。名字的唯一性由 `api::video::region_tests::
    // regions_are_unique` 保证，所以它既唯一又稳定，且出问题时能直接从 key 看出
    // 是哪个区（下标 key 只能让人去数）。
    let mut children: Vec<KeyedView> = Vec::with_capacity(crate::api::video::REGIONS.len());
    children.push(KeyedView::new(
        "feed-recommend",
        kit::chip("推荐", current.is_none(), {
            let cb = on_pick.clone();
            move || cb(None)
        }),
    ));
    for r in crate::api::video::REGIONS.iter().filter(|r| r.rid != 0) {
        let rid = r.rid;
        children.push(KeyedView::new(
            r.name,
            kit::chip(r.name, current == Some(rid), {
                let cb = on_pick.clone();
                move || cb(Some(rid))
            }),
        ));
    }
    ScrollViewer::new()
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Hidden)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        .height(46.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .padding(Thickness::new(16.0, 6.0, 16.0, 6.0))
                .keyed_children(children),
        )
}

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
    let layout =
        virtual_grid::build_layout(cols, CARD_SPACING, items.len(), |i| {
            estimate_card_height(&items[i], cover_height)
        });
    let (top, bottom) = virtual_grid::visible_bounds(offset, viewport_h);
    let mut visible = 0usize;
    let mut col_elems: Vec<(String, View)> = Vec::with_capacity(cols);
    for c in 0..cols {
        // 本列：顶部 spacer + 可见卡片 + 底部 spacer（顺序与高度算法在
        // virtual_grid 里，key 用 bvid——稳定且唯一，见 column_children 的说明）
        let (children, col_visible) =
            virtual_grid::column_children(&layout, c, top, bottom, |i| {
                let item = &items[i];
                let hovered = hover.as_deref() == Some(item.bvid.as_str());
                // 稳定的卡片事件回调（同 bvid 跨渲染复用同一 Rc）：省的是闭包构造与
                // `SetRoutedCallback` 表替换，**不**省本次 reconcile（见 `CardHandlers`）
                let (tapped, entered, exited) = handlers(&item.bvid);
                (
                    item.bvid.clone(),
                    feed_card(item, cover_height, hovered, tapped, entered, exited),
                )
            });
        visible += col_visible;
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
        .columns(repeat_n(GridLength::Star(1.0), cols))
        .column_spacing(16.0)
        .keyed_children(col_elems);
    // 累加（break_at 时 new/old 两段各调用一次，store 会被后段覆盖为 0）
    VIRTUAL_VISIBLE.fetch_add(visible, Ordering::Relaxed);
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
///
/// 整行是一个真 `Button`，不是 `Border + on_tapped`：
///
/// - 旧写法**自身没有背景**，真正的命中区只有里面那两条 1px、`a=120` 的细线和
///   中间几行文字——看上去纯粹是一条装饰分隔线，实际是个"回到最新"的按钮。
///   鼠标移上去没有任何变化、按下去也没有反馈，用户根本猜不出它能点；键盘
///   （Tab / 回车）更是完全到不了。
/// - 现在按钮负责命中与三态反馈：常态是**全透明**底（视觉上仍是原来那条分隔线），
///   悬停与按下各给一层很淡的白色水洗（`a=20 / 32`），整行宽都能点。
/// - 颜色走 `resource_overrides` 覆写模板的 `ButtonBackground*` /
///   `ButtonBorderBrush*`：按钮模板在 PointerOver / Pressed 两个视觉状态下用
///   **动画**改这两个属性（动画优先级高于本地值），直接设 `background` 会在鼠标
///   移入的瞬间被换回模板默认的浅灰与描边。同时把描边也覆写成同一组颜色——
///   按钮默认有 1px 描边，不覆写的话这条分隔线会凭空多出一个方框。
fn break_marker(break_time: Option<String>, on_refresh: impl Fn() + Clone + 'static) -> View {
    // 三态底色走 `kit::card_*` 真源：深色是透明卡 + 一层很淡的白水洗，浅色换成
    // 近白微灰卡 + 一层很淡的黑——写死白水洗的话，浅色主题下悬停/按下毫无反馈。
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
            .foreground(kit::text_secondary())
            .into(),
    )];
    if let Some(t) = break_time {
        label_items.push((
            "time".to_string(),
            kit::text_block(t)
                .font_size(12.0)
                .foreground(kit::text_secondary())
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
    // 点击刷新（回到最新）。`Button::on_click` 的语义比 `on_tapped` 更严：按下后
    // 拖出去再松手被判为取消，不会误触发。
    Button::new()
        .on_click(move || on_refresh())
        .corner_radius(6.0)
        .padding(Thickness::new(8.0, 4.0, 8.0, 4.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        // 内容必须 Stretch：按钮默认 `HorizontalContentAlignment = Center`，居中
        // 会让内部那个三列 Grid 收缩到文字的宽度，两侧的细线就撑不到边了。
        .horizontal_content_alignment(HorizontalAlignment::Stretch)
        .resource_overrides(
            ResourceOverrides::new()
                .set("ButtonBackground", kit::card_bg())
                .set("ButtonBackgroundPointerOver", kit::card_bg_hover())
                .set("ButtonBackgroundPressed", kit::card_bg_pressed())
                .set("ButtonBorderBrush", kit::card_bg())
                .set("ButtonBorderBrushPointerOver", kit::card_bg_hover())
                .set("ButtonBorderBrushPressed", kit::card_bg_pressed()),
        )
        .content(grid)
}

/// 单张视频卡片（点击打开详情；hover 显示播放浮层 + 变粉反馈）。
/// `tapped`/`entered`/`exited` 是 app.rs 按 bvid 缓存的稳定回调：**直接透传**给
/// builder（`Callback` 走 `IntoUnitCallback` / `IntoPayloadCallback` 的原样返回
/// 分支），不要改包闭包——包一层就是 `Callback::new` 的新 `Rc`，白丢
/// `SetRoutedCallback` 表替换那一项省法（见 `CardHandlers`；这不是"跳过 diff"）。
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
    let cover_uri = display_uri(&item.cover);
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
                    .border_brush(kit::accent())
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
        .background(kit::card_bg())
        // hover 反馈与 `ui/card.rs::video_card` 统一：边框转 accent + 卡片
        // 「上浮 + 轻微放大」（后者见 `CardHover::hover_lift`，位移/缩放/时长同源）。
        //
        // ⚠️ **证据强度**（别把下面这段当成实测结论）：
        // 原来的固定色注释给的理由是"reconciler 对同 key 元素的 brush 更新在
        // 虚拟化滚动时不可靠"。改成条件切换的依据目前**只有代码阅读 + 侧证，
        // 尚未经真机滚动验证**：
        //   ① 计划器侧：属性下发是"按 key 匹配 → 按值 diff → 变了才发"
        //      （`core/pump/planner/element.rs::reconcile_node` →
        //      `plan_native_properties`），与元素在列表中的位置无关；虚拟化滚动
        //      只让 children **增删**（key 集合变化）——spacer 高度变化不改变相对
        //      顺序（`core/keyed.rs::diff` 的 Move 按相对顺序算），同 key 元素不会
        //      被重新 mount。这条推理**没有被运行时观测证实**。
        //   ② 侧证：同一张卡片自己的标题色一直是条件切换的（用户反馈的原话正是
        //      "hover 效果只改标题色"），用户没有报告标题色串卡；直播页
        //      `live_card` 也一直是虚拟化 + 条件 brush。
        //   ③ 已知坑（见本函数播放浮层那段注释）：opacity + transition 在虚拟化
        //      滚动时视觉状态不同步，会出现"所有卡都显示 hover 态"。本次**没有**
        //      引入新的 opacity —— 浮层仍走条件渲染；新增的只有 `hover_lift` 的
        //      `translation` / `scale`，而两者的"无 hover"终值分别是 0 位移与 1.0 倍、
        //      与元素默认值一致，所以即便出现同步问题，表现也只能是"该浮起来的没浮"
        //      或"多浮了 4px / 2%"，**不可能**变成"所有卡都显示 hover 态"。
        // 👉 真机验收请重点看：首页滚动时边框是否只亮当前 hover 的那一张。
        .border_brush(if hovered { kit::accent() } else { kit::card_border() })
        .border_thickness(Thickness::uniform(1.0))
        .hover_lift(hovered)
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
                                .foreground(kit::text_secondary())
                                .font_size(12.0),
                            // 标题（hover 变粉提示可点；max_lines(2) 截断到 2 行 + 省略号）
                            kit::text_block(item.title.as_str())
                                .font_size(15.0)
                                .font_weight(FontWeight::BOLD)
                                .text_wrapping(TextWrapping::Wrap)
                                .max_lines(2)
                                .text_trimming(TextTrimming::CharacterEllipsis)
                                .foreground(if hovered { kit::accent() } else { kit::text_primary() }),
                            // UP主
                            kit::text_block(item.up_name.as_str())
                                .font_size(13.0)
                                .foreground(kit::text_secondary())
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
