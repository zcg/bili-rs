//! 我的页：登录态 + 功能入口卡片 + 子页（历史 / 收藏 / 稍后再看）
//!
//! ⚠️ **本模块不依赖 `window` 层**：内嵌的"我的空间"视图（`UpWindow` 的内嵌模式）
//! 由组合根 app.rs 构造后经 `me_ui` 的 `embedded_space` 参数注入。此前它在这里
//! 直接 `View::component::<crate::window::up::UpWindow>(..)`，而 `window::up` 又调
//! 本模块的私密 Tab 渲染，构成 `ui::page::me ↔ window::up` 真环（任何一侧改签名都
//! 要连改另一层）。私密 Tab 渲染现在住在 `crate::ui::private_tabs`，卡片契约与卡片
//! 渲染件住在 `crate::ui::card`。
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
use crate::ui::card::{CardHandlers, CardHover, ViewClock, fmt_view_time, video_card};
use crate::ui::kit;
use crate::ui::card;
use crate::ui::virtual_grid;
use std::rc::Rc;

// 品牌色 / 文字 / 卡片色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。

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
    // 四个列表一律**传切片**：调用方（app.rs）持锁借用，避免每次重渲染把整表
    // 连同全部 String 深拷贝一遍（历史上限 3000 × 4 个 String ≈ 单次 1.2 万次
    // 堆分配）。`private_tabs` 早已是切片签名，此前是本入口还按值收 `Vec`，
    // 逼得调用方只能先 clone；首页/直播早就是 `home_list_ui(&feed_items)` 写法。
    folders: &[FavFolderModel],
    fav_videos: &[FavVideoModel],
    fav_cur_title: String,
    history: &[HistoryItemModel],
    // 历史卡片网格：列数（随窗口宽度自适应）+ 封面高度（16:10 随列宽）
    history_cols: usize,
    history_cover_h: f64,
    // 历史是否还有下一页（游标有效 → 「下一页」可用）
    history_has_more: bool,
    // 当前页码（从 1 起）——分页浏览用，不是"加载更多"的累加次数。
    history_page: u32,
    // 收藏夹详情 / 稍后再看的当前页（同为分页浏览）
    fav_page: u32,
    toview_page: u32,
    // 上一页 / 下一页（翻页替换，不累加）
    on_prev_page: impl Fn() + Clone + 'static,
    on_next_page: impl Fn() + Clone + 'static,
    toview: &[ToViewItemModel],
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
    // 内嵌的「我的空间」视图（`UpWindow` 的内嵌模式，`embedded: true`：跳过窗口
    // 装饰）。**由组合根 app.rs 构造后注入**——本模块因此不需要认识 `window` 层
    // （见模块头注释的环）。`None` = 调用方没有可注入的空间视图（未登录 / mid
    // 未知），此时概览页回落到身份卡。
    embedded_space: Option<View>,
) -> View {
    // 未登录：任何视图都显示登录引导
    if !logged_in {
        return login_prompt(on_login);
    }

    // 卡片事件回调。注意：`me_ui` 由 app.rs 的 `Route::Me` 直接调用，是**活的入口**
    // （此前这里写成"me_ui 当前没有调用方"，与事实相反，已订正）；私密 Tab
    // （历史/收藏/稍后再看）的渲染已下沉到 `crate::ui::private_tabs`，由 UP 空间
    // 窗口调用（见该模块头注释：那里原本是 ui ↔ window 的环）。
    // 这里就地构建一次性 handlers——每次调用都走 `Callback::new`（三个新 `Rc`、
    // identity 恒为 `None`），因此每次渲染、每张卡都会为 tapped/entered/exited
    // 各重发一次 `SetRoutedCallback`（= 事件回调表项重写一遍）。
    // 这与"能否命中某个跳过机制"无关：reactor 里没有 `can_skip_update`，
    // "未变化子树跳过 reconcile"根本不存在，组件收到消息必然重跑 `view()`。
    // 若卡片列表成为重渲染热点，应改为由 app.rs 注入按 bvid 缓存的 handlers
    // （同 private_tabs 的写法），把闭包构造与这三处表替换一并省掉。
    // hover 语义在本入口仍是索引（folder_row 在用），video_card 的 hover
    // 高亮因此不随指针变化——dead code，不做进一步改造。
    let handlers = {
        let on_open = on_open.clone();
        move |bvid: &str| -> CardHandlers {
            let id = bvid.to_string();
            let open = on_open.clone();
            // 只有 tapped 做事：进入/退出是空回调（本入口的 hover 仍是索引语义）。
            card::handlers(
                move || open(id.clone()),
                || {},
                || {},
            )
        }
    };

    match &view {
        MeView::Overview => overview(
            acct,
            on_logout,
            on_open_settings,
            on_navigate,
            on_open_my_space,
            embedded_space,
        ),
        MeView::History => {
            // 观看时间格式化上下文：时区对象与"现在"每帧只算一次（见 `ViewClock`）
            let clock = ViewClock::new();
            // **历史页渲染诊断（已节流）**：
            //   count     : UI 手上到底有多少条（数据侧给够了吗）
            //   has_more  : 还有下一页吗（游标是否延续）
            //   is_loading: 正在加载吗（防连发是否卡住）
            // 若 count 恒为 20~30 且 has_more=false → **接口/游标**问题；
            // 若 has_more=true 但滚动不加载 → **UI 触发**问题。
            //
            // ⚠️ **必须节流**（2026-10-24 性能专项补）：本函数在 `Route::Me` 分支里
            // **每次 Root::view() 都跑**——停在历史页时，hover / 每秒 tick / 封面
            // 落盘唤醒 / 任何共享槽变更都会触发一次整树重建，于是这条日志会跟着
            // 每秒几十条地打。而每条都是一次 `format!` + channel 投递 + 写线程
            // write+flush，本身就是滚动卡顿的一个来源（app.rs 的 [route]、[perf]、
            // [render] 三处都做了同款节流，这里是漏网的第四处）。
            // 降成 1s 一条：上面三个量的变化都远慢于 1 秒，排查信息量不减。
            {
                use std::sync::atomic::{AtomicU64, Ordering};
                static LAST_ME_HISTORY_LOG_AT: AtomicU64 = AtomicU64::new(0);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                if now.saturating_sub(LAST_ME_HISTORY_LOG_AT.load(Ordering::Relaxed)) >= 1_000 {
                    LAST_ME_HISTORY_LOG_AT.store(now, Ordering::Relaxed);
                    crate::core::diag::diag(format!(
                        "[me-history/ui] 渲染 count={} has_more={history_has_more} is_loading={is_loading}",
                        history.len()
                    ));
                }
            }
            // ⚠️ 只算"构建时需要的东西"，**不**在这里把卡片建出来：`view_of` 交给
            // repeater，只有可见项才会被调用（历史记录几百条时这是主要的内存差别）。
            let hover_c = hover;
            let handlers_c = handlers.clone();
            let meta: Vec<String> = history
                .iter()
                .map(|h| format!("🕐 {}", fmt_view_time(h.view_at, &clock)))
                .collect();
            let meta = Rc::new(meta);
            let history_rc = Rc::new(history.to_vec());
            card_page(
                "历史记录",
                history_cols,
                history_cover_h,
                history.len(),
                // key 必须唯一：B 站游标历史是**按分 P** 记录的（同一稿件看过两个
                // 分 P 就是两条同 bvid 的记录），`HistoryItemModel` 又没保留 cid/part
                // 可用于区分；直接拿 bvid 当 key 会撞 reactor 的 `DuplicateKey`
                // （关窗 / 退 UI 线程，不是丢一帧）。带序号兜底，与 search.rs 同款。
                {
                    let history = Rc::clone(&history_rc);
                    move |i| format!("{}-{}", history[i].bvid, i)
                },
                move |i| {
                    let h = &history_rc[i];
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
                        &meta[i],
                        progress_ratio,
                        history_cover_h,
                        hover_c == Some(i),
                        handlers_c(&h.bvid),
                    )
                },
                // 分页状态：页码从 1 起；`has_more` 决定「下一页」是否可用。
                history_page,
                history_has_more,
                "还没有观看记录",
                error.clone(),
                is_loading,
                on_back.clone(),
                on_retry.clone(),
                {
                    let cb = on_prev_page.clone();
                    move || cb()
                },
                {
                    let cb = on_next_page.clone();
                    move || cb()
                },
            )
        }
        MeView::Favorites => {
            let hover_c = hover;
            let set_hover_c = set_hover.clone();
            let on_open_c = on_open_folder.clone();
            let folders_rc = Rc::new(folders.to_vec());
            sub_page(
                "我的收藏",
                folders_rc.len(),
                {
                    let folders = Rc::clone(&folders_rc);
                    move |i| format!("fav-{}", folders[i].id)
                },
                move |i| {
                    let f = &folders_rc[i];
                    let id = f.id;
                    let title = f.title.clone();
                    folder_row(
                        &f.title,
                        f.media_count,
                        hover_c == Some(i),
                        {
                            let set = set_hover_c.clone();
                            move || set(Some(i))
                        },
                        {
                            let set = set_hover_c.clone();
                            move || set(None)
                        },
                        {
                            let on = on_open_c.clone();
                            move || {
                                // 闭包实现 Fn：每次调用 clone 局部副本，避免 move 走
                                // 捕获的 title（否则首次调用后闭包退化为 FnOnce）
                                let t = title.clone();
                                on(id, t)
                            }
                        },
                    )
                },
                "还没有收藏夹",
                error.clone(),
                is_loading,
                on_back.clone(),
                on_retry.clone(),
            )
        }
        MeView::FavDetail => {
            // 同历史记录：传构建器而不是建好的卡片，让 repeater 只建可见项。
            let hover_c = hover;
            let handlers_c = handlers.clone();
            let videos_rc = Rc::new(fav_videos.to_vec());
            card_page(
                &fav_cur_title,
                history_cols,
                history_cover_h,
                videos_rc.len(),
                // 同一收藏夹理论上不该重复，但 key 撞车会让整帧渲染被丢弃
                // （不是"少一张卡"这么轻），统一带序号兜底（同 search.rs）。
                {
                    let videos = Rc::clone(&videos_rc);
                    move |i| format!("{}-{}", videos[i].bvid, i)
                },
                move |i| {
                    let v = &videos_rc[i];
                    let meta = format!("{}播放", fmt_count(v.view));
                    video_card(
                        &v.bvid,
                        &v.title,
                        &v.cover,
                        &v.up_name,
                        v.duration_secs as u64,
                        &meta,
                        None,
                        history_cover_h,
                        hover_c == Some(i),
                        handlers_c(&v.bvid),
                    )
                },
                // 收藏夹内视频：接口是游标分页，一页 20 条；`has_more` 恒 false
                // 时「下一页」禁用（收藏夹详情当前只拉首屏，翻页需要新的游标态）。
                fav_page,
                false,
                "这个收藏夹还没有视频",
                error.clone(),
                is_loading,
                on_back.clone(),
                on_retry.clone(),
                // 收藏夹内视频分页（同样翻页替换，不累加）。
                {
                    let cb = on_prev_page.clone();
                    move || cb()
                },
                {
                    let cb = on_next_page.clone();
                    move || cb()
                },
            )
        }
        MeView::ToView => {
            // 同历史记录：传构建器，让 repeater 只建可见项。
            let hover_c = hover;
            let handlers_c = handlers.clone();
            let toview_rc = Rc::new(toview.to_vec());
            card_page(
                "稍后再看",
                history_cols,
                history_cover_h,
                toview_rc.len(),
                // key 必须唯一（同历史：bvid 重复会触发 `DuplicateKey`，
                // 关窗口 / 退出 UI 线程，不是丢一帧）
                {
                    let items = Rc::clone(&toview_rc);
                    move |i| format!("{}-{}", items[i].bvid, i)
                },
                move |i| {
                    let t = &toview_rc[i];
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
                        history_cover_h,
                        hover_c == Some(i),
                        handlers_c(&t.bvid),
                    )
                },
                // 稍后再看：同为游标分页，翻页替换。
                toview_page,
                false,
                "稍后再看还是空的",
                error.clone(),
                is_loading,
                on_back.clone(),
                on_retry.clone(),
                {
                    let cb = on_prev_page.clone();
                    move || cb()
                },
                {
                    let cb = on_next_page.clone();
                    move || cb()
                },
            )
        }
    }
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
                .foreground(kit::text_primary()),
            // `Button::content()` 返回 `View`：所有属性/事件必须在 content 之前挂
            Button::new()
                .horizontal_alignment(HorizontalAlignment::Center)
                .background(kit::accent())
                .foreground(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                })
                .padding(16.0)
                .on_click(on_login)
                .content("扫码登录"),
        )).into()
}

/// 概览页：头像 + 身份 + 功能入口卡 + 设置。
/// 头像/身份卡可点 → 打开自己的 UP 主空间（与别人的空间复用同一组件）。
/// `embedded_space` 是组合根注入的"内嵌空间视图"（见 `me_ui` 的同名参数）。
fn overview(
    acct: Option<LoginUser>,
    on_logout: impl Fn() + Clone + 'static,
    on_open_settings: impl Fn() + Clone + 'static,
    on_navigate: impl Fn(MeView) + Clone + 'static,
    on_open_my_space: impl Fn() + Clone + 'static,
    embedded_space: Option<View>,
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
        ).into(),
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
            .content(StackPanel::new())
            .into(),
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
                        .foreground(kit::text_primary()),
                    kit::caption("进入我的空间 ›").foreground(kit::accent()),
                )),
            kit::text_block("已通过扫码登录")
                .font_size(12.0)
                .foreground(kit::text_secondary()),
            Button::new()
                .foreground(kit::text_secondary())
                .on_click(on_logout)
                .content("退出登录"),
        ));

    // 身份卡（头像 + 昵称）：整卡可点 → 自己的 UP 主空间（PiliPlus 同款交互）
    //
    // 真 `Button`，不是 `Border + on_tapped`：整卡是这一屏唯一可点的东西（登录态
    // 已确认、账号资料还没回来的那一拍就只渲染它），旧写法鼠标移上去、按下去都
    // 没有任何反馈，键盘 Tab 也到不了它。
    //
    // 外观仍是原来那张卡：常态**全透明底 + 1px 半透明白描边**。颜色走
    // `resource_overrides` 覆写模板的 `ButtonBackground*` / `ButtonBorderBrush*`
    // ——按钮模板在 PointerOver / Pressed 状态下用**动画**改这两个属性（优先级高于
    // 本地值），直接设 `background` / `border_brush` 会在鼠标移入的瞬间被换回模板
    // 默认的浅灰。悬停时底色多一层很淡的白、描边提亮，按下再深一档。
    //
    // 三态颜色改走 `kit::card_*` 真源：深色下是"透明卡 + 白水洗"，浅色下换成
    // "近白微灰卡 + 淡黑水洗"——浅色主题里再往白卡上叠白，鼠标移上去等于没反应。
    let identity_card = Button::new()
        .corner_radius(12.0)
        .padding(Thickness::new(28.0, 18.0, 28.0, 18.0))
        // 整卡点击 → 自己的 UP 主空间。`on_click` 的语义比 `on_tapped` 更严：
        // 按下后拖出去再松手算取消，不会误触发。
        .on_click(move || on_open_my_space())
        // 卡片内容（头像 + 昵称）靠左：按钮默认把内容居中，不改的话头像会被推到
        // 卡片正中间，与"资料行"的观感完全不同。
        .horizontal_content_alignment(HorizontalAlignment::Left)
        .resource_overrides(
            ResourceOverrides::new()
                .set("ButtonBackground", kit::card_bg())
                .set("ButtonBackgroundPointerOver", kit::card_bg_hover())
                .set("ButtonBackgroundPressed", kit::card_bg_pressed())
                .set("ButtonBorderBrush", kit::card_border())
                .set("ButtonBorderBrushPointerOver", kit::card_border_hover())
                .set("ButtonBorderBrushPressed", kit::card_border_pressed()),
        )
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
    //
    // 内嵌空间视图本身由 app.rs 注入（`embedded_space`）：本模块不认识 `window` 层，
    // 但"我的页里点进自己的空间"这个真实需求原样保留——组件、参数（mid / embedded）
    // 与它在树中的位置都没变，只是构造点从这一行移到了组合根。
    let _ = (&identity_card, &feature_cards, &on_open_settings);
    match (user.as_ref(), embedded_space) {
        // 已登录：整页交给注入的内嵌空间视图（其内部按 `embedded` 跳过窗口装饰）
        (Some(_), Some(space)) => space,
        // 未登录 / 调用方没能提供空间视图：登录引导（点击弹登录窗，密码 / 扫码二选一）
        _ => identity_card.into(),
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
        .background(kit::card_bg())
        .border_brush(kit::card_border())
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
                        .foreground(kit::text_primary()),
                    kit::caption(subtitle).foreground(kit::text_secondary()),
                )),
        ).into()
}

/// 子页顶部返回栏：‹ 返回按钮 + 标题（历史 / 收藏 / 稍后再看共用）
fn sub_header(title: &str, on_back: impl Fn() + Clone + 'static) -> View {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            Border::new()
                .background(kit::card_bg())
                .border_brush(kit::card_border())
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(16.0)
                .width(32.0)
                .height(32.0)
                // 返回按钮点击（Tapped：按下与抬起同一元素内才算点击）
                .on_tapped(move || on_back())
                .content(
                    kit::text_block("‹")
                        .font_size(20.0)
                        .foreground(kit::text_primary())
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                ),
            kit::text_block(title)
                .font_size(20.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary()),
        )).into()
}

/// 子页骨架：顶部返回 + 标题 + 列表（scroll_viewer），含加载/空/错误态
fn sub_page(
    title: &str,
    // ⚠️ 同 `card_page`：传**构建器**而不是建好的行。收藏夹列表可以很长，
    // 预建 `Vec<(key, View)>` 会让每行都被构建出来。
    count: usize,
    key_of: impl Fn(usize) -> String + Clone + 'static,
    view_of: impl Fn(usize) -> View + Clone + 'static,
    empty_text: &str,
    error: Option<String>,
    is_loading: bool,
    on_back: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
) -> View {
    let header = sub_header(title, on_back);

    // 加载 / 错误 / 空 / 列表
    let body: View = if is_loading && count == 0 {
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(40.0)
                    .height(40.0),
            ).into()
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
                    .foreground(kit::text_secondary())
                    .text_wrapping(TextWrapping::Wrap),
                Button::new()
                    .on_click({
                        let on_retry = on_retry.clone();
                        move || on_retry()
                    })
                    .content("重试"),
            )).into()
    } else if count == 0 {
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(kit::text_block(empty_text).foreground(kit::text_secondary())).into()
    } else {
        // **B 方案**：单列 repeater，只建可见行（收藏夹可能有几百个）。
        StackPanel::new()
            .spacing(10.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((virtual_grid::repeater_column(count, 0, key_of, view_of),))
            .into()
    };

    // ScrollViewer 没有 padding：整页内边距由外层 Border 提供
    Border::new().padding(20.0).content(
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .content(StackPanel::new().spacing(16.0).children((header, body))),
    ).into()
}

/// 视频卡片网格页骨架：返回栏 + 卡片网格（等高，首页卡片同款）。
/// 历史 / 收藏夹内视频 / 稍后再看 三个页面共用——卡片已在调用方构造好，
/// 本函数负责网格布局 + 空/错误/加载态 + 可选"加载更多"。
#[allow(clippy::too_many_arguments)]
fn card_page(
    title: &str,
    cols: usize,
    cover_h: f64,
    // ⚠️ 传**构建器**而不是建好的卡片：`Vec<(key, View)>` 会在这里之前就把每一张
    // 卡都建出来（历史记录动辄几百条 → 全量视图树），虚拟化就白做了。改成
    // `(count, key_of, view_of)` 后，只有库判定"可见"的项才会真正构建。
    count: usize,
    key_of: impl Fn(usize) -> String + Clone + 'static,
    view_of: impl Fn(usize) -> View + Clone + 'static,
    // **分页浏览**（不是"加载更多"累加）：`page` 从 1 开始；`has_more` 表示
    // 还有下一页。用户点「下一页」时整页**替换**成新的一批，而不是越堆越长。
    page: u32,
    has_more: bool,
    empty_text: &str,
    error: Option<String>,
    is_loading: bool,
    on_back: impl Fn() + Clone + 'static,
    on_retry: impl Fn() + Clone + 'static,
    on_prev_page: impl Fn() + Clone + 'static,
    on_next_page: impl Fn() + Clone + 'static,
) -> View {
    let header = sub_header(title, on_back);
    // 加载 / 错误 / 空 / 卡片网格
    let body: View = if is_loading && count == 0 {
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(40.0)
                    .height(40.0),
            ).into()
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
                    .foreground(kit::text_secondary())
                    .text_wrapping(TextWrapping::Wrap),
                Button::new().on_click(on_retry).content("重试"),
            )).into()
    } else if count == 0 {
        Border::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .content(kit::text_block(empty_text).foreground(kit::text_secondary())).into()
    } else {
        // **B 方案**：交给 `virtual_grid::repeater_masonry`（每列一个 repeater），
        // 只有库判定可见的项才会被构建。原来这里是"先把所有卡片建成 Vec<(key,View)>
        // 再摆进 Grid"——历史记录动辄几百条，视图树全量建出来，虚拟化等于没做。
        //
        // 卡片等高（规则网格）：估算高度用 `cover_h` + 文本区，列分配退化成
        // 规则轮转 `i % cols`（与旧 Grid 的行列排布逐一对应）。
        //
        // **分页按钮**（2026-10-24 实测后的最终方案）。
        //
        // 为什么不用"滚动触底自动加载"：实测证明 reactor 的 `ItemsRepeater`
        // **只 realize 首屏那一批项**（一列 27 项时 `view_of` 只被调用 0..7，
        // 滚动后仍是 0..7）——它的虚拟化没和 ScrollViewer 滚动位置联动。
        // 于是"尾部项被 realize"这个探针前提根本不成立（实测命中 0 次），
        // 而首屏之外的项也永远不会被构建 → **滚动到底确实看不到更多**。
        //
        // 分页按钮不依赖虚拟化的滚动联动，是当前唯一 100% 可控的可达路径：
        // 点一次拉下一页、把结果追加进来，用户有明确预期。
        //
        // 注意：`ItemsRepeater` 仍只 realize 首屏——所以**每页条数不能超过一屏
        // 能显示的量**，否则该页后半部分仍然看不到。这就是 `ME_PAGE_HINT` 的
        // 由来说明：它把每页的条数压在一屏内（见 app.rs 的页大小）。
        let (grid_el, _total) = virtual_grid::repeater_masonry(
            cols,
            16.0,
            count,
            move |_| cover_h + 96.0,
            key_of,
            view_of,
        );
        let mut sections: Vec<(String, View)> = vec![("grid".to_string(), grid_el)];
        // **分页控件：上一页 / 第 N 页 / 下一页**（用户明确要的形态）。
        //
        // 为什么是翻页而不是"加载更多"：用户要的是"一次看一页、可以往回翻"，
        // 不是无限累加。翻页还顺带解决了另一个硬约束 —— 实测 reactor 的
        // `ItemsRepeater` 只 realize 首屏那批项（滚动不会 realize 新项），
        // 所以一页必须能在一屏内放下才保证"全都看得见"；一页 20 条 6 列约
        // 3 行正好。
        //
        // 「上一页」在第 1 页禁用；「下一页」在 `has_more=false` 时禁用（不是
        // 隐藏——隐藏会让按钮位置跳动，用户还以为界面坏了）。
        sections.push((
            "pager".to_string(),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    {
                        let cb = on_prev_page.clone();
                        Button::new()
                            .is_enabled(page > 1 && !is_loading)
                            .on_click(move || cb())
                            .content("上一页")
                    },
                    kit::text_block(format!("第 {page} 页"))
                        .font_size(13.0)
                        .foreground(kit::text_secondary()),
                    {
                        let cb = on_next_page.clone();
                        Button::new()
                            .is_enabled(has_more && !is_loading)
                            .on_click(move || cb())
                            .content("下一页")
                    },
                ))
                .into(),
        ));
        StackPanel::new()
            .spacing(16.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(sections.into_iter().map(|(k, v)| KeyedView::new(k, v))).into()
    };

    // ScrollViewer 没有 padding：整页内边距由外层 Border 提供
    Border::new().padding(20.0).content(
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
            .content(StackPanel::new().spacing(16.0).children((header, body))),
    ).into()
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
        .background(kit::card_bg())
        .border_brush(if hovered { kit::accent() } else { kit::card_border() })
        .border_thickness(Thickness::uniform(1.0))
        // hover「激活动画」：与视频卡、首页/直播卡同一套（同源见
        // [`CardHover::hover_lift`]：上浮量、缩放倍率、补间时长都出自 ui/card.rs）。
        .hover_lift(hovered)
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
                .margin(12.0)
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
                                .foreground(if hovered { kit::accent() } else { kit::text_primary() }),
                            kit::text_block(format!("{count} 个视频"))
                                .font_size(12.0)
                                .foreground(kit::text_secondary()),
                        )),
                )),
        ).into()
}
