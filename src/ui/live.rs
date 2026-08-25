//! 直播页：顶部分区 tab 栏 + 虚拟化直播网格
//!
//! 纯渲染函数（无任何 hooks，满足 reactor hook 固定序列约束）。
//! 数据流在 app.rs 持有（live_rooms 共享槽 + fire 通道），
//! 本模块只负责把数据渲染成 Element。
//!
//! 虚拟化机制与首页（ui/home.rs `virtual_masonry`）完全一致：只挂载
//! [offset - 0.25*viewport, offset + 1.25*viewport] 窗口内的卡片，其余用占位
//! spacer 撑高。直播卡片全部等高（封面 16:9 + 固定高文本区），因此最短列
//! 分配 ≡ 规则轮转（i%cols），与旧网格布局一致。
//!
//! 直播间详情已迁移到独立弹窗（live_window.rs，窗口内后台拉取），
//! 主窗口不再渲染详情页——避免主窗口卡死。

use windows_reactor::*;

use crate::model::{LiveAreaTab, LiveRoomItem, fmt_count};

/// B站品牌粉
#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::theme::accent()
}
/// 文字（深色亚克力背景 → 浅色）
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

/// 单张卡片的三类事件回调：点击打开直播间、指针进入（hover 变粉）、指针退出。
/// 由 app.rs 按 room_id 缓存为稳定 `Callback`（Arc 指针相等）：卡片渲染重用时
/// 三个闭包跨渲染保持同一 Arc → reconciler `can_skip_update` 命中，未变化的
/// 卡片跳过 diff 与事件重挂（虚拟化滚动时 FPS 卡顿的根因消除，同首页）。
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
/// 的 room_id（Option<u64>，索引随滑窗变化会失效）。`scroll_offset` 与
/// `on_scroll` 驱动虚拟窗口（滚动时重渲染只挂载可见卡片）。
#[allow(clippy::too_many_arguments)]
pub fn live_list_ui(
    cols: usize,
    cover_height: f64,
    items: &[LiveRoomItem],
    error: Option<String>,
    tabs: &[LiveAreaTab],
    cur_tab: i32,
    on_tab: impl Fn(i32) + Clone + 'static,
    hover: Option<u64>,
    handlers: impl Fn(u64) -> LiveHandlers + Clone + 'static,
    scroll_offset: f64,
    on_scroll: impl Fn(f64) + Clone + 'static,
    viewport_h: f64,
    on_load_more: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
) -> Element {
    // 顶部 tab 栏固定（不随列表滚动）
    let tab_bar = live_tab_bar(tabs, cur_tab, on_tab);

    // 内容区（滚动虚拟网格）
    let content: Element = if items.is_empty() && error.is_none() {
        // 首屏加载 / 切换分区加载中
        vstack((
            ProgressRing::indeterminate().width(48.0).height(48.0),
            text_block("正在加载直播…").foreground(TEXT_SECONDARY),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else if items.is_empty() && let Some(err) = &error {
        // 首屏失败（如分区直播未登录）
        vstack((
            text_block("加载失败").font_size(18.0).bold(),
            text_block(err).foreground(TEXT_SECONDARY).wrap(),
            button("重新加载").on_click(on_retry),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else {
        virtual_live_grid(cols, cover_height, items, handlers, hover, scroll_offset, viewport_h)
    };

    // 滚动区：透明背景确保整个内容区命中指针测试；on_view_changed 更新虚拟
    // 窗口 + 触底分页（加载中/无更多时忽略）。
    let inner = vstack((content,))
        .spacing(0.0)
        .background(Color {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        });
    let sv = scroll_viewer(inner)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(16.0)
        .on_view_changed(move |offset, scrollable| {
            on_scroll(offset);
            if scrollable > 0.0 && offset + 800.0 >= scrollable {
                on_load_more();
            }
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch);

    // 根用 grid [Auto, STAR]：vstack（StackPanel）主轴不拉伸，scroll_viewer
    // 高度=内容 → 永不滚动（用户反馈直播页滚不动）；STAR 行给有界高度。
    grid((
        border(tab_bar).grid_row(0).grid_column(0),
        border(sv).grid_row(1).grid_column(0),
    ))
    .rows([GridLength::Auto, GridLength::STAR])
    .columns([GridLength::STAR])
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .vertical_alignment(VerticalAlignment::Stretch)
    .into()
}

/// 顶部父分区 tab 栏：横向滚动（13 个 tab 窄窗口一行放不下）。选中 tab 粉色
/// 高亮，其余次要色。点击回调携带分区 id（0 = 推荐）。
fn live_tab_bar(
    tabs: &[LiveAreaTab],
    cur: i32,
    on_tab: impl Fn(i32) + Clone + 'static,
) -> Element {
    let mut children: Vec<Element> = vec![live_tab_button("推荐", 0, cur == 0, on_tab.clone())];
    for t in tabs {
        children.push(live_tab_button(&t.name, t.id, cur == t.id, on_tab.clone()));
    }
    scroll_viewer(hstack(children).spacing(8.0).padding(Thickness {
        left: 16.0,
        top: 10.0,
        right: 16.0,
        bottom: 6.0,
    }))
    .horizontal_scroll_bar_visibility(ScrollBarVisibility::Hidden)
    .vertical_scroll_bar_visibility(ScrollBarVisibility::Disabled)
    .height(46.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 单个分区 tab 按钮（圆角胶囊；选中：粉字 + 浅粉底 + 粉描边）。
fn live_tab_button(
    name: &str,
    id: i32,
    selected: bool,
    on_tab: impl Fn(i32) + Clone + 'static,
) -> Element {
    border(
        text_block(name)
            .font_size(13.0)
            .foreground(if selected { BILI_PINK() } else { TEXT_SECONDARY }),
    )
    .background(if selected {
        Color {
            a: 40,
            r: 0xFB,
            g: 0x72,
            b: 0x99,
        }
    } else {
        Color {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        }
    })
    .border_brush(if selected {
        BILI_PINK()
    } else {
        Color {
            a: 40,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        }
    })
    .border_thickness(Thickness::uniform(if selected { 1.0 } else { 0.0 }))
    .corner_radius(15.0)
    .padding(Thickness {
        left: 12.0,
        top: 5.0,
        right: 12.0,
        bottom: 5.0,
    })
    .on_tapped(move || on_tab(id))
    .into()
}

// ===================== 虚拟化网格（与首页 virtual_masonry 同构） =====================

/// 规则网格虚拟化布局。直播卡片全部等高 → 最短列插入恒等于规则轮转
/// （i%cols），与旧网格布局一致；高度均匀使各列底对齐、无瀑布落差。
struct LiveGridLayout {
    /// 每列的 item 索引（按列内顺序）
    col_indices: Vec<Vec<usize>>,
    /// col_cum[c][k] = 该列第 k 张卡**底边**的累积估算高度（含卡高 + 间距），
    /// 严格单调递增 → 二分查找可见范围。
    col_cum: Vec<Vec<f64>>,
    /// 各列总高（估算，去掉末尾间距）
    col_totals: Vec<f64>,
}

/// 计算网格布局（最矮列插入；等高卡片下等价轮转分配）。
fn build_live_grid_layout(cols: usize, cover_height: f64, items: &[LiveRoomItem]) -> LiveGridLayout {
    let mut col_indices: Vec<Vec<usize>> = vec![Vec::new(); cols];
    let mut col_heights: Vec<f64> = vec![0.0; cols];
    let card_h = estimate_live_card_height(cover_height);
    for (i, _) in items.iter().enumerate() {
        let col = col_heights
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(c, _)| c)
            .unwrap_or(0);
        col_indices[col].push(i);
        col_heights[col] += card_h + ROW_SPACING;
    }
    let mut col_cum: Vec<Vec<f64>> = vec![Vec::new(); cols];
    for c in 0..cols {
        let mut cum = 0.0;
        for _ in &col_indices[c] {
            cum += card_h + ROW_SPACING;
            col_cum[c].push(cum);
        }
    }
    let col_totals: Vec<f64> = (0..cols)
        .map(|c| col_cum[c].last().map_or(0.0, |x| *x - ROW_SPACING))
        .collect();
    LiveGridLayout {
        col_indices,
        col_cum,
        col_totals,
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

/// 直播网格虚拟化渲染：只挂载 [offset - 0.25*viewport, offset + 1.25*viewport]
/// 窗口内的卡片，窗口外上下用占位 spacer 撑到该列估算总高。`handlers` 按
/// room_id 取稳定卡片回调；`hover` 是当前 hover 的 room_id。
fn virtual_live_grid<F>(
    cols: usize,
    cover_height: f64,
    items: &[LiveRoomItem],
    handlers: F,
    hover: Option<u64>,
    offset: f64,
    viewport_h: f64,
) -> Element
where
    F: Fn(u64) -> LiveHandlers + Clone + 'static,
{
    if items.is_empty() {
        return Element::Empty;
    }
    let layout = build_live_grid_layout(cols, cover_height, items);
    let top = (offset - viewport_h * 0.25).max(0.0);
    let bottom = offset + 1.25 * viewport_h;
    let mut col_elems: Vec<Element> = Vec::with_capacity(cols);
    for c in 0..cols {
        let cum = &layout.col_cum[c];
        let idxs = &layout.col_indices[c];
        let (start, end) = visible_range(cum, top, bottom);
        let mut children: Vec<Element> = Vec::new();
        // 顶部占位：该列可见区之前的累积估算高度
        let top_h = if start > 0 { cum[start - 1] } else { 0.0 };
        if top_h > 0.5 {
            children.push(spacer(top_h).with_key(format!("col{c}_top")));
        }
        // 可见卡片（真实布局堆叠，卡间 spacing 精确、无错位）
        for &i in &idxs[start..end] {
            let item = &items[i];
            let hovered = hover == Some(item.room_id);
            // 稳定的卡片事件回调（同 room_id 跨渲染复用同一 Arc，can_skip_update 命中）
            let (tapped, entered, exited) = handlers(item.room_id);
            children.push(live_card(item, cover_height, hovered, tapped, entered, exited));
        }
        // 底部占位：使该列底对齐估算总高（后面还有卡时才有）
        let bottom_h = if end == 0 {
            layout.col_totals[c]
        } else if end < idxs.len() {
            (layout.col_totals[c] - cum[end - 1]).max(0.0)
        } else {
            0.0
        };
        if bottom_h > 0.5 {
            children.push(spacer(bottom_h).with_key(format!("col{c}_bottom")));
        }
        col_elems.push(
            vstack(children)
                .spacing(ROW_SPACING)
                .grid_column(c as i32)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into(),
        );
    }
    grid(col_elems)
        .columns(std::iter::repeat_n(GridLength::STAR, cols))
        .column_spacing(16.0)
        .into()
}

/// 单张直播卡片高度（虚拟化行分配用）：封面 cover_height（16:9）+ 间距 +
/// 文本区固定高 + 上下内边距。与 live_card 实际渲染一致，保证虚拟化 spacer
/// 零误差、缩放中布局稳定。
fn estimate_live_card_height(cover_height: f64) -> f64 {
    cover_height + ROW_SPACING + LIVE_TEXT_AREA_HEIGHT + 24.0
}

/// 单张直播卡片：封面（16:9 + 在线角标）+ 固定高文本区（分区 tag + 标题
/// 截断 2 行 + UP名 单行省略）。`tapped`/`entered`/`exited` 是 app.rs 按
/// room_id 缓存的稳定回调（直接透传给 builder，不改包闭包——包一层就会
/// 新建 Arc，破坏 can_skip_update）。
fn live_card(
    item: &LiveRoomItem,
    cover_height: f64,
    hovered: bool,
    tapped: Callback<()>,
    entered: Callback<PointerEventInfo>,
    exited: Callback<()>,
) -> Element {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let cover_uri = crate::img_cache::display_uri(&item.cover);

    // 封面（grid 叠放：灰底占位 + 图片 + 在线角标右上角）
    let cover: Element = grid((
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
            .decode_width(320)
            .stretch(Stretch::UniformToFill)
            .height(cover_height)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        border(text_block(format!("{}人", fmt_count(item.online))).font_size(11.0).foreground(white))
            .background(BILI_PINK())
            .corner_radius(4.0)
            .padding(4.0)
            .margin(6.0)
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Top),
    ))
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into();
    let cover = border(cover).corner_radius(8.0);

    border(
        vstack((
            cover,
            // 文本区：固定高容器（与首页 feed_card 等高化一致）。高度
            // LIVE_TEXT_AREA_HEIGHT 确定 → 卡片总高 = cover + spacing + 该值，
            // 与 estimate_live_card_height 精确一致，虚拟化零误差。
            vstack((
                // 分区 tag（灰色圆角，hover 变粉）
                border(
                    text_block(if item.area.is_empty() { "直播" } else { &item.area })
                        .font_size(11.0)
                        .foreground(if hovered { BILI_PINK() } else { TEXT_SECONDARY }),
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
                // 标题（hover 变粉提示可点；max_lines(2) + 省略号保证文本区不溢出）
                text_block(&item.title)
                    .font_size(15.0)
                    .bold()
                    .wrap()
                    .max_lines(2)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
                // UP名（APP 分区接口无头像字段，只显示昵称；单行省略）
                text_block(&item.up_name)
                    .font_size(13.0)
                    .foreground(TEXT_SECONDARY)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .wrap(),
            ))
            .spacing(8.0)
            .height(LIVE_TEXT_AREA_HEIGHT)
            .vertical_alignment(VerticalAlignment::Top),
        ))
        .spacing(ROW_SPACING)
        .padding(12.0),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(tapped)
    .on_pointer_entered(entered)
    .on_pointer_exited(exited)
    // 稳定 key（room_id）：虚拟窗口平移、顶部 spacer 出现/消失会让每列
    // children 整体平移一位，positional 匹配错位 → 所有卡片被 unmount/mount
    // 重新解码 → 封面统一闪烁。room_id key 让 reconciler 走 keyed 匹配。
    .with_key(format!("live-{}", item.room_id))
    .into()
}

