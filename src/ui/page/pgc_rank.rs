//! PGC 页（番剧 / 影视）—— 顶栏「番剧」「影视」两个 tab 的内容。
//!
//! 布局对齐 PiliNara 的 PGC 页（用户截图）：
//!
//! ```text
//! ┌──────────────────────────────────────────┐
//! │ [周四][周五][周六][周日]…  ← 追番时间表条   │
//! │  ┌──┐┌──┐┌──┐┌──┐         │  ← 今日更新     │
//! │  └──┘└──┘└──┘└──┘         │
//! ├──────────────────────────────────────────┤
//! │ 推荐                                     │
//! │ [卡][卡][卡][卡]…                         │
//! │ [卡][卡][卡][卡]…                         │
//! └──────────────────────────────────────────┘
//! ```
//!
//! # 为什么 PGC 页要单独一个模块
//!
//! PGC（番剧/电影/剧集）**不是普通投稿**：卡片形态是"横版封面 + 评分 + 更新至第
//! N 话 + 追番数"，数据源是 `/pgc/web/rank/list`（参数 `season_type`）与
//! `/pgc/web/timeline`（参数 `types`），与首页分区的
//! `/x/web-interface/ranking/v2`（参数 `rid`）是两套完全不同的东西。硬塞进
//! [`crate::ui::page::home`] 只会让那个文件同时管两种卡片形态，越改越乱。
//!
//! 点击卡片进 [`crate::window::pgc::open_pgc_window`]（已有详情窗口），本模块
//! 不碰播放器。

use windows_reactor::*;

use crate::api::season_rank::PgcRankCard;
use crate::api::season_timeline::TimelineDay;
use crate::model::fmt_count;
use crate::ui::kit;

/// 横排卡片的目标宽度（DIP）。
///
/// 160 是"能看清封面上的番剧名 + 标题不断太多字"的平衡点；比首页瀑布流的卡片
/// 宽（因为 PGC 是横向卡，封面本身就是横的）。
const PGC_CARD_W: f64 = 160.0;
/// 横排卡片间距（DIP）。
const PGC_CARD_GAP: f64 = 10.0;
/// 卡片封面高宽比：PGC 官方横版封面是 16:9。
const PGC_COVER_RATIO: f64 = 16.0 / 9.0;
/// 分区标题行高（DIP）。
const SECTION_TITLE_H: f64 = 40.0;
/// 时间表条的日期头高（DIP）。
const TIMELINE_HEAD_H: f64 = 28.0;
/// 时间表单日块宽（DIP）——一个"周四 + 封面 + 更新到"的小格。
const TIMELINE_DAY_W: f64 = 132.0;
/// 时间表封面边长的下限（DIP，正方形）。窄窗口下列宽可能小于它，此时就按这个
/// 下限画（多出的部分被 `Star` 列拉伸，封面不会变形）。
const TIMELINE_COVER_MIN: f64 = 76.0;
/// 时间表封面边长的上限（DIP）。防超宽屏解出一张巨大位图。
const TIMELINE_COVER_MAX: f64 = 132.0;

/// PGC 页渲染。
///
/// - `days` —— 追番时间表（可空：拉失败或当天没更新时那条就不画）。
/// - `cards` —— 推荐榜单。
/// - `on_retry` / `on_open` —— 重试 / 点卡片进详情。
///
/// **加载中/空态/错误三态的判据与首页一致**（见 `home_ui`）：`!requested`
/// （组件首帧，请求还没发出）要显示"加载中"而不是"空"，否则会先闪一下
/// "暂无内容"。
#[allow(clippy::too_many_arguments)]
pub fn pgc_ui(
    days: &[TimelineDay],
    cards: &[PgcRankCard],
    // `available`：内容区可用宽（DIP，`app.rs` 的 `content_w`）。列数由它算出
    // ——见 [`pgc_grid`] 里"为什么不做横向滚动"那段。
    available: f64,
    season_type: i32,
    error: Option<String>,
    busy: bool,
    requested: bool,
    on_retry: impl Fn() + Clone + 'static,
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
            {
                let retry = on_retry.clone();
                move || retry()
            },
        ),
        None => View::empty(),
    };

    // 一把 `Vec<KeyedView>` 装下整页各段（而不是每段套一层 StackPanel）：`rows`
    // 的长度本来就不定（时间表段按有没有数据决定），套多层只是多几层节点。
    let mut rows: Vec<KeyedView> = Vec::with_capacity(4);
    rows.push(KeyedView::new("err", error_bar));
    if !days.is_empty() {
        rows.push(KeyedView::new(
            "timeline",
            timeline_strip(days, available, on_open.clone()),
        ));
    }
    // 「推荐」段标题。PiliNara 这一行右侧有「查看更多」，但榜单接口一次就返回
    // 全榜（约 100 条），没有"更多"可看——所以这里不放，避免给一个点不动的按钮。
    rows.push(KeyedView::new(
        "section",
        Border::new()
            .height(SECTION_TITLE_H)
            .padding(Thickness::new(4.0, 0.0, 0.0, 0.0))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .content(kit::body_strong("推荐")),
    ));
    rows.push(KeyedView::new("grid", pgc_grid(cards, available, on_open)));

    ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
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
}

/// 追番时间表条：日期头 + 那一整天的封面横排。
///
/// **日期头与内容分离**（而不是每格自带日期）是因为头要在横排上方常驻——
/// 一格自带日期的话滚过去就看不到"今天在哪"，而时间表条的核心用途就是"今天
/// 有什么更新"。
///
/// 这里只画**第一天**（通常是今天）：时间表一次给 7~13 天，全画出来就是一屏
/// 全是封面、榜单被挤到看不见——PiliNara 也是只展示今天。要看别的日期得进
/// 「追番」页（那个功能本项目还没有）。
fn timeline_strip(
    days: &[TimelineDay],
    available: f64,
    on_open: impl Fn(u64) + Clone + 'static,
) -> View {
    let Some(day) = days.first() else {
        return View::empty();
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
        .border_brush(kit::card_border())
        .border_thickness(Thickness::new(0.0, 0.0, 0.0, 1.0))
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
        )
}

/// 时间表封面卡间距（DIP）。
const TIMELINE_CARD_GAP: f64 = 12.0;

/// 时间表单日网格：方形卡，按可用宽算列数（**不横滚**，理由同 [`pgc_grid`]）。
///
/// 列数用"每列至少 [`TIMELINE_DAY_W`] 宽"算，与推荐区的 `PGC_CARD_W` 不同档：
/// 时间表卡是正方形、比推荐卡窄，多排几列才填得满一行。
///
/// key 用 `season_id` + 下标：同一天可能有两集同一季（同一天更新两话），只用
/// `season_id` 会撞 keyed 唯一约束（reactor 遇重复 key 会直接关掉那个窗口的
/// pump，用户侧表现为"列表卡住不动"）。
fn timeline_grid(
    eps: &[crate::api::season_timeline::TimelineEpisode],
    available: f64,
    on_open: impl Fn(u64) + Clone + 'static,
) -> View {
    let cols = ((available + TIMELINE_CARD_GAP) / (TIMELINE_DAY_W + TIMELINE_CARD_GAP))
        .floor()
        .max(1.0) as usize;
    let col_w = ((available - TIMELINE_CARD_GAP * (cols as f64 - 1.0)) / cols as f64).max(1.0);
    let rows = eps.len().div_ceil(cols).max(1);
    let mut row_views: Vec<KeyedView> = Vec::with_capacity(rows);
    for r in 0..rows {
        let mut cells: Vec<KeyedView> = Vec::with_capacity(cols);
        for (i, ep) in eps.iter().skip(r * cols).take(cols).enumerate() {
            let sid = ep.season_id;
            let open = on_open.clone();
            cells.push(KeyedView::new(
                format!("tl-{sid}-{i}"),
                timeline_ep_card(ep, col_w, move || open(sid)),
            ));
        }
        if cells.is_empty() {
            break;
        }
        row_views.push(KeyedView::new(
            format!("tlrow{r}"),
            Grid::new()
                .columns(std::iter::repeat_n(GridLength::Star(1.0), cols))
                .column_spacing(TIMELINE_CARD_GAP)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(cells),
        ));
    }
    StackPanel::new()
        .spacing(TIMELINE_CARD_GAP)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .keyed_children(row_views)
}

/// 时间表封面卡：方形封面 + 番剧名 + 「更新至第 N 话」。
fn timeline_ep_card(
    ep: &crate::api::season_timeline::TimelineEpisode,
    col_w: f64,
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
        Err(_) => View::empty(),
    };
    // 「更新至第12话」——`pub_index` 是纯数字（如 "12"），补上"更新至…话"才读得懂。
    let sub = if ep.pub_index.is_empty() {
        ep.pub_time.clone()
    } else {
        format!("更新至第{}话", ep.pub_index)
    };
    Border::new()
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
                                .font_size(13.0)
                                .max_lines(1)
                                .text_trimming(TextTrimming::CharacterEllipsis),
                            kit::caption(sub).max_lines(1),
                        )),
                ),
        )
}

/// 横排网格（自适应列数，**不横滚**）。
///
/// # 为什么不做横向滚动
///
/// 试过，做不下去也不想做：
/// - WinUI 原生 `ScrollViewer` 横滚只能靠 Shift+滚轮 / 触控板横滑 / 拖滚动条，
///   **普通鼠标滚轮是竖向的**——用户压根发现不了有东西在右边；
/// - 本项目另一条横滚（首页分区 chip 行）是自己用 `translation` 手管偏移做的，
///   实测鼠标横滚与方向键都不灵；
/// - 横排网格一旦放不下就"藏内容"，而榜单是"看排名"的内容，藏一列等于排名不全。
///
/// 所以改成**网格按真实可用宽度算列数**（`available` 由 `app.rs` 的 `content_w`
/// 传进来，与首页瀑布流同一套列数口径）：放得下就并排，放不下就少一列，
/// 永远不会藏内容。
fn pgc_grid(
    cards: &[PgcRankCard],
    available: f64,
    on_open: impl Fn(u64) + Clone + 'static,
) -> View {
    let cols = pgc_grid_columns(available);
    // Star 列要均分：`col_w` 是每列**实际拿到的**宽度（扣掉间距），封面高度按它算
    // 才不会在窗口缩放时比例错位。
    let col_w = ((available - PGC_CARD_GAP * (cols as f64 - 1.0)) / cols as f64).max(1.0);
    let rows = cards.len().div_ceil(cols).max(1);
    let mut row_views: Vec<KeyedView> = Vec::with_capacity(rows);
    for r in 0..rows {
        let mut children: Vec<KeyedView> = Vec::with_capacity(cols);
        for card in cards.iter().skip(r * cols).take(cols) {
            children.push(KeyedView::new(
                // key 用 season_id（稳定身份），不能用 idx——刷新后顺序会变，
                // 而 reactor 撞重复 key 会直接关掉那个窗口的 pump。
                format!("pgc-{}", card.season_id),
                pgc_card(card, col_w, {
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
        .keyed_children(row_views)
}

/// 自适应列数：每列至少 [`PGC_CARD_W`] 宽，上限 8 列（再宽就没法一眼扫完）。
///
/// **纯函数**（抽出来便于单测）：与首页瀑布流的 `cols` 同口径——"整行放得下
/// 几颗"，只是这里多了个上限 8。
///
/// ⚠️ 返回 0 时（宽度算出负数 / NaN）必须兜成 1，否则 `div_ceil(0)` 直接 panic。
fn pgc_grid_columns(available: f64) -> usize {
    if !available.is_finite() {
        return 1;
    }
    let by_width = ((available + PGC_CARD_GAP) / (PGC_CARD_W + PGC_CARD_GAP)).floor();
    // `as usize` 对负数是饱和转换（→0），.floor() 对 NaN 也是 0，所以
    // 非有限值在上一行已经走了 early return，这里 clamp 到 [1, 8]。
    (by_width as usize).clamp(1, 8)
}

/// 单张 PGC 卡：横版封面 + 标题 + 更新信息 + 播放/追番数。
///
/// `col_w` 是这一格的实际宽度（由 [`pgc_grid_columns`] 按可用宽算出来、再均分
/// 得到）。封面高度**跟着 `col_w` 走**（16:9）——写死高度的话窗口一变窄封面就
/// 被 `UniformToFill` 裁切，封面上的番剧名会被切掉。
fn pgc_card(card: &PgcRankCard, col_w: f64, on_click: impl Fn() + Clone + 'static) -> View {
    let cover_h = col_w / PGC_COVER_RATIO;
    // `decode_width` 是**解码后的像素宽**，不是 DIP：150% DPI 下 1 DIP = 1.5 物理
    // 像素，所以按 `col_w * 1.5` 取整并夹在 [160, 400]：夹上界是防超宽屏解出
    // 一张 1200px 宽的位图（≈2MB/张，100 张就是 200MB——这类"内存暴涨"就是这么
    // 来的），夹下界是防极窄窗口解出看不清的 60px 缩略图。
    let decode_w = ((col_w * 1.5).round() as i32).clamp(160, 400);
    let cover: View = match Image::new().source(crate::core::image_cache::display_uri(&card.cover))
    {
        Ok(img) => img
            .decode_width(decode_w)
            .stretch(Stretch::UniformToFill)
            .height(cover_h)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
        Err(_) => View::empty(),
    };
    let cover = Border::new()
        .corner_radius(8.0)
        .background(kit::card_bg())
        .width(col_w)
        .content(cover);

    // 角标：评分（如「8.8」）优先，它更"档案感"；没有评分才退到「更新至第 N 话」；
    // 再没有就画 B站的权益角标（「大会员」「独家」）——那是真实信息，藏起来是浪费。
    let badge_text: Option<(&str, Color)> = match (&card.rating, &card.index_show, &card.badge) {
        (Some(r), _, _) => Some((r.as_str(), kit::accent())),
        (None, Some(i), _) => Some((i.as_str(), kit::accent())),
        (None, None, Some(b)) => Some((b.as_str(), kit::text_primary())),
        (None, None, None) => None,
    };
    let badge: View = match badge_text {
        Some((t, fg)) => Border::new()
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Bottom)
            .margin(4.0)
            .content(badge_pill(t, fg)),
        None => View::empty(),
    };

    // 角标叠在封面右下：Grid 的行列都是单列/单行，两个子元素自然叠在一起。
    let cover_with_badge = Grid::new()
        .columns([GridLength::Star(1.0)])
        .rows([GridLength::Auto])
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((cover, badge));

    Border::new()
        .width(col_w)
        .corner_radius(8.0)
        .background(kit::card_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .on_tapped(on_click)
        .content(
            Border::new()
                .padding(8.0)
                .content(
                    StackPanel::new()
                        .spacing(6.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .children((
                            cover_with_badge,
                            kit::text_block(card.title.as_str())
                                .font_size(13.0)
                                .max_lines(2)
                                .text_wrapping(TextWrapping::Wrap)
                                .text_trimming(TextTrimming::CharacterEllipsis),
                            // 播放 / 追番：两个数挤一行（`·` 分隔）。
                            kit::caption(format!(
                                "◉ {}　♡ {}",
                                fmt_count(card.view),
                                fmt_count(card.follow)
                            )),
                        )),
                ),
        )
}

/// 小圆角标签（评分 / 更新信息）。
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
        )
}

/// 居中提示（加载中转圈 / 纯文案）。
fn centered_note(text: String, spinning: bool) -> View {
    // 转圈与文案是两个分支，不能用 `Vec<View>` 一次拼完：reactor 的 `IntoViews`
    // 只覆盖 `()` 与定长元组、**不覆盖 `Vec`**（编译期就报 trait 不满足）。
    // 单个 `TextBlock` 也要包成 `(x,)` 元组。所以按 `spinning` 各建一个分支。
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
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .content(inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 列数：随宽度递增、封顶 8、**下限 1**。
    ///
    /// 下限 1 是硬要求：`cols` 会进 `div_ceil(cols)`，取 0 直接 panic（首页
    /// 那边靠 `.max(2)` 躲过，这里没那个兜底）。
    #[test]
    fn grid_columns_scale_and_clamp() {
        assert_eq!(pgc_grid_columns(0.0), 1, "宽度 0 也要 1 列，不能是 0");
        assert_eq!(pgc_grid_columns(100.0), 1, "比一卡还窄时仍 1 列");
        assert_eq!(pgc_grid_columns(340.0), 2, "刚好放下 2 列");
        assert_eq!(pgc_grid_columns(1440.0), 8, "宽屏封顶 8 列");
        assert_eq!(pgc_grid_columns(9999.0), 8, "再宽也不超过 8 列");
        // 非有限值（窗口尺寸回调还没量到时可能是 NaN）必须兜住，不能变 0。
        assert_eq!(pgc_grid_columns(f64::NAN), 1);
        assert_eq!(pgc_grid_columns(f64::INFINITY), 1);
        assert_eq!(pgc_grid_columns(-500.0), 1, "负宽（导航栏折叠瞬间）不能变 0 列");
    }

    /// 列宽均分后必须为正：封面高度 = 列宽 / 16:9，列宽为 0 会得到 0 高封面
    /// （整行卡塌成一条线）。
    #[test]
    fn column_width_stays_positive() {
        for avail in [0.0, 1.0, 100.0, 340.0, 1440.0, 9999.0] {
            let cols = pgc_grid_columns(avail) as f64;
            let col_w = ((avail - PGC_CARD_GAP * (cols - 1.0)) / cols).max(1.0);
            assert!(col_w >= 1.0, "available={avail} 算出 col_w={col_w}");
        }
    }

    /// 行数：末尾不满一行也要占一行，且不能是 0（否则空列表塌成空块）。
    #[test]
    fn row_count_rounds_up() {
        let cols = pgc_grid_columns(1440.0);
        assert!(cols >= 1);
        assert_eq!(0usize.div_ceil(cols).max(1), 1, "0 张也要占一行");
        assert_eq!(cols.div_ceil(cols).max(1), 1);
        assert_eq!((cols + 1).div_ceil(cols), 2);
        assert_eq!((cols * 3 + 5).div_ceil(cols), 4);
    }

    /// 时间表列数同样不能是 0（它也进 `div_ceil`）。
    #[test]
    fn timeline_columns_never_zero() {
        for avail in [0.0, 50.0, 300.0, 1440.0, 9999.0] {
            let cols = ((avail + TIMELINE_CARD_GAP) / (TIMELINE_DAY_W + TIMELINE_CARD_GAP))
                .floor()
                .max(1.0) as usize;
            assert!(cols >= 1, "available={avail} 算出 cols={cols}");
        }
    }
}