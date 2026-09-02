//! 搜索页：分类 tab（视频/番剧/影视/直播/用户/专栏）+ 统一结果列表 + 热搜条
//!
//! 数据流在 app.rs（hooks 固定序列），本模块为纯渲染函数。
//! 视频/直播结果可点击（播放窗口/直播间），其余分类（番剧/影视/用户/专栏）
//! 暂无可播页面，仅展示信息。热搜词点击直接发起搜索。

use std::sync::{Arc, Mutex};

use windows_reactor::*;

use crate::model::{
    CategorySearchItem, SearchKind, fmt_count, fmt_duration, fmt_relative,
};

/// B站品牌粉
#[allow(non_snake_case)]
fn BILI_PINK() -> Color {
    crate::theme::accent()
}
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
/// 纯白（封面时长角标文字等）
const WHITE: Color = Color {
    a: 255,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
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
    input: String,
    on_input: impl Fn(String) + Clone + 'static,
    on_submit: impl Fn(String) + Clone + 'static,
    kind: SearchKind,
    items: &[CategorySearchItem],
    total: u64,
    page: u32,
    error: Option<String>,
    is_loading: bool,
    // 加载中共享状态：on_view_changed 只首次 mount 注册，须动态读 Arc 防分页连发
    is_loading_shared: Arc<Mutex<bool>>,
    // 热搜/搜索历史（空关键词搜索首页展示；点击即搜）。调用方（app.rs
    // 渲染路径）持锁借用后传切片——搜索页每次重渲染都不再克隆这两张表
    hotwords: &[(String, u64)],
    history: &[String],
    // 搜索历史区折叠状态 + 操作回调（折叠/全部清除/删除单条）
    history_collapsed: bool,
    on_toggle_history: impl Fn() + Clone + 'static,
    on_clear_history: impl Fn() + Clone + 'static,
    on_remove_history: impl Fn(usize) + Clone + 'static,
    on_select_kind: impl Fn(SearchKind) + Clone + 'static,
    on_open_bvid: impl Fn(String) + Clone + 'static,
    on_open_live: impl Fn(u64) + Clone + 'static,
    on_search_word: impl Fn(String) + Clone + 'static,
    load_more: impl Fn() + Clone + 'static,
    on_goto_page: impl Fn(u32) + Clone + 'static,
    hover: Option<usize>,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
) -> Element {
    crate::diag(format!(
        "[render] search_ui start kw={keyword:?} items={} err={} loading={is_loading}",
        items.len(),
        error.is_some()
    ));
    // 搜索栏（输入框 + 搜索按钮 + 分类 tab）常驻顶部：AutoSuggestBox（WinUI3
    // Gallery 同款）中文输入正常，提交（按钮）才触发网络搜索。输入过程只写
    // pending cell 不触发 mutation → 不会像早期版本每字符重渲染打断 IME 合成。
    let bar = search_bar_ui(input, on_input.clone(), on_submit.clone(), kind, on_select_kind.clone());
    crate::diag("[render] search_ui bar ok");
    // 空关键词 = 搜索首页：最近搜索（chips 可折叠/清除）+ 热搜榜。
    if keyword.is_empty() {
        return search_home_page(
            bar,
            &hotwords,
            &history,
            history_collapsed,
            on_toggle_history,
            on_clear_history,
            on_remove_history,
            on_search_word,
        );
    }
    // [诊断] 热搜条 hot_bar 暂移除（二分：submit 后首次呈现崩溃源候选）
    crate::diag("[render] search_ui hot ok (suppressed)");

    // 总页数（页眉 + 固定分页栏共用）：bpi-rs 搜索每页 PAGE_SIZE 条
    let total_pages = (total.max(1) as usize).div_ceil(PAGE_SIZE);

    // 结果区：首屏加载 / 失败 / 空态 / 列表
    let result_area: Element = if items.is_empty() && error.is_none() {
        crate::diag("[render] result_area = loading");
        vstack((
            ProgressRing::indeterminate().width(48.0).height(48.0),
            text_block("正在搜索…").foreground(TEXT_SECONDARY),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else if items.is_empty() && let Some(err) = &error {
        crate::diag("[render] result_area = error");
        vstack((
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
        .into()
    } else if items.is_empty() {
        crate::diag("[render] result_area = empty");
        vstack((
            text_block(format!("没有找到相关{}", kind.empty_tip()))
                .font_size(18.0)
                .bold(),
            text_block(format!("换个关键词试试“{keyword}”"))
                .foreground(TEXT_SECONDARY)
                .wrap(),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .into()
    } else {
        crate::diag("[render] result_area = list");
        // 结果头部（显示总条数 + 当前页/总页数；total_pages 为函数级）
        let header = vstack((
            text_block(format!("“{keyword}” 的{}搜索结果", kind.label()))
                .font_size(20.0)
                .bold()
                .foreground(TEXT_PRIMARY),
            text_block(format!(
                "共 {} 条结果 · 第 {} / {} 页",
                fmt_count(total),
                page,
                total_pages
            ))
            .font_size(12.0)
            .foreground(TEXT_SECONDARY),
        ))
        .spacing(4.0);

        // 结果卡片：视频 = 首页式竖版卡片网格（4 列随窗口等比缩放，点卡进播放页）；
        // 其余分类（番剧/影视/直播/用户/专栏）= 横版信息列表。
        let cards: Element = if kind == SearchKind::Video {
            video_cards_grid(items, hover, on_open_bvid.clone(), set_hover.clone())
        } else {
            let mut rows: Vec<Element> = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                rows.push(category_row(
                    item,
                    hover == Some(i),
                    on_open_bvid.clone(),
                    on_open_live.clone(),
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
            vstack(rows).spacing(10.0).into()
        };

        // 底部（滚动区内）：加载中 / 无更多提示。分页栏固定在滚动区外（见函数末）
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

        vstack((header, cards, footer))
            .spacing(16.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };

    // 内容区（仅结果）：搜索栏与分页栏固定在滚动区外，结果区滚动。
    let content = vstack((result_area,)).spacing(14.0);
    crate::diag("[render] search_ui content ok");

    let sc = scroll_viewer(content)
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
        });
    crate::diag("[render] search_ui scroll ok");
    if items.is_empty() {
        // 加载 / 失败 / 空态：搜索栏 + 滚动区（无结果时无需分页栏）
        vstack((bar, sc)).spacing(14.0).into()
    } else {
        // 分页栏固定在滚动区上方（grid 两行：Auto 分页栏置顶 + Star 滚动区撑满）。
        // 放滚动区下方会被 sc 的透明区域覆盖 → 点击事件落不到按钮上（on_click 不
        // 触发），且 20 张卡片把分页栏推出窗口外。移到上方后首屏可见、永不被遮挡。
        vstack((
            bar,
            grid((
                // pager_bar 返回 Element（内部 if-else 分支）：包 border 获得
                // grid 位置修饰（新 reactor 只在具体控件类型上开放修饰）。
                border(pager_bar(page as usize, total_pages, on_goto_page)).grid_row(0),
                sc.grid_row(1),
            ))
            .rows(vec![GridLength::Auto, GridLength::STAR]),
        ))
        .spacing(14.0)
        .into()
    }
}

/// 每页结果数（bpi-rs 搜索接口 page_size 默认值）
const PAGE_SIZE: usize = 20;

/// 结果分页栏：上一页 / 页码窗口（当前页 ±2，首尾页恒显示 + 省略号）/ 下一页
///
/// 用 border+on_tapped 而非 button：自研 reactor 里 button 混在 hstack 中
/// 渲染不可见（用户反馈"只看到文字看不到按钮"），tab 条同款样式已验证可靠。
fn pager_bar(
    page: usize,
    total_pages: usize,
    on_goto_page: impl Fn(u32) + Clone + 'static,
) -> Element {
    crate::diag(format!(
        "[pager] render page={page} total={total_pages}"
    ));
    let mut cells: Vec<Element> = vec![
        // 上一页（第 1 页禁用：变灰 + 点击忽略）
        pager_cell("‹ 上一页", page > 1, false, {
            let g = on_goto_page.clone();
            move || g((page - 1) as u32)
        }),
    ];

    // 页码窗口 [start..=end]：当前页 ±2；断层处用省略号隔开，首尾页恒显示。
    let start = page.saturating_sub(2);
    let end = (page + 2).min(total_pages);
    if start > 1 {
        cells.push(pager_cell("1", page == 1, true, {
            let g = on_goto_page.clone();
            move || g(1)
        }));
        if start > 2 {
            cells.push(pager_ellipsis());
        }
    }
    for n in start..=end {
        cells.push(pager_cell(&n.to_string(), page == n, true, {
            let g = on_goto_page.clone();
            move || g(n as u32)
        }));
    }
    if end < total_pages {
        if end + 1 < total_pages {
            cells.push(pager_ellipsis());
        }
        cells.push(pager_cell(&total_pages.to_string(), page == total_pages, true, {
            let g = on_goto_page.clone();
            move || g(total_pages as u32)
        }));
    }

    // 下一页（末页禁用）
    cells.push(
        pager_cell("下一页 ›", page < total_pages, false, {
            let g = on_goto_page.clone();
            move || g((page + 1) as u32)
        }),
    );

    // 页数信息
    cells.push(
        text_block(format!("第 {page} / {total_pages} 页"))
            .font_size(12.0)
            .foreground(TEXT_SECONDARY)
            .padding(4.0)
            .into(),
    );

    hstack(cells)
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .padding(16.0)
        .into()
}

/// 分页格（border+on_tapped，搜索页 tab 同款可靠样式）：当前页粉色高亮，
/// 禁用态文字变灰 + 点击忽略。
fn pager_cell(
    label: &str,
    enabled: bool,
    selected: bool,
    on_tap: impl Fn() + Clone + 'static,
) -> Element {
    border(
        text_block(label)
            .font_size(13.0)
            .bold()
            .foreground(if selected {
                BILI_PINK()
            } else if enabled {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            }),
    )
    .corner_radius(8.0)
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
    .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .padding(10.0)
    .on_tapped(move || if enabled { on_tap() })
    .into()
}

/// 页码断层省略号
fn pager_ellipsis() -> Element {
    text_block("…")
        .font_size(12.0)
        .foreground(TEXT_SECONDARY)
        .padding(4.0)
        .into()
}

// ── 搜索输入框（非受控）──────────────────────────────────────────────
// 打字只写入全局 pending cell（不触发 set_state/重渲染/不打断 IME 组合）；
// 提交（搜索按钮）时读取。关键：on_text_changed 的 Callback 必须是跨渲染
// 恒定的同一实例 —— reconciler 按 Rc 指针比较事件绑定（diff_props Event 分支），
// 若每次渲染新建闭包，每秒 timer 重渲染就会反复 detach/attach TextChanged，
// 把微信输入法的 TSF 组合上下文打断 → 中文永远无法上屏（微软输入法容错强
// 所以之前能用）。thread_local 存唯一实例 → Rc 恒定 → reconciler 判定未变。
static SEARCH_INPUT_PENDING: Mutex<String> = Mutex::new(String::new());
thread_local! {
    static ON_SEARCH_TEXT_CHANGED: Callback<String> = Callback::new(|s: String| {
        *SEARCH_INPUT_PENDING.lock().unwrap() = s;
    });
}

/// 内容区顶部常驻搜索栏（PiliPlus 式）：一行 = 搜索输入框（AutoSuggestBox，中文
/// IME 正常）+ 搜索按钮；下一行 = 分类 tab。提交走 on_submit（按钮），输入
/// 过程仅更新全局 pending cell，不触发网络请求 → 不打断 IME 合成。
/// 用 AutoSuggestBox 而非 TextBox 是 WinUI 3 Gallery 同款搜索控件（对微信输入法
/// 候选框集成更完整）；TextChanged 经 thread_local 稳定 Callback 只写 pending，
/// 避免 reconciler 反复 detach/attach 打断 TSF 组合上下文。
/// 首页与搜索页共用：首页输入提交即跳搜索页，tab 切换也进对应分类。
pub fn search_bar_ui(
    input: String,
    _on_input: impl Fn(String) + Clone + 'static,
    on_submit: impl Fn(String) + Clone + 'static,
    kind: SearchKind,
    on_select_kind: impl Fn(SearchKind) + Clone + 'static,
) -> Element {
    // 提交走 on_submit（按钮），输入过程仅更新全局 pending cell。
    // 用 Grid [STAR, Auto] 而非 hstack：横向 StackPanel 里子元素主轴不参与
    // Stretch（宽度取内容 → 搜索框又短又小），Grid STAR 列才让输入框真正占满。
    let row = grid((
        auto_suggest_box(input)
            .with_key("search-input")
            .placeholder_text("搜索视频 / UP主 / 分区……")
            .on_text_changed(ON_SEARCH_TEXT_CHANGED.with(|cb| cb.clone()))
            // PiliPlus AppBar 大搜索框：44 高 + 15px 字号，配大按钮。
            // 注意：TextChanged 只写 pending cell，绝不在此处回写 value 或触发
            // mutation —— AutoSuggestBox 的 SetText 会打断进行中的 IME 组合。
            .height(44.0)
            .font_size(15.0)
            .grid_column(0),
        button("搜索")
            .on_click({
                let on_submit = on_submit.clone();
                move || {
                    let cur = SEARCH_INPUT_PENDING.lock().unwrap().trim().to_string();
                    on_submit(cur)
                }
            })
            .height(44.0)
            .font_size(15.0)
            .grid_column(1),
    ))
    .columns([GridLength::STAR, GridLength::Auto])
    .column_spacing(8.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);
    let tabs = tab_bar(kind, on_select_kind);
    vstack((row, tabs)).spacing(10.0).into()
}

/// 分类 tab 条（视频/番剧/影视/直播/用户/专栏，当前选中高亮）
fn tab_bar(kind: SearchKind, on_select: impl Fn(SearchKind) + Clone + 'static) -> Element {
    let tabs: Vec<Element> = SearchKind::ALL
        .iter()
        .map(|&k| {
            let selected = k == kind;
            border(
                text_block(k.label())
                    .font_size(14.0)
                    .bold()
                    .foreground(if selected { BILI_PINK() } else { TEXT_SECONDARY }),
            )
            .corner_radius(16.0)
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
            .border_brush(if selected { BILI_PINK() } else { CARD_BORDER })
            .border_thickness(Thickness::uniform(1.0))
            .padding(10.0)
            .on_tapped({
                let os = on_select.clone();
                move || os(k)
            })
            .into()
        })
        .collect();
    hstack(tabs).spacing(8.0).into()
}

/// 热搜条（前 10 个热搜词胶囊，点击即搜）
// 热搜条：[诊断] 暂从 search_home_page 移除（二分 submit 后首次呈现崩溃源候选），
// 修复后重新接线——保留实现避免回退时重写。
#[allow(dead_code)]
fn hot_bar(
    words: &[(String, u64)],
    on_search: impl Fn(String) + Clone + 'static,
) -> Element {
    if words.is_empty() {
        return vstack(Vec::<Element>::new()).into();
    }
    let chips: Vec<Element> = words
        .iter()
        .take(10)
        .enumerate()
        .map(|(i, (w, _heat))| {
            let rank_color = if i < 3 { BILI_PINK() } else { TEXT_SECONDARY };
            border(
                hstack((
                    text_block(format!("{}", i + 1))
                        .font_size(12.0)
                        .bold()
                        .foreground(rank_color),
                    text_block(w).font_size(12.0).foreground(TEXT_SECONDARY),
                ))
                .spacing(6.0),
            )
            .corner_radius(12.0)
            .background(CARD_BG)
            .border_brush(CARD_BORDER)
            .border_thickness(Thickness::uniform(1.0))
            .padding(8.0)
            .on_tapped({
                let w = w.clone();
                let on_search = on_search.clone();
                move || on_search(w.clone())
            })
            .into()
        })
        .collect();
    hstack((
        text_block("🔥 热搜")
            .font_size(12.0)
            .bold()
            .foreground(TEXT_SECONDARY),
        hstack(chips).spacing(8.0),
    ))
    .spacing(12.0)
    .into()
}

/// 搜索视频结果：首页式竖版卡片网格（4 列 STAR 随窗口等比缩放）。
/// 卡片复刻首页 feed_card 视觉：灰底封面 + 时长角标 + hover 播放浮层 + 播放量/标题/UP名，
/// 点击卡片 → on_open_bvid 进播放窗口。标题 max_lines(2) 截断 → 卡片等高，网格行整齐。
const SEARCH_COVER_H: f64 = 140.0;
const SEARCH_TEXT_H: f64 = 86.0;

fn video_cards_grid(
    items: &[CategorySearchItem],
    hover: Option<usize>,
    on_open_bvid: impl Fn(String) + Clone + 'static,
    set_hover: impl Fn(Option<usize>) + Clone + 'static,
) -> Element {
    const COLS: usize = 4;
    let cards: Vec<Element> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let on_open_bvid = on_open_bvid.clone();
            let set_hover = set_hover.clone();
            let hovered = hover == Some(i);
            let tapped = {
                let bvid = item.bvid.clone().unwrap_or_default();
                move || on_open_bvid(bvid.clone())
            };
            let entered = {
                let set = set_hover.clone();
                move |_info: PointerEventInfo| set(Some(i))
            };
            let exited = {
                let set = set_hover.clone();
                move || set(None)
            };
            search_video_card(item, hovered, tapped, entered, exited)
        })
        .collect();
    // ⚠️ reactor 的 grid 不自动放置子元素——必须显式 grid_row/grid_column，
    // 否则所有卡片都叠在 (0,0)：搜索结果"只显示一张卡片 / 文字全重叠"的根因
    // （同首页重影）。4 列 → 第 i 张卡放 row=i/4、col=i%4。
    let placed: Vec<Element> = cards
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            // 卡片是 Element（if-else 产物）：包 border 获得 grid 位置修饰
            border(c)
                .grid_row((i / COLS) as i32)
                .grid_column((i % COLS) as i32)
                .into()
        })
        .collect();
    // ⚠️ 行高必须显式 rows(Auto×行数)：WinUI Grid 的 RowDefinitions 为空时
    // 不会为 grid_row 越界索引隐式建行（那是 WPF 行为）→ 20 张卡全部挤进
    // row 0（4 列 × 5 层重叠，视觉上"4 个卡片 + 标签文字重叠"）。显式声明
    // 行数，第 2+ 行才有布局空间正常排布。
    let row_count = items.len().div_ceil(COLS);
    grid(placed)
        .columns(std::iter::repeat_n(GridLength::STAR, COLS))
        .rows(std::iter::repeat_n(GridLength::Auto, row_count))
        .column_spacing(16.0)
        .row_spacing(16.0)
        .into()
}

/// 单张视频结果卡片（竖版，复刻首页 feed_card 结构）
fn search_video_card(
    item: &CategorySearchItem,
    hovered: bool,
    tapped: impl Fn() + Clone + 'static,
    entered: impl Fn(PointerEventInfo) + Clone + 'static,
    exited: impl Fn() + Clone + 'static,
) -> Element {
    let duration = fmt_duration(item.duration_secs);
    let cover_uri = crate::img_cache::display_uri(&item.cover);
    // 封面（grid 叠放：灰底占位 + 图片 + 时长角标 + hover 播放浮层）
    let cover: Element = grid((
        border(Element::Empty)
            .background(Color {
                a: 255,
                r: 0x1F,
                g: 0x1F,
                b: 0x24,
            })
            .height(SEARCH_COVER_H)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        Image::new_with_uri(cover_uri)
            .decode_width(320)
            .stretch(Stretch::UniformToFill)
            .height(SEARCH_COVER_H)
            .horizontal_alignment(HorizontalAlignment::Stretch),
        border(text_block(&duration).font_size(11.0).foreground(WHITE))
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
        border(
            text_block("▶")
                .font_size(16.0)
                .foreground(WHITE)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center),
        )
        .background(Color {
            a: 110,
            r: 0xFB,
            g: 0x72,
            b: 0x99,
        })
        .border_brush(BILI_PINK())
        .border_thickness(Thickness::uniform(2.0))
        .corner_radius(24.0)
        .width(48.0)
        .height(48.0)
        .opacity(if hovered { 1.0 } else { 0.0 })
        .with_opacity_transition(std::time::Duration::from_millis(150))
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center),
    ))
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into();
    let cover = border(cover).corner_radius(8.0);

    border(
        vstack((
            cover,
            // 文本区固定高（标题 2 行截断 → 所有卡片等高，网格行对齐）
            vstack((
                text_block(format!("{}播放", fmt_count(item.view)))
                    .foreground(TEXT_SECONDARY)
                    .font_size(12.0),
                text_block(&item.title)
                    .font_size(15.0)
                    .bold()
                    .wrap()
                    .max_lines(2)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
                text_block(&item.up_name)
                    .font_size(13.0)
                    .foreground(TEXT_SECONDARY)
                    .wrap(),
            ))
            .spacing(10.0)
            .height(SEARCH_TEXT_H)
            .vertical_alignment(VerticalAlignment::Top),
        ))
        .spacing(10.0)
        .padding(12.0),
    )
    .corner_radius(8.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_tapped(tapped)
    .on_pointer_entered(entered)
    .on_pointer_exited(exited)
    // 稳定 key（bvid）：搜索结果卡片复用 native 控件，避免 hover/滚动重建封面
    .with_key(item.bvid.clone().unwrap_or_default())
    .into()
}

/// 单条分类结果卡片：左封面/头像 + 右侧信息（按 kind 不同布局与可点性）
fn category_row(
    item: &CategorySearchItem,
    hovered: bool,
    on_open_bvid: impl Fn(String) + Clone + 'static,
    on_open_live: impl Fn(u64) + Clone + 'static,
    on_enter: impl Fn() + Clone + 'static,
    on_exit: impl Fn() + Clone + 'static,
) -> Element {
    let (cover, info) = match item.kind {
        SearchKind::Video => (
            cover_block(&item.cover, 168.0, 96.0, Some(fmt_duration(item.duration_secs))),
            video_info(item, hovered),
        ),
        SearchKind::Live => (
            cover_block(&item.cover, 168.0, 96.0, None),
            live_info(item, hovered),
        ),
        SearchKind::Bangumi | SearchKind::Movie => (
            cover_block(&item.cover, 112.0, 150.0, None),
            pgc_info(item, hovered),
        ),
        SearchKind::User => (avatar_block(&item.cover, 72.0), user_info(item, hovered)),
        SearchKind::Article => (
            cover_block(&item.cover, 120.0, 80.0, None),
            article_info(item, hovered),
        ),
    };

    // 点击目标只捕获需要的字段（kind/bvid/room_id/live_status）：旧实现把
    // 整条 CategorySearchItem（title/desc/areas/styles 等七八个 String）clone
    // 进 tapped 闭包，列表每次重渲染 × 每行一次深拷贝纯属浪费。
    let tap_kind = item.kind;
    let tap_bvid = item.bvid.clone();
    let tap_room_id = item.room_id;
    let tap_live_status = item.live_status;
    border(
        hstack((cover, info))
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .padding(10.0),
    )
    .corner_radius(10.0)
    .background(CARD_BG)
    .border_brush(if hovered { BILI_PINK() } else { CARD_BORDER })
    .border_thickness(Thickness::uniform(1.0))
    .on_pointer_entered(move |_info| on_enter())
    .on_pointer_exited(on_exit)
    .on_tapped(move || match tap_kind {
        SearchKind::Video => {
            if let Some(bvid) = &tap_bvid {
                on_open_bvid(bvid.clone());
            }
        }
        SearchKind::Live => {
            if tap_live_status == 1 && let Some(rid) = tap_room_id {
                on_open_live(rid);
            }
        }
        _ => {} // 番剧/影视/用户/专栏暂无可播页面
    })
    .into()
}

/// 横版封面（可带右下角时长角标）
fn cover_block(uri: &str, w: f64, h: f64, duration: Option<String>) -> Element {
    let cover_uri = crate::img_cache::display_uri(uri);
    let img = Image::new_with_uri(cover_uri)
        .decode_width(320)
        .stretch(Stretch::UniformToFill)
        .width(w)
        .height(h)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch);
    let content: Element = match duration {
        Some(d) => grid((
            img,
            border(text_block(&d).font_size(11.0).foreground(WHITE))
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
        .width(w)
        .height(h)
        .into(),
        None => img.into(),
    };
    border(content).corner_radius(6.0).into()
}

/// 圆形头像（用户）
fn avatar_block(uri: &str, size: f64) -> Element {
    let cover_uri = crate::img_cache::display_uri(uri);
    border(
        Image::new_with_uri(cover_uri)
            .decode_width(240)
            .stretch(Stretch::UniformToFill)
            .width(size)
            .height(size),
    )
    .corner_radius(size / 2.0)
    .border_brush(CARD_BORDER)
    .border_thickness(Thickness::uniform(1.0))
    .into()
}

/// 视频信息：标题 + UP主·播放·弹幕·时间
fn video_info(item: &CategorySearchItem, hovered: bool) -> Element {
    let meta = format!(
        "{} · {}播放 · {}弹幕 · {}",
        item.up_name,
        fmt_count(item.view),
        fmt_count(item.danmaku),
        fmt_relative(item.pubdate_secs),
    );
    vstack((
        text_block(&item.title)
            .font_size(15.0)
            .bold()
            .wrap()
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY }),
        text_block(&meta).font_size(12.0).foreground(TEXT_SECONDARY),
    ))
    .spacing(6.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 直播信息：标题 + 直播中/未开播 · UP主 · 在线人数 · 分区
fn live_info(item: &CategorySearchItem, hovered: bool) -> Element {
    let mut title_elems: Vec<Element> =
        vec![text_block(&item.title)
            .font_size(15.0)
            .bold()
            .wrap()
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into()];
    if item.live_status == 1 {
        title_elems.push(
            border(
                text_block("直播中")
                    .font_size(10.0)
                    .foreground(WHITE)
                    .bold(),
            )
            .background(BILI_PINK())
            .corner_radius(3.0)
            .padding(3.0)
            .into(),
        );
    }
    let meta = format!(
        "{} · {}人观看{}",
        item.up_name,
        fmt_count(item.online.max(0) as u64),
        if item.areas.is_empty() {
            String::new()
        } else {
            format!(" · {}", item.areas)
        },
    );
    vstack((hstack(title_elems).spacing(8.0), text_block(&meta).font_size(12.0).foreground(TEXT_SECONDARY)))
        .spacing(6.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .into()
}

/// 番剧/影视信息：标题 + 角标 + ★评分 · 地区 · 类型 + 简介
fn pgc_info(item: &CategorySearchItem, hovered: bool) -> Element {
    let mut title_elems: Vec<Element> =
        vec![text_block(&item.title)
            .font_size(15.0)
            .bold()
            .wrap()
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into()];
    if !item.badge.is_empty() {
        title_elems.push(
            border(
                text_block(&item.badge)
                    .font_size(10.0)
                    .foreground(BILI_PINK()),
            )
            .border_brush(BILI_PINK())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(3.0)
            .padding(2.0)
            .into(),
        );
    }
    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(s) = item.score
        && s > 0.0 {
            meta_parts.push(format!("★ {s:.1}"));
        }
    if !item.areas.is_empty() {
        meta_parts.push(item.areas.clone());
    }
    if !item.styles.is_empty() {
        meta_parts.push(item.styles.clone());
    }
    let mut lines: Vec<Element> = vec![
        hstack(title_elems).spacing(8.0).into(),
        text_block(meta_parts.join(" · "))
            .font_size(12.0)
            .foreground(TEXT_SECONDARY)
            .into(),
    ];
    if !item.desc.is_empty() {
        lines.push(
            text_block(clip(&item.desc, 80))
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .wrap()
                .into(),
        );
    }
    vstack(lines).spacing(6.0).horizontal_alignment(HorizontalAlignment::Stretch).into()
}

/// 用户信息：用户名 + 粉丝·视频数 + 简介（+ 直播中标记）
fn user_info(item: &CategorySearchItem, hovered: bool) -> Element {
    let meta = format!(
        "{}粉丝 · {}视频{}",
        fmt_count(item.fans.max(0) as u64),
        item.videos_count.max(0),
        if item.live_status == 1 { " · 🔴 直播中" } else { "" },
    );
    let mut lines: Vec<Element> = vec![
        text_block(&item.title)
            .font_size(15.0)
            .bold()
            .wrap()
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into(),
        text_block(&meta).font_size(12.0).foreground(TEXT_SECONDARY).into(),
    ];
    if !item.desc.is_empty() {
        lines.push(
            text_block(clip(&item.desc, 80))
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .wrap()
                .into(),
        );
    }
    vstack(lines).spacing(6.0).horizontal_alignment(HorizontalAlignment::Stretch).into()
}

/// 专栏信息：标题 + 分类角标 + 点赞·评论·时间 + 摘要
fn article_info(item: &CategorySearchItem, hovered: bool) -> Element {
    let mut title_elems: Vec<Element> =
        vec![text_block(&item.title)
            .font_size(15.0)
            .bold()
            .wrap()
            .foreground(if hovered { BILI_PINK() } else { TEXT_PRIMARY })
            .into()];
    if !item.badge.is_empty() {
        title_elems.push(
            border(
                text_block(&item.badge).font_size(10.0).foreground(BILI_PINK()),
            )
            .border_brush(BILI_PINK())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(3.0)
            .padding(2.0)
            .into(),
        );
    }
    let meta = format!(
        "{}点赞 · {}评论 · {}",
        fmt_count(item.like.max(0) as u64),
        fmt_count(item.reply.max(0) as u64),
        fmt_relative(item.pubdate_secs),
    );
    let mut lines: Vec<Element> = vec![
        hstack(title_elems).spacing(8.0).into(),
        text_block(&meta).font_size(12.0).foreground(TEXT_SECONDARY).into(),
    ];
    if !item.desc.is_empty() {
        lines.push(
            text_block(clip(&item.desc, 60))
                .font_size(12.0)
                .foreground(TEXT_SECONDARY)
                .wrap()
                .into(),
        );
    }
    vstack(lines).spacing(6.0).horizontal_alignment(HorizontalAlignment::Stretch).into()
}

/// 截断到 `max_chars` 字符（UTF-8 安全），超出加省略号
fn clip(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let head: String = chars[..max_chars].iter().collect();
        format!("{head}…")
    }
}

// ---- 空关键词搜索首页 ----

/// 搜索首页：搜索栏（含 tab）+ 最近搜索（chips，可折叠/清除）+ 热搜榜。
/// 空关键词进入搜索页时渲染（输入框未提交 / 导航"搜索"入口），
/// 让分类 tab 与热搜在无搜索时也常驻可见。
#[allow(clippy::too_many_arguments)]
fn search_home_page(
    bar: Element,
    hotwords: &[(String, u64)],
    history: &[String],
    history_collapsed: bool,
    on_toggle_history: impl Fn() + Clone + 'static,
    on_clear_history: impl Fn() + Clone + 'static,
    on_remove_history: impl Fn(usize) + Clone + 'static,
    on_search_word: impl Fn(String) + Clone + 'static,
) -> Element {
    let mut blocks: Vec<Element> = Vec::new();
    if !history.is_empty() {
        blocks.push(history_block(
            history,
            history_collapsed,
            on_toggle_history,
            on_clear_history,
            on_remove_history,
            on_search_word.clone(),
        ));
    }
    if !hotwords.is_empty() {
        blocks.push(hot_board(hotwords, on_search_word.clone()));
    }
    let content = vstack((bar, vstack(blocks).spacing(16.0)))
        .spacing(14.0)
        .horizontal_alignment(HorizontalAlignment::Stretch);
    scroll_viewer(content)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .padding(20.0)
        .into()
}

/// 最近搜索：标题行（折叠开关 + 全部清除）+ 4 列 chip 流式排布。
/// 每个 chip = 主体按钮（点击即搜）+ 右侧 × 按钮（删除该条）——两者是兄弟
/// 节点而非嵌套，避免 Tapped 冒泡导致「搜索+删除」同时触发。
fn history_block(
    history: &[String],
    collapsed: bool,
    on_toggle: impl Fn() + Clone + 'static,
    on_clear: impl Fn() + Clone + 'static,
    on_remove: impl Fn(usize) + Clone + 'static,
    on_search: impl Fn(String) + Clone + 'static,
) -> Element {
    const COLS: usize = 4;
    let header = grid((
        text_block("最近搜索")
            .font_size(15.0)
            .bold()
            .foreground(TEXT_PRIMARY)
            .grid_column(0),
        button(if collapsed { "▸" } else { "▾" })
            .on_click(on_toggle)
            .subtle()
            .height(28.0)
            .grid_column(1),
        button("全部清除")
            .on_click(on_clear)
            .subtle()
            .font_size(12.0)
            .height(28.0)
            .grid_column(2),
    ))
    .columns([GridLength::STAR, GridLength::Auto, GridLength::Auto])
    .column_spacing(4.0)
    .horizontal_alignment(HorizontalAlignment::Stretch);

    let chips: Element = if collapsed {
        vstack(Vec::<Element>::new()).into()
    } else {
        let cells: Vec<Element> = history
            .iter()
            .enumerate()
            .map(|(i, w)| {
                history_chip(
                    w,
                    i,
                    (i / COLS) as i32,
                    (i % COLS) as i32,
                    on_search.clone(),
                    on_remove.clone(),
                )
            })
            .collect();
        grid(cells)
            .columns(vec![GridLength::STAR; COLS])
            .row_spacing(8.0)
            .column_spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into()
    };

    border(
        vstack((header, chips)).spacing(12.0),
    )
    .corner_radius(12.0)
    .background(CARD_BG)
    .border_brush(CARD_BORDER)
    .border_thickness(Thickness::uniform(1.0))
    .padding(16.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 单个历史 chip：主体胶囊（点击即搜）+ × 按钮（删除该条）。
/// 主体用 border+on_tapped（Button 无 corner_radius/border_thickness 样式 API），
/// 与 × 按钮为兄弟节点而非嵌套，避免 Tapped 冒泡导致「搜索+删除」同时触发。
fn history_chip(
    word: &str,
    index: usize,
    row: i32,
    col: i32,
    on_search: impl Fn(String) + Clone + 'static,
    on_remove: impl Fn(usize) + Clone + 'static,
) -> Element {
    let w = word.to_string();
    let body = border(
        text_block(w.clone())
            .font_size(13.0)
            .foreground(TEXT_PRIMARY)
            .horizontal_alignment(HorizontalAlignment::Center),
    )
    .corner_radius(14.0)
    .background(Color {
        a: 255,
        r: 0x2E,
        g: 0x30,
        b: 0x36,
    })
    .padding(Thickness {
        left: 10.0,
        top: 5.0,
        right: 10.0,
        bottom: 5.0,
    })
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .on_tapped({
        let os = on_search.clone();
        move || os(w.clone())
    });
    grid((
        body.grid_column(0),
        button("✕")
            .on_click({
                let or = on_remove.clone();
                move || or(index)
            })
            .subtle()
            .width(28.0)
            .height(28.0)
            .font_size(12.0)
            .grid_column(1),
    ))
    .columns([GridLength::STAR, GridLength::Auto])
    .column_spacing(4.0)
    .grid_row(row)
    .grid_column(col)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

/// 热搜榜（前 20，双列：排名 + 词 + 热度，前三高亮，点击即搜）
fn hot_board(words: &[(String, u64)], on_search: impl Fn(String) + Clone + 'static) -> Element {
    if words.is_empty() {
        return vstack(Vec::<Element>::new()).into();
    }
    let ranked: Vec<(usize, &(String, u64))> = words.iter().take(20).enumerate().collect();
    let mid = ranked.len().div_ceil(2);
    let (left, right) = ranked.split_at(mid);
    let col = |rows: &[(usize, &(String, u64))]| -> StackPanel {
        let items: Vec<Element> = rows
            .iter()
            .map(|(rank, (w, heat))| {
                let rank_color = if *rank < 3 { BILI_PINK() } else { TEXT_SECONDARY };
                // 带背景行 → hit test 命中可点（裸 hstack 空白处点击穿透）
                border(
                    hstack((
                        text_block(format!("{}", rank + 1))
                            .font_size(13.0)
                            .bold()
                            .foreground(rank_color),
                        text_block(w).font_size(13.0).foreground(TEXT_PRIMARY),
                        text_block(fmt_count(*heat))
                            .font_size(12.0)
                            .foreground(TEXT_SECONDARY),
                    ))
                    .spacing(8.0),
                )
                .corner_radius(6.0)
                .background(Color {
                    a: 255,
                    r: 0x2E,
                    g: 0x30,
                    b: 0x36,
                })
                .padding(8.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .on_tapped({
                    let w = w.clone();
                    let os = on_search.clone();
                    move || os(w.clone())
                })
                .into()
            })
            .collect();
        vstack(items)
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
    };
    border(
        vstack((
            hstack((
                text_block("🔥 热搜榜").font_size(15.0).bold().foreground(TEXT_PRIMARY),
                text_block("点击即搜").font_size(12.0).foreground(TEXT_SECONDARY),
            ))
            .spacing(8.0),
            grid((col(left).grid_column(0), col(right).grid_column(1)))
                .columns([GridLength::STAR, GridLength::STAR]),
        ))
        .spacing(10.0),
    )
    .corner_radius(12.0)
    .background(CARD_BG)
    .border_brush(CARD_BORDER)
    .border_thickness(Thickness::uniform(1.0))
    .padding(16.0)
    .horizontal_alignment(HorizontalAlignment::Stretch)
    .into()
}

