//! 专栏文章阅读窗口。
//!
//! 上游对照：PiliPlus 的专栏阅读页 `lib/pages/article/view.dart`
//! （标题 / 作者行（头像+昵称+发布时间，点开进作者空间）/ 正文 /
//! 底部操作栏数字）+ `widgets/html_render.dart`（正文渲染）。
//!
//! 正文按 [`crate::model::ArticleBlock`] 逐块渲染：段落 / 小标题 / 图片（含图注）/
//! 引用 / 列表 / 代码 / 分隔线。解析器在 [`crate::api::article`]（纯函数 + 单测），
//! 这里只负责排版。
//!
//! 图片：走 [`crate::core::image_cache::display_uri`]（本地缓存命中 → `file://`
//! 秒开，未命中 → 归一化后的网络地址）。**刻意不预取**正文图：缓存模块给
//! hdslb.com 图床加 `@480w_270h_1c.webp` 缩略后缀（`image_cache.rs` 的
//! `thumbnail_url`），正文大图被缩到 480 宽会明显发糊，宁可走原图。
//!
//! ⚠️ 迁移说明：与 `window/up.rs` 同一套开窗姿势——`open_article_window` 只把
//! 请求投入 [`crate::core::window_bus`]，由根组件 tick drain 后
//! `cx.open_window(View::component::<ArticleWindow>(cvid))`。

use std::sync::{Arc, Mutex};

use windows_reactor::*;

use crate::model::{ArticleBlock, ArticleDetailModel, fmt_count};
use crate::ui::kit;

/// 打开专栏阅读窗口（cvid = `Article.id`）。
pub fn open_article_window(cvid: i64) {
    crate::core::diag::diag(format!(
        "[article_window] open_article_window cvid={cvid}（搜索页 → 专栏阅读窗口）"
    ));
    crate::core::window_bus::request(crate::core::window_bus::WindowRequest::Article { cvid });
}

/// 专栏阅读窗口组件
pub struct ArticleWindow {
    cvid: i64,
    detail: Arc<Mutex<Option<ArticleDetailModel>>>,
    error: Arc<Mutex<Option<String>>>,
    loading: bool,
    window_size: (f64, f64),
}

/// 阅读窗口消息
#[derive(Debug)]
pub enum ArticleMsg {
    Loaded(Result<ArticleDetailModel, String>),
    Reload,
    Resized(f64, f64),
    AppearanceChanged,
}

impl ArticleWindow {
    fn spawn_load(&self, cx: &ComponentContext<Self>) {
        let cvid = self.cvid;
        cx.spawn_background(move |_cancel| {
            ArticleMsg::Loaded(crate::api::article::article_detail(cvid))
        });
    }
}

impl Component for ArticleWindow {
    type Input = i64;
    type Message = ArticleMsg;

    fn create(input: &i64, cx: &ComponentContext<Self>) -> Self {
        let appearance_tx = cx.sender();
        crate::prefs::appearance::subscribe_checked(move || {
            if !appearance_tx.is_alive() {
                return false;
            }
            let _ = appearance_tx.send(ArticleMsg::AppearanceChanged);
            true
        });
        let win = Self {
            cvid: *input,
            detail: Arc::new(Mutex::new(None)),
            error: Arc::new(Mutex::new(None)),
            loading: true,
            window_size: (900.0, 800.0),
        };
        win.spawn_load(cx);
        win
    }

    fn update(&mut self, m: ArticleMsg, cx: &ComponentContext<Self>) {
        match m {
            ArticleMsg::Loaded(Ok(d)) => {
                *self.detail.lock().unwrap() = Some(d);
                *self.error.lock().unwrap() = None;
                self.loading = false;
            }
            ArticleMsg::Loaded(Err(e)) => {
                *self.error.lock().unwrap() = Some(e);
                self.loading = false;
            }
            ArticleMsg::Reload => {
                self.loading = true;
                self.spawn_load(cx);
            }
            ArticleMsg::Resized(w, h) => self.window_size = (w, h),
            ArticleMsg::AppearanceChanged => {}
        }
    }

    fn view(&self, _input: &i64, cx: &mut ViewContext<Self>) -> View {
        article_view(self, cx)
    }
}

/// 阅读窗口渲染（纯渲染 + 事件入队）
pub fn article_view(win: &ArticleWindow, cx: &mut ViewContext<ArticleWindow>) -> View {
    let detail_guard = win.detail.lock().unwrap();
    let detail = detail_guard.as_ref();
    let title = detail
        .map(|d| d.title.clone())
        .unwrap_or_else(|| format!("专栏 {}", win.cvid));
    cx.window_title(format!("{title} - Bili-rs"));
    cx.window_visuals(
        crate::prefs::appearance::get().apply(WindowVisuals::new().client_size(900.0, 800.0)),
    );
    let sender = cx.sender();
    {
        let sender = sender.clone();
        cx.on_window_size(move |size: WindowSize| {
            let _ = sender.send(ArticleMsg::Resized(size.width, size.height));
        });
    }
    let loading = win.loading;
    let error = win.error.lock().unwrap().clone();
    let body: View = match detail {
        Some(d) => article_body(d, win.window_size.0, win.cvid),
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
                    kit::text_block(format!("正在加载专栏（cv{}）…", win.cvid))
                        .foreground(kit::text_secondary()),
                ))
                .into(),
        ),
        None => center_hint(
            StackPanel::new()
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    kit::text_block("专栏加载失败")
                        .font_size(18.0)
                        .font_weight(FontWeight::BOLD),
                    kit::caption(error.unwrap_or_else(|| "接口没有返回内容".to_string()))
                        .foreground(kit::text_secondary())
                        .max_lines(3),
                    {
                        let sender = sender.clone();
                        Button::new()
                            .on_click(move || {
                                let _ = sender.send(ArticleMsg::Reload);
                            })
                            .content("重试")
                    },
                ))
                .into(),
        ),
    };
    body
}

/// 正文主体（滚动区）
fn article_body(d: &ArticleDetailModel, window_width: f64, cvid: i64) -> View {
    // 正文栏宽：窗口宽 - 左右内边距 - 滚动条余量。阅读页刻意限制最大宽度
    // （1200px）：正文行宽太宽时眼睛要横扫，读长文很累。
    let content_w = (window_width - 48.0 - 16.0).clamp(320.0, 1200.0);

    let mut rows: Vec<View> = Vec::new();

    // ===== 头图 =====
    let cover = d.cover();
    if !cover.is_empty() {
        let uri = crate::core::image_cache::display_uri(cover);
        rows.push(
            Border::new()
                .corner_radius(10.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    Image::new()
                        .source(uri)
                        .unwrap_or_else(|_| Image::new())
                        .stretch(Stretch::UniformToFill)
                        .width(content_w)
                        .height((content_w * 9.0 / 16.0).min(360.0)),
                )
                .into(),
        );
    }

    // ===== 标题 =====
    rows.push(
        kit::text_block(d.title.clone())
            .font_size(24.0)
            .font_weight(FontWeight::BOLD)
            .foreground(kit::text_primary())
            .text_wrapping(TextWrapping::Wrap)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .into(),
    );

    // ===== 作者行（点击进 UP 空间窗口）=====
    {
        let face_uri = crate::core::image_cache::display_uri(&d.author_face);
        let name = if d.author_name.is_empty() {
            "未知作者".to_string()
        } else {
            d.author_name.clone()
        };
        let mut lines: Vec<View> = vec![
            kit::text_block(name.clone())
                .font_size(14.0)
                .font_weight(FontWeight::SEMI_BOLD)
                .foreground(kit::text_primary())
                .into(),
            {
                let mut meta = format_pub_time(d.publish_secs);
                if d.author_fans > 0 {
                    meta.push_str(&format!("   {} 粉丝", fmt_count(d.author_fans)));
                }
                if !d.category.is_empty() {
                    meta.push_str(&format!("   {}", d.category));
                }
                kit::caption(meta).foreground(kit::text_secondary()).into()
            },
        ];
        if d.words > 0 {
            lines.push(
                kit::caption(format!("{} 字", fmt_count(d.words)))
                    .foreground(kit::text_secondary())
                    .into(),
            );
        }
        let avatar = Image::new()
            .source(face_uri)
            .unwrap_or_else(|_| Image::new())
            .decode_width(80)
            .stretch(Stretch::UniformToFill)
            .width(40.0)
            .height(40.0);
        let info: View = StackPanel::new()
            .spacing(2.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((frag("author-line", lines),))
            .into();
        let author_row: View = Grid::new()
            .columns([GridLength::Auto, GridLength::STAR])
            .column_spacing(10.0)
            .children((
                Border::new()
                    .grid_column(0)
                    .corner_radius(20.0)
                    .content(avatar),
                Border::new().grid_column(1).content(info),
            ))
            .into();
        let mid = d.author_mid;
        rows.push(if mid > 0 {
            // 作者可点进空间：与搜索页「用户」tab、播放页作者入口同一个实现
            Button::new()
                .background(Color {
                    a: 0,
                    r: 0,
                    g: 0,
                    b: 0,
                })
                .padding(Thickness::new(0.0, 0.0, 0.0, 0.0))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .automation_name(format!("打开作者空间 {mid}"))
                .on_click(move || crate::window::up::open_up_window(mid))
                .content(author_row)
                .into()
        } else {
            author_row
        });
    }

    // ===== 互动数字行（阅读 / 点赞 / 评论 / 收藏 / 投币 / 分享）=====
    rows.push(
        Border::new()
            .background(kit::card_bg())
            .corner_radius(8.0)
            .padding(Thickness::new(12.0, 8.0, 12.0, 8.0))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .content(
                kit::caption(format!(
                    "阅读 {}   点赞 {}   评论 {}   收藏 {}   投币 {}   分享 {}",
                    fmt_count(d.view),
                    fmt_count(d.like),
                    fmt_count(d.reply),
                    fmt_count(d.favorite),
                    fmt_count(d.coin),
                    fmt_count(d.share),
                ))
                .foreground(kit::text_primary()),
            )
            .into(),
    );

    // ===== 标签 =====
    if !d.tags.is_empty() {
        let chips: Vec<View> = d
            .tags
            .iter()
            .take(12)
            .map(|t| kit::chip(t.clone(), false, || {}))
            .collect();
        rows.push(
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children((frag("tag", chips),))
                .into(),
        );
    }

    // ===== 正文 =====
    if d.blocks.is_empty() {
        crate::core::diag::diag(format!(
            "[article_window] 正文块为空 cvid={cvid}：文章可能只有 HTML/opus 之外的形态，降级显示摘要"
        ));
        rows.push(
            kit::text_block(if d.summary.is_empty() {
                "（这篇专栏没有解析出正文）".to_string()
            } else {
                d.summary.clone()
            })
            .foreground(kit::text_secondary())
            .text_wrapping(TextWrapping::Wrap)
            .into(),
        );
    } else {
        for block in &d.blocks {
            if let Some(v) = render_block(block, content_w) {
                rows.push(v);
            }
        }
    }

    ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .content(
            StackPanel::new()
                .padding(Thickness::new(24.0, 20.0, 24.0, 32.0))
                .spacing(14.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((frag("article", rows),)),
        )
        .into()
}

/// 单个正文块 → 视图（`None` = 该块不产生可见内容）
fn render_block(block: &ArticleBlock, content_w: f64) -> Option<View> {
    match block {
        ArticleBlock::Heading { level, text } => Some(
            kit::text_block(text.clone())
                .font_size(match level {
                    1 => 22.0,
                    2 => 19.0,
                    _ => 17.0,
                })
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary())
                .text_wrapping(TextWrapping::Wrap)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into(),
        ),
        ArticleBlock::Paragraph(text) => Some(
            kit::text_block(text.clone())
                .font_size(15.0)
                .foreground(kit::text_primary())
                .text_wrapping(TextWrapping::Wrap)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .into(),
        ),
        ArticleBlock::Quote(text) => Some(
            Border::new()
                .border_brush(kit::accent())
                // 只用左边一条竖线做引用标记（Border 的 thickness 是四边，
                // 用 Thickness::new(left=3, 其余 0) 得到"左竖线"）
                .border_thickness(Thickness::new(3.0, 0.0, 0.0, 0.0))
                .padding(Thickness::new(12.0, 2.0, 0.0, 2.0))
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    kit::text_block(text.clone())
                        .font_size(14.0)
                        .foreground(kit::text_secondary())
                        .text_wrapping(TextWrapping::Wrap),
                )
                .into(),
        ),
        ArticleBlock::ListItem { ordered, index, text } => Some(
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(8.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    Border::new().grid_column(0).content(
                        kit::text_block(if *ordered {
                            format!("{index}.")
                        } else {
                            "•".to_string()
                        })
                        .font_size(15.0)
                        .foreground(kit::text_secondary()),
                    ),
                    Border::new().grid_column(1).content(
                        kit::text_block(text.clone())
                            .font_size(15.0)
                            .foreground(kit::text_primary())
                            .text_wrapping(TextWrapping::Wrap),
                    ),
                ))
                .into(),
        ),
        ArticleBlock::Code(text) => Some(
            Border::new()
                .background(kit::panel_bg())
                .corner_radius(6.0)
                .padding(12.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(
                    kit::caption(text.clone())
                        .foreground(kit::text_primary())
                        .text_wrapping(TextWrapping::Wrap),
                )
                .into(),
        ),
        ArticleBlock::Divider => Some(
            Border::new()
                .height(1.0)
                .background(kit::card_border())
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(View::empty())
                .into(),
        ),
        ArticleBlock::Image { url, caption } => {
            if url.is_empty() {
                return None;
            }
            let uri = crate::core::image_cache::display_uri(url);
            let img = Image::new()
                .source(uri)
                .unwrap_or_else(|_| Image::new())
                .stretch(Stretch::Uniform)
                .width(content_w)
                .horizontal_alignment(HorizontalAlignment::Center);
            let mut stack: Vec<View> = vec![img.into()];
            if !caption.is_empty() {
                stack.push(
                    kit::caption(caption.clone())
                        .foreground(kit::text_secondary())
                        .text_wrapping(TextWrapping::Wrap)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .into(),
                );
            }
            Some(
                StackPanel::new()
                    .spacing(4.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .children((frag("fig", stack),))
                    .into(),
            )
        }
    }
}

/// unix 秒 → "yyyy-MM-dd HH:mm"（本地时区；与播放页 `fmt_pubdate` 同一算法）
fn format_pub_time(secs: u64) -> String {
    if secs == 0 {
        return String::new();
    }
    let ts = jiff::Timestamp::from_second(secs as i64)
        .unwrap_or_else(|_| jiff::Timestamp::from_second(0).expect("epoch"));
    let z = ts.to_zoned(jiff::tz::TimeZone::system());
    format!(
        "{}-{:02}-{:02} {:02}:{:02}",
        z.date().year(),
        z.date().month() as u32,
        z.date().day() as u32,
        z.hour(),
        z.minute()
    )
}

/// 动态长度的子视图列表 → 片段视图（reactor 的 `IntoViews` 不含 `Vec`）
fn frag(prefix: &str, items: Vec<View>) -> View {
    View::keyed_fragment(
        items
            .into_iter()
            .enumerate()
            .map(|(i, v)| KeyedView::new(format!("{prefix}-{i}"), v)),
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_pub_time_is_empty_for_zero_and_formats_epoch() {
        assert_eq!(format_pub_time(0), "");
        let s = format_pub_time(1_700_000_000);
        assert_eq!(s.len(), 16, "yyyy-MM-dd HH:mm 必须定长：{s}");
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[13..14], ":");
    }

    #[test]
    fn render_block_skips_empty_image() {
        assert!(
            render_block(
                &ArticleBlock::Image {
                    url: String::new(),
                    caption: String::new()
                },
                800.0
            )
            .is_none(),
            "空 URL 的图片块不能产生一个空白控件"
        );
    }
}
