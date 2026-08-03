//! 搜索页：单列结果列表（封面 + 标题 + UP主/统计 + 标签摘要），滚动分页
//!
//! 数据流在 app.rs（hooks 固定序列），本模块为纯渲染函数。
//! 关键字高亮：reactor TextBlock 无富文本 Run，B站返回的
//! `<em class="keyword">` 标签已在 model 层剥离，标题整段显示。

use std::sync::{Arc, Mutex};

use windows_reactor::*;

use crate::model::{SearchResultItem, fmt_count, fmt_duration};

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
/// 列表项背景：全透明（亚克力背景透出），靠描边界定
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

/// 搜索页渲染
///
/// 纯渲染函数：无任何 hooks（hover 状态由 app.rs 固定 hook 序列持有）。
#[allow(clippy::too_many_arguments)]
pub fn search_ui(
    keyword: String,
    items: &[SearchResultItem],
    total: u64,
    page: u32,
    error: Option<String>,
    is_loading: bool,
    // 加载中共享状态：on_view_changed 只首次 mount 注册，须动态读 Arc 防分页连发
    is_loading_shared: Arc<Mutex<bool>>,
    on_open: impl Fn(String) + Clone + 'static,
    load_more: impl Fn() + Clone + 'static,
    hover: Option<usize>,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
) -> Element {

    // 首屏加载（无结果且无错误时）
    if items.is_empty() && error.is_none() {
        return vstack((
            ProgressRing::indeterminate().width(48.0).height(48.0),
            text_block("正在搜索…").foreground(TEXT_SECONDARY),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into();
    }

    // 首屏失败
    if items.is_empty() && let Some(err) = &error {
        return vstack((
            text_block("搜索失败").font_size(18.0).bold(),
            text_block(err).foreground(TEXT_SECONDARY).wrap(),
            button("重新搜索").on_click({
                let load_more = load_more.clone();
                move || load_more()
            }),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into();
    }

    // 空结果
    if items.is_empty() {
        return vstack((
            text_block("没有找到相关视频").font_size(18.0).bold(),
            text_block(format!("换个关键词试试“{keyword}”"))
                .foreground(TEXT_SECONDARY)
                .wrap(),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into();
    }

    // 结果头部
    let header = vstack((
        text_block(format!("“{keyword}” 的搜索结果"))
            .font_size(20.0)
            .bold()
            .foreground(TEXT_PRIMARY),
        text_block(format!("共 {} 条结果 · 第 {} 页", fmt_count(total), page))
            .font_size(12.0)
            .foreground(TEXT_SECONDARY),
    ))
    .spacing(4.0);

    // 结果列表
    let mut rows: Vec<Element> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let row = result_row(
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
        rows.push(row);
    }

    // 底部：加载中 / 加载更多提示
    let footer: Element = if is_loading {
        vstack((ProgressRing::indeterminate().width(24.0).height(24.0),))
            .horizontal_alignment(HorizontalAlignment::Center)
            .padding(12.0)
            .into()
    } else {
        text_block("没有更多了")
            .font_size(12.0)
            .foreground(TEXT_SECONDARY)
            .horizontal_alignment(HorizontalAlignment::Center)
            .padding(12.0)
            .into()
    };
    rows.push(footer);

    let list = vstack((header, vstack(rows).spacing(10.0)))
        .spacing(16.0)
        .horizontal_alignment(HorizontalAlignment::Stretch);

    scroll_viewer(list)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(20.0)
        .on_view_changed({
            let load_more = load_more.clone();
            let loading = is_loading_shared.clone();
            move |offset, scrollable| {
                if *loading.lock().unwrap() {
                    return;
                }
                if offset > 0.0 && scrollable > 0.0 && offset + 800.0 >= scrollable {
                    load_more();
                }
            }
        })
        .into()
}

/// 单条搜索结果（左封面 + 右侧信息；hover 变粉提示可点）
fn result_row(
    item: &SearchResultItem,
    on_open: impl Fn(String) + Clone + 'static,
    hovered: bool,
    on_enter: impl Fn() + Clone + 'static,
    on_exit: impl Fn() + Clone + 'static,
) -> Element {
    let bvid = item.bvid.clone();
    let duration = fmt_duration(item.duration_secs);
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };

    // 封面 + 时长角标（右下角黑色半透明）
    // 优先读本地磁盘缓存（搜索时已 ensure_cached 预下载），避免重复走网络。
    let cover_uri = crate::img_cache::local_uri(&item.cover)
        .unwrap_or_else(|| item.cover.clone());
    let cover: Element = grid((
        Image::new_with_uri(cover_uri)
            .decode_width(480)
            .stretch(Stretch::UniformToFill)
            .width(168.0)
            .height(96.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch),
        border(
            text_block(&duration).font_size(11.0).foreground(white),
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
    ))
    .width(168.0)
    .height(96.0)
    .into();
    let cover = border(cover).corner_radius(6.0);

    // 元信息行：UP主 · 播放 · 弹幕 · 分区 · 时间
    let meta = format!(
        "{} · {}播放 · {}弹幕 · {} · {}",
        item.up_name,
        fmt_count(item.view),
        fmt_count(item.danmaku),
        item.typename,
        fmt_relative(item.pubdate_secs),
    );

    // 标签摘要（可能为空，空则不显示）
    let tag_line = if item.tag.is_empty() {
        Vec::new()
    } else {
        vec![text_block(&item.tag)
            .font_size(12.0)
            .foreground(TEXT_SECONDARY)
            .wrap()
            .into()]
    };

    let info = vstack(
        vec![
            text_block(&item.title)
                .font_size(15.0)
                .bold()
                .wrap()
                .foreground(if hovered { BILI_PINK } else { TEXT_PRIMARY })
                .into(),
            text_block(&meta)
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .into(),
        ]
        .into_iter()
        .chain(tag_line)
        .collect::<Vec<Element>>(),
    )
    .spacing(6.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    border(
        hstack((cover, info))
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

/// 时间戳 → 相对时间（"今天" / "x天前" / "x个月前" / "x年前"）
fn fmt_relative(secs: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let diff = now.saturating_sub(secs);
    let days = diff / 86_400;
    if days == 0 {
        "今天".to_string()
    } else if days < 30 {
        format!("{days}天前")
    } else if days < 365 {
        format!("{}个月前", days / 30)
    } else {
        format!("{}年前", days / 365)
    }
}
