//! 直播页：推荐列表（网格卡片）
//!
//! 纯渲染函数（无任何 hooks，满足 reactor hook 固定序列约束）。
//! 数据流在 app.rs 持有（live_rooms 共享槽 + fire 通道），
//! 本模块只负责把数据渲染成 Element。
//!
//! 直播间详情已迁移到独立弹窗（live_window.rs，窗口内后台拉取），
//! 主窗口不再渲染详情页——避免主窗口卡死。

use windows_reactor::*;

use crate::model::{LiveRoomItem, fmt_count};

/// B站品牌粉
const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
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

/// 直播推荐列表：规则多列网格 + 卡片（封面 16:9、在线角标、标题、UP主、分区）。
/// 列数与封面高度由 app.rs 按窗口宽度计算传入。
pub fn live_list_ui(
    cols: usize,
    cover_height: f64,
    items: Vec<LiveRoomItem>,
    error: Option<String>,
    hover: Option<usize>,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
    on_open: impl Fn(u64) + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
) -> Element {
    // 首屏加载
    if items.is_empty() && error.is_none() {
        return vstack((
            ProgressRing::indeterminate().width(48.0).height(48.0),
            text_block("正在加载直播推荐…").foreground(TEXT_SECONDARY),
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
            button("重新加载").on_click(move || on_retry()),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into();
    }

    // 网格：每列一个 vstack，卡片按列轮转填入（直播卡高度差异小，规则网格即可）
    let mut col_elems: Vec<Vec<Element>> = vec![Vec::new(); cols];
    for (i, item) in items.iter().enumerate() {
        col_elems[i % cols].push(live_card(
            item,
            cover_height,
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
        ));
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
    let grid_content = grid(children)
        .columns(std::iter::repeat_n(GridLength::STAR, cols))
        .column_spacing(16.0);

    scroll_viewer(grid_content)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(16.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into()
}

/// 单张直播卡片：封面（16:9 + 在线角标）+ 标题 + UP主（头像+名）+ 分区 tag。
fn live_card(
    item: &LiveRoomItem,
    cover_height: f64,
    on_open: impl Fn(u64) + Clone + 'static,
    hovered: bool,
    on_enter: impl Fn() + Clone + 'static,
    on_exit: impl Fn() + Clone + 'static,
) -> Element {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let room_id = item.room_id;
    let cover_uri = crate::img_cache::local_uri(&item.cover).unwrap_or_else(|| item.cover.clone());
    let face_uri = crate::img_cache::local_uri(&item.face).unwrap_or_else(|| item.face.clone());

    // 封面（grid 叠放：图片 + 在线角标，右上角红底白字）
    let cover: Element = grid((
        Image::new_with_uri(cover_uri)
            .decode_width(480)
            .stretch(Stretch::UniformToFill)
            .height(cover_height)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        border(text_block(format!("{}人", fmt_count(item.online))).font_size(11.0).foreground(white))
            .background(BILI_PINK)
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
            // 标题（hover 变粉提示可点）
            text_block(&item.title)
                .font_size(15.0)
                .bold()
                .wrap()
                .foreground(if hovered { BILI_PINK } else { TEXT_PRIMARY }),
            // UP主：圆形头像 + 昵称
            hstack((
                border(
                    Image::new_with_uri(face_uri)
                        .decode_width(96) // 显示 20px，全尺寸解码浪费
                        .stretch(Stretch::UniformToFill)
                        .width(20.0)
                        .height(20.0),
                )
                .corner_radius(10.0)
                .width(20.0)
                .height(20.0),
                text_block(&item.up_name)
                    .font_size(12.0)
                    .foreground(TEXT_SECONDARY)
                    .wrap(),
            ))
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
            // 分区 tag（灰色圆角）
            border(text_block(&item.area).font_size(11.0).foreground(TEXT_SECONDARY))
                .background(Color {
                    a: 40,
                    r: 0xFB,
                    g: 0x72,
                    b: 0x99,
                })
                .corner_radius(4.0)
                .padding(4.0)
                .horizontal_alignment(HorizontalAlignment::Left),
        ))
        .spacing(8.0)
        .padding(12.0),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(move || on_open(room_id))
    .on_pointer_entered(move |_info| on_enter())
    .on_pointer_exited(on_exit)
    .into()
}
