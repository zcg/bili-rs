//! 私密 Tab 内容（"我的"页内嵌空间视图的追加 Tab）：历史 / 收藏夹 / 稍后再看。
//!
//! **为什么它不在 `ui/page/me.rs` 里**：这段渲染的调用方是 UP 空间窗口
//! （`window/up.rs` 的 [`crate::window::up::UpWindow`]，自己空间时追加的三个 Tab）。
//! 它原先与"我的页"渲染函数同住一个模块，于是形成了
//! `ui::page::me ↔ window::up` 的真环：`window::up` 调这里的私密 Tab，`ui::page::me`
//! 又内嵌 `window::up` 的空间组件。把它下沉到 UI 层这个不依赖 `window` 的模块后，
//! 窗口层依赖的是 UI 公共件，页面模块也不再被窗口层反向拖住。
//!
//! 纯渲染：数据由调用方 hook 管理（"我的"页 / UP 空间窗口各自持有共享槽）；卡片
//! 渲染与回调契约走 [`crate::ui::card`]（不再依赖任何页面模块）。

use windows_reactor::*;

use crate::model::{FavFolderModel, FavVideoModel, HistoryItemModel, ToViewItemModel, fmt_count, fmt_duration};
use crate::ui::card::{CardHandlers, CardHover, ViewClock, fmt_view_time, video_card};
use crate::ui::kit;
use std::iter::repeat_n;

/// 私密 Tab 内容：历史 / 收藏夹 / 稍后再看（返回顺序固定，按序取用）。
/// 纯渲染：数据由调用方 hooks 管理（进入"我的"页一次性拉取）。
#[allow(clippy::too_many_arguments)]
// 三条列表一律传切片（&[...]）而非 Vec：调用方（app.rs / up.rs 渲染路径）因此可
// 以持锁借用，避免每次重渲染把整表连同全部 String 深拷贝一遍（hover /
// 每秒 FPS / resize 都会高频触发重渲染）。
pub fn private_tabs(
    // **只渲染要显示的那一个**（0=历史 1=收藏 2=稍后；调用方传
    // `win.tab - TAB_HISTORY`，见 `window/up.rs`）。旧实现返回三个 Tab 的
    // `Vec<(String, View)>` 让调用方 `.nth(i)` 取一个 —— 另外两个的整棵元素树
    // （历史最多 `ME_HISTORY_CAP` = 3000 张卡，每卡 5~6 次堆分配）建完就
    // **直接丢掉**：在「收藏」或「稍后」Tab 上，一次渲染白建最多 3000 张卡
    // ≈ 1.5 万次分配，而 UI 一个像素都不会显示。改为只构造目标 Tab。
    tab: u8,
    history: &[HistoryItemModel],
    // 历史是否还有下一页（决定「下一页」可用态）
    history_has_more: bool,
    // 历史当前页码（分页浏览）
    history_page: u32,
    // 上一页 / 下一页（翻页**替换**，不累加）
    on_prev_page: impl Fn() + Clone + 'static,
    on_next_page: impl Fn() + Clone + 'static,
    folders: &[FavFolderModel],
    toview: &[ToViewItemModel],
    error: &Option<String>,
    is_loading: bool,
    // hover 用 bvid（稳定标识）而非全局索引：索引随分页追加/列表刷新而漂移，
    // 缓存的卡片回调也会跟着失效（首页同款教训）。
    hover: Option<String>,
    set_hover: impl Fn(Option<String>) + Clone + 'static,
    // 卡片事件回调按 bvid 缓存（缓存表由调用方持有并跨渲染存活）。
    // 点击打开播放窗口的逻辑一并收进这里的 `tapped`，因此不再单传 `on_open`。
    handlers: impl Fn(&str) -> CardHandlers + Clone + 'static,
    on_open_folder: impl Fn(u64, String) + Clone + 'static,
    cols: usize,
    cover_h: f64,
    // 收藏夹展开：当前展开的收藏夹 media_id（0=未展开）+ 其视频 + 加载态
    fav_open_id: u64,
    fav_videos: &[FavVideoModel],
    fav_loading: bool,
) -> View {
    let err_note = move || -> View {
        match error {
            Some(e) => kit::caption(format!("加载失败：{e}"))
                .foreground(kit::text_secondary())
                .into(),
            None => StackPanel::new().into(),
        }
    };
    // 卡片网格：新版 `children()` 只接受静态形状（元组 / 定长数组），动态列表
    // 一律走 `keyed_children`，key 用调用方给的稳定标识（bvid / fav-{id}）。
    //
    // ⚠️ **保留给不分页的小列表**（收藏夹卡片、稍后再看首屏）。历史/视频这类
    // 可能几百上千条的列表改用 `virtual_grid::repeater_masonry`（懒建）。
    let grid_of = |cards: Vec<(String, View)>| -> View {
        let rows = cards.len().div_ceil(cols);
        Grid::new()
            .columns(repeat_n(GridLength::STAR, cols))
            .rows(repeat_n(GridLength::Auto, rows.max(1)))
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
            })).into()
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
                    kit::caption("加载中…").foreground(kit::text_secondary()),
                )).into()
        } else {
            StackPanel::new().into()
        }
    };

    // —— 历史 ——
    let history_tab: View = if history.is_empty() {
        StackPanel::new().spacing(8.0).children((
            err_note(),
            kit::caption("还没有观看记录").foreground(kit::text_secondary()),
        )).into()
    } else {
        // **懒建 + 翻页**（2026-10-24）：
        //
        // 旧实现把整个 history 建成 `Vec<(key, View)>` 再摆进 Grid —— 历史可以
        // 翻到几千条，视图树全量建出来，正是"内容多就卡/吃内存"的根因。
        // 现在交给 `repeater_masonry`：只有库判定可见的项才会 `view_of`。
        //
        // 翻页用**替换**语义（不是追加）：一页 20 条 ≈ 3 行，一屏放得下 ——
        // 这也是绕开"`ItemsRepeater` 只 realize 首屏"这个已知限制的唯一可靠办法
        //（实测：一列 27 项时只 realize 0..7，滚动不会 realize 新项）。
        let clock = ViewClock::new();
        // 统计信息每帧算一次，逐卡复用
        let metas: Vec<String> = history
            .iter()
            .map(|h| format!("🕐 {}", fmt_view_time(h.view_at, &clock)))
            .collect();
        let metas = std::rc::Rc::new(metas);
        let history_rc = std::rc::Rc::new(history.to_vec());
        let handlers_rc = std::rc::Rc::new(handlers.clone());
        let hover_now = hover.clone();
        let count = history_rc.len();
        let (grid_el, _total) = crate::ui::virtual_grid::repeater_masonry(
            cols,
            16.0,
            count,
            move |_| cover_h + 96.0,
            {
                let history = std::rc::Rc::clone(&history_rc);
                // key 必须唯一：B 站游标历史是**按分 P** 记录的（同一稿件看过两个
                // 分 P 就是两条同 bvid 的记录），model 里没有 cid/part 可区分；
                // bvid 撞车会让 reactor 关掉整个窗口（`DuplicateKey`）。带序号兜底。
                move |i| format!("{}-{}", history[i].bvid, i)
            },
            {
                let history = std::rc::Rc::clone(&history_rc);
                let metas = std::rc::Rc::clone(&metas);
                let handlers = std::rc::Rc::clone(&handlers_rc);
                let hover_now = hover_now.clone();
                move |i| {
                    let h = &history[i];
                    let progress_ratio = if h.duration_secs > 0 {
                        Some((h.progress_secs as f64 / h.duration_secs as f64).clamp(0.0, 1.0))
                    } else {
                        None
                    };
                    video_card(
                        &h.bvid,
                        &h.title,
                        &h.cover,
                        &h.up_name,
                        h.duration_secs as u64,
                        &metas[i],
                        progress_ratio,
                        cover_h,
                        hover_now.as_deref() == Some(h.bvid.as_str()),
                        handlers(&h.bvid),
                    )
                }
            },
        );
        let mut sections: Vec<(String, View)> = vec![("grid".to_string(), grid_el)];
        sections.push(("err".to_string(), err_note()));
        // **分页控件**（PipsPager 版式：圆点 + 上一页/下一页 + 页码）。
        // 这一块是用户反复反馈"看不到分页"的直接原因 —— 上一版改成懒建时
        // 把底部整段删掉、没有补回，于是历史 Tab 底下什么都没有。
        if count > 0 {
            sections.push((
                "pager".to_string(),
                kit::pager(
                    history_page,
                    // 历史是游标分页，接口不给总页数 → 只显示"第 N 页"。
                    None,
                    history_has_more,
                    is_loading,
                    {
                        let cb = on_prev_page.clone();
                        move || cb()
                    },
                    {
                        let cb = on_next_page.clone();
                        move || cb()
                    },
                ),
            ));
        }
        if is_loading {
            sections.push(("loading".to_string(), loading_row()));
        }
        StackPanel::new()
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(sections.into_iter().map(|(k, v)| KeyedView::new(k, v))).into()
    };

    // —— 收藏夹：大卡片（合集卡同款形式，横向排列自动换行）+ 点击展开该夹视频 ——
    let folder_card = |f: &FavFolderModel, _idx: usize, card_cover_h: f64| -> View {
        let selected = fav_open_id == f.id;
        // 收藏夹 hover 用稳定 id 键（fav-{id}），与视频卡 bvid 键不冲突：
        // 此前这里的 hover 跟的是闭包形参 `idx`（位置索引），在收藏夹列表重排/
        // 跨页追加后会漂移，导致 hover 高亮错位。
        let hid = format!("fav-{}", f.id);
        // hover 态按稳定键算一次，边框高亮、标题色与「激活动画」共用同一个判断
        // （同一份结果，不会出现"边框亮了但卡片没浮起来"这类不一致）。
        let hovered = hover.as_deref() == Some(hid.as_str());
        Border::new()
            .corner_radius(10.0)
            .background(kit::card_bg())
            // `selected`（已展开）与 hover 都走 accent：两者本就是同一档强调色，
            // hover 不另发明一种"次一级"反馈。
            .border_brush(if selected || hovered {
                kit::accent()
            } else {
                kit::card_border()
            })
            .border_thickness(Thickness::uniform(if selected { 2.0 } else { 1.0 }))
            .hover_lift(hovered)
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
                StackPanel::new().spacing(6.0).margin(10.0).children((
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
                            kit::accent()
                        } else {
                            kit::text_primary()
                        }),
                    kit::caption(format!(
                        "{} 个视频{}",
                        f.media_count,
                        if selected { " · 已展开" } else { "" }
                    ))
                    .foreground(kit::text_secondary()),
                )),
            ).into()
    };
    let fav_tab: View = if folders.is_empty() {
        StackPanel::new().spacing(8.0).children((
            err_note(),
            kit::caption("还没有收藏夹").foreground(kit::text_secondary()),
        )).into()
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
                .columns(repeat_n(GridLength::STAR, cols))
                .rows(repeat_n(GridLength::Auto, rows.max(1)))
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
                })).into(),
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
                        kit::caption("加载收藏夹视频…").foreground(kit::text_secondary()),
                    )).into()
            } else if fav_videos.is_empty() {
                kit::caption("该收藏夹还没有视频")
                    .foreground(kit::text_secondary())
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
                            // key 必须唯一（同历史：bvid 重复 → `DuplicateKey`
                            // 关窗口 / 退出 UI 线程，不是丢一帧）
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
            .keyed_children(sections.into_iter().map(|(k, v)| KeyedView::new(k, v))).into()
    };

    // —— 稍后再看 ——
    let toview_tab: View = if toview.is_empty() {
        StackPanel::new().spacing(8.0).children((
            err_note(),
            kit::caption("稍后再看还是空的").foreground(kit::text_secondary()),
        )).into()
    } else {
        // **懒建 + 分页**（同历史 Tab）：稍后再看也能攒到几千条。
        let toview_rc = std::rc::Rc::new(toview.to_vec());
        let handlers_rc = std::rc::Rc::new(handlers.clone());
        let hover_now = hover.clone();
        let count = toview_rc.len();
        let (grid_el, _total) = crate::ui::virtual_grid::repeater_masonry(
            cols,
            16.0,
            count,
            move |_| cover_h + 96.0,
            {
                let items = std::rc::Rc::clone(&toview_rc);
                // key 必须唯一（同历史：bvid 重复 → `DuplicateKey`
                // 关窗口 / 退出 UI 线程，不是丢一帧）
                move |i| format!("{}-{}", items[i].bvid, i)
            },
            {
                let items = std::rc::Rc::clone(&toview_rc);
                let handlers = std::rc::Rc::clone(&handlers_rc);
                let hover_now = hover_now.clone();
                move |i| {
                    let t = &items[i];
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
                        &t.bvid,
                        &t.title,
                        &t.cover,
                        &t.up_name,
                        t.duration_secs as u64,
                        &meta,
                        progress_ratio,
                        cover_h,
                        hover_now.as_deref() == Some(t.bvid.as_str()),
                        handlers(&t.bvid),
                    )
                }
            },
        );
        let mut sections: Vec<(String, View)> = vec![("grid".to_string(), grid_el)];
        sections.push(("err".to_string(), err_note()));
        if count > 0 {
            sections.push((
                "pager".to_string(),
                kit::pager(
                    history_page,
                    None,
                    history_has_more,
                    is_loading,
                    {
                        let cb = on_prev_page.clone();
                        move || cb()
                    },
                    {
                        let cb = on_next_page.clone();
                        move || cb()
                    },
                ),
            ));
        }
        if is_loading {
            sections.push(("loading".to_string(), loading_row()));
        }
        StackPanel::new()
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(sections.into_iter().map(|(k, v)| KeyedView::new(k, v))).into()
    };

    // **只交出被点中的那一个**（理由见 `tab` 参数的注释）。越界值走兜底文案，
    // 与旧调用方 `nth()` 落空时的行为逐字一致（那处文案是 "暂无内容"）。
    match tab {
        0 => history_tab,
        1 => fav_tab,
        2 => toview_tab,
        _ => kit::caption("暂无内容")
            .foreground(kit::text_secondary())
            .into(),
    }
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
        .content(StackPanel::new()).into()
}
