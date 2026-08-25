//! 我的页：登录态 + 功能入口卡片 + 子页（历史 / 收藏 / 稍后再看）
//!
//! 深色亚克力风格（见 ui-blueprint.md §4.7）。多视图由 app.rs 的
//! `MeView` 状态驱动：Overview（头像/身份/功能卡）→ History /
//! Favorites / FavDetail / ToView 子页。纯渲染：所有 hooks 固定在
//! app.rs 固定序列，本组件只按传入数据渲染，路由切换不新增 hook 槽位。

use windows_reactor::*;

use crate::model::{
    FavFolderModel, FavVideoModel, HistoryItemModel, ToViewItemModel, fmt_count, fmt_duration,
};
use crate::service::auth::LoginUser;

#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::theme::accent()
}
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
    // 历史卡片网格：列数（随窗口宽度自适应）+ 封面高度（16:10 随列宽）
    history_cols: usize,
    history_cover_h: f64,
    // 历史是否还有下一页（游标有效 → 显示"加载更多"）
    history_has_more: bool,
    on_load_more: impl Fn() + Clone + 'static,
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
    // 点自己头像/身份卡 → 打开自己的 UP 主空间（复用 up_window 组件）
    on_open_my_space: impl Fn() + Clone + 'static,
) -> Element {
    // 未登录：任何视图都显示登录引导
    if !logged_in {
        return login_prompt(on_login);
    }

    match &view {
        MeView::Overview => {
            overview(acct, on_logout, on_open_settings, on_navigate, on_open_my_space)
        }
        MeView::History => {
            let cards = history
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    let progress_ratio = if h.duration_secs > 0 {
                        Some((h.progress_secs as f64 / h.duration_secs as f64).clamp(0.0, 1.0))
                    } else {
                        None
                    };
                    let meta = format!("🕐 {}", fmt_view_time(h.view_at));
                    video_card(
                        h.bvid.clone(),
                        &h.title,
                        &h.cover,
                        &h.up_name,
                        h.duration_secs as u64,
                        &meta,
                        progress_ratio,
                        history_cover_h,
                        hover == Some(i),
                        on_open.clone(),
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
                .collect();
            card_page(
                "历史记录",
                history_cols,
                history_cover_h,
                cards,
                history_has_more,
                "还没有观看记录",
                error.clone(),
                is_loading,
                on_back.clone(),
                on_retry.clone(),
                on_load_more,
            )
        }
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
        MeView::FavDetail => {
            let cards = fav_videos
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let meta = format!("{}播放", fmt_count(v.view));
                    video_card(
                        v.bvid.clone(),
                        &v.title,
                        &v.cover,
                        &v.up_name,
                        v.duration_secs as u64,
                        &meta,
                        None,
                        history_cover_h,
                        hover == Some(i),
                        on_open.clone(),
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
                .collect();
            card_page(
                &fav_cur_title,
                history_cols,
                history_cover_h,
                cards,
                false,
                "这个收藏夹还没有视频",
                error.clone(),
                is_loading,
                on_back.clone(),
                on_retry.clone(),
                on_load_more.clone(),
            )
        }
        MeView::ToView => {
            let cards = toview
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let progress_ratio = if t.duration_secs > 0 {
                        Some((t.progress_secs as f64 / t.duration_secs as f64).clamp(0.0, 1.0))
                    } else {
                        None
                    };
                    let meta = if t.progress_secs > 0 {
                        format!("{}播放 · 看到 {}", fmt_count(t.view), fmt_duration(t.progress_secs as u64))
                    } else {
                        format!("{}播放", fmt_count(t.view))
                    };
                    video_card(
                        t.bvid.clone(),
                        &t.title,
                        &t.cover,
                        &t.up_name,
                        t.duration_secs as u64,
                        &meta,
                        progress_ratio,
                        history_cover_h,
                        hover == Some(i),
                        on_open.clone(),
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
                .collect();
            card_page(
                "稍后再看",
                history_cols,
                history_cover_h,
                cards,
                false,
                "稍后再看还是空的",
                error.clone(),
                is_loading,
                on_back.clone(),
                on_retry.clone(),
                on_load_more,
            )
        }
    }
}

/// 私密 Tab 内容（"我的"页内嵌空间视图的追加 Tab）：历史 / 收藏夹 / 稍后再看。
/// 纯渲染：数据由 app.rs hooks 管理（进入"我的"页一次性拉取）。
#[allow(clippy::too_many_arguments)]
pub fn private_tabs(
    history: Vec<HistoryItemModel>,
    history_has_more: bool,
    on_load_more: impl Fn() + Clone + 'static,
    folders: Vec<FavFolderModel>,
    toview: Vec<ToViewItemModel>,
    error: Option<String>,
    is_loading: bool,
    hover: Option<usize>,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
    on_open: impl Fn(String) + Clone + 'static,
    on_open_folder: impl Fn(u64, String) + Clone + 'static,
    cols: usize,
    cover_h: f64,
    // 收藏夹展开：当前展开的收藏夹 media_id（0=未展开）+ 其视频 + 加载态
    fav_open_id: u64,
    fav_videos: Vec<FavVideoModel>,
    fav_loading: bool,
) -> Vec<(String, Element)> {
    let err_note = move || -> Element {
        match &error {
            Some(e) => caption(format!("加载失败：{e}")).foreground(TEXT_SECONDARY).into(),
            None => Element::Empty,
        }
    };
    let grid_of = |cards: Vec<Element>| -> Element {
        let rows = cards.len().div_ceil(cols);
        let children: Vec<Element> = cards
            .into_iter()
            .enumerate()
            .map(|(i, card)| {
                border(card)
                    .grid_row((i / cols) as i32)
                    .grid_column((i % cols) as i32)
                    .into()
            })
            .collect();
        grid(children)
            .columns(std::iter::repeat_n(GridLength::STAR, cols))
            .rows(std::iter::repeat_n(GridLength::Auto, rows.max(1)))
            .column_spacing(16.0)
            .row_spacing(16.0)
            .into()
    };
    let loading_row = move || -> Element {
        if is_loading {
            hstack((
                ProgressRing::indeterminate().width(12.0).height(12.0),
                caption("加载中…").foreground(TEXT_SECONDARY),
            ))
            .spacing(6.0)
            .into()
        } else {
            Element::Empty
        }
    };

    // —— 历史 ——
    let history_tab: Element = if history.is_empty() {
        vstack((err_note(), caption("还没有观看记录").foreground(TEXT_SECONDARY)))
            .spacing(8.0)
            .into()
    } else {
        let cards: Vec<Element> = history
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let progress_ratio = if h.duration_secs > 0 {
                    Some((h.progress_secs as f64 / h.duration_secs as f64).clamp(0.0, 1.0))
                } else {
                    None
                };
                let meta = format!("🕐 {}", fmt_view_time(h.view_at));
                video_card(
                    h.bvid.clone(),
                    &h.title,
                    &h.cover,
                    &h.up_name,
                    h.duration_secs as u64,
                    &meta,
                    progress_ratio,
                    cover_h,
                    hover == Some(i),
                    on_open.clone(),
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
            .collect();
        let mut sections = vec![grid_of(cards)];
        if history_has_more {
            sections.push(
                button("加载更多")
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .on_click(on_load_more)
                    .into(),
            );
        }
        sections.push(loading_row());
        vstack(sections)
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };

    // —— 收藏夹：大卡片（合集卡同款形式，横向排列自动换行）+ 点击展开该夹视频 ——
    let folder_card = |f: &FavFolderModel, idx: usize, card_cover_h: f64| -> Element {
        let selected = fav_open_id == f.id;
        border(
            vstack((
                // "封面"区：粉色浅底 + 大图标居中（收藏夹无封面字段）
                border(
                    text_block("📁")
                        .font_size(44.0)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                )
                .background(Color {
                    a: 40,
                    r: 0xFB,
                    g: 0x72,
                    b: 0x99,
                })
                .height(card_cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch),
                text_block(&f.title)
                    .font_size(13.0)
                    .bold()
                    .wrap()
                    .max_lines(1)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .foreground(if selected || hover == Some(idx) {
                        BILI_PINK()
                    } else {
                        TEXT_PRIMARY
                    }),
                caption(format!(
                    "{} 个视频{}",
                    f.media_count,
                    if selected { " · 已展开" } else { "" }
                ))
                .foreground(TEXT_SECONDARY),
            ))
            .spacing(6.0)
            .padding(10.0),
        )
        .corner_radius(10.0)
        .background(CARD_BG)
        .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
        .border_thickness(Thickness::uniform(if selected { 2.0 } else { 1.0 }))
        .on_tapped({
            let on = on_open_folder.clone();
            let id = f.id;
            let title = f.title.clone();
            move || on(id, title.clone())
        })
        .on_pointer_entered({
            let set = set_hover.clone();
            move |_info| set(Some(idx))
        })
        .on_pointer_exited({
            let set = set_hover.clone();
            move || set(None)
        })
        .into()
    };
    let fav_tab: Element = if folders.is_empty() {
        vstack((err_note(), caption("还没有收藏夹").foreground(TEXT_SECONDARY)))
            .spacing(8.0)
            .into()
    } else {
        let cards: Vec<Element> = folders
            .iter()
            .enumerate()
            .map(|(i, f)| folder_card(f, i, 90.0))
            .collect();
        let rows = cards.len().div_ceil(cols);
        let placed: Vec<Element> = cards
            .into_iter()
            .enumerate()
            .map(|(i, el)| {
                border(el)
                    .grid_row((i / cols) as i32)
                    .grid_column((i % cols) as i32)
                    .into()
            })
            .collect();
        let mut sections: Vec<Element> = vec![
            grid(placed)
                .columns(std::iter::repeat_n(GridLength::STAR, cols))
                .rows(std::iter::repeat_n(GridLength::Auto, rows.max(1)))
                .column_spacing(16.0)
                .row_spacing(16.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into(),
        ];
        // 展开区：选中收藏夹的视频（懒加载由 app.rs effect 驱动）
        if fav_open_id != 0 {
            let detail: Element = if fav_loading && fav_videos.is_empty() {
                hstack((
                    ProgressRing::indeterminate().width(14.0).height(14.0),
                    caption("加载收藏夹视频…").foreground(TEXT_SECONDARY),
                ))
                .spacing(6.0)
                .into()
            } else if fav_videos.is_empty() {
                caption("该收藏夹还没有视频").foreground(TEXT_SECONDARY).into()
            } else {
                let vcards: Vec<Element> = fav_videos
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let meta = format!("{}播放", fmt_count(v.view));
                        video_card(
                            v.bvid.clone(),
                            &v.title,
                            &v.cover,
                            &v.up_name,
                            v.duration_secs as u64,
                            &meta,
                            None,
                            cover_h,
                            hover == Some(1000 + i),
                            on_open.clone(),
                            {
                                let set = set_hover.clone();
                                move || set(Some(1000 + i))
                            },
                            {
                                let set = set_hover.clone();
                                move || set(None)
                            },
                        )
                    })
                    .collect();
                let vrows = vcards.len().div_ceil(cols);
                let vplaced: Vec<Element> = vcards
                    .into_iter()
                    .enumerate()
                    .map(|(i, el)| {
                        border(el)
                            .grid_row((i / cols) as i32)
                            .grid_column((i % cols) as i32)
                            .into()
                    })
                    .collect();
                grid(vplaced)
                    .columns(std::iter::repeat_n(GridLength::STAR, cols))
                    .rows(std::iter::repeat_n(GridLength::Auto, vrows.max(1)))
                    .column_spacing(16.0)
                    .row_spacing(16.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .into()
            };
            sections.push(divider_line());
            sections.push(detail);
        }
        vstack(sections)
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };

    // —— 稍后再看 ——
    let toview_tab: Element = if toview.is_empty() {
        vstack((err_note(), caption("稍后再看还是空的").foreground(TEXT_SECONDARY)))
            .spacing(8.0)
            .into()
    } else {
        let cards: Vec<Element> = toview
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let progress_ratio = if t.duration_secs > 0 {
                    Some((t.progress_secs as f64 / t.duration_secs as f64).clamp(0.0, 1.0))
                } else {
                    None
                };
                let meta = if t.progress_secs > 0 {
                    format!("{}播放 · 看到 {}", fmt_count(t.view), fmt_duration(t.progress_secs as u64))
                } else {
                    format!("{}播放", fmt_count(t.view))
                };
                video_card(
                    t.bvid.clone(),
                    &t.title,
                    &t.cover,
                    &t.up_name,
                    t.duration_secs as u64,
                    &meta,
                    progress_ratio,
                    cover_h,
                    hover == Some(i),
                    on_open.clone(),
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
            .collect();
        vstack((grid_of(cards), loading_row()))
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };

    vec![
        ("历史".to_string(), history_tab),
        ("收藏".to_string(), fav_tab),
        ("稍后".to_string(), toview_tab),
    ]
}

/// 未登录引导（居中）
pub fn login_prompt(on_login: impl Fn() + Clone + 'static) -> Element {
    vstack((
        text_block("登录后同步你的收藏、历史与稍后再看")
            .font_size(16.0)
            .foreground(TEXT_PRIMARY),
        button("扫码登录")
            .background(BILI_PINK())
            .foreground(Color {
                a: 255,
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            })
            .padding(16.0)
            .on_click(on_login),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Center)
    .vertical_alignment(VerticalAlignment::Center)
    .into()
}

/// 概览页：头像 + 身份 + 功能入口卡 + 设置。
/// 头像/身份卡可点 → 打开自己的 UP 主空间（与别人的空间复用同一组件）。
fn overview(
    acct: Resource<Option<LoginUser>>,
    on_logout: impl Fn() + Clone + 'static,
    on_open_settings: impl Fn() + Clone + 'static,
    on_navigate: impl Fn(MeView) + Clone + 'static,
    on_open_my_space: impl Fn() + Clone + 'static,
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
        hstack((
            text_block(user.as_ref().map(|u| u.uname.as_str()).unwrap_or("已登录"))
                .font_size(16.0)
                .bold()
                .foreground(TEXT_PRIMARY),
            caption("进入我的空间 ›").foreground(BILI_PINK()),
        ))
        .spacing(8.0),
        text_block("已通过扫码登录")
            .font_size(12.0)
            .foreground(TEXT_SECONDARY),
        button("退出登录")
            .foreground(TEXT_SECONDARY)
            .on_click(on_logout),
    ))
    .spacing(6.0)
    .horizontal_alignment(HorizontalAlignment::Center);

    // 身份卡（头像 + 昵称）：整卡可点 → 自己的 UP 主空间（PiliPlus 同款交互）
    let identity_card = border(hstack((avatar, identity)).spacing(16.0))
        .corner_radius(12.0)
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .padding(Thickness {
            left: 28.0,
            top: 18.0,
            right: 28.0,
            bottom: 18.0,
        })
        .on_tapped(on_open_my_space);

    let feature_cards = hstack((
        feature_card("⏱ 历史记录", "看过的视频", MeView::History, on_navigate.clone()),
        feature_card("⭐ 收藏", "我的收藏夹", MeView::Favorites, on_navigate.clone()),
        feature_card("📋 稍后再看", "稍后观看", MeView::ToView, on_navigate),
    ))
    .spacing(16.0);

    vstack((
        identity_card,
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
        .on_tapped(on_open_settings),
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

/// 子页顶部返回栏：‹ 返回按钮 + 标题（历史 / 收藏 / 稍后再看共用）
fn sub_header(title: &str, on_back: impl Fn() + Clone + 'static) -> Element {
    hstack((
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
        .on_tapped(on_back),
        text_block(title)
            .font_size(20.0)
            .bold()
            .foreground(TEXT_PRIMARY),
    ))
    .spacing(12.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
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
    let header = sub_header(title, on_back);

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

/// 视频卡片网格页骨架：返回栏 + 卡片网格（等高，首页卡片同款）。
/// 历史 / 收藏夹内视频 / 稍后再看 三个页面共用——卡片已在调用方构造好，
/// 本函数负责网格布局 + 空/错误/加载态 + 可选"加载更多"。
#[allow(clippy::too_many_arguments)]
fn card_page(
    title: &str,
    cols: usize,
    _cover_h: f64,
    cards: Vec<Element>,
    has_more: bool,
    empty_text: &str,
    error: Option<String>,
    is_loading: bool,
    on_back: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
    on_load_more: impl Fn() + Clone + 'static,
) -> Element {
    let header = sub_header(title, on_back);
    // 加载 / 错误 / 空 / 卡片网格
    let body: Element = if is_loading && cards.is_empty() {
        vstack((ProgressRing::indeterminate().width(40.0).height(40.0),))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    } else if let Some(err) = &error {
        vstack((
            text_block("加载失败").font_size(18.0).bold(),
            text_block(err).foreground(TEXT_SECONDARY).wrap(),
            button("重试").on_click(on_retry),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else if cards.is_empty() {
        vstack((text_block(empty_text).foreground(TEXT_SECONDARY),))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .into()
    } else {
        // 每个卡片必须显式设置 grid_column/grid_row：WinUI Grid 中未指定位置
        // 的子元素默认全落在 (0,0) 单元格 → 所有卡片重叠（"只剩一个 + 文字
        // 重影"的根因）。按 cols 列逐行排布。
        let rows = cards.len().div_ceil(cols);
        let grid_children: Vec<Element> = cards
            .into_iter()
            .enumerate()
            .map(|(i, card)| {
                // 卡片是 Element（上游 if-else 产物，类型不统一）：包一层 border
                // 获得 grid 位置修饰（新 reactor 只在具体控件类型上开放修饰）。
                border(card)
                    .grid_row((i / cols) as i32)
                    .grid_column((i % cols) as i32)
                    .into()
            })
            .collect();
        let grid_el = grid(grid_children)
            .columns(std::iter::repeat_n(GridLength::STAR, cols))
            .rows(std::iter::repeat_n(GridLength::Auto, rows.max(1)))
            .column_spacing(16.0)
            .row_spacing(16.0);
        let mut sections: Vec<Element> = vec![grid_el.into()];
        if has_more {
            sections.push(
                button("加载更多")
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .on_click(on_load_more)
                    .into(),
            );
        }
        vstack(sections)
            .spacing(16.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };

    scroll_viewer(vstack((header, body)).spacing(16.0))
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(20.0)
        .into()
}

/// 文本区固定高度（等高化）：标题(2行) + UP主 + 元信息行 + 间距。固定高度
/// 让所有卡片等高（grid 行高稳定、文字不重叠）——首页卡片的等高化方案。
const CARD_TEXT_AREA_H: f64 = 104.0;

/// 通用视频卡片（首页/历史/收藏/稍后再看统一）：纵向，封面上 / 文本下。
/// 封面 16:10 随列宽，底部可选观看进度条；文本区固定高度（等高化根治文字
/// 重叠）。`meta` 是文本区最后一行（粉色，如"🕐 今天 14:32" / "x播放 · 看到 y"），
/// `progress_ratio` 为封面底部进度条比例（0..=1，None = 不显示进度条）。
#[allow(clippy::too_many_arguments)]
fn video_card(
    bvid: String,
    title: &str,
    cover: &str,
    up_name: &str,
    duration_secs: u64,
    meta: &str,
    progress_ratio: Option<f64>,
    cover_h: f64,
    hovered: bool,
    on_open: impl Fn(String) + Clone + 'static,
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
    let cover_uri = crate::img_cache::display_uri(cover);

    // 封面（grid 叠放：灰底占位 + 图片 + 时长角标 + 底部观看进度条）
    let cover = grid((
        // 灰底占位：图片解码完成前显示（避免封面空白闪烁）
        border(Element::Empty)
            .background(Color {
                a: 255,
                r: 0x1F,
                g: 0x1F,
                b: 0x24,
            })
            .height(cover_h)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        Image::new_with_uri(cover_uri)
            .decode_width(320)
            .stretch(Stretch::UniformToFill)
            .height(cover_h)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        // 时长角标（右下角，黑色半透明）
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
    .horizontal_alignment(HorizontalAlignment::Stretch);
    // cover 是外层 Grid（具体类型）：match 两分支都保持 Grid——Some 分支
    // 包 border 让外层 cover 获得 grid 位置修饰（新 reactor 只在具体控件
    // 类型上开放 grid_row/grid_column）。
    let cover = match progress_ratio {
        Some(ratio) => grid((
            border(cover).grid_column(0).grid_row(0),
            // 观看进度条（封面底部，粉色填充比例）
            ProgressBar::new(ratio * 100.0)
                .range(0.0, 100.0)
                .height(4.0)
                .foreground(BILI_PINK())
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .vertical_alignment(VerticalAlignment::Bottom)
                .grid_column(0)
                .grid_row(0),
        ))
        .columns([GridLength::STAR])
        .rows([GridLength::STAR]),
        None => cover,
    };
    let cover = border(cover).corner_radius(8.0);

    // 文本区：固定高度（等高化，根治文字重叠）。标题(2行截断) + UP主 + 元信息
    let text_rows: Vec<Element> = vec![
        text_block(title)
            .font_size(15.0)
            .bold()
            .wrap()
            .max_lines(2)
            .text_trimming(TextTrimming::CharacterEllipsis)
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into(),
        text_block(up_name)
            .font_size(13.0)
            .foreground(TEXT_SECONDARY)
            .wrap()
            .max_lines(1)
            .text_trimming(TextTrimming::CharacterEllipsis)
            .into(),
        text_block(meta)
            .font_size(12.0)
            .foreground(BILI_PINK())
            .wrap()
            .max_lines(1)
            .text_trimming(TextTrimming::CharacterEllipsis)
            .into(),
    ];
    border(
        vstack((
            cover,
            vstack(text_rows)
                .spacing(4.0)
                .height(CARD_TEXT_AREA_H)
                .vertical_alignment(VerticalAlignment::Top)
                .horizontal_alignment(HorizontalAlignment::Stretch),
        ))
        .spacing(10.0)
        .padding(12.0),
    )
    .corner_radius(10.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(move || on_open(bvid.clone()))
    .on_pointer_entered(move |_info| on_enter())
    .on_pointer_exited(on_exit)
    .into()
}

/// 观看时间：今天/昨天显示"HH:MM"，更早显示"MM-DD HH:MM"（跨年带年份）。
/// 本地时区由 jiff 处理（与播放页 fmt_pubdate 一致，不写死 UTC 偏移）。
fn fmt_view_time(secs: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let today = now / 86_400;
    let day = secs / 86_400;
    // (年, 月, 日, 时, 分) 本地时区（jiff 的 year 为 i16、month/day 为 i8）
    let local = |s: u64| -> Option<(i32, u32, u32, u32, u32)> {
        let ts = jiff::Timestamp::from_second(s as i64).ok()?;
        let z = ts.to_zoned(jiff::tz::TimeZone::system());
        Some((
            z.date().year() as i32,
            z.date().month() as u32,
            z.date().day() as u32,
            z.time().hour() as u32,
            z.time().minute() as u32,
        ))
    };
    match (local(secs), local(now)) {
        (Some((y, m, d, h, mi)), Some((cy, _, _, _, _))) => {
            let hhmm = format!("{h:02}:{mi:02}");
            if day == today {
                format!("今天 {hhmm}")
            } else if day + 1 == today {
                format!("昨天 {hhmm}")
            } else if y == cy {
                format!("{m:02}-{d:02} {hhmm}")
            } else {
                format!("{y}-{m:02}-{d:02}")
            }
        }
        _ => String::new(),
    }
}

/// 视频行（封面 + 时长角标 + 标题 + 元信息；点击打开播放）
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
                    .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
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
    .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(on_open)
    .on_pointer_entered(move |_info| on_enter())
    .on_pointer_exited(on_exit)
    .into()
}


/// 细分隔线（收藏展开区与卡片网格之间）
fn divider_line() -> Element {
    border(Element::Empty)
        .height(1.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .background(Color {
            a: 28,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        })
        .into()
}