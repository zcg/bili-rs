//! 我的页：登录态 + 功能入口卡片 + 子页（历史 / 收藏 / 稍后再看）
//!
//! 深色亚克力风格（见 ui-blueprint.md §4.7）。多视图由 app.rs 的
//! `MeView` 状态驱动：Overview（头像/身份/功能卡）→ History /
//! Favorites / FavDetail / ToView 子页。纯渲染：所有 hooks 固定在
//! app.rs 固定序列，本组件只按传入数据渲染，路由切换不新增 hook 槽位。

use windows_reactor::*;

use crate::model::{
    FavFolderModel, FavVideoModel, HistoryItemModel, ToViewItemModel, fmt_count, fmt_duration,
    fmt_relative,
};
use crate::service::auth::LoginUser;

const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
/// 深色亚克力背景上的浅色文字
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
/// 卡片背景：全透明（亚克力透出），靠描边界定
const CARD_BG: Color = Color {
    a: 0,
    r: 0xF6,
    g: 0xF7,
    b: 0xFB,
};
/// 描边（半透明白）
const CARD_BORDER: Color = Color {
    a: 0x80,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};

/// 我的页子视图（app.rs hook 持有；进入子页时按视图拉取对应数据）
#[derive(Clone, PartialEq, Eq)]
pub enum MeView {
    /// 概览：头像 / 身份 / 功能入口卡
    Overview,
    /// 云历史记录列表
    History,
    /// 收藏夹列表
    Favorites,
    /// 当前选中收藏夹的视频列表
    FavDetail,
    /// 稍后再看列表
    ToView,
}

#[allow(clippy::too_many_arguments)]
pub fn me_ui(
    logged_in: bool,
    acct: Resource<Option<LoginUser>>,
    view: MeView,
    folders: Vec<FavFolderModel>,
    fav_videos: Vec<FavVideoModel>,
    fav_cur_title: String,
    history: Vec<HistoryItemModel>,
    toview: Vec<ToViewItemModel>,
    error: Option<String>,
    is_loading: bool,
    hover: Option<usize>,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
    on_login: impl Fn() + Clone + 'static,
    on_logout: impl Fn() + Clone + 'static,
    on_open_settings: impl Fn() + Clone + 'static,
    on_open: impl Fn(String) + Clone + 'static,
    on_open_folder: impl Fn(u64, String) + Clone + 'static,
    on_back: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
    on_navigate: impl Fn(MeView) + Clone + 'static,
) -> Element {
    // 未登录：任何视图都显示登录引导
    if !logged_in {
        return login_prompt(on_login).into();
    }

    match &view {
        MeView::Overview => {
            overview(acct, on_logout, on_open_settings, on_navigate).into()
        }
        MeView::History => sub_page(
            "历史记录",
            history
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    let meta = {
                        let p = if h.duration_secs > 0 {
                            format!(
                                " · 看到 {}/{}",
                                fmt_duration(h.progress_secs as u64),
                                fmt_duration(h.duration_secs as u64)
                            )
                        } else {
                            String::new()
                        };
                        format!("{}{p}", fmt_relative(h.view_at))
                    };
                    video_row(
                        h.bvid.clone(),
                        &h.title,
                        &h.cover,
                        &format!("{} · {}", h.up_name, meta),
                        h.duration_secs as u64,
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
                    )
                })
                .collect(),
            "还没有观看记录",
            error.clone(),
            is_loading,
            on_back.clone(),
            on_retry.clone(),
        ),
        MeView::Favorites => sub_page(
            "我的收藏",
            folders
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let id = f.id;
                    let title = f.title.clone();
                    folder_row(
                        &f.title,
                        f.media_count,
                        hover == Some(i),
                        {
                            let set = set_hover.clone();
                            move || set(Some(i))
                        },
                        {
                            let set = set_hover.clone();
                            move || set(None)
                        },
                        {
                            let on = on_open_folder.clone();
                            move || {
                                // 闭包实现 Fn：每次调用 clone 局部副本，避免 move 走
                                // 捕获的 title（否则首次调用后闭包退化为 FnOnce）
                                let t = title.clone();
                                on(id, t)
                            }
                        },
                    )
                })
                .collect(),
            "还没有收藏夹",
            error.clone(),
            is_loading,
            on_back.clone(),
            on_retry.clone(),
        ),
        MeView::FavDetail => sub_page(
            &fav_cur_title,
            fav_videos
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    video_row(
                        v.bvid.clone(),
                        &v.title,
                        &v.cover,
                        &format!("{} · {}播放", v.up_name, fmt_count(v.view)),
                        v.duration_secs as u64,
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
                    )
                })
                .collect(),
            "这个收藏夹还没有视频",
            error.clone(),
            is_loading,
            on_back.clone(),
            on_retry.clone(),
        ),
        MeView::ToView => sub_page(
            "稍后再看",
            toview
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let meta = if t.progress_secs > 0 {
                        format!(
                            "{} · {}播放 · 看到 {}",
                            t.up_name,
                            fmt_count(t.view),
                            fmt_duration(t.progress_secs as u64)
                        )
                    } else {
                        format!("{} · {}播放", t.up_name, fmt_count(t.view))
                    };
                    video_row(
                        t.bvid.clone(),
                        &t.title,
                        &t.cover,
                        &meta,
                        t.duration_secs as u64,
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
                    )
                })
                .collect(),
            "稍后再看还是空的",
            error.clone(),
            is_loading,
            on_back.clone(),
            on_retry.clone(),
        ),
    }
}

/// 未登录引导（居中）
fn login_prompt(on_login: impl Fn() + Clone + 'static) -> Element {
    vstack((
        text_block("登录后同步你的收藏、历史与稍后再看")
            .font_size(16.0)
            .foreground(TEXT_PRIMARY),
        button("扫码登录")
            .background(BILI_PINK)
            .foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .padding(16.0)
            .on_click(move || on_login()),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Center)
    .vertical_alignment(VerticalAlignment::Center)
    .into()
}

/// 概览页：头像 + 身份 + 功能入口卡 + 设置
fn overview(
    acct: Resource<Option<LoginUser>>,
    on_logout: impl Fn() + Clone + 'static,
    on_open_settings: impl Fn() + Clone + 'static,
    on_navigate: impl Fn(MeView) + Clone + 'static,
) -> Element {
    let user = match &acct {
        Resource::Ready(v) => v.clone(),
        _ => None,
    };
    let avatar: Element = match &user {
        Some(u) if !u.face.is_empty() => border(
            Image::new_with_uri(&u.face)
                .decode_width(96) // 显示 64px，全尺寸解码浪费 100 倍以上
                .stretch(Stretch::UniformToFill)
                .width(64.0)
                .height(64.0),
        )
        .corner_radius(32.0)
        .into(),
        _ => border(Element::Empty)
            .width(64.0)
            .height(64.0)
            .background(Color {
                a: 120,
                r: 0xA2,
                g: 0xA7,
                b: 0xB0,
            })
            .corner_radius(32.0)
            .into(),
    };

    let identity = vstack((
        text_block(user.as_ref().map(|u| u.uname.as_str()).unwrap_or("已登录"))
            .font_size(16.0)
            .bold()
            .foreground(TEXT_PRIMARY),
        text_block("已通过扫码登录")
            .font_size(12.0)
            .foreground(BILI_PINK),
        button("退出登录")
            .foreground(TEXT_SECONDARY)
            .on_click(move || on_logout()),
    ))
    .spacing(6.0)
    .horizontal_alignment(HorizontalAlignment::Center);

    let feature_cards = hstack((
        feature_card("⏱ 历史记录", "看过的视频", MeView::History, on_navigate.clone()),
        feature_card("⭐ 收藏", "我的收藏夹", MeView::Favorites, on_navigate.clone()),
        feature_card("📋 稍后再看", "稍后观看", MeView::ToView, on_navigate),
    ))
    .spacing(16.0);

    vstack((
        avatar,
        identity,
        feature_cards,
        border(
            vstack((
                text_block("⚙ 设置")
                    .font_size(14.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                caption("CDN 加速 / 播放选项").foreground(TEXT_SECONDARY),
            ))
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Center),
        )
        .corner_radius(10.0)
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .padding(24.0)
        .on_tapped(move || on_open_settings()),
    ))
    .spacing(16.0)
    .horizontal_alignment(HorizontalAlignment::Center)
    .vertical_alignment(VerticalAlignment::Center)
    .padding(24.0)
    .into()
}

/// 概览功能入口卡（点击切换到对应子视图）
fn feature_card(
    title: &str,
    subtitle: &str,
    view: MeView,
    on_navigate: impl Fn(MeView) + Clone + 'static,
) -> Element {
    border(
        vstack((
            text_block(title).font_size(14.0).bold().foreground(TEXT_PRIMARY),
            caption(subtitle).foreground(TEXT_SECONDARY),
        ))
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center),
    )
    .corner_radius(10.0)
    .background(CARD_BG)
    .border_brush(CARD_BORDER)
    .border_thickness(Thickness::uniform(1.0))
    .padding(24.0)
    .on_tapped(move || on_navigate(view.clone()))
    .into()
}

/// 子页骨架：顶部返回 + 标题 + 列表（scroll_viewer），含加载/空/错误态
fn sub_page(
    title: &str,
    rows: Vec<Element>,
    empty_text: &str,
    error: Option<String>,
    is_loading: bool,
    on_back: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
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
        .on_tapped({
            let on_back = on_back.clone();
            move || on_back()
        }),
        text_block(title)
            .font_size(20.0)
            .bold()
            .foreground(TEXT_PRIMARY),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    // 加载 / 错误 / 空 / 列表
    let body: Element = if is_loading && rows.is_empty() {
        vstack((ProgressRing::indeterminate().width(40.0).height(40.0),))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    } else if let Some(err) = &error {
        vstack((
            text_block("加载失败").font_size(18.0).bold(),
            text_block(err).foreground(TEXT_SECONDARY).wrap(),
            button("重试").on_click({
                let on_retry = on_retry.clone();
                move || on_retry()
            }),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else if rows.is_empty() {
        vstack((text_block(empty_text).foreground(TEXT_SECONDARY),))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    } else {
        vstack(rows).spacing(10.0).horizontal_alignment(HorizontalAlignment::Stretch).into()
    };

    scroll_viewer(vstack((header, body)).spacing(16.0))
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(20.0)
        .into()
}

/// 视频行（封面 + 时长角标 + 标题 + 元信息；点击打开播放）
fn video_row(
    bvid: String,
    title: &str,
    cover: &str,
    meta: &str,
    duration_secs: u64,
    on_open: impl Fn(String) + Clone + 'static,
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
    let duration = fmt_duration(duration_secs);
    let cover_uri = crate::img_cache::local_uri(cover).unwrap_or_else(|| cover.to_string());

    let cover: Element = grid((
        Image::new_with_uri(cover_uri)
            .decode_width(480)
            .stretch(Stretch::UniformToFill)
            .width(168.0)
            .height(96.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch),
        border(text_block(&duration).font_size(11.0).foreground(white))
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
    ))
    .width(168.0)
    .height(96.0)
    .into();
    let cover = border(cover).corner_radius(6.0);

    border(
        hstack((
            cover,
            vstack((
                text_block(title)
                    .font_size(15.0)
                    .bold()
                    .wrap()
                    .foreground(if hovered { BILI_PINK } else { TEXT_PRIMARY }),
                text_block(meta)
                    .font_size(12.0)
                    .foreground(TEXT_SECONDARY)
                    .wrap(),
            ))
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        ))
        .spacing(14.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .padding(10.0),
    )
    .corner_radius(10.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(move || on_open(bvid.clone()))
    .on_pointer_entered(move |_info| on_enter())
    .on_pointer_exited(on_exit)
    .into()
}

/// 收藏夹行（📁 + 标题 + 数量；点击进入收藏夹视频列表）
fn folder_row(
    title: &str,
    count: u32,
    hovered: bool,
    on_enter: impl Fn() + Clone + 'static,
    on_exit: impl Fn() + Clone + 'static,
    on_open: impl Fn() + Clone + 'static,
) -> Element {
    border(
        hstack((
            border(
                text_block("📁")
                    .font_size(24.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center),
            )
            .background(Color {
                a: 40,
                r: 0xFB,
                g: 0x72,
                b: 0x99,
            })
            .corner_radius(8.0)
            .width(48.0)
            .height(48.0),
            vstack((
                text_block(title)
                    .font_size(15.0)
                    .bold()
                    .foreground(if hovered { BILI_PINK } else { TEXT_PRIMARY }),
                text_block(format!("{count} 个视频"))
                    .font_size(12.0)
                    .foreground(TEXT_SECONDARY),
            ))
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        ))
        .spacing(14.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .padding(12.0),
    )
    .corner_radius(10.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(move || on_open())
    .on_pointer_entered(move |_info| on_enter())
    .on_pointer_exited(on_exit)
    .into()
}
