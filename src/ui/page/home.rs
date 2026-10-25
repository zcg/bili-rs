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
/// 等高化文本区高度（`TEXT_AREA_HEIGHT` 上方那批布局常量的邻居）。
///
/// ⚠️ 这里**不再有 `CHIP_ROW_HEIGHT`**：侧栏的行高原来只被"手管滚动 + 下箭头"
///
/// 那套自算内容高用；换成原生 `ScrollViewer` 之后侧栏高度由布局真实约束决定，
/// 这个估算值失去了唯一用途（留着的后果是"看起来还在起作用、其实没人读"的
/// 死常量，下次改侧栏行高的人会去改它）。
/// chip 之间的横向间距（DIP），与 `CHIP_ROW_HEIGHT` 同批（旧实现是 8.0）。
const CHIP_SPACING: f64 = 8.0;
/// 竖排侧栏的上下内边距（DIP）。侧栏顶部要与内容区顶部对齐、底部留一点呼吸。
const CHIP_V_PADDING: f64 = 4.0;

/// 等高化文本区高度（PiliPlus 借鉴）：封面下播放量/标签/标题(截断2行)/UP名固定区域。
/// 容器固定高 → 卡片高度 = cover_height + spacing + 该值，完全确定，不依赖文本测量，
/// 虚拟化估算精确、缩放中布局稳定。推荐徽标移除后按 播放量+标题2行+UP主+间距 取 104。
const TEXT_AREA_HEIGHT: f64 = 104.0;
// ⚠️ 已删除 `VIRTUAL_VISIBLE`（2026-10-24 性能专项）：
// 它是「可见卡片数」的统计槽，但**从来没有写入方**（全仓只有 app.rs 每秒
// `swap(0)` 读它打日志），于是日志里恒定输出「可见 0」——看着像"一条卡片
// 都没渲染"，实际是采集侧早就废了。留着它有两个真实成本：
//   1. 每秒一次 `format!` + 一次 diag 落盘（`%TEMP%\bili-rs-diag.log`），
//      在首页重渲染已是最贵路径时纯属白烧；
//   2. **误导排查**：看到「可见 0」会去怀疑虚拟化窗口算错，方向直接跑偏。
// 需要真实可见数时，正确做法是让虚拟化布局把窗口内的项数写进返回值，
// 而不是在渲染函数里另开一个没人写的原子槽。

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
    // chip 行的可用宽度（DIP）。首页分区胶囊一行放不下时要靠它算横移范围，
    // 理由见 [`region_chip_viewport`]。
    content_w: f64,
    items: &[FeedItem],
    break_at: Option<usize>,
    break_time: Option<String>,
    error: Option<String>,
    // 忙态 / 首屏请求是否已发起（见上方三态判据说明）
    busy: bool,
    requested: bool,
    load_more: impl Fn() + Clone + 'static,
    on_refresh: impl Fn() + Clone + 'static,
    // ⚠️ 死参数已删（2026-10-24）：这里原是 `&ElementRef<ScrollViewer>`，供
    // `Root::view` 的 `use_effect` 注册 `observe_scroll_offsets`（偏移 + 内容高 +
    // 视口高 → 同时驱动虚拟窗口 offset 与触底分页）。界面库已**移除**该 API 且
    // 无等价替代——本版 `ScrollViewer` 既不支持 `element_ref`，也不暴露任何滚动
    // 事件；`Root::view` 里对应的 effect 也早已删除（见 `app.rs` 里那条
    // "首页滚动观察 —— **已移除**" 的记录）。参数没有任何读取方，留着只会让下
    // 一次迁移误以为它还在生效。**代价记在这里**：滚动位置不可观察 → 虚拟窗口
    // 退化为全量渲染、触底分页失去触发源，待库恢复滚动观察后按原设计接回。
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
    // 分区 tab 下选中 PGC 项（番剧/国创/记录/电影/剧集/综艺）时，**用它当内容区**。
    //
    // `None` = 走瀑布流（推荐 / 热门 / 14 个普通分区）。
    //
    // # 为什么是参数而不是"换掉整个 home_ui"
    //
    // 左侧栏是画在本函数里的（[`home_shell`]）。早期版本让 PGC 项切到独立页面
    // （`Route::Season`），于是"有的点完侧栏还在、有的点完侧栏没了"——用户实测
    // 反馈："点综艺之后左侧那条竖的分区选项就没了……有的不会这样跳，有的是这样
    // 跳的，就很奇怪"。所以现在 21 项**全部就地渲染**：侧栏、错误条、两列布局、
    // 滚动/分页全部照旧，只把右边那格换掉。
    zone_pgc: Option<View>,
    // 分区浏览：当前选中的 rid（`None` = 推荐流）+ 切换回调。
    //
    // `on_pick` 收 `Option<u32>` 而不是裸 `u32`：**推荐流本身也是一种"选择"**
    // （对应 `None` 而非某个 rid），所以"点回推荐"和"点某个区"必须能用同一个
    // 回调表达，否则调用点要准备两个回调、还要各自判断何时用哪个。
    current_region: Option<u32>,
    on_pick_region: impl Fn(Option<u32>) + Clone + 'static,
) -> View {

    // ★ 分区浏览 chip 行（竖排左侧栏）。
    //
    // **只在「分区」tab 出现**（判据：`current_region.is_some()`）——推荐 / 热门
    // 两个 tab 里根本没有分区浏览这回事，画一条常驻侧栏既占掉一大块横向空间，
    // 又让用户以为"推荐也是按分区筛的"。
    //
    // 判据用 `feed_region.is_some()` 而不是单独传一个 `show_regions` 标志：
    // `app.rs` 的 `SetHomeTab` 在切到「分区」时保证它非空（没选过就给默认分区），
    // 切到另外两个 tab 时保证它为空。两者恒等，多一个布尔就多一处能不同步的地方。
    //
    // 必须在下面那两段"列表为空"的 early-return **之前**画出来：切分区时列表会被
    // 立刻清空 → 走进"正在加载"分支 → 若 chip 行画在后面，用户在加载期间就
    // 看不到自己刚点的那个区还选着，也无法在加载中改主意。那种"点了之后入口整个
    // 消失"的反馈比慢更糟。
    let region_bar = if current_region.is_some() {
        region_chip_row(current_region, on_pick_region, content_w)
    } else {
        StackPanel::new().into()
    };

    // ★ PGC 项的就地渲染。
    //
    // 必须在**所有** early-return（加载中 / 首屏失败 / 空态）**之前**返回：
    // 否则选中的 PGC 项在加载期间会走进瀑布流那三条分支（拿 `items`（空）判成
    // "正在加载"），右侧闪一下普通分区的转圈，侧栏高亮与内容对不上——正是用户
    // 说的"很奇怪"那种错位。
    if let Some(body) = zone_pgc {
        return home_shell(region_bar, StackPanel::new().into(), body);
    }

    // 首屏加载中：请求进行中，或**首屏请求还没发起**。
    // 后半句不能省：组件首帧跑在启动 effect（`feed-first-load` 发 FeedFire）之前，
    // 那一帧 `busy` 还是 false —— 只看 busy 会把开屏第一帧判成"暂时没有内容"。
    if items.is_empty() && error.is_none() && (busy || !requested) {
        return home_shell(
            region_bar,
            StackPanel::new().into(),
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
                )).into(),
        );
    }

    // 首屏失败
    if items.is_empty() && let Some(err) = &error {
        return home_shell(
            region_bar,
            StackPanel::new().into(),
            StackPanel::new()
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
                )).into(),
        );
    }

    // 请求已结束（不忙 = 有结果了）、没有任何错误、却一条内容都没有：中性引导。
    // 旧实现把这一档并进了上面的"加载中"分支（`items.is_empty() && error.is_none()`
    // 全归加载中）→ 接口返回空表、或后台任务**被拒绝**（`spawn_background_with_rejection`
    // 只投完成消息、根本不填 error）时，页面永远转圈：用户分不清"卡住了"还是
    // "真没有内容"。这里显式区分：中性文案 + 刷新入口（复用本页 `on_refresh`，
    // 不新造通道；它还会带出顶部"正在刷新…"浮窗作为点击反馈）。
    if items.is_empty() {
        return home_shell(
            region_bar,
            StackPanel::new().into(),
            StackPanel::new()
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
                )).into(),
        );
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
                Some(move || load_more())
            },
        ),
        None => StackPanel::new().into(),
    };

    // 瀑布流（Masonry）虚拟化：新内容置顶 + 时间轴分隔标记 + 旧内容续尾。
    // 卡片构建量由 `ItemsRepeater` 按视口裁剪（每列一个单列虚拟列表）。
    //
    // **列表所有权**：`virtual_masonry` 要求 `Rc<Vec<FeedItem>>`（闭包是 'static，
    // 必须共同拥有数据）。整表只在这里 `Rc::clone` 一次，不再每帧深拷贝——见该
    // 函数的说明。切分（break 标记）时只对**两段**各做一次 `to_vec()`：这是刷新后
    // 才有的一条路径（break_at 只在"刷新新置顶"时出现），且两段合计仍是 N 项，
    // 不改变量级；没有 break 标记时（常态）直接复用同一个 `Rc`，零拷贝。
    let items_rc: Rc<Vec<FeedItem>> = Rc::new(items.to_vec());
    let content: View = match break_at.filter(|b| *b < items.len()) {
        Some(b) => {
            let new_rc: Rc<Vec<FeedItem>> = Rc::new(items[..b].to_vec());
            let old_rc: Rc<Vec<FeedItem>> = Rc::new(items[b..].to_vec());
            // 新内容瀑布（区顶 = 滚动内容顶部）
            let (new_el, new_total) = virtual_masonry(
                cols,
                cover_height,
                new_rc,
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
                old_rc,
                handlers.clone(),
                hover.clone(),
                scroll_offset - old_top,
                viewport_h,
            );
            StackPanel::new()
                .spacing(CARD_SPACING)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((new_el, break_el, old_el)).into()
        }
        None => virtual_masonry(
            cols,
            cover_height,
            items_rc,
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
            // ⚠️ 新版 `ScrollViewer` 不支持 `element_ref`（滚动观察已移除）。
        // ScrollViewer 自身没有 padding，内边距由内层 Border 承担（视觉与滚动条
        // 位置一致）。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .grid_column(0)
        // 行 0 = `home_shell` 给滚动区留的唯一 `Star` 行（前两行分别是 chip 行与
        // 错误条，都由外壳的 `Auto` 行承担）。**不能挪到 `Auto` 行里**：
        // `Auto` 行测量时给子元素的高度约束是无限的 → ScrollViewer 认为空间
        // 用不完、不产生滚动范围 → 滚轮与滚动条一起失效（内容也全量布局）。
        .grid_row(0)
        .content(
            Border::new()
                .padding(Thickness::new(16.0, 16.0, 16.0, 16.0))
                // 下拉期间内容整体下移（"拉下来了"的视觉）：用 `translation`
                // （合成器位移）而不是 padding / margin —— 后两者会改变布局尺寸，
                // 每帧拖动都触发一次瀑布流重排，还会扰动静态 spacer 的高度估算
                // （虚拟化的依据）。`translation_transition` 让每次更新都插值过去：
                // 拖动跟手而不抖，松手后的弹回/吸附也由它平滑完成。
                // ⚠️ 迁移（2026-10-24）：`translation` 回到 `(x, y)` 两参形态。
                .translation(0.0, content_shift)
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
            // ⚠️ 新版 `ProgressRing` 没有 `foreground`（颜色不可定制）
            .into()
    } else {
        StackPanel::new().into()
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
        .translation(0.0, indicator_y)
        .translation_transition(Duration::from_millis(PULL_SNAP_MS))
        // 指示器浮在内容之上：绝不能挡住底下的卡片点击，也不能挡住下拉手势本身。
        .is_hit_test_visible(false)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Top)
        .grid_column(0)
        // 与 `sv` 同 grid cell（同 row、同 col）：指示器叠在内容区**顶部**，
        // 而不是飘到 chip 行或错误条上面去。
        .grid_row(0)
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

    // 滚动区 + 指示器叠在同一个 cell 上：内容照常滚动，指示器由 `translation`
    // 独立定位，不参与滚动内容的布局。外壳把 chip 行与错误条放在上面两行
    // （见 `home_shell`）。
    // 显式定位（不靠自动排列，见 pgc_rank.rs 里那段"Grid 子元素必须显式定位"的说明）：
    // 滚动区与下拉指示器**叠在同一个 (0,0) 格子**里——指示器浮在内容之上，
    // 若被自动排列推到 (0,1) 就会在右边凭空多出一列、内容被挤窄。
    //
    // `View` 挂不了网格位置（builder 已被 `content()` 消费）→ 包一层 `Border`
    // 承载行列号，与 [`home_shell`] 的 `slot` 同一做法。
    let slot = |row: i32, col: i32, view: View| {
        Border::new()
            .grid_row(row)
            .grid_column(col)
            .content(view)
    };
    let scroll_area: View = Grid::new()
        .columns([GridLength::Star(1.0)])
        .rows([GridLength::Star(1.0)])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .children((slot(0, 0, sv.into()), slot(0, 0, indicator.into()))).into();

    home_shell(region_bar, error_bar, scroll_area)
}

/// 首页外壳：顶梁（分区 chip 行 + 错误条）在上，可滚动内容区在下。
///
/// **为什么把 chip 行提到这个统一外壳里，而不是让每个分支各画一次**：它上面
/// 有一段注释宣称"必须在 early-return 之前画出来"（切分区时列表会立刻清空 →
/// 走进加载分支 → 入口整个消失），但旧实现只把它画进了**"列表为空且正在加载"那
/// 一个分支**。于是首屏加载时它会出现，内容一到、下一次渲染走"有内容"分支，
/// 那条 chip 行整条消失 —— 首页只剩卡片，分区浏览的常驻入口不再存在；而切分区
/// 又会清空列表 → 又回到加载分支 → 入口忽隐忽现。这就是历史上"分区胶囊只出现
/// 一瞬间就被卡片盖掉"的成因。
///
/// 集中到外壳之后：**任何分支（加载中 / 首屏失败 / 空态 / 有内容）拿到的顶梁都
/// 一模一样**，分支只管自己的中部内容，不再有"谁忘了画"的可能。
///
/// 行高分工（也是本函数存在的另一半理由）：
/// - 外层只有**一行** `Star`：分区侧栏与内容区并排，各占满高。
/// - 内容列内部两行：行 0 `Auto` = "已有内容时失败"的错误条（只在失败时有高度，
///   其余时候是 `StackPanel::new().into()`、整行高度为 0）；行 1 `Star` = 可滚动列表。
///   **ScrollViewer 必须在 `Star` 行**：放 `Auto` 行时测量会给它无限高约束，
///   滚动范围直接消失（滚轮与滚动条一起失效）。
///
/// 首页外壳：**左侧分区栏 + 右侧内容区**（对齐 PiliNara 的分区页布局）。
///
/// # 布局
///
/// ```text
/// ┌────────┬──────────────────────────┐
/// │        │ 错误条（Auto，仅失败时）  │
/// │ 分区   ├──────────────────────────┤
/// │ 侧栏   │                          │
/// │（Auto  │  可滚动内容区（Star）    │
/// │  列）  │                          │
/// │  ↓     │                          │
/// └────────┴──────────────────────────┘
/// ```
///
/// ⚠️ 分区栏**不在页面顶部**、也**不与内容上下叠**。旧版是「两行两列」：侧栏占
/// 上面那个 `Auto` 行，内容在下面那行，于是内容上方出现与侧栏等高的空白
/// （实测约 640 DIP），列表能滚的高度被吃掉大半。
///
/// 列 0 = 分区侧栏（`Auto`，宽度由 chip 内容决定）、列 1 = 内容区（`Star`）。
/// 行 0 = 错误条（`Auto`）、行 1 = 内容区（`Star`）。
///
/// **为什么侧栏在左而不是顶栏**：14 个分区 + 推荐横排放不下（见
/// [`region_chip_row`] 的注释），PiliNara 也是竖排左侧，且竖排更容易扫视。
///
/// **为什么错误条在列 1 而不是全宽**：分页失败时用户正停在列表底部，
/// 插在内容顶部他根本看不到——它在**内容区上方**，紧贴列表。
///
/// **ScrollViewer 必须在 `Star` 行**：放 `Auto` 行时测量会给它无限高约束，
/// 滚动范围直接消失（滚轮与滚动条一起失效）。
fn home_shell(region_bar: View, error_bar: View, body: View) -> View {
    // `View` 挂不了网格位置（builder 已被 `content()` 消费）→ 包一层 Border 承载
    // 行列号（与 live.rs 的 tab 栏 / 列表写法一致）。
    //
    // ⚠️ **单行两列**，不是「两行两列」。旧版把分区侧栏放 (0,0)、错误条 (0,1)、
    // 内容 (1,1)，于是侧栏那一行是 `Auto`——**高度按 14 个 chip 的内容算**，
    // 而内容区在它下面那一行，于是整个瀑布流被顶到侧栏底部以下：侧栏有多高，
    // 内容上方就有多高的空白（实测约 640 DIP），内容能滚的高度只剩一小条。
    // 现在侧栏与内容**并排、各占满高**，侧栏宽度仍由内容定（`Auto` 列）。
    let slot = |row: i32, col: i32, view: View| {
        Border::new()
            .grid_row(row)
            .grid_column(col)
            .content(view)
    };
    Grid::new()
        .columns([GridLength::Auto, GridLength::Star(1.0)])
        .rows([GridLength::Star(1.0)])
        .column_spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .children((
            // 分区侧栏：宽 Auto 由内容定；高 Star 与内容区一样占满。
            slot(0, 0, region_bar),
            // 内容列：错误条在上、列表在下（错误条嵌在内容列里而不是单独占一行，
            // 见上方那段"为什么单行"的说明）。
            slot(
                0,
                1,
                Grid::new()
                    .columns([GridLength::Star(1.0)])
                    .rows([GridLength::Auto, GridLength::Star(1.0)])
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Stretch)
                    .children((
                        Border::new().grid_row(0).grid_column(0).content(error_bar),
                        Border::new().grid_row(1).grid_column(0).content(body),
                    )).into(),
            ),
        )).into()
}

/// 侧栏一项：**要么**是普通分区（按 `rid` 取 `ranking/v2`），**要么**是 PGC 榜
/// （按 `season_type` 取 `pgc/web/rank/list`）。
///
/// 为什么合成一个类型而不是两张表拼起来："侧栏里第 N 项是什么"只能有一个真源，
/// 否则每一项的当前值判定要写两遍（`rid` 一次、`season_type` 一次），加一种榜
/// 就再多一处漏。
#[derive(Debug, Clone, Copy)]
pub struct RankTab {
    pub name: &'static str,
    /// 普通分区：`ranking/v2` 的 `rid`。
    pub rid: Option<u32>,
    /// PGC 榜：`pgc/web/rank/list` 的 `season_type`。
    pub season_type: Option<i32>,
}

impl RankTab {
    /// keyed 集合的稳定身份。两类号加不同前缀：它们的数字空间有重叠的可能
    /// （`rid` 是 1001~1024，`season_type` 是 1~7，现在不撞，但前缀让"以后
    /// 号表变了"不会突然变成 key 冲突）。
    fn key(self) -> String {
        match (self.rid, self.season_type) {
            (Some(rid), _) => format!("zone-{rid}"),
            (None, Some(st)) => format!("season-{st}"),
            // 构造上不可能（见 `RANK_TABS` 的每项都恰好一个字段有值），
            // 但不能 panic：兜一个不会与任何真 key 相撞的名字。
            (None, None) => "zone-invalid".to_string(),
        }
    }
}

/// 侧栏的完整内容表：**与 PiliNara 的 `RankType.values` 逐项对齐**（21 项，
/// 顺序也一致）。用户截图为证（PiliNara 侧栏：全站/番剧/国创/动画/音乐/舞蹈/
/// 游戏/知识/科技/运动/汽车/美食/动物/鬼畜/时尚/娱乐/影视/记录/电影/剧集/综艺）。
///
/// ⚠️ 这是**唯一的真源**：侧栏项、顶栏「分区」下的内容路由，都读这张表。
/// 别再在别处硬编一份分区名列表——早前那个只有 14 项的版本就是这么漏掉
/// PGC 那 6 项（番剧/国创/记录/电影/剧集/综艺）的，用户一眼就看出来了。
///
/// # 两类项的去处（**完全不同的两条路**）
///
/// - **`rid` 那 15 项（含「全站」`rid=0`）** → `/x/web-interface/ranking/v2`，
///   在首页那套瀑布流里就地换数据源（`feed_region`）。实测 14 个分区各 100 条、
///   `rid=0` 也是 100 条。
/// - **`season_type` 那 6 项** → 切到**独立页面** `Route::Season(st)`，用
///   `/pgc/season/index/result` 拉全库（能翻页）。点击值用 `PGC_TAB_RID_BASE`
///   编码进 `rid` 这条线，`app.rs` 的 `SetRegion` 负责拦下并转成路由。
///
/// `season_type` 的实测全库量（`pagesize=20` 时 `total`）：
/// `1` 番剧 4274 / `4` 国创 3218 / `3` 记录 3812 / `5` 剧集 2062 / `7` 综艺 579。
/// **影视**走的是另一条参数（`index_type=102`，见下），不受 `season_type` 影响。
///
/// # ⚠️ 影视（`2`）为什么特殊
///
/// 实测 `index_type=102` 会**忽略** `season_type`、直接返回影视库（12660 部）。
/// 这正是 PiliNara 的做法（`indexType = tabType == cinema ? 102 : null`），
/// 也是"番剧页与影视页内容不同"的关键——早期版本两边都用 `/pgc/web/rank/list`
/// 的 `season_type` 区分，而那个接口的 `2` 是"电影榜"（只有 48 条），
/// 用户实测反馈"比他少很多而且也对不上号，像是我们在乱造的"。
pub const RANK_TABS: &[RankTab] = &[
    RankTab {
        name: "全站",
        rid: Some(0),
        season_type: None,
    },
    RankTab {
        name: "番剧",
        rid: None,
        season_type: Some(1),
    },
    RankTab {
        name: "国创",
        rid: None,
        season_type: Some(4),
    },
    RankTab {
        name: "动画",
        rid: Some(1005),
        season_type: None,
    },
    RankTab {
        name: "音乐",
        rid: Some(1003),
        season_type: None,
    },
    RankTab {
        name: "舞蹈",
        rid: Some(1004),
        season_type: None,
    },
    RankTab {
        name: "游戏",
        rid: Some(1008),
        season_type: None,
    },
    RankTab {
        name: "知识",
        rid: Some(1010),
        season_type: None,
    },
    RankTab {
        name: "科技",
        rid: Some(1012),
        season_type: None,
    },
    RankTab {
        name: "运动",
        rid: Some(1018),
        season_type: None,
    },
    RankTab {
        name: "汽车",
        rid: Some(1013),
        season_type: None,
    },
    RankTab {
        name: "美食",
        rid: Some(1020),
        season_type: None,
    },
    RankTab {
        name: "动物",
        rid: Some(1024),
        season_type: None,
    },
    RankTab {
        name: "鬼畜",
        rid: Some(1007),
        season_type: None,
    },
    RankTab {
        name: "时尚",
        rid: Some(1014),
        season_type: None,
    },
    RankTab {
        name: "娱乐",
        rid: Some(1002),
        season_type: None,
    },
    RankTab {
        name: "影视",
        rid: Some(1001),
        season_type: None,
    },
    RankTab {
        name: "记录",
        rid: None,
        season_type: Some(3),
    },
    RankTab {
        name: "电影",
        rid: None,
        season_type: Some(2),
    },
    RankTab {
        name: "剧集",
        rid: None,
        season_type: Some(5),
    },
    RankTab {
        name: "综艺",
        rid: None,
        season_type: Some(7),
    },
];

/// 分区侧栏：**竖排**左侧栏（对齐 PiliNara 的分区页，见用户截图）。
///
/// # 为什么从横排 chip 改成竖排侧栏
///
/// 2026-10-07 之前这里是**顶部横排 chip**（推荐 + 24 个分区）。三个问题叠在
/// 一起，且第一个是硬的：
///
/// 1. **一行放不下**：21 项在 1920 窗口扣掉导航后的可用宽里必然溢出 → 要么
///    滚动（看不出能滚、滚轮/箭头都得自己实现），要么两行（吃掉垂直空间）。
///    竖排在侧栏里纵向排下毫无压力。
/// 2. **数据源已失效**：横排那版用的 `newlist?rid=` 实测不能按分区取内容
///    （`rid` 被忽略、`page.count` 恒 0）。现在改用 `ranking/v2` + PGC 榜，
///    号表见 [`RANK_TABS`]。
/// 3. **PiliNara 就是这么做的**，竖排 + 分区名直接可读，比横向胶囊更容易扫视。
///
/// # 为什么不再有「推荐」项
///
/// 「推荐」（个性化推荐流）只存在于顶栏那排 tab。早期版本在这里放了一个
/// 「推荐」而且点它切回推荐流，留下一条半截状态：列表已是推荐流、侧栏却还挂着
/// 且没有任何项高亮。用户实测反馈："在分区里点『推荐』之后，左侧的推荐栏就没了…
/// 点击的话直接跳到上面的『推荐』tab 不就得了吗？和直播是一个样子的。"
///
/// # 选中态
///
/// 完全由 `current`（`app.rs` 的 `feed_region`）决定、每拍重新声明
/// （`kit::chip` 是无状态 `Button`，没有"控件自己记住的选中态"可以跟 state 脱节）。
///
/// **21 项全都能高亮**：2026-10-07 之前 PGC 那 6 项（番剧/国创/记录/电影/剧集/
/// 综艺）点下去是切独立页面，于是"有的点完侧栏还在、有的点完侧栏没了"——用户
/// 实测反馈："我在这些分区里随便点了一个『综艺』，点完之后就直接跳到了综艺的
/// 完整页面，但是左侧那条竖的分区选项就没了。而且我尝试了其他分区，发现有的
/// 不会这样跳，有的是这样跳的，就很奇怪。"现在全部**就地渲染**（见
/// `home_ok` 里 `zone_pgc_type` 那条分支），侧栏永远在。
fn region_chip_row(
    current: Option<u32>,
    on_pick: impl Fn(Option<u32>) + Clone + 'static,
    // 侧栏可用宽（DIP）。竖排不需要它（高由项数决定），保留签名是为了让调用点
    // 不必按"横/竖排"分两套调用形状。
    #[allow(unused_variables)] content_w: f64,
) -> View {
    let mut children: Vec<KeyedView> = Vec::with_capacity(RANK_TABS.len());
    for t in RANK_TABS.iter() {
        // 选中判定对两类项**同一套**：比的就是 `feed_region` 那个编码值。
        // 普通分区比 `rid`，PGC 项比 `PGC_TAB_RID_BASE + season_type`。
        let rid_for_click = match (t.rid, t.season_type) {
            (Some(rid), _) => rid,
            (None, Some(st)) => PGC_TAB_RID_BASE + st as u32,
            // 构造上不可能（每项恰好一个号），兜 0（=全站）而不是 panic。
            (None, None) => 0,
        };
        let sel = current == Some(rid_for_click);
        children.push(KeyedView::new(
            t.key(),
            kit::chip(t.name, sel, {
                let cb = on_pick.clone();
                move || cb(Some(rid_for_click))
            }),
        ));
    }
    region_chip_viewport(children)
}

/// 侧栏里 PGC 项（番剧/国创/记录/电影/剧集/综艺）点击时，把 `season_type` 编码
/// 成 rid 用的基址。
///
/// # 为什么要编码
///
/// 侧栏的点击回调只有一条线：`Fn(Option<u32>)`（`rid`）。加第二条线
/// （`Fn(Option<i32>)` 收 `season_type`）意味着 `home_ui` → `app.rs` 的
/// `SetRegion` 消息签名、`feed_region` 的类型（`Option<u32>`）全都要再分叉出一
/// 份。
///
/// 编码法让"点了侧栏哪一项"这件事仍然只有一条线，`app.rs` 收到后按
/// [`zone_pgc_type`] 判定是哪种。
pub const PGC_TAB_RID_BASE: u32 = 100_000;

/// 把 `feed_region` 解回 PGC 的 `season_type`（不是 PGC 项则 `None`）。
///
/// **这是解码的唯一入口**——`app.rs` 里所有"这个 region 是不是 PGC 项"的判断
/// 都必须走它，别在别处写 `>= PGC_TAB_RID_BASE`：那样一旦编码规则变了
/// （比如换个基址），就会有一处漏改，而漏改的表现是"拿一个假 rid 去调
/// `ranking/v2`"（返回空列表，看不出原因）。
pub fn zone_pgc_type(region: Option<u32>) -> Option<i32> {
    region
        .filter(|r| *r >= PGC_TAB_RID_BASE)
        .map(|r| (r - PGC_TAB_RID_BASE) as i32)
}

/// 分区侧栏的滚动容器：**原生 `ScrollViewer`（竖滚）**。
///
/// # 为什么换掉自己那套「平移 + 下箭头」
///
/// 2026-10-07 之前的实现是：一个 `Border` 裁剪 + `translation_y(-offset)` 平移
/// 里面的 StackPanel，偏移由滚轮事件手算，底部再挂一个「›」按钮往下滚一屏。
/// 换掉它有三个理由，前两个是硬伤：
///
/// 1. **偏移存在 `Rc<Cell>` 里，跨渲染存活全靠"没被重建"**。而它是每次
///    `home_ui` 调用时新建的（`offset` 那个局部量）—— 只要那次重渲染不是因为
///    滚轮本身触发（切 tab、hover、FPS 每秒那一拍…），偏移就被悄悄复位成 0。
///    用户看到的是"侧栏滚下去了，过一会儿自己弹回顶上"。
/// 2. **那套东西要自己实现滚动条、滚轮步长、边界钳位、惯性**，每一样都得跟
///    真实布局对齐（`viewport_h()` 是个 **写死的 900.0** 估值，不是实测）。
///    于是"装得下时不该能滚"这条只能靠估算维持，窗口一变就不对。
/// 3. **原生 `ScrollViewer` 自带这一切**：滚轮、滚动条、触控惯性、边界回弹，
///    而且**高度由布局真实约束**（放在 `Star` 行里就有确定高），不需要任何
///    估算。用户反馈的那个「›」按钮（"红框圈出来的那个控件，现在就可以不要了，
///    感觉没什么太大意义"）也随之删掉——原生滚动条比它表达力强。
///
/// ⚠️ 用户早前反馈过"首页那行横向滚动没达到效果（鼠标横滚 / 方向键都有问题）"，
/// 那是**手管偏移的横滚**，与这里的**原生竖向** `ScrollViewer` 不是一回事：
/// 竖滚是 `ScrollViewer` 最成熟的路径（滚轮默认就是竖向），不是 Shift+滚轮
/// 那种边缘用法。项目里直播页与首页列表用的也正是这个。
fn region_chip_viewport(children: Vec<KeyedView>) -> View {
    ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        // 横滚彻底禁用：内容宽度就是侧栏宽度，横向没有可滚的东西；不禁用的话
        // ScrollViewer 会给内容无限宽约束，`kit::chip` 的胶囊会被拉成整条宽。
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(CHIP_SPACING)
                .margin(Thickness::new(6.0, CHIP_V_PADDING, 6.0, CHIP_V_PADDING))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(children),
        ).into()
}

/// 瀑布流（Masonry）虚拟化渲染：返回 (虚拟瀑布 Element, 估算总高)。
///
/// 列分配 / 可见窗口 / spacer 生成全部走 [`crate::ui::virtual_grid`]（与直播页
/// 规则网格共用同一套实现，见该模块的说明）；本函数只提供两样页面特有的东西：
/// [`estimate_card_height`] 与卡片 builder。
/// `handlers` 按 bvid 取稳定卡片回调（app.rs 缓存）；`hover` 是当前 hover 的
/// bvid——比较用 bvid 而非全局索引（索引随刷新/滑窗变化会失效）。
///
/// ## 为什么收 `Rc<Vec<FeedItem>>` 而不是 `&[FeedItem]`
///
/// `VirtualSource` 的 `key_of` / `view_of` 是 `'static` 闭包（库会把它们存起来，
/// 之后**在任意时刻**为某个下标回调），所以列表必须被闭包**共同拥有**。
/// 以前的做法是 `Rc::new(items.to_vec())` —— 每次渲染把整表**深拷贝**一遍：
/// `FeedItem` 含 5 个 `String`（bvid/title/cover/up_name/reason），192 项就是
/// 每帧约 960 次堆分配 + 全量字节拷贝，而这些数据在两次渲染之间**一个字节都没变**
///（变的是列表本身，那时它已经被换掉了）。
///
/// 现在由调用方持有 `Rc`（`app.rs` 侧与 `Vec` 同步维护），这里只 `clone` 一次
/// `Rc`（引用计数 +1）。语义完全不变，只是把"拷贝数据"降级为"拷贝指针"。
fn virtual_masonry<F>(
    cols: usize,
    cover_height: f64,
    items: Rc<Vec<FeedItem>>,
    handlers: F,
    hover: Option<String>,
    // ⚠️ B 方案（`ItemsRepeater`）后**不再需要**：可见窗口由库按视口自行决定，
    // 宿主不自算。保留形参只是为了避免同时改两处调用点与 break 分段的算法；
    // 名字前加下划线标明"这里不再读它"，不要误以为还是老的自算窗口。
    _offset: f64,
    _viewport_h: f64,
) -> (View, f64)
where
    F: Fn(&str) -> CardHandlers + Clone + 'static,
{
    if items.is_empty() {
        return (StackPanel::new().into(), 0.0);
    }
    // **B 方案：交给库做真正的虚拟化**（每列一个 `ItemsRepeater`）。
    //
    // 原来是"宿主自算可见窗口 + 上下 spacer 撑高"，依赖 `observe_scroll_offsets`
    // 报滚动位置 —— 那个 API 已被界面库移除且无替代，窗口退化成"覆盖全部内容"，
    // 等于全量渲染（长列表的内存与布局成本都上去了）。
    //
    // 现在可见窗口由库按视口决定：宿主不再需要滚动位置、也不再需要 spacer。
    // 列划分（`build_layout`）、卡片高度估算、卡间距、列宽 STAR 全部沿用原样，
    // **外观与交互不变**。统一实现在 `virtual_grid::repeater_masonry`。
    let items_rc = items;
    let handlers_rc = Rc::new(handlers);
    let hover_rc = Rc::new(hover);
    let count = items_rc.len();
    let est_items = Rc::clone(&items_rc);
    let key_items = Rc::clone(&items_rc);
    virtual_grid::repeater_masonry(
        cols,
        CARD_SPACING,
        count,
        move |i| estimate_card_height(&est_items[i], cover_height),
        move |i| key_items[i].bvid.clone(),
        move |i| {
            let item = &items_rc[i];
            let hovered = hover_rc.as_deref() == Some(item.bvid.as_str());
            // 稳定的卡片事件回调（同 bvid 跨渲染复用同一 Rc）：省的是闭包构造与
            // `SetRoutedCallback` 表替换（见 `CardHandlers`）
            let (tapped, entered, exited) = handlers_rc(&item.bvid);
            feed_card(item, cover_height, hovered, tapped, entered, exited)
        },
    )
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
            .content(StackPanel::new())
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
        .keyed_children(kit::keyed(label_items));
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
        .on_click(on_refresh)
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
        .content(grid).into()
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
    // 时长角标用**预格式化**字符串（`FeedItem::duration_text`，数据加载时算一次）。
    // 旧实现在这里 `fmt_duration(item.duration_secs)`，每张可见卡每次重渲染一次
    // `String` 分配，而值从不变化。
    let duration = item.duration_text.as_str();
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
        Err(_) => StackPanel::new().into(),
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
                .content(StackPanel::new()),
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
                    kit::text_block(duration)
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
                    .into()
            } else {
                // 两个分支都写 `.into()` 会让目标类型无从推断（E0283）→ 明确一侧。
                View::from(StackPanel::new())
            },
        )).into();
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
                            // 播放量（**预格式化**：`FeedItem::view_text` 在数据加载
                            // 时算好，渲染路径只借用 `&str`。旧实现在这里
                            // `format!("{}播放", fmt_count(item.view))`，一屏 40 张可见卡
                            // 每次重渲染就是 40 次 `String` 分配，而值从不变化）。
                            kit::caption(item.view_text.as_str())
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
        ).into()
    // 稳定 key（bvid）：滚动时虚拟窗口平移、顶部 spacer 出现/消失会让每列
    // children 整体平移一位，positional 匹配错位 → 所有卡片 cover 被
    // unmount/mount 重新解码 → 封面统一闪烁。bvid key 让 reconciler 走
    // keyed 匹配，卡片 native 控件按 key 复用，只有进出窗口边缘的卡才挂载。
    // （新版 `with_key` 已移除 → 该 key 由 virtual_masonry 的 keyed_children 提供）
}

#[cfg(test)]
mod sidebar_tests {
    use super::*;

    /// 侧栏项数 = PiliNara 的 `RankType.values` 项数（21）。
    ///
    /// 这条锁的是"抄全了"这件事：只做 14 个普通分区的话，用户一眼就能看出少了
    /// 番剧/国创/记录/电影/剧集/综艺这 6 项（他实测反馈过）。
    #[test]
    fn sidebar_has_every_tab_pilina_has() {
        assert_eq!(RANK_TABS.len(), 21, "PiliNara 的 RankType 有 21 项");
        assert_eq!(RANK_TABS[0].name, "全站", "第一项必须是全站（用户截图）");
    }

    /// 每项**恰好**有一个号：要么 `rid`、要么 `season_type`。
    ///
    /// 两个都有 → 点击语义有歧义（走哪条端点？）；两个都没有 → 点了没反应。
    /// 这是表本身的硬约束，不是风格问题。
    #[test]
    fn every_tab_has_exactly_one_id() {
        for t in RANK_TABS {
            let has = t.rid.is_some() as u8 + t.season_type.is_some() as u8;
            assert_eq!(has, 1, "「{}」应当恰好有一个号（rid/season_type）", t.name);
        }
    }

    /// key 必须互不相同：撞 key 会触发 reactor 的 keyed 唯一约束
    /// （**整个窗口被关掉**，不是"丢一帧"那么轻）。
    #[test]
    fn tab_keys_are_unique() {
        let mut keys: Vec<String> = RANK_TABS.iter().map(|t| t.key()).collect();
        keys.sort();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "侧栏 key 有重复");
    }

    /// 名字也要唯一：两个同名的项用户分不清哪个是哪个。
    #[test]
    fn tab_names_are_unique() {
        let mut names: Vec<&str> = RANK_TABS.iter().map(|t| t.name).collect();
        names.sort();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "侧栏有重名项");
    }

    /// `PGC_TAB_RID_BASE + season_type` **绝不能**落进真 `rid` 的空间
    /// （1001~1024），否则 PGC 项的点击会被 `SetRegion` 当成某个真分区，
    /// 拿假 rid 去调 `ranking/v2`。
    #[test]
    fn pgc_encoding_never_collides_with_a_real_rid() {
        let max_real_rid = crate::api::zone::ZONES
            .iter()
            .map(|z| z.rid)
            .chain(std::iter::once(0)) // 「全站」的 rid=0 也是真值
            .max()
            .unwrap();
        assert!(
            PGC_TAB_RID_BASE > max_real_rid,
            "编码基址 {PGC_TAB_RID_BASE} 必须大于所有真 rid（最大 {max_real_rid}）"
        );
        // 反向也要成立：每个 PGC 项的编码值都不能撞上真 rid。
        for t in RANK_TABS.iter().filter(|t| t.season_type.is_some()) {
            let encoded = PGC_TAB_RID_BASE + t.season_type.unwrap() as u32;
            assert!(
                !crate::api::zone::ZONES.iter().any(|z| z.rid == encoded),
                "「{}」的编码值 {encoded} 撞上了真分区 rid",
                t.name
            );
        }
    }

    /// 普通分区那 15 项（含全站）的 `rid` 必须都在 `ZONES` 里（全站 0 不在表里，
    /// 是 `ranking/v2` 的特殊值，单独放行）。
    ///
    /// 锁的是"号表一致"：侧栏写错一个 rid 的表现是"点进去内容和名字对不上"，
    /// 肉眼看名字看不出来。
    #[test]
    fn plain_rids_match_the_zone_table() {
        for t in RANK_TABS.iter().filter(|t| t.rid.is_some()) {
            let rid = t.rid.unwrap();
            if rid == 0 {
                continue; // 全站：`ranking/v2` 的 rid=0，不是"某个分区"
            }
            let name = crate::api::zone::zone_name(rid);
            assert_eq!(
                name, t.name,
                "rid={rid} 在分区表里叫「{name}」，侧栏写的却是「{}」——号写错了",
                t.name
            );
        }
    }

    /// PGC 那 6 项的 `season_type` 必须都在"有时间表/有榜"的集合里，且**影视(2)
    /// 必须不在时间表集合里**（那个"番剧页与影视页一模一样"的根因）。
    #[test]
    fn pgc_tabs_respect_the_timeline_split() {
        for t in RANK_TABS.iter().filter(|t| t.season_type.is_some()) {
            let st = t.season_type.unwrap();
            assert!(
                matches!(st, 1 | 2 | 3 | 4 | 5 | 7),
                "「{}」的 season_type={st} 不在已知的 PGC 榜里",
                t.name
            );
        }
        assert!(
            !crate::api::season_timeline::has_timeline(2),
            "影视(2) 没有追番时间表——给它兜番剧的会画出错的内容"
        );
    }
}
