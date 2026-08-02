//! 首页：多列瀑布流（手动分列 vstack + ScrollViewer 滚动分页）
//!
//! 数据流在 app.rs（hooks 固定序列），本模块为纯渲染函数。
//! 列数由 app.rs 按窗口宽度计算传入（小窗口 4 列，拉大逐步增列，最多 6 列）。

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

/// 首页渲染：多列瀑布流 + 滚动分页
///
/// 纯渲染函数：无任何 hooks（hover 状态由 app.rs 固定 hook 序列持有），
/// 保证路由切换时组件内部不新增 hook 槽位（reactor 全局 hook 序列约束）。
/// `cols` 列数由 app.rs 按窗口宽度计算传入。
#[allow(clippy::too_many_arguments)]
pub fn home_ui(
    cols: usize,
    items: Vec<FeedItem>,
    error: Option<String>,
    on_open: impl Fn(String) + Clone + 'static,
    load_more: impl Fn() + Clone + 'static,
    is_loading: bool,
    hover: Option<usize>,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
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

    // 多列分列（真瀑布流：每列独立高度）
    let mut columns_vec: Vec<Vec<Element>> = vec![Vec::new(); cols];
    for (i, item) in items.iter().enumerate() {
        let card = feed_card(
            item,
            on_open.clone(),
            hover == Some(i),
            {
                let set = set_hover.clone();
                move || set(Some(i))
            },
            {
                let set = set_hover.clone();
                move || set(None)
            },
        );
        columns_vec[i % cols].push(card);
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
        .columns(std::iter::repeat_n(GridLength::STAR, cols))
        .column_spacing(12.0);

    // 无限瀑布流：滚动接近底部时加载下一页（加载中不重复触发）
    // 刷新按钮不在本模块叠加——scroll_viewer 上叠放的浮动控件交互不可靠，
    // 统一由 app.rs 根 grid 叠加（与 FPS 面板同层，见 app.rs home_refresh）。
    scroll_viewer(columns)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(16.0)
        .on_view_changed({
            let load_more = load_more.clone();
            move |offset, scrollable| {
                if is_loading {
                    return;
                }
                if offset > 0.0 && scrollable > 0.0 && offset + 800.0 >= scrollable {
                    load_more();
                }
            }
        })
        .into()
}

/// 单张视频卡片（点击打开详情；hover 显示播放浮层 + 变粉反馈）
fn feed_card(
    item: &FeedItem,
    on_open: impl Fn(String) + Clone + 'static,
    hovered: bool,
    on_enter: impl Fn() + Clone + 'static,
    on_exit: impl Fn() + Clone + 'static,
) -> Element {
    let reason = item.reason.as_deref().unwrap_or("推荐");
    let bvid = item.bvid.clone();
    let duration = fmt_duration(item.duration_secs);
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };

    // 封面（grid 叠放：图片 + 时长角标 + 播放浮层）
    let cover: Element = grid((
        Image::new_with_uri(&item.cover)
            .stretch(Stretch::UniformToFill)
            .height(160.0)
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
                .font_size(11.0),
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
                .font_size(14.0)
                .bold()
                .wrap()
                .foreground(if hovered { BILI_PINK } else { TEXT_PRIMARY }),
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
    .border_brush(if hovered { BILI_PINK } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(move || on_open(bvid.clone()))
    .on_pointer_entered(move |_info| on_enter())
    .on_pointer_exited(on_exit)
    .into()
}
