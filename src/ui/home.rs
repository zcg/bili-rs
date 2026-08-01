//! 首页：双列瀑布流（手动分列 vstack + ScrollViewer 滚动分页）
//!
//! 数据流在 app.rs（hooks 固定序列），本模块为纯渲染函数。

use windows_reactor::*;

use crate::model::{FeedItem, fmt_count, fmt_duration};

/// B站品牌粉
const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
/// 卡片文字（浮在深色亚克力背景上 → 浅色；原来白底配深色字，
/// 卡片透明后深字看不清）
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
/// 卡片背景：完全透明。背景是 Mica/Acrylic 模糊材质，卡片不涂色——
/// 亚克力背景直接透出，"卡片"仅靠浅色文字 + 描边界定（浮层样式）。
const CARD_BG: Color = Color {
    a: 0,
    r: 0xF6,
    g: 0xF7,
    b: 0xFB,
};
/// 卡片描边（半透明白，透明卡片靠它界定轮廓）
const CARD_BORDER: Color = Color {
    a: 0x80,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};

/// 首页渲染：双列瀑布流 + 滚动分页
#[allow(clippy::too_many_arguments)]
pub fn home_ui(
    cx: &mut RenderCx,
    items: Vec<FeedItem>,
    error: Option<String>,
    on_open: impl Fn(String) + Clone + 'static,
    load_more: impl Fn() + Clone + 'static,
    _is_loading: bool,
) -> Element {
    let _ = cx;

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

    // 四列分列（真瀑布流：每列独立高度）
    const COLS: usize = 4;
    let total = items.len();
    let mut columns_vec: Vec<Vec<Element>> = vec![Vec::new(); COLS];
    for (i, item) in items.iter().enumerate() {
        let card = feed_card(item, on_open.clone());
        columns_vec[i % COLS].push(card);
    }

    // 多列：显式 grid_column（reactor 的 grid 无自动流布局）
    let children: Vec<Element> = columns_vec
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
    let columns = grid(children)
        .columns(std::iter::repeat_n(GridLength::STAR, COLS))
        .column_spacing(12.0);

    scroll_viewer(columns)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(16.0)
        .on_view_changed({
            let load_more = load_more.clone();
            move |offset, scrollable| {
                if offset > 0.0 && scrollable > 0.0 && offset + 800.0 >= scrollable {
                    load_more();
                }
            }
        })
        .into()
}

/// 单张视频卡片（点击打开详情）
fn feed_card(item: &FeedItem, on_open: impl Fn(String) + Clone + 'static) -> Element {
    let reason = item.reason.as_deref().unwrap_or("推荐");
    let bvid = item.bvid.clone();
    border(
        vstack((
            // 封面（16:9 圆角，撑满列宽）
            border(
                Image::new_with_uri(&item.cover)
                    .stretch(Stretch::UniformToFill)
                    .height(160.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch),
            )
            .corner_radius(8.0),
            // 时长 · 播放量
            caption(format!(
                "{} · {}播放",
                fmt_duration(item.duration_secs),
                fmt_count(item.view)
            ))
            .foreground(TEXT_SECONDARY)
            .font_size(11.0),
            // 推荐理由标签
            text_block(reason).font_size(12.0).foreground(BILI_PINK),
            // 标题
            text_block(&item.title)
                .font_size(14.0)
                .bold()
                .wrap()
                .foreground(TEXT_PRIMARY),
            // UP主
            text_block(&item.up_name)
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .wrap(),
        ))
        .spacing(6.0)
        .padding(8.0),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .border_brush(CARD_BORDER)
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(move || on_open(bvid.clone()))
    .into()
}
