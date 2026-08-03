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

    // 瀑布流（Masonry）布局：新内容置顶 + 时间轴分隔标记 + 旧内容续尾。
    // 未刷新（break_at 为 None）时整块一个瀑布；分隔标记越界则忽略。
    let content: Element = match break_at.filter(|b| *b < items.len()) {
        Some(b) => {
            let (new_part, old_part) = items.split_at(b);
            vstack((
                masonry_columns(cols, cover_height, new_part, handlers.clone(), hover.clone()),
                break_marker(break_time.clone(), on_refresh.clone()),
                masonry_columns(cols, cover_height, old_part, handlers.clone(), hover.clone()),
            ))
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
        }
        None => masonry_columns(cols, cover_height, items, handlers.clone(), hover.clone()),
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
            move |offset, scrollable| {
                // 写回共享 offset：on_pointer_wheel 需要判断"贴顶"触发下拉刷新，
                // 而 ViewChanged 是唯一能拿到 offset 的地方
                *offset_sh.lock().unwrap() = offset;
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

/// 瀑布流（Masonry）网格：每张卡插入当前"最矮"的列，标题行数不同的卡
/// 使各列底部参差错落，形成上下瀑布效果（PiliPlus 规则网格 → 错落瀑布）。
/// `handlers` 按 bvid 取稳定卡片回调（app.rs 缓存）；`hover` 是当前 hover 的
/// bvid——比较用 bvid 而非全局索引（索引随刷新/滑窗变化会失效）。
fn masonry_columns<F>(
    cols: usize,
    cover_height: f64,
    items: &[FeedItem],
    handlers: F,
    hover: Option<String>,
) -> Element
where
    F: Fn(&str) -> CardHandlers + Clone + 'static,
{
    let mut col_elems: Vec<Vec<Element>> = vec![Vec::new(); cols];
    // 各列已用高度（估算卡片高度，找最矮列插入）
    let mut col_heights: Vec<f64> = vec![0.0; cols];
    for item in items.iter() {
        let col = col_heights
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(c, _)| c)
            .unwrap_or(0);
        let hovered = hover.as_deref() == Some(item.bvid.as_str());
        // 稳定的卡片事件回调（同 bvid 跨渲染复用同一 Arc，can_skip_update 命中）
        let (tapped, entered, exited) = handlers(&item.bvid);
        col_elems[col].push(feed_card(item, cover_height, hovered, tapped, entered, exited));
        col_heights[col] += estimate_card_height(item, cover_height);
    }
    let children: Vec<Element> = col_elems
        .into_iter()
        .enumerate()
        .map(|(col, cards)| {
            vstack(cards)
                .spacing(12.0)
                .grid_column(col as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into()
        })
        .collect();
    grid(children)
        .columns(std::iter::repeat_n(GridLength::STAR, cols))
        .column_spacing(16.0)
        .into()
}

/// 估算单张卡片高度（Masonry 列分配用）：封面 + 文本区。
/// 封面固定 cover_height（16:10），文本区 ≈ 播放量行 + 标签 + 标题(1~2 行)
/// + UP 名 + 内边距与间距。标题行数按列宽与字符数粗估（标题 wrap 行数决定
/// 列间高度差 → 瀑布参差）。
fn estimate_card_height(item: &FeedItem, cover_height: f64) -> f64 {
    let col_w = cover_height * 16.0 / 10.0; // 封面 16:10 → 列宽
    let text_w = (col_w - 24.0).max(60.0); // 去掉卡片左右 padding
    let per_line = (text_w / 15.0).max(6.0) as usize; // 标题 15px，中文字符≈15px 宽
    let len = item.title.chars().count();
    let lines = ((len + per_line - 1) / per_line).clamp(1, 3);
    cover_height + 125.0 + lines as f64 * 20.0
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

    // 封面（grid 叠放：图片 + 时长角标 + 播放浮层）
    // 优先读本地磁盘缓存（首次渲染后由 ensure_cached 落盘），避免重复走网络。
    let cover_uri = crate::img_cache::local_uri(&item.cover)
        .unwrap_or_else(|| item.cover.clone());
    let cover: Element = grid((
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
            // 标题（hover 变粉提示可点）
            text_block(&item.title)
                .font_size(15.0)
                .bold()
                .wrap()
                .foreground(if hovered { BILI_PINK } else { TEXT_PRIMARY }),
            // UP主
            text_block(&item.up_name)
                .font_size(13.0)
                .foreground(TEXT_SECONDARY)
                .wrap(),
        ))
        .spacing(10.0)
        .padding(12.0),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(tapped)
    .on_pointer_entered(entered)
    .on_pointer_exited(exited)
    .into()
}
