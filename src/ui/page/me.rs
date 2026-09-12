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
use crate::api::auth::LoginUser;
use crate::ui::kit;

#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::prefs::theme::accent()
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
/// 卡片背景：全透明（材质透出），靠描边界定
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
    // 登录态由 app.rs 传入已就绪的值（None = 尚未就绪），本组件只负责渲染。
    acct: Option<LoginUser>,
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
) -> View {
    // 未登录：任何视图都显示登录引导
    if !logged_in {
        return login_prompt(on_login);
    }

    // 卡片事件回调。注意：`me_ui` 由 app.rs 的 `Route::Me` 直接调用，是**活的入口**
    // （此前这里写成"me_ui 当前没有调用方"，与事实相反，已订正）；`private_tabs`
    // 则由 up_window 的内嵌空间视图调用，两条路径都在用。
    // 这里就地构建一次性 handlers——它不缓存，因此命中不了 `can_skip_update`。
    // 若卡片列表成为重渲染热点，应改为由 app.rs 注入按 bvid 缓存的 handlers
    // （同 private_tabs 的写法），否则会一直背着"每次渲染重建闭包"的开销。
    // hover 语义在本入口仍是索引（folder_row 在用），video_card 的 hover
    // 高亮因此不随指针变化——dead code，不做进一步改造。
    let handlers = {
        let on_open = on_open.clone();
        move |bvid: &str| -> crate::ui::page::home::CardHandlers {
            let id = bvid.to_string();
            let open = on_open.clone();
            let tapped = Callback::<()>::new(move |()| open(id.clone()));
            let entered = Callback::<PointerEventInfo>::new(move |_| {});
            let exited = Callback::<()>::new(move |()| {});
            (tapped, entered, exited)
        }
    };

    match &view {
        MeView::Overview => {
            overview(acct, on_logout, on_open_settings, on_navigate, on_open_my_space)
        }
        MeView::History => {
            // 观看时间格式化上下文：时区对象与"现在"每帧只算一次（见 `ViewClock`）
            let clock = ViewClock::new();
            let cards = history
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    let progress_ratio = if h.duration_secs > 0 {
                        Some((h.progress_secs as f64 / h.duration_secs as f64).clamp(0.0, 1.0))
                    } else {
                        None
                    };
                    let meta = format!("🕐 {}", fmt_view_time(h.view_at, &clock));
                    (
                        // key 必须唯一：B 站游标历史是**按分 P** 记录的（同一稿件看过
                        // 两个分 P 就是两条同 bvid 的记录），`HistoryItemModel` 又没保留
                        // cid/part 可用于区分；直接拿 bvid 当 key 会撞上 reactor 的
                        // `DuplicateKey` → 整帧渲染命令被丢弃（列表空白/残留，两张卡标题
                        // 还完全相同）。带序号兜底，写法与 search.rs 的 `{bvid}-{i}` 一致。
                        format!("{}-{}", h.bvid, i),
                        video_card(
                            &h.bvid,
                            &h.title,
                            &h.cover,
                            &h.up_name,
                            h.duration_secs as u64,
                            &meta,
                            progress_ratio,
                            history_cover_h,
                            hover == Some(i),
                            handlers(&h.bvid),
                        ),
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
                    (
                        format!("fav-{}", f.id),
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
                        ),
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
                    (
                        // 同一收藏夹理论上不该重复，但 key 撞车会让整帧渲染被丢弃
                        // （不是"少一张卡"这么轻），统一带序号兜底（同 search.rs）。
                        format!("{}-{}", v.bvid, i),
                        video_card(
                            &v.bvid,
                            &v.title,
                            &v.cover,
                            &v.up_name,
                            v.duration_secs as u64,
                            &meta,
                            None,
                            history_cover_h,
                            hover == Some(i),
                            handlers(&v.bvid),
                        ),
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
                    (
                        // key 必须唯一（同历史：bvid 重复会触发 `DuplicateKey` 丢整帧）
                        format!("{}-{}", t.bvid, i),
                        video_card(
                            &t.bvid,
                            &t.title,
                            &t.cover,
                            &t.up_name,
                            t.duration_secs as u64,
                            &meta,
                            progress_ratio,
                            history_cover_h,
                            hover == Some(i),
                            handlers(&t.bvid),
                        ),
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
// 三条列表一律传切片（&[...]）而非 Vec：调用方（app.rs 渲染路径）因此可
// 以持锁借用，避免每次重渲染把整表连同全部 String 深拷贝一遍（hover /
// 每秒 FPS / resize 都会高频触发 app() 重渲染）。
pub fn private_tabs(
    history: &[HistoryItemModel],
    history_has_more: bool,
    on_load_more: impl Fn() + Clone + 'static,
    folders: &[FavFolderModel],
    toview: &[ToViewItemModel],
    error: &Option<String>,
    is_loading: bool,
    // hover 用 bvid（稳定标识）而非全局索引：索引随分页追加/列表刷新而漂移，
    // 缓存的卡片回调也会跟着失效（首页同款教训）。
    hover: Option<String>,
    set_hover: impl Fn(Option<String>) + Clone + 'static,
    // 卡片事件回调按 bvid 缓存（缓存表由 app.rs 持有并跨渲染存活）。
    // 点击打开播放窗口的逻辑一并收进这里的 `tapped`，因此不再单传 `on_open`。
    handlers: impl Fn(&str) -> crate::ui::page::home::CardHandlers + Clone + 'static,
    on_open_folder: impl Fn(u64, String) + Clone + 'static,
    cols: usize,
    cover_h: f64,
    // 收藏夹展开：当前展开的收藏夹 media_id（0=未展开）+ 其视频 + 加载态
    fav_open_id: u64,
    fav_videos: &[FavVideoModel],
    fav_loading: bool,
) -> Vec<(String, View)> {
    let err_note = move || -> View {
        match error {
            Some(e) => kit::caption(format!("加载失败：{e}"))
                .foreground(TEXT_SECONDARY)
                .into(),
            None => View::empty(),
        }
    };
    // 卡片网格：新版 `children()` 只接受静态形状（元组 / 定长数组），动态列表
    // 一律走 `keyed_children`，key 用调用方给的稳定标识（bvid / fav-{id}）。
    let grid_of = |cards: Vec<(String, View)>| -> View {
        let rows = cards.len().div_ceil(cols);
        Grid::new()
            .columns(std::iter::repeat_n(GridLength::STAR, cols))
            .rows(std::iter::repeat_n(GridLength::Auto, rows.max(1)))
            .column_spacing(16.0)
            .row_spacing(16.0)
            .keyed_children(cards.into_iter().enumerate().map(|(i, (key, card))| {
                KeyedView::new(
                    key,
                    // 卡片是 View（上游 if-else 产物，类型不统一）：包一层 border
                    // 获得 grid 位置修饰（新 reactor 只在具体控件类型上开放修饰）。
                    Border::new()
                        .grid_row((i / cols) as i32)
                        .grid_column((i % cols) as i32)
                        .content(card),
                )
            }))
    };
    let loading_row = move || -> View {
        if is_loading {
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(6.0)
                .children((
                    ProgressRing::new()
                        .is_active(true)
                        .is_indeterminate(true)
                        .width(12.0)
                        .height(12.0),
                    kit::caption("加载中…").foreground(TEXT_SECONDARY),
                ))
        } else {
            View::empty()
        }
    };

    // —— 历史 ——
    let history_tab: View = if history.is_empty() {
        StackPanel::new().spacing(8.0).children((
            err_note(),
            kit::caption("还没有观看记录").foreground(TEXT_SECONDARY),
        ))
    } else {
        // 观看时间格式化上下文（时区 + "现在"）：每帧只算一次，循环里逐卡复用
        let clock = ViewClock::new();
        let cards: Vec<(String, View)> = history
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let progress_ratio = if h.duration_secs > 0 {
                    Some((h.progress_secs as f64 / h.duration_secs as f64).clamp(0.0, 1.0))
                } else {
                    None
                };
                let meta = format!("🕐 {}", fmt_view_time(h.view_at, &clock));
                (
                    // key 必须唯一：B 站游标历史是按**分 P** 记录的（同一稿件看过两个
                    // 分 P 就是两条同 bvid 的记录），model 里没有 cid/part 可区分；
                    // bvid 撞车会让 reactor 直接丢整帧渲染命令（`DuplicateKey`：页面
                    // 空白/残留）。带序号兜底，与 search.rs 的 `{bvid}-{i}` 写法一致。
                    format!("{}-{}", h.bvid, i),
                    video_card(
                        &h.bvid,
                        &h.title,
                        &h.cover,
                        &h.up_name,
                        h.duration_secs as u64,
                        &meta,
                        progress_ratio,
                        cover_h,
                        hover.as_deref() == Some(h.bvid.as_str()),
                        handlers(&h.bvid),
                    ),
                )
            })
            .collect();
        let mut sections: Vec<(String, View)> = vec![("grid".to_string(), grid_of(cards))];
        // 列表非空时也要有错误出口：此前 `err_note` 只挂在"空列表"分支上，
        // "加载更多"失败后整页没有任何提示，用户只能看着按钮发呆。
        sections.push(("err".to_string(), err_note()));
        if history_has_more {
            sections.push((
                "load-more".to_string(),
                // `Button::content()` 返回 `View`：所有属性/事件必须在 content 之前挂
                Button::new()
                    // is_loading 期间禁用：否则连点会重复触发 on_load_more
                    // （app.rs 侧 me_history_more 重复递增 → 同一游标被追加多次）
                    .is_enabled(!is_loading)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .on_click(on_load_more)
                    .content("加载更多"),
            ));
        }
        sections.push(("loading".to_string(), loading_row()));
        StackPanel::new()
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(sections.into_iter().map(|(k, v)| KeyedView::new(k, v)))
    };

    // —— 收藏夹：大卡片（合集卡同款形式，横向排列自动换行）+ 点击展开该夹视频 ——
    let folder_card = |f: &FavFolderModel, _idx: usize, card_cover_h: f64| -> View {
        let selected = fav_open_id == f.id;
        // 收藏夹 hover 用稳定 id 键（fav-{id}），与视频卡 bvid 键不冲突：
        // 此前这里的 hover 跟的是闭包形参 `idx`（位置索引），在收藏夹列表重排/
        // 跨页追加后会漂移，导致 hover 高亮错位。
        let hid = format!("fav-{}", f.id);
        Border::new()
            .corner_radius(10.0)
            .background(CARD_BG)
            .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
            .border_thickness(Thickness::uniform(if selected { 2.0 } else { 1.0 }))
            // 整卡点击 → 展开/收起该收藏夹。用 `on_tapped`（Tapped 路由事件：
            // 按下与抬起都在同一元素内才算点击），拖动后抬起不触发。
            .on_tapped({
                let on = on_open_folder.clone();
                let id = f.id;
                let title = f.title.clone();
                move || on(id, title.clone())
            })
            .on_pointer_entered({
                let set = set_hover.clone();
                let hid = hid.clone();
                move |_info: PointerEventInfo| set(Some(hid.clone()))
            })
            // `on_pointer_exited` 的载荷是 `PointerEventInfo`：本处只关心"离开"。
            .on_pointer_exited({
                let set = set_hover.clone();
                move |_info: PointerEventInfo| set(None)
            })
            .content(
                // 内边距由 StackPanel 自己承担（`StackPanel::padding`）。
                StackPanel::new().spacing(6.0).padding(10.0).children((
                    // "封面"区：粉色浅底 + 大图标居中（收藏夹无封面字段）
                    Border::new()
                        .background(Color {
                            a: 40,
                            r: 0xFB,
                            g: 0x72,
                            b: 0x99,
                        })
                        .height(card_cover_h)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .content(
                            kit::text_block("📁")
                                .font_size(44.0)
                                .horizontal_alignment(HorizontalAlignment::Center)
                                .vertical_alignment(VerticalAlignment::Center),
                        ),
                    kit::text_block(&f.title)
                        .font_size(13.0)
                        .font_weight(FontWeight::BOLD)
                        .text_wrapping(TextWrapping::Wrap)
                        .max_lines(1)
                        .text_trimming(TextTrimming::CharacterEllipsis)
                        .foreground(if selected || hover.as_deref() == Some(hid.as_str()) {
                            BILI_PINK()
                        } else {
                            TEXT_PRIMARY
                        }),
                    kit::caption(format!(
                        "{} 个视频{}",
                        f.media_count,
                        if selected { " · 已展开" } else { "" }
                    ))
                    .foreground(TEXT_SECONDARY),
                )),
            )
    };
    let fav_tab: View = if folders.is_empty() {
        StackPanel::new().spacing(8.0).children((
            err_note(),
            kit::caption("还没有收藏夹").foreground(TEXT_SECONDARY),
        ))
    } else {
        let cards: Vec<(String, View)> = folders
            .iter()
            .enumerate()
            .map(|(i, f)| (format!("fav-{}", f.id), folder_card(f, i, 90.0)))
            .collect();
        let rows = cards.len().div_ceil(cols);
        let mut sections: Vec<(String, View)> = vec![(
            "folders".to_string(),
            Grid::new()
                .columns(std::iter::repeat_n(GridLength::STAR, cols))
                .rows(std::iter::repeat_n(GridLength::Auto, rows.max(1)))
                .column_spacing(16.0)
                .row_spacing(16.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(cards.into_iter().enumerate().map(|(i, (key, el))| {
                    KeyedView::new(
                        key,
                        Border::new()
                            .grid_row((i / cols) as i32)
                            .grid_column((i % cols) as i32)
                            .content(el),
                    )
                })),
        )];
        // 列表非空也要能看到错误（同历史：错误只挂在空列表分支上会彻底失声）
        sections.push(("err".to_string(), err_note()));
        // 展开区：选中收藏夹的视频（懒加载由 app.rs effect 驱动）
        if fav_open_id != 0 {
            let detail: View = if fav_loading && fav_videos.is_empty() {
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .children((
                        ProgressRing::new()
                            .is_active(true)
                            .is_indeterminate(true)
                            .width(14.0)
                            .height(14.0),
                        kit::caption("加载收藏夹视频…").foreground(TEXT_SECONDARY),
                    ))
            } else if fav_videos.is_empty() {
                kit::caption("该收藏夹还没有视频")
                    .foreground(TEXT_SECONDARY)
                    .into()
            } else {
                // hover 改按 bvid 判断后，"收藏视频用 1000+i、历史用 i" 的索引
                // 偏移 hack 不再需要——两者共用同一份 bvid 键空间也不冲突。
                let vcards: Vec<(String, View)> = fav_videos
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let meta = format!("{}播放", fmt_count(v.view));
                        (
                            // key 必须唯一（同历史：bvid 重复 → `DuplicateKey` 丢整帧）
                            format!("{}-{}", v.bvid, i),
                            video_card(
                                &v.bvid,
                                &v.title,
                                &v.cover,
                                &v.up_name,
                                v.duration_secs as u64,
                                &meta,
                                None,
                                cover_h,
                                hover.as_deref() == Some(v.bvid.as_str()),
                                handlers(&v.bvid),
                            ),
                        )
                    })
                    .collect();
                grid_of(vcards)
            };
            sections.push(("divider".to_string(), divider_line()));
            sections.push(("detail".to_string(), detail));
        }
        StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(sections.into_iter().map(|(k, v)| KeyedView::new(k, v)))
    };

    // —— 稍后再看 ——
    let toview_tab: View = if toview.is_empty() {
        StackPanel::new().spacing(8.0).children((
            err_note(),
            kit::caption("稍后再看还是空的").foreground(TEXT_SECONDARY),
        ))
    } else {
        let cards: Vec<(String, View)> = toview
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
                (
                    // key 必须唯一（同历史：bvid 重复 → `DuplicateKey` 丢整帧）
                    format!("{}-{}", t.bvid, i),
                    video_card(
                        &t.bvid,
                        &t.title,
                        &t.cover,
                        &t.up_name,
                        t.duration_secs as u64,
                        &meta,
                        progress_ratio,
                        cover_h,
                        hover.as_deref() == Some(t.bvid.as_str()),
                        handlers(&t.bvid),
                    ),
                )
            })
            .collect();
        StackPanel::new()
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            // 错误行与卡片网格并存（列表非空时错误此前完全不可见）
            .children((grid_of(cards), err_note(), loading_row()))
    };

    vec![
        ("历史".to_string(), history_tab),
        ("收藏".to_string(), fav_tab),
        ("稍后".to_string(), toview_tab),
    ]
}

/// 未登录引导（居中）
pub fn login_prompt(on_login: impl Fn() + Clone + 'static) -> View {
    StackPanel::new()
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            kit::text_block("登录后同步你的收藏、历史与稍后再看")
                .font_size(16.0)
                .foreground(TEXT_PRIMARY),
            // `Button::content()` 返回 `View`：所有属性/事件必须在 content 之前挂
            Button::new()
                .horizontal_alignment(HorizontalAlignment::Center)
                .background(BILI_PINK())
                .foreground(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                })
                .padding(16.0)
                .on_click(on_login)
                .content("扫码登录"),
        ))
}

/// 概览页：头像 + 身份 + 功能入口卡 + 设置。
/// 头像/身份卡可点 → 打开自己的 UP 主空间（与别人的空间复用同一组件）。
fn overview(
    acct: Option<LoginUser>,
    on_logout: impl Fn() + Clone + 'static,
    on_open_settings: impl Fn() + Clone + 'static,
    on_navigate: impl Fn(MeView) + Clone + 'static,
    on_open_my_space: impl Fn() + Clone + 'static,
) -> View {
    // `Resource<T>` 已移除：app.rs 直接传入已就绪的登录态（未就绪即 None）
    let user = acct;
    let avatar: View = match &user {
        Some(u) if !u.face.is_empty() => Border::new().corner_radius(32.0).content(
            // 按 96px 宽解码（显示 64px）：全尺寸解码浪费 100 倍以上
            Image::new()
                .source(u.face.clone())
                .unwrap_or_else(|_| Image::new())
                .decode_width(96)
                .stretch(Stretch::UniformToFill)
                .width(64.0)
                .height(64.0),
        ),
        _ => Border::new()
            .width(64.0)
            .height(64.0)
            .background(Color {
                a: 120,
                r: 0xA2,
                g: 0xA7,
                b: 0xB0,
            })
            .corner_radius(32.0)
            .content(View::empty()),
    };

    let identity = StackPanel::new()
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .children((
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children((
                    kit::text_block(user.as_ref().map(|u| u.uname.as_str()).unwrap_or("已登录"))
                        .font_size(16.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(TEXT_PRIMARY),
                    kit::caption("进入我的空间 ›").foreground(BILI_PINK()),
                )),
            kit::text_block("已通过扫码登录")
                .font_size(12.0)
                .foreground(TEXT_SECONDARY),
            Button::new()
                .foreground(TEXT_SECONDARY)
                .on_click(on_logout)
                .content("退出登录"),
        ));

    // 身份卡（头像 + 昵称）：整卡可点 → 自己的 UP 主空间（PiliPlus 同款交互）
    let identity_card = Border::new()
        .corner_radius(12.0)
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .padding(Thickness::new(28.0, 18.0, 28.0, 18.0))
        // 整卡点击 → 自己的 UP 主空间（Tapped：按下与抬起同一元素内才算点击）
        .on_tapped(move || on_open_my_space())
        .content(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(16.0)
                .children((avatar, identity)),
        );

    let feature_cards = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(16.0)
        .children((
            feature_card("⏱ 历史记录", "看过的视频", MeView::History, on_navigate.clone()),
            feature_card("⭐ 收藏", "我的收藏夹", MeView::Favorites, on_navigate.clone()),
            feature_card("📋 稍后再看", "稍后观看", MeView::ToView, on_navigate),
        ));

    // 整个"我的"页面 = **一个** UP 空间（自己）视图：资料行 + tab 行 + 内容网格。
    //
    // 这里此前还叠了"身份卡 + 功能入口卡 + 设置卡"三块旧版布局，结果是两套页面
    // 上下拼在一起（用户直接否掉："你就把这两个页面直接拼接在这里面"）。正确做法
    // 是复用 `UpWindow` 的内嵌模式（`embedded: true`：跳过窗口装饰），由它自己渲染
    // 资料行（含右上角"退出登录"）与 投稿/合集/动态 等内容 tab，历史/收藏/稍后再看
    // 作为自己空间特有的 tab 也在它内部渲染 —— 调用方只负责给这一个组件让出空间。
    // 保留这两个已构建的旧版块只为消化掉 `on_logout` / `on_open_settings` /
    // `on_navigate` 这几个入参（app.rs 的调用点保持不动）；整页渲染已全部交给
    // 空间视图（资料行 + tab + 内容），它们不参与布局。
    let _ = (&identity_card, &feature_cards, &on_open_settings);
    match user.as_ref() {
        Some(u) => View::component::<crate::window::up::UpWindow>(crate::window::up::UpInput {
            mid: u.mid,
            embedded: true,
        }),
        // 未登录：登录引导（点击弹登录窗，密码 / 扫码二选一）
        None => identity_card,
    }
}

/// 概览功能入口卡（点击切换到对应子视图）
fn feature_card(
    title: &str,
    subtitle: &str,
    view: MeView,
    on_navigate: impl Fn(MeView) + Clone + 'static,
) -> View {
    Border::new()
        .corner_radius(10.0)
        .background(CARD_BG)
        .border_brush(CARD_BORDER)
        .border_thickness(Thickness::uniform(1.0))
        .padding(24.0)
        // 入口卡点击 → 切换子视图（Tapped：按下与抬起同一元素内才算点击）
        .on_tapped(move || on_navigate(view.clone()))
        .content(
            StackPanel::new()
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .children((
                    kit::text_block(title)
                        .font_size(14.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(TEXT_PRIMARY),
                    kit::caption(subtitle).foreground(TEXT_SECONDARY),
                )),
        )
}

/// 子页顶部返回栏：‹ 返回按钮 + 标题（历史 / 收藏 / 稍后再看共用）
fn sub_header(title: &str, on_back: impl Fn() + Clone + 'static) -> View {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            Border::new()
                .background(CARD_BG)
                .border_brush(CARD_BORDER)
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(16.0)
                .width(32.0)
                .height(32.0)
                // 返回按钮点击（Tapped：按下与抬起同一元素内才算点击）
                .on_tapped(move || on_back())
                .content(
                    kit::text_block("‹")
                        .font_size(20.0)
                        .foreground(TEXT_PRIMARY)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                ),
            kit::text_block(title)
                .font_size(20.0)
                .font_weight(FontWeight::BOLD)
                .foreground(TEXT_PRIMARY),
        ))
}

/// 子页骨架：顶部返回 + 标题 + 列表（scroll_viewer），含加载/空/错误态
fn sub_page(
    title: &str,
    rows: Vec<(String, View)>,
    empty_text: &str,
    error: Option<String>,
    is_loading: bool,
    on_back: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
) -> View {
    let header = sub_header(title, on_back);

    // 加载 / 错误 / 空 / 列表
    let body: View = if is_loading && rows.is_empty() {
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(40.0)
                    .height(40.0),
            )
    } else if let Some(err) = &error {
        StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                kit::text_block("加载失败")
                    .font_size(18.0)
                    .font_weight(FontWeight::BOLD),
                kit::text_block(err)
                    .foreground(TEXT_SECONDARY)
                    .text_wrapping(TextWrapping::Wrap),
                Button::new()
                    .on_click({
                        let on_retry = on_retry.clone();
                        move || on_retry()
                    })
                    .content("重试"),
            ))
    } else if rows.is_empty() {
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(kit::text_block(empty_text).foreground(TEXT_SECONDARY))
    } else {
        StackPanel::new()
            .spacing(10.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(rows.into_iter().map(|(k, v)| KeyedView::new(k, v)))
    };

    // ScrollViewer 没有 padding：整页内边距由外层 Border 提供
    Border::new().padding(20.0).content(
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .content(StackPanel::new().spacing(16.0).children((header, body))),
    )
}

/// 视频卡片网格页骨架：返回栏 + 卡片网格（等高，首页卡片同款）。
/// 历史 / 收藏夹内视频 / 稍后再看 三个页面共用——卡片已在调用方构造好，
/// 本函数负责网格布局 + 空/错误/加载态 + 可选"加载更多"。
#[allow(clippy::too_many_arguments)]
fn card_page(
    title: &str,
    cols: usize,
    _cover_h: f64,
    cards: Vec<(String, View)>,
    has_more: bool,
    empty_text: &str,
    error: Option<String>,
    is_loading: bool,
    on_back: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
    on_load_more: impl Fn() + Clone + 'static,
) -> View {
    let header = sub_header(title, on_back);
    // 加载 / 错误 / 空 / 卡片网格
    let body: View = if is_loading && cards.is_empty() {
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(40.0)
                    .height(40.0),
            )
    } else if let Some(err) = &error {
        StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((
                kit::text_block("加载失败")
                    .font_size(18.0)
                    .font_weight(FontWeight::BOLD),
                kit::text_block(err)
                    .foreground(TEXT_SECONDARY)
                    .text_wrapping(TextWrapping::Wrap),
                Button::new().on_click(on_retry).content("重试"),
            ))
    } else if cards.is_empty() {
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(kit::text_block(empty_text).foreground(TEXT_SECONDARY))
    } else {
        // 每个卡片必须显式设置 grid_column/grid_row：WinUI Grid 中未指定位置
        // 的子元素默认全落在 (0,0) 单元格 → 所有卡片重叠（"只剩一个 + 文字
        // 重影"的根因）。按 cols 列逐行排布。
        let rows = cards.len().div_ceil(cols);
        let grid_el = Grid::new()
            .columns(std::iter::repeat_n(GridLength::STAR, cols))
            .rows(std::iter::repeat_n(GridLength::Auto, rows.max(1)))
            .column_spacing(16.0)
            .row_spacing(16.0)
            .keyed_children(cards.into_iter().enumerate().map(|(i, (key, card))| {
                // 卡片是 View（上游 if-else 产物，类型不统一）：包一层 border
                // 获得 grid 位置修饰（新 reactor 只在具体控件类型上开放修饰）。
                KeyedView::new(
                    key,
                    Border::new()
                        .grid_row((i / cols) as i32)
                        .grid_column((i % cols) as i32)
                        .content(card),
                )
            }));
        let mut sections: Vec<(String, View)> = vec![("grid".to_string(), grid_el)];
        if has_more {
            sections.push((
                "load-more".to_string(),
                // `Button::content()` 返回 `View`：所有属性/事件必须在 content 之前挂
                Button::new()
                    // 加载中禁用：否则连点会重复触发 on_load_more（app.rs 侧
                    // me_history_more 重复递增 → 同一游标被追加多次）
                    .is_enabled(!is_loading)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .on_click(on_load_more)
                    .content("加载更多"),
            ));
        }
        StackPanel::new()
            .spacing(16.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(sections.into_iter().map(|(k, v)| KeyedView::new(k, v)))
    };

    // ScrollViewer 没有 padding：整页内边距由外层 Border 提供
    Border::new().padding(20.0).content(
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .content(StackPanel::new().spacing(16.0).children((header, body))),
    )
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
    bvid: &str,
    title: &str,
    cover: &str,
    up_name: &str,
    duration_secs: u64,
    meta: &str,
    progress_ratio: Option<f64>,
    cover_h: f64,
    hovered: bool,
    // 卡片事件回调（tapped / entered / exited）。由调用方按 bvid 缓存为稳定
    // `Callback`（`Callback` 的 PartialEq 是 `Arc::ptr_eq`）→ 重渲染时未变化
    // 的卡片命中 `can_skip_update`，跳过 diff 与事件重挂。此前每张卡每次渲染
    // 都新建三个闭包（几百张卡 = 几百次闭包分配 + 事件重挂），是历史/稍后再看
    // 页滚动与 hover 掉帧的主因之一（首页 feed_card 同款做法）。
    handlers: crate::ui::page::home::CardHandlers,
) -> View {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let duration = fmt_duration(duration_secs);
    let cover_uri = crate::core::image_cache::display_uri(cover);
    // 稳定 key（bvid）改由调用方交给 `keyed_children`（新版没有 `.with_key`），
    // 因此函数体内不再直接使用 bvid。
    let _ = bvid;

    // 封面（grid 叠放：灰底占位 + 图片 + 时长角标 + 底部观看进度条）
    let cover = Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            // 灰底占位：图片解码完成前显示（避免封面空白闪烁）
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0x1F,
                    g: 0x1F,
                    b: 0x24,
                })
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(View::empty()),
            // `Image::source` 返回 `Result`（URI 校验可能失败）：失败时回退为空
            // Image，只留灰底占位，不让整张卡片渲染失败。`decode_width` 限制解码
            // 宽度，避免按原始分辨率解码整张封面。
            Image::new()
                .source(cover_uri)
                .unwrap_or_else(|_| Image::new())
                .decode_width(320)
                .stretch(Stretch::UniformToFill)
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch),
            // 时长角标（右下角，黑色半透明）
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
                .content(kit::text_block(&duration).font_size(11.0).foreground(white)),
        ));
    // cover 是外层 Grid（具体类型）：match 两分支都保持 Grid——Some 分支
    // 包 border 让外层 cover 获得 grid 位置修饰（新 reactor 只在具体控件
    // 类型上开放 grid_row/grid_column）。
    let cover = match progress_ratio {
        Some(ratio) => Grid::new()
            .columns([GridLength::STAR])
            .rows([GridLength::STAR])
            .children((
                Border::new().grid_column(0).grid_row(0).content(cover),
                // 观看进度条（封面底部，粉色填充比例）
                Border::new()
                    .grid_column(0)
                    .grid_row(0)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .content(
                        ProgressBar::new()
                            .minimum(0.0)
                            .maximum(100.0)
                            .value(ratio * 100.0)
                            .foreground(BILI_PINK())
                            .height(4.0)
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .vertical_alignment(VerticalAlignment::Bottom),
                    ),
            )),
        None => cover,
    };
    let cover = Border::new().corner_radius(8.0).content(cover);

    let (tapped, entered, exited) = handlers;
    Border::new()
        .corner_radius(10.0)
        .background(CARD_BG)
        .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
        .border_thickness(Thickness::uniform(1.0))
        // 卡片点击 → 打开详情。用 `on_tapped`（Tapped 路由事件：按下与抬起都在
        // 同一元素内才算点击），在卡片上拖动后抬起不触发。`tapped` / `entered` /
        // `exited` 是按 bvid 缓存的同一个 `Callback`（Clone 只加一次 Arc 引用），
        // 直接透传即可命中 `can_skip_update`；只有 `exited` 需要适配载荷（app.rs
        // 约定收 `Callback<()>`，而 `on_pointer_exited` 的载荷是 `PointerEventInfo`）。
        .on_tapped(tapped)
        .on_pointer_entered(entered)
        .on_pointer_exited(move |_info: PointerEventInfo| {
            exited.call(());
        })
        .content(
            // 卡片内边距由 StackPanel 自己承担（`StackPanel::padding`）
            StackPanel::new().spacing(10.0).padding(12.0).children((
                cover,
                // 文本区：固定高度（等高化，根治文字重叠）。标题(2行截断) + UP主 + 元信息
                StackPanel::new()
                    .spacing(4.0)
                    .height(CARD_TEXT_AREA_H)
                    .vertical_alignment(VerticalAlignment::Top)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .children((
                        kit::text_block(title)
                            .font_size(15.0)
                            .font_weight(FontWeight::BOLD)
                            .text_wrapping(TextWrapping::Wrap)
                            .max_lines(2)
                            .text_trimming(TextTrimming::CharacterEllipsis)
                            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
                        kit::text_block(up_name)
                            .font_size(13.0)
                            .foreground(TEXT_SECONDARY)
                            .text_wrapping(TextWrapping::Wrap)
                            .max_lines(1)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                        kit::text_block(meta)
                            .font_size(12.0)
                            .foreground(BILI_PINK())
                            .text_wrapping(TextWrapping::Wrap)
                            .max_lines(1)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                    )),
            )),
        )
}

/// 观看时间格式化所需的"时间上下文"：本地时区对象 + "现在"的本地时间。
///
/// `view()` 每次状态变化都完整重跑（hover 划过每张卡都会触发一次），历史又能
/// 分页到 200 条 —— 原先每张卡各自 `TimeZone::system()` + 两次 `to_zoned`（外加
/// 一次 `SystemTime::now()`），一帧就是数百次时区转换压在 UI 线程上。把时区与
/// "现在"提到循环外只算一次，逐卡复用（每卡只剩 1 次 `to_zoned`）。
struct ViewClock {
    /// 系统本地时区（jiff 的 `TimeZone` 内部是 Arc，clone 只加引用计数）
    tz: jiff::tz::TimeZone,
    /// 当前时间（秒）所在的 UTC 天序号（沿用原实现的"今天/昨天"判定口径）
    today: u64,
    /// "现在"所在年份（本地时区；跨年时用来决定要不要显示年份）
    now_year: Option<i32>,
}

impl ViewClock {
    fn new() -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let tz = jiff::tz::TimeZone::system();
        Self {
            now_year: local_parts(now, &tz).map(|(y, _, _, _, _)| y),
            today: now / 86_400,
            tz,
        }
    }
}

/// 秒级时间戳 → 本地时区的 (年, 月, 日, 时, 分)
/// （jiff 的 year 为 i16、month/day/hour/minute 为 i8，统一转成 i32/u32 便于格式化）
fn local_parts(secs: u64, tz: &jiff::tz::TimeZone) -> Option<(i32, u32, u32, u32, u32)> {
    let ts = jiff::Timestamp::from_second(secs as i64).ok()?;
    let z = ts.to_zoned(tz.clone());
    Some((
        z.date().year() as i32,
        z.date().month() as u32,
        z.date().day() as u32,
        z.time().hour() as u32,
        z.time().minute() as u32,
    ))
}

/// 观看时间：今天/昨天显示"HH:MM"，更早显示"MM-DD HH:MM"（跨年带年份）。
/// 本地时区由 jiff 处理（与播放页 fmt_pubdate 一致，不写死 UTC 偏移）。
/// `clock` 由调用方在循环外构造一次（见 `ViewClock`），避免逐卡重算时区。
fn fmt_view_time(secs: u64, clock: &ViewClock) -> String {
    let day = secs / 86_400;
    match (local_parts(secs, &clock.tz), clock.now_year) {
        (Some((y, m, d, h, mi)), Some(cy)) => {
            let hhmm = format!("{h:02}:{mi:02}");
            if day == clock.today {
                format!("今天 {hhmm}")
            } else if day + 1 == clock.today {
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
) -> View {
    Border::new()
        .corner_radius(10.0)
        .background(CARD_BG)
        .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
        .border_thickness(Thickness::uniform(1.0))
        // 整行点击 → 进入该收藏夹的视频列表（Tapped：按下与抬起同一元素内才算点击）
        .on_tapped(move || on_open())
        .on_pointer_entered(move |_info: PointerEventInfo| on_enter())
        // `on_pointer_exited` 的载荷是 `PointerEventInfo`：本处只关心"离开"。
        .on_pointer_exited(move |_info: PointerEventInfo| on_exit())
        .content(
            // 行内边距由 StackPanel 自己承担（`StackPanel::padding`）
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(14.0)
                .padding(12.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    Border::new()
                        .background(Color {
                            a: 40,
                            r: 0xFB,
                            g: 0x72,
                            b: 0x99,
                        })
                        .corner_radius(8.0)
                        .width(48.0)
                        .height(48.0)
                        .content(
                            kit::text_block("📁")
                                .font_size(24.0)
                                .horizontal_alignment(HorizontalAlignment::Center)
                                .vertical_alignment(VerticalAlignment::Center),
                        ),
                    StackPanel::new()
                        .spacing(6.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .children((
                            kit::text_block(title)
                                .font_size(15.0)
                                .font_weight(FontWeight::BOLD)
                                .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
                            kit::text_block(format!("{count} 个视频"))
                                .font_size(12.0)
                                .foreground(TEXT_SECONDARY),
                        )),
                )),
        )
}

/// 细分隔线（收藏展开区与卡片网格之间）
fn divider_line() -> View {
    Border::new()
        .height(1.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .background(Color {
            a: 28,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        })
        .content(View::empty())
}
