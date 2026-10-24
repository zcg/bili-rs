//! UP 主空间视图（PiliPlus 同款布局 + Tab：投稿 / 合集 / 动态）。
//!
//! 自己看自己（`is_self`：内嵌在"我的"页 / 打开自己的空间）时**额外追加**
//! 历史 / 收藏 / 稍后 三个 Tab（索引 [`TAB_HISTORY`] / [`TAB_FOLDERS`] /
//! [`TAB_TOVIEW`]）：内容直接复用 [`crate::ui::private_tabs::private_tabs`]（同一套卡片
//! 渲染，不另起一套），数据由 [`UpWindow`] 自己经 `crate::api::fav::*` 拉取
//! （不依赖 app.rs 的共享槽）。看别人的空间时仍只有 投稿 / 合集 / 动态。
//!
//! 独立窗口由组件 [`UpWindow`]（`impl Component`，`Input = u64` = mid）承载；
//! 开窗入口 [`open_up_window`] 只把请求投入 [`crate::core::window_bus`]，由根组件的
//! tick drain 后 `cx.open_window(View::component::<UpWindow>(mid))`。
//!
//! 动态评论：视频动态 → 播放器评论区；图文/文字动态 → 独立评论窗口
//! （[`open_dynamic_comments`] → 组件 [`DynamicCommentsWindow`]，只读浏览 +
//! 显式「加载更多」分页）。
//!
//! ⚠️ 迁移说明（windows-reactor 新版模型）：
//! - 旧版 `up_space_view(cx: &mut RenderCx, mid, extra_tabs, enabled, logout_slot)`
//!   里的 hooks 状态全部搬到 `struct UpWindow` 字段；渲染逻辑保留在自由函数
//!   [`up_space_view`] 中（`UpWindow::view` 调用它）。
//! - 旧版「两种挂载方式」中，主窗口"我的"页内嵌（`enabled` / `extra_tabs` /
//!   `logout_slot`）依赖调用方 app.rs 传入 hooks 状态与插槽元素；该内嵌入口已整体
//!   移除（"我的"页改为走开窗总线打开本组件），空间视图只由独立窗口组件
//!   [`UpWindow`] 承载，内嵌参数随之取消（独立窗口本就不传 extra_tabs、
//!   enabled=true、logout_slot=None，故独立窗口行为不变）。
//! - 无限滚动：滚动触底（提前 450px）自动加载下一页已恢复，由
//!   [`ElementRef`]`<ScrollViewer>` + `observe_scroll_offsets` 在 `use_effect` 中
//!   注册观察实现（见 [`up_space_view`] 的注册注释）；[`load_footer`] 的
//!   「加载更多」按钮保留为显式兜底入口。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use windows_reactor::*;

use crate::api::auth::is_logged_in;
use crate::api::auth::logout;
use crate::api::auth::my_mid_cached;
use crate::api::auth::spawn_buvid_reseed;
use crate::api::comment::list_typed;
use crate::api::fav::fav_folder_videos;
use crate::api::fav::fav_folders;
use crate::api::fav::history_list;
use crate::api::fav::toview_list;
use crate::api::fav::HistoryCursor;
use crate::api::up::up_collection_videos;
use crate::api::up::up_collections;
use crate::api::up::up_dynamics;
use crate::api::up::up_space;
use crate::api::up::up_videos_ordered;
use crate::api::up::UpVideoPage;
use crate::api::up::{UpCollection, UpDynamic, UpSpaceModel, UpVideoItem};
use crate::api::video::follow_up;
use crate::core::diag::diag;
use crate::core::image_cache::display_uri;
use crate::core::window_bus::request;
use crate::core::window_bus::WindowRequest;
use crate::model::fmt_count;
use crate::model::{CommentItem, FavFolderModel, FavVideoModel, HistoryItemModel, ToViewItemModel};
use crate::prefs::appearance::get;
use crate::prefs::appearance::subscribe_checked;
use crate::ui::card::handlers;
use crate::ui::card::CardHandlers;
use crate::ui::card::CardHover;
use crate::ui::virtual_grid;
use crate::ui::kit;
use crate::ui::private_tabs::private_tabs;
use crate::window::article::open_article_window;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use std::collections::HashMap;
use std::collections::HashSet;
use std::iter::repeat_n;
use std::sync::atomic::AtomicU64;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 打开播放窗口：直接投递开窗总线请求（`crate::window::player::open_player_window`
/// 本身就是 `WindowRequest::Player` 的入队包装；此处直接入队，语义等价且不耦合
/// 播放器组件尚未就绪的导出符号）。
fn request_player(bvid: String) {
    request(WindowRequest::Player { bvid });
}

// 品牌色 / 文字 / 卡片色走 `crate::ui::kit` 的调色板真源（跟随系统明暗的函数）。
// 本文件此前自带一份拷贝，浅色主题下就是白底白字——不要再复制回来。

// ===== 自己空间专属 Tab（历史 / 收藏 / 稍后）的编号 =====
// 既有 Tab 用 0/1/2（投稿/合集/动态），3 留空不用，新增的从 4 起编号，避免与
// 任何历史版本（旧版 extra_tabs 私密 Tab）冲突。
/// 观看历史（内容由 [`crate::ui::private_tabs::private_tabs`] 渲染）
const TAB_HISTORY: u8 = 4;
/// 收藏夹列表
const TAB_FOLDERS: u8 = 5;
/// 稍后再看
const TAB_TOVIEW: u8 = 6;

// ===== 各列表的硬上限 =====
//
// 为什么必须有：这四个列表的翻页判据原先只有接口给的 `is_end` / `has_more`，本
// 文件里没有任何条数约束。而接口只会一直告诉你"还有更多"——投稿最多能到 5000 条
// （每项含 bvid/标题/封面 URL，实测量级 ≈1.2MB 常驻字符串），合集、动态、动态评论
// 同理。本项目的既有口径是"给列表设内存上限，到顶就不再要"（`window/player.rs`
// 的 `COMMENTS_CAP=300`、`app.rs` 的 `ME_HISTORY_CAP=3000` / `SEARCH_MAX_ITEMS`,
// 语义都是**到顶不再请求**，而不是从头部丢弃——头部丢弃会让滚动位置跳动、
// 并反复触发触底判据）。
//
// 达上限时把 `is_end` / `has_more` 置位（视同"到底"），底部状态行据此显示
// "已加载上限"而不是"已到底"（见 [`load_footer`]）。
/// 投稿 / 合集内视频的上限
const UP_VIDEO_CAP: usize = 2000;
/// 动态 Tab 的上限（每条动态含封面 URL + 正文 + 可选的转发嵌套，比视频条目更重）
const UP_DYNAMIC_CAP: usize = 2000;
/// 动态评论的上限（与 `window/player.rs` 的 `COMMENTS_CAP=300` 对齐）
const UP_COMMENT_CAP: usize = 300;
/// 自己空间的历史上限（与 `app.rs` 的 `ME_HISTORY_CAP` 取值一致：同一份"观看
/// 历史"在两条路径上被加载，两个上限不该一宽一窄）
const ME_HISTORY_CAP: usize = 3000;

/// 追加后按上限截断（**从尾部截**：已加载的前缀一条不动）。
///
/// 为什么不是"超了就不追加"：一页 30 条是整页搬回的，到 1990 条时这一页仍要进来，
/// 只是最后几条留在服务器上不再要——截尾正好表达这个语义。
fn cap_truncate<T>(list: &mut Vec<T>, cap: usize) {
    if list.len() > cap {
        list.truncate(cap);
    }
}

/// 打开 UP 主空间独立窗口（mid == 自己 → 标题"我的空间"且不显示关注按钮）。
///
/// ⚠️ 迁移：旧版用 `ReactorWindow` + thread_local `WindowHandle` 并「关闭已有窗口」
/// 实现单窗口约束；新版 reactor 删除了 `ReactorWindow` / `WindowHandle`，开窗只能由
/// 持有 `ComponentContext` 的组件调 `open_window`。这里改为把请求投入
/// [`crate::core::window_bus`]，由根组件 tick drain 后
/// `cx.open_window(View::component::<UpWindow>(mid))`。
/// **原「单窗口约束 / 关闭已有窗口」逻辑随之删除**（开/关窗由开窗总线与各窗口
/// `cx.window().request_close()` 决定，跨窗口不再共享句柄）。
pub fn open_up_window(mid: u64) {
    diag(format!("[up_window] open_up_window mid={mid}"));
    request(WindowRequest::Up { mid });
}

/// 打开动态评论窗口（图文/文字动态的评论区；视频动态直接走播放器）。
/// `ctype`: 11=图片动态 17=文字动态（B 站评论 type）；`oid`: dynamic_id。
///
/// ⚠️ 迁移：同 [`open_up_window`]，改为投入 [`crate::core::window_bus`]；原「单窗口约束 /
/// 关闭已有窗口」逻辑删除。
pub fn open_dynamic_comments(ctype: i64, oid: i64, excerpt: String) {
    request(WindowRequest::DynamicComments {
        ctype,
        oid,
        excerpt,
    });
}

// ===================== UP 主空间组件 =====================

/// UP 主空间窗口组件：原 `up_space_view` 里的全部 hook 状态集中在此。
pub struct UpWindow {
    /// 空间 mid（组件 Input 的镜像；`update` 拿不到 Input，靠它发请求/判 is_self）
    mid: u64,
    /// 内嵌模式：本视图被渲染在**别人的窗口里**（"我的"页面直接复用这套空间布局）。
    /// 此时跳过窗口装饰（标题 / 客户区尺寸 / 背景）——那些是宿主窗口的事，内嵌时
    /// 去改会把主窗口标题改掉。尺寸事件照旧订阅（布局列数仍要跟随宿主窗口宽度）。
    embedded: bool,
    /// 这个实例**创建时**是否就是"自己的空间"（`my_mid_cached()` 命中 input.mid）。
    ///
    /// 与 view 里实时的 `is_self` 不是一回事：退出登录后 `my_mid_cached()` 变成 None，
    /// 而独立的"我的空间"窗口 `embedded == false` —— 早退登录引导与右上角按钮原先都
    /// 依赖 `embedded` 判定，于是退出后整页退化成"陌生 UP 主的空间 + 一个灰掉的
    /// '+ 关注'按钮"：既回不到登录引导，也没法登录。用本字段记住"这本来就是我自己
    /// 的空间"，退出登录后照样走登录引导并显示「登录」按钮。
    self_space: bool,
    // —— 空间信息 ——
    space: Arc<Mutex<Option<UpSpaceModel>>>,
    /// 空间信息接口失败（用户不存在 / 风控 / 网络）。独立于投稿的 [`UpWindow::error`]：
    /// `create` 里空间信息与投稿首页是并发发的两个请求，共用一个槽时「空间失败 +
    /// 投稿成功」会被投稿成功分支的清空动作顺手擦掉，头部于是永远停在「正在加载
    /// UP 主信息…」——没有昵称/头像/关注按钮，也没有重试入口。
    space_error: Arc<Mutex<Option<String>>>,
    error: Arc<Mutex<Option<String>>>,
    // —— 投稿列表 ——
    videos: Arc<Mutex<Vec<UpVideoItem>>>,
    page: Arc<Mutex<u32>>,
    total: Arc<Mutex<u64>>,
    is_end: Arc<AtomicBool>,
    up_loading: bool,
    /// 投稿翻页请求序号（单调递增）。响应回来只认"最后一次请求"：排序 0→1→0
    /// 回切时 `order` 会重新相等，仅比对 `order` 无法识别过期响应，旧页会被
    /// 当成合法追加塞进新排序的列表里。
    up_more_req: u32,
    /// 投稿「加载更多」失败（与首屏失败分开）。此前翻页失败也写 `error`，而渲染里
    /// `error` 判定排在列表之前 → 已加载的列表连 `load_footer` 一起被错误框替换，
    /// 用户浏览进度被吞。现在翻页失败只在列表尾部提示「加载失败 + 重试」，
    /// 重试也只重拉那一页（列表不丢）。
    up_more_error: Option<String>,
    /// 投稿排序：0=最新发布 1=最多播放（PiliPlus 同款，右上角切换）
    up_sort: u8,
    // 投稿 hover 用 bvid（稳定标识）而非全局索引：索引随分页/排序切换/列表
    // 重排而漂移，按索引缓存的卡片回调会跟着失效（首页同款教训）。
    hover: Option<String>,
    // 投稿视频卡片事件回调缓存（key = bvid）。此前每次渲染都为每张卡新建三个
    // 闭包（数百张卡 = 数百次闭包分配 + 每次重渲染的 `SetRoutedCallback` 表替换），
    // 是 UP 空间滚动与 hover 的主要开销之一。缓存后跨渲染复用同一 Rc（Callback
    // PartialEq = Rc::ptr_eq 或 identity 相等），构造与表替换双双省掉。
    // 注意：**不是"跳过 diff"**——reactor 没有 `can_skip_update` / "未变化子树
    // 跳过 reconcile" 的机制，组件收到消息仍会全量重跑 `view()`。
    up_video_handlers: Arc<Mutex<HashMap<String, CardHandlers>>>,
    // —— 关注 / 取关 ——
    follow_loading: bool,
    followed_override: Option<bool>,
    // —— 合集 Tab ——
    collections: Arc<Mutex<Option<Vec<UpCollection>>>>,
    coll_loaded: Arc<AtomicBool>,
    coll_loading: bool,
    /// 合集内视频翻页请求序号（递增；理由同 [`UpWindow::up_more_req`]，用于在
    /// 重开合集 / 退回列表后丢弃仍在飞的旧合集响应）
    coll_more_req: u32,
    /// 合集 Tab 的加载失败信息（合集列表 / 合集内视频首页两处）。
    /// 这两处的 `Err` 此前被直接丢弃，界面只能落到「上滑加载合集…」或「合集中
    /// 暂无视频」这类空态文案上——用户既看不到失败原因，也没有重试入口，只能把
    /// 网络/接口错误误读成"这个 UP 确实没有内容"。呈现复用本文件的 `error_box`
    /// （与投稿 Tab 同款），只是按 Tab 分槽，免得投稿 Tab 的失败把合集 Tab 也
    /// 变成错误页。
    coll_error: Option<String>,
    /// 合集内视频「加载更多」失败：只在列表尾部提示，不替换已加载的列表
    /// （理由同 [`UpWindow::up_more_error`]）。
    coll_more_error: Option<String>,
    coll_open: Option<UpCollection>,
    coll_videos: Arc<Mutex<Vec<UpVideoItem>>>,
    coll_page: Arc<Mutex<u32>>,
    coll_total: Arc<Mutex<u64>>,
    coll_end: Arc<AtomicBool>,
    // 合集 hover 同样改稳定键（coll-{collection_id}），并缓存卡片回调。
    coll_hover: Option<String>,
    up_coll_handlers: Arc<Mutex<HashMap<String, CardHandlers>>>,
    // —— 动态 Tab ——
    dyn_items: Arc<Mutex<Vec<UpDynamic>>>,
    dyn_offset: Arc<Mutex<Option<String>>>,
    dyn_has_more: Arc<AtomicBool>,
    dyn_loaded: Arc<AtomicBool>,
    /// 动态当前页码（分页浏览：翻页**替换**，不是追加）。
    dyn_page: Arc<AtomicU32>,
    dyn_loading: bool,
    /// 动态 Tab 的加载失败信息（首拉）；理由同 [`UpWindow::coll_error`]——
    /// 失败静默时"上滑加载动态…"会被当成最终状态。
    dyn_error: Option<String>,
    /// 动态「加载更多」失败：只在列表尾部提示，不替换已加载的列表。
    dyn_more_error: Option<String>,
    /// 动态卡「评论 / 播放」入口回调缓存（key = 动态 id）。
    /// 理由同 [`UpWindow::up_video_handlers`]：闭包跨渲染复用同一 Arc 才能省掉
    /// 每帧的闭包构造与 `SetRoutedCallback` 表替换；此前动态卡每次渲染都新建
    /// 闭包，长列表滚动明显更卡。（同样地，这不是"跳过 diff"的机制——reactor
    /// 里没有未变化子树跳过 reconcile 这回事。）
    dyn_card_handlers: Arc<Mutex<HashMap<String, Callback<()>>>>,
    // —— 自己空间专属 Tab：历史 / 收藏 / 稍后（仅 is_self 时出现）——
    // 数据由本组件自己拉（`spawn_me_load`），不依赖 app.rs 的共享槽。
    /// 云历史列表（`api::fav::history_list`）
    me_history: Arc<Mutex<Vec<HistoryItemModel>>>,
    /// 历史的下一页游标（`None` = 第一页 / 已到底）。
    ///
    /// 类型是 [`crate::api::fav::HistoryCursor`]（三元组）而不是 `Option<u64>`：
    /// 旧实现只存 `cursor.max`，而这个接口的游标**必须三个字段一起带回去**，
    /// 少一个服务端就每页都返回第一页。故障记录见该类型的文档。
    me_history_cursor: Arc<Mutex<Option<HistoryCursor>>>,
    /// 历史当前页码（分页浏览：翻页**替换**，不累加）
    me_history_page: Arc<AtomicU32>,
    /// 收藏夹列表（`api::fav::fav_folders`）
    me_folders: Arc<Mutex<Vec<FavFolderModel>>>,
    /// 稍后再看列表（`api::fav::toview_list`）
    me_toview: Arc<Mutex<Vec<ToViewItemModel>>>,
    /// 三套数据的错误聚合（三套独立拉取，单套失败不阻塞其余）
    me_error: Arc<Mutex<Option<String>>>,
    /// 三套数据（或历史下一页）加载中
    me_loading: bool,
    /// 三套数据已完成过一次加载（空态文案据此区分"还没有…"与"上滑加载"）
    me_loaded: bool,
    /// 收藏 Tab 里展开的收藏夹 media_id（0 = 未展开；再点同一夹即收起）
    fav_open_id: u64,
    /// 展开的收藏夹内视频（`api::fav::fav_folder_videos`）
    fav_videos: Arc<Mutex<Vec<FavVideoModel>>>,
    /// 收藏夹内视频加载中
    fav_loading: bool,
    /// Tab 状态：0=投稿 1=合集 2=动态 4=历史 5=收藏 6=稍后（[`TAB_HISTORY`] 等）
    tab: u8,
    /// 窗口客户区尺寸（原 `use_inner_size`）：列数随宽度自适应。
    /// 新版无 `use_inner_size`，改为 `cx.on_window_size` 事件 + 初始默认值。
    window_size: (f64, f64),
    /// **内嵌模式**下宿主每帧写入的窗口宽度（`f64` 的位模式）。
    ///
    /// # 为什么需要这个槽
    ///
    /// 内嵌到"我的"页时，组件**不能**自己订阅 `on_window_size`：reactor 对同一
    /// 窗口只允许注册一次，宿主 `Root` 已经订阅了，再注册会
    /// `DuplicateWindowSizeObservation` **直接终止进程**（实测崩溃点）。
    ///
    /// 而宽度是算卡片列数的**唯一输入**。旧实现没有这条通路，
    /// `window_size` 永远停在 `create` 里的默认值 `(1120, 720)` —— 于是
    /// **内嵌视图的列数与窗口实际宽度完全无关**：把窗口从 1200 拉到 2400，
    /// 卡片数量一动不动。用户反馈"改了跟没改一样"，我第一反应是自己算错了
    /// 公式，其实公式没错、**喂进去的是个死值**。
    ///
    /// # 为什么是原子槽而不是消息
    ///
    /// 宽度是**连续量**，每帧都变。走消息会有两个问题：宿主每帧排一条消息、
    /// 组件每帧处理一条，而值本身没变；更要命的是让依赖宽度的 effect 每帧重挂
    /// （滚动观察注册在同一个组件里）。原子槽无分配、无消息、可无锁读，
    /// 渲染路径上只多一次原子读。
    ///
    /// 存位模式而不是 `AtomicU64` 直接存整数：`f64` 的位模式往返无损，
    /// 而"宽度 × 1000 取整"会引入 0.001 DIP 的台阶，列宽会出现抖动。
    host_width_slot: Option<Arc<AtomicU64>>,
    /// 内容区 `ScrollViewer` 的引用（跨渲染稳定，`ElementRef` 由 reactor 在控件
    /// 挂载时发布绑定）：`up_space_view` 的 `use_effect` 用它注册
    /// `observe_scroll_offsets`，滚动触底（提前 450px）时按当前 Tab 发
    /// `UpMsg::LoadMore*` 入队（旧版 `on_view_changed` 的等价物）。
    viewer: ElementRef<ScrollViewer>,
    /// 滚动分页的**触发去重状态**（同 `window/player.rs` 的
    /// `comment_scroll_armed` 思路，但这里有两种触发，所以记一对值）：
    ///
    /// - `.0` = 上次判定时是否处于"近底"：只有"不近底 → 近底"的**上升沿**才发
    ///   `LoadMore*`（滚动中每个像素都会回调，没有它就会每像素排一条请求）；
    /// - `.1` = 上次**欠填补拉**时的内容高度（`extent_height`）：内容高度变了 =
    ///   上一轮补的数据到了 → 允许再补一页；没变 = 没有更多内容（或那一页失败）
    ///   → 停下。初值 `NAN` 与任何高度都不相等，首次必定允许补拉。
    ///
    /// 为什么必须有：`observe_scroll_offsets` **订阅时会先按当前 offsets 回调
    /// 一次**，而 ViewChanged 在滚动中每个像素都触发；没有这两道去重，闸门一
    /// 翻转（观察重挂）就会立刻又判触底 → 再发一页，形成自激链。
    scroll_armed: Rc<Cell<(bool, f64)>>,
}

/// UP 主空间组件消息（需 `Send`：`spawn_background` 要求）。
#[derive(Clone)]
pub enum UpMsg {
    /// 外观已变更：重绘一次，`view()` 自己重新读外观。
    AppearanceChanged,
    /// 重试（空间信息 + 投稿首页）
    Retry,
    /// 合集 Tab 加载失败后的重试：停在合集列表页重拉列表，停在合集内则重拉该
    /// 合集的视频首页（对应 `CollFirstLoaded` 的失败）
    RetryCollections,
    /// 动态 Tab 加载失败后的重试：重拉第一页
    RetryDynamics,
    /// 投稿「加载更多」失败后的重试：重拉失败的那一页（已加载列表保留）。
    /// 与滚动自动触发的 `LoadMoreUp` 分开：失败态下 `LoadMoreUp` 会被闸门挡住，
    /// 只有用户显式点重试才走这条。
    RetryUpMore,
    /// 合集内视频「加载更多」失败后的重试（同上）
    RetryCollMore,
    /// 动态「加载更多」失败后的重试（同上）
    RetryDynMore,
    /// 空间信息加载完成
    SpaceLoaded(Result<UpSpaceModel, String>),
    /// 投稿第一页加载完成（携带该次排序，防过期结果覆盖新排序）
    UpFirstLoaded(u8, Result<UpVideoPage, String>),
    /// 投稿加载更多完成（携带该次排序 + 请求序号；序号用于丢弃过期响应）
    /// 投稿页加载完成。第 4 个参数 `replace` = **翻页替换**（不是追加）：
    /// 分页浏览时应当整体替换列表；"加载更多"模式才追加。
    UpMoreLoaded(u8, u32, bool, Result<UpVideoPage, String>),
    /// 切换投稿排序（0=最新发布 1=最多播放）
    SetSort(u8),
    /// 投稿卡 hover
    SetHover(Option<String>),
    /// 关注 / 取关
    ToggleFollow,
    /// 关注操作完成。携带**发起时算出的目标状态** `target`：
    ///
    /// 旧实现在这里回写 `followed_override = Some(!followed_now.unwrap_or(false))`，
    /// 而 `followed_now` 在**首次点击**时是 `None`（此时真实状态来自
    /// `space.is_followed`）——于是它拿 `false` 兜底，把"已关注 → 取关"错误地
    /// 回写成"已关注"。直接带 `target` 就绕开了这层反推。
    Followed(Result<(), String>, bool),
    /// 退出登录（自己的空间右上角按钮；内嵌在"我的"页时也走这里）
    Logout,
    /// 切换 Tab（0=投稿 1=合集 2=动态）
    SetTab(u8),
    /// 合集列表加载完成
    CollectionsLoaded(Result<Vec<UpCollection>, String>),
    /// 打开某合集（重置并拉其视频首页）
    OpenCollection(UpCollection),
    /// 返回合集列表
    CloseCollection,
    /// 合集内视频第一页完成（携带集合 id，防过期结果）
    CollFirstLoaded(u64, Result<UpVideoPage, String>),
    /// 合集内视频加载更多完成（携带集合 id + 请求序号；序号用于丢弃过期响应）
    CollMoreLoaded(u64, u32, bool, Result<UpVideoPage, String>),
    /// 合集卡 hover
    SetCollHover(Option<String>),
    /// 投稿「加载更多」（滚动触底自动触发，或点底部兜底按钮）
    LoadMoreUp,
    /// 投稿**翻到上一页**（分页浏览）
    UpPrevPage,
    /// 投稿**翻到下一页**（分页浏览：拉新一页并替换）
    UpNextPage,
    /// 合集内视频「加载更多」（滚动触底自动触发，或点底部兜底按钮）
    LoadMoreColl,
    /// 合集内视频**翻到上一页**（分页浏览）
    CollPrevPage,
    /// 合集内视频**翻到下一页**（分页浏览：替换）
    CollNextPage,
    /// 动态「加载更多」（滚动触底自动触发，或点底部兜底按钮）
    LoadMoreDyn,
    /// 动态第一页加载完成
    DynFirstLoaded(Result<(Vec<UpDynamic>, Option<String>, bool), String>),
    /// 动态加载更多完成
    DynMoreLoaded(bool, Result<(Vec<UpDynamic>, Option<String>, bool), String>),
    /// 动态**翻到上一页**（分页浏览：从页缓存取）
    DynPrevPage,
    /// 动态**翻到下一页**（分页浏览：拉新一页并替换）
    DynNextPage,
    // —— 自己空间专属 Tab（历史 / 收藏 / 稍后）——
    /// 历史 / 收藏夹 / 稍后再看三套数据首次加载完成（回填到对应 `Arc<Mutex<..>>`）
    MeLoaded(MeBatch),
    /// 历史「加载更多」完成（游标分页；携带新的下一页游标**三元组**）
    MeHistoryMoreLoaded(bool, Result<(Vec<HistoryItemModel>, Option<HistoryCursor>), String>),
    /// 历史**翻到上一页**（分页浏览）
    MeHistoryPrevPage,
    /// 历史**翻到下一页**（分页浏览：拉下一页并替换）
    MeHistoryNextPage,
    /// 历史「加载更多」（滚动触底自动触发，或点底部兜底按钮）
    LoadMoreMeHistory,
    /// 点收藏夹卡：展开该夹（同夹再点 = 收起，见 `fav_open_id`）
    ToggleFavFolder(u64),
    /// 收藏夹内视频加载完成（携带 media_id，防过期结果覆盖新展开的夹）
    FavVideosLoaded(u64, Result<Vec<FavVideoModel>, String>),
    /// 窗口尺寸变化（列数自适应）
    Resized(f64, f64),
}

/// 「我的」三套私密数据（历史 / 收藏夹 / 稍后再看）的一次性拉取结果。
///
/// 三套各自独立 `Result`：单套失败只写 [`UpWindow::me_error`] 的对应片段，
/// 不阻塞其余两套（与 app.rs `spawn_me_load` 的容错语义一致）。
#[derive(Clone)]
pub struct MeBatch {
    /// 历史（条目 + 下一页游标三元组，见 `api::fav::HistoryCursor`）。
    history: Result<(Vec<HistoryItemModel>, Option<HistoryCursor>), String>,
    folders: Result<Vec<FavFolderModel>, String>,
    toview: Result<Vec<ToViewItemModel>, String>,
}

impl UpWindow {
    /// 空间信息（后台线程）
    fn spawn_space(&self, cx: &ComponentContext<Self>) {
        let mid = self.mid;
        cx.spawn_background(move |_cancel| UpMsg::SpaceLoaded(up_space(mid)));
    }

    /// 投稿第一页（排序切换 / 初始 / 重试；后台线程）
    fn spawn_up_first(&self, cx: &ComponentContext<Self>) {
        let mid = self.mid;
        let order = self.up_sort;
        cx.spawn_background(move |_cancel| {
            UpMsg::UpFirstLoaded(order, up_videos_ordered(mid, 1, order))
        });
    }

    /// 投稿加载更多（下一页；后台线程）
    fn spawn_up_more(&self, cx: &ComponentContext<Self>) {
        let mid = self.mid;
        let order = self.up_sort;
        let page = *self.page.lock().unwrap();
        // 序号随请求一起带走：响应回来时与 `up_more_req` 比对，只认最后一次请求。
        let req = self.up_more_req;
        cx.spawn_background(move |_cancel| {
            UpMsg::UpMoreLoaded(order, req, false, up_videos_ordered(mid, page + 1, order))
        });
    }

    /// 投稿**翻页**（分页浏览）：拉 `self.page` 那一页，回来**替换**列表。
    ///
    /// 与 [`Self::spawn_up_more`] 的区别只有两点：请求的是"当前页"而不是
    /// "下一页"，且响应处理走替换分支（见 `UpMoreLoaded` 里按页码判断）。
    /// 投稿接口是页码分页，所以往回翻也能直接请求，不需要页缓存。
    fn spawn_up_page(&self, cx: &ComponentContext<Self>) {
        let mid = self.mid;
        let order = self.up_sort;
        let page = *self.page.lock().unwrap();
        let req = self.up_more_req;
        cx.spawn_background(move |_cancel| {
            // `replace = true`：翻页浏览，回来整体替换列表（不是追加）。
            UpMsg::UpMoreLoaded(order, req, true, up_videos_ordered(mid, page, order))
        });
    }

    /// 合集列表（首次切到合集 Tab；后台线程）
    fn spawn_collections(&self, cx: &ComponentContext<Self>) {
        let mid = self.mid;
        cx.spawn_background(move |_cancel| UpMsg::CollectionsLoaded(up_collections(mid)));
    }

    /// 合集内视频第一页（打开某合集；后台线程）
    fn spawn_coll_first(&self, cx: &ComponentContext<Self>, coll: UpCollection) {
        let mid = self.mid;
        let id = coll.id;
        cx.spawn_background(move |_cancel| {
            UpMsg::CollFirstLoaded(id, up_collection_videos(mid, &coll, 1))
        });
    }

    /// 合集内视频加载更多（后台线程，**追加**语义）
    fn spawn_coll_more(&self, cx: &ComponentContext<Self>) {
        let Some(coll) = self.coll_open.clone() else {
            return;
        };
        let mid = self.mid;
        let id = coll.id;
        let page = *self.coll_page.lock().unwrap();
        let req = self.coll_more_req;
        cx.spawn_background(move |_cancel| {
            UpMsg::CollMoreLoaded(id, req, false, up_collection_videos(mid, &coll, page + 1))
        });
    }

    /// 合集内视频**翻页**（分页浏览：拉 `coll_page` 那一页，回来**替换**）。
    fn spawn_coll_page(&self, cx: &ComponentContext<Self>) {
        let Some(coll) = self.coll_open.clone() else {
            return;
        };
        let mid = self.mid;
        let id = coll.id;
        let page = *self.coll_page.lock().unwrap();
        let req = self.coll_more_req;
        cx.spawn_background(move |_cancel| {
            UpMsg::CollMoreLoaded(id, req, true, up_collection_videos(mid, &coll, page))
        });
    }

    /// 动态第一页（切到动态 Tab；后台线程）
    fn spawn_dyn_first(&self, cx: &ComponentContext<Self>) {
        let mid = self.mid;
        cx.spawn_background(move |_cancel| UpMsg::DynFirstLoaded(up_dynamics(mid, None)));
    }

    /// 动态加载更多（游标 offset；后台线程，**追加**语义）
    fn spawn_dyn_more(&self, cx: &ComponentContext<Self>) {
        let mid = self.mid;
        let offset = self.dyn_offset.lock().unwrap().clone();
        cx.spawn_background(move |_cancel| UpMsg::DynMoreLoaded(false, up_dynamics(mid, offset)));
    }

    /// 动态**翻页**（分页浏览：从这里往后取一页并**替换**）。
    ///
    /// 动态接口是游标分页（`offset`），所以"翻页"实际是"从当前游标再取一页、
    /// 替换已有列表"，往回翻靠重新拉第一页（见 `DynPrevPage`）。
    fn spawn_dyn_page(&self, cx: &ComponentContext<Self>) {
        let mid = self.mid;
        let offset = self.dyn_offset.lock().unwrap().clone();
        cx.spawn_background(move |_cancel| UpMsg::DynMoreLoaded(true, up_dynamics(mid, offset)));
    }

    /// 历史 / 收藏夹 / 稍后再看三套数据（自己空间专属 Tab；后台线程）。
    ///
    /// 调用方式照抄 app.rs 的 `spawn_me_load`：`api::fav::history_list` /
    /// `fav_folders` / `toview_list` 三套各自独立拉取，单套失败不阻塞其余；差别只在
    /// 结果不写 app.rs 的共享槽，而是打包进 [`MeBatch`] 由 [`UpMsg::MeLoaded`] 回填
    /// 到本组件的字段（本组件自给自足）。
    fn spawn_me_load(&self, cx: &ComponentContext<Self>) {
        let space_mid = self.mid;
        cx.spawn_background(move |_cancel| {
            let history = history_list(None);
            // 收藏夹：mid 取登录用户（nav 缓存未命中时退回本空间 mid —— 只有
            // `is_self` 才会走到这里，两者等价），不使用 app.rs 的 me_* 槽。
            let folders = (|| -> Result<Vec<FavFolderModel>, String> {
                let mid = my_mid_cached().unwrap_or(space_mid);
                if mid == 0 {
                    return Err("未获取到登录用户信息".to_string());
                }
                fav_folders(mid)
            })();
            let toview = toview_list();
            UpMsg::MeLoaded(MeBatch {
                history,
                folders,
                toview,
            })
        });
    }

    /// 历史「加载更多」（游标分页下一页；后台线程，**追加**语义）
    fn spawn_me_history_more(&self, cx: &ComponentContext<Self>) {
        // `HistoryCursor` 含 `String` → 不是 `Copy`，锁外要先克隆一份再进闭包
        // （后台闭包要 `'static`，不能借用锁里的值）。
        let cursor = self.me_history_cursor.lock().unwrap().clone();
        cx.spawn_background(move |_cancel| UpMsg::MeHistoryMoreLoaded(false, history_list(cursor)));
    }

    /// 历史**翻页**（分页浏览：**替换**语义，不是追加）。
    ///
    /// 与 [`Self::spawn_me_history_more`] 的唯一区别是 `replace = true`，
    /// 响应侧据此把列表整体换掉而不是往里加。
    fn spawn_me_history_page(&self, cx: &ComponentContext<Self>) {
        let cursor = self.me_history_cursor.lock().unwrap().clone();
        cx.spawn_background(move |_cancel| UpMsg::MeHistoryMoreLoaded(true, history_list(cursor)));
    }

    /// 收藏夹内视频（展开某夹；后台线程）
    fn spawn_fav_videos(&self, cx: &ComponentContext<Self>, media_id: u64) {
        cx.spawn_background(move |_cancel| {
            UpMsg::FavVideosLoaded(media_id, fav_folder_videos(media_id))
        });
    }
}

/// UP 空间组件的入参。
///
/// **手动实现 `PartialEq`**（只比 `mid` 与 `embedded`）：`host_width_slot` 是
/// `Arc<AtomicU64>`，而 `AtomicU64` 没有 `PartialEq`，`#[derive]` 会直接编不过。
/// 而且**它本来就不该参与比较** —— 槽的内容每帧都变，拿它做相等判定会让
/// reactor 认为 input 一直在变。宽度真正的传递通路是"宿主每帧写、组件每帧读"，
/// 与 input 无关。
#[derive(Clone, Debug)]
pub struct UpInput {
    pub mid: u64,
    /// `true` = 内嵌渲染（"我的"页面），跳过窗口装饰。见 [`UpWindow::embedded`]。
    pub embedded: bool,
    /// 内嵌模式下的**宿主宽度共享槽**（宿主每帧写、组件每帧读）。
    ///
    /// 只有内嵌模式需要：独立窗口自己订阅 `on_window_size`，而内嵌时组件不能
    /// 再订阅一次（reactor 对同一窗口只允许一个观察者，再注册直接终止进程）。
    /// 为什么不放在 `UpInput` 里直接给数值：input 是**一次性**的，而宽度每帧
    /// 都变 —— 必须是一条逐帧的通路。详见 [`UpWindow::host_width_slot`]。
    pub host_width_slot: Option<Arc<AtomicU64>>,
}

impl PartialEq for UpInput {
    fn eq(&self, other: &Self) -> bool {
        self.mid == other.mid && self.embedded == other.embedded
    }
}

impl From<u64> for UpInput {
    fn from(mid: u64) -> Self {
        Self {
            mid,
            embedded: false,
            host_width_slot: None,
        }
    }
}

impl Component for UpWindow {
    type Input = UpInput;
    type Message = UpMsg;

    fn create(input: &UpInput, cx: &ComponentContext<Self>) -> Self {
        // 外观变更广播：设置页改完，靠这条消息把独立空间窗口叫醒重绘。
        // 内嵌在"我的"页时由主窗口统一重绘，多订阅一份没有副作用。
        //
        // 存活判据用 `is_alive()`，**不能**用 `send()` 的返回值：`false` 还有
        // 第三种原因"队列瞬时占满"（容量 4096），那时窗口还活着，据此把订阅
        // 判死会让它此后再也不响应外观变更。详见
        // `prefs::appearance::subscribe_checked` 的注释。
        let appearance_tx = cx.sender();
        // ⚠️ 迁移：新版 `LocalSender` 没有 `is_alive()`（无法区分"接收方没了"与
// "队列瞬时占满"），按发送结果判定存活。
        subscribe_checked(move || appearance_tx.send(UpMsg::AppearanceChanged));
        // 自己看自己（"我的"页内嵌复用 / 打开自己的空间）→ 追加 历史/收藏/稍后
        // 三个 Tab，并由本组件自己拉这三套数据。
        let is_self = my_mid_cached() == Some(input.mid);
        let win = Self {
            mid: input.mid,
            embedded: input.embedded,
            self_space: is_self,
            space: Arc::new(Mutex::new(None)),
            space_error: Arc::new(Mutex::new(None)),
            error: Arc::new(Mutex::new(None)),
            videos: Arc::new(Mutex::new(Vec::new())),
            page: Arc::new(Mutex::new(1)),
            total: Arc::new(Mutex::new(0)),
            is_end: Arc::new(AtomicBool::new(false)),
            up_loading: true,
            up_more_req: 0,
            up_more_error: None,
            up_sort: 0,
            hover: None,
            up_video_handlers: Arc::new(Mutex::new(HashMap::new())),
            follow_loading: false,
            followed_override: None,
            collections: Arc::new(Mutex::new(None)),
            coll_loaded: Arc::new(AtomicBool::new(false)),
            coll_loading: false,
            coll_more_req: 0,
            coll_error: None,
            coll_more_error: None,
            coll_open: None,
            coll_videos: Arc::new(Mutex::new(Vec::new())),
            coll_page: Arc::new(Mutex::new(1)),
            coll_total: Arc::new(Mutex::new(0)),
            coll_end: Arc::new(AtomicBool::new(false)),
            coll_hover: None,
            up_coll_handlers: Arc::new(Mutex::new(HashMap::new())),
            dyn_items: Arc::new(Mutex::new(Vec::new())),
            dyn_offset: Arc::new(Mutex::new(None)),
            dyn_has_more: Arc::new(AtomicBool::new(false)),
            dyn_loaded: Arc::new(AtomicBool::new(false)),
            dyn_page: Arc::new(AtomicU32::new(1)),
            dyn_loading: false,
            dyn_error: None,
            dyn_more_error: None,
            dyn_card_handlers: Arc::new(Mutex::new(HashMap::new())),
            me_history: Arc::new(Mutex::new(Vec::new())),
            me_history_page: Arc::new(AtomicU32::new(1)),
            me_history_cursor: Arc::new(Mutex::new(None)),
            me_folders: Arc::new(Mutex::new(Vec::new())),
            me_toview: Arc::new(Mutex::new(Vec::new())),
            me_error: Arc::new(Mutex::new(None)),
            me_loading: is_self,
            me_loaded: false,
            fav_open_id: 0,
            fav_videos: Arc::new(Mutex::new(Vec::new())),
            fav_loading: false,
            // 内嵌（"我的"页）且是自己 → 默认落在「历史」（用户参考图：打开就是历史）；
            // 独立窗口保持默认「投稿」（0）。
            tab: if is_self && input.embedded {
                TAB_HISTORY
            } else {
                0
            },
            // 独立窗口固定 1120×720（与 window_visuals 一致）；resize 事件到达后更新
            window_size: (1120.0, 720.0),
            // 内嵌模式下宿主持有同一个槽、每帧写入宽度；独立窗口用不到（自己订阅）。
            host_width_slot: input.host_width_slot.clone(),
            viewer: ElementRef::new(),
            scroll_armed: Rc::new(Cell::new((false, f64::NAN))),
        };
        // 初始加载（原 up_space_view 的 load_req / 投稿首页两个 effect 等价物）
        win.spawn_space(cx);
        win.spawn_up_first(cx);
        // 私密三套数据：只有自己空间有这三个 Tab（别人的空间不显示、也不必拉）
        if is_self {
            win.spawn_me_load(cx);
        }
        win
    }

    fn update(&mut self, m: UpMsg, cx: &ComponentContext<Self>) {
        match m {
            UpMsg::AppearanceChanged => {}
            // 空间信息
            UpMsg::SpaceLoaded(Ok(s)) => {
                *self.space.lock().unwrap() = Some(s);
                *self.space_error.lock().unwrap() = None;
            }
            // 空间信息失败只写自己的槽：投稿那边成功/失败与本请求无关，不能互相擦除
            // （否则「空间失败 + 投稿成功」时头部永远停在加载中，见 `space_error`）。
            UpMsg::SpaceLoaded(Err(e)) => *self.space_error.lock().unwrap() = Some(e),
            // 投稿第一页
            UpMsg::UpFirstLoaded(order, Ok(p)) => {
                if order != self.up_sort {
                    return; // 已切排序：丢弃过期结果
                }
                let first_len = p.items.len();
                {
                    // 首屏同样过一遍上限：接口只要给得多（例如某些 UP 的"全部投稿"
                    // 一次性返回），这里就该当场截住，而不是等翻页才管。
                    let mut list = self.videos.lock().unwrap();
                    *list = p.items;
                    cap_truncate(&mut list, UP_VIDEO_CAP);
                }
                *self.total.lock().unwrap() = p.total;
                *self.page.lock().unwrap() = 1;
                let done = first_len == 0
                    || first_len < 30
                    || self.videos.lock().unwrap().len() >= UP_VIDEO_CAP;
                self.is_end.store(done, Ordering::Relaxed);
                *self.error.lock().unwrap() = None;
                self.up_more_error = None;
                self.up_loading = false;
            }
            UpMsg::UpFirstLoaded(_, Err(e)) => {
                *self.error.lock().unwrap() = Some(e);
                self.up_loading = false;
            }
            // 投稿加载更多（追加）
            UpMsg::UpMoreLoaded(order, req, replace, Ok(p)) => {
                if order != self.up_sort || req != self.up_more_req {
                    return; // 已切排序 / 过期响应（序号已被后续请求或重置动作推进）
                }
                let got = p.items.len();
                let mut list = self.videos.lock().unwrap();
                if replace {
                    // **分页浏览：整体替换**（不累加）。
                    //
                    // 分页语义就是"这一页的内容"，用户点「下一页」应当看到新的一页
                    // 而不是越堆越长。页内仍要去重：同一页里可能出现重复 bvid
                    //（UP 主连发、接口重排），而卡片 key 用 bvid，重复 key 会让
                    // reactor 直接 `exit_ui_thread()` 退出整个应用。
                    let mut seen: HashSet<String> = HashSet::new();
                    *list = p
                        .items
                        .into_iter()
                        .filter(|v| seen.insert(v.bvid.clone()))
                        .collect();
                    if p.total > 0 {
                        *self.total.lock().unwrap() = p.total;
                    }
                    drop(list);
                    self.up_loading = false;
                    self.up_more_error = None;
                    return;
                }
                // 追加前按 bvid 去重（照抄 `DynMoreLoaded` 的写法）：`x/space/wbi/arc/search`
                // 按页偏移分页，UP 主在浏览期间发新投稿会让下一页与已加载页重叠；而卡片
                // keyed key 用 bvid，运行期重复 key 会让 reactor 直接 `exit_ui_thread()`
                // 退出整个应用（不是只关这个窗口）。
                // 索引用 `HashSet<&str>` **借用**已加载列表：零 String 克隆。旧实现每翻一页
                // 都把已加载的**全部** bvid 克隆一份建索引——`UP_VIDEO_CAP = 2000`
                // 时每页 2000 次分配，滚到底 67 页累计约 13 万次（且随页数增长，
                // 总量是 O(n²) 级别的字符串拷贝）。
                //
                // 借用不能跨 `extend`（元素要搬进列表，借用与可变借用冲突），
                // 所以先把**本页**的新条目挑进一个页级小 Vec（几十条），借用随之
                // 结束，再 extend。页内自重复的判定与旧实现一致（`known` 只在建表时
                // 取一次快照）。
                {
                    let known: HashSet<&str> = list.iter().map(|v| v.bvid.as_str()).collect();
                    let fresh: Vec<_> = p
                        .items
                        .into_iter()
                        .filter(|v| !known.contains(v.bvid.as_str()))
                        .collect();
                    list.extend(fresh);
                }
                // 到上限就截尾（**不动已加载的前缀**，见 UP_VIDEO_CAP）
                cap_truncate(&mut list, UP_VIDEO_CAP);
                let mut page = self.page.lock().unwrap();
                *page += 1;
                if p.total > 0 {
                    *self.total.lock().unwrap() = p.total;
                }
                let total = *self.total.lock().unwrap();
                let done = got == 0
                    || (total > 0 && list.len() as u64 >= total)
                    || list.len() >= UP_VIDEO_CAP;
                self.is_end.store(done, Ordering::Relaxed);
                self.up_more_error = None;
                self.up_loading = false;
            }
            // 翻页失败只记翻页槽：写主 `error` 会让渲染把整份已加载列表替换成错误框
            // （旧行为 = 用户浏览进度被吞），主 `error` 现在只留给首屏失败。
            UpMsg::UpMoreLoaded(_, req, _, Err(e)) => {
                if req != self.up_more_req {
                    return; // 过期请求的失败同样不该污染当前状态
                }
                self.up_more_error = Some(e);
                self.up_loading = false;
            }
            // 切换排序：重置投稿列表并拉首页（原 sort_chip 点击 + 首页 effect）
            UpMsg::SetSort(idx) => {
                if self.up_sort == idx {
                    return;
                }
                *self.videos.lock().unwrap() = Vec::new();
                *self.page.lock().unwrap() = 1;
                *self.total.lock().unwrap() = 0;
                self.is_end.store(false, Ordering::Relaxed);
                self.up_sort = idx;
                self.up_loading = true;
                self.up_more_error = None;
                self.up_more_req += 1; // 列表已重置：在飞的翻页响应立即失效
                self.spawn_up_first(cx);
            }
            UpMsg::SetHover(h) => self.hover = h,
            UpMsg::SetCollHover(h) => self.coll_hover = h,
            // 退出登录：清 cookie / access_token / my_mid 缓存。主窗口 Root 的周期
            // tick 会重渲染并读到未登录态 → "我的"页面自动回到登录引导（登录按钮）。
            UpMsg::Logout => {
                // 本组件随即不再"看自己"：历史/收藏/稍后三个 Tab 会消失，落回投稿
                // （否则独立窗口会停在索引 4/5/6 上，内容区空白）。
                self.tab = 0;
                // 私密数据必须一并作废：`me_loaded` 若仍为 true，重新登录后 `SetTab`
                // 的兜底（`!me_loaded && !me_loading`）不会重拉，界面会直接显示上一
                // 会话（多账号下就是别人的）历史 / 收藏 / 稍后再看。
                *self.me_history.lock().unwrap() = Vec::new();
                *self.me_history_cursor.lock().unwrap() = None;
                *self.me_folders.lock().unwrap() = Vec::new();
                *self.me_toview.lock().unwrap() = Vec::new();
                *self.me_error.lock().unwrap() = None;
                self.me_loaded = false;
                // 收藏夹展开态同样属于上一会话（展开的视频列表要清，否则重新登录
                // 后展开态还在、内容却是旧账号的）。
                self.fav_open_id = 0;
                *self.fav_videos.lock().unwrap() = Vec::new();
                self.fav_loading = false;
                // 投稿 / 合集 / 动态是公开数据，不随账号变化，保留。
                match logout() {
                    Ok(()) => diag("[up] 已退出登录"),
                    Err(e) => diag(format!("[up] 退出登录失败: {e}")),
                }
                // buvid 补种走网络 → 后台线程（见 `spawn_buvid_reseed`）：
                // 本分支跑在 UI 线程上，同步补种会冻结整个窗口一整个 RTT。
                spawn_buvid_reseed();
            }
            // 关注 / 取关（原 follow_req + follow_mutation 两个 effect 合并）
            UpMsg::ToggleFollow => {
                let Some(s) = self.space.lock().unwrap().clone() else {
                    return;
                };
                // `target` 就是这次操作**想要**的最终状态，直接带进 `Followed`，
                // 成功即回写——不再从 `followed_override` 反推（反推在
                // `followed_override == None` 的首次点击上会算错，见 `Followed` 注释）。
                let target = !self.followed_override.unwrap_or(s.is_followed);
                self.follow_loading = true;
                let mid = self.mid;
                cx.spawn_background(move |_cancel| {
                    UpMsg::Followed(follow_up(mid, target), target)
                });
            }
            UpMsg::Followed(res, target) => {
                self.follow_loading = false;
                if res.is_ok() {
                    self.followed_override = Some(target);
                }
            }
            // 切换 Tab
            UpMsg::SetTab(idx) => {
                self.tab = idx;
                // 合集列表：首次切到合集 Tab 时拉取
                if idx == 1 && !self.coll_loaded.load(Ordering::Relaxed) && !self.coll_loading {
                    self.coll_loading = true;
                    self.spawn_collections(cx);
                }
                // 动态：切到动态 Tab 拉第一页
                if idx == 2 && !self.dyn_loaded.load(Ordering::Relaxed) && !self.dyn_loading {
                    self.dyn_loading = true;
                    self.spawn_dyn_first(cx);
                }
                // 历史 / 收藏 / 稍后：create 时 is_self 已预拉；这里兜底（例如
                // create 时 nav 缓存尚未就绪，切到这些 Tab 才补拉一次）。
                if idx >= TAB_HISTORY && !self.me_loaded && !self.me_loading {
                    self.me_loading = true;
                    self.spawn_me_load(cx);
                }
            }
            // 历史 / 收藏夹 / 稍后再看：三套结果一次回填（单套失败只记错误）
            UpMsg::MeLoaded(b) => {
                self.me_loading = false;
                self.me_loaded = true;
                let mut errs: Vec<String> = Vec::new();
                match b.history {
                    Ok((list, next)) => {
                        let mut list = list;
                        cap_truncate(&mut list, ME_HISTORY_CAP);
                        let capped = list.len() >= ME_HISTORY_CAP;
                        *self.me_history.lock().unwrap() = list;
                        // 首屏就撞上限：游标直接置 None（视同到底），别让触底再拉
                        *self.me_history_cursor.lock().unwrap() = if capped { None } else { next };
                    }
                    Err(e) => errs.push(format!("历史: {e}")),
                }
                match b.folders {
                    Ok(list) => *self.me_folders.lock().unwrap() = list,
                    Err(e) => errs.push(format!("收藏: {e}")),
                }
                match b.toview {
                    Ok(list) => *self.me_toview.lock().unwrap() = list,
                    Err(e) => errs.push(format!("稍后再看: {e}")),
                }
                *self.me_error.lock().unwrap() = if errs.is_empty() {
                    None
                } else {
                    Some(errs.join("；"))
                };
            }
            // 历史「加载更多」：游标追加（不重置已有列表）
            UpMsg::LoadMoreMeHistory => {
                // ⚠️ 打点：这个分支有**三道早退**，而症状（点「加载更多」没反应）
                // 对应哪一道从界面上完全看不出来 —— 按钮照常显示、不转圈、不报错。
                // 所以把每一道退出的原因都记下来，否则只能靠读代码猜。
                let cur_len = self.me_history.lock().unwrap().len();
                let cursor = self.me_history_cursor.lock().unwrap().clone();
                diag(format!(
                    "[me-history] 请求加载更多：已有 {cur_len} 条 游标={cursor:?} \
                     上限={ME_HISTORY_CAP} loading={}",
                    self.me_loading
                ));
                // 上限守卫放在最前面：连请求都省掉（见 ME_HISTORY_CAP）。
                // 游标置 None = "已到底"，底部提示随之变"已加载上限"。
                if cur_len >= ME_HISTORY_CAP {
                    *self.me_history_cursor.lock().unwrap() = None;
                    diag("[me-history] 早退：已达内存上限");
                    return;
                }
                let has_more = cursor.is_some();
                if !has_more {
                    diag("[me-history] 早退：游标为空（已到底）");
                    return;
                }
                if self.me_loading {
                    diag("[me-history] 早退：上一次请求还没回来");
                    return;
                }
                self.me_loading = true;
                diag(format!("[me-history] 已发出请求，游标={cursor:?}"));
                self.spawn_me_history_more(cx);
            }
            // —— 历史分页浏览（替换而非追加）——
            UpMsg::MeHistoryNextPage => {
                let cursor = self.me_history_cursor.lock().unwrap().clone();
                if cursor.is_none() || self.me_loading {
                    return;
                }
                self.me_history_page.fetch_add(1, Ordering::Relaxed);
                self.me_loading = true;
                diag("[me-history] 翻到下一页（替换模式）");
                self.spawn_me_history_page(cx);
            }
            UpMsg::MeHistoryPrevPage => {
                // 游标分页**无法倒着走**（服务端只给 next 游标），所以往回翻
                // 只能重拉第一页并把页码归位 —— 这是游标接口的硬限制，
                // 已在 `api::fav::history_list` 的文档里记过。
                let cur = self.me_history_page.load(Ordering::Relaxed);
                if cur <= 1 || self.me_loading {
                    return;
                }
                self.me_history_page.store(1, Ordering::Relaxed);
                self.me_loading = true;
                diag("[me-history] 回翻（游标分页无反向游标 → 重拉第一页）");
                // 重拉首页：游标清空 + 替换模式。
                *self.me_history_cursor.lock().unwrap() = None;
                self.spawn_me_history_page(cx);
            }
            UpMsg::MeHistoryMoreLoaded(replace, Ok((list, next))) => {
                let list_len = list.len();
                // 返回 (实际新增条数, 是否撞上限)
                let (added, capped) = {
                    let mut hist = self.me_history.lock().unwrap();
                    if replace {
                        // **分页浏览：整体替换**（用户点「下一页」时看到的是新一页，
                        // 不是越堆越长的列表）。页内仍去重：同一页可能出现重复
                        // bvid（B 站历史按分 P 记录），重复 key 会让 reactor
                        // 直接 `exit_ui_thread()` 退出整个应用。
                        let mut seen: HashSet<String> = HashSet::new();
                        *hist = list
                            .into_iter()
                            .filter(|h| seen.insert(h.bvid.clone()))
                            .collect();
                        let n = hist.len();
                        (n, n >= ME_HISTORY_CAP)
                    } else {
                        // 追加：按 bvid 去重（照抄 `DynMoreLoaded`）：游标分页在
                        //"浏览期间又看了视频"时会与已加载页重叠。
                        let before = hist.len();
                        {
                            let known: HashSet<&str> =
                                hist.iter().map(|h| h.bvid.as_str()).collect();
                            let fresh: Vec<_> = list
                                .into_iter()
                                .filter(|h| !known.contains(h.bvid.as_str()))
                                .collect();
                            hist.extend(fresh);
                        }
                        cap_truncate(&mut hist, ME_HISTORY_CAP);
                        (hist.len() - before, hist.len() >= ME_HISTORY_CAP)
                    }
                };
                // 游标是否延续由服务层按"原始页满页"裁决（list 可能因 archive
                // 过滤为空，但满页时仍有下一页）——不能按 list.is_empty() 判到底。
                // 唯一例外是撞到内存上限：此时**必须**把游标置 None（视同到底），
                // 否则下一次触底又会照游标再拉一页（见 ME_HISTORY_CAP）。
                *self.me_history_cursor.lock().unwrap() = if capped { None } else { next };
                self.me_loading = false;
                // **added == 0 必须显式打点**：它是"游标没推进、服务端把同一页又发
                // 一遍"的唯一信号，而这在界面上完全看不出来（请求成功、无报错、
                // 按钮照常可点）。修好游标之前，每次点按钮都会看到 added=0。
                diag(format!(
                    "[me-history] 追加完成：本页 {list_len} 条，实际新增 {added} 条，\
                     加载后共 {} 条，新游标={:?} 撞上限={capped}",
                    self.me_history.lock().unwrap().len(),
                    self.me_history_cursor.lock().unwrap(),
                ));
            }
            UpMsg::MeHistoryMoreLoaded(_, Err(e)) => {
                self.me_loading = false;
                diag(format!("[me-history] 加载失败：{e}"));
                *self.me_error.lock().unwrap() = Some(format!("历史: {e}"));
            }
            // 收藏夹展开 / 收起（同 app.rs：同夹再点 = 收起，异夹 = 切换并拉取）
            UpMsg::ToggleFavFolder(id) => {
                if self.fav_open_id == id {
                    self.fav_open_id = 0;
                    *self.fav_videos.lock().unwrap() = Vec::new();
                    self.fav_loading = false;
                } else {
                    self.fav_open_id = id;
                    *self.fav_videos.lock().unwrap() = Vec::new();
                    self.fav_loading = true;
                    self.spawn_fav_videos(cx, id);
                }
            }
            UpMsg::FavVideosLoaded(id, Ok(list)) => {
                if self.fav_open_id != id {
                    return; // 已收起 / 已切到别的夹：丢弃过期结果
                }
                *self.fav_videos.lock().unwrap() = list;
                self.fav_loading = false;
            }
            UpMsg::FavVideosLoaded(id, Err(e)) => {
                if self.fav_open_id != id {
                    return;
                }
                self.fav_loading = false;
                *self.me_error.lock().unwrap() = Some(format!("收藏夹: {e}"));
            }
            // 合集列表
            UpMsg::CollectionsLoaded(Ok(list)) => {
                *self.collections.lock().unwrap() = Some(list);
                self.coll_loaded.store(true, Ordering::Relaxed);
                self.coll_error = None;
                self.coll_loading = false;
            }
            UpMsg::CollectionsLoaded(Err(e)) => {
                self.coll_error = Some(e);
                self.coll_loading = false;
            }
            // 打开合集：重置并拉其视频首页
            UpMsg::OpenCollection(c) => {
                *self.coll_videos.lock().unwrap() = Vec::new();
                *self.coll_page.lock().unwrap() = 1;
                *self.coll_total.lock().unwrap() = 0;
                self.coll_end.store(false, Ordering::Relaxed);
                self.coll_loading = true;
                // 新一次加载开始：清掉上一轮的错误（可能来自列表页），否则重试期间
                // 错误框还占着内容区，看不到"正在加载"。
                self.coll_error = None;
                self.coll_more_error = None;
                self.coll_more_req += 1; // 换合集：上一个合集的在飞翻页响应立即失效
                self.coll_open = Some(c.clone());
                self.spawn_coll_first(cx, c);
            }
            UpMsg::CloseCollection => {
                self.coll_open = None;
                // 离开合集页即丢弃该页的两种错误：回到列表页后它们已无对应视觉
                // 位置，留着只会在下次进合集时先闪一下旧错误。
                self.coll_more_error = None;
                self.coll_error = None;
            }
            // 合集内视频第一页
            UpMsg::CollFirstLoaded(id, Ok(p)) => {
                if self.coll_open.as_ref().map(|c| c.id) != Some(id) {
                    return;
                }
                let first_len = p.items.len();
                {
                    let mut list = self.coll_videos.lock().unwrap();
                    *list = p.items;
                    cap_truncate(&mut list, UP_VIDEO_CAP);
                }
                *self.coll_total.lock().unwrap() = p.total;
                *self.coll_page.lock().unwrap() = 1;
                let done = first_len == 0
                    || first_len < 30
                    || self.coll_videos.lock().unwrap().len() >= UP_VIDEO_CAP;
                self.coll_end.store(done, Ordering::Relaxed);
                self.coll_error = None;
                self.coll_loading = false;
            }
            UpMsg::CollFirstLoaded(_, Err(e)) => {
                self.coll_error = Some(e);
                self.coll_loading = false;
            }
            // 合集内视频加载更多 / 翻页
            UpMsg::CollMoreLoaded(id, req, replace, Ok(p)) => {
                if self.coll_open.as_ref().map(|c| c.id) != Some(id) || req != self.coll_more_req {
                    return; // 已换合集 / 已退回列表 / 过期响应
                }
                let got = p.items.len();
                let mut list = self.coll_videos.lock().unwrap();
                if replace {
                    // **分页浏览：整体替换**（同投稿 Tab 的 `replace` 分支）。
                    let mut seen: HashSet<String> = HashSet::new();
                    *list = p
                        .items
                        .into_iter()
                        .filter(|v| seen.insert(v.bvid.clone()))
                        .collect();
                    if p.total > 0 {
                        *self.coll_total.lock().unwrap() = p.total;
                    }
                    let total = *self.coll_total.lock().unwrap();
                    let done = got == 0 || (total > 0 && list.len() as u64 >= total);
                    self.coll_end.store(done, Ordering::Relaxed);
                    self.coll_more_error = None;
                    self.coll_loading = false;
                    return;
                }
                // 同投稿 Tab：按 bvid 去重，避免重复 bvid 触发运行期重复 key 崩溃。
                // 索引借用已加载列表（零 String 克隆，理由同投稿 Tab 的翻页处）。
                {
                    let known: HashSet<&str> = list.iter().map(|v| v.bvid.as_str()).collect();
                    let fresh: Vec<_> = p
                        .items
                        .into_iter()
                        .filter(|v| !known.contains(v.bvid.as_str()))
                        .collect();
                    list.extend(fresh);
                }
                cap_truncate(&mut list, UP_VIDEO_CAP);
                let mut page = self.coll_page.lock().unwrap();
                *page += 1;
                if p.total > 0 {
                    *self.coll_total.lock().unwrap() = p.total;
                }
                let total = *self.coll_total.lock().unwrap();
                let done = got == 0
                    || (total > 0 && list.len() as u64 >= total)
                    || list.len() >= UP_VIDEO_CAP;
                self.coll_end.store(done, Ordering::Relaxed);
                self.coll_more_error = None;
                self.coll_loading = false;
            }
            UpMsg::CollMoreLoaded(_, req, _, Err(e)) => {
                if req != self.coll_more_req {
                    return;
                }
                self.coll_more_error = Some(e);
                self.coll_loading = false;
            }
            // 动态
            UpMsg::DynFirstLoaded(Ok((items, next, has_more))) => {
                let mut list = items;
                cap_truncate(&mut list, UP_DYNAMIC_CAP);
                let capped = list.len() >= UP_DYNAMIC_CAP;
                *self.dyn_items.lock().unwrap() = list;
                *self.dyn_offset.lock().unwrap() = next;
                // 到上限视同"没有更多"（底部状态行据此停发请求）
                self.dyn_has_more
                    .store(has_more && !capped, Ordering::Relaxed);
                self.dyn_loaded.store(true, Ordering::Relaxed);
                self.dyn_error = None;
                self.dyn_more_error = None;
                self.dyn_loading = false;
            }
            UpMsg::DynFirstLoaded(Err(e)) => {
                self.dyn_error = Some(e);
                self.dyn_loading = false;
            }
            UpMsg::DynMoreLoaded(replace, Ok((items, next, has_more))) => {
                let capped = {
                    let mut list = self.dyn_items.lock().unwrap();
                    if replace {
                        // **分页浏览：整体替换**（同投稿 / 合集）。
                        let mut seen: HashSet<String> = HashSet::new();
                        *list = items
                            .into_iter()
                            .filter(|d| seen.insert(d.id.clone()))
                            .collect();
                        list.len() >= UP_DYNAMIC_CAP
                    } else {
                        // 索引借用已加载列表（零 String 克隆，理由同投稿 Tab 的翻页处）
                        {
                            let known: HashSet<&str> =
                                list.iter().map(|d| d.id.as_str()).collect();
                            let fresh: Vec<_> = items
                                .into_iter()
                                .filter(|d| !known.contains(d.id.as_str()))
                                .collect();
                            list.extend(fresh);
                        }
                        cap_truncate(&mut list, UP_DYNAMIC_CAP);
                        list.len() >= UP_DYNAMIC_CAP
                    }
                };
                *self.dyn_offset.lock().unwrap() = next;
                self.dyn_has_more
                    .store(has_more && !capped, Ordering::Relaxed);
                self.dyn_more_error = None;
                self.dyn_loading = false;
            }
            UpMsg::DynMoreLoaded(_, Err(e)) => {
                self.dyn_more_error = Some(e);
                self.dyn_loading = false;
            }
            // 加载更多（滚动触底自动触发 + 底部「加载更多」按钮两条入口共用）
            //
            // 翻页失败后这里直接挡住：滚动观察在 `loading` 变化后会重挂并立即按当前
            // 偏移再判一次，不挡就会被自动重放成无限重试（接口可能正被风控时更糟）。
            // 失败态下只有用户点错误提示里的「重试」才再发请求（走 `Retry*More`）。
            UpMsg::LoadMoreUp => {
                if self.up_loading
                    || self.is_end.load(Ordering::Relaxed)
                    || self.up_more_error.is_some()
                {
                    return;
                }
                // 已达内存上限：视同到底并停发请求（见 UP_VIDEO_CAP）。放在发请求
                // 之前——闸门只判 is_end，而上限并不改变接口的 is_end。
                if self.videos.lock().unwrap().len() >= UP_VIDEO_CAP {
                    self.is_end.store(true, Ordering::Relaxed);
                    return;
                }
                self.up_loading = true;
                self.up_more_req += 1; // 新请求接管：此前在飞的响应就此过期
                self.spawn_up_more(cx);
            }
            // —— 投稿分页浏览（替换而非追加）——
            UpMsg::UpPrevPage => {
                let cur = *self.page.lock().unwrap();
                if cur <= 1 || self.up_loading {
                    return;
                }
                // 投稿接口是**页码分页**（page=1/2/3…），所以往回翻可以直接请求
                // 上一页，不需要页缓存 —— 这比历史的游标分页好办。
                *self.page.lock().unwrap() = cur - 1;
                self.up_more_error = None;
                self.up_loading = true;
                self.up_more_req += 1;
                self.spawn_up_page(cx);
            }
            UpMsg::UpNextPage => {
                if self.up_loading || self.is_end.load(Ordering::Relaxed) {
                    return;
                }
                let cur = *self.page.lock().unwrap();
                *self.page.lock().unwrap() = cur + 1;
                self.up_more_error = None;
                self.up_loading = true;
                self.up_more_req += 1;
                self.spawn_up_page(cx);
            }
            UpMsg::LoadMoreColl => {
                if self.coll_loading
                    || self.coll_end.load(Ordering::Relaxed)
                    || self.coll_more_error.is_some()
                {
                    return;
                }
                if self.coll_videos.lock().unwrap().len() >= UP_VIDEO_CAP {
                    self.coll_end.store(true, Ordering::Relaxed);
                    return;
                }
                self.coll_loading = true;
                self.coll_more_req += 1;
                self.spawn_coll_more(cx);
            }
            // —— 合集内视频分页浏览（替换而非追加）——
            UpMsg::CollPrevPage => {
                let cur = *self.coll_page.lock().unwrap();
                if cur <= 1 || self.coll_loading {
                    return;
                }
                *self.coll_page.lock().unwrap() = cur - 1;
                self.coll_more_error = None;
                self.coll_loading = true;
                self.coll_more_req += 1;
                self.spawn_coll_page(cx);
            }
            UpMsg::CollNextPage => {
                if self.coll_loading || self.coll_end.load(Ordering::Relaxed) {
                    return;
                }
                let cur = *self.coll_page.lock().unwrap();
                *self.coll_page.lock().unwrap() = cur + 1;
                self.coll_more_error = None;
                self.coll_loading = true;
                self.coll_more_req += 1;
                self.spawn_coll_page(cx);
            }
            UpMsg::LoadMoreDyn => {
                if self.dyn_loading || self.dyn_more_error.is_some() {
                    return;
                }
                if !self.dyn_has_more.load(Ordering::Relaxed) {
                    return;
                }
                if self.dyn_items.lock().unwrap().len() >= UP_DYNAMIC_CAP {
                    self.dyn_has_more.store(false, Ordering::Relaxed);
                    return;
                }
                self.dyn_loading = true;
                self.spawn_dyn_more(cx);
            }
            // —— 动态分页浏览（替换而非追加）——
            UpMsg::DynPrevPage => {
                // 往回翻：游标分页无法倒着走，只能靠页缓存。
                let cur = self.dyn_page.load(Ordering::Relaxed);
                if cur <= 1 || self.dyn_loading {
                    return;
                }
                self.dyn_page.store(cur - 1, Ordering::Relaxed);
                // 没有页缓存（本版暂不缓存动态页）：直接重新拉第一页，
                // 并把页码归位，避免"页码变了但内容没变"的自相矛盾。
                diag("[dyn] 回翻上一页（动态无页缓存 → 重拉首页）");
                self.dyn_page.store(1, Ordering::Relaxed);
                self.dyn_more_error = None;
                self.dyn_loading = true;
                self.spawn_dyn_first(cx);
            }
            UpMsg::DynNextPage => {
                if self.dyn_loading || !self.dyn_has_more.load(Ordering::Relaxed) {
                    return;
                }
                self.dyn_page.fetch_add(1, Ordering::Relaxed);
                self.dyn_more_error = None;
                self.dyn_loading = true;
                // 分页浏览：拉下一页并**替换**（不是追加）。
                self.spawn_dyn_page(cx);
            }
            // 重试：空间信息 + 投稿首页（当前排序）；停在历史/收藏/稍后 Tab 上时
            // 一并重拉这三套数据（这三个 Tab 的底部错误提示走的就是这条兜底）。
            UpMsg::Retry => {
                self.up_loading = true;
                // 首页即将重拉（列表会被整体替换）：在飞的翻页响应与翻页错误一并失效。
                self.up_more_error = None;
                self.up_more_req += 1;
                self.spawn_space(cx);
                self.spawn_up_first(cx);
                if self.tab >= TAB_HISTORY && !self.me_loading {
                    self.me_loading = true;
                    self.spawn_me_load(cx);
                }
            }
            // 投稿翻页重试：`page` 在失败分支没有推进，所以 `spawn_up_more` 拉的正是
            // 失败的那一页；已加载列表原样保留（不再像主 `Retry` 那样重拉首页）。
            UpMsg::RetryUpMore => {
                if self.up_loading {
                    return;
                }
                // 上限守卫与自动翻页同源：否则用户点「重试」就成了绕过 cap 的后门，
                // 一步步把列表顶到接口的上千条（见 UP_VIDEO_CAP）。
                if self.videos.lock().unwrap().len() >= UP_VIDEO_CAP {
                    self.is_end.store(true, Ordering::Relaxed);
                    self.up_more_error = None;
                    return;
                }
                self.up_more_error = None;
                self.up_loading = true;
                self.up_more_req += 1;
                self.spawn_up_more(cx);
            }
            // 合集 Tab 首屏类失败的重试（合集列表 / 合集内视频首页）。错误槽先清，
            // 否则重试期间错误框仍占着内容区，看不到"正在加载"。
            UpMsg::RetryCollections => {
                if self.coll_loading {
                    return;
                }
                self.coll_error = None;
                self.coll_loading = true;
                match self.coll_open.clone() {
                    Some(c) => {
                        // 合集内：重拉该合集首页。列表与分页游标一并重置——失败时读到
                        // 的半截数据没有保留价值，从干净状态重来才不会与后续分页错位。
                        *self.coll_videos.lock().unwrap() = Vec::new();
                        *self.coll_page.lock().unwrap() = 1;
                        *self.coll_total.lock().unwrap() = 0;
                        self.coll_end.store(false, Ordering::Relaxed);
                        self.coll_more_error = None;
                        self.coll_more_req += 1;
                        self.spawn_coll_first(cx, c);
                    }
                    None => self.spawn_collections(cx),
                }
            }
            // 合集内翻页重试：`coll_page` 未推进，重拉同一页，已加载视频保留。
            UpMsg::RetryCollMore => {
                if self.coll_loading || self.coll_open.is_none() {
                    return; // 正在飞，或已退回列表页（该页错误随之失效）
                }
                if self.coll_videos.lock().unwrap().len() >= UP_VIDEO_CAP {
                    self.coll_end.store(true, Ordering::Relaxed);
                    self.coll_more_error = None;
                    return;
                }
                self.coll_more_error = None;
                self.coll_loading = true;
                self.coll_more_req += 1;
                self.spawn_coll_more(cx);
            }
            // 动态首屏重试（成功分支会整体替换列表 / 游标 / has_more）
            UpMsg::RetryDynamics => {
                if self.dyn_loading {
                    return;
                }
                self.dyn_error = None;
                self.dyn_loading = true;
                self.spawn_dyn_first(cx);
            }
            // 动态翻页重试：`dyn_offset` 未推进，重拉同一段，已加载动态保留。
            UpMsg::RetryDynMore => {
                if self.dyn_loading {
                    return;
                }
                if self.dyn_items.lock().unwrap().len() >= UP_DYNAMIC_CAP {
                    self.dyn_has_more.store(false, Ordering::Relaxed);
                    self.dyn_more_error = None;
                    return;
                }
                self.dyn_more_error = None;
                self.dyn_loading = true;
                self.spawn_dyn_more(cx);
            }
            UpMsg::Resized(w, h) => self.window_size = (w, h),
        }
    }

    fn view(&self, _input: &UpInput, cx: &mut ViewContext<Self>) -> View {
        up_space_view(self, cx)
    }
}

/// UP 主空间渲染（纯渲染 + 事件入队；状态由 [`UpWindow`] 持有）。
///
/// ⚠️ 迁移：原签名 `up_space_view(cx: &mut RenderCx, mid, extra_tabs, enabled,
/// logout_slot) -> Element`。`RenderCx` / `Element` 已删除，`mid` 由 `win.mid`
/// 取代；内嵌参数（`extra_tabs` / `enabled` / `logout_slot`）随"我的"页内嵌入口
/// 一并移除（见模块头注释）。
pub fn up_space_view(win: &UpWindow, cx: &mut ViewContext<UpWindow>) -> View {
    // 窗口装饰：标题 / 尺寸 / 背景（每个组件 view 每次发布只声明一次）。
    // 内嵌模式（"我的"页面复用本视图）跳过——那些属于宿主窗口，内嵌时改会把
    // 主窗口标题/尺寸改掉。
    let is_self = my_mid_cached() == Some(win.mid);
    let logged_in = is_logged_in();
    if !win.embedded {
        // `self_space`（实例创建时就是自己）也参与标题判定：退出登录后 `is_self`
        // 变 false，但整页显示的仍是"我的空间"的登录引导。
        cx.window_title(if is_self || win.self_space {
            "我的空间"
        } else {
            "UP 主空间"
        });
        cx.window_visuals(get().apply(WindowVisuals::new().client_size(1120.0, 720.0)));
    }
    // 自己空间（含内嵌在"我的"页、以及独立窗口但**曾经**是自己）且**未登录** →
    // 整页退掉，只留登录引导 + "登录"按钮（点击弹登录窗）。这正是用户要的语义：
    // "退出登录之后整个界面就应该变成只有一个登录按钮"。
    // 不这样早退的话，组件里缓存的空间资料（头像/昵称/粉丝数）会继续显示，
    // 只有右上角按钮变了 —— 那就是"退不干净"。
    // 判定用 `embedded || self_space`：独立窗口（embedded=false）打开自己的空间后
    // 退出登录，原先两条路子都不成立，用户会看到"陌生 UP 主 + 灰掉的关注按钮"。
    if (win.embedded || win.self_space) && !logged_in {
        return center_hint(
            StackPanel::new()
                .spacing(16.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    kit::text_block("登录后查看你的历史记录 · 收藏 · 稍后再看 · 投稿")
                        .font_size(15.0)
                        .foreground(kit::text_primary())
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .text_wrapping(TextWrapping::Wrap),
                    kit::caption("支持密码登录与扫码登录")
                        .foreground(kit::text_secondary())
                        .horizontal_alignment(HorizontalAlignment::Center),
                    Button::new()
                        .background(kit::accent())
                        .foreground(Color {
                            a: 255,
                            r: 0xFF,
                            g: 0xFF,
                            b: 0xFF,
                        })
                        .padding(Thickness::xy(36.0, 12.0))
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .on_click(|| {
                            // 登录弹窗归主窗口 Root 所有 → 经开窗总线投递意图
                            request(WindowRequest::OpenLogin);
                        })
                        .content("登录"),
                ))
                .into(),
        );
    }
    // 内嵌模式的宿主宽度（宿主每帧写槽；独立窗口为 0）。
    let mut embedded_content_w = 0.0;
    // 原 `use_inner_size`：新版无此 hook → 用窗口尺寸事件 + 组件内默认值。
    //
    // **只有独立窗口才订阅**：reactor 对同一窗口的 `on_window_size` 只允许注册一次，
    // 内嵌到"我的"页时宿主（Root）已经订阅过，再注册会被判
    // `DuplicateWindowSizeObservation` 并**直接终止进程**（实测崩溃点）。
    //
    // 内嵌模式的宽度走 `host_width_slot`（一个 `Arc<AtomicU64>` 位模式槽）：宿主
    // 每帧写入，本处每帧读取。**不用消息**，因为消息只在"有东西可发"时才发，而
    // 宽度是连续量 —— 每帧发一条消息只是把同一个值搬来搬去，还会让 effect 的
    // 依赖每帧变（重挂观察）。原子槽是连续量该用的形态：无分配、无消息、可无锁读。
    //
    // 旧实现在这里什么都不做，于是 `window_size` 停在组件默认值 `(1120, 720)`，
    // **内嵌视图的列数与窗口实际宽度完全无关** —— 拉宽窗口卡片纹丝不动，
    // 看起来就是"改了跟没改一样"。
    if win.embedded {
        // 槽里已经是**内容宽**（宿主减过侧栏），直接用，不做减法。
        // `win` 是 `&self` 不能写字段，所以这里只算不存：下面的 `window_w`
        // 从槽单独读一次即可，不需要借道 `window_size`。
        if let Some(slot) = win.host_width_slot.as_ref() {
            let w = f64::from_bits(slot.load(Ordering::Relaxed));
            if w > 0.0 {
                embedded_content_w = w;
            }
        }
    } else {
        let sender = cx.sender();
        cx.on_window_size(move |size: WindowSize| {
            let _ = sender.send(UpMsg::Resized(size.width, size.height));
        });
    }

    let sender = cx.sender();

    // 列数与卡片尺寸：**与首页同一套口径**（`app.rs` 的 `home_ui`）。
    //
    // 旧值 `clamp(2, 4)` + 列宽基数 260 把最大列数锁死在 4 列，于是卡片又大、
    // 一屏又少 —— 用户反馈"每个 tab 还是很大，没做成首页那种自适应"。
    // 同一段代码里 `app.rs:1279`（首页）用的是
    // `ceil((content_w + 16) / 256)` 且 `.max(2)`，**没有上限**，窗口越宽列数越多。
    //
    // 现在两边同源：基数 256、同样 `(w + 16)` 的进一、同样只保下限不设上限。
    // 保留 `.max(2)`：极窄窗口（拖到最小）时至少两列，否则卡片被压到不可读。
    let window_w = win.window_size.0;
    // ⚠️ **两条来源的口径不同**：内嵌槽里存的已是**内容宽**（宿主减过侧栏），
    // 独立窗口的 `Resized` 给的是**窗口宽**。用错口径就会减两遍侧栏 → 列数偏少、
    // 卡片偏大，且窗口越宽偏差越大（正是"看着没生效"的那种观感）。
    let content_w = if embedded_content_w > 0.0 {
        embedded_content_w
    } else {
        // 独立窗口 / 槽还没写过（首帧）：减掉侧栏 244 DIP，与 `app.rs:1271` 同法。
        (window_w - 244.0).max(220.0)
    };
    let cols = (((content_w + 16.0) / 256.0).ceil() as usize).max(2);
    let col_w = (content_w - 16.0 * (cols as f64 - 1.0)) / cols as f64;
    // 封面 16:10（首页同值），卡片整体随列宽等比缩放。
    let cover_h = col_w / 1.6;

    // 渲染数据一律**持锁借用**：guard 存活到渲染函数结束，使用点全是只读借用。
    // 安全性：update 在 UI 线程串行执行、后台线程只返回消息不持锁，渲染期间无
    // 反向等待。
    let space_guard = win.space.lock().unwrap();
    let space_data = space_guard.as_ref();
    let space_err_guard = win.space_error.lock().unwrap();
    let space_err = space_err_guard.as_deref();
    let videos_data = win.videos.lock().unwrap();
    let total_val = *win.total.lock().unwrap();
    let is_end_val = win.is_end.load(Ordering::Relaxed);
    // 投稿当前页码（分页浏览用）
    let up_page_val = *win.page.lock().unwrap();
    let err = win.error.lock().unwrap();
    let up_more_err = win.up_more_error.as_deref();
    let loading = win.up_loading;
    let logged_in = is_logged_in();
    let followed_now = win
        .followed_override
        .unwrap_or_else(|| space_data.map(|s| s.is_followed).unwrap_or(false));
    let coll_guard = win.collections.lock().unwrap();
    let coll_data = coll_guard.as_ref();
    let coll_loading = win.coll_loading;
    let coll_err = win.coll_error.as_deref();
    let coll_more_err = win.coll_more_error.as_deref();
    let coll_open_item = win.coll_open.clone();
    let coll_videos_data = win.coll_videos.lock().unwrap();
    let coll_total_val = *win.coll_total.lock().unwrap();
    let coll_end_val = win.coll_end.load(Ordering::Relaxed);
    // 合集内视频当前页码（分页浏览）
    let coll_page_val = *win.coll_page.lock().unwrap();
    let dyn_data = win.dyn_items.lock().unwrap();
    let dyn_loading = win.dyn_loading;
    let dyn_err = win.dyn_error.as_deref();
    let dyn_more_err = win.dyn_more_error.as_deref();
    let dyn_has_more_val = win.dyn_has_more.load(Ordering::Relaxed);
    let dyn_page_val = win.dyn_page.load(Ordering::Relaxed);
    let dyn_loaded_val = win.dyn_loaded.load(Ordering::Relaxed);
    // 自己空间专属 Tab（历史 / 收藏 / 稍后）的数据：同样持锁借用（只为
    // `is_self` 时才构建内容，但守卫统一在此声明，保证借用点集中可见）。
    let me_history_data = win.me_history.lock().unwrap();
    let me_history_more = win.me_history_cursor.lock().unwrap().is_some();
    // 历史当前页码（分页浏览：翻页替换）
    let me_history_page = win.me_history_page.load(Ordering::Relaxed);
    let me_folders_data = win.me_folders.lock().unwrap();
    let me_toview_data = win.me_toview.lock().unwrap();
    let me_err = win.me_error.lock().unwrap();
    let me_fav_videos = win.fav_videos.lock().unwrap();
    let me_loading = win.me_loading;
    // 当前私密 Tab 的首次加载（列表还空 + 无错误 + 请求在飞）→ 先渲染转圈，
    // 而不是让 `private_tabs` 的空态文案抢在数据到达前显示。
    let me_first_load = me_loading
        && me_err.is_none()
        && match win.tab {
            TAB_HISTORY => me_history_data.is_empty(),
            TAB_FOLDERS => me_folders_data.is_empty(),
            _ => me_toview_data.is_empty(),
        };

    // ===== 头部：资料 + Tab（固定，不随内容滚动）=====
    // 空间背景图（top_photo）已移除：用户要求不需要背景图，内容上提
    let profile_row: View = match space_data.as_ref() {
        Some(s) => {
            let avatar: View = if s.face.is_empty() {
                Border::new()
                    .width(72.0)
                    .height(72.0)
                    .background(Color {
                        a: 120,
                        r: 0xA2,
                        g: 0xA7,
                        b: 0xB0,
                    })
                    .corner_radius(36.0)
                    .content(StackPanel::new()).into()
            } else {
                // `Image::new_with_uri` 在新版并入 `Image::new().source(u)`（返回
                // `Result`：URI 校验失败时退化为空白，圆形底仍在）；`decode_width(144)`
                // 限制解码宽度（显示 72px，留 2x 余量），避免按原始分辨率整图解码。
                Border::new().corner_radius(36.0).content(
                    Image::new()
                        .source(s.face.clone())
                        .unwrap_or_else(|_| Image::new())
                        .decode_width(144)
                        .stretch(Stretch::UniformToFill)
                        .width(72.0)
                        .height(72.0),
                ).into()
            };
            let identity: View = StackPanel::new()
                .spacing(6.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .children((
                            kit::text_block(&s.name)
                                .font_size(20.0)
                                .font_weight(FontWeight::BOLD)
                                .foreground(kit::text_primary()),
                            kit::text_block(format!("Lv.{}", s.level))
                                .font_size(12.0)
                                .foreground(kit::accent())
                                .vertical_alignment(VerticalAlignment::Bottom),
                        )),
                    kit::caption(format!("UID: {}", s.mid)).foreground(kit::text_secondary()),
                    // 旧 `.wrap()` 在新版改名为 `.text_wrapping(TextWrapping::Wrap)`
                    // （能力等价）；`max_lines(2)` 与字符省略号按原样保留。
                    kit::text_block(if s.sign.is_empty() {
                        "这位 UP 主很神秘…"
                    } else {
                        &s.sign
                    })
                    .font_size(13.0)
                    .foreground(kit::text_secondary())
                    .text_wrapping(TextWrapping::Wrap)
                    .max_lines(2)
                    .text_trimming(TextTrimming::CharacterEllipsis),
                )).into();
            let stat = |num: u64, label: &str| -> View {
                StackPanel::new()
                    .spacing(2.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((
                        kit::text_block(fmt_count(num))
                            .font_size(16.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(kit::text_primary())
                            .horizontal_alignment(HorizontalAlignment::Center),
                        kit::caption(label).foreground(kit::text_secondary()),
                    )).into()
            };
            // 自己的空间（或内嵌在"我的"页里 —— 那种情况必然是自己）→ 右上角放
            // 登录/登出闭环按钮：未登录显示"登录"（点击 → 主窗口弹登录对话框，
            // 密码/扫码），已登录显示"退出登录"（清 cookie，主窗口 tick 会重渲染
            // 回登录引导）。两条分支在同一个位置，不会同时出现。
            // 判定必须带 `self_space`：独立窗口退出登录后 `is_self` 变 false，否则
            // 这里会落到"+ 关注"分支，渲染出一个对自己禁用的关注按钮。
            let right: View = if is_self || win.self_space || win.embedded {
                let (label, logged) = if logged_in {
                    ("退出登录", true)
                } else {
                    ("登录", false)
                };
                StackPanel::new()
                    .spacing(6.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((Button::new()
                        .style(ButtonStyle::Subtle)
                        .foreground(kit::text_secondary())
                        .on_click({
                            let s = sender.clone();
                            move || {
                                if logged {
                                    let _ = s.send(UpMsg::Logout);
                                } else {
                                    // 登录弹窗归主窗口所有 → 走开窗总线投递意图
                                    request(WindowRequest::OpenLogin);
                                }
                            }
                        })
                        .content(label),)).into()
            } else {
                let label = if win.follow_loading {
                    "…".to_string()
                } else if followed_now {
                    "已关注".to_string()
                } else {
                    "+ 关注".to_string()
                };
                // 新版 `Button` 有 `background` / `foreground`：未关注态用强调色实心
                // 按钮（kit::accent() 底 + 白字，即旧 `background(kit::accent())
                // .foreground(white)`）；已关注态沿用 `ButtonStyle::Subtle`
                // （等价旧 `.subtle()`）+ 主文本色前景。
                let mut btn = Button::new()
                    .is_enabled(logged_in && !win.follow_loading)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Bottom);
                btn = if followed_now {
                    btn.style(ButtonStyle::Subtle)
                        .foreground(kit::text_primary())
                } else {
                    btn.background(kit::accent()).foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    })
                };
                btn.on_click({
                    let s = sender.clone();
                    move || {
                        let _ = s.send(UpMsg::ToggleFollow);
                    }
                })
                .content(label).into()
            };
            let right_col: View = StackPanel::new().spacing(10.0).children((
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(28.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((stat(s.follower, "粉丝"), stat(s.following, "关注"))),
                // 自己的空间：右上角放**登录 / 退出登录**闭环按钮（未登录显示
                // "登录"，已登录显示"退出登录"，同一个位置互斥）。
                // 旧代码这里是 `if is_self { StackPanel::new().into() } else { right }` ——
                // 自己空间直接不渲染这一格，于是内嵌进"我的"页时按钮根本不出现。
                right,
            )).into();
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                .column_spacing(14.0)
                .children((
                    Border::new().grid_column(0).content(avatar),
                    Border::new().grid_column(1).content(identity),
                    Border::new().grid_column(2).content(right_col),
                )).into()
        }
        // 空间信息失败：此前错误与投稿共用一个槽（且会被投稿成功分支擦掉），头部
        // 于是永远停在「正在加载 UP 主信息…」——没有昵称/头像/关注按钮，也没有
        // 重试入口。现在读独立槽，失败可见可重试（`Retry` 会重拉空间信息 + 投稿首页）。
        None => match space_err {
            Some(e) => error_box(e, {
                let s = sender.clone();
                move || {
                    let _ = s.send(UpMsg::Retry);
                }
            }),
            None => kit::caption("正在加载 UP 主信息…")
                .foreground(kit::text_secondary())
                .into(),
        },
    };

    // ===== Tab 栏：下划线风格（PiliPlus 同款），均分宽度 =====
    // 自己看自己 → **历史排最左**（默认也落在历史，见 `create` 的初始 tab），
    // 后面依次 投稿 / 合集 / 动态 / 收藏 / 稍后；别人的空间保持 投稿 / 合集 / 动态 三枚。
    let mut tab_specs: Vec<(&str, u8)> = Vec::new();
    if is_self {
        tab_specs.push(("历史", TAB_HISTORY));
    }
    tab_specs.push(("投稿", 0));
    tab_specs.push(("合集", 1));
    tab_specs.push(("动态", 2));
    if is_self {
        tab_specs.push(("收藏", TAB_FOLDERS));
        tab_specs.push(("稍后", TAB_TOVIEW));
    }
    let placed_tabs: Vec<(String, View)> = tab_specs
        .into_iter()
        .enumerate()
        .map(|(i, (label, idx))| {
            (
                format!("tab-{idx}"),
                Border::new()
                    .grid_column(i as i32)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .content(tab_chip(label.to_string(), idx, win.tab == idx, &sender))
                    .into(),
            )
        })
        .collect();
    let tab_bar: View = Grid::new()
        .columns(repeat_n(GridLength::STAR, placed_tabs.len()))
        .keyed_children(kit::keyed(placed_tabs)).into();

    // ===== Tab 内容 =====
    // —— 投稿 ——
    let uploads_body: View = if loading && videos_data.is_empty() {
        center_hint(
            ProgressRing::new()
                .is_active(true)
                .is_indeterminate(true)
                .width(40.0)
                .height(40.0)
                .into(),
        )
    } else if let Some(e) = err.as_ref() {
        error_box(e, {
            let s = sender.clone();
            move || {
                let _ = s.send(UpMsg::Retry);
            }
        })
    } else if videos_data.is_empty() {
        center_hint(
            kit::caption("TA 还没有投稿视频")
                .foreground(kit::text_secondary())
                .into(),
        )
    } else {
        let sort_chip =
            |label: &str, idx: u8| -> View {
                let s = sender.clone();
                Border::new()
                    .padding(Thickness::new(8.0, 4.0, 8.0, 4.0))
                    .corner_radius(6.0)
                    .background(if win.up_sort == idx {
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
                    // `on_tapped`（Tapped 路由事件）：按下与抬起都在本元素内才算点击，
                    // 拖动后抬起不触发（旧版同款语义）。
                    .on_tapped(move || {
                        let _ = s.send(UpMsg::SetSort(idx));
                    })
                    .content(kit::text_block(label).font_size(12.5).foreground(
                        if win.up_sort == idx {
                            kit::accent()
                        } else {
                            kit::text_secondary()
                        },
                    )).into()
            };
        let section: View = Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .children((
                kit::text_block(if total_val > 0 {
                    format!("共{}视频", fmt_count(total_val))
                } else {
                    "投稿".to_string()
                })
                .font_size(15.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary())
                .vertical_alignment(VerticalAlignment::Center)
                .grid_column(0),
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .grid_column(1)
                    .children((sort_chip("最新发布", 0), sort_chip("最多播放", 1))),
            )).into();
        // **懒建 + 触底自动加载**：不再预先建好全部卡片（投稿列表可能上千条）。
        // `view_of` 只对即将进入视口的项调用；尾部项被 realize 时触发下一页。
        let videos_rc = std::rc::Rc::new(videos_data.clone());
        let count = videos_rc.len();
        let hover_now = win.hover.clone();
        let handlers_src = std::rc::Rc::new(win.up_video_handlers.clone());
        let sender_c = sender.clone();
        let grid_el = card_grid_lazy(
            count,
            cols,
            {
                let videos = std::rc::Rc::clone(&videos_rc);
                // key 带索引后缀是**防崩兜底**：运行期出现重复 key 时 reactor 会
                // 直接 `exit_ui_thread()` 退出整个应用（不是只关这一个窗口）。
                // 数据侧去重（见 `UpMoreLoaded`）才是根治，两者都要有。
                move |i| format!("{}-{i}", videos[i].bvid)
            },
            {
                let videos = std::rc::Rc::clone(&videos_rc);
                let handlers = std::rc::Rc::clone(&handlers_src);
                let sender = sender_c.clone();
                let hover_now = hover_now.clone();
                move |i| {
                    let v = &videos[i];
                    up_video_card(
                        v,
                        cover_h,
                        hover_now.as_deref() == Some(v.bvid.as_str()),
                        up_video_handlers(&handlers, &sender, &v.bvid),
                    )
                }
            },
            // 触底探针：只有"还没到底"时才挂（`is_end_val` 是本作用域的分页终止标志）。
            !is_end_val,
            // 触底回调：发一条 `LoadMoreUp`（与键盘/手动入口同一条消息）。
            Some(std::rc::Rc::new({
                let sender = sender.clone();
                move || {
                    let _ = sender.send(UpMsg::LoadMoreUp);
                }
            })),
        );
        // 翻页失败的提示放在列表尾部（`load_footer` 的位置）：列表照常显示，用户
        // 浏览进度不被吞；重试也只重拉失败的那一页（`RetryUpMore`）。
        let footer: View = if let Some(e) = up_more_err {
            error_box(e, {
                let s = sender.clone();
                move || {
                    let _ = s.send(UpMsg::RetryUpMore);
                }
            })
        } else {
            // **分页控件**（不是「加载更多」）：用户要的是"一次看一页、可往回翻"。
            pager_bar(
                up_page_val,
                // 投稿接口给 total，能算出总页数（每页 30 条 —— 见 `up_videos_ordered`）。
                Some(((total_val + 29) / 30).max(1) as u32),
                !is_end_val,
                loading,
                std::rc::Rc::new({
                    let s = sender.clone();
                    move || {
                        let _ = s.send(UpMsg::UpPrevPage);
                    }
                }),
                std::rc::Rc::new({
                    let s = sender.clone();
                    move || {
                        let _ = s.send(UpMsg::UpNextPage);
                    }
                }),
            )
        };
        StackPanel::new()
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((section, grid_el, footer)).into()
    };

    // —— 合集 ——
    let collections_body: View = if let Some(opened) = &coll_open_item {
        let back = Border::new()
            .background(kit::card_bg())
            .border_brush(kit::card_border())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(6.0)
            .padding(Thickness::new(10.0, 6.0, 10.0, 6.0))
            .on_tapped({
                let s = sender.clone();
                move || {
                    let _ = s.send(UpMsg::CloseCollection);
                }
            })
            .content(
                kit::text_block("‹ 返回合集列表")
                    .font_size(13.0)
                    .foreground(kit::text_primary()),
            );
        let title: View = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .children((
                back,
                kit::text_block(format!(
                    "{} · {} 个视频",
                    opened.name,
                    fmt_count(coll_total_val.max(opened.total))
                ))
                .font_size(16.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary()),
            )).into();
        let body: View = if coll_loading && coll_videos_data.is_empty() {
            center_hint(
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(40.0)
                    .height(40.0)
                    .into(),
            )
        } else if let Some(e) = coll_err {
            // 合集内首页失败：此前 `CollFirstLoaded(Err)` 只把 `coll_loading` 放下来，
            // 界面落到下面的「合集中暂无视频」上——把接口错误说成"这个合集是空的"。
            // 现在与投稿 Tab 同款：错误框 + 重试（重拉本合集首页）。
            error_box(e, {
                let s = sender.clone();
                move || {
                    let _ = s.send(UpMsg::RetryCollections);
                }
            })
        } else if coll_videos_data.is_empty() {
            center_hint(
                kit::caption("合集中暂无视频")
                    .foreground(kit::text_secondary())
                    .into(),
            )
        } else {
            // **懒建 + 触底自动加载**（合集内视频可能很多）。
            // `coll_videos_data` 是 `MutexGuard<Vec<..>>`：直接 `.clone()` 会 clone
            // guard 本身而不是 Vec。必须解引用后克隆数据（`(*guard).clone()`）。
            // clone 一份是为了满足 repeater 构建闭包的 `'static` 要求；相比
            // "全量建视图树"，这点数据拷贝便宜得多。
            let coll_rc = std::rc::Rc::new((*coll_videos_data).clone());
            let coll_count = coll_rc.len();
            let hover_now = win.hover.clone();
            let handlers_src = std::rc::Rc::new(win.up_video_handlers.clone());
            let sender_c = sender.clone();
            let coll_end = coll_end_val;
            let grid_el = card_grid_lazy(
                coll_count,
                cols,
                {
                    let items = std::rc::Rc::clone(&coll_rc);
                    // 索引后缀 = 防崩兜底（运行期重复 key 会 `exit_ui_thread()`）
                    move |i| format!("{}-{i}", items[i].bvid)
                },
                {
                    let items = std::rc::Rc::clone(&coll_rc);
                    let handlers = std::rc::Rc::clone(&handlers_src);
                    let sender = sender_c.clone();
                    let hover_now = hover_now.clone();
                    move |i| {
                        let v = &items[i];
                        up_video_card(
                            v,
                            cover_h,
                            // hover 必须读 `win.hover`：本列表的卡片用的是
                            // `up_video_handlers`，它发的是 `SetHover`（写 `win.hover`）；
                            // `coll_hover` 只服务合集列表卡自己的 `coll-{id}` 键。
                            hover_now.as_deref() == Some(v.bvid.as_str()),
                            up_video_handlers(&handlers, &sender, &v.bvid),
                        )
                    }
                },
                !coll_end,
                Some(std::rc::Rc::new({
                    let sender = sender.clone();
                    move || {
                        let _ = sender.send(UpMsg::LoadMoreColl);
                    }
                })),
            );
            // 翻页失败只在尾部提示（列表保留），重试只重拉失败的那一页。
            let footer: View = if let Some(e) = coll_more_err {
                error_box(e, {
                    let s = sender.clone();
                    move || {
                        let _ = s.send(UpMsg::RetryCollMore);
                    }
                })
            } else {
                // 合集内视频：**分页控件**（不是「加载更多」）。
                pager_bar(
                    coll_page_val,
                    // 合集接口也给 total，同样能算总页数。
                    Some(((coll_total_val + 29) / 30).max(1) as u32),
                    !coll_end_val,
                    coll_loading,
                    std::rc::Rc::new({
                        let s = sender.clone();
                        move || {
                            let _ = s.send(UpMsg::CollPrevPage);
                        }
                    }),
                    std::rc::Rc::new({
                        let s = sender.clone();
                        move || {
                            let _ = s.send(UpMsg::CollNextPage);
                        }
                    }),
                )
            };
            StackPanel::new()
                .spacing(14.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((grid_el, footer)).into()
        };
        StackPanel::new()
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((title, body)).into()
    } else if let Some(list) = coll_data.as_ref() {
        if list.is_empty() {
            center_hint(
                kit::caption("TA 还没有创建合集")
                    .foreground(kit::text_secondary())
                    .into(),
            )
        } else {
            // 合集列表：懒建（合集数可能几十上百）。
            //
            // ⚠️ `list` 是从 `coll_guard`（持锁守卫）借出的切片，而 repeater 的
            // 构建闭包要求 `'static` → 必须先 clone 成 owned。合集数不多（几十），
            // 这点 clone 远小于"全量建视图树"。
            let list_owned: Vec<_> = list.to_vec();
            let list_rc = std::rc::Rc::new(list_owned);
            let list_count = list_rc.len();
            let coll_hover_now = win.coll_hover.clone();
            let coll_handlers_src = std::rc::Rc::new(win.up_coll_handlers.clone());
            let sender_c = sender.clone();
            let grid_el = card_grid_lazy(
                list_count,
                cols,
                {
                    let items = std::rc::Rc::clone(&list_rc);
                    // 索引后缀防重复 key 崩进程（合集卡本就按 id 唯一，兜底）。
                    move |i| format!("coll-{}-{i}", items[i].id)
                },
                {
                    let items = std::rc::Rc::clone(&list_rc);
                    let handlers = std::rc::Rc::clone(&coll_handlers_src);
                    let sender = sender_c.clone();
                    let hover_now = coll_hover_now.clone();
                    move |i| {
                        let c = &items[i];
                        let hover_key = format!("coll-{}", c.id);
                        collection_card(
                            c,
                            cover_h,
                            hover_now.as_deref() == Some(hover_key.as_str()),
                            // 逐卡回调按 `coll-{id}` 缓存（跨渲染复用同一 Arc）。
                            coll_card_handlers(&handlers, &sender, c),
                        )
                    }
                },
                // 合集列表本身不分页（一次给全），所以不挂触底探针。
                false,
                None,
            );
            StackPanel::new()
                .spacing(14.0)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .children((grid_el,)).into()
        }
    } else if coll_loading {
        // 转圈排在错误框之前：点「重试」后错误槽已清、请求在飞，此时该看到"正在
        // 加载"而不是上一轮的错误框（与投稿 Tab 的分支顺序一致）。
        center_hint(
            ProgressRing::new()
                .is_active(true)
                .is_indeterminate(true)
                .width(40.0)
                .height(40.0)
                .into(),
        )
    } else if let Some(e) = coll_err {
        // 合集列表首拉失败：此前只把 `coll_loading` 放下来，界面停在「上滑加载
        // 合集…」（看起来像"要滚动才有内容"）。这里给与投稿 Tab 同款的错误框。
        error_box(e, {
            let s = sender.clone();
            move || {
                let _ = s.send(UpMsg::RetryCollections);
            }
        })
    } else {
        center_hint(
            kit::caption("上滑加载合集…")
                .foreground(kit::text_secondary())
                .into(),
        )
    };

    // —— 动态（PiliPlus 同款多列网格）——
    let dynamics_body: View = if !dyn_loaded_val && dyn_loading {
        center_hint(
            ProgressRing::new()
                .is_active(true)
                .is_indeterminate(true)
                .width(40.0)
                .height(40.0)
                .into(),
        )
    } else if let Some(e) = dyn_err {
        // 动态首拉失败：此前 `DynFirstLoaded(Err)` 只把 `dyn_loading` 放下来，界面
        // 落到下面的「上滑加载动态…」，用户会以为"滚动一下就有了"。给错误框 + 重试。
        error_box(e, {
            let s = sender.clone();
            move || {
                let _ = s.send(UpMsg::RetryDynamics);
            }
        })
    } else if dyn_data.is_empty() {
        center_hint(
            kit::caption(if dyn_loaded_val {
                "TA 还没有发布动态"
            } else {
                "上滑加载动态…"
            })
            .foreground(kit::text_secondary())
            .into(),
        )
    } else {
        // 动态 tab：懒建 + 触底自动加载（动态可能几百条，且卡片更高）。
        //
        // `dyn_data` 是 `MutexGuard<Vec<_>>` → 解引用后克隆（同合集内视频），
        // 满足 repeater 构建闭包的 `'static`。
        let dyn_rc = std::rc::Rc::new((*dyn_data).clone());
        let dyn_count = dyn_rc.len();
        let dyn_handlers_src = std::rc::Rc::new(win.dyn_card_handlers.clone());
        // 动态用 `dyn_has_more`（有更多），与投稿的 `is_end` 语义相反。
        let dyn_more = dyn_has_more_val;
        let grid_el = card_grid_lazy(
            dyn_count,
            cols,
            {
                let items = std::rc::Rc::clone(&dyn_rc);
                // 索引后缀 = 防崩兜底（重复 key 会 `exit_ui_thread()` 退出整个应用）；
                // 数据侧去重（`DynMoreLoaded` 已按 id 过滤）才是根治。
                move |i| format!("{}-{i}", items[i].id)
            },
            {
                let items = std::rc::Rc::clone(&dyn_rc);
                let handlers = std::rc::Rc::clone(&dyn_handlers_src);
                move |i| {
                    let d = &items[i];
                    dynamic_card(
                        d,
                        cover_h,
                        dyn_card_handlers(&handlers, d),
                        dyn_open_handler(&handlers, d),
                    )
                }
            },
            dyn_more,
            Some(std::rc::Rc::new({
                let sender = sender.clone();
                move || {
                    // 动态翻页走 `LoadMoreDyn`（与滚动自动触发的入口同一条消息）。
                    let _ = sender.send(UpMsg::LoadMoreDyn);
                }
            })),
        );
        // **分页控件**（不是「加载更多」累加按钮）。失败态仍然给错误框 + 重试。
        let footer: View = if let Some(e) = dyn_more_err {
            error_box(e, {
                let s = sender.clone();
                move || {
                    let _ = s.send(UpMsg::RetryDynMore);
                }
            })
        } else {
            pager_bar(
                dyn_page_val,
                // 动态接口不给总页数（游标分页）→ 只显示"第 N 页"。
                None,
                dyn_has_more_val,
                dyn_loading,
                std::rc::Rc::new({
                    let s = sender.clone();
                    move || {
                        let _ = s.send(UpMsg::DynPrevPage);
                    }
                }),
                std::rc::Rc::new({
                    let s = sender.clone();
                    move || {
                        let _ = s.send(UpMsg::DynNextPage);
                    }
                }),
            )
        };
        StackPanel::new()
            .spacing(14.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((grid_el, footer)).into()
    };

    // —— 历史 / 收藏 / 稍后（仅自己空间；渲染整段复用 me.rs 的 private_tabs）——
    //
    // `private_tabs` 就是 app.rs "我的"页那三个私密 Tab 的现有渲染函数（历史卡片网格
    // + 进度条 + `fmt_view_time` 时间戳、收藏夹卡 folder_card + 展开区、稍后再看卡片），
    // 这里**不重复实现卡片**，只把本组件自己拉到的数据与回调喂进去。它返回的
    // `[历史, 收藏, 稍后]` 三项顺序固定，按当前 tab 取对应那一项渲染。
    //
    // 高度约束：返回的元素是普通 StackPanel/Grid（行高 Auto），与投稿/合集/动态
    // 各 Tab 完全同构，坐落在同一个 `ScrollViewer`（`win.viewer`）里，不新起
    // 不受约束的容器。
    let me_body: View = if is_self && win.tab >= TAB_HISTORY && me_first_load {
        // 首次加载：对应 Tab 的列表还是空的 → 先给居中转圈，避免把"还没有观看
        // 记录"这种空态误显示在数据到达前（`private_tabs` 的空态文案假定数据已到）。
        center_hint(
            ProgressRing::new()
                .is_active(true)
                .is_indeterminate(true)
                .width(40.0)
                .height(40.0)
                .into(),
        )
    } else if is_self && win.tab >= TAB_HISTORY {
        // 卡片点击 → 打开播放窗口；hover 键与投稿 Tab 共用 bvid 键空间（同一时刻
        // 只渲染一个 Tab，共用 `win.hover` / `UpMsg::SetHover` 不会互相干扰）。
        let handlers = {
            let cache = win.up_video_handlers.clone();
            let s = sender.clone();
            move |bvid: &str| up_video_handlers(&cache, &s, bvid)
        };
        let set_hover = {
            let s = sender.clone();
            move |h: Option<String>| {
                let _ = s.send(UpMsg::SetHover(h));
            }
        };
        let on_open_folder = {
            let s = sender.clone();
            move |id: u64, _title: String| {
                let _ = s.send(UpMsg::ToggleFavFolder(id));
            }
        };
        // 只构造**当前要显示的那一个** Tab（`private_tabs` 内部按下标 match）：
        // 旧实现三个 Tab 全建、由这里 `.nth()` 取一个，另外两个的整棵元素树
        // 建完直接丢弃——「收藏」Tab 上白建最多 3000 张历史卡（≈1.5 万次分配）。
        // 越界/未来新 Tab 值由 `private_tabs` 自己兜底成 "暂无内容"（与旧
        // `nth()` 落空时的文案逐字一致）。
        private_tabs(
            win.tab - TAB_HISTORY,
            &me_history_data,
            me_history_more,
            // 分页浏览：历史当前页 + 上一页 / 下一页
            me_history_page,
            {
                let s = sender.clone();
                move || {
                    let _ = s.send(UpMsg::MeHistoryPrevPage);
                }
            },
            {
                let s = sender.clone();
                move || {
                    let _ = s.send(UpMsg::MeHistoryNextPage);
                }
            },
            &me_folders_data,
            &me_toview_data,
            &me_err,
            me_loading,
            win.hover.clone(),
            set_hover,
            handlers,
            on_open_folder,
            cols,
            cover_h,
            win.fav_open_id,
            &me_fav_videos,
            win.fav_loading,
        )
    } else {
        StackPanel::new().into()
    };

    // 退出登录后本组件不再是"自己的空间"（my_mid 缓存被清空）：历史/收藏/稍后
    // 三个 Tab 连同其数据一并失效，回落到投稿；否则窗口会停在已不再显示的 Tab 上，
    // 内容区空白。另一条路径（别的窗口退出登录）由下面的 `is_self` 回落兜住。
    let tab_content: View = if is_self && (TAB_HISTORY..=TAB_TOVIEW).contains(&win.tab) {
        me_body
    } else {
        match win.tab {
            1 => collections_body,
            2 => dynamics_body,
            _ => uploads_body,
        }
    };

    // ===== 根布局：头部固定（Auto 行）+ 内容区滚动（STAR 行）=====
    let divider: View = Border::new()
        .height(1.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .background(Color {
            a: 28,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        })
        .content(StackPanel::new()).into();
    // 头部内边距由 `StackPanel::padding` 承担（旧 `vstack((..)).padding(20,14,20,14)`），
    // 不再额外套一层 Border。
    let head_inner: View = StackPanel::new()
        .spacing(14.0)
        .margin(Thickness::new(20.0, 14.0, 20.0, 14.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((profile_row, divider, tab_bar))
        .into();
    let header: View = StackPanel::new()
        .spacing(0.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((head_inner,)).into();
    // 内容区内边距同样由 `StackPanel::padding` 承担（旧
    // `vstack((tab_content,)).padding(20,0,20,20)`）。
    let list_content: View = StackPanel::new()
        .margin(Thickness::new(20.0, 0.0, 20.0, 20.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((tab_content,))
        .into();

    // 内容区滚动 + 无限滚动：恢复旧版「滚到底（提前 450px）按 Tab 触发下一页」。
    // 旧版用 `ScrollViewer::on_view_changed`；新版改为 `ElementRef<ScrollViewer>` +
    // `observe_scroll_offsets`，观察在 `use_effect(key, dep, setup)` 里注册（返回的
    // `ElementObservation` 交给 cleanup 持有，卸载即退订）。
    // dep 携带当前 Tab 与该 Tab 的闸门值：任一变化就重挂观察，闭包因此始终读到最新
    // 状态——旧版是靠 `tab_dyn` / `coll_open_dyn` 等 Arc 镜像动态读来绕开"回调只注册
    // 一次"的限制，新版依赖机制天然解决，那些 Arc 镜像不再需要。
    // **loading 类状态不进 dep**（2026-09 复核）：它们不是判据，只会让"每加载完一页"
    // 都重挂一次观察，而重挂会先按当前偏移回调一次 → 立刻又判触底 → 再发一页
    // （自激链）。触发去重改由回调内的上升沿标记负责（见 `UpWindow::scroll_armed`）。
    let scroller = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .content(list_content);
    // 滚动触底分页 —— **已移除**。
    //
    // 原实现用 `ElementRef<ScrollViewer>` + `observe_scroll_offsets` 观察滚动位置，
    // 在「欠填补拉」与「近底上升沿」两种时机发 `LoadMore*`。本版界面库移除了滚动
    // 观察（`ScrollViewer` 既没有 `element_ref`、也没有任何滚动事件），触底触发源
    // 缺失，`win.viewer` 与 `win.scroll_armed` 暂时没有使用者。
    // 待界面库恢复滚动观察后，按上述两条判定接回。

    Grid::new()
        .rows([GridLength::Auto, GridLength::STAR])
        .columns([GridLength::STAR])
        .children((
            Border::new().grid_row(0).grid_column(0).content(header),
            Border::new().grid_row(1).grid_column(0).content(scroller),
        )).into()
}

// ===================== 小组件 =====================

/// 居中提示容器（加载/空态）
fn center_hint(inner: View) -> View {
    StackPanel::new()
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .children((inner,)).into()
}

/// 错误框（错误信息 + 重试）
fn error_box(e: &str, on_retry: impl Fn() + 'static) -> View {
    StackPanel::new()
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            kit::text_block("加载失败")
                .font_size(18.0)
                .font_weight(FontWeight::BOLD),
            kit::text_block(e)
                .foreground(kit::text_secondary())
                .text_wrapping(TextWrapping::Wrap),
            Button::new().on_click(on_retry).content("重试"),
        )).into()
}

/// 卡片网格：按 cols 列排布（显式 grid_row/grid_column，防全部重叠）。
///
/// ⚠️ 迁移：新版 `children()` 只接受静态形状，动态集合一律 `keyed_children`；
/// 卡片自带稳定 key（bvid / `coll-{id}` / 动态 id），由调用方以 `(key, View)`
/// 传入，reconciler 按 key 复用 native 控件（分页追加/排序重排时不再整片
/// remount 重新解码封面）。
fn card_grid(cards: Vec<(String, View)>, cols: usize) -> View {
    card_grid_with_tail(cards, cols, None)
}

/// [`card_grid`] + **触底自动加载**。
///
/// ## 为什么必须换成"构建器 + tail"
///
/// 旧签名收的是 `Vec<(String, View)>` —— 卡片在**调用点就已经全部建好**，再交给
/// repeater 只是把它们摆进布局，虚拟化等于没做（UP 空间的投稿/合集/动态都能翻
/// 很多页，视图树全量建出来正是"内容多时很卡"的根因）。
///
/// 这里保留旧签名给不想改造的调用点，真正分页的列表应改用
/// [`card_grid_lazy`]（传构建器 + tail），这样：
/// * 只有库判定可见的项才 `build`；
/// * 尾部项被 realize 时触发下一页（`ItemsRepeater` 天然就是滚动探针，
///   不需要已被移除的 `observe_scroll_offsets`）。
fn card_grid_with_tail(
    cards: Vec<(String, View)>,
    cols: usize,
    tail: Option<(usize, std::rc::Rc<dyn Fn()>)>,
) -> View {
    // ⚠️ 卡片高度不一致（投稿卡与合集卡不同、动态卡更高）：`repeater_masonry`
    // 用 `build_layout` 的"最矮列插入"做列分配，所以**必须**给一个估算高度。
    // 这里没有逐卡的尺寸信息，用统一估值即可——列分配仍按顺序轮转，
    // 真实高度由卡片自己撑开（repeater 的 StackLayout 不做等高假设）。
    const CARD_H_EST: f64 = 210.0;
    let count = cards.len();
    let keys: Vec<String> = cards.iter().map(|(k, _)| k.clone()).collect();
    let views: Vec<View> = cards.into_iter().map(|(_, v)| v).collect();
    let keys = std::rc::Rc::new(keys);
    let views = std::rc::Rc::new(views);
    let key_rc = std::rc::Rc::clone(&keys);
    let view_rc = std::rc::Rc::clone(&views);
    let (grid, _total) = virtual_grid::repeater_masonry_with_tail(
        cols,
        16.0,
        count,
        |_| CARD_H_EST,
        move |i| key_rc[i].clone(),
        move |i| view_rc[i].clone(),
        tail,
    );
    grid
}

/// 真正懒建的卡片网格：**只构建可见项**，滚到接近底部自动拉下一页。
///
/// `count` 是总条数；`key_of(i)` / `view_of(i)` 按需构建（`view_of` 只对首屏
/// 那批项调用）；`has_more` + `on_load_more` 由**调用方渲染分页按钮**（本函数
/// 不再挂触底探针，理由见下）。
///
/// ⚠️ **为什么没有触底自动加载**（2026-10-24 实测）：reactor 的 `ItemsRepeater`
/// 只 realize 首屏那批项（一列 27 项时 `view_of` 只被调用 0..7，滚动后仍是
/// 0..7）——它的虚拟化没和 ScrollViewer 滚动位置联动。所以"尾部项被 realize"
/// 这个探针前提不成立（实测命中 0 次），而且首屏之外的项永远不会被构建。
/// 可达路径只剩**分页按钮**：调用方拿到 `has_more` / `on_load_more` 自己渲染。
fn card_grid_lazy<K, V>(
    count: usize,
    cols: usize,
    key_of: K,
    view_of: V,
    // 保留形参：将来库修好滚动联动后，这里传 `Some` 即可恢复触底加载。
    _has_more: bool,
    _on_load_more: Option<std::rc::Rc<dyn Fn()>>,
) -> View
where
    K: Fn(usize) -> String + Clone + 'static,
    V: Fn(usize) -> View + Clone + 'static,
{
    // 估算高度：UP 空间三种卡片高度差别很大（投稿卡 ~210、合集卡 ~180、
    // 动态卡可到 400+）。统一估值只影响滚动条长度精度，不影响内容。
    const CARD_H_EST: f64 = 210.0;
    let (grid, _total) = virtual_grid::repeater_masonry(
        cols,
        16.0,
        count,
        |_| CARD_H_EST,
        key_of,
        view_of,
    );
    grid
}

/// 列表底部**状态提示**（加载中 / 已到底 / 已加载上限）。保持元素存在以防布局跳变。
///
/// # 为什么没有「加载更多」按钮了（2026-10-04 改）
///
/// 按钮是"翻页主路径是手动点击"时代的遗留。那条主路径今天**已经不存在**了 ——
/// [`up_space_view`] 的 `observe_scroll_offsets` 给四个 Tab（历史/投稿/合集/动态）
/// 都接了触底自动加载，**包括内容不足一屏时的欠填补页**（`scrollable <= 0` 分支）。
/// 也就是说：能滚到底的会自动加载，滚不到底的也主动补，而按钮点下去做的事
/// **和触底完全一样**。
///
/// 留着它的代价是实打实的：
/// - 用户反馈"点了加载更多没反应"——而**根因不在按钮**（是游标只传了 `max`、
///   `view_at` 缺失，服务端每页都返回第一页，见 [`crate::api::fav::HistoryCursor`]）。
///   按钮把那个后端故障包装成了"按钮坏了"的观感，掩盖了真正的病因。
/// - 无限滚动已经生效时，底部那颗按钮是**重复入口**：用户滚到底部时它就在那里，
///   而触底已经先触发过一次，于是同一次浏览里点它几乎总是"点了没反应"（因为
///   已经加载过了，`is_end` 或忙态让它失效）。
/// - 而当它**真的**需要存在时（触底逻辑出错），它恰好也会失效 —— 所以它从来没有
///   兜住过一次故障。
///
/// 现在只留状态文案：「已到底 / 已加载上限」让用户知道"没有更多了"，
/// 「加载中…」让用户知道"还有正在来的"。
///
/// `capped` 单独一态：撞到内存上限（如 [`UP_VIDEO_CAP`]）与"接口说到此为止"是
/// 两件事——都显示"已到底"会让用户以为这个 UP 主真的只有这么多投稿（`window/
/// player.rs` 的评论区同样把上限单独写成"已加载上限 N 条"）。
/// **分页控件**的薄包装：真正的实现在 [`crate::ui::kit::pager`]（各页面共用）。
///
/// 这里只把两个 `Rc<dyn Fn()>` 解成 `impl Fn()` —— UP 空间的回调都是
/// `Rc`（跨渲染复用、可 clone），而 kit 版收 `impl Fn() + 'static`。
fn pager_bar(
    page: u32,
    total_pages: Option<u32>,
    has_more: bool,
    loading: bool,
    on_prev: std::rc::Rc<dyn Fn()>,
    on_next: std::rc::Rc<dyn Fn()>,
) -> View {
    kit::pager(
        page,
        total_pages,
        has_more,
        loading,
        move || on_prev(),
        move || on_next(),
    )
}
fn load_footer(loading: bool, is_end: bool, capped: bool) -> View {
    load_footer_action(loading, is_end, capped, None)
}

/// [`load_footer`] + **「加载更多」按钮**。
///
/// ⚠️ 为什么按钮又回来了（2026-10-24，推翻了 2026-10-04 的"去掉按钮"决定）：
///
/// 当时去掉按钮的理由是"触底自动加载已经接管，按钮是重复入口"。那个前提依赖
/// `observe_scroll_offsets` 观察滚动位置 —— 该 API 已被界面库移除且无替代。
/// 之后尝试用 `ItemsRepeater` 的按需 realize 当探针，**实测证明不可行**：
/// 它只 realize 首屏那批项（一列 27 项时只调用 0..7，滚动后仍是 0..7），
/// 尾部项永远进不来，探针命中 0 次。
///
/// 结果就是：去掉按钮 + 没有触底 = **用户滚到底彻底卡死**（"只能看一页"）。
/// 分页按钮是当前唯一可控、可验证的可达路径，所以恢复它。
fn load_footer_action(
    loading: bool,
    is_end: bool,
    capped: bool,
    on_more: Option<std::rc::Rc<dyn Fn()>>,
) -> View {
    let inner: View = if loading {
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
            ))
            .into()
    } else if capped {
        kit::caption("· 已加载上限 ·")
            .foreground(kit::text_secondary())
            .into()
    } else if is_end {
        kit::caption("· 已到底 ·")
            .foreground(kit::text_secondary())
            .into()
    } else if let Some(cb) = on_more {
        // 还有下一页：给一个**明确可点**的入口。这就是用户要的"能一个一个
        // 点着往下看"，而不是靠一个在本版本并不存在的自动机制。
        Button::new()
            .on_click(move || cb())
            .content("加载更多")
            .into()
    } else {
        StackPanel::new().into()
    };
    Border::new()
        .horizontal_alignment(HorizontalAlignment::Center)
        .padding(4.0)
        .content(inner).into()
}

/// Tab 胶囊（下划线风格，均分宽度）
fn tab_chip(label: String, idx: u8, selected: bool, sender: &LocalSender<UpMsg>) -> View {
    let s = sender.clone();
    let col: View = StackPanel::new()
        .spacing(4.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .children((
            kit::text_block(label)
                .font_size(14.0)
                .foreground(if selected {
                    kit::accent()
                } else {
                    kit::text_secondary()
                })
                .horizontal_alignment(HorizontalAlignment::Center),
            Border::new()
                .height(2.0)
                .corner_radius(1.0)
                .width(36.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .background(if selected {
                    kit::accent()
                } else {
                    Color {
                        a: 0,
                        r: 0,
                        g: 0,
                        b: 0,
                    }
                })
                .content(StackPanel::new()),
        )).into();
    Border::new()
        .vertical_alignment(VerticalAlignment::Stretch)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        // `on_tapped`（Tapped 路由事件）：按下与抬起都在本元素内才算点击，
        // 拖动后抬起不触发（旧版同款语义）。
        .on_tapped(move || {
            let _ = s.send(UpMsg::SetTab(idx));
        })
        .content(col).into()
}

/// 投稿视频卡片回调构造（按 bvid 缓存复用）。
///
/// 首次遇到某 bvid 时构建三个稳定 `Callback`（tapped 打开播放窗口、enter/exit
/// 写 `hover`），之后复用同一 Rc（Callback 的 PartialEq = Rc::ptr_eq 或 identity
/// 相等）→ 省掉每帧的闭包构造与 `SetRoutedCallback` 表替换。
/// `cache` 是 `Arc<Mutex<HashMap>>`；hover 变更改由
/// `sender.send(UpMsg::SetHover(..))` 排队（原 SetState setter）。
fn up_video_handlers(
    cache: &Arc<Mutex<HashMap<String, CardHandlers>>>,
    sender: &LocalSender<UpMsg>,
    bvid: &str,
) -> CardHandlers {
    let mut m = cache.lock().unwrap();
    // 死键清理：投稿列表随分页/排序切换不断累积 bvid，只增不减即泄漏。超阈值
    // 整体清空（最多重建一屏回调），代价远低于维护 LRU，也避免在渲染路径上反复
    // 收集活跃键集合（首页那套精细清理是必要的，因为首页卡片常驻）。
    if m.len() > 600 {
        m.clear();
    }
    if let Some(h) = m.get(bvid) {
        return h.clone();
    }
    let id = bvid.to_string();
    // 每个闭包各 clone 一份 bvid 再移入：直接移入 `id` 会让后续 `entered` 闭包
    // 无 `id` 可用（Fn 闭包不能把捕获值按值吃掉）。
    let id_tap = id.clone();
    let hset = sender.clone();
    let id_enter = id.clone();
    // 回调元组的字段顺序由 `crate::ui::card::handlers` 统一（点击 / 进入 / 退出）
    let h = handlers(
        move || request_player(id_tap.clone()),
        move || {
            let _ = hset.send(UpMsg::SetHover(Some(id_enter.clone())));
        },
        {
            let hset = sender.clone();
            move || {
                let _ = hset.send(UpMsg::SetHover(None));
            }
        },
    );
    m.insert(bvid.to_string(), h.clone());
    h
}

/// 合集卡片回调构造（按 `coll-{id}` 缓存复用）。
///
/// 首次遇到某合集时构建三个稳定 `Callback`（tapped 展开该合集、enter/exit 写
/// `coll_hover` 稳定键），之后复用同一 Rc（Callback 的 PartialEq = Rc::ptr_eq 或
/// identity 相等）→ 省掉每帧的闭包构造与 `SetRoutedCallback` 表替换。
fn coll_card_handlers(
    cache: &Arc<Mutex<HashMap<String, CardHandlers>>>,
    sender: &LocalSender<UpMsg>,
    c: &UpCollection,
) -> CardHandlers {
    let mut m = cache.lock().unwrap();
    if m.len() > 300 {
        m.clear();
    }
    let key = format!("coll-{}", c.id);
    if let Some(h) = m.get(&key) {
        return h.clone();
    }
    // Callback 是 Fn，必须 clone 而非把捕获值按值移入（否则退化为 FnOnce）。
    let s1 = sender.clone();
    let cobj = c.clone();
    let s2 = sender.clone();
    let key2 = key.clone();
    let s3 = sender.clone();
    // 回调元组的字段顺序由 `crate::ui::card::handlers` 统一（点击 / 进入 / 退出）
    let h = handlers(
        move || {
            let _ = s1.send(UpMsg::OpenCollection(cobj.clone()));
        },
        move || {
            let _ = s2.send(UpMsg::SetCollHover(Some(key2.clone())));
        },
        move || {
            let _ = s3.send(UpMsg::SetCollHover(None));
        },
    );
    m.insert(key, h.clone());
    h
}

/// 合集/系列卡片（📁 封面 + 名称（2行截断）+ 视频数；点击展开该合集视频列表）。
///
/// 事件回调由调用方按 `coll-{id}` 缓存为稳定 `Callback`；hover 高亮靠 `hovered`
/// 参数（调用方用稳定键比较得出，不依赖列表位置）；稳定 key 由 `card_grid` 的
/// `keyed_children` 提供（新版无 `.with_key`）。
fn collection_card(c: &UpCollection, cover_h: f64, hovered: bool, handlers: CardHandlers) -> View {
    let cover_uri = display_uri(&c.cover);
    let cover: View = Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0x1F,
                    g: 0x1F,
                    b: 0x24,
                })
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(StackPanel::new()),
            // `source` 返回 Result（URI 校验）：失败退化为灰底占位；`decode_width(320)`
            // 限制解码宽度（卡片宽约 260px），避免按原始分辨率整图解码。
            Image::new()
                .source(cover_uri)
                .unwrap_or_else(|_| Image::new())
                .decode_width(320)
                .stretch(Stretch::UniformToFill)
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch),
            Border::new()
                .background(Color {
                    a: 150,
                    r: 0,
                    g: 0,
                    b: 0,
                })
                .corner_radius(4.0)
                .padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                .margin(6.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Bottom)
                .content(
                    kit::caption(format!("{} 个", fmt_count(c.total))).foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    }),
                ),
        )).into();
    let (tapped, entered, exited) = handlers;
    Border::new()
        .corner_radius(10.0)
        .background(kit::card_bg())
        .border_brush(if hovered {
            kit::accent()
        } else {
            kit::card_border()
        })
        .border_thickness(Thickness::uniform(1.0))
        // hover「激活动画」：与投稿卡、首页/直播/我的卡同一套（同源见
        // [`CardHover::hover_lift`]：上浮量、缩放倍率、补间时长都出自 ui/card.rs）。
        .hover_lift(hovered)
        // `on_tapped`（Tapped 路由事件）承接缓存的 `Callback<()>`。
        // `on_pointer_exited` 的载荷是 `PointerEventInfo`，而缓存的 handler 第三项是
        // `Callback<()>`（形状与首页共用的 `CardHandlers` 一致），故用一个转发闭包
        // 转成无参调用——该闭包**每次渲染都是新的**，所以这一项（exited 的转发）
        // 每次渲染都会重新下发一次 `SetRoutedCallback`；只有前两项（缓存的
        // `Callback` 实例）能命中 `Rc::ptr_eq` 而省掉这一步。这里的转发闭包是
        // 形状适配的必需代价，不是为了"跳过 diff"（reactor 没有该机制）。
        .on_tapped(move || {
            tapped.call(());
        })
        .on_pointer_entered(entered)
        .on_pointer_exited(move |_info: PointerEventInfo| {
            exited.call(());
        })
        .content(
            // 卡片内边距由 `StackPanel::padding` 承担（旧
            // `vstack((..)).spacing(8.0).padding(12.0)`），不再额外套一层 Border。
            StackPanel::new().spacing(8.0).margin(12.0).children((
                Border::new().corner_radius(8.0).content(cover),
                kit::text_block(&c.name)
                    .font_size(14.0)
                    .font_weight(FontWeight::BOLD)
                    .text_wrapping(TextWrapping::Wrap)
                    .max_lines(2)
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .foreground(if hovered {
                        kit::accent()
                    } else {
                        kit::text_primary()
                    }),
                kit::caption(format!(
                    "{} · {}个视频",
                    if c.is_season { "合集" } else { "系列" },
                    fmt_count(c.total)
                ))
                .foreground(kit::text_secondary()),
            )),
        ).into()
}

/// UP 主投稿视频卡片（封面 + 时长角标 + 标题 + 播放量/发布时间；点击打开播放）。
///
/// `handlers` 由调用方按 bvid 缓存为稳定 `Callback`：重渲染时省掉每张卡的闭包
/// 构造与 `SetRoutedCallback` 表替换（**不是**"跳过 diff"——reactor 没有
/// `can_skip_update` 这类机制，组件收到消息仍全量 reconcile）。稳定 key（bvid）由 `card_grid` 的
/// `keyed_children` 提供（新版无 `.with_key`）。
fn up_video_card(v: &UpVideoItem, cover_h: f64, hovered: bool, handlers: CardHandlers) -> View {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let cover_uri = display_uri(&v.cover);
    let cover: View = Grid::new()
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0x1F,
                    g: 0x1F,
                    b: 0x24,
                })
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(StackPanel::new()),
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
                .content(kit::text_block(&v.length).font_size(11.0).foreground(white)),
        )).into();
    let cover = Border::new().corner_radius(8.0).content(cover);
    let meta = if v.created > 0 {
        format!(
            "{}播放 · {}",
            fmt_count(v.play),
            fmt_pub_relative(v.created)
        )
    } else {
        format!("{}播放", fmt_count(v.play))
    };
    let (tapped, entered, exited) = handlers;
    Border::new()
        .corner_radius(10.0)
        .background(kit::card_bg())
        .border_brush(if hovered {
            kit::accent()
        } else {
            kit::card_border()
        })
        .border_thickness(Thickness::uniform(1.0))
        // hover「激活动画」：同上（`CardHover::hover_lift`，同源）。
        .hover_lift(hovered)
        // `on_tapped`（Tapped 路由事件）承接缓存的 `Callback<()>`；`on_pointer_exited`
        // 带 `PointerEventInfo` 载荷，用转发闭包转成无参调用（同 `collection_card`）。
        .on_tapped(move || {
            tapped.call(());
        })
        .on_pointer_entered(entered)
        .on_pointer_exited(move |_info: PointerEventInfo| {
            exited.call(());
        })
        .content(
            // 内边距由 `StackPanel::padding` 承担（旧 `vstack((..)).padding(12.0)`）。
            StackPanel::new().spacing(10.0).margin(12.0).children((
                cover,
                // 文本区：固定高容器（等高化）
                StackPanel::new()
                    .spacing(6.0)
                    .height(76.0)
                    .vertical_alignment(VerticalAlignment::Top)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .children((
                        kit::text_block(&v.title)
                            .font_size(15.0)
                            .font_weight(FontWeight::BOLD)
                            .text_wrapping(TextWrapping::Wrap)
                            .max_lines(2)
                            .text_trimming(TextTrimming::CharacterEllipsis)
                            .foreground(if hovered {
                                kit::accent()
                            } else {
                                kit::text_primary()
                            }),
                        kit::text_block(meta)
                            .font_size(12.0)
                            .foreground(kit::text_secondary())
                            .text_wrapping(TextWrapping::Wrap)
                            .max_lines(1)
                            .text_trimming(TextTrimming::CharacterEllipsis),
                    )),
            )),
        ).into()
}

/// 动态卡**整卡点击**的稳定 `Callback`：视频动态 → 播放窗，图文/文字动态 →
/// 专栏阅读窗（用户反馈"动态点不开"）。
///
/// 为什么与 [`dyn_card_handlers`] 分开：那个回调是"打开评论区"，语义不同。混用会
/// 让"点卡片"跳评论区、"点评论按钮"跳播放窗。
///
/// 同样按动态 id 缓存成稳定 `Callback`（理由见 [`dyn_card_handlers`]：闭包跨渲染
/// 复用同一 `Rc`，省掉每帧重新下发 `SetRoutedCallback`）。缓存键加 `open-` 前缀，
/// 与评论区回调分开存，两种语义不会互相顶掉。
///
/// 返回 `None` = 这条动态没有可打开的目标（图文/文字动态没解析出 `opus_id`），
/// 调用方据此**不给整卡点击区**——宁可不可点，也不要点了没反应。
fn dyn_open_handler(
    cache: &Arc<Mutex<HashMap<String, Callback<()>>>>,
    d: &UpDynamic,
) -> Option<Callback<()>> {
    let key = format!("open-{}", d.id);
    let mut m = cache.lock().unwrap();
    // 死键清理：与 `dyn_card_handlers` 同一个 map、同一个阈值（两者共享缓存）。
    if m.len() > 600 {
        m.clear();
    }
    if let Some(cb) = m.get(&key) {
        return Some(cb.clone());
    }
    let cb: Callback<()> = match (&d.video, d.opus_id) {
        (Some(v), _) => {
            let bvid = v.bvid.clone();
            Callback::<()>::new(move |()| request_player(bvid.clone()))
        }
        (None, Some(cvid)) => {
            // 图文/文字动态的正文就是一篇专栏（`opus_id` 即 cvid），打开阅读窗。
            Callback::<()>::new(move |()| open_article_window(cvid))
        }
        // 既没视频也没专栏 → 这条动态点不开，不给点击区。
        (None, None) => return None,
    };
    m.insert(key, cb.clone());
    Some(cb)
}

/// 动态卡「评论 / 播放」入口回调构造（按动态 id 缓存复用）。
///
/// 与投稿卡 [`up_video_handlers`] 同款理由：闭包跨渲染复用同一 `Rc`
/// （`Callback` 的 `PartialEq` = `Rc::ptr_eq` 或 identity 相等），省掉每帧的
/// 闭包构造与 `SetRoutedCallback` 表替换。此前动态卡每次渲染都新建闭包，动态
/// Tab 长列表滚动明显更卡。（同样：这不是"跳过 diff"，reactor 无此机制。）
fn dyn_card_handlers(
    cache: &Arc<Mutex<HashMap<String, Callback<()>>>>,
    d: &UpDynamic,
) -> Callback<()> {
    let mut m = cache.lock().unwrap();
    // 死键清理：动态列表随分页不断累积 id，只增不减即泄漏；超阈值整体清空
    // （最多重建一屏回调），与投稿卡同样的取舍。
    if m.len() > 600 {
        m.clear();
    }
    if let Some(cb) = m.get(&d.id) {
        return cb.clone();
    }
    // 原 `comment_action` 的点击语义原样搬进闭包：视频动态 → 播放器评论区；
    // 图文/文字动态 → 独立评论窗口（ctype 11=图片 17=文字，oid=dynamic_id）。
    let vid = d.video.as_ref().map(|v| v.bvid.clone());
    let ctype = match d.kind {
        "图文" => 11i64,
        _ => 17i64,
    };
    let oid = d.id.parse::<i64>().unwrap_or(0);
    let excerpt = d.text.chars().take(24).collect::<String>();
    let cb = Callback::<()>::new(move |()| match &vid {
        Some(bvid) => request_player(bvid.clone()),
        None => open_dynamic_comments(ctype, oid, excerpt.clone()),
    });
    m.insert(d.id.clone(), cb.clone());
    cb
}

/// 动态卡片（PiliPlus 同款网格卡片）：头部（头像+昵称+时间·动作）→ 大封面
/// （时长/播放/弹幕叠加）→ 正文 → 配图 → 转发摘要 → 操作行（评论可点）。
///
/// `comment_tap` 由调用方按动态 id 缓存为稳定 `Callback`（见 [`dyn_card_handlers`]）。
///
/// `open_tap` 是**整卡点击**：视频动态 → 播放窗；图文/文字动态 → 专栏阅读窗
/// （用户反馈"动态点不开"）。取不到打开目标时给 `None`，此时整卡不可点——宁可
/// 不可点，也不要点了没反应。
fn dynamic_card(
    d: &UpDynamic,
    cover_h: f64,
    comment_tap: Callback<()>,
    open_tap: Option<Callback<()>>,
) -> View {
    let white = Color {
        a: 255,
        r: 0xFF,
        g: 0xFF,
        b: 0xFF,
    };
    let action = match d.kind {
        "视频" => "投稿了视频",
        "图文" => "发布了图文",
        "转发" => "转发了动态",
        _ => "发布了动态",
    };
    // ⚠️ 迁移：旧 `vstack(Vec<Element>)`（动态行数）→ keyed_children（顺序固定，
    // key 用行名）；stable key（动态 id）由 card_grid 提供。
    let mut rows: Vec<(String, View)> = vec![(
        "head".to_string(),
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                Border::new().corner_radius(18.0).content(
                    Image::new()
                        .source(display_uri(&d.avatar))
                        .unwrap_or_else(|_| Image::new())
                        // 头像显示 36px：只解码 72px（2x 余量），避免整图解码
                        .decode_width(72)
                        .stretch(Stretch::UniformToFill)
                        .width(36.0)
                        .height(36.0),
                ),
                StackPanel::new().spacing(1.0).children((
                    kit::text_block(&d.uname)
                        .font_size(13.0)
                        .font_weight(FontWeight::BOLD)
                        .foreground(kit::text_primary()),
                    kit::caption(format!("{} {action}", d.pub_time))
                        .foreground(kit::text_secondary()),
                )),
            ))
            .into(),
    )];
    if !d.text.is_empty() {
        rows.push((
            "text".to_string(),
            kit::text_block(&d.text)
                .font_size(13.5)
                .text_wrapping(TextWrapping::Wrap)
                .max_lines(3)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .foreground(kit::text_primary())
                .into(),
        ));
    }
    // 视频动态：大封面 + 信息条 + 标题（点击播放）
    if let Some(v) = &d.video {
        let cover_uri = display_uri(&v.cover);
        let cover: View = Grid::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((
                Border::new()
                    .background(Color {
                        a: 255,
                        r: 0x1F,
                        g: 0x1F,
                        b: 0x24,
                    })
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .content(StackPanel::new()),
                Image::new()
                    .source(cover_uri)
                    .unwrap_or_else(|_| Image::new())
                    // 大封面占满卡片宽（约 260px）：只解码 640px，避免整图解码
                    .decode_width(640)
                    .stretch(Stretch::UniformToFill)
                    .horizontal_alignment(HorizontalAlignment::Stretch),
                Border::new()
                    .background(Color {
                        a: 140,
                        r: 0,
                        g: 0,
                        b: 0,
                    })
                    .corner_radius(4.0)
                    .padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                    .margin(8.0)
                    .horizontal_alignment(HorizontalAlignment::Left)
                    .vertical_alignment(VerticalAlignment::Bottom)
                    .content(
                        kit::text_block(format!(
                            "{}  {}播放  {}弹幕",
                            v.length,
                            fmt_count(v.play),
                            fmt_count(v.danmaku)
                        ))
                        .font_size(11.0)
                        .foreground(white),
                    ),
                kit::text_block("▶")
                    .font_size(18.0)
                    .foreground(white)
                    .margin(10.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Bottom),
            )).into();
        rows.push((
            "cover".to_string(),
            Border::new()
                .height(cover_h)
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .content(Border::new().corner_radius(8.0).content(cover)).into(),
        ));
        rows.push((
            "title".to_string(),
            kit::text_block(&v.title)
                .font_size(13.5)
                .font_weight(FontWeight::BOLD)
                .text_wrapping(TextWrapping::Wrap)
                .max_lines(2)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .foreground(kit::text_primary())
                .into(),
        ));
    }
    // 配图（最多 3 张等宽一行，固定高度防塌缩）
    if !d.images.is_empty() {
        let imgs: Vec<(String, View)> = d
            .images
            .iter()
            .enumerate()
            .map(|(i, u)| {
                (
                    format!("img-{i}"),
                    Border::new()
                        .grid_column(i as i32)
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .content(
                            Border::new()
                                .corner_radius(6.0)
                                .horizontal_alignment(HorizontalAlignment::Stretch)
                                .content(
                                    Image::new()
                                        .source(display_uri(u))
                                        .unwrap_or_else(|_| Image::new())
                                        // 配图等高 150px、列宽约 86px：只解码 360px
                                        .decode_width(360)
                                        .stretch(Stretch::UniformToFill)
                                        .horizontal_alignment(HorizontalAlignment::Stretch)
                                        .vertical_alignment(VerticalAlignment::Stretch),
                                ),
                        )
                        .into(),
                )
            })
            .collect();
        let n = d.images.len().max(1);
        let img_grid: View = Grid::new()
            .columns(repeat_n(GridLength::STAR, n))
            .column_spacing(6.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(kit::keyed(imgs)).into();
        rows.push((
            "images".to_string(),
            Border::new().height(150.0).content(img_grid).into(),
        ));
    }
    // 转发摘要（引用块）
    if let Some(orig) = &d.orig_text {
        rows.push((
            "orig".to_string(),
            Border::new()
                .background(Color {
                    a: 24,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                })
                .corner_radius(6.0)
                .padding(10.0)
                // 旧 `.selectable()` 在新版是 `is_text_selection_enabled(true)`。
                .content(
                    kit::text_block(orig)
                        .font_size(12.5)
                        .text_wrapping(TextWrapping::Wrap)
                        .is_text_selection_enabled(true)
                        .foreground(kit::text_secondary()),
                ).into(),
        ));
    }
    // 操作行：转发 / 评论（可点） / 点赞（均分三列）
    let action_item = |icon: &str, label: &str| -> View {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .children((
                kit::text_block(icon)
                    .font_size(13.0)
                    .foreground(kit::text_secondary()),
                kit::caption(label).foreground(kit::text_secondary()),
            )).into()
    };
    // 评论入口：视频动态 → 播放器评论区；图文/文字 → 动态评论窗口。
    // 回调由调用方按动态 id 缓存复用（见 `dyn_card_handlers`），这里只做转发 ——
    // 每次渲染新建闭包会让这一项每帧都重新下发一次 `SetRoutedCallback`。
    let comment_action: View = Border::new()
        .grid_column(1)
        // `on_tapped`（Tapped 路由事件），同旧版 `on_tapped`。
        .on_tapped(move || {
            comment_tap.call(());
        })
        .content(action_item("💬", &fmt_count(d.comment))).into();
    let actions: Vec<(String, View)> = vec![
        (
            "share".to_string(),
            Border::new()
                .grid_column(0)
                .content(action_item("↗", "转发")).into(),
        ),
        ("comment".to_string(), comment_action),
        (
            "like".to_string(),
            Border::new()
                .grid_column(2)
                .content(action_item("👍", &fmt_count(d.like))).into(),
        ),
    ];
    rows.push((
        "actions".to_string(),
        Grid::new()
            .columns([GridLength::STAR, GridLength::STAR, GridLength::STAR])
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(kit::keyed(actions)).into(),
    ));
    // **整卡可点**（用户反馈"动态点不开"）：视频动态 → 播放窗，图文/文字动态 →
    // 专栏阅读窗。`on_tapped` 挂在最外层 Border 上——内部的评论/转发/赞各自是
    // 独立子 Border，Tapped 会先被命中最深的那个，事件不会"穿透"上来，所以三
    // 个操作行的点击不受影响。
    //
    // `open_tap` 是空回调（取不到打开目标）时**不挂** `on_tapped`：挂一个永远
    // 不响应的点击区，用户点了没反应只会以为界面卡了。
    let card = Border::new()
        .corner_radius(10.0)
        .background(kit::card_bg())
        .border_brush(kit::card_border())
        .border_thickness(Thickness::uniform(1.0))
        .horizontal_alignment(HorizontalAlignment::Stretch);
    // 卡片内边距由 `StackPanel::padding` 承担（旧
    // `vstack(rows).spacing(8.0).padding(14.0)`）。
    let inner: View = StackPanel::new()
        .spacing(8.0)
        .margin(14.0)
        .keyed_children(kit::keyed(rows))
        .into();
    // `on_tapped` 定义在 `Into<View>` 的扩展上：**必须在 `content()` 之前**调用，
    // `content()` 已经把 `Border` 变成 `View`，再链就找不到这个方法了。
    //
    // `open_tap = None`（没解析出可打开的目标）→ 不挂 `on_tapped`：挂一个永远不
    // 响应的点击区，用户点了没反应只会以为界面卡了。
    match open_tap {
        Some(cb) => card
            .on_tapped(move || {
                // `Callback::call` 返回 `bool`（是否已派发），但 `on_tapped` 要
                // `()` —— 显式丢弃，否则闭包返回类型不匹配。
                let _ = cb.call(());
            })
            .content(inner).into(),
        None => card.content(inner).into(),
    }
}

/// 发布时间相对化：刚刚 / N分钟前 / N小时前 / N天前 / YYYY-MM-DD（完整年月日）
fn fmt_pub_relative(secs: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let diff = now.saturating_sub(secs);
    if diff < 60 {
        return "刚刚".into();
    }
    if diff < 3600 {
        return format!("{}分钟前", diff / 60);
    }
    if diff < 86_400 {
        return format!("{}小时前", diff / 3600);
    }
    if diff < 7 * 86_400 {
        return format!("{}天前", diff / 86_400);
    }
    let ts = Timestamp::from_second(secs as i64)
        .unwrap_or_else(|_| Timestamp::from_second(0).expect("epoch"));
    let z = ts.to_zoned(TimeZone::system());
    format!(
        "{}-{:02}-{:02}",
        z.date().year(),
        z.date().month() as u32,
        z.date().day() as u32
    )
}

// ===================== 动态评论窗口 =====================

/// 动态评论窗口组件输入（`Clone + PartialEq + 'static`）。
#[derive(Clone, PartialEq)]
pub struct DynamicCommentsInput {
    /// 11=图片动态 17=文字动态（B 站评论 type）
    pub ctype: i64,
    /// dynamic_id
    pub oid: i64,
    /// 动态正文摘要（窗口标题 + 头部提示）
    pub excerpt: String,
}

/// 一次评论分页结果（后台线程搬回 UI 线程的最小集合）。
#[derive(Clone)]
struct CommentBatch {
    items: Vec<CommentItem>,
    total: u64,
    next: Option<String>,
    is_end: bool,
}

/// 动态评论窗口组件：原 `dynamic_comments_view` 里的 hook 状态集中在此。
pub struct DynamicCommentsWindow {
    input: DynamicCommentsInput,
    comments: Arc<Mutex<Vec<CommentItem>>>,
    cursor: Arc<Mutex<Option<String>>>,
    is_end: Arc<AtomicBool>,
    total: Arc<Mutex<u64>>,
    loading: bool,
    /// 已成功加载过第一页（决定空态文案是"还没有评论"还是提示加载）
    loaded: bool,
    /// 加载失败信息（首拉）。只把 `loading` 放下来是不够的：列表为空时会渲染成
    /// "还没有评论"，等于把接口错误伪装成"这条动态真没人评论"。
    error: Option<String>,
    /// 翻页（加载更多）失败信息：列表非空时只在尾部提示，不替换已加载的评论。
    more_error: Option<String>,
    /// 评论列表 `ScrollViewer` 的引用（同 `UpWindow::viewer`）：`view` 的
    /// `use_effect` 用它注册 `observe_scroll_offsets`，滚动触底（提前 450px）
    /// 发 `DynCmtMsg::LoadMore`（旧版 `on_view_changed` 的等价物）。
    viewer: ElementRef<ScrollViewer>,
    /// 滚动分页的触发去重状态（语义同 [`UpWindow::scroll_armed`]）：`.0` 近底
    /// 上升沿；`.1` 上次欠填补拉时的内容高度（内容变了才允许再补一页）。
    scroll_armed: Rc<Cell<(bool, f64)>>,
}

/// 动态评论组件消息（需 `Send`：`spawn_background` 要求）。
#[derive(Clone)]
pub enum DynCmtMsg {
    /// 外观已变更：重绘一次，`view()` 自己重新读外观。
    AppearanceChanged,
    /// 第一页加载完成
    FirstLoaded(Result<CommentBatch, String>),
    /// 下一页加载完成
    MoreLoaded(Result<CommentBatch, String>),
    /// 「加载更多」（滚动触底自动触发，或点底部兜底按钮）
    LoadMore,
    /// 加载失败后的重试：从第一页重来（列表 / 游标 / 到底标志由
    /// `FirstLoaded(Ok)` 的成功分支整体重置）
    Retry,
    /// 翻页失败后的重试：重拉同一游标段（已加载评论保留）。
    /// 与滚动自动触发的 `LoadMore` 分开：失败态下 `LoadMore` 会被闸门挡住。
    RetryMore,
}

impl DynamicCommentsWindow {
    /// 拉第一页（游标 None；后台线程）
    fn spawn_first(&self, cx: &ComponentContext<Self>) {
        let ctype = self.input.ctype;
        let oid = self.input.oid;
        cx.spawn_background(move |_cancel| {
            DynCmtMsg::FirstLoaded(fetch_comments(ctype, oid, None))
        });
    }

    /// 拉下一页（游标 offset；后台线程）
    fn spawn_more(&self, cx: &ComponentContext<Self>) {
        let ctype = self.input.ctype;
        let oid = self.input.oid;
        let offset = self.cursor.lock().unwrap().clone();
        cx.spawn_background(move |_cancel| {
            DynCmtMsg::MoreLoaded(fetch_comments(ctype, oid, offset))
        });
    }
}

/// 拉取一页评论并整理为 [`CommentBatch`]。
fn fetch_comments(ctype: i64, oid: i64, offset: Option<String>) -> Result<CommentBatch, String> {
    match list_typed(ctype, oid, true, offset) {
        Ok(p) => {
            let is_end = p.is_end || p.items.is_empty();
            Ok(CommentBatch {
                items: p.items,
                total: p.total,
                next: p.next_offset,
                is_end,
            })
        }
        Err(e) => Err(e),
    }
}

impl Component for DynamicCommentsWindow {
    type Input = DynamicCommentsInput;
    type Message = DynCmtMsg;

    fn create(input: &DynamicCommentsInput, cx: &ComponentContext<Self>) -> Self {
        // 外观变更广播：设置页改完，靠这条消息把本窗口叫醒重绘。
        //
        // 存活判据用 `is_alive()`，**不能**用 `send()` 的返回值（队列满时它
        // 也返回 `false`，那时窗口还活着）。详见
        // `prefs::appearance::subscribe_checked` 的注释。
        let appearance_tx = cx.sender();
        // ⚠️ 迁移：新版 `LocalSender` 没有 `is_alive()`（无法区分"接收方没了"与
// "队列瞬时占满"），按发送结果判定存活。
        subscribe_checked(move || appearance_tx.send(DynCmtMsg::AppearanceChanged));
        let win = Self {
            input: input.clone(),
            comments: Arc::new(Mutex::new(Vec::new())),
            cursor: Arc::new(Mutex::new(None)),
            is_end: Arc::new(AtomicBool::new(false)),
            total: Arc::new(Mutex::new(0)),
            loading: true,
            loaded: false,
            error: None,
            more_error: None,
            viewer: ElementRef::new(),
            scroll_armed: Rc::new(Cell::new((false, f64::NAN))),
        };
        // 初始第一页（原 load_req effect）
        win.spawn_first(cx);
        win
    }

    fn update(&mut self, m: DynCmtMsg, cx: &ComponentContext<Self>) {
        match m {
            DynCmtMsg::AppearanceChanged => {}
            DynCmtMsg::FirstLoaded(Ok(b)) => {
                let mut list = b.items;
                cap_truncate(&mut list, UP_COMMENT_CAP);
                let capped = list.len() >= UP_COMMENT_CAP;
                *self.comments.lock().unwrap() = list;
                *self.total.lock().unwrap() = b.total;
                *self.cursor.lock().unwrap() = b.next;
                self.is_end.store(b.is_end || capped, Ordering::Relaxed);
                self.error = None;
                self.more_error = None;
                self.loading = false;
                self.loaded = true;
            }
            // 首拉失败：记进错误槽（渲染侧据此给错误框 + 重试），不再落进"还没有评论"
            DynCmtMsg::FirstLoaded(Err(e)) => {
                self.error = Some(e);
                self.loading = false;
                self.loaded = true;
            }
            DynCmtMsg::MoreLoaded(Ok(b)) => {
                let capped = {
                    let mut list = self.comments.lock().unwrap();
                    list.extend(b.items);
                    // 到上限就截尾（不动已加载的前缀，见 UP_COMMENT_CAP）
                    cap_truncate(&mut list, UP_COMMENT_CAP);
                    list.len() >= UP_COMMENT_CAP
                };
                // 上限与接口的 is_end 同样都表示"别再翻"；到顶时把游标也清掉，
                // 免得触底观察在重挂后照旧游标再发一页。
                *self.cursor.lock().unwrap() = if capped { None } else { b.next };
                self.is_end.store(b.is_end || capped, Ordering::Relaxed);
                self.more_error = None;
                self.loading = false;
            }
            // 翻页失败只记翻页槽：写 `error` 会把已加载的评论整片替换成错误框
            DynCmtMsg::MoreLoaded(Err(e)) => {
                self.more_error = Some(e);
                self.loading = false;
            }
            DynCmtMsg::LoadMore => {
                if self.loading || self.is_end.load(Ordering::Relaxed) || self.more_error.is_some()
                {
                    return; // 上次翻页失败：等用户点「重试」，避免滚动观察反复自动重放
                }
                // 已达内存上限：视同到底并停发请求（见 UP_COMMENT_CAP）
                if self.comments.lock().unwrap().len() >= UP_COMMENT_CAP {
                    self.is_end.store(true, Ordering::Relaxed);
                    return;
                }
                self.loading = true;
                self.spawn_more(cx);
            }
            // 首拉重试：从第一页重来（列表 / 游标 / 到底标志由 `FirstLoaded(Ok)` 重置）
            DynCmtMsg::Retry => {
                if self.loading {
                    return;
                }
                self.error = None;
                self.loading = true;
                self.spawn_first(cx);
            }
            // 翻页重试：游标未推进，重拉同一段，已加载评论保留。
            DynCmtMsg::RetryMore => {
                if self.loading {
                    return;
                }
                // 同 `LoadMore`：上限是不可绕过的（否则重试能一直把列表顶上去）
                if self.comments.lock().unwrap().len() >= UP_COMMENT_CAP {
                    self.is_end.store(true, Ordering::Relaxed);
                    self.more_error = None;
                    return;
                }
                self.more_error = None;
                self.loading = true;
                self.spawn_more(cx);
            }
        }
    }

    fn view(&self, _input: &DynamicCommentsInput, cx: &mut ViewContext<Self>) -> View {
        dynamic_comments_view(self, cx)
    }
}

/// 动态评论列表渲染（纯渲染 + 事件入队；状态由 [`DynamicCommentsWindow`] 持有）。
///
/// ⚠️ 迁移：原 `fn dynamic_comments_view(cx: &mut RenderCx, ctype, oid, excerpt)` 的
/// hook 状态搬到组件；滚动触底分页由 `ElementRef<ScrollViewer>` +
/// `observe_scroll_offsets` 重建（见本函数末尾的 `use_effect`）。
fn dynamic_comments_view(
    win: &DynamicCommentsWindow,
    cx: &mut ViewContext<DynamicCommentsWindow>,
) -> View {
    cx.window_title(format!(
        "动态评论 · {}…",
        win.input.excerpt.chars().take(12).collect::<String>()
    ));
    cx.window_visuals(get().apply(WindowVisuals::new().client_size(560.0, 720.0)));

    let sender = cx.sender();

    // 渲染路径持锁借用（不 clone 整表）
    let items = win.comments.lock().unwrap();
    let total_val = *win.total.lock().unwrap();
    let is_end_val = win.is_end.load(Ordering::Relaxed);
    let loading = win.loading;

    let header: View = StackPanel::new()
        .spacing(4.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .children((
            kit::text_block(format!("评论 · {}", fmt_count(total_val)))
                .font_size(15.0)
                .font_weight(FontWeight::BOLD)
                .foreground(kit::text_primary()),
            kit::caption(format!("动态：{}…", win.input.excerpt)).foreground(kit::text_secondary()),
        )).into();

    let body: View = if loading && items.is_empty() {
        StackPanel::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((ProgressRing::new()
                .is_active(true)
                .is_indeterminate(true)
                .width(36.0)
                .height(36.0),)).into()
    } else if let Some(e) = win.error.as_ref() {
        // 首拉失败：给错误框 + 重试，而不是"还没有评论"（后者会把接口错误伪装成
        // "这条动态真没人评论"）。
        error_box(e, {
            let s = sender.clone();
            move || {
                let _ = s.send(DynCmtMsg::Retry);
            }
        })
    } else if items.is_empty() {
        StackPanel::new()
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((kit::caption("还没有评论").foreground(kit::text_secondary()),)).into()
    } else {
        let rows: Vec<(String, View)> = items
            .iter()
            .enumerate()
            .map(|(i, c)| {
                // 索引后缀 = 防崩兜底（运行期重复 key 会让 reactor 直接
                // `exit_ui_thread()` 退出整个应用）；评论分页在滚动期间被插入新
                // 评论时可能与已加载页重叠，数据侧不做去重（顺序敏感），靠这里兜底。
                (format!("{}-{i}", c.rpid), comment_row(c))
            })
            .collect();
        let list = StackPanel::new()
            .spacing(0.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .keyed_children(kit::keyed(rows));
        // 翻页失败只在尾部提示（已加载评论保留），重试重拉同一游标段。
        let footer: View = if let Some(e) = win.more_error.as_ref() {
            error_box(e, {
                let s = sender.clone();
                move || {
                    let _ = s.send(DynCmtMsg::RetryMore);
                }
            })
        } else {
            load_footer(loading, is_end_val, items.len() >= UP_COMMENT_CAP)
        };
        StackPanel::new()
            .spacing(8.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((list, footer)).into()
    };

    // 滚动触底（提前 450px）自动加载下一页：旧版 `scroller.on_view_changed` 的
    // 等价实现。`observe_scroll_offsets` 的观察注册进 `use_effect`；dep 是
    // "会改变判据的值"（`is_end` / `loading`），触发去重靠回调内的
    // `DynamicCommentsWindow::scroll_armed`（近底上升沿 + 欠填补拉）——
    // 详见该字段的说明。
    let scroller = ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Visible)
        .content(StackPanel::new().spacing(12.0).children((header, body)));
    // 动态评论滚动触底分页 —— **已移除**（同 `UpWindow`：本版界面库无法观察
    // 滚动位置，`ScrollViewer` 既没有 `element_ref` 也没有滚动事件）。

    // 外层内边距：新版 `Grid` 没有 `padding`（`Border` / `StackPanel` 才有），
    // 故由外层 Border 承担（旧实现是 `grid(..).padding(16.0)`）。
    Border::new().padding(16.0).content(
        Grid::new()
            .rows([GridLength::STAR])
            .columns([GridLength::STAR])
            .children((scroller,)),
    ).into()
}

/// 单条一级评论行（头像 + 昵称·时间 + 正文 + 点赞）。
fn comment_row(c: &CommentItem) -> View {
    Border::new()
        .padding(Thickness::new(0.0, 8.0, 0.0, 8.0))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .content(
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(8.0)
                .children((
                    Image::new()
                        .source(display_uri(&c.avatar))
                        .unwrap_or_else(|_| Image::new())
                        // 头像显示 32px：只解码 72px（2x 余量），避免整图解码
                        .decode_width(72)
                        .stretch(Stretch::UniformToFill)
                        .width(32.0)
                        .height(32.0),
                    StackPanel::new().spacing(3.0).grid_column(1).children((
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(8.0)
                            .children((
                                kit::text_block(&c.uname)
                                    .font_size(12.0)
                                    .font_weight(FontWeight::BOLD)
                                    .foreground(kit::text_primary()),
                                kit::caption(fmt_pub_relative(c.ctime.max(0) as u64))
                                    .foreground(kit::text_secondary()),
                            )),
                        // 旧 `.selectable()` → 新版 `is_text_selection_enabled(true)`。
                        kit::text_block(&c.message)
                            .font_size(13.0)
                            .text_wrapping(TextWrapping::Wrap)
                            .is_text_selection_enabled(true)
                            .foreground(kit::text_primary()),
                        kit::caption(format!("👍 {}", fmt_count(c.like.max(0) as u64)))
                            .foreground(kit::text_secondary()),
                    )),
                )),
        ).into()
}
