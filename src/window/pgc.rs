//! 番剧 / 影视详情窗口（PGC）。
//!
//! 上游对照：PiliPlus 的 PGC 详情在视频页 intro tab
//! （`lib/pages/video/introduction/pgc/view.dart` 的信息面板 +
//! `widgets/pgc_panel.dart` 的横向剧集条 + `widgets/intro_detail.dart` 的详情弹窗）。
//! 本仓库做成**独立窗口**：搜索页「番剧」「影视」结果点开即进，不必先有播放器。
//!
//! 信息结构（全部来自 `/pgc/view/web/season`，见 [`crate::api::pgc`]）：
//! 封面 + 评分角标 / 标题 + 追番按钮 / 播放·弹幕·追番数 / 地区·类型·开播·更新状态 /
//! 简介 / 演职人员 / **选集网格**（正片 + 花絮PV分组）/ 相关联的季。
//!
//! 播放入口：每话点开走 [`crate::window::player::open_player_window`]（bvid）——
//! 这是播放器窗口对外唯一的开窗接口，本模块不改 player.rs。
//!
//! ⚠️ 迁移说明：与 `window/up.rs` 同一套开窗姿势——`open_pgc_window` 只把请求投入
//! [`crate::core::window_bus`]，由根组件 tick drain 后
//! `cx.open_window(View::component::<PgcWindow>(season_id))`。

use std::sync::{Arc, Mutex};

use windows_reactor::*;

use crate::model::{PgcDetailModel, PgcEpisodeModel, episode_labels, fmt_count};
use crate::ui::kit;

/// 单张剧集卡片的目标宽度（DIP）与列间距：列数按窗口宽度算，见
/// [`episode_grid_columns`]。
const EP_CARD_W: f64 = 148.0;
const EP_GAP: f64 = 10.0;

/// 动态长度的子视图列表 → 一个片段视图。
///
/// reactor 的 `IntoViews` 只覆盖 `()` / 定长数组 / 元组，**没有 `Vec`**
/// （`windows-rs` 的 `crates/libs/reactor/src/element.rs:1438`），所以数量在
/// 运行时才知道的子元素必须走 `keyed_fragment`（搜索结果列表也是这么做的）。
/// key 用"前缀 + 下标"：这些列表在一次加载完成后就不再变化，位置即身份。
fn frag(prefix: &str, items: Vec<View>) -> View {
    View::keyed_fragment(
        items
            .into_iter()
            .enumerate()
            .map(|(i, v)| KeyedView::new(format!("{prefix}-{i}"), v)),
    )
}

/// 剧集网格列数：按内容区宽度自适应（3~8 列）。
///
/// 纯函数（可单测）：卡片目标宽 [`EP_CARD_W`]、间距 [`EP_GAP`]，至少 3 列
/// （再少一屏放不下几话）、最多 8 列（再多的列宽不足以放下"第12话 + 副标题"）。
pub fn episode_grid_columns(content_width: f64) -> usize {
    let usable = content_width.max(0.0);
    (((usable + EP_GAP) / (EP_CARD_W + EP_GAP)).floor() as usize).clamp(3, 8)
}

/// 打开番剧 / 影视详情窗口（season_id）。
pub fn open_pgc_window(season_id: u64) {
    crate::core::diag::diag(format!(
        "[pgc_window] open_pgc_window season_id={season_id}（搜索页 → PGC 详情窗口）"
    ));
    crate::core::window_bus::request(crate::core::window_bus::WindowRequest::Pgc { season_id });
}

/// 打开播放窗口：直接投递开窗总线请求（与 `window/up.rs` 的 `request_player` 同款；
/// `player::open_player_window` 本身就是同一个请求的包装）。
fn request_player(bvid: String, label: String) {
    crate::core::diag::diag(format!("[pgc_window] 打开播放窗口 bvid={bvid} 剧集={label}"));
    crate::core::window_bus::request(crate::core::window_bus::WindowRequest::Player { bvid });
}

/// 番剧 / 影视详情窗口组件。
pub struct PgcWindow {
    season_id: u64,
    detail: Arc<Mutex<Option<PgcDetailModel>>>,
    error: Arc<Mutex<Option<String>>>,
    loading: bool,
    /// 追番状态：接口给的初值 + 用户本次操作后的本地位（`None` = 未登录/未知）
    followed: Option<bool>,
    follow_busy: bool,
    follow_error: Option<String>,
    /// 窗口客户区尺寸（列数随宽度自适应）
    window_size: (f64, f64),
}

/// 详情窗口消息
#[derive(Debug)]
pub enum PgcMsg {
    Loaded(Result<PgcDetailModel, String>),
    Followed(Result<bool, String>),
    /// 追番点击（`target` = 目标状态：true 追 / false 取消）
    RequestFollow { target: bool },
    Reload,
    Resized(f64, f64),
    /// 外观（明暗/材质/动画）变更 → 重渲染跟随
    AppearanceChanged,
}

impl PgcWindow {
    fn spawn_load(&self, cx: &ComponentContext<Self>) {
        let season_id = self.season_id;
        cx.spawn_background(move |_cancel| PgcMsg::Loaded(crate::api::pgc::pgc_detail(season_id)));
    }

    fn spawn_follow(&self, cx: &ComponentContext<Self>, target: bool) {
        let season_id = self.season_id;
        cx.spawn_background(move |_cancel| {
            PgcMsg::Followed(crate::api::pgc::set_pgc_follow(season_id, target))
        });
    }
}

impl Component for PgcWindow {
    type Input = u64;
    type Message = PgcMsg;

    fn create(input: &u64, cx: &ComponentContext<Self>) -> Self {
        // 外观变更广播（与 UP 空间窗口同一套：设置页改完，靠这条消息把窗口叫醒重绘）。
        // 判活用 `is_alive()`，不能用 `send()` 的返回值（队列瞬时占满 != 窗口已死）。
        let appearance_tx = cx.sender();
        crate::prefs::appearance::subscribe_checked(move || {
            if !appearance_tx.is_alive() {
                return false;
            }
            let _ = appearance_tx.send(PgcMsg::AppearanceChanged);
            true
        });
        let win = Self {
            season_id: *input,
            detail: Arc::new(Mutex::new(None)),
            error: Arc::new(Mutex::new(None)),
            loading: true,
            followed: None,
            follow_busy: false,
            follow_error: None,
            // 与 window_visuals 的 client_size 一致；resize 事件到达后更新
            window_size: (1000.0, 760.0),
        };
        win.spawn_load(cx);
        win
    }

    fn update(&mut self, m: PgcMsg, cx: &ComponentContext<Self>) {
        match m {
            PgcMsg::Loaded(Ok(d)) => {
                // 接口给的追番状态先落地；用户本次会话操作过的以本地位为准
                if self.followed.is_none() {
                    self.followed = d.followed;
                }
                *self.detail.lock().unwrap() = Some(d);
                *self.error.lock().unwrap() = None;
                self.loading = false;
            }
            PgcMsg::Loaded(Err(e)) => {
                *self.error.lock().unwrap() = Some(e);
                self.loading = false;
            }
            PgcMsg::RequestFollow { target } => {
                if self.follow_busy {
                    return;
                }
                self.follow_busy = true;
                self.follow_error = None;
                self.spawn_follow(cx, target);
            }
            PgcMsg::Followed(Ok(relation)) => {
                self.follow_busy = false;
                self.followed = Some(relation);
            }
            PgcMsg::Followed(Err(e)) => {
                self.follow_busy = false;
                self.follow_error = Some(e);
            }
            PgcMsg::Reload => {
                self.loading = true;
                self.spawn_load(cx);
            }
            PgcMsg::Resized(w, h) => self.window_size = (w, h),
            PgcMsg::AppearanceChanged => {}
        }
    }

    fn view(&self, _input: &u64, cx: &mut ViewContext<Self>) -> View {
        pgc_detail_view(self, cx)
    }
}

/// 详情窗口渲染（纯渲染 + 事件入队；状态由 [`PgcWindow`] 持有）。
pub fn pgc_detail_view(win: &PgcWindow, cx: &mut ViewContext<PgcWindow>) -> View {
    let detail_guard = win.detail.lock().unwrap();
    let detail = detail_guard.as_ref();
    let title = detail
        .map(|d| d.title.clone())
        .unwrap_or_else(|| format!("番剧 {}", win.season_id));
    cx.window_title(format!("{title} - Bili-rs"));
    cx.window_visuals(
        crate::prefs::appearance::get().apply(WindowVisuals::new().client_size(1000.0, 760.0)),
    );
    let sender = cx.sender();
    {
        let sender = sender.clone();
        cx.on_window_size(move |size: WindowSize| {
            let _ = sender.send(PgcMsg::Resized(size.width, size.height));
        });
    }

    let loading = win.loading;
    let error = win.error.lock().unwrap().clone();
    let body: View = match detail {
        Some(d) => detail_body(
            d,
            PgcViewState {
                window_width: win.window_size.0,
                followed: win.followed,
                follow_busy: win.follow_busy,
                follow_error: win.follow_error.as_deref(),
                logged_in: crate::api::auth::is_logged_in(),
            },
            &sender,
        ),
        None if loading => center_hint(
            StackPanel::new()
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    ProgressRing::new()
                        .is_active(true)
                        .is_indeterminate(true)
                        .width(48.0)
                        .height(48.0),
                    kit::text_block(format!("正在加载番剧详情（season_id={}）…", win.season_id))
                        .foreground(kit::text_secondary()),
                ))
                .into(),
        ),
        None => {
            center_hint(
                StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        kit::text_block("番剧详情加载失败")
                            .font_size(18.0)
                            .font_weight(FontWeight::BOLD),
                        kit::caption(
                            error.unwrap_or_else(|| "接口没有返回内容".to_string()),
                        )
                        .foreground(kit::text_secondary())
                        .max_lines(3),
                        {
                            let sender = sender.clone();
                            Button::new()
                                .on_click(move || {
                                    let _ = sender.send(PgcMsg::Reload);
                                })
                                .content("重试")
                        },
                    ))
                    .into(),
            )
        }
    };
    body
}

/// 详情渲染所需的状态快照（避免渲染函数再解引用组件字段）
struct PgcViewState<'a> {
    window_width: f64,
    followed: Option<bool>,
    follow_busy: bool,
    follow_error: Option<&'a str>,
    logged_in: bool,
}

/// 详情主体（滚动区）
fn detail_body(d: &PgcDetailModel, st: PgcViewState<'_>, sender: &LocalSender<PgcMsg>) -> View {
    let content_w = (st.window_width - 40.0).max(360.0);

    // ===== 头部：竖版封面 + 信息面板 =====
    let cover = {
        let uri = crate::core::image_cache::display_uri(&d.cover);
        let img = Image::new()
            .source(uri)
            .unwrap_or_else(|_| Image::new())
            .stretch(Stretch::UniformToFill)
            .width(168.0)
            .height(224.0);
        // 评分角标（无评分不写"0.0"）
        let badge = d.score.map(|score| {
            Border::new()
                .padding(6.0)
                .horizontal_alignment(HorizontalAlignment::Left)
                .vertical_alignment(VerticalAlignment::Bottom)
                .content(
                    Border::new()
                        .background(kit::accent())
                        .corner_radius(4.0)
                        .padding(Thickness::new(8.0, 3.0, 8.0, 3.0))
                        .content(kit::caption(format!("评分 {score:.1}")).foreground(Color {
                            a: 255,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                        })),
                )
        });
        let stack: View = match badge {
            Some(b) => Grid::new()
                .width(168.0)
                .height(224.0)
                .children((img, b))
                .into(),
            None => img.into(),
        };
        Border::new().corner_radius(8.0).content(stack)
    };

    let mut info: Vec<View> = Vec::new();
    info.push(
        kit::text_block(d.title.clone())
            .font_size(22.0)
            .font_weight(FontWeight::BOLD)
            .foreground(kit::text_primary())
            .text_wrapping(TextWrapping::Wrap)
            .max_lines(2)
            .into(),
    );
    // 副标题行：地区 · 类型 · 开播 · 更新状态
    {
        let mut parts: Vec<String> = Vec::new();
        if !d.areas.is_empty() {
            parts.push(d.areas.join("·"));
        }
        if !d.styles.is_empty() {
            parts.push(d.styles.join("·"));
        }
        if !d.pub_time_show.is_empty() {
            parts.push(format!("{}开播", d.pub_time_show));
        }
        let mut line = parts.join("  ");
        if !d.new_ep_desc.is_empty() {
            if !line.is_empty() {
                line.push_str("  ");
            }
            line.push_str(&d.new_ep_desc);
        }
        if !line.is_empty() {
            info.push(
                kit::caption(line)
                    .foreground(kit::text_secondary())
                    .text_wrapping(TextWrapping::Wrap)
                    .into(),
            );
        }
    }
    // 数字行：播放 / 弹幕 / 追番人数 —— 用户要的"该有的数字不要省"
    info.push(
        kit::caption(format!(
            "播放 {}   弹幕 {}   {} {}",
            fmt_count(d.views),
            fmt_count(d.danmakus),
            fmt_count(d.follow_count),
            d.follow_label(),
        ))
        .foreground(kit::text_secondary())
        .into(),
    );
    if d.score_count > 0 {
        info.push(
            kit::caption(format!(
                "{} 人评分   共 {} 话",
                fmt_count(d.score_count),
                d.total_episodes()
            ))
            .foreground(kit::text_secondary())
            .into(),
        );
    } else {
        info.push(
            kit::caption(format!("共 {} 话", d.total_episodes()))
                .foreground(kit::text_secondary())
                .into(),
        );
    }

    // 操作行：播放第一话 + 追番/追剧
    {
        let mut actions: Vec<View> = Vec::new();
        // 第一个可播的话 + 它在**正片里的真实下标**：话号标签必须用真实下标，
        // 否则"正片第 1、2 话没有独立稿件"时按钮会写成"播放第1话"而实际播的是
        // 第 3 话（用户点开发现不是第 1 话，只会以为点错了）。
        let playable = d
            .episodes
            .iter()
            .enumerate()
            .find(|(_, e)| e.playable())
            .or_else(|| {
                d.sections
                    .iter()
                    .flat_map(|s| s.episodes.iter())
                    .enumerate()
                    .find(|(_, e)| e.playable())
            });
        if let Some((idx, ep)) = playable {
            let (label, _) = episode_labels(idx, &ep.title, &ep.long_title);
            let bvid = ep.bvid.clone();
            let action_label = label.clone();
            actions.push(
                Button::new()
                    .background(kit::accent())
                    .foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    })
                    .corner_radius(8.0)
                    .padding(Thickness::new(20.0, 8.0, 20.0, 8.0))
                    .automation_name(format!("播放{label}"))
                    .on_click(move || request_player(bvid.clone(), action_label.clone()))
                    .content(format!("播放{label}"))
                    .into(),
            );
        }
        let follow_label = d.follow_label();
        let followed = st.followed.unwrap_or(false);
        let (btn_text, btn_bg) = if followed {
            (format!("已{follow_label}"), kit::panel_bg())
        } else {
            (follow_label.to_string(), kit::panel_bg())
        };
        let busy = st.follow_busy;
        let target = !followed;
        let season_hint = format!("{follow_label} season_id={}", d.season_id);
        actions.push(
            Button::new()
                .background(btn_bg)
                .foreground(if followed {
                    kit::text_secondary()
                } else {
                    kit::text_primary()
                })
                .corner_radius(8.0)
                .padding(Thickness::new(20.0, 8.0, 20.0, 8.0))
                .automation_name(season_hint)
                .on_click({
                    let sender = sender.clone();
                    let logged_in = st.logged_in;
                    move || {
                        // 未登录：直接把"要登录"投给主窗口（与 UP 空间页的登录按钮
                        // 同一条意图通道），不要假装点成功了
                        if !logged_in {
                            crate::core::diag::diag(format!(
                                "[pgc_window] 未登录，{follow_label}需要登录"
                            ));
                            crate::core::window_bus::request(
                                crate::core::window_bus::WindowRequest::OpenLogin,
                            );
                            return;
                        }
                        let _ = sender.send(PgcMsg::RequestFollow { target });
                    }
                })
                .content(if busy {
                    format!("{btn_text}…")
                } else {
                    btn_text
                })
                .into(),
        );
        info.push(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(10.0)
                .children((frag("act", actions),))
                .into(),
        );
    }
    if let Some(err) = st.follow_error {
        info.push(kit::inline_error(err.to_string(), {
            let sender = sender.clone();
            let target = !st.followed.unwrap_or(false);
            move || {
                let _ = sender.send(PgcMsg::RequestFollow { target });
            }
        }));
    }

    let header = Grid::new()
        .columns([GridLength::Auto, GridLength::STAR])
        .column_spacing(18.0)
        .children((
            Border::new().grid_column(0).content(cover),
            Border::new()
                .grid_column(1)
                .content(
                    StackPanel::new()
                        .spacing(8.0)
                        .children((frag("info", info),)),
                ),
        ));

    // ===== 简介 / 演职人员 =====
    let mut cards: Vec<View> = Vec::new();
    if !d.evaluate.is_empty() {
        cards.push(section_card(
            "简介",
            vec![
                kit::text_block(d.evaluate.clone())
                    .foreground(kit::text_primary())
                    .text_wrapping(TextWrapping::Wrap)
                    .into(),
            ],
        ));
    }
    {
        let mut rows: Vec<View> = Vec::new();
        if !d.actors.is_empty() {
            rows.push(
                kit::caption(format!("演职人员：{}", d.actors))
                    .foreground(kit::text_secondary())
                    .text_wrapping(TextWrapping::Wrap)
                    .into(),
            );
        }
        if !d.staff.is_empty() {
            rows.push(
                kit::caption(format!("制作：{}", d.staff))
                    .foreground(kit::text_secondary())
                    .text_wrapping(TextWrapping::Wrap)
                    .into(),
            );
        }
        if !rows.is_empty() {
            cards.push(section_card("制作与声优", rows));
        }
    }

    // ===== 选集（正片 + 分组）=====
    if !d.episodes.is_empty() {
        cards.push(episode_section(
            format!("选集（共 {} 话）", d.episodes.len()),
            &d.episodes,
            content_w,
        ));
    }
    for section in &d.sections {
        cards.push(episode_section(
            format!("{}（{} 话）", section.title, section.episodes.len()),
            &section.episodes,
            content_w,
        ));
    }

    // ===== 相关联的季 =====
    if !d.seasons.is_empty() {
        let tiles: Vec<View> = d
            .seasons
            .iter()
            .map(|s| season_tile(s))
            .collect();
        cards.push(section_card("相关系列", tiles));
    }

    ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .content(
            StackPanel::new()
                .padding(Thickness::new(20.0, 16.0, 20.0, 24.0))
                .spacing(16.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    header,
                    frag("card", cards),
                )),
        )
        .into()
}

/// 带标题的信息卡（简介 / 制作 / 相关系列…）
fn section_card(title: &str, rows: Vec<View>) -> View {
    Border::new()
        .background(kit::card_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(10.0)
        .padding(14.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            StackPanel::new()
                .spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    kit::text_block(title.to_string())
                        .font_size(15.0)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .foreground(kit::text_primary()),
                    frag("row", rows),
                )),
        )
}

/// 剧集分组：标题 + 网格（列数按内容宽自适应）
fn episode_section(title: String, episodes: &[PgcEpisodeModel], content_w: f64) -> View {
    let cols = episode_grid_columns(content_w);
    let cells = episodes
        .iter()
        .enumerate()
        .map(|(i, ep)| {
            let (main, sub) = episode_labels(i, &ep.title, &ep.long_title);
            let card = episode_card(ep, &main, &sub);
            KeyedView::new(
                // key 必须唯一且稳定：同一季里 ep_id 不会重复，退化场景（首播/预告
                // 共用 ep_id）带上索引兜底，避免 reactor 的 DuplicateKey fault。
                format!("ep-{}-{i}", ep.ep_id),
                Border::new()
                    .grid_row((i / cols) as i32)
                    .grid_column((i % cols) as i32)
                    .content(card),
            )
        })
        .collect::<Vec<_>>();
    let row_count = episodes.len().div_ceil(cols);
    section_card(
        &title,
        vec![
            Grid::new()
                .columns(std::iter::repeat_n(GridLength::STAR, cols))
                .rows(std::iter::repeat_n(GridLength::Auto, row_count))
                .column_spacing(EP_GAP)
                .row_spacing(EP_GAP)
                .keyed_children(cells)
                .into(),
        ],
    )
}

/// 单话卡片：话号 + 副标题 + 时长/角标；可播 → 点击开播放窗口。
fn episode_card(ep: &PgcEpisodeModel, main: &str, sub: &str) -> View {
    let mut lines: Vec<View> = Vec::new();
    lines.push(
        kit::text_block(main.to_string())
            .font_size(14.0)
            .font_weight(FontWeight::SEMI_BOLD)
            .foreground(kit::text_primary())
            .max_lines(1)
            .text_trimming(TextTrimming::CharacterEllipsis)
            .into(),
    );
    if !sub.is_empty() {
        lines.push(
            kit::caption(sub.to_string())
                .foreground(kit::text_secondary())
                .max_lines(1)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .into(),
        );
    }
    let mut meta = String::new();
    if ep.duration_secs > 0 {
        meta.push_str(&fmt_duration(ep.duration_secs));
    }
    if !ep.badge.is_empty() {
        if !meta.is_empty() {
            meta.push_str("  ");
        }
        meta.push_str(&ep.badge);
    }
    if !meta.is_empty() {
        lines.push(
            kit::caption(meta)
                .foreground(kit::accent())
                .max_lines(1)
                .into(),
        );
    }
    let content: View = StackPanel::new()
        .spacing(3.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((frag("line", lines),))
        .into();
    if !ep.playable() {
        // 没有 bvid 的话开不了播放窗口（预告/花絮偶发）——灰掉而不是假装能点
        return Border::new()
            .background(kit::card_bg())
            .border_brush(kit::card_border())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(8.0)
            .padding(Thickness::new(10.0, 8.0, 10.0, 8.0))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .content(content);
    }
    let bvid = ep.bvid.clone();
    let label = format!("{main} {sub}").trim().to_string();
    Button::new()
        .background(kit::card_bg())
        .corner_radius(8.0)
        .padding(Thickness::new(10.0, 8.0, 10.0, 8.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .automation_name(format!("播放 {label}"))
        .on_click(move || request_player(bvid.clone(), label.clone()))
        .content(content)
}

/// 关联季 / 剧场版小卡
fn season_tile(s: &crate::model::PgcSeasonBrief) -> View {
    let uri = crate::core::image_cache::display_uri(&s.cover);
    let cover = Image::new()
        .source(uri)
        .unwrap_or_else(|_| Image::new())
        .stretch(Stretch::UniformToFill)
        .width(104.0)
        .height(138.0);
    let title = if s.badge.is_empty() {
        s.title.clone()
    } else {
        format!("{}（{}）", s.title, s.badge)
    };
    let body: View = StackPanel::new()
        .width(104.0)
        .spacing(4.0)
        .children((
            Border::new().corner_radius(6.0).content(cover),
            kit::caption(title)
                .foreground(kit::text_secondary())
                .max_lines(2)
                .text_trimming(TextTrimming::CharacterEllipsis),
        ))
        .into();
    let season_id = s.season_id;
    Button::new()
        .background(kit::card_bg())
        .corner_radius(8.0)
        .padding(8.0)
        .automation_name(format!("打开 {}", s.title))
        .on_click(move || open_pgc_window(season_id))
        .content(body)
}

/// 居中提示容器（加载中 / 失败）
fn center_hint(inner: View) -> View {
    Border::new()
        .padding(20.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(
            Grid::new()
                .rows([GridLength::STAR])
                .columns([GridLength::STAR])
                .children((Border::new()
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .content(inner),)),
        )
}

/// 秒 → "m:ss" / "h:mm:ss"（直接走全站同一实现，不另写一份换算）
fn fmt_duration(secs: u64) -> String {
    crate::model::fmt_duration(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_grid_columns_adapts_to_width() {
        assert_eq!(episode_grid_columns(360.0), 3, "窄窗口兜底 3 列");
        assert_eq!(episode_grid_columns(960.0), 6);
        assert_eq!(episode_grid_columns(4000.0), 8, "上限 8 列（再宽不再拆）");
        assert_eq!(episode_grid_columns(0.0), 3, "尺寸未测量时不能算出 0 列");
    }
}
