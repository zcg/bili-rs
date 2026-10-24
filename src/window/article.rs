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

use crate::model::{ArticleBlock, ArticleDetailModel, CommentItem, fmt_count};
use crate::ui::kit;
use crate::api::article::article_detail;
use crate::api::comment::CommentPage;
use crate::api::comment::list_typed;
use crate::core::diag::diag;
use crate::core::image_cache::display_uri;
use crate::core::shell::image_stem;
use crate::core::shell::save_image;
use crate::core::window_bus::WindowRequest;
use crate::core::window_bus::request;
use crate::prefs::appearance::get;
use crate::prefs::appearance::subscribe_checked;
use crate::window::player::comment_emote_strip;
use crate::window::player::comment_picture_row;
use crate::window::player::fmt_comment_time;
use crate::window::player::level_badge_view;
use crate::window::player::normalize_comment_location;
use crate::window::player::soft_wrap_column;
use crate::window::player::strip_emote_tokens;
use crate::window::up::open_up_window;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use std::iter::once;

/// B 站评论体系的 `type`：**12 = 文章 / 专栏**（`oid` 传 cvid）。
///
/// 与播放页的 1（视频 / aid）、动态页的 11 / 17（图片 / 文字动态）并列。传错
/// type 接口不会报"参数错误"，而是回一个空列表——页面看上去就成了"这条专栏
/// 没有评论"，非常难查。
const ARTICLE_COMMENT_TYPE: i64 = 12;

/// 评论区常驻条数上限（续拉到顶即停）。与播放页 `COMMENTS_CAP`、UP 空间
/// `UP_COMMENT_CAP` 同为 300：够翻完热门评论区，又不会让一篇文章的评论在
/// 常驻内存里堆到几 MB。
const ARTICLE_COMMENT_CAP: usize = 300;

/// 打开专栏阅读窗口（cvid = `Article.id`）。
pub fn open_article_window(cvid: i64) {
    diag(format!(
        "[article_window] open_article_window cvid={cvid}（搜索页 → 专栏阅读窗口）"
    ));
    request(WindowRequest::Article { cvid });
}

/// 专栏阅读窗口组件
pub struct ArticleWindow {
    cvid: i64,
    detail: Arc<Mutex<Option<ArticleDetailModel>>>,
    error: Arc<Mutex<Option<String>>>,
    loading: bool,
    window_size: (f64, f64),
    // ===== 底部评论区 =====
    /// 已加载的评论（`Arc<Vec>`：列表在 `view()` 里被多处读，`Arc` 让克隆不复制）。
    comments: Arc<Mutex<Arc<Vec<CommentItem>>>>,
    /// 评论区总数（接口 `cursor.all_count`）
    comment_total: u64,
    /// 下一页游标（`pagination_str`）。`None` = 已到底。
    comment_next: Arc<Mutex<Option<String>>>,
    /// 首拉 / 续拉中（同一把锁不必要：只在本组件的 update 线程读写）
    comment_loading: bool,
    /// 拉评论失败信息。渲染时按"列表是否为空"决定位置：空 → 列表**上方**的整块
    /// 错误；非空 → 只留已加载的评论（不清列表）。
    ///
    /// 注意：旧注释写的是"续拉失败不写这里，改在列表尾部提示 + 重试"，但实现里
    /// 两种情况都写这里（一个 `if/else` 两支完全相同、clippy 报 `identical
    /// blocks` 的死分支），而 `view()` 也是无条件在列表上方渲染。所以**注释改成
    /// 描述实际行为**，而不是留一句做不到的承诺去误导下一次改动。
    comment_error: Option<String>,
    /// 排序：true = 按热度，false = 按时间。
    comment_hot: bool,
    /// 评论请求**代号**（单调自增）。每次 `spawn_load_comments` 递增，响应带回来的
    /// 代号与当前不符就丢弃 —— 见 [`ArticleMsg::CommentsPage`] 的故障记录。
    comment_gen: u64,
    // ===== 评论附图全屏查看器 =====
    /// 正在查看的图片 URL（`None` = 未打开）。
    image_viewer: Option<String>,
    /// 「已保存到 …」提示。
    image_saved_hint: Option<String>,
}

/// 阅读窗口消息
#[derive(Debug)]
pub enum ArticleMsg {
    Loaded(Result<ArticleDetailModel, String>),
    Reload,
    Resized(f64, f64),
    AppearanceChanged,
    /// 评论区一页拉完（首拉 / 续拉共用，靠 `comment_loading` 区分阶段）。
    ///
    /// **`req_gen` 是必需的，不是可选的冗余**：reactor 的 `spawn_background` 按 scope
    /// 记任务，**新 spawn 不会取消旧任务**。而排序切换会连着发两条请求（旧的
    /// 首拉还在飞时清表重拉），两条响应**顺序不保证**。没有代号时会发生：
    ///
    /// 1. ① 首拉(hot=true)在飞 → ② 用户点「时间」→ 清表 + 起第二条(hot=false)
    /// 2. ③ 第一条返回：此时列表为空 → 走"整份装入"分支，**把热度数据当成时间排序
    ///    的首屏**，并把热度页的游标写进 `comment_next`
    /// 3. ④ 第二条返回：列表非空 → 走"追加"分支
    ///
    /// 结果是用户选了「时间」却先看到热度排序，两种排序混排，而且 `comment_total`
    /// / `comment_loading` 由"哪条最后到"决定 —— 症状是"排序切了但内容还是热的"，
    /// 偶发、且看起来像缓存问题。
    CommentsPage {
        /// 请求代号 = 发起时的 [`ArticleWindow::comment_gen`]。
        /// （不叫 `gen`：Edition 2024 把它列为保留字。）
        req_gen: u64,
        page: Result<CommentPage, String>,
    },
    /// 拉下一页
    LoadMoreComments,
    /// 切换排序（true = 热度）
    SetCommentHot(bool),
    /// 打开评论附图的全屏查看器（用户 2026-09-29：专栏评论区里的图也要能点开）。
    ///
    /// 之前这里传的是 `None`（`comment_picture_row(.., None)` = 图不可点），于是
    /// 同一个 `comment_picture_row` 在播放页能点、在专栏不能点 —— 两处观感不一致，
    /// 而用户看到的是同一批评论。
    OpenImage(String),
    /// 关闭查看器
    CloseImage,
    /// 保存当前查看的图片到用户图片库（**不带 URL**）。
    ///
    /// URL 从 `image_viewer` 现取：既省掉每个按钮 clone 一份字符串，也让"保存的
    /// 一定是当前看到的那张"成为结构性保证 —— 带着 URL 的消息在"开图 A → 切到 B
    /// → 延迟到达的保存请求"下会存错图。
    SaveImage,
    /// 保存结果（`Ok` = 完整路径）
    ImageSaved(Result<String, String>),
}

impl ArticleWindow {
    fn spawn_load(&self, cx: &ComponentContext<Self>) {
        let cvid = self.cvid;
        cx.spawn_background(move |_cancel| ArticleMsg::Loaded(article_detail(cvid)));
    }

    /// 拉评论。`offset = None` = 首拉（清空），否则续拉（追加）。
    ///
    /// `comment_type` 固定 **12 = 文章/专栏**（B 站评论体系里 `oid` 是 cvid；
    /// 1=视频/aid、11=图片动态、17=文字动态）。传错 type 会拿到"该内容不存在"，
    /// 页面看上去就是"这条专栏没有评论"。
    ///
    /// 每次调用**自增一代**（[`Self::comment_gen`]）并把代号带进消息；`update`
    /// 里只接受当前代的响应。见 [`ArticleMsg::CommentsPage`] 的故障记录 —— reactor
    /// 的 `spawn_background` **不会因为新 spawn 而取消旧任务**，所以"最后发起的
    /// 请求"和"最后到达的响应"根本不是同一个东西。
    fn spawn_load_comments(&mut self, offset: Option<String>, cx: &ComponentContext<Self>) {
        self.comment_gen = self.comment_gen.wrapping_add(1);
        let req_gen = self.comment_gen;
        let cvid = self.cvid;
        let hot = self.comment_hot;
        cx.spawn_background(move |_cancel| ArticleMsg::CommentsPage {
                req_gen,
                page: list_typed(ARTICLE_COMMENT_TYPE, cvid, hot, offset),
        });
    }
}

impl Component for ArticleWindow {
    type Input = i64;
    type Message = ArticleMsg;

    fn create(input: &i64, cx: &ComponentContext<Self>) -> Self {
        let appearance_tx = cx.sender();
        // ⚠️ 迁移：新版 `LocalSender` 没有 `is_alive()`（无法区分"接收方没了"与
// "队列瞬时占满"），按发送结果判定存活。
        subscribe_checked(move || appearance_tx.send(ArticleMsg::AppearanceChanged));
        let win = Self {
            cvid: *input,
            detail: Arc::new(Mutex::new(None)),
            error: Arc::new(Mutex::new(None)),
            loading: true,
            window_size: (900.0, 800.0),
            comments: Arc::new(Mutex::new(Arc::new(Vec::new()))),
            comment_total: 0,
            comment_next: Arc::new(Mutex::new(None)),
            // 建窗即在拉首拉：先置 true，`LoadMoreComments` 的"正在拉"守卫才拦得住
            // 用户在首拉返回前点「加载更多」（那时 `comment_next` 是 None，
            // 守卫也能拦，但两处都设更稳——首拉中途改排序会走另一条路径）。
            comment_loading: true,
            comment_error: None,
            comment_hot: true,
            comment_gen: 0,
            image_viewer: None,
            image_saved_hint: None,
        };
        win.spawn_load(cx);
        // 正文与评论**并发**拉：用户滚到底之前评论早到了；串行的话评论区要多等一次
        // 正文接口的往返。
        let mut win = win;
        win.spawn_load_comments(None, cx);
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
            ArticleMsg::CommentsPage { req_gen, page } => {
                // **过期响应直接丢弃**：它在飞的时候用户已经切了排序（或已经
                // 重新首拉），把它并进来就是"两种排序混排"。注意这里**不能**碰
                // `comment_loading` —— 那属于当前代的在飞请求，误清会让用户在
                // 请求还没回来时就能再点一次「加载更多」。
                if req_gen != self.comment_gen {
                    return;
                }
                self.comment_loading = false;
                match page {
                    Ok(page) => {
                        self.comment_error = None;
                        self.comment_total = page.total;
                        let mut cur = self.comments.lock().unwrap();
                        // 首拉会**清掉**上一份（排序切换、失败重试都走首拉）：判据是"列表是否为空"，
                        // 而不是"这是不是首拉"—— 后者需要额外的状态位，而列表为空
                        // **恰好**等价（首拉前必然被清空，见 `SetCommentHot` 与建窗
                        // 路径；续拉时列表非空）。唯一反例是"首拉返回 0 条"，那之后
                        // 点「加载更多」也拿不到游标，不会走到这个分支。
                        //
                        // 于是两条路径可以走同一段代码：`extend_from_slice` 对空切片
                        // 是 no-op，首拉自然退化成"整表 = 本页"。
                        //
                        // **必须封顶**：本页是唯一的收敛点，唯一的服务端信号
                        // （`next_offset`）在热门文章上可以一路翻到上万条，而
                        // `CommentItem` 每条 4 个 String + 两个 Vec ≈ 250~500B，
                        // 全量常驻到关窗。播放页（`player.rs` `COMMENTS_CAP=300`）
                        // 与 UP 空间（`up.rs` `UP_COMMENT_CAP=300`）都早有这道闸门，
                        // 只有专栏这条路径漏了 —— 到顶即停在这一页，与另两处的取舍一致。
                        //
                        // 一次性把整表构好、在**装进 Arc 之前**截断：这样续拉不必先
                        // 深拷贝一份已加载的全表再截（旧写法在 3000 条时是 ~24k 次
                        // 分配/页），到顶那一次的分配量也随上限一起封顶。
                        let mut merged: Vec<CommentItem> =
                            Vec::with_capacity(cur.len() + page.items.len());
                        merged.extend_from_slice(cur.as_ref());
                            merged.extend(page.items);
                        let capped = merged.len() > ARTICLE_COMMENT_CAP;
                        if capped {
                            merged.truncate(ARTICLE_COMMENT_CAP);
                        }
                        *cur = Arc::new(merged);
                        drop(cur);
                        // 到顶就不再给"加载更多"发游标（与 `cap_truncate` 同款的收敛
                        // 写法：保留已加载的前缀，超出部分丢弃）。
                        *self.comment_next.lock().unwrap() =
                            if capped { None } else { page.next_offset };
                    }
                    Err(e) => {
                        // 失败**不清列表**：已加载的评论要留着，否则用户会以为文章
                        // 没评论（首拉失败时列表本来就是空的，渲染层自然会走整块
                        // 错误提示；续拉失败时列表非空，走尾部提示）。
                        //
                        // 旧实现这里是个 `if/else` **两个分支完全相同**的写法
                        // （clippy 报 `identical blocks`），而注释承诺的"续拉失败
                        // 在尾部显示提示 + 「重试」"根本没做 —— 两种情况都塞进
                        // `comment_error`，渲染时是列表上方那块。现在注释与实现
                        // 对齐，`comment_error` 的渲染位置见 `view()`。
                        self.comment_error = Some(e);
                    }
                }
            }
            ArticleMsg::LoadMoreComments => {
                let next = self.comment_next.lock().unwrap().clone();
                // 三道守卫：正在拉 / 已到底 / 还没有游标。缺一个就会出现"连点两下
                // 加载更多"→ 同一个游标请求两次 → 同一页评论被 append 两遍。
                if self.comment_loading || next.is_none() {
                    return;
                }
                self.comment_loading = true;
                self.spawn_load_comments(next, cx);
            }
            ArticleMsg::SetCommentHot(hot) => {
                if hot == self.comment_hot {
                    return;
                }
                self.comment_hot = hot;
                // 排序切换 = 换一份数据：清空 + 重新首拉。清空放在请求前，
                // 否则旧排序的评论会和新排序的头几条混在一屏里。
                *self.comments.lock().unwrap() = Arc::new(Vec::new());
                *self.comment_next.lock().unwrap() = None;
                self.comment_total = 0;
                self.comment_error = None;
                self.comment_loading = true;
                self.spawn_load_comments(None, cx);
            }
            ArticleMsg::OpenImage(url) => {
                self.image_viewer = Some(url);
                // 换图时清掉上一次的保存提示：留着会让人以为"这张已经存过了"。
                self.image_saved_hint = None;
            }
            ArticleMsg::CloseImage => {
                self.image_viewer = None;
                self.image_saved_hint = None;
            }
            ArticleMsg::SaveImage => {
                // URL 现取 `image_viewer`（见该消息变体的注释）。
                let Some(url) = self.image_viewer.clone() else {
                    return;
                };
                // 与播放页同一出口、同一目录（`%USERPROFILE%\Pictures\Bili-rs`），
                // 前缀用 cv 号 —— 专栏和视频的图在相册里分得开。
                let stem = image_stem(&format!("cv{}", self.cvid));
                cx.spawn_background(move |_| ArticleMsg::ImageSaved(save_image(&url, &stem)));
            }
            ArticleMsg::ImageSaved(result) => {
                let text = match result {
                    Ok(p) => {
                        diag(format!("[article] 已保存图片：{p}"));
                        format!("已保存：{p}")
                    }
                    Err(e) => {
                        diag(format!("[article] 保存图片失败：{e}"));
                        format!("保存失败：{e}")
                    }
                };
                self.image_saved_hint = Some(text);
            }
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
    cx.window_visuals(get().apply(WindowVisuals::new().client_size(900.0, 800.0)));
    let sender = cx.sender();
    {
        let sender = sender.clone();
        cx.on_window_size(move |size: WindowSize| {
            let _ = sender.send(ArticleMsg::Resized(size.width, size.height));
        });
    }
    let loading = win.loading;
    let error = win.error.lock().unwrap().clone();
    // 评论区在正文就绪时就挂上，不等正文：专栏正文可能很长，等它渲染完再出评论
    // 会让用户以为"这篇没评论"。
    let comments = article_comments(win, cx);
    let body: View = match detail {
        Some(d) => article_body(d, win.window_size.0, win.cvid, comments),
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
    // 评论附图的全屏查看器浮在**整个窗口**之上（最后画 = 最上层）。
    //
    // 与播放页的 `image_viewer_layer` 同一套结构：外层恒为 `Border`（Stretch×Stretch），
    // 只有内层在「图片 / 空内容」之间切换 —— reactor 在同一位置换元素类型会触发
    // 它的 mirror 跟踪问题，这里全程避开。
    Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .children((body, article_image_viewer_layer(win, cx)))
        .into()
}

/// 评论附图的全屏查看器浮层（未打开时是**固定存在的空层**）。
///
/// 结构与播放页一致：遮罩（点 = 关）+ 居中大图 + 右上角「保存」+ 底部提示。
/// 之所以要在这个窗口重写一遍而不是抽公共函数：两边的**消息类型**不同
/// （`PlayerMsg` vs `ArticleMsg`），抽出去要传一整个"开/关/存"的回调组，
/// 三个闭包比二十行重复更难读。真要复用时该抽的是"图片 + 保存按钮"这段纯视图，
/// 而它此刻只差一个消息类型 —— 不值得为此引入一层间接。
fn article_image_viewer_layer(win: &ArticleWindow, cx: &mut ViewContext<ArticleWindow>) -> View {
    let inner: View = match &win.image_viewer {
        None => StackPanel::new().into(),
        Some(url) => {
            // 保存结果提示**先算成局部量**（理由同 player.rs 的同名处）：写在
            // `map_or_else` 闭包里只能靠 `.into()` 让编译器猜类型，而闭包体内的
            // 链式调用全是 `impl Trait` 返回值，报错只会指向闭包本身。
            let saved_hint: View = match &win.image_saved_hint {
                None => StackPanel::new().into(),
                Some(h) => Border::new()
                    .background(Color {
                        a: 235,
                        r: 0x1a,
                        g: 0x1c,
                        b: 0x22,
                    })
                    .corner_radius(6.0)
                    .padding(Thickness::new(12.0, 6.0, 12.0, 6.0))
                    .content(
                        kit::caption(h)
                            .foreground(Color {
                                a: 255,
                                r: 0xFF,
                                g: 0xFF,
                                b: 0xFF,
                            })
                            .max_lines(2)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                    )
                    .into(),
            };
            Grid::new()
                .rows([GridLength::Star(1.0)])
                .columns([GridLength::Star(1.0)])
                .children((
                // 遮罩：点击 = 关闭。用 `on_pointer_released`（本项目里 `on_tapped`
                // 实测点了没反应，见 player.rs 图片按钮那段的记录）。
                Border::new()
                    .background(Color {
                        a: 230,
                        r: 0x00,
                        g: 0x00,
                        b: 0x00,
                    })
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Stretch)
                        .on_pointer_released(
                            cx.callback(|_: PointerEventInfo| ArticleMsg::CloseImage),
                        ),
                Border::new()
                    .padding(48.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .content(
                        Grid::new()
                            .rows([GridLength::Star(1.0)])
                            .columns([GridLength::Star(1.0)])
                            .children((
                                // 原图（不限解码宽）+ 等比缩放：用户点进来就是要看清。
                                Image::new()
                                    .source(display_uri(url))
                                    .map(|img| img.stretch(Stretch::Uniform))
                                    .unwrap_or_else(|_| Image::new()),
                                Button::new()
                                    .style(ButtonStyle::Accent)
                                    .corner_radius(CornerRadius::uniform(6.0))
                                    .width(40.0)
                                    .height(32.0)
                                    .padding(Thickness::uniform(0.0))
                                    .horizontal_alignment(HorizontalAlignment::Right)
                                    .vertical_alignment(VerticalAlignment::Top)
                                    // `cx.message(..)` 需要 `ArticleMsg: Clone`
                                    // （`LocalSender::message` 内部是
                                    // `callback(move |()| msg.clone())`），而本枚举
                                    // 带 `Result<ArticleDetailModel, _>` 那种未必
                                    // Clone 的载荷。改用**无捕获闭包**的
                                    // `cx.callback`：同样拿到稳定 identity，还不给
                                    // 枚举加 Clone 约束。
                                    .on_click(cx.callback(|_: ()| ArticleMsg::SaveImage))
                                    .content(SymbolIcon::new().symbol(Symbol::Save))
                                    .tooltip("保存到图片库"),
                                Border::new()
                                    .horizontal_alignment(HorizontalAlignment::Center)
                                    .vertical_alignment(VerticalAlignment::Bottom)
                                    .content(saved_hint),
                                )),
                    ),
            )).into()
        }
    };
    Border::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .content(inner)
        .into()
}

// ============================================================================
// 阅读页布局常量
//
// 全部集中在这一处，因为它们**互相咬合**：正文栏宽、评论文本区宽度、评论折行
// 列数、头像占位、列间距必须用同一组数字。散落在各函数里时，改了容器内边距只改
// 一处 → 评论的 `cols` 静默偏掉 → 折行位置错乱，无任何告警。
// ============================================================================

/// 容器左右内边距合计（DIP）。
///
/// 对应 `article_view` 里 `StackPanel::padding(24, 20, 24, 32)` 的左右各 24，
/// **加** 8 DIP 滚动条余量（`Auto` 滚动条出现时内容区会窄这么多）。
const CONTENT_H_PADDING_TOTAL: f64 = 48.0 + 8.0;
/// 内容栏最小宽（DIP）。低于此值正文行长过短、频繁折行。
const CONTENT_MIN_W: f64 = 320.0;
/// 内容栏最大宽（DIP）。**阅读页刻意限宽**：正文行宽太宽时眼睛要横扫，读长文很累。
const CONTENT_MAX_W: f64 = 1200.0;
/// 评论头像占位边长（DIP）。必须与 `comment_item` 里 `.width/.height(COMMENT_AVATAR)`
/// 同值，否则算出的文本区宽度与实际排版对不上。
const COMMENT_AVATAR: f64 = 32.0;
/// 评论行内**头像与正文之间**的间距（DIP）。必须与 `comment_item` 里的
/// `.column_spacing(COMMENT_COL_GAP)` 同值。
const COMMENT_COL_GAP: f64 = 10.0;
/// 折行网格里**一个半角字符**的宽度（DIP）。
///
/// 14px 字体下 ASCII 约 6.9 DIP —— 这是**字体度量常数**，不是布局常数：它随字号
/// 缩放变化（见 `prefs::font::effective`），所以按默认字号取的值在用户放大字体
/// 后会偏小（每行少算几个字符 → 折行略早）。要与播放页的折行算法保持一致就应
/// 共用同一个来源；当前两侧各自写死，此处只保证**本文件内部自洽**。
const DIP_PER_ASCII_COL: f64 = 6.9;
/// 评论折行的**最小**列数。低于此值长评论会被折成很窄的条、极难读。
const MIN_COMMENT_COLS: usize = 8;

/// 正文主体（滚动区）。`comments` 是底部评论区整块视图（由 [`article_view`] 构造，
/// 因为它需要 `&mut ViewContext` 来排事件回调，而本函数只拿 `&ArticleDetailModel`）。
fn article_body(d: &ArticleDetailModel, window_width: f64, cvid: i64, comments: View) -> View {
    // 正文栏宽：窗口宽 - 左右内边距 - 滚动条余量。阅读页刻意限制最大宽度
    // （1200px）：正文行宽太宽时眼睛要横扫，读长文很累。
    let content_w = article_content_width(window_width);

    let mut rows: Vec<View> = Vec::new();

    // ===== 头图 =====
    let cover = d.cover();
    if !cover.is_empty() {
        let uri = display_uri(cover);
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
        let face_uri = display_uri(&d.author_face);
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
                .on_click(move || open_up_window(mid))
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
        diag(format!(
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

    // ===== 底部评论区 =====
    // 放在**滚动区内部**而不是外面另起一栏：专栏的正文可能十几屏，评论挂在
    // 栏外的话用户永远看不到（"这篇专栏要能点开看，下面还要有评论"）。挂在滚动
    // 流末尾 = 读完全文自然滚到评论，和官方 APP 的专栏页一致。
    rows.push(comments);

    ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .content(
            StackPanel::new()
                .margin(Thickness::new(24.0, 20.0, 24.0, 32.0))
                .spacing(14.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((frag("article", rows),)),
        )
        .into()
}

/// 专栏底部评论区整块（标题行 + 排序 + 列表 + 加载更多）。
///
/// 渲染契约与播放页评论区**刻意不同**：这里只做一层列表、只读不写。
/// 原因是专栏评论区没有视频那一套上下文（`aid` / `up_mid` / 点赞 override /
/// 楼中楼下钻），把播放页的 `comment_item` 整套搬过来会连带引入一屏用不到的
/// 状态与分支。所以这里是**精简版**：头像（可点进 UP 空间）+ 昵称 + LV 药丸 +
/// 正文 + 表情 + 附图 + 赞数 + 时间 + 属地。够读，且每一条都少一半控件。
///
/// 专栏**内容栏宽**（正文与评论共用同一口径）。
///
/// 为什么必须是一个函数而不是两处各写一遍：正文栏和评论栏都要"按当前窗口宽度算
/// 可用宽度"，而两者共用同一个 `StackPanel` 容器 —— 各自复制一份
/// `窗口宽 − 48 − 16` 的话，改了容器内边距只改一处，另一处的 `cols` 会**静默
/// 偏掉**，症状是折行位置错乱且没有任何告警（播放器侧 `playback/mod.rs` 早就
/// 为同类问题写过警告注释）。
fn article_content_width(window_width: f64) -> f64 {
    (window_width - CONTENT_H_PADDING_TOTAL).clamp(CONTENT_MIN_W, CONTENT_MAX_W)
}

/// 评论区折行列数。
///
/// 输入是**文本区宽度**（已扣掉头像与列间距）；扣减量与 `comment_item` 里真正
/// 画出来的 `.width(COMMENT_AVATAR)` / `.column_spacing(COMMENT_COL_GAP)` 同源，
/// 改一处两边一起动，不会出现"算出来的列数与实际排版对不上"。
fn comment_cols(content_w: f64) -> usize {
    let text_w = content_w - COMMENT_AVATAR - COMMENT_COL_GAP;
    ((text_w / DIP_PER_ASCII_COL).round() as usize).max(MIN_COMMENT_COLS)
}

/// 折行列数按**当前正文栏宽**算（`content_w` 口径同 [`article_body`]），不是抄
/// 播放页的 48——那会让长评论在半路多折一次。
fn article_comments(win: &ArticleWindow, cx: &mut ViewContext<ArticleWindow>) -> View {
    let content_w = article_content_width(win.window_size.0);
    let cols = comment_cols(content_w);
    // `text_w` 是"真正留给评论文字"的宽度，用于附图行的宽度上限（见
    // `article_comment_row`）。必须与 `comment_cols` 内部扣减的口径**完全一致**，
    // 所以同样走那两个常量，而不是在这里重算一遍减法。
    let text_w = content_w - COMMENT_AVATAR - COMMENT_COL_GAP;
    // 只克隆 **`Arc`**，不克隆 `Vec`：`win.comments` 是 `Arc<Mutex<Arc<Vec<..>>>>`，
    // 旧写法 `.as_ref().clone()` 每帧深克隆整份评论（`CommentItem` 有 6 个 String
    // + 2 个 Vec，100 条 ≈ 800 次堆分配），而外层那个 `Arc` 的存在意义（字段注释
    // 原话："列表在 `view()` 里被多处读，`Arc` 让克隆不复制"）被这一行完全抵消。
    let items_arc: Arc<Vec<CommentItem>> = win.comments.lock().unwrap().clone();
    let items: &[CommentItem] = items_arc.as_slice();
    let hot = win.comment_hot;
    let loading = win.comment_loading;
    let has_more = win.comment_next.lock().unwrap().is_some();
    let total = win.comment_total;
    let error = win.comment_error.clone();

    let mut rows: Vec<View> = Vec::new();
    // 标题行：条数 + 排序切换。**条数只在接口给了非 0 值时显示**——`all_count`
    // 偶尔缺失会落 0，写成「共 0 条评论」配上下面一屏评论，用户会以为算错了。
    let count_label = if total > 0 {
        format!("评论 · 共 {} 条", fmt_count(total))
    } else if items.is_empty() {
        "评论".to_string()
    } else {
        format!("评论 · {} 条", fmt_count(items.len() as u64))
    };
    rows.push(
        Grid::new()
            .columns([GridLength::Star(1.0), GridLength::Auto])
            .column_spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((
                View::from(
                    kit::text_block(count_label)
                        .font_size(17.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(kit::text_primary()),
                ),
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .grid_column(1)
                    .children((
                        View::from(
                            Button::new()
                                .style(if hot {
                                    ButtonStyle::Subtle
                                } else {
                                    ButtonStyle::Default
                                })
                                .on_click(cx.callback(move |()| ArticleMsg::SetCommentHot(true)))
                                .content("热度"),
                        ),
                        View::from(
                            Button::new()
                                .style(if hot {
                                    ButtonStyle::Default
                                } else {
                                    ButtonStyle::Subtle
                                })
                                .on_click(cx.callback(move |()| ArticleMsg::SetCommentHot(false)))
                                .content("时间"),
                        ),
                    )),
            ))
            .into(),
    );

    // `error` 先借出提示文案，再**用 bool 记下"有没有错"**给下一段判断——直接把
    // `Option<String>` move 掉之后，后面就再也问不出"是不是失败"了。
    let has_error = error.is_some();
    if let Some(e) = &error {
        rows.push(View::from(
                kit::caption(format!("评论加载失败：{e}")).foreground(kit::text_secondary()),
        ));
    }
    if items.is_empty() {
        rows.push(View::from(
                // 失败时上面那行已经说了原因，这里**不重复**"还没有评论"——两句并列
                // 会读成"这篇没评论"（和真实原因矛盾）。
                kit::caption(if loading {
                    "评论加载中…"
                } else if has_error {
                    ""
                } else {
                    "还没有评论"
                })
                .foreground(kit::text_secondary()),
        ));
    } else {
        let list: Vec<View> = items
            .iter()
            // 附图可点：与播放页同一个 `comment_picture_row`、同一份"打开查看器"
            // 回调形状（每张图收自己的 URL —— 一条评论能带 3 张图，点第二张不该
            // 打开第一张）。之前这里传 `None`，图在专栏里是死的。
            .map(|c| article_comment_row(c, cols, text_w, cx))
            .collect();
        rows.push(
            StackPanel::new()
                .spacing(14.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .keyed_children(
                    list.into_iter()
                        .enumerate()
                        .map(|(i, v)| KeyedView::new(format!("c{}:{}", v_key(&items, i), i), v)),
                )
                .into(),
        );
    }
    // 尾部：加载更多 / 已到底 / 加载中。
    //
    // **没有专门的「重试」按钮**（旧注释说有，是做不到的承诺）：续拉失败时游标
    // `comment_next` **不清**，所以尾部那个「加载更多评论」按钮就等价于"重试这一页"
    // —— 用户点它会带着同一个游标重新请求。这比再加一个按钮少一个控件，也不会
    // 出现"两个按钮都能重试"的歧义。首拉失败走上面那块整块错误提示里的「重试」。
    let tail: View = if loading {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(6.0)
            .children((
                View::from(
                    ProgressRing::new()
                        .is_active(true)
                        .is_indeterminate(true)
                        .width(12.0)
                        .height(12.0),
                ),
                View::from(kit::caption("加载中…").foreground(kit::text_secondary())),
            ))
            .into()
    } else if has_more {
        View::from(
            Button::new()
                .on_click(cx.callback(move |()| ArticleMsg::LoadMoreComments))
                .content("加载更多评论"),
        )
    } else if !items.is_empty() {
        View::from(kit::caption("· 已到底 ·").foreground(kit::text_secondary()))
    } else {
        StackPanel::new().into()
    };
    // 无条件挂尾部：`StackPanel::new().into()` 不可匹配，没法"空就不占位"。空尾部的代价只是
    // 一次 0 高的 StackPanel spacing（12 DIP），不会在列表末尾留出一道可见的缝。
    rows.push(tail);

    StackPanel::new()
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .margin(Thickness::new(0.0, 12.0, 0.0, 0.0))
        .children((frag("acm", rows),))
        .into()
}

/// 列表 key：rpid 稳定 → reconciler 复用同一个 native 控件，不每帧重建头像。
/// 拿不到 rpid 时退回序号。调用处仍要拼上 `i`（`format!("c{}:{}", key, i)`）——
/// 置顶评论与普通评论可能给出相同 rpid，key 重复会 `exit_ui_thread()` 退出进程。
fn v_key(items: &[CommentItem], i: usize) -> String {
    match items.get(i) {
        Some(c) if c.rpid != 0 => c.rpid.to_string(),
        _ => format!("i{i}"),
    }
}

/// 专栏评论区单条（精简版，见 [`article_comments`] 的说明）。
///
/// `cx` 只为附图的"打开查看器"回调而要 —— 评论行其余部分（属地、头像、正文）
/// 都不需要它，所以传进来只为让附图可点，不必把整个 `&mut ViewContext` 往下传。
fn article_comment_row(
    c: &CommentItem,
    cols: usize,
    text_w: f64,
    cx: &mut ViewContext<ArticleWindow>,
) -> View {
    // 属地：与播放页同一出口（剥「IP属地：」前缀 + 判空 + 只写地名）。
    let location = normalize_comment_location(&c.location).map(str::to_string);
    // 表情先剥：转义串不剥会在正文里留下 `[doge]` 这种占位符，旁边又挂一张图，
    // 看起来像没渲染成功。
    let text = strip_emote_tokens(&c.message, &c.emotes).unwrap_or_default();
    let text: &str = text.as_ref();
    let mid = c.mid;
    let avatar: View = match Image::new().source(display_uri(&c.avatar)) {
        Ok(img) => img
            .decode_width(80)
            .stretch(Stretch::UniformToFill)
            // 与 [`comment_cols`] 扣减的同一个常量：改了这里必须改那里，否则
            // 折行列数与实际排版对不上（评论区提前/滞后折行）。
            .width(COMMENT_AVATAR)
            .height(COMMENT_AVATAR)
            .into(),
        Err(_) => StackPanel::new().into(),
    };
    // 头像可点进 UP 空间（匿名者 mid=0 不给点击区——点开只会得到一个空空间）。
    let avatar: View = if mid > 0 {
        Button::new()
            .style(ButtonStyle::Subtle)
            .padding(Thickness::uniform(0.0))
            .on_click(move || open_up_window(mid))
            .content(Border::new().corner_radius(4.0).content(avatar))
            .into()
    } else {
        avatar
    };
    Border::new()
        .padding(Thickness::uniform(10.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            Grid::new()
                .columns([GridLength::Auto, GridLength::Star(1.0)])
                // 与 [`comment_cols`] 扣减的同一个常量（见该函数文档）。
                .column_spacing(COMMENT_COL_GAP)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    avatar,
                    StackPanel::new()
                        .spacing(6.0)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .grid_column(1)
                        .children((
                            // 昵称 + LV 药丸（不判 UP 徽章：专栏的"UP"是作者自己，
                            // 在评论区每条都挂会误导）
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(4.0)
                                .keyed_children(
                                    once(KeyedView::new(
                                        "uname",
                                        kit::text_block(&c.uname)
                                            .font_size(13.0)
                                            .font_weight(FontWeight::SEMI_BOLD)
                                            .foreground(kit::text_secondary()),
                                    ))
                                    .chain(
                                        level_badge_view(c.level).map(|v| KeyedView::new("lv", v)),
                                    ),
                                ),
                            if text.is_empty() {
                                // 显式 `View::from`：两个分支都写 `.into()` 时目标类型
                                // 无从推断（E0283）。
                                View::from(StackPanel::new())
                            } else {
                                kit::text_block(soft_wrap_column(text, cols))
                                    .font_size(14.0)
                                    .line_height(21.0)
                                    .text_wrapping(TextWrapping::Wrap)
                                    .is_text_selection_enabled(true)
                                    .foreground(kit::text_primary())
                                    .into()
                            },
                            // 附图可点：与播放页同一个 `comment_picture_row`。
                            //
                            // 之前这里是 `None`（图不可点），理由是"全屏查看器是播放窗
                            // 的浮层，专栏窗接过去要另做一套"——那是对的，但"另做一套"
                            // 一直没做，于是同一批评论的图在专栏里是死的。现在
                            // `article_image_viewer_layer` 把那一套补上了。
                            comment_picture_row(
                                &c.pictures,
                                text_w,
                                Some(&|url: &str| {
                                    // 这里**必须**是捕获型闭包：`Callback<()>` 的载荷
                                    // 是空的，URL 只能靠捕获带进去（每张图一个回调，
                                    // 点第二张不该打开第一张）。
                                    //
                                    // 代价是这个 `Callback` 没有稳定 identity
                                    // （`LocalSender::callback` 只给无捕获闭包发），
                                    // 于是每帧重挂一次 `Click`。对 `Button` 无害 ——
                                    // 真正会出事的是 `Menu` / `key_accelerators`
                                    // 那类"重挂会拆掉原生状态"的目标，见
                                    // `danmaku_send_cb` 的注释。
                                    let url = url.to_string();
                                    cx.callback(move |_: ()| ArticleMsg::OpenImage(url.clone()))
                                }),
                            ),
                            comment_emote_strip(&c.emotes),
                            // 元信息行：赞数 + 时间 + 属地。**只读**——专栏评论区
                            // 不做点赞 toggle（没有 `aid` 可传给点赞接口，专栏
                            // 点赞走的是另一套接口），所以赞数是纯文字而不是按钮。
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .children((
                                    View::from(SymbolIcon::new().symbol(Symbol::Like)),
                                    View::from(
                                        kit::caption(fmt_count(c.like.max(0) as u64))
                                            .foreground(kit::text_secondary()),
                                    ),
                                    View::from(
                                        kit::caption(fmt_comment_time(c.ctime))
                                            .foreground(kit::text_secondary()),
                                    ),
                                    location.map_or_else(|| StackPanel::new().into(), |v| {
                                        View::from(
                                            kit::caption(v).foreground(kit::text_secondary()),
                                        )
                                    }),
                                )),
                        )),
                )),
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
        ArticleBlock::ListItem {
            ordered,
            index,
            text,
        } => Some(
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
                .content(StackPanel::new())
                .into(),
        ),
        ArticleBlock::Image { url, caption } => {
            if url.is_empty() {
                return None;
            }
            let uri = display_uri(url);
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
    let ts = Timestamp::from_second(secs as i64)
        .unwrap_or_else(|_| Timestamp::from_second(0).expect("epoch"));
    let z = ts.to_zoned(TimeZone::system());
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
    // ⚠️ 迁移：新版没有 `View::keyed_fragment`，改由 StackPanel 承载 —— 这些列表
    // 都是垂直堆叠的段落/行，包一层 StackPanel 与原"展平进父容器"的视觉一致。
    StackPanel::new()
        .keyed_children(
            items
                .into_iter()
                .enumerate()
                .map(|(i, v)| KeyedView::new(format!("{prefix}-{i}"), v)),
        )
        .into()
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
        ).into()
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
