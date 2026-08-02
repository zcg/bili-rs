//! 直播页：推荐列表（网格卡片）+ 直播间详情（信息 + 历史弹幕）
//!
//! 纯渲染函数（无任何 hooks，满足 reactor hook 固定序列约束）。
//! 数据流在 app.rs 持有（live_rooms / live_detail 等共享槽 + fire 通道），
//! 本模块只负责把数据渲染成 Element。

use windows_reactor::*;

use crate::model::{LiveDanmakuLine, LiveRoomDetail, LiveRoomItem, fmt_count};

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

/// 直播间详情：返回 + 封面大图 + 标题 + 主播信息 + 元信息 + 签名/简介 +
/// 进入直播间按钮（播放直播流）+ 最近历史弹幕。
pub fn live_room_ui(
    detail: Option<LiveRoomDetail>,
    error: Option<String>,
    is_loading: bool,
    on_back: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
    on_enter_live: impl Fn() + Clone + 'static,
) -> Element {
    // 头部：返回按钮 + 标题
    let header = hstack((
        border(
            text_block("‹")
                .font_size(20.0)
                .foreground(TEXT_PRIMARY)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center),
        )
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(16.0)
        .width(32.0)
        .height(32.0)
        .on_tapped(move || on_back()),
        text_block("直播间")
            .font_size(20.0)
            .bold()
            .foreground(TEXT_PRIMARY),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 加载 / 错误 / 详情
    let body: Element = if is_loading && detail.is_none() {
        vstack((ProgressRing::indeterminate().width(40.0).height(40.0),))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    } else if let Some(err) = &error {
        vstack((
            text_block("加载失败").font_size(18.0).bold(),
            text_block(err).foreground(TEXT_SECONDARY).wrap(),
            button("重试").on_click(move || on_retry()),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else if let Some(d) = &detail {
        detail_body(d, on_enter_live)
    } else {
        Element::Empty
    };

    scroll_viewer(vstack((header, body)).spacing(16.0))
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(20.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into()
}

/// 详情主体（detail 已加载时渲染）
fn detail_body(
    d: &LiveRoomDetail,
    on_enter_live: impl Fn() + Clone + 'static,
) -> Element {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let live = d.live_status == 1;
    let cover_uri = crate::img_cache::local_uri(&d.cover).unwrap_or_else(|| d.cover.clone());
    let face_uri = crate::img_cache::local_uri(&d.face).unwrap_or_else(|| d.face.clone());

    // 封面大图（16:9 摊平）+ 直播状态角标
    let cover: Element = grid((
        Image::new_with_uri(cover_uri)
            .stretch(Stretch::UniformToFill)
            .height(320.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        border(
            text_block(if live { "● 直播中" } else { "未开播" })
                .font_size(12.0)
                .foreground(white),
        )
        .background(if live { BILI_PINK } else { TEXT_SECONDARY })
        .corner_radius(4.0)
        .padding(6.0)
        .margin(8.0)
        .horizontal_alignment(HorizontalAlignment::Left)
        .vertical_alignment(VerticalAlignment::Bottom),
    ))
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into();
    let cover = border(cover).corner_radius(10.0);

    // 主播行：头像 + 昵称 + 粉丝/关注
    let up_row = hstack((
        border(
            Image::new_with_uri(face_uri)
                .stretch(Stretch::UniformToFill)
                .width(40.0)
                .height(40.0),
        )
        .corner_radius(20.0)
        .width(40.0)
        .height(40.0),
        vstack((
            text_block(&d.up_name)
                .font_size(16.0)
                .bold()
                .foreground(TEXT_PRIMARY),
            caption(format!(
                "{} 粉丝 · {} 关注",
                fmt_count(d.follower_num.max(0) as u64),
                fmt_count(d.attention.max(0) as u64)
            ))
            .foreground(TEXT_SECONDARY)
            .font_size(12.0),
        ))
        .spacing(2.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 元信息卡：分区 / 在线 / 关注
    let meta = border(
        hstack((
            meta_item("分区", &d.area),
            meta_item("在线", &fmt_count(d.online.max(0) as u64)),
            meta_item("关注", &fmt_count(d.attention.max(0) as u64)),
        ))
        .spacing(16.0)
        .horizontal_alignment(HorizontalAlignment::Stretch),
    )
    .background(CARD_BG)
    .border_brush(CARD_BORDER)
    .border_thickness(Thickness::uniform(1.0))
    .corner_radius(8.0)
    .padding(14.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 签名 / 简介
    let sign = text_block(&d.sign)
        .font_size(13.0)
        .foreground(TEXT_SECONDARY)
        .wrap();
    let desc = if d.description.is_empty() {
        Element::Empty
    } else {
        text_block(&d.description)
            .font_size(13.0)
            .foreground(TEXT_SECONDARY)
            .wrap()
            .into()
    };

    // 进入直播间区：直播中且有流地址 → 醒目按钮打开播放窗口
    let stream: Element = if live {
        if d.stream_url.is_some() {
            vstack((
                button("▶ 进入直播间")
                    .background(BILI_PINK)
                    .foreground(white)
                    .font_size(15.0)
                    .on_click(on_enter_live.clone()),
                text_block("点击在新窗口播放直播流（HTTP-FLV over HTTPS）")
                    .font_size(12.0)
                    .foreground(TEXT_SECONDARY),
            ))
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Left)
            .into()
        } else {
            text_block("直播流地址获取失败（可能为加密/付费直播间）")
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .wrap()
                .into()
        }
    } else {
        text_block("主播当前未开播")
            .font_size(12.0)
            .foreground(TEXT_SECONDARY)
            .wrap()
            .into()
    };

    // 最近历史弹幕
    let danmaku_area: Element = if d.danmaku.is_empty() {
        text_block("暂无历史弹幕").foreground(TEXT_SECONDARY).into()
    } else {
        border(
            vstack(d.danmaku.iter().map(danmaku_row).collect::<Vec<Element>>())
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Stretch),
        )
        .background(CARD_BG)
        .corner_radius(8.0)
        .padding(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into()
    };

    vstack((
        cover,
        text_block(&d.title).font_size(20.0).bold().wrap().foreground(TEXT_PRIMARY),
        up_row,
        meta,
        sign,
        desc,
        stream,
        text_block("最近弹幕").font_size(14.0).bold().foreground(TEXT_PRIMARY),
        danmaku_area,
    ))
    .spacing(14.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 单条历史弹幕：时间 + 昵称 + 内容
fn danmaku_row(dm: &LiveDanmakuLine) -> Element {
    hstack((
        text_block(&dm.time).font_size(12.0).foreground(TEXT_SECONDARY),
        text_block(&dm.uname)
            .font_size(13.0)
            .bold()
            .foreground(TEXT_PRIMARY),
        text_block(&dm.message)
            .font_size(13.0)
            .foreground(TEXT_PRIMARY)
            .wrap(),
    ))
    .spacing(10.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 元信息项：标签 + 值（垂直居中）
fn meta_item(label: &str, value: &str) -> Element {
    vstack((
        text_block(label).font_size(12.0).foreground(TEXT_SECONDARY),
        text_block(value).font_size(16.0).bold().foreground(TEXT_PRIMARY),
    ))
    .spacing(2.0)
    .horizontal_alignment(HorizontalAlignment::Center)
    .into()
}
