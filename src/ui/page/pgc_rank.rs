//! PGC 页（番剧 / 影视）—— 顶栏「番剧」「影视」两个 tab 的内容。
//!
//! 布局对齐 PiliNara 的 PGC 页（用户截图）：
//!
//! ```text
//! ┌──────────────────────────────────────────┐
//! │ 追番时间表  10-7 周四 10-8 周五 …（横滚）  │  ← 时间表条（只番剧有）
//! ├──────────────────────────────────────────┤
//! │ ┌───┐┌───┐┌───┐┌───┐┌───┐┌───┐          │
//! │ │竖 ││竖 ││竖 ││竖 ││竖 ││竖 │          │  ← 索引库网格（竖版封面）
//! │ └───┘└───┘└───┘└───┘└───┘└───┘          │
//! └──────────────────────────────────────────┘
//! ```
//!
//! # ⚠️ 数据源是**索引**不是**榜单**（2026-10-07 修正）
//!
//! 早期版本用 `/pgc/web/rank/list`（PGC 排行榜）：番剧只有 99 条、影视 48 条，
//! 且不能翻页。用户实测反馈"比他（PiliNara）少很多而且也对不上号，像是我们在
//! 乱造的"。PiliNara 用的是 `/pgc/season/index/result`（全库：番剧 4274 部、
//! 影视 12660 部，能翻页），两种页的区分靠 `index_type`（番剧缺省、影视 `102`）
//! 而不是 `season_type`。详见 [`crate::api::season_rank`] 的模块文档。
//!
//! 卡片形态也随之改变：索引条目**没有评分**，封面是**竖版**（不是榜单那种
//! 横版），下方是标题 + 「更新至第 N 话」/ 追番数。
//!
//! 点击卡片进 [`crate::window::pgc::open_pgc_window`]（已有详情窗口），本模块
//! 不碰播放器。

use windows_reactor::*;

use crate::api::season_rank::PgcIndexCard;
use crate::api::season_timeline::TimelineDay;
use crate::ui::kit;

/// 竖版封面卡的目标宽度（DIP）。
///
/// 竖版封面（3:4 左右）比横版窄：180 是"能看清番剧名 + 一行放得下 6~7 张"的
/// 平衡点。
const PGC_CARD_W: f64 = 180.0;
/// 卡片间距（DIP）。
const PGC_CARD_GAP: f64 = 12.0;
/// 竖版封面的高宽比：B站 PGC 竖版封面约 3:4（实测 480×640）。
const PGC_COVER_RATIO: f64 = 4.0 / 3.0;
/// 分区标题行高（DIP）。
const SECTION_TITLE_H: f64 = 40.0;
/// 时间表条日期头高（DIP）。
const TIMELINE_HEAD_H: f64 = 28.0;
/// 时间表卡目标宽度（DIP）。
const TIMELINE_DAY_W: f64 = 96.0;
/// 时间表封面边长的下限 / 上限（DIP）。见 [`timeline_ep_card`]。
const TIMELINE_COVER_MIN: f64 = 72.0;
/// 见 [`TIMELINE_COVER_MIN`]。
const TIMELINE_COVER_MAX: f64 = 132.0;

/// PGC 页渲染。
///
/// - `days` —— 追番时间表（可空：拉失败、当天没更新、或该类型没有时间表
///   （影视）时那条不画）。
/// - `cards` —— 索引库卡片（**能翻页**，见 `busy_more`）。
/// - `on_open` —— 点卡片进详情。
///
///   没有 `on_retry`：PGC 索引（`pgc/season/index/result`）是一次性快照，
///   原地重试拿到的还是同一批，「重试」按钮只会误导人（见 `kit::inline_error`
///   的 `on_retry: Option` 说明）。
///
/// **加载中/空态/错误三态的判据与首页一致**（见 `home_ui`）：`!requested`
/// （组件首帧，请求还没发出）要显示"加载中"而不是"空"，否则会先闪一下
/// "暂无内容"。
#[allow(clippy::too_many_arguments)]
pub fn pgc_ui(
    days: &[TimelineDay],
    cards: &[PgcIndexCard],
    // `available`：内容区可用宽（DIP，`app.rs` 的 `content_w`）。列数由它算出。
    available: f64,
    season_type: i32,
    error: Option<String>,
    busy: bool,
    requested: bool,
    // `has_more`：还有下一页（`has_next`）。false 时不再触发触底加载。
    has_more: bool,
    // `busy_more`：翻页加载中（只在**已有内容**时才画底部转圈，首屏转圈走
    // 上面的三态）。
    busy_more: bool,
    // ⚠️ 死参数已删（2026-10-24）：原为 PGC 页 ScrollViewer 的滚动观察锚点
    // （触底翻页用），与首页 `viewer` 同一套机制。界面库移除
    // `observe_scroll_offsets` 且无替代，参数已无读取方（见 `app.rs` 里的记录）。
    on_open: impl Fn(u64) + Clone + 'static,
) -> View {
    let name = crate::api::season_rank::season_type_name(season_type);

    if cards.is_empty() && days.is_empty() && error.is_none() && (busy || !requested) {
        return centered_note(format!("正在加载{name}…"), true);
    }
    if cards.is_empty() && days.is_empty() && let Some(err) = &error {
        return centered_note(format!("{name}加载失败：{err}"), false);
    }
    if cards.is_empty() && days.is_empty() {
        return centered_note(format!("暂时没有{name}内容"), false);
    }

    // 已有内容时的失败：插一条紧凑错误条（列表停在原地却毫无提示是最糟的）。
    let error_bar: View = match &error {
        Some(err) => kit::inline_error(
            format!("{name}加载失败：{err}"),
            None::<fn()>,
        ),
        None => StackPanel::new().into(),
    };

    // 一把 `Vec<KeyedView>` 装下整页各段（而不是每段套一层 StackPanel）：
    // `rows` 的长度本来就不定（时间表段、底部"加载更多"都可能不存在）。
    let mut rows: Vec<KeyedView> = Vec::with_capacity(5);
    rows.push(KeyedView::new("err", error_bar));
    if !days.is_empty() {
        rows.push(KeyedView::new(
            "timeline",
            timeline_strip(days, available, on_open.clone()),
        ));
    }
    rows.push(KeyedView::new(
        "section",
        Border::new()
            .height(SECTION_TITLE_H)
            .padding(Thickness::new(4.0, 0.0, 0.0, 0.0))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .content(kit::body_strong(if days.is_empty() {
                name
            } else {
                "推荐"
            })),
    ));
    rows.push(KeyedView::new(
        "grid",
        pgc_grid(cards, available, on_open.clone()),
    ));
    // 底部状态：还有下一页 → 转圈（触底时 app.rs 会自动续拉）；到底了 → 一行
    // 结束语。**两者都不占位**（`StackPanel::new().into()` 高度 0），所以内容少的时候
    // 不会在底部吊一块空白。
    rows.push(KeyedView::new(
        "foot",
        if has_more && busy_more {
            centered_note("正在加载更多…".to_string(), true)
        } else if has_more {
            // 还没到底但暂时没在拉：什么都不画（触底由滚动驱动）。
            StackPanel::new().into()
        } else if cards.len() > PGC_FOOT_MIN_CARDS {
            // 只有内容够多才画"到底了"——两三条内容时写"已经到底了"很怪。
            Border::new()
                .padding(Thickness::new(0.0, 12.0, 0.0, 4.0))
                .horizontal_alignment(HorizontalAlignment::Center)
                .content(kit::caption("已经到底了").foreground(kit::text_secondary()))
                .into()
        } else {
            StackPanel::new().into()
        },
    ));

    ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        // 滚动观察锚点：`app.rs` 侧用同一个 `ElementRef` 注册
        // `observe_scroll_offsets`，触底时续拉下一页（见 `RootMsg::SeasonScroll`）。
            // ⚠️ 新版 `ScrollViewer` 不支持 `element_ref`（滚动观察已移除）。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            Border::new()
                .padding(Thickness::new(16.0, 12.0, 16.0, 16.0))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    StackPanel::new()
                        .spacing(4.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .keyed_children(rows),
                ),
        )
        .into()
}

/// 内容条数少于这个值时，底部不写"已经到底了"（几条内容说"到底"很怪）。
const PGC_FOOT_MIN_CARDS: usize = 12;

/// 分区 tab 里 PGC 项的**就地**渲染（番剧 / 国创 / 记录 / 电影 / 剧集 / 综艺）。
///
/// 与 [`pgc_ui`] 的区别只有一处：**没有时间表、没有「推荐」段标题**，而且它不是
/// 整页——它是 `home_ui` 的内容区（右侧那格），左侧栏由 `home_ui` 的
/// `home_shell` 画着。其它（三态判据 / 竖版网格 / 触底翻页 / 滚动观察）完全同款。
///
/// # 为什么分区 tab 的 PGC 项不画时间表
///
/// 时间表回答"今天什么更新"，而分区 tab 里点「番剧」回答的是"番剧库里有什么"。
/// PiliNara 也是分开的：它的时间表只挂在顶栏的番剧页
/// （`pages/pgc/controller.dart`：`showPgcTimeline = tabType == bangumi`），
/// 分区页（`pages/rank/zone/`）没有时间表。
///
/// # 三态判据与 `pgc_ui` 同款
///
/// `!requested`（组件首帧，请求还没发出）显示"加载中"而不是"空"——否则会先闪
/// 一下"暂无内容"。
#[allow(clippy::too_many_arguments)]
pub fn zone_pgc_grid(
    cards: &[PgcIndexCard],
    available: f64,
    season_type: i32,
    error: Option<String>,
    busy: bool,
    requested: bool,
    has_more: bool,
    // ⚠️ 死参数已删（2026-10-24）：同上，滚动观察锚点已随界面库 API 移除失效。
) -> View {
    let name = crate::api::season_rank::season_type_name(season_type);

    if cards.is_empty() && error.is_none() && (busy || !requested) {
        return centered_note(format!("正在加载{name}…"), true);
    }
    if cards.is_empty() && let Some(err) = &error {
        return centered_note(format!("{name}加载失败：{err}"), false);
    }
    if cards.is_empty() {
        return centered_note(format!("暂时没有{name}内容"), false);
    }

    let mut rows: Vec<KeyedView> = Vec::with_capacity(2);
    if let Some(err) = &error {
        // 已有内容时的失败：插一条紧凑错误条（列表停在原地却毫无提示是最糟的）。
        rows.push(KeyedView::new(
            "err",
            kit::inline_error(
                format!("{name}加载失败：{err}"),
                None::<fn()>,
            ),
        ));
    }
    rows.push(KeyedView::new(
            "grid",
            grid_with_open(cards, available, move |sid: u64| {
                crate::window::pgc::open_pgc_window(sid);
            }),
        ));
    // 底部：有下一页 → 什么都不画（触底由滚动驱动续拉）；到底了 → 一行结束语。
    // 内容少时也不画"已经到底了"（几条内容说"到底"很怪）。
    if !has_more && cards.len() > PGC_FOOT_MIN_CARDS {
        rows.push(KeyedView::new(
            "foot",
            Border::new()
                .padding(Thickness::new(0.0, 12.0, 0.0, 4.0))
                .horizontal_alignment(HorizontalAlignment::Center)
                .content(kit::caption("已经到底了").foreground(kit::text_secondary())),
        ));
    }

    ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        // 滚动观察锚点：触底翻页（见 `RootMsg::ZonePgcScroll`）。
            // ⚠️ 新版 `ScrollViewer` 不支持 `element_ref`（滚动观察已移除）。
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            Border::new()
                .padding(Thickness::new(12.0, 8.0, 12.0, 16.0))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    StackPanel::new()
                        .spacing(4.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .keyed_children(rows),
                ),
        )
        .into()
}

/// 追番时间表条：日期头 + 那一整天的封面网格。
///
/// **日期头与内容分离**（而不是每格自带日期）是因为头要在网格上方常驻——
/// 一格自带日期的话扫过去就看不到"今天在哪"，而时间表条的核心用途就是"今天
/// 有什么更新"。
///
/// 只画**第一天**（通常是今天）：时间表一次给 7~13 天，全画出来就是一屏全是
/// 封面、索引库被挤到看不见——PiliNara 也是只展示今天。
fn timeline_strip(
    days: &[TimelineDay],
    available: f64,
    on_open: impl Fn(u64) + Clone + 'static,
) -> View {
    let Some(day) = days.first() else {
        return StackPanel::new().into();
    };
    let head_label = format!(
        "{} {}",
        crate::api::season_timeline::weekday_cn(day.day_of_week),
        day.date
    );
    let head: View = if day.is_today {
        kit::body_strong("今天").into()
    } else {
        kit::body_strong(head_label.as_str()).into()
    };
    let head = Border::new()
        .height(TIMELINE_HEAD_H)
        .padding(Thickness::new(4.0, 0.0, 0.0, 0.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(head);

    Border::new()
        .padding(Thickness::new(0.0, 4.0, 0.0, 8.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new()
                .spacing(6.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    Border::new()
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .content(head),
                    timeline_grid(&day.episodes, available, on_open),
                )),
        ).into()
}

/// 时间表单日网格：方形卡，按可用宽算列数。
///
/// key 用 `season_id` + 下标：同一天可能有两集同一季（同一天更新两话），只用
/// `season_id` 会撞 keyed 唯一约束（reactor 遇重复 key 会直接关掉那个窗口的
/// pump，用户侧表现为"列表卡住不动"）。
fn timeline_grid(
    eps: &[crate::api::season_timeline::TimelineEpisode],
    available: f64,
    on_open: impl Fn(u64) + Clone + 'static,
) -> View {
    let cols = grid_columns(available, TIMELINE_DAY_W, TIMELINE_FOOT_GAP);
    let col_w = column_width(available, cols, TIMELINE_FOOT_GAP);
    let rows = eps.len().div_ceil(cols).max(1);
    let mut row_views: Vec<KeyedView> = Vec::with_capacity(rows);
    for r in 0..rows {
        let mut cells: Vec<KeyedView> = Vec::with_capacity(cols);
        for (c, ep) in eps.iter().skip(r * cols).take(cols).enumerate() {
            let sid = ep.season_id;
            let open = on_open.clone();
            cells.push(KeyedView::new(
                format!("tl-{sid}-{c}"),
                timeline_ep_card(ep, col_w, r as i32, c as i32, move || open(sid)),
            ));
        }
        if cells.is_empty() {
            break;
        }
        row_views.push(KeyedView::new(
            format!("tlrow{r}"),
            // 显式定位见 `pgc_grid` 里那段"Grid 子元素必须显式定位"的说明。
            Grid::new()
                .columns(std::iter::repeat_n(GridLength::Star(1.0), cols))
                .column_spacing(TIMELINE_FOOT_GAP)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(cells),
        ));
    }
    StackPanel::new()
        .spacing(TIMELINE_FOOT_GAP)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .keyed_children(row_views).into()
}

/// 时间表卡间距（DIP）。与 [`PGC_CARD_GAP`] 分开：时间表是"辅助信息条"，
/// 排得比主网格紧一点才不抢视觉重心。
const TIMELINE_FOOT_GAP: f64 = 10.0;

/// 时间表封面卡：方形封面 + 番剧名 + 「更新至第 N 话」。
fn timeline_ep_card(
    ep: &crate::api::season_timeline::TimelineEpisode,
    col_w: f64,
    row: i32,
    col: i32,
    on_click: impl Fn() + Clone + 'static,
) -> View {
    // 封面边长跟着列宽走（正方形），否则窄窗口下"卡宽变了、封面没变"会挤爆。
    let cover_px = col_w.clamp(TIMELINE_COVER_MIN, TIMELINE_COVER_MAX);
    let decode_w = ((cover_px * 1.5).round() as i32).clamp(120, 320);
    let cover: View = match Image::new().source(crate::core::image_cache::display_uri(&ep.cover))
    {
        Ok(img) => img
            .decode_width(decode_w)
            .stretch(Stretch::UniformToFill)
            .height(cover_px)
            .width(cover_px)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
        Err(_) => StackPanel::new().into(),
    };
    // 「更新至第12话」——`pub_index` 是纯数字（如 "12"），补上"更新至…话"才
    // 读得懂；没有集数信息时退回更新时刻。
    let sub = if ep.pub_index.is_empty() {
        ep.pub_time.clone()
    } else {
        format!("更新至第{}话", ep.pub_index)
    };
    Border::new()
        .grid_row(row)
        .grid_column(col)
        .width(col_w)
        .corner_radius(8.0)
        .background(kit::card_bg())
        .on_tapped(on_click)
        .content(
            Border::new()
                .padding(8.0)
                .content(
                    StackPanel::new()
                        .spacing(4.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .children((
                            cover,
                            kit::text_block(ep.title.as_str())
                                .font_size(12.0)
                                .max_lines(1)
                                .text_trimming(TextTrimming::CharacterEllipsis),
                            kit::caption(sub).max_lines(1),
                        )),
                ),
        ).into()
}

/// 索引库网格（竖版封面，自适应列数）。
///
/// # ⚠️ Grid 的每个子元素都必须**显式**写 `grid_row` / `grid_column`
///
/// 不能依赖 WinUI 的自动排列：reactor 的 keyed diff 是按 key 增量插入子元素的，
/// 插入顺序与"自动排列应该放的格子"不同步，实测所有卡片会堆进第 0 列
/// （表现为竖排一列、右侧一大片空白）。本仓库每一处 Grid 都是显式定位——
/// `home.rs` 的瀑布流列有 `.grid_column(c)`、`live.rs` 的 tab 栏有
/// `.grid_row(n).grid_column(0)`、`home_shell` 用 `slot(row, col, ..)`。
///
/// # 为什么不做横向滚动
///
/// 试过，做不下去也不想做：
/// - WinUI 原生 `ScrollViewer` 横滚只能靠 Shift+滚轮 / 触控板横滑 / 拖滚动条，
///   **普通鼠标滚轮是竖向的**——用户压根发现不了有东西在右边；
/// - 本项目另一条横滚（首页分区 chip 行）是自己用 `translation` 手管偏移做的，
///   实测鼠标横滚与方向键都不灵；
/// - 横排网格一旦放不下就"藏内容"，而索引库是"浏览全库"的内容，藏一列等于
///   少一列可选项。
///
/// 所以改成**网格按真实可用宽度算列数**（`available` 由 `app.rs` 的 `content_w`
/// 传进来，与首页瀑布流同一套口径）：放得下就并排，放不下就少一列，
/// 永远不会藏内容。
fn pgc_grid(
    cards: &[PgcIndexCard],
    available: f64,
    on_open: impl Fn(u64) + Clone + 'static,
) -> View {
    grid_with_open(cards, available, on_open)
}

/// [`pgc_grid`] 的实现（`on_open` 已由调用方包好）。抽出是为了让
/// `zone_pgc_grid` 能传**同一个形状**的回调而不必改 `pgc_grid` 的签名顺序
/// ——两处共用一套网格实现，只有回调来源不同。
fn grid_with_open(
    cards: &[PgcIndexCard],
    available: f64,
    on_open: impl Fn(u64) + Clone + 'static,
) -> View {
    let cols = grid_columns(available, PGC_CARD_W, PGC_CARD_GAP);
    let col_w = column_width(available, cols, PGC_CARD_GAP);
    let rows = cards.len().div_ceil(cols).max(1);
    let mut row_views: Vec<KeyedView> = Vec::with_capacity(rows);
    for r in 0..rows {
        let mut children: Vec<KeyedView> = Vec::with_capacity(cols);
        for (c, card) in cards.iter().skip(r * cols).take(cols).enumerate() {
            children.push(KeyedView::new(
                // key 用 season_id（稳定身份），不能用 idx——刷新后顺序会变，
                // 而 reactor 撞重复 key 会直接关掉那个窗口的 pump。
                format!("pgc-{}", card.season_id),
                pgc_card(card, col_w, r as i32, c as i32, {
                    let open = on_open.clone();
                    let sid = card.season_id;
                    move || open(sid)
                }),
            ));
        }
        if children.is_empty() {
            break;
        }
        row_views.push(KeyedView::new(
            format!("row{r}"),
            Grid::new()
                .columns(std::iter::repeat_n(GridLength::Star(1.0), cols))
                .column_spacing(PGC_CARD_GAP)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(children),
        ));
    }
    StackPanel::new()
        .spacing(PGC_CARD_GAP)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .keyed_children(row_views).into()
}

/// 自适应列数：每列至少 `card_w` 宽，上限 [`MAX_COLS`]。
///
/// **纯函数**（抽出来便于单测）。两条硬约束：
/// - 返回 **≥1**：它会进 `div_ceil(cols)`，取 0 直接 panic。
/// - 非有限值（窗口尺寸回调还没量到时可能是 NaN/∞）兜成 1，不能让它流进去。
fn grid_columns(available: f64, card_w: f64, gap: f64) -> usize {
    if !available.is_finite() {
        return 1;
    }
    let by_width = ((available + gap) / (card_w + gap)).floor();
    // `as usize` 对负数是饱和转换（→0），所以这里 clamp 到 [1, MAX_COLS]。
    (by_width as usize).clamp(1, MAX_COLS)
}

/// 列宽：可用宽扣掉间距后均分。**下限 1.0**——封面高度 = 列宽 / 比例，列宽为
/// 0 会得到 0 高封面（整行卡塌成一条线）。
fn column_width(available: f64, cols: usize, gap: f64) -> f64 {
    if !available.is_finite() {
        return 1.0;
    }
    ((available - gap * (cols as f64 - 1.0)) / cols as f64).max(1.0)
}

/// 列数上限（DIP 无意义，是"一眼能扫完"的视觉上限）。超过 8 列时卡片已很小，
/// 再多的列只会让每张卡难以辨认。
const MAX_COLS: usize = 8;

/// 单张 PGC 索引卡：竖版封面 + 角标 + 标题 + 更新信息 + 追番数。
///
/// `col_w` 是这一格的实际宽度。封面高度**跟着 `col_w` 走**（竖版比例）——
/// 写死高度的话窗口一变窄封面就会被 `UniformToFill` 裁切，封面上的番剧名
/// 会被切掉。
fn pgc_card(
    card: &PgcIndexCard,
    col_w: f64,
    row: i32,
    col: i32,
    on_click: impl Fn() + Clone + 'static,
) -> View {
    let cover_h = col_w * PGC_COVER_RATIO;
    // `decode_width` 是**解码后的像素宽**，不是 DIP：150% DPI 下 1 DIP = 1.5
    // 物理像素，所以按 `col_w * 1.5` 取整并夹在 [160, 400]：夹上界是防超宽屏
    // 解出一张 1200px 宽的位图（≈2MB/张，100 张就是 200MB——这类"内存暴涨"
    // 就是这么来的），夹下界是防极窄窗口解出看不清的缩略图。
    let decode_w = ((col_w * 1.5).round() as i32).clamp(160, 400);
    let cover: View = match Image::new().source(crate::core::image_cache::display_uri(&card.cover))
    {
        Ok(img) => img
            .decode_width(decode_w)
            .stretch(Stretch::UniformToFill)
            .height(cover_h)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
        Err(_) => StackPanel::new().into(),
    };
    let cover = Border::new()
        .corner_radius(8.0)
        .background(kit::card_bg())
        .width(col_w)
        .content(cover);

    // 角标：索引接口**没有评分**（那是榜单才有的字段），所以只可能来自
    // `badge`（「大会员」「独家」）或 `index_show`（「更新至第 N 话」）。
    let badge_text: Option<&str> = card
        .badge
        .as_deref()
        .or(card.index_show.as_deref());
    let badge: View = match badge_text {
        Some(t) => Border::new()
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom)
            .margin(4.0)
            .content(badge_pill(t, kit::accent())).into(),
        None => StackPanel::new().into(),
    };

    // `View` 挂不了网格位置（builder 已被 `content()` 消费）→ 包一层 `Border`
    // 承载行列号（与 `home.rs` 的 `home_shell` 的 `slot` 同一做法）。
    let overlay = |view: View| {
        Border::new()
            .grid_row(0)
            .grid_column(0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .content(view)
    };
    // 角标叠在封面**右下角**：两者都显式定位到 (0,0) 同一个格子（叠在一起），
    // 而不是靠自动排列——自动排列会把角标推到下一行去。
    let cover_with_badge = Grid::new()
        .columns([GridLength::Star(1.0)])
        .rows([GridLength::Auto])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((overlay(cover.into()), overlay(badge)));

    // 副行：优先「更新至第 N 话」，没有就用追番数文本。两者都是**现成文本**
    // （B站已在服务端格式化），不要再做一次 `fmt_count`。
    //
    // ⚠️ 有/没有副行必须**在同一次 `children()` 调用里**分叉：`children()` 是
    // "换掉整份子元素列表"而不是 append，先 `children((a,b))` 再
    // `children((c,))` 会把 a、b 丢掉（表现为卡片只剩副行）。
    let title = kit::text_block(card.title.as_str())
        .font_size(13.0)
        .max_lines(2)
        .text_wrapping(TextWrapping::Wrap)
        .text_trimming(TextTrimming::CharacterEllipsis);
    let inner = match card.index_show.clone().or_else(|| card.order.clone()) {
        Some(sub) => StackPanel::new()
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((cover_with_badge, title, kit::caption(sub).max_lines(1))),
        None => StackPanel::new()
            .spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((cover_with_badge, title)),
    };

    Border::new()
        .grid_row(row)
        .grid_column(col)
        .width(col_w)
        .corner_radius(8.0)
        .background(kit::card_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .on_tapped(on_click)
        .content(Border::new().padding(8.0).content(inner)).into()
}

/// 小圆角标签（角标 / 更新信息）。
fn badge_pill(text: &str, fg: Color) -> View {
    Border::new()
        .background(kit::panel_bg())
        .corner_radius(4.0)
        .padding(Thickness::new(5.0, 2.0, 5.0, 2.0))
        .content(
            kit::text_block(text)
                .font_size(11.0)
                .foreground(fg)
                .max_lines(1),
        ).into()
}

/// 叠在**彩色/封面**上的文字色（纯白、不随主题变）。
///
/// 只在"底是不透明彩色"时用：accent 按钮上的字、封面右下角的时长/评分角标。
/// ⚠️ **不要**拿它当普通正文色——浅色主题下白字画在白底上就是看不见（这是本项目
/// 踩过的坑：正文色一律走 [`crate::ui::kit::text_primary`] / `text_secondary`）。
pub fn on_accent() -> Color {
    Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    }
}

/// 居中提示（加载中转圈 / 纯文案）。
fn centered_note(text: String, spinning: bool) -> View {
    // 转圈与文案是两个分支，不能用 `Vec<View>`：reactor 的 `IntoViews` 只覆盖
    // `()` 与定长元组、**不覆盖 `Vec`**（编译期就报 trait 不满足），单个
    // `TextBlock` 也要包成 `(x,)` 元组。所以按 `spinning` 各建一个分支。
    let inner = if spinning {
        StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .children((
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(40.0)
                    .height(40.0),
                kit::text_block(text).foreground(kit::text_secondary()),
            ))
    } else {
        StackPanel::new()
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .children((kit::text_block(text).foreground(kit::text_secondary()),))
    };
    Border::new()
        .padding(Thickness::new(0.0, 24.0, 0.0, 24.0))
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .content(inner).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 列数：随宽度递增、封顶 [`MAX_COLS`]、**下限 1**。
    ///
    /// 下限 1 是硬要求：`cols` 会进 `div_ceil(cols)`，取 0 直接 panic。
    #[test]
    fn grid_columns_scale_and_clamp() {
        assert_eq!(grid_columns(0.0, PGC_CARD_W, PGC_CARD_GAP), 1, "宽度 0 也要 1 列");
        assert_eq!(grid_columns(100.0, PGC_CARD_W, PGC_CARD_GAP), 1, "比一卡还窄仍 1 列");
        assert_eq!(grid_columns(380.0, PGC_CARD_W, PGC_CARD_GAP), 2, "刚好放下 2 列");
        assert_eq!(grid_columns(9999.0, PGC_CARD_W, PGC_CARD_GAP), MAX_COLS);
        assert_eq!(grid_columns(f64::NAN, PGC_CARD_W, PGC_CARD_GAP), 1, "NaN 兜 1");
        assert_eq!(grid_columns(f64::INFINITY, PGC_CARD_W, PGC_CARD_GAP), 1, "∞ 兜 1");
        assert_eq!(
            grid_columns(-500.0, PGC_CARD_W, PGC_CARD_GAP),
            1,
            "负宽（导航栏折叠瞬间）不能变 0 列"
        );
    }

    /// 列宽必须为正：封面高度 = 列宽 × 比例，列宽为 0 会得到 0 高封面。
    #[test]
    fn column_width_stays_positive() {
        for avail in [0.0, 1.0, 100.0, 380.0, 1440.0, 9999.0] {
            let cols = grid_columns(avail, PGC_CARD_W, PGC_CARD_GAP);
            let w = column_width(avail, cols, PGC_CARD_GAP);
            assert!(w >= 1.0, "available={avail} 算出 col_w={w}");
        }
        assert_eq!(column_width(f64::NAN, 3, PGC_CARD_GAP), 1.0);
    }

    /// 行数：末尾不满一行也要占一行，且不能是 0（否则空列表塌成空块）。
    #[test]
    fn row_count_rounds_up() {
        let cols = grid_columns(1440.0, PGC_CARD_W, PGC_CARD_GAP);
        assert!(cols >= 1);
        assert_eq!(0usize.div_ceil(cols).max(1), 1, "0 张也要占一行");
        assert_eq!(cols.div_ceil(cols).max(1), 1);
        assert_eq!((cols + 1).div_ceil(cols), 2);
        assert_eq!((cols * 3 + 5).div_ceil(cols), 4);
    }

    /// 竖版封面比例必须是"高 > 宽"（3:4）。写反了（横版）会让整个网格错位。
    #[test]
    fn cover_ratio_is_portrait() {
        assert!(PGC_COVER_RATIO > 1.0, "竖版封面高应大于宽（现在 {PGC_COVER_RATIO}）");
    }

    /// 时间表列数同样不能是 0（它也进 `div_ceil`）。
    #[test]
    fn timeline_columns_never_zero() {
        for avail in [0.0, 50.0, 300.0, 1440.0, 9999.0] {
            let cols = grid_columns(avail, TIMELINE_DAY_W, TIMELINE_FOOT_GAP);
            assert!(cols >= 1, "available={avail} 算出 cols={cols}");
        }
    }
}
