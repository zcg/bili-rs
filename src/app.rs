//! 应用外壳 + 页面路由
//!
//! 主窗口只承载首页/我的/设置。视频详情与播放器在独立播放窗口
//! （player_window.rs，专用 UI 线程）——播放渲染不再拖累主窗口。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_reactor::*;

use crate::model::{
    CategorySearchItem, FavFolderModel, FavVideoModel, FeedItem, HistoryItemModel, LiveAreaTab,
    LiveRoomItem, SearchKind, ToViewItemModel,
};
use crate::window::player;
use crate::api;
use crate::api::auth::LoginUser;
use crate::ui;
use crate::ui::page::me::MeView;

/// 首页首屏合并拉取页数：瀑布流需要内容远超一屏才可滚动/分页。
/// 每页约 12 条，5 页 = 60 条（4 列下约 15 行，远超窗口高度）。
const HOME_FIRST_PAGES: u32 = 5;

/// 首页列表保留上限（滑动窗口）：滚动分页超过该数丢弃最旧，防止 FeedItem
/// 无限堆积 + 瀑布流卡片全量常驻内存（用户反馈 240 条看不完、内存大）。
/// 90 ≈ 3-4 屏（4 列约 24 行），"最新的一屏多"量级；想继续看新内容 → 回顶
/// 下拉刷新（PiliPlus 式刷新会把新推荐整体置顶）。与刷新路径的旧内容 50 上限
/// 同量级。
const FEED_PAGE_CAP: usize = 90;

/// 触底分页的预取边距（DIP）：滚动位置距内容底部不足该距离时就提前拉下一页，
/// 用户滑到底时数据已就位（滚动不再"停一下"）。≈ 一屏高度。
const FEED_PREFETCH_MARGIN: f64 = 600.0;

/// 直播分区列表的触底预取边距（DIP），语义同 `FEED_PREFETCH_MARGIN`。
const LIVE_PREFETCH_MARGIN: f64 = 600.0;

/// 搜索结果列表保留上限：到顶就停止追加（**不从头部丢弃** —— 丢弃会让列表顶部
/// 内容凭空消失、内容高度抖动，进而把触底判据反复打真、`search_page` 失控冲到
/// 末页）。语义与首页 `FEED_PAGE_CAP` 的"到顶不再请求"一致。
const SEARCH_MAX_ITEMS: usize = 300;

/// 搜索结果列表的触底预取边距（DIP），语义同 `FEED_PREFETCH_MARGIN`。
const SEARCH_PREFETCH_MARGIN: f64 = 400.0;

/// 「我的」页历史记录列表保留上限。
///
/// 历史是**游标分页**、可以一直往下拉，而每项含 bvid / 标题 / 封面 / UP 名等
/// 多个 String——不设限的话列表随翻页无界增长（应用有"常驻 200~300MB"的内存
/// 硬指标）。语义与 `SEARCH_MAX_ITEMS` 一致：到顶**不再追加**，而不是从头部
/// 丢弃（丢弃会让列表顶部内容凭空消失、内容高度抖动，反过来把触底判据反复
/// 打真）。
const ME_HISTORY_CAP: usize = 3000;

/// 根组件周期 tick 间隔（ms）：消费开窗总线 + 兜底唤醒重渲染。
///
/// 新版 reactor 没有"全局事件循环回调"，`open_window` 又只能在组件生命周期
/// 调用里发起，因此根组件用一条 `set_timeout` 自唤醒链做轮询。窗口打开延迟
/// 上限 = 本值；封面缓存完成信号的最坏可见延迟同值。链上每拍只做两次
/// 原子读 + 一次（通常为空的）队列 drain。
const TICK_PERIOD_MS: u64 = 120;

/// resize 去抖窗口（ms）：旧 `DispatcherTimer::new_one_shot(250ms)` 的等价物。
/// 拖拽/最大化还原时 SizeChanged 每帧触发 → 每帧重算 content_w → cols/col_w/
/// cover_height 全变 → 卡片在列间全量重排 + 封面高度重设 + 布局，掉帧到十几帧。
/// 因此停顿 250ms 后才一次性提交新尺寸。
const RESIZE_DEBOUNCE_MS: u64 = 250;

/// 封面缓存完成标志（跨线程）：`img_cache::ensure_cached_with` 的 `on_done`
/// 在后台线程执行、且晚于发起它的 `spawn_background` 任务返回，唯一能回到 UI
/// 线程的通道（任务返回消息）已经用掉了 → 置本标志，由根组件 tick 消费并触发
/// 一次重渲染（等价旧 `cover_trigger.fire(|| Ok(()))`：home_ui 重读
/// `img_cache::local_uri` 命中的 file:// URI）。
/// `true` = 有封面刚落盘，UI 值得重渲染一次。
static COVER_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 标记"封面已落盘"（后台线程调用；只做一次原子写，无锁无分配）。
fn mark_cover_ready() {
    COVER_READY.store(true, Ordering::Relaxed);
}

// ===================== 性能测量（resize 卡顿定位）=====================
// view() 每次发布累计构建耗时，每秒输出一行 [perf]：构建平均耗时 +
// 每秒发布次数。resize 拖拽时 SizeChanged 每帧触发重发布 → 次数暴涨、
// 平均耗时反映 View 树构建成本；若构建快但窗口仍卡，则卡在 reconciler/
// WinUI 布局（数据会给出方向）。
static RENDER_ELAPSED_NS: AtomicU64 = AtomicU64::new(0);
static RENDER_COUNT: AtomicU64 = AtomicU64::new(0);
static RENDER_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
/// 首页负载测量节流（每秒一行：卡片数 + 列布局）
static HOME_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
/// UI 发布次数统计（MAIN_UI_FRAMES 差分 ≈ 每秒重发布次数）
static UI_FRAMES_LAST: AtomicU64 = AtomicU64::new(0);
/// 帧间隔测量：在 view 开头记录两次发布的间隔，取每秒最大值
/// （旧版由 `on_rendering` 逐帧回调提供真实合成帧号，见 view 开头的 TODO(恢复)）
static FRAME_GAP_MAX_MS: AtomicU64 = AtomicU64::new(0);
static FRAME_GAP_SUM_MS: AtomicU64 = AtomicU64::new(0);
static FRAME_GAP_COUNT: AtomicU64 = AtomicU64::new(0);
static FRAME_GAP_PREV_MS: AtomicU64 = AtomicU64::new(0);

/// RAII：app() 开头创建，返回时（含提前 return）累计 render 构建耗时。
struct RenderPerfGuard(Instant);
impl RenderPerfGuard {
    fn new() -> Self {
        Self(Instant::now())
    }
}
impl Drop for RenderPerfGuard {
    fn drop(&mut self) {
        RENDER_ELAPSED_NS.fetch_add(self.0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        RENDER_COUNT.fetch_add(1, Ordering::Relaxed);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let last = RENDER_LOG_AT_MS.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last) >= 1000 {
            RENDER_LOG_AT_MS.store(now_ms, Ordering::Relaxed);
            let total_ns = RENDER_ELAPSED_NS.swap(0, Ordering::Relaxed);
            let n = RENDER_COUNT.swap(0, Ordering::Relaxed);
            if n > 0 {
                // UI 发布率 + 发布间隔（由 view 开头的计数/打点测量）
                let ui_frames = MAIN_UI_FRAMES.load(Ordering::Relaxed);
                let ui_fps =
                    ui_frames.saturating_sub(UI_FRAMES_LAST.swap(ui_frames, Ordering::Relaxed));
                let gap_max = FRAME_GAP_MAX_MS.swap(0, Ordering::Relaxed);
                let gap_sum = FRAME_GAP_SUM_MS.swap(0, Ordering::Relaxed);
                let gap_n = FRAME_GAP_COUNT.swap(0, Ordering::Relaxed);
                crate::core::diag::diag(format!(
                    "[perf] render {:.2}ms/帧 × {n}帧/s | UI {ui_fps} fps | 帧间隔 max {gap_max}ms avg {:.0}ms",
                    total_ns as f64 / n as f64 / 1e6,
                    if gap_n > 0 {
                        gap_sum as f64 / gap_n as f64
                    } else {
                        0.0
                    },
                ));
            }
        }
    }
}

/// 主窗口视觉声明：背景材质（持久化恢复）+ 初始客户区尺寸 + 窗口图标。
///
/// 旧启动参数 `App::new().title("Bili-rs").icon(extract_window_icon())
/// .inner_size_ratio(0.7, 0.7).backdrop(Backdrop::X)` 在新版被拆成"每次发布的
/// 窗口声明"（`cx.window_visuals(..)`），由本函数提供。
///
/// - 背景材质：`crate::prefs::theme::saved_window_backdrop()`（与播放/直播/UP 窗口同一
///   来源；设置页改完写盘，下一次发布即生效）。
/// - 初始尺寸：`WindowVisuals` 只接受绝对 `client_size`。
///   TODO(恢复): 旧 `inner_size_ratio(0.7, 0.7)` 是"显示器工作区 70%"的等比
///   尺寸，新版没有 ratio 参数 → 先给固定初值；要恢复等比，可按
///   `SystemParametersInfoW(SPI_GETWORKAREA)` 取工作区后乘 0.7 再 `client_size`。
/// - 图标：`WindowVisuals::icon` 只收编译期 `&'static str`，而旧
///   `extract_window_icon()` 是运行时把内嵌 .ico 解到 %TEMP% 的动态路径。
///   TODO(恢复): 需要主窗口图标时，把解包路径缓存进 `OnceLock<&'static str>`
///   （`Box::leak`）后传给 `.icon(..)`；任务栏当前用 exe 资源图标
///   （build.rs 已把 resources/bilibili.ico 嵌进 exe）。
fn visuals_from_saved() -> WindowVisuals {
    crate::prefs::appearance::get().apply(WindowVisuals::new().client_size(1280.0, 800.0))
}

/// 搜索请求序号（丢弃过期响应的竞态防护，见 `spawn_search`）。
/// 模块级 static：原实现声明在 view 内部（effect 闭包同作用域），迁移后
/// 请求体搬进了 `Root::spawn_search`。
static SEARCH_REQ_SEQ: AtomicU64 = AtomicU64::new(0);

/// 页面路由（无 Detail——详情在独立播放窗口）
///
/// `pub(crate)`：`RootMsg::SetRoute(Route)` 要能被 crate 内引用
/// （`pub enum RootMsg` 的字段可见性不能高于其载荷类型，否则 rustc 报
/// "type `Route` is more private than the item"）。
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Route {
    Home,
    Search(String),
    Live,
    Me,
    Settings,
    /// 关于页（从设置底部进入；模仿 WinUI Gallery About 页）
    About,
}

/// 根组件消息。
///
/// 新版 reactor 没有 `SetState` / `MutationState`：事件回调只能排队消息，
/// `update` 改状态后由 reactor 自动重新 `view`。
///
/// - `Refresh` 等价旧 `use_mutation` 的 `trigger.fire(..)`——旧实现里 fire 的
///   语义就是「后台执行这段逻辑，完成后请求重渲染」；共享槽（`Arc<Mutex<_>>`）
///   由后台任务直接写，完成后投递 `Refresh` 让 UI 读到新值。
/// - 其余 `Set*` 变体一一对应旧 `use_state` 的 `.1.call(v)`。
#[derive(Clone)]
pub enum RootMsg {
    /// 通用重渲染信号（后台任务完成 / 共享槽更新）
    Refresh,
    /// 外观（材质 / 浓度 / 透明度 / 边框 / 圆角）已变更。
    ///
    /// 只做一件事：把版本号写回 state 触发重绘，`view()` 自己会重新读
    /// `crate::prefs::appearance::get()` 并发布新的 `window_visuals`。
    AppearanceChanged,
    SetRoute(Route),
    /// 导航栏 Pane 展开状态（`NavigationView::on_is_pane_open_changed` 回写）
    SetPaneOpen(bool),
    SetFeedPullVisible(bool),
    SetFeedScroll(f64),
    /// 首页 ScrollViewer 的滚动观察结果（`observe_scroll_offsets`）：滚动偏移 +
    /// 内容总高 + 视口高。同时驱动虚拟窗口 offset 与触底分页判定。
    FeedScroll(ScrollOffsets),
    SetSearchKeyword(String),
    /// 回到搜索首页（热搜榜 + 最近搜索）：清关键词 / 页码 / 错误，路由落回
    /// `Route::Search("")`。
    ///
    /// `ui::page::search.rs` 用"关键词是否为空"区分**搜索首页**与**结果页**，所以
    /// "回首页"这件事在数据侧等价于"关键词清空"——导航栏「搜索」入口走这条消息
    /// （旧实现把上次关键词塞进 `Route::Search(..)`，只要搜过一次就再也回不到
    /// 热搜/最近搜索）。结果页里那个"返回搜索首页"按钮也接这条消息（`Callback<()>`，
    /// 按钮在 search.rs 侧加）。
    SearchHome,
    SetSearchInput(String),
    SetSearchPage(u32),
    /// 搜索结果列表的滚动观察结果（偏移 + 内容高 + 视口高）：触底自动翻下一页。
    SearchScroll(ScrollOffsets),
    SetSearchKind(SearchKind),
    SetSearchHistoryCollapsed(bool),
    SetSearchHistoryBump(u32),
    SetLoginOpen(bool),
    SetLoggedIn(bool),
    SetLiveHover(Option<u64>),
    SetLiveCur(i32),
    /// 直播列表 ScrollViewer 的滚动观察结果（偏移 + 内容高 + 视口高）：
    /// 驱动虚拟窗口与分区 tab 的触底分页。
    LiveScroll(ScrollOffsets),
    SetHomeHover(Option<String>),
    SetSearchHover(Option<usize>),
    SetMeView(MeView),
    SetFavDetailReq(u32),
    SetMeHover(Option<String>),
    /// "我的"页 hover 索引（`me_ui` 的卡片高亮按索引）
    SetMeHoverIdx(Option<usize>),
    SetMeHistoryMore(u32),
    SetCdnTestRequest(u32),
    SetCdnVersion(u32),
    SetPreferQn(u64),
    SetAudioQn(u64),
    SetFeedModeState(u8),
    /// nav 接口结果回填（`LoadAccount` 的完成消息，原 `use_resource` 的返回值）
    SetMeAcct(Option<LoginUser>),

    // ===== 后台任务（旧 `trigger.fire(..)`）：启动 → 完成两条消息 =====
    /// 首页拉取（原 `feed_trigger.fire(..)`）
    FeedFire,
    /// 首页拉取完成：清忙槽 + 收起下拉刷新指示器（原 `feed_mutation` 的
    /// Success/Error + 那个 `d.complete()` 的 effect）
    FeedDone,
    /// 直播列表拉取（原 `live_trigger.fire(..)`）
    LiveFire,
    /// 直播拉取完成
    LiveDone,
    /// 直播父分区 tab 懒加载（原 `use_effect` 里直接同步拉，改走后台）
    LiveTabsLoad,
    /// 热搜词拉取（启动一次）
    HotLoad,
    /// 搜索请求（原 `search_trigger.fire(..)`）。
    ///
    /// payload 是 effect 触发时的快照：旧实现里这些值由 `use_effect` 的 deps
    /// 快照进闭包，`update` 侧读 `self.*` 会读到"后续消息已改过"的新值，
    /// 因此按旧语义把快照随消息带过来（`String`/`u32`/enum 都是 `Send`）。
    SearchRun {
        kw: String,
        page: u32,
        kind: SearchKind,
        replace: bool,
    },
    /// 搜索完成（成功/失败/过期丢弃都发它）：清忙槽 + 重渲染
    SearchDone,
    /// "我的"页数据拉取（历史 / 收藏夹 / 稍后再看，原 `me_trigger.fire(..)`）
    MeLoad,
    /// 历史记录"加载更多"（游标追加，原 `me_trigger.fire(..)`）
    MeHistoryMoreLoad,
    /// 收藏夹展开拉取（原 `me_trigger.fire(..)`）
    FavDetailLoad,
    /// "我的"页后台任务全部完成
    MeDone,
    /// CDN 测速（串行，原 `cdn_trigger.fire(..)`）
    CdnTest,
    /// CDN 测速完成
    CdnDone,
    /// 登录后拉一次 nav（原 `cx.use_resource(..)`）
    LoadAccount,
    /// 窗口尺寸变化（`cx.on_window_size` 事件）：resize 去抖计时的起点
    WindowResized,
    /// 去抖到点：提交 `pending_content_w` → `content_w_committed`
    CommitContentW,
    /// 周期 tick：消费开窗总线（`window_bus`）→ `cx.open_window(..)`。
    ///
    /// 新版 reactor 里 `open_window` 只在组件生命周期调用中可用，而开窗触发点
    /// 都是深层回调（卡片点击）→ 那些函数把请求投进 `window_bus`，根组件在
    /// tick 里取出并真正开窗。tick 同时兼作"后台线程写了共享槽，请重渲染"的
    /// 唤醒点：封面缓存完成回调（`img_cache::ensure_cached_with` 的 `on_done`）
    /// 在后台线程、且晚于 `spawn_background` 任务返回，只能靠 `COVER_READY`
    /// 标志 + 本 tick 轮询（等价旧 `cover_trigger.fire(|| Ok(()))`）。
    /// 收消息即触发一次 `view`（组件被标脏），因此无需额外状态变更。
    Tick,
}

/// 应用根组件：旧 `app(cx)` 根渲染函数的组件化。
///
/// 所有旧 `use_state(v)` 变成普通字段（view 里 `self.x.clone()` 取快照，
/// 写入改走 `RootMsg::Set*`）；所有旧 `use_ref(Arc::new(Mutex::new(v)))`
/// 原样变成 `Arc<Mutex<T>>` 字段（后台任务可直接写，写完整投 `Refresh`）。
pub struct Root {
    // ----- 旧 use_state（值字段）-----
    route: Route,
    /// 已应用的外观版本号（`crate::prefs::appearance::revision()`）。
    ///
    /// 只在 `RootMsg::AppearanceChanged` 时被写新值——reactor 靠"state 变了"
    /// 决定要不要重绘，所以必须有个真值在动。
    appearance_rev: u64,
    /// 导航栏（NavigationView）的 Pane 是否展开。
    ///
    /// `NavigationView.IsPaneOpen` 在 windows-reactor 里是**受控属性**
    /// （`controlled = "IsPaneOpenChanged"`）：宿主必须在每次渲染时声明它的值，
    /// 并用 `on_is_pane_open_changed` 把控件反馈的新值写回 state。官方范例见
    /// `crates/samples/reactor/gallery/src/shell.rs` 的
    /// `.is_pane_open(self.pane_open).on_is_pane_open_changed(..)`。
    /// 之前漏了这两行 → 点击汉堡按钮切换后 Pane 宽度已变、菜单项却停在紧凑
    /// 视觉（左侧一大片空白、只剩图标）。
    pane_open: bool,
    content_w_committed: Option<f64>,
    feed_pull_visible: bool,
    feed_scroll: f64,
    /// 首页 ScrollViewer 的引用（跨渲染稳定，`ElementRef` 由 reactor 在控件挂载时
    /// 发布绑定）：`Root::view` 的 `use_effect` 用它注册 `observe_scroll_offsets`，
    /// 滚动偏移 / 内容高 / 视口高经 `RootMsg::FeedScroll` 回到 `update` 驱动虚拟
    /// 窗口与触底分页。
    home_viewer: ElementRef<ScrollViewer>,
    search_keyword: String,
    search_input: String,
    search_page: u32,
    /// 搜索结果列表 ScrollViewer 的引用（注册滚动观察 → 触底自动翻页）
    search_viewer: ElementRef<ScrollViewer>,
    search_kind: SearchKind,
    search_history_collapsed: bool,
    search_history_bump: u32,
    login_open: bool,
    logged_in: bool,
    live_hover: Option<u64>,
    live_cur: i32,
    live_scroll: f64,
    /// 直播列表 ScrollViewer 的引用（同 `home_viewer`：注册滚动观察用）
    live_viewer: ElementRef<ScrollViewer>,
    home_hover: Option<String>,
    search_hover: Option<usize>,
    me_view: MeView,
    fav_detail_req: u32,
    me_hover: Option<String>,
    /// "我的"页 hover 索引：`ui::page::me::me_ui` 的卡片高亮按位置索引判定
    /// （`hover == Some(i)`），与上面的 bvid 版 `me_hover` 并存——旧内嵌空间
    /// 视图用 bvid（稳定标识），me_ui 入口用索引。
    me_hover_idx: Option<usize>,
    me_history_more: u32,
    cdn_test_request: u32,
    cdn_version: u32,
    prefer_qn: u64,
    audio_qn: u64,
    feed_mode_state: u8,

    // ----- 旧 use_ref（共享槽）-----
    feed: Arc<Mutex<Vec<FeedItem>>>,
    feed_error: Arc<Mutex<Option<String>>>,
    feed_break: Arc<Mutex<Option<usize>>>,
    feed_cursor: Arc<Mutex<(u32, u32)>>,
    feed_refresh: Arc<Mutex<bool>>,
    feed_break_time: Arc<Mutex<Option<String>>>,
    feed_init: Arc<Mutex<bool>>,
    /// 下拉刷新进行中槽位：`RefreshContainer` 手势触发时存事件自带的 deferral，
    /// 后台拉取完成后在 `FeedDone` 里 `complete()` 收回系统"刷新中"指示器。
    feed_pull: Arc<Mutex<Option<RefreshDeferral>>>,
    search_items: Arc<Mutex<Vec<CategorySearchItem>>>,
    search_total: Arc<Mutex<u64>>,
    search_error: Arc<Mutex<Option<String>>>,
    search_replace: Arc<Mutex<bool>>,
    search_hot: Arc<Mutex<Vec<(String, u64)>>>,
    live_rooms: Arc<Mutex<Vec<LiveRoomItem>>>,
    live_error: Arc<Mutex<Option<String>>>,
    live_init: Arc<Mutex<bool>>,
    live_tabs: Arc<Mutex<Vec<LiveAreaTab>>>,
    live_tabs_loaded: Arc<Mutex<bool>>,
    live_cur_ref: Arc<Mutex<i32>>,
    live_page: Arc<Mutex<u32>>,
    live_has_more: Arc<Mutex<bool>>,
    live_loading: Arc<Mutex<bool>>,
    live_handlers: Arc<Mutex<std::collections::HashMap<u64, ui::page::live::LiveHandlers>>>,
    home_handlers: Arc<Mutex<std::collections::HashMap<String, ui::page::home::CardHandlers>>>,
    me_folders: Arc<Mutex<Vec<FavFolderModel>>>,
    me_fav_videos: Arc<Mutex<Vec<FavVideoModel>>>,
    me_fav_cur: Arc<Mutex<(u64, String)>>,
    me_history: Arc<Mutex<Vec<HistoryItemModel>>>,
    me_history_max: Arc<Mutex<Option<u64>>>,
    me_toview: Arc<Mutex<Vec<ToViewItemModel>>>,
    me_error: Arc<Mutex<Option<String>>>,
    me_cur_view: Arc<Mutex<MeView>>,
    me_refresh: Arc<Mutex<u32>>,
    me_handlers: Arc<Mutex<std::collections::HashMap<String, ui::page::home::CardHandlers>>>,
    cdn_speeds: Arc<Mutex<Vec<(String, f64, f64)>>>,

    /// 窗口客户区尺寸（DIP）。旧 `cx.use_inner_size()` 已删除，改由
    /// `cx.on_window_size(..)` 事件写入本槽，view 每帧读快照。
    inner_size: Arc<Mutex<(f64, f64)>>,
    /// 窗口尺寸观察回调（`cx.on_window_size` 的声明值）：**必须在 `create`
    /// 里构造一次**，view 每帧 clone 同一份提交声明。
    ///
    /// 为什么不能每帧现场新建闭包：engine 判定"尺寸观察有没有变化"用的是
    /// `Callback::eq`（`Rc::ptr_eq` 或 identity 相等；`Callback::new` 出来的
    /// identity 是 None，见 element.rs 的 PartialEq / pump/turn.rs 的
    /// `window_size_matches`）。每帧新建 → 每帧都是新的 Rc → 永不相等 →
    /// 本组件恒不命中 `can_skip_update` 的局部发布快速通道，每次重渲染都退回
    /// "clone 整棵候选树 + 全量 reconcile"的慢路径。存字段后 clone 出来的是
    /// 同一个 Rc，`Rc::ptr_eq` 命中。
    window_size_cb: Callback<WindowSize>,

    // ----- 后台任务"忙"槽（旧 `MutationState::Loading` 的等价物）-----
    // 旧 `cx.use_mutation::<()>()` 的 `MutationState` 已删除：忙标记改由共享槽
    // 承载（后台线程在任务结束时清），`trigger` 由 `RootMsg::XxxDone` 取代。
    /// 首页拉取进行中
    feed_busy: Arc<Mutex<bool>>,
    /// 搜索请求进行中
    search_busy: Arc<Mutex<bool>>,
    /// 直播列表拉取进行中
    live_busy: Arc<Mutex<bool>>,
    /// "我的"页数据拉取进行中
    me_busy: Arc<Mutex<bool>>,
    /// CDN 测速进行中
    cdn_busy: Arc<Mutex<bool>>,

    /// "我的"页用户信息（原 `cx.use_resource(..)` 的返回值；`LoadAccount` 后台
    /// 拉 nav 后经 `SetMeAcct` 回填）。`None` = 未登录或尚未拉回。
    me_acct: Option<LoginUser>,

    // ----- 定时器（`ComponentTimer` 必须存字段：Drop 即 cancel）-----
    /// resize 去抖定时器：每次尺寸变化重启，停顿 250ms 后提交 content_w。
    /// 旧 `DispatcherTimer::new_one_shot` 的等价物（`ComponentContext::set_timeout`）。
    resize_timer: Option<ComponentTimer>,
    /// 去抖期间待提交的 content_w（最后一次尺寸对应的值）
    pending_content_w: Option<f64>,
    /// 根组件 tick 自唤醒链的定时器（消费开窗总线 + 兜底重渲染）。
    tick_timer: Option<ComponentTimer>,
}

/// 独立 FPS 覆盖层组件：内部持有 fps 状态 + 1s 计时器。
///
/// ⚠️ 已移除（2026-08）：任何 set_state 都触发全局 request_render →
/// `render_once_inner` 每次重新调用根渲染回调 app()（engine.rs），子组件
/// 隔离只保证「UI 更新收敛在子树」，拦不住「app() 函数体每秒重跑 + 全树
/// reconcile」。fps 的每秒 set_fps 成为搜索页持续重渲染的唯一来源，干扰
/// 微信输入法 TSF 组合。移除以做排除实验；如需 fps 显示，须走不触发
/// request_render 的通道（直接更新控件 Text，不经 reactor state）。
impl Component for Root {
    type Input = ();
    type Message = RootMsg;

    fn create(_input: &(), cx: &ComponentContext<Self>) -> Self {
        // 外观变更广播：设置页改完，靠这条消息把主窗口叫醒重绘。
        let appearance_tx = cx.sender();
        crate::prefs::appearance::subscribe(move || {
            let _ = appearance_tx.send(RootMsg::AppearanceChanged);
        });
        // 窗口尺寸观察回调：构造一次（捕获尺寸共享槽 + 消息发送器），
        // 见 `Root::window_size_cb` 字段说明——每帧新建闭包会让 engine 判定
        // "尺寸观察未变化"永久落空，整树 reconcile 白跑。
        let inner_size = Arc::new(Mutex::new((1280.0, 720.0)));
        let window_size_cb = {
            let size = inner_size.clone();
            let sender = cx.sender();
            Callback::<WindowSize>::new(move |ev: WindowSize| {
                *size.lock().unwrap() = (ev.width, ev.height);
                let _ = sender.send(RootMsg::WindowResized);
            })
        };
        let mut this = Self {
            route: Route::Home,
            appearance_rev: crate::prefs::appearance::revision(),
            pane_open: true,
            content_w_committed: None,
            feed_pull_visible: false,
            feed_scroll: 0.0,
            home_viewer: ElementRef::new(),
            search_keyword: String::new(),
            search_input: String::new(),
            search_page: 1,
            search_viewer: ElementRef::new(),
            search_kind: SearchKind::Video,
            search_history_collapsed: false,
            search_history_bump: 0,
            login_open: false,
            logged_in: crate::api::auth::is_logged_in(),
            live_hover: None,
            live_cur: 0,
            live_scroll: 0.0,
            live_viewer: ElementRef::new(),
            home_hover: None,
            search_hover: None,
            me_view: MeView::Overview,
            fav_detail_req: 0,
            me_hover: None,
            me_hover_idx: None,
            me_history_more: 0,
            cdn_test_request: 0,
            cdn_version: 0,
            prefer_qn: crate::prefs::playback::load(),
            audio_qn: crate::prefs::audio::load(),
            feed_mode_state: crate::prefs::feed_mode::mode_u8(),
            feed: Arc::new(Mutex::new(Vec::new())),
            feed_error: Arc::new(Mutex::new(None)),
            feed_break: Arc::new(Mutex::new(None)),
            feed_cursor: Arc::new(Mutex::new((1u32, 1u32))),
            feed_refresh: Arc::new(Mutex::new(false)),
            feed_break_time: Arc::new(Mutex::new(None)),
            feed_init: Arc::new(Mutex::new(false)),
            feed_pull: Arc::new(Mutex::new(None)),
            search_items: Arc::new(Mutex::new(Vec::new())),
            search_total: Arc::new(Mutex::new(0)),
            search_error: Arc::new(Mutex::new(None)),
            search_replace: Arc::new(Mutex::new(false)),
            search_hot: Arc::new(Mutex::new(Vec::new())),
            live_rooms: Arc::new(Mutex::new(Vec::new())),
            live_error: Arc::new(Mutex::new(None)),
            live_init: Arc::new(Mutex::new(false)),
            live_tabs: Arc::new(Mutex::new(Vec::new())),
            live_tabs_loaded: Arc::new(Mutex::new(false)),
            live_cur_ref: Arc::new(Mutex::new(0)),
            live_page: Arc::new(Mutex::new(1)),
            live_has_more: Arc::new(Mutex::new(true)),
            live_loading: Arc::new(Mutex::new(false)),
            live_handlers: Arc::new(Mutex::new(std::collections::HashMap::new())),
            home_handlers: Arc::new(Mutex::new(std::collections::HashMap::new())),
            me_folders: Arc::new(Mutex::new(Vec::new())),
            me_fav_videos: Arc::new(Mutex::new(Vec::new())),
            me_fav_cur: Arc::new(Mutex::new((0u64, String::new()))),
            me_history: Arc::new(Mutex::new(Vec::new())),
            me_history_max: Arc::new(Mutex::new(None)),
            me_toview: Arc::new(Mutex::new(Vec::new())),
            me_error: Arc::new(Mutex::new(None)),
            me_cur_view: Arc::new(Mutex::new(MeView::Overview)),
            me_refresh: Arc::new(Mutex::new(0)),
            me_handlers: Arc::new(Mutex::new(std::collections::HashMap::new())),
            cdn_speeds: Arc::new(Mutex::new(Vec::new())),
            inner_size,
            window_size_cb,
            feed_busy: Arc::new(Mutex::new(false)),
            search_busy: Arc::new(Mutex::new(false)),
            live_busy: Arc::new(Mutex::new(false)),
            me_busy: Arc::new(Mutex::new(false)),
            cdn_busy: Arc::new(Mutex::new(false)),
            me_acct: None,
            resize_timer: None,
            pending_content_w: None,
            tick_timer: None,
        };
        // 启动 tick 自唤醒链（首拍在 create 里 arm；之后每拍在 update 里续）
        this.arm_tick(cx);
        this
    }

    fn update(&mut self, msg: RootMsg, cx: &ComponentContext<Self>) {
        match msg {
            // 共享槽由后台任务直接写入，这里只需让 reactor 重新 view 一次
            RootMsg::Refresh => {}
            // 只更新版本号：值变了 reactor 才会重绘，`view()` 自己重新读外观。
            RootMsg::AppearanceChanged => {
                self.appearance_rev = crate::prefs::appearance::revision();
            }
            RootMsg::SetRoute(v) => self.route = v,
            RootMsg::SetPaneOpen(v) => {
                // 记录到诊断日志：导航栏展开/折叠异常（"展开后大片空白"）这类
                // 问题，事后能从 %TEMP%\bili-rs-diag.log 看到是否收到控件反馈。
                crate::core::diag::diag(format!("[nav] pane_open -> {v}"));
                self.pane_open = v;
            }
            RootMsg::SetFeedPullVisible(v) => self.feed_pull_visible = v,
            RootMsg::SetFeedScroll(v) => self.feed_scroll = v,
            RootMsg::FeedScroll(offsets) => {
                // 虚拟窗口跟随真实滚动位置（只挂载可见窗口内的卡片）。
                self.feed_scroll = offsets.vertical;
                if self.route != Route::Home {
                    return;
                }
                // 触底分页：滚动到距内容底部不足一屏时预取下一页。守卫用
                // `feed_busy`（后台拉取进行中直接忽略——ViewChanged 在滚动中
                // 每帧触发，不设守卫会连发请求）；列表已达保留上限时不再拉
                // （与 `spawn_feed` 里的 FEED_PAGE_CAP 判定一致）。
                let reached_bottom = offsets.extent_height > 0.0
                    && offsets.viewport_height > 0.0
                    && offsets.vertical + offsets.viewport_height + FEED_PREFETCH_MARGIN
                        >= offsets.extent_height;
                if reached_bottom
                    && !*self.feed_busy.lock().unwrap()
                    && self.feed.lock().unwrap().len() < FEED_PAGE_CAP
                {
                    *self.feed_busy.lock().unwrap() = true;
                    self.spawn_feed(cx);
                }
            }
            RootMsg::SetSearchKeyword(v) => self.search_keyword = v,
            // 回到搜索首页（导航「搜索」入口 / 结果页的返回按钮）：把驱动搜索的
            // 状态整体复位成"空关键词"，`search-run` effect 见到空关键词会直接
            // return（不发请求），搜索首页只渲染热搜榜 + 最近搜索。
            // 关键词必须真的清掉：它同时是 `search-run` 的 dep——留着旧词会让
            // 搜索首页的分类 tab 一点就跳回**旧关键词**的结果页，且重新搜同一个词
            // 时 dep 没变化、effect 不重跑（结果页停在上一轮的列表上）。
            RootMsg::SearchHome => {
                self.search_keyword.clear();
                self.search_page = 1;
                // 清掉上一轮的失败文案：否则下次进结果页会先看到旧错误块
                self.search_error.lock().unwrap().take();
                self.route = Route::Search(String::new());
            }
            RootMsg::SetSearchInput(v) => self.search_input = v,
            RootMsg::SetSearchPage(v) => self.search_page = v,
            RootMsg::SearchScroll(offsets) => {
                if !matches!(self.route, Route::Search(_)) {
                    return;
                }
                // 触底自动翻下一页（与底部"加载更多"按钮同一通道：append 模式，
                // `search_replace = false` → 效果是追加而非整页替换）。
                //
                // 判据用数据侧信号（页数 + 已加载条数）而不是仅 `page < total_pages`：
                // B 站搜索的 total 常虚高、深翻页会返回空页，只看页数会陷入
                // "加载更多 → 0 条 → 还显示加载更多"的死循环。
                let total_pages = (*self.search_total.lock().unwrap()).max(1).div_ceil(20) as u32;
                let loaded = self.search_items.lock().unwrap().len();
                let has_more = self.search_page < total_pages && loaded < SEARCH_MAX_ITEMS;
                let reached_bottom = offsets.extent_height > 0.0
                    && offsets.viewport_height > 0.0
                    && offsets.vertical + offsets.viewport_height + SEARCH_PREFETCH_MARGIN
                        >= offsets.extent_height;
                if reached_bottom && has_more && !*self.search_busy.lock().unwrap() {
                    // **本周期就占坑**：忙位原先要等下一个消息 `SearchRun` 才置位，
                    // 而惯性滚动会在同一帧内连着发多次 ViewChanged → page 会 +2、
                    // 而 `search-run` effect 的 deps 只 coalesce 出一次请求 →
                    // 整整一页被静默跳过。这里先置忙再翻页，多余的回调自然被挡掉。
                    *self.search_busy.lock().unwrap() = true;
                    *self.search_replace.lock().unwrap() = false;
                    self.search_page += 1;
                }
            }
            RootMsg::SetSearchKind(v) => self.search_kind = v,
            RootMsg::SetSearchHistoryCollapsed(v) => self.search_history_collapsed = v,
            RootMsg::SetSearchHistoryBump(v) => self.search_history_bump = v,
            RootMsg::SetLoginOpen(v) => self.login_open = v,
            RootMsg::SetLoggedIn(v) => {
                self.logged_in = v;
                // 退出登录：nav 结果作废（旧 use_resource 在 logged_in=false 时
                // 会以 Ok(None) 重新求值 → acct 变 None）
                if !v {
                    self.me_acct = None;
                }
            }
            RootMsg::SetLiveHover(v) => self.live_hover = v,
            RootMsg::SetLiveCur(v) => self.live_cur = v,
            RootMsg::LiveScroll(offsets) => {
                self.live_scroll = offsets.vertical;
                if self.route != Route::Live {
                    return;
                }
                // 推荐 tab（cur == 0）一次拉多页、没有分页游标；只有分区 tab
                // 才有"下一页"（每页 20 条）。
                if *self.live_cur_ref.lock().unwrap() <= 0 {
                    return;
                }
                let reached_bottom = offsets.extent_height > 0.0
                    && offsets.viewport_height > 0.0
                    && offsets.vertical + offsets.viewport_height + LIVE_PREFETCH_MARGIN
                        >= offsets.extent_height;
                if reached_bottom
                    && !*self.live_loading.lock().unwrap()
                    && *self.live_has_more.lock().unwrap()
                {
                    // 页码 +1 后走与 LiveFire 相同的拉取通道（追加去重）
                    *self.live_page.lock().unwrap() += 1;
                    *self.live_loading.lock().unwrap() = true;
                    *self.live_busy.lock().unwrap() = true;
                    self.spawn_live(cx);
                }
            }
            RootMsg::SetHomeHover(v) => self.home_hover = v,
            RootMsg::SetSearchHover(v) => self.search_hover = v,
            RootMsg::SetMeView(v) => self.me_view = v,
            RootMsg::SetFavDetailReq(v) => self.fav_detail_req = v,
            RootMsg::SetMeHover(v) => self.me_hover = v,
            RootMsg::SetMeHoverIdx(v) => self.me_hover_idx = v,
            RootMsg::SetMeHistoryMore(v) => self.me_history_more = v,
            RootMsg::SetCdnTestRequest(v) => self.cdn_test_request = v,
            RootMsg::SetCdnVersion(v) => self.cdn_version = v,
            RootMsg::SetPreferQn(v) => self.prefer_qn = v,
            RootMsg::SetAudioQn(v) => self.audio_qn = v,
            RootMsg::SetFeedModeState(v) => self.feed_mode_state = v,
            RootMsg::SetMeAcct(v) => self.me_acct = v,

            // ===== 后台任务：启动（旧 `trigger.fire(..)` 的"执行"半边）=====
            // 忙槽在启动处置位、在对应的 Done 消息里清位：旧 `MutationState`
            // 由 fire 置 Loading、由任务结束置 Success/Error，语义一致。
            RootMsg::FeedFire => {
                // 加载中防连发：与 LiveFire 同款守卫，权威判定放在 `update`。
                // 不能只靠渲染期读快照（`let loading = *feed_busy.lock()..`）：
                // 快照与消息入队之间没有原子性，同一批事件里连发两条 FeedFire
                // 会并发跑两个 `spawn_feed`（一 refresh 一非 refresh），二者同时
                // 写 feed / cursor / refresh_flag / feed_break，列表与游标直接乱掉。
                if *self.feed_busy.lock().unwrap() {
                    return;
                }
                *self.feed_busy.lock().unwrap() = true;
                self.spawn_feed(cx);
            }
            RootMsg::LiveFire => {
                // 加载中防连发（旧 fire_live 外层闭包的守卫）
                if *self.live_loading.lock().unwrap() {
                    return;
                }
                *self.live_loading.lock().unwrap() = true;
                *self.live_busy.lock().unwrap() = true;
                self.spawn_live(cx);
            }
            RootMsg::SearchRun {
                kw,
                page,
                kind,
                replace,
            } => {
                *self.search_busy.lock().unwrap() = true;
                self.spawn_search(cx, kw, page, kind, replace);
            }
            RootMsg::MeLoad => {
                // 未在"我的"路由时不拉（旧 effect 的 on_me 守卫）
                if self.route != Route::Me {
                    return;
                }
                *self.me_busy.lock().unwrap() = true;
                // 进入"我的"页默认落在历史视图（旧 effect 里的
                // `*cur_view.lock() = MeView::History`；me_cur_view 是 fire
                // 通道读的共享槽）
                *self.me_cur_view.lock().unwrap() = MeView::History;
                self.spawn_me_load(cx);
            }
            RootMsg::MeHistoryMoreLoad => {
                *self.me_busy.lock().unwrap() = true;
                self.spawn_me_history_more(cx);
            }
            RootMsg::FavDetailLoad => {
                *self.me_busy.lock().unwrap() = true;
                self.spawn_fav_detail(cx);
            }
            RootMsg::CdnTest => {
                *self.cdn_busy.lock().unwrap() = true;
                self.spawn_cdn_test(cx);
            }
            RootMsg::LiveTabsLoad => self.spawn_live_tabs(cx),
            RootMsg::HotLoad => self.spawn_hotwords(cx),
            RootMsg::LoadAccount => {
                // 旧 `cx.use_resource(|(logged_in,)| .., (logged_in,))`：只在
                // 已登录时拉 nav。未登录直接回填 None（保持"登录后才拉"语义）。
                if !self.logged_in {
                    self.me_acct = None;
                    return;
                }
                cx.spawn_background(move |_cancel| {
                    let acct = api::auth::nav().ok().flatten();
                    RootMsg::SetMeAcct(acct)
                });
            }

            // ===== 后台任务：完成（旧 `trigger.fire(..)` 的 on_done 半边）=====
            RootMsg::FeedDone => {
                *self.feed_busy.lock().unwrap() = false;
                // 下拉刷新指示器收回：完成 `RefreshContainer` 手势留下的 deferral
                // （没有 deferral 说明本次是按钮/滚轮/分隔卡触发的刷新，此时只需
                // 收起顶部那条自绘的"正在刷新"浮窗）。
                if let Some(deferral) = self.feed_pull.lock().unwrap().take() {
                    deferral.complete();
                }
                self.feed_pull_visible = false;
            }
            RootMsg::LiveDone => {
                *self.live_busy.lock().unwrap() = false;
                // 一并清 `live_loading`：任务**被拒绝**时任务体根本没跑
                // （`spawn_background_with_rejection` 只投拒绝消息，见 `spawn_live`），
                // 任务体里那次清位就不会执行 → live_loading 永久为 true →
                // LiveFire 的防连发与触底守卫（LiveScroll 分支）把直播页彻底
                // 锁死，且没有任何恢复路径。任务体那次保留，清两遍是幂等的。
                *self.live_loading.lock().unwrap() = false;
            }
            RootMsg::SearchDone => {
                *self.search_busy.lock().unwrap() = false;
            }
            RootMsg::MeDone => {
                *self.me_busy.lock().unwrap() = false;
            }
            RootMsg::CdnDone => {
                *self.cdn_busy.lock().unwrap() = false;
            }

            // ===== 窗口尺寸：事件 → 去抖 → 提交 =====
            RootMsg::WindowResized => {
                // resize 去抖（旧 DispatcherTimer::new_one_shot(250ms) 重启同义）：
                // 每次尺寸变化重启定时器，停顿 RESIZE_DEBOUNCE_MS 后一次性提交
                // content_w，拖拽期间卡片树保持稳定（can_skip_update 命中）。
                let live_w = (self.inner_size.lock().unwrap().0 - 244.0).max(220.0);
                self.pending_content_w = Some(live_w);
                if let Some(t) = self.resize_timer.take() {
                    t.cancel();
                }
                match cx.set_timeout(
                    Duration::from_millis(RESIZE_DEBOUNCE_MS),
                    RootMsg::CommitContentW,
                ) {
                    Ok(t) => self.resize_timer = Some(t),
                    // 定时器不可用：直接把本次尺寸当"停顿后的最终值"提交，
                    // 免得 resize 之后列宽永远停在旧值。
                    Err(e) => {
                        crate::core::diag::diag(format!("[resize] 去抖定时器创建失败，直接提交: {e}"));
                        self.commit_content_w();
                    }
                }
            }
            RootMsg::CommitContentW => {
                self.resize_timer = None;
                self.commit_content_w();
            }

            // ===== 周期 tick：开窗总线 + 后台唤醒 =====
            RootMsg::Tick => {
                // 1) 开窗总线：深层回调（卡片点击 / 设置页选色盘 / 播放页 UP 头像）
                //    只入队，真正开窗必须由持有 ComponentContext 的组件发起。
                //    同一拍内**完全相同的请求只处理第一个**：tick 周期 120ms，
                //    双击同一张卡片会在同一周期内入队两条 `Player{bvid}`，而
                //    `window_bus::request` 只是入队（没有任何去重）→ 不去重就会
                //    开出两个一模一样的窗口。`WindowRequest` 已 derive PartialEq，
                //    一拍内请求数是个位数，线性 contains 足够。
                let mut seen: Vec<crate::core::window_bus::WindowRequest> = Vec::new();
                for req in crate::core::window_bus::drain() {
                    if seen.contains(&req) {
                        continue;
                    }
                    seen.push(req.clone());
                    let opened = match req {
                        crate::core::window_bus::WindowRequest::Player { bvid } => {
                            cx.open_window(View::component::<player::PlayerWindow>(bvid))
                        }
                        crate::core::window_bus::WindowRequest::Live { room_id } => cx.open_window(
                            View::component::<crate::window::live::LiveWindow>(room_id),
                        ),
                        crate::core::window_bus::WindowRequest::Up { mid } => cx.open_window(
                            View::component::<crate::window::up::UpWindow>(
                                crate::window::up::UpInput {
                                    mid,
                                    embedded: false,
                                },
                            ),
                        ),
                        crate::core::window_bus::WindowRequest::DynamicComments {
                            ctype,
                            oid,
                            excerpt,
                        } => cx.open_window(View::component::<
                            crate::window::up::DynamicCommentsWindow,
                        >(
                            crate::window::up::DynamicCommentsInput {
                                ctype,
                                oid,
                                excerpt,
                            },
                        )),
                        crate::core::window_bus::WindowRequest::ColorPicker { argb } => {
                            cx.open_window(View::component::<crate::prefs::theme::ColorPickerWindow>(argb))
                        }
                        crate::core::window_bus::WindowRequest::Appearance => cx.open_window(
                            View::component::<crate::ui::appearance_window::AppearanceWindow>(()),
                        ),
                        // 登录弹窗不是独立窗口：它由主窗口 Root 持有（`login_open`
                        // state + `ui::page::login::login_dialog`），这里只翻状态位。
                        crate::core::window_bus::WindowRequest::OpenLogin => {
                            self.login_open = true;
                            true
                        }
                    };
                    if !opened {
                        crate::core::diag::diag("[window_bus] open_window 被拒绝（当前无活动发布）");
                    }
                }
                // 2) 封面缓存完成（后台线程置位 COVER_READY）：本拍重渲染一次，
                //    home_ui / live_ui 重读 img_cache::local_uri 切本地 file:// URI。
                //    收到 Tick 本身就会让组件重跑 view，无需再改状态。
                let _ = COVER_READY.swap(false, Ordering::Relaxed);
                // 3) 续下一拍（ComponentTimer 不存字段会被 Drop 掉 = 取消）
                self.arm_tick(cx);
            }
        }
    }
    /// 旧 `app(cx)` 的整个函数体搬到这里；hooks 已换成组件字段。
    fn view(&self, _input: &(), cx: &mut ViewContext<Self>) -> View {
        // 渲染耗时测量（resize 卡顿定位）：Drop 时累计，每秒输出 [perf] 行
        let _render_perf = RenderPerfGuard::new();
        // ===================== 窗口声明（每次发布最多一次）=====================
        // 旧 App::new().title("Bili-rs").inner_size_ratio(..).backdrop(..) 拆到
        // 这里：标题 + 视觉（背景材质/初始尺寸）改为"每次发布的窗口声明"。
        cx.window_title("Bili-rs");
        cx.window_visuals(visuals_from_saved());

        // ===================== 固定 hooks 序列 =====================
        // 旧 hooks：cx.use_state(Route::Home)
        let route = self.route.clone();
        let set_route = cx.callback(RootMsg::SetRoute);
        // 窗口客户区尺寸（DIP；resize 时自动重渲染——首页瀑布流列数随宽度调整）
        // 旧 hooks：cx.use_inner_size() 已删除 → 组件字段 + on_window_size 事件。
        // 事件里只写共享槽 + 通知 update 重启去抖定时器（见 update 的
        // WindowResized/CommitContentW）。
        // 每帧仍只声明一次（框架的 SingleDeclaration 要求），但传的是 create 里
        // 构造好的同一个 Callback——clone 只复制 Rc，`Callback::eq` 因此成立、
        // 局部快速发布通道可用（见 `Root::window_size_cb` 字段说明）。
        cx.on_window_size(self.window_size_cb.clone());
        let (inner_w, inner_h) = *self.inner_size.lock().unwrap();

        // 瀑布流列数 resize 去抖：直接读 inner_size 会在拖拽/最大化还原时每帧
        // 重算 content_w → cols/col_w/cover_height 全变 → 240 卡在列间全量重排 +
        // 封面高度重设 + 布局 → 掉帧到十几帧。改为 debounce：resize 持续中保持
        // 提交的 content_w（卡片 View 稳定 → can_skip_update 命中、reconciler
        // 不触碰 WinUI 树，STAR 列被窗口拉伸而非重排），停顿 250ms 后一次性提交
        // 新尺寸重排。
        // 旧实现：`cx.use_effect(live_content_w, ..)` 每帧重启 DispatcherTimer；
        // 新版：尺寸事件 → update 里重启 `set_timeout`（`resize_timer`）→ 到点提交。
        let live_content_w = (inner_w - 244.0).max(220.0);
        // 提交的是 content_w（而非 cols）：col_w/cover_height 都依赖它，一起稳定。
        // 旧 hooks：cx.use_state(None::<f64>)
        let content_w_committed = self.content_w_committed.clone();
        let content_w = content_w_committed.unwrap_or(live_content_w);
        // 列数随窗口宽度连续自适应：列数 = ceil((内容宽+16)/256)，列宽 = 均分。
        // 卡片随列宽等比缩放（封面 16:10），窗口缩放时卡片实时跟随（用户否决过
        // 固定列宽——缩放中卡片应随窗口拉伸，而非固定 226 只增减列）。
        let cols = (((content_w + 16.0) / 256.0).ceil() as usize).max(2);
        let col_w = (content_w - 16.0 * (cols as f64 - 1.0)) / cols as f64;
        // UI 帧计数（FPS 面板：旧 `on_rendering` 的逐帧回调）。
        // TODO(恢复): 新版 reactor 把逐帧回调收进 SwapChainPanel 的
        // `SwapChainPanelEvent::Rendering`（需要元素实例），主窗口没有交换链面板
        // → 拿不到真正的合成帧号。这里用 view 调用次数近似：一次重渲染 = 一次
        // 提交给 WinUI 的更新，"每秒次数"仍反映 UI 被推动的频率；帧间隔的含义
        // 从"合成帧间隔"变为"相邻两次重渲染的间隔"。
        MAIN_UI_FRAMES.fetch_add(1, Ordering::Relaxed);
        {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let prev = FRAME_GAP_PREV_MS.load(Ordering::Relaxed);
            if prev != 0 {
                let gap = now_ms.saturating_sub(prev);
                if gap > FRAME_GAP_MAX_MS.load(Ordering::Relaxed) {
                    FRAME_GAP_MAX_MS.store(gap, Ordering::Relaxed);
                }
                FRAME_GAP_SUM_MS.fetch_add(gap, Ordering::Relaxed);
                FRAME_GAP_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            FRAME_GAP_PREV_MS.store(now_ms, Ordering::Relaxed);
        }

        // 首页数据（PiliPlus 式：统一 fire 通道处理 首屏/分页/刷新）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<FeedItem>::new())))
        let feed = self.feed.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let feed_error = self.feed_error.clone();
        // "上次看到这里"分隔卡索引（刷新后新内容条数；None = 无分隔卡）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<usize>)))
        let feed_break = self.feed_break.clone();
        // 下一页分页游标（fresh_idx, fetch_row），每次成功 +12/+1
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new((1u32, 1u32))))
        // 迁移后由 `Root::spawn_feed`（&self 方法）直接读字段，view 里不再需要副本。
        // 下次 fire 是否走刷新（true：新置顶 + 旧续尾 + 分隔卡 + 游标重置）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let feed_refresh = self.feed_refresh.clone();
        // "上次看到这里"刷新时间戳（分隔线中间显示；None = 尚未刷新）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let feed_break_time = self.feed_break_time.clone();
        // 首屏是否已加载（防切走再切回重复拉首屏）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let feed_init = self.feed_init.clone();
        // 旧 hooks：(feed_mutation, feed_trigger) = cx.use_mutation::<()>() ——
        // `MutationState` 已删除：忙标记改由共享槽承载（`update` 的 FeedFire/FeedDone
        // 置位 / 清位），trigger 由 `RootMsg::FeedFire` 消息取代。
        let feed_busy = self.feed_busy.clone();
        // 封面缓存完成信号：后台并发下载完本页封面后置 COVER_READY → 根组件 tick
        // 触发 UI 重渲染，home_ui 重新读 local_uri 命中的 file://（避免 WinUI
        // 网络栈加载慢）。
        // 旧 hooks：(_cover_mutation, cover_trigger) = cx.use_mutation::<()>() ——
        // 该 mutation 只用于"触发一次重渲染"、无忙态，删除后由 tick 的 COVER_READY
        // 分支取代。
        let feed_pull_visible = self.feed_pull_visible.clone();
        let set_feed_pull_visible = cx.callback(RootMsg::SetFeedPullVisible);
        // 下拉刷新 deferral 槽（RefreshContainer 手势 → 存 → FeedDone 里 complete）
        let feed_pull = self.feed_pull.clone();
        // 首页滚动 offset（虚拟化窗口驱动）：滚动观察 → `RootMsg::FeedScroll` →
        // `update` 更新本 state → 重渲染，home_ui 只挂载可见窗口内的卡片。
        // 旧 hooks：cx.use_state(0.0)
        let feed_scroll = self.feed_scroll.clone();
        let set_feed_scroll = cx.callback(RootMsg::SetFeedScroll);
        // 路由切回首页 → 虚拟窗口 offset 归零：ScrollViewer 离开路由后内容区
        // 被卸载，回来时控件滚动位置已归零（显示最顶部），而 feed_scroll 仍是
        // 离开前的大值 → 虚拟窗口从中间开始，顶部全是估算 spacer（截图红框的
        // "大片空白"，刷新复位 offset 才恢复）。归零使窗口与控件状态一致。
        // 旧实现：deps = route 快照，闭包无参（use_effect 契约）；
        // 新签名：use_effect(key, dep, setup)，setup 返回 None（无清理）。
        cx.use_effect("route-scroll-reset", route.clone(), {
            let set_scroll = set_feed_scroll.clone();
            let route_now = route.clone();
            move || {
                if matches!(route_now, Route::Home) {
                    let _ = set_scroll.call(0.0);
                }
                None
            }
        });

        // 首页滚动观察（一次注册，跨渲染保持）：`ElementRef` 在 ScrollViewer
        // 挂载时被 reactor 绑定，观察回调把偏移 / 内容高 / 视口高投给 `Root`，
        // `update` 的 `FeedScroll` 分支据此更新虚拟窗口并触底分页。
        // 注册只做一次（key 固定、dep 为空）：控件随路由卸载/重挂时 reactor
        // 会重新绑定同一个 `ElementRef`，无需重新注册。
        {
            let viewer = self.home_viewer.clone();
            let sender = cx.sender();
            cx.use_effect("home-scroll-observe", (), move || {
                let observation = viewer.observe_scroll_offsets(move |offsets| {
                    let _ = sender.send(RootMsg::FeedScroll(offsets));
                });
                Some(Box::new(move || drop(observation)))
            });
        }

        // 搜索数据（keyword 驱动；切走再切回保留上次结果）
        // 旧 hooks：cx.use_state(String::new())
        let search_keyword = self.search_keyword.clone();
        let set_search_keyword = cx.callback(RootMsg::SetSearchKeyword);
        // 搜索输入框的"初始文本"（恒为空串）。输入过程由 search.rs 的
        // thread_local pending cell 承载（提交按钮直接读它），本 state 与
        // `SetSearchInput` 因此没有生产者 —— 这是**刻意的非受控设计**：一旦回写
        // AutoSuggestBox.Text，reconcile 会 SetText 打断进行中的 IME 组合
        // （微信输入法打中文时点按钮/热词 → WinRT stowed exception 崩溃，
        // WER 异常 88000fa8，加载模块 msctf.dll / textinputframework.dll）。
        // 若将来要做"提交后清空输入框"，必须另走 thread_local 稳定 Callback
        // 通道，不能在这里加回写。
        // 旧 hooks：cx.use_state(String::new())
        let search_input = self.search_input.clone();
        let set_search_input = cx.callback(RootMsg::SetSearchInput);
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<CategorySearchItem>::new())))
        let search_items = self.search_items.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(0u64)))
        let search_total = self.search_total.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let search_error = self.search_error.clone();
        // 旧 hooks：cx.use_state(1u32)
        let search_page = self.search_page.clone();
        let set_search_page = cx.callback(RootMsg::SetSearchPage);
        // 分页跳转标记：分页栏点击 = true（清空替换当前结果），滚动加载 = false（追加）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let search_replace = self.search_replace.clone();
        // 旧 hooks：(search_mutation, search_trigger) = cx.use_mutation::<()>()
        // → `MutationState` 已删除，忙槽 + `RootMsg::SearchRun` 取代。
        let search_busy = self.search_busy.clone();
        // 搜索加载中共享状态（on_view_changed 动态读，防滚动触底连发分页）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        // 已并入 `search_busy`：见 `Route::Search` 分支的说明（两份同源忙态
        // 只留一份，且渲染期不再写共享槽）。
        // 搜索分类 tab（当前选中；切换时重置分页重拉）
        // 旧 hooks：cx.use_state(SearchKind::Video)
        let search_kind = self.search_kind.clone();
        let set_search_kind = cx.callback(RootMsg::SetSearchKind);
        // 热搜词（应用启动拉一次：搜索首页热搜榜 + 搜索页热搜条）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<(String, u64)>::new())))
        let search_hot = self.search_hot.clone();
        // 旧 hooks：(_hot_mutation, hot_trigger) = cx.use_mutation::<()>() ——
        // 只用于"热搜拉回后触发重渲染"、无忙态，删除后由 `RootMsg::Refresh`
        // （`spawn_hotwords` 的完成消息）取代。
        // 搜索历史区折叠（搜索首页 chips 折叠/展开）+ 变更计数器（删除/清除/折叠后
        // bump → 强制重渲染读最新 cell 内容）
        // 旧 hooks：cx.use_state(false)
        let search_history_collapsed = self.search_history_collapsed.clone();
        let set_search_history_collapsed = cx.callback(RootMsg::SetSearchHistoryCollapsed);
        // 旧 hooks：cx.use_state(0u32)
        let search_history_bump = self.search_history_bump.clone();
        let set_search_history_bump = cx.callback(RootMsg::SetSearchHistoryBump);

        // 登录：弹窗开关 + 登录态（从持久化 cookie 恢复）
        // 旧 hooks：cx.use_state(false)
        let login_open = self.login_open.clone();
        let set_login_open = cx.callback(RootMsg::SetLoginOpen);
        // 旧 hooks：cx.use_state(crate::api::auth::is_logged_in())
        let logged_in = self.logged_in.clone();
        let set_logged_in = cx.callback(RootMsg::SetLoggedIn);

        // ===== 直播页（分区 tab 列表 + 虚拟化网格，fire 通道同首页）=====
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<LiveRoomItem>::new())))
        let live_rooms = self.live_rooms.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let live_error = self.live_error.clone();
        // 首屏是否已加载（防切走再切回重复拉列表）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let live_init = self.live_init.clone();
        // 旧 hooks：(live_mutation, live_trigger) = cx.use_mutation::<()>()
        // → 忙槽（+ 防连发的 live_loading）与 `RootMsg::LiveFire` 取代。
        // 忙槽由 `update` 读写；`Route::Live` 渲染分支再读一次快照交给
        // `live_list_ui`（"加载中 / 没内容 / 失败"三态判据要用），因此这里不取
        // view 侧副本——那份快照必须与 `live_rooms` 同一拍读，见该分支。
        // 封面缓存完成信号（下载完置 COVER_READY → 根 tick 重渲染切本地 file:// URI）
        // 旧 hooks：(_live_cover_mutation, live_cover_trigger) = cx.use_mutation::<()>()
        // —— 只触发重渲染、无忙态，删除后由 tick 的 COVER_READY 分支取代。
        // hover 用 room_id（Option<u64>）而非全局索引：索引随虚拟窗口平移/滑窗
        // 变化会失效，room_id 稳定 → 卡片事件回调可安全按 room_id 缓存复用（同首页 bvid）。
        // 旧 hooks：cx.use_state(None::<u64>)
        let live_hover = self.live_hover.clone();
        let set_live_hover = cx.callback(RootMsg::SetLiveHover);
        // 直播父分区 tab（懒加载一次；成功才置 loaded——拉取失败可重试）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<LiveAreaTab>::new())))
        let live_tabs = self.live_tabs.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(false)))
        let live_tabs_loaded = self.live_tabs_loaded.clone();
        // 当前选中 tab（0 = 推荐，>0 = 父分区 id）；共享槽供 fire 闭包读取
        // 旧 hooks：cx.use_state(0i32)
        let live_cur = self.live_cur.clone();
        let set_live_cur = cx.callback(RootMsg::SetLiveCur);
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(0i32)))
        let live_cur_ref = self.live_cur_ref.clone();
        // 当前分区已加载页码 + 是否还有更多（每页 20 条，滚动触底 +1 追加）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(1u32)))
        let live_page = self.live_page.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(true)))
        let live_has_more = self.live_has_more.clone();
        // 直播虚拟化滚动：state 值驱动重渲染（`RootMsg::LiveScroll` 写回）
        // 旧 hooks：cx.use_state(0.0)
        let live_scroll = self.live_scroll.clone();
        // 直播列表 ScrollViewer 的引用：`Root::view` 的 use_effect 注册
        // observe_scroll_offsets（偏移 → 虚拟窗口 + 触底分页）
        {
            let viewer = self.live_viewer.clone();
            let sender = cx.sender();
            cx.use_effect("live-scroll-observe", (), move || {
                let observation = viewer.observe_scroll_offsets(move |offsets| {
                    let _ = sender.send(RootMsg::LiveScroll(offsets));
                });
                Some(Box::new(move || drop(observation)))
            });
        }
        // 直播卡片事件回调缓存（key = room_id，同首页 home_handlers）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(HashMap::new())))（跨行未被脚本替换）
        let live_handlers = self.live_handlers.clone();
        // 搜索结果列表 ScrollViewer 的引用：滚动观察 → 触底自动翻页
        {
            let viewer = self.search_viewer.clone();
            let sender = cx.sender();
            cx.use_effect("search-scroll-observe", (), move || {
                let observation = viewer.observe_scroll_offsets(move |offsets| {
                    let _ = sender.send(RootMsg::SearchScroll(offsets));
                });
                Some(Box::new(move || drop(observation)))
            });
        }

        // ===== 页面组件 hooks（固定序列）=====
        // 路由切换时 app() 的 match 只改变"渲染哪个页面"，不改变 hook 槽位。
        // 任何页面组件内部都不得再调用 cx.use_* —— hooks 必须全部在此声明，
        // 否则切路由时槽位类型错配 → reactor panic（"hook called in different order"）。
        // 首页/搜索页 hover 索引
        // 首页 hover 用 bvid（Option<String>）而非全局索引：索引随列表刷新/滑窗
        // 变化会失效，bvid 稳定 → 卡片事件回调可安全地按 bvid 缓存复用。
        // 旧 hooks：cx.use_state(None::<String>)
        let home_hover = self.home_hover.clone();
        let set_home_hover = cx.callback(RootMsg::SetHomeHover);
        // 旧 hooks：cx.use_state(None::<usize>)
        let search_hover = self.search_hover.clone();
        let set_search_hover = cx.callback(RootMsg::SetSearchHover);
        // 首页卡片事件回调缓存（key = bvid）：每个 bvid 的三个 Callback 只构建一次，
        // 跨渲染复用同一 Arc（Callback PartialEq 是 Arc::ptr_eq）→ 重渲染时
        // can_skip_update 命中、未变化卡片跳过 diff 与事件重挂（拖拽/滚动 FPS
        // 卡顿根因）。回调捕获的 set_hover（memo_handle 缓存，跨渲染稳定）与
        // open_player_window（无状态），不依赖列表位置。列表刷新/滑窗后死键
        // 在渲染分支惰性清理。
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(HashMap::new())))（跨行未被脚本替换）
        let home_handlers = self.home_handlers.clone();
        // 我的页用户信息（后台 nav 接口；登录态变化时重新拉一次）。
        // 旧 hooks：cx.use_resource(|(logged_in,)| .., (logged_in,)) —— `use_resource`
        // 已删除，改为：dep 是登录态，变化时发 `RootMsg::LoadAccount`，`update` 里
        // `spawn_background` 调 `api::auth::nav()`，结果经 `SetMeAcct` 回填
        // （`self.me_acct`；旧 _me_acct 返回值当时未被使用，这里把它接进"我的"页
        // 身份卡渲染）。未登录时 update 直接回填 None，保持"登录后才拉"的语义。
        {
            let sender = cx.sender();
            cx.use_effect("me-account", logged_in, move || {
                let _ = sender.send(RootMsg::LoadAccount);
                None
            });
        }

        // 我的页多视图（概览 / 历史 / 收藏 / 收藏详情 / 稍后再看）：
        // 子视图切换时按需拉取各自数据；重试计数递增触发重新拉取。
        // 旧 hooks：cx.use_state(MeView::Overview)
        let me_view = self.me_view.clone();
        let set_me_view = cx.callback(RootMsg::SetMeView);
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<FavFolderModel>::new())))
        let me_folders = self.me_folders.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<FavVideoModel>::new())))
        let me_fav_videos = self.me_fav_videos.clone();
        // 当前打开的收藏夹 (media_id, title)
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new((0u64, String::new()))))
        let me_fav_cur = self.me_fav_cur.clone();
        // 收藏夹展开加载触发（点击收藏夹卡片 → 递增 → effect 拉该夹视频）
        // 旧 hooks：cx.use_state(0u32)
        let fav_detail_req = self.fav_detail_req.clone();
        let set_fav_detail_req = cx.callback(RootMsg::SetFavDetailReq);
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<HistoryItemModel>::new())))
        let me_history = self.me_history.clone();
        // 历史记录分页游标（cursor.max；None = 已到末尾）。加载更多时以它为
        // 下一页游标追加（B 站 history/cursor 是游标分页，非页码）。
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<u64>)))
        let me_history_max = self.me_history_max.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<ToViewItemModel>::new())))
        let me_toview = self.me_toview.clone();
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(None::<String>)))
        let me_error = self.me_error.clone();
        // fire 通道读当前视图（`update` 的 MeLoad / spawn_* 直接读字段）
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(MeView::Overview)))
        // 重试计数：递增触发 effect 重新拉取当前视图数据
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(0u32)))
        let me_refresh = self.me_refresh.clone();
        // 旧 hooks：(me_mutation, me_trigger) = cx.use_mutation::<()>()
        // → 忙槽 + `RootMsg::MeLoad` / `MeHistoryMoreLoad` / `FavDetailLoad` 取代。
        let me_busy = self.me_busy.clone();
        // 收藏夹展开：点击收藏夹卡片 → fav_detail_req 递增 → 拉该夹视频。
        // 旧实现是 `cx.use_effect(fav_detail_req, ..)` + `me_trigger.fire(..)`；
        // 现在 effect 只负责"把触发转成消息"，请求体在 `spawn_fav_detail` 里。
        {
            let sender = cx.sender();
            cx.use_effect("me-fav-detail", fav_detail_req, move || {
                if fav_detail_req == 0 {
                    return None;
                }
                let _ = sender.send(RootMsg::FavDetailLoad);
                None
            });
        }
        // 我的页 hover 用 bvid（稳定标识）而非全局索引：索引随分页追加/列表
        // 刷新而漂移，按索引缓存的卡片回调会跟着失效（首页同款教训）。
        // 旧 hooks：cx.use_state(None::<String>)
        // 注意：新版"我的"页走 `ui::page::me::me_ui`，它的 hover 是**索引**版
        // （`me_hover_idx`，见上）；下面这组 bvid 版槽 + me_handlers 缓存是旧
        // private_tabs（内嵌空间视图）路径的资产，当前无消费方。保留字段与就地
        // 克隆，等 me_ui 支持"注入按 bvid 缓存的 handlers"后直接接回
        // （me.rs 里 me_ui 上方有同名说明）。
        let _me_hover_bvid = self.me_hover.clone();
        let _set_me_hover_bvid = cx.callback(RootMsg::SetMeHover);
        // me_ui 的卡片高亮按位置索引（见 me_hover_idx 字段注释）
        let me_hover_idx = self.me_hover_idx.clone();
        let set_me_hover_idx = cx.callback(RootMsg::SetMeHoverIdx);
        // 我的页卡片事件回调缓存（key = bvid），与 home_handlers 同源：历史 /
        // 收藏视频 / 稍后再看的卡片此前每次渲染都要新建三个闭包（数百张卡 =
        // 数百次闭包分配 + 事件重挂），是滚动与 hover 掉帧的主因之一。缓存后
        // 跨渲染复用同一 Arc（Callback 的 PartialEq 是 Arc::ptr_eq）→ 未变化
        // 卡片命中 can_skip_update，跳过 diff 与事件重挂。
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(HashMap::new())))（跨行未被脚本替换）
        // 同上：旧 private_tabs 路径的 bvid → CardHandlers 缓存，当前无消费方
        // （me_ui 内部自建 handlers），保留以便接回。
        let _me_handlers = self.me_handlers.clone();
        // 历史记录"加载更多"触发计数（点击按钮递增；游标追加下一页）
        // 旧 hooks：cx.use_state(0u32)
        let me_history_more = self.me_history_more.clone();
        let set_me_history_more = cx.callback(RootMsg::SetMeHistoryMore);

        // CDN 测速结果 + 请求开关 + 选择版本
        // 旧 hooks：cx.use_ref(Arc::new(Mutex::new(Vec::<(String, f64, f64)>::new())))
        let cdn_speeds = self.cdn_speeds.clone();
        // 旧 hooks：cx.use_state(0u32)
        let cdn_test_request = self.cdn_test_request.clone();
        let set_cdn_test_request = cx.callback(RootMsg::SetCdnTestRequest);
        // 旧 hooks：cx.use_state(0u32)
        let cdn_version = self.cdn_version.clone();
        let set_cdn_version = cx.callback(RootMsg::SetCdnVersion);
        // 旧 hooks：(cdn_mutation, cdn_trigger) = cx.use_mutation::<()>()
        // → 忙槽 + `RootMsg::CdnTest` 取代。
        let cdn_busy = self.cdn_busy.clone();
        // 背景材质（从持久化恢复）
        // 旧 hooks：cx.use_state(backdrop_from_name(&crate::api::cdn::backdrop_name()))
        // 偏好画质（从持久化恢复；设置页选择后 save + 更新 state）
        // 旧 hooks：cx.use_state(crate::prefs::playback::load())
        let prefer_qn = self.prefer_qn.clone();
        let set_prefer_qn = cx.callback(RootMsg::SetPreferQn);
        // 音质偏好（同款模式）
        // 旧 hooks：cx.use_state(crate::prefs::audio::load())
        let audio_qn = self.audio_qn.clone();
        let set_audio_qn = cx.callback(RootMsg::SetAudioQn);
        // 首页推荐模式（web/APP）
        // 旧 hooks：cx.use_state(crate::prefs::feed_mode::mode_u8())
        let feed_mode_state = self.feed_mode_state.clone();
        let set_feed_mode_state = cx.callback(RootMsg::SetFeedModeState);
        // 旧 hooks：let rendering = cx.use_ref::<Option<Rendering>>(None);
        // （持有 on_rendering 的 revoker）——`Rendering` / `on_rendering` 已删除，
        // 逐帧计数改为在 view 开头累加 MAIN_UI_FRAMES（见上方 TODO(恢复) 注释）。

        // ===================== effects =====================
        // 首页加载统一 fire 通道（PiliPlus 式）：游标指向哪页拉哪页；刷新时新推荐
        // 整体置顶、旧内容续尾（旧列表过长只留前 50）、交界插"上次看到这里"分隔卡、
        // 分页游标重置回第 2 页。
        // 迁移：旧 `feed_trigger.fire(闭包)` 的「后台执行 + 完成后请求重渲染」语义
        // 拆成两半——这里只发消息，请求体在 `Root::spawn_feed`（跑在线程池上，
        // 闭包要求 Send，因此全部状态走 Arc<Mutex>）。
        // 保留 `Rc<dyn Fn()>` 形态：home_ui 的 load_more / on_refresh 参数是
        // `impl Fn() + Clone + 'static`，闭包捕获 `LocalSender`（Clone、跨渲染稳定），
        // 因此外层仍是 Fn。
        let fire_feed: std::rc::Rc<dyn Fn()> = {
            let sender = cx.sender();
            std::rc::Rc::new(move || {
                let _ = sender.send(RootMsg::FeedFire);
            })
        };

        // 直播统一 fire 通道：按当前 tab 拉取列表 → 后台并发缓存封面（完成后置
        // COVER_READY，根组件 tick 重渲染切本地 file:// URI）→ 填充列表。cur==0 走
        // 推荐（一次拉多页）；cur>0 走分区接口（每页 20 条，page==1 替换、>1 追加去重）。
        // 请求体见 `Root::spawn_live`；「加载中防连发」守卫在 update 的 LiveFire 分支。
        let fire_live: std::rc::Rc<dyn Fn()> = {
            let sender = cx.sender();
            std::rc::Rc::new(move || {
                let _ = sender.send(RootMsg::LiveFire);
            })
        };

        // 直播列表首屏（仅 Route::Live 且未加载过时执行一次；切走再切回保留列表）
        {
            let sender = cx.sender();
            let init = live_init.clone();
            let on_live = matches!(&route, Route::Live);
            let loaded = on_live && *init.lock().unwrap();
            cx.use_effect("live-first-load", (on_live, loaded), move || {
                if !on_live || *init.lock().unwrap() {
                    return None;
                }
                *init.lock().unwrap() = true;
                let _ = sender.send(RootMsg::LiveFire);
                None
            });
        }

        // 直播父分区 tab 懒加载（仅 Route::Live 时执行；成功才置 loaded，失败可重试）
        {
            let sender = cx.sender();
            let loaded = live_tabs_loaded.clone();
            let on_live = matches!(&route, Route::Live);
            let is_loaded = on_live && *loaded.lock().unwrap();
            cx.use_effect("live-tabs-load", (on_live, is_loaded), move || {
                if !on_live || *loaded.lock().unwrap() {
                    return None;
                }
                let _ = sender.send(RootMsg::LiveTabsLoad);
                None
            });
        }

        // 首页首屏加载（仅 Route::Home 且未加载过时执行一次；切走再切回保留列表）
        {
            let sender = cx.sender();
            let init = feed_init.clone();
            let on_home = matches!(&route, Route::Home);
            let loaded = on_home && *init.lock().unwrap();
            cx.use_effect("feed-first-load", (on_home, loaded), move || {
                if !on_home || *init.lock().unwrap() {
                    return None;
                }
                *init.lock().unwrap() = true;
                let _ = sender.send(RootMsg::FeedFire);
                None
            });
        }

        // 下拉刷新指示器收回（UI 线程）：feed 拉取完成（成功或失败）→ 收起顶部
        // "正在刷新"指示条 + 清空 pull 槽。
        // 旧实现是 `cx.use_effect(feed_mutation.clone(), ..)` 读
        // `MutationState::Success/Error` 后 `deferral.complete()`；`MutationState`
        // 已删除 → 改由 `RootMsg::FeedDone`（后台任务完成消息）的 update 分支统一
        // 处理（清忙槽 + 清 pull 槽 + 收起指示条），见 `Root::update`。
        // TODO(恢复): reactor 的 RefreshContainer（Refresh 事件 + 完成回调）接回后，
        // 这里改回在 UI 线程 complete() 掉 deferral。

        // 应用启动：拉热搜（一次；失败静默，仅影响搜索框下拉/热搜条）
        {
            let sender = cx.sender();
            cx.use_effect("hotwords-load", (), move || {
                let _ = sender.send(RootMsg::HotLoad);
                None
            });
        }

        // 搜索：keyword/page/分类变化时拉取（页 1 清空续传，其余追加）。
        // 网络请求必须在后台线程跑：搜索接口带 WBI 签名，偶尔慢（数秒）。
        // 原来在 UI 线程同步执行 → 提交"rust"后 UI 主线程阻塞 ~18s，用户看到
        // "卡住不动"，XAML 文本输入管道超时 → stowed exception 崩溃
        // （WER 异常 88000fa8）。热搜榜（search_hotwords）就是后台线程 + 回来
        // 请求重渲染的正确范例。并发引入"过期响应覆盖新结果"竞态：翻页/换词时旧
        // 请求可能后完成 → 用请求序号丢弃非最新响应（见 spawn_search 里的
        // SEARCH_REQ_SEQ）。
        cx.use_effect(
            "search-run",
            (search_keyword.clone(), search_page, search_kind),
            {
                let kw = search_keyword.clone();
                let kind = search_kind;
                // 进入 effect 时快照页码（deps 含 page，page 变 → effect 重建 → 新快照）
                let page = search_page;
                // 分页跳转标记：goto 置 true → 清空替换；load_more 置 false → 追加
                let replace_flag = search_replace.clone();
                let sender = cx.sender();
                move || {
                    if kw.is_empty() {
                        return None;
                    }
                    let replace = *replace_flag.lock().unwrap();
                    let _ = sender.send(RootMsg::SearchRun {
                        kw: kw.clone(),
                        page,
                        kind,
                        replace,
                    });
                    None
                }
            },
        );

        // 我的页：子视图切换 / 重试时拉取对应数据（未登录视图由 UI 拦截）
        // 进入"我的"页（已登录）→ 一次性拉取历史/收藏夹/稍后再看三套数据
        // （me_refresh 递增触发重试/刷新）
        cx.use_effect(
            "me-load",
            (matches!(&route, Route::Me), *me_refresh.lock().unwrap()),
            {
                let sender = cx.sender();
                let on_me = matches!(&route, Route::Me);
                move || {
                    if on_me {
                        let _ = sender.send(RootMsg::MeLoad);
                    }
                    None
                }
            },
        );

        // 历史记录"加载更多"：以游标追加下一页（仅历史视图有效；其他视图点击
        // 忽略——递增计数不会在非历史视图触发）。只在历史视图渲染该按钮。
        {
            let sender = cx.sender();
            cx.use_effect("me-history-more", me_history_more, move || {
                if me_history_more == 0 {
                    return None;
                }
                let _ = sender.send(RootMsg::MeHistoryMoreLoad);
                None
            });
        }

        // CDN 测速：串行执行（并行会分薄带宽导致每测速都很慢）
        {
            let sender = cx.sender();
            cx.use_effect("cdn-test", cdn_test_request, move || {
                if cdn_test_request == 0 {
                    return None;
                }
                let _ = sender.send(RootMsg::CdnTest);
                None
            });
        }

        // UI 帧计数（FPS 面板）已上移到 view 开头（原 `on_rendering` effect 删除，
        // 新版不暴露逐帧回调 → 用 view 调用次数近似，见该处 TODO(恢复) 注释）。
        // ===================== 渲染 =====================
        // 路由诊断（节流 500ms）：确认当前渲染页面 + 搜索状态，定位"首页重影搜索内容"
        {
            static ROUTE_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if now.saturating_sub(ROUTE_LOG_AT_MS.load(Ordering::Relaxed)) >= 500 {
                ROUTE_LOG_AT_MS.store(now, Ordering::Relaxed);
                crate::core::diag::diag(format!(
                    "[route] {:?} kw={:?} input={:?}",
                    route, search_keyword, search_input
                ));
            }
        }
        let selected_tag = match &route {
            Route::Home => "home",
            Route::Search(_) => "search",
            Route::Live => "live",
            Route::Me => "me",
            Route::Settings => "settings",
            Route::About => "about",
        }
        .to_string();

        let _set_route = set_route.clone();
        // ===== "我的"页 / UP 空间挂载方式（无条件顶层，槽位稳定）=====
        // 旧实现把 UP 空间视图（投稿/合集/动态 + 私密 Tab）内嵌在"我的"页：
        // `crate::window::up::up_space_view(cx, mid, private_tabs, enabled, logout_slot)`。
        // 新版 `up_space_view` 已是**独立窗口组件**（`UpWindow::view(&self, ..)`，
        // `Input = u64`），而且子组件再声明 window_title / window_visuals 会与根组件
        // 的窗口声明冲突（engine 对同一窗口只允许一份 window_title 声明）→ 不能再
        // 内嵌。取而代之：
        //   * 自己的 UP 空间 → 开窗总线（`crate::window::up::open_up_window`，与播放页点
        //     UP 头像同一条路径，见 `Root::update` 的 Tick 分支）；
        //   * "我的"页本体 → `ui::page::me::me_ui`（身份卡 + 历史 / 收藏 / 收藏详情 /
        //     稍后再看），数据与回调仍是 app.rs 原有的那套共享槽。
        let on_me_route = matches!(&route, Route::Me);
        // 进 Me 页 → 后台确保 my_mid 缓存已填充（不在渲染路径做网络调用）。
        // 旧实现是 effect 里同步调 `ensure_my_mid()`（内部 nav + block_on，实际会
        // 阻塞 UI 线程）→ 现在发 `LoadAccount`：nav 成功即填充 my_mid 缓存，顺带
        // 刷新"我的"页身份卡；冷缓存时只发一次（deps 变化才会再发）。
        {
            let sender = cx.sender();
            let cold = crate::api::auth::my_mid_cached().is_none();
            cx.use_effect("me-ensure-mid", (on_me_route, cold), move || {
                if on_me_route && cold {
                    let _ = sender.send(RootMsg::LoadAccount);
                }
                None
            });
        }
        let space_mid = if on_me_route {
            crate::api::auth::my_mid_cached().unwrap_or(0)
        } else {
            0
        };
        // "我的"页卡片网格：私密 Tab（历史/收藏/稍后）卡片更小更密——列宽 ~220px、
        // 3-5 列（沿用旧 private_tabs 计算，数值不变）。
        let me_cols = ((content_w / 220.0).ceil() as usize).clamp(3, 5);
        let me_cover_h = (content_w - 16.0 * (me_cols as f64 - 1.0)) / me_cols as f64 / 1.6;
        let content: View = match &route {
            Route::Home => {
                // 渲染路径持锁传引用（不 clone 全列表）：hover/每秒 FPS/窗口 resize
                // 都触发 app() 重渲染，每帧 clone 60-200 条 FeedItem（每个含 6-8 个
                // 堆分配 String）是无谓的分配 + 拷贝。hold 引用直到 home_ui 构建完。
                // （旧写法 `feed.borrow().lock()` 是 Ref 里裹 Arc<Mutex>；新写法
                // 字段本身就是 Arc<Mutex>，一层 lock 即可。）
                let feed_items = feed.lock().unwrap();
                // 列数随窗口宽度连续自适应（PiliPlus 式）：内容区宽 = 窗口客户区宽
                // - 导航栏 200 - scroll_viewer 内边距 32 - 滚动条 ~12；卡片最大宽 240
                // （列间距 16），列数 = ceil((内容宽+16)/256)。封面 16:10 随列宽变化
                // （content_w/cols/col_w 由 resize 去抖提供，缩放中稳定；卡片随窗口等比缩放）。
                let cover_height = col_w / 1.6;
                // 首页负载测量（每秒）：卡片数 + 列布局，定位"卡片太多/布局庞大"
                {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    if now_ms.saturating_sub(HOME_LOG_AT_MS.load(Ordering::Relaxed)) >= 1000 {
                        HOME_LOG_AT_MS.store(now_ms, Ordering::Relaxed);
                        crate::core::diag::diag(format!(
                            "[perf] 首页 {} 卡片 × {cols} 列 col_w={col_w:.0} cover_h={cover_height:.0} 可见 {}",
                            feed_items.len(),
                            ui::page::home::VIRTUAL_VISIBLE.swap(0, Ordering::Relaxed),
                        ));
                    }
                }
                // grid 单 cell：子元素默认 Stretch 填满 NavigationView 内容区，
                // 否则首页 scroll_viewer 高度=内容高度，不满一屏时无法滚动/分页。
                // 卡片事件回调：按 bvid 缓存复用稳定 Callback（Callback PartialEq 是
                // Arc::ptr_eq）→ 重渲染时 can_skip_update 命中、未变化卡片跳过 diff
                // 与事件重挂（拖拽/滚动 FPS 卡顿根因）。回调捕获 set_hover（hook 的
                // setter 跨渲染稳定）+ bvid（稳定标识），不依赖全局索引。列表刷新/
                // 滑窗后残留死键（旧 bvid）惰性清理——比当前列表多则清。
                {
                    let cache = home_handlers.clone();
                    let mut map = cache.lock().unwrap();
                    if map.len() > feed_items.len() {
                        let alive: std::collections::HashSet<&str> =
                            feed_items.iter().map(|i| i.bvid.as_str()).collect();
                        map.retain(|k, _| alive.contains(k.as_str()));
                    }
                }
                let home_card_handlers = {
                    let cache = home_handlers.clone();
                    let set_hover = set_home_hover.clone();
                    move |bvid: &str| -> ui::page::home::CardHandlers {
                        let mut map = cache.lock().unwrap();
                        if let Some(h) = map.get(bvid) {
                            return h.clone();
                        }
                        // 每个 bvid 的三个回调只构建一次：tapped 打开播放窗口；
                        // enter/exit 更新 hover（捕获稳定 setter + bvid）。
                        let id = bvid.to_string();
                        let tapped = Callback::<()>::new(move |()| {
                            player::open_player_window(id.clone())
                        });
                        let set = set_hover.clone();
                        let id = bvid.to_string();
                        let entered = Callback::<PointerEventInfo>::new(move |_| {
                            let _ = set.call(Some(id.clone()));
                        });
                        let set = set_hover.clone();
                        let exited = Callback::<()>::new(move |()| {
                            let _ = set.call(None);
                        });
                        let h = (tapped, entered, exited);
                        map.insert(bvid.to_string(), h.clone());
                        h
                    }
                };
                // 忙态 + "首屏请求是否已发起"快照（每帧读一次当前值即可）：`home_ui`
                // 用它把"加载中 / 请求结束但没内容 / 失败"三态分开——旧实现只看
                // `items.is_empty() && error.is_none()`，把"空且不忙"也当成加载中，
                // 于是空列表会永远转圈。`feed_init`（首屏请求是否已发起）用于区分
                // 组件首帧：首帧在 `feed-first-load` effect 之前，busy 仍是 false。
                let feed_busy_now = *feed_busy.lock().unwrap();
                let feed_requested = *feed_init.lock().unwrap();
                // 属性/行列必须在 `.children(..)` 之前挂：新版 builder 的
                // `children()` / `content()` 会消费 builder 并返回 `View`。
                let feed_grid: View = Grid::new()
                    .columns([GridLength::STAR])
                    .rows([GridLength::STAR])
                    .children((ui::page::home::home_ui(
                        cols,
                        cover_height,
                        &feed_items,
                        *feed_break.lock().unwrap(),
                        feed_break_time.lock().unwrap().clone(),
                        feed_error.lock().unwrap().clone(),
                        // 列表非空时的翻页失败会在列表上方渲染紧凑错误条，这两项
                        // 决定"列表为空时"是加载中还是真没内容。
                        feed_busy_now,
                        feed_requested,
                        {
                            let fire = fire_feed.clone();
                            move || fire()
                        },
                        {
                            // 下拉刷新（贴顶向上滚轮触发，与右下角刷新按钮同逻辑）：
                            // 设刷新标志 + fire——PiliPlus 式：新推荐整体置顶、旧内容续尾、
                            // 交界插"上次看到这里"分隔卡，分页游标重置。同时弹出顶部
                            // "正在刷新"指示条（滚轮/分隔卡点击共用），异步完成后收起。
                            let fire = fire_feed.clone();
                            let refresh_flag = feed_refresh.clone();
                            // 旧写法 `matches!(&feed_mutation, MutationState::Loading)`
                            // → 忙槽快照（忙槽在 FeedFire/FeedDone 之间为 true；
                            // 上面已按本帧读好，与 home_ui 拿到的忙态同源同拍）
                            let loading = feed_busy_now;
                            let set_visible = set_feed_pull_visible.clone();
                            move || {
                                if loading {
                                    return; // 加载中忽略，防连发
                                }
                                *refresh_flag.lock().unwrap() = true;
                                let _ = set_visible.call(true);
                                fire();
                            }
                        },
                        // 下拉刷新 deferral 槽（RefreshContainer 手势填入，
                        // FeedDone 里 complete() 收回系统指示器）
                        feed_pull.clone(),
                        // 滚动观察锚点（`Root::view` 的 use_effect 已注册
                        // observe_scroll_offsets：偏移 → 虚拟窗口 + 触底分页）
                        &self.home_viewer,
                        // 虚拟化：当前滚动 offset 驱动虚拟窗口，只挂载可见窗口
                        // 内的卡片；视口高由窗口内高估算（上下各扩展一屏）。
                        feed_scroll,
                        inner_h.max(240.0),
                        feed_pull_visible,
                        home_hover,
                        home_card_handlers,
                    ),))
                    .into();
                // 首页 = 纯推荐流（用户要求回归：顶部不再常驻搜索栏，搜索入口走
                // 导航栏「搜索」项 → 搜索页）。feed_grid 内层已是 grid 单 cell 填满。
                // 页面 key 由下方 content 统一包一层 keyed_fragment（旧 `.with_key`）。
                feed_grid
            }
            Route::Search(keyword) => {
                // 渲染路径持锁传引用（hover/加载重渲染不 clone 结果列表）
                let search_items_guard = search_items.lock().unwrap();
                // 热搜榜 / 搜索历史同样持锁借用（见下方 search_ui 调用处注释）
                let hot_guard = search_hot.lock().unwrap();
                let history_guard = search_history_cell().lock().unwrap();
                // 忙态快照：只读一次。这里**不写任何共享槽**——此前在本处写
                // `search_loading = search_busy` 是渲染函数改共享状态，而且那是
                // 一份与 `search_busy` 恒等的镜像槽；现在只把 `search_busy`
                // 本身当作唯一忙态 Arc 交给 search_ui（它读的就是同一个格子）。
                let search_busy_now = *search_busy.lock().unwrap();
                // 搜索页诊断日志（节流 500ms，与上面 [route] 同款写法）：
                // hover / 滚动 / 输入都会重渲染，无节流时每秒几十条 diag 进无界
                // channel，写线程还逐行 flush——日志本身成了滚动卡顿的来源。
                // START / DONE 是同一次渲染的一对，共用本拍判定（要么都打、
                // 要么都不打）。
                let search_log = {
                    static SEARCH_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    if now.saturating_sub(SEARCH_LOG_AT_MS.load(Ordering::Relaxed)) >= 500 {
                        SEARCH_LOG_AT_MS.store(now, Ordering::Relaxed);
                        true
                    } else {
                        false
                    }
                };
                if search_log {
                    crate::core::diag::diag(format!(
                        "[render] Search START kw={keyword:?} items={} mut_loading={} err={}",
                        search_items_guard.len(),
                        search_busy_now,
                        search_error.lock().unwrap().is_some(),
                    ));
                }
                let search_page_el: View = ui::page::search::search_ui(
                    keyword.clone(),
                    // 输入框的声明值 = 用户此刻的真实输入（search.rs 的 pending cell）。
                    // `AutoSuggestBox.Text` 是受控属性，声明值和控件内容不一致就会被
                    // 立刻拨回；这里恒传空串时，用户敲进去的字每拍都被清掉，IME
                    // 组合期间还会把进程带崩。详见 `ui::page::search::pending_input`。
                    ui::page::search::pending_input(),
                    {
                        // 输入变化：仅更新本地 state（不触发网络，避免打断 IME 中文）
                        let set_input = set_search_input.clone();
                        move |s: String| {
                            let _ = set_input.call(s);
                        }
                    },
                    {
                        // 提交搜索：推历史、回写关键词、重置分页、跳搜索页。
                        // 注意：绝不 set_input 回写搜索栏 value！TextBox 渲染 SetText
                        // 会打断正在进行的 IME 组合（微信输入法打中文时点按钮/热词 →
                        // WinRT stowed exception 崩溃，WER 异常 88000fa8，加载模块
                        // msctf.dll / textinputframework.dll）。搜索栏完全非受控：
                        // tree value 恒定 → reconcile 判定无变化 → 不 SetText，
                        // 用户输入保留在控件内部，由用户自己编辑。
                        let set_keyword = set_search_keyword.clone();
                        let set_page = set_search_page.clone();
                        let set_route = set_route.clone();
                        move |raw: String| {
                            let kw = raw.trim().to_string();
                            if kw.is_empty() {
                                return;
                            }
                            crate::core::diag::diag(format!("[search] submit \"{kw}\""));
                            search_history_push(&kw);
                            // 先标记 Loading（忙槽在 SearchRun 里置位，早于请求发出）
                            // → 渲染时忙态=true（`search_busy`，即交给 search_ui
                            // 的同一份忙态）→ ScrollViewer 复用旧 offset 触发
                            // ViewChanged 时 on_view_changed 有连发保护，
                            // 不会在无保护窗口反复 load_more（首页有 fire Loading
                            // 保护，搜索此前缺失）。
                            let _ = set_keyword.call(kw.clone());
                            let _ = set_page.call(1);
                            let _ = set_route.call(Route::Search(kw));
                        }
                    },
                    search_kind,
                    &search_items_guard,
                    *search_total.lock().unwrap(),
                    search_page,
                    search_error.lock().unwrap().clone(),
                    search_busy_now,
                    // 滚动观察锚点（触底自动翻页）
                    &self.search_viewer,
                    // 加载中共享状态（"加载更多"按钮回调同步读它防连发）：
                    // 直接用 `search_busy` 本身，不再另立镜像槽。
                    search_busy.clone(),
                    // 热搜/历史持锁借用（不 clone 整表）：两个 20 条 String 表，
                    // 搜索页每次重渲染（hover/滚动/输入都会触发）克隆一遍纯属浪费。
                    &hot_guard,
                    &history_guard,
                    // 历史区折叠状态 + 操作回调（删除/清除后 bump → 重渲染读最新 cell）
                    search_history_collapsed,
                    {
                        // 折叠/展开历史 chips
                        let set_collapsed = set_search_history_collapsed.clone();
                        let bump = set_search_history_bump.clone();
                        move || {
                            let _ = set_collapsed.call(!search_history_collapsed);
                            let _ = bump.call(search_history_bump + 1);
                        }
                    },
                    {
                        // 全部清除历史
                        let bump = set_search_history_bump.clone();
                        move || {
                            crate::core::diag::diag("[search] clear history");
                            search_history_clear();
                            let _ = bump.call(search_history_bump + 1);
                        }
                    },
                    {
                        // 删除单条历史
                        let bump = set_search_history_bump.clone();
                        move |idx: usize| {
                            crate::core::diag::diag(format!("[search] remove history #{idx}"));
                            search_history_remove(idx);
                            let _ = bump.call(search_history_bump + 1);
                        }
                    },
                    {
                        // 切分类 tab：重置页码 → deps(kind, page=1) 变化自动重拉；
                        // 同步跳搜索页（首页顶部 tab 点击也进对应分类）
                        let set_kind = set_search_kind.clone();
                        let set_page = set_search_page.clone();
                        let set_route = set_route.clone();
                        let cur_kw = search_keyword.clone();
                        move |k: SearchKind| {
                            let _ = set_page.call(1);
                            let _ = set_kind.call(k);
                            let _ = set_route.call(Route::Search(cur_kw.clone()));
                        }
                    },
                    {
                        // 点击视频结果 → 打开独立播放窗口（经 window_bus，根 tick 开窗）
                        move |bvid: String| {
                            player::open_player_window(bvid);
                        }
                    },
                    {
                        // 点击直播结果 → 弹窗播放直播间
                        move |room_id: u64| {
                            crate::window::live::open_live_window(room_id);
                        }
                    },
                    {
                        // 热搜词 / 历史点击 → 直接发起搜索。同样不回写输入框 value
                        //（见提交分支注释：SetText 打断 IME 组合 → stowed exception 崩溃）。
                        let set_keyword = set_search_keyword.clone();
                        let set_page = set_search_page.clone();
                        let set_route = set_route.clone();
                        move |w: String| {
                            let kw = w.trim().to_string();
                            if kw.is_empty() {
                                return;
                            }
                            crate::core::diag::diag(format!("[search] word \"{kw}\""));
                            search_history_push(&kw);
                            let _ = set_keyword.call(kw.clone());
                            let _ = set_page.call(1);
                            let _ = set_route.call(Route::Search(kw));
                        }
                    },
                    {
                        // 滚动触底加载更多：append 模式（replace=false → effect 里 extend）。
                        let set_page = set_search_page.clone();
                        let set_replace = search_replace.clone();
                        move || {
                            *set_replace.lock().unwrap() = false;
                            let _ = set_page.call(search_page + 1);
                        }
                    },
                    {
                        // 分页栏跳转：整页替换当前结果（replace=true → effect 里清空
                        // 后写入，避免与旧结果拼接错位）。页码越界由 UI 按钮 enabled
                        // 约束，这里只保下限。
                        let set_page = set_search_page.clone();
                        let set_replace = search_replace.clone();
                        move |p: u32| {
                            crate::core::diag::diag(format!("[search] goto page {p}"));
                            *set_replace.lock().unwrap() = true;
                            let _ = set_page.call(p.max(1));
                        }
                    },
                    search_hover,
                    {
                        let set = set_search_hover.clone();
                        move |h: Option<usize>| {
                            let _ = set.call(h);
                        }
                    },
                );
                if search_log {
                    crate::core::diag::diag("[render] Search DONE");
                }
                search_page_el
            }
            Route::Live => {
                // 列数随窗口宽度连续自适应（同首页）：内容区宽 = 窗口客户区宽
                // - 导航栏 200 - scroll_viewer 内边距 32 - 滚动条 ~12；卡片最大宽
                // 240（列间距 16）。直播封面 16:9，随列宽变化。col_w 由上方去抖提供。
                let cover_height = col_w / 16.0 * 9.0;
                // 渲染路径持锁借用（不 clone 整表）：直播列表随分区可达数百条，
                // 滚动虚拟化窗口每帧 on_scroll 都触发重渲染，旧实现每次把整表
                // 连同全部 String 深拷贝一遍。guard 存活到本分支结束。
                // （先取它再做缓存清理：清理要按"当前列表长度"做守卫，顺带避免
                // 重复加锁；锁序也与 live_list_ui 内部"先 rooms 后 handlers"一致。）
                let live_items = live_rooms.lock().unwrap();
                // 直播卡片事件回调缓存死键惰性清理（切换分区后旧 room_id 残留）：
                // **只在"缓存比列表还长"时才建 alive 集合 + retain**——否则每帧
                // 无条件做一次 O(n) 堆分配 + 全表扫描，一个死键都没有也照做
                //（首页同款逻辑有这个长度守卫，直播分支漏了）。
                {
                    let cache = live_handlers.clone();
                    let mut map = cache.lock().unwrap();
                    if map.len() > live_items.len() {
                        let alive: std::collections::HashSet<u64> =
                            live_items.iter().map(|i| i.room_id).collect();
                        map.retain(|k, _| alive.contains(k));
                    }
                }
                let live_tabs_snapshot = live_tabs.lock().unwrap().clone();
                let live_error_snapshot = live_error.lock().unwrap().clone();
                // 忙态 + "首屏请求是否已发起"快照（每帧读一次当前值即可）：
                // `live_list_ui` 用它把"加载中 / 请求结束但没内容 / 失败"三态分开
                //——旧实现只看 `items.is_empty() && error.is_none()`，把"空且不忙"
                // 也当成加载中（后台任务被拒绝时 error 根本没人填）→ 空列表永远转圈。
                // `live_init`（首屏请求是否已发起）用于区分本路由首帧：首帧跑在
                // `live-first-load` effect 之前，busy 仍是 false。
                let live_busy_now = *self.live_busy.lock().unwrap();
                let live_requested = *live_init.lock().unwrap();
                // 按 room_id 缓存稳定卡片回调（同首页 home_card_handlers）：三个
                // Callback 只构建一次，跨渲染复用同一 Arc（Callback PartialEq 是
                // Arc::ptr_eq）→ can_skip_update 命中、重渲染跳过 diff（虚拟化
                // 滚动 FPS 卡顿根因消除）。
                let live_card_handlers = {
                    let cache = live_handlers.clone();
                    let set_hover = set_live_hover.clone();
                    move |room_id: u64| -> ui::page::live::LiveHandlers {
                        let mut map = cache.lock().unwrap();
                        if let Some(h) = map.get(&room_id) {
                            return h.clone();
                        }
                        let tapped = Callback::<()>::new(move |()| {
                            crate::core::diag::diag(format!("[live] 点击直播卡片 room_id={room_id}，直接弹窗"));
                            crate::window::live::open_live_window(room_id);
                        });
                        let set = set_hover.clone();
                        let entered = Callback::<PointerEventInfo>::new(move |_| {
                            let _ = set.call(Some(room_id));
                        });
                        let set = set_hover.clone();
                        let exited = Callback::<()>::new(move |()| {
                            let _ = set.call(None);
                        });
                        let h = (tapped, entered, exited);
                        map.insert(room_id, h.clone());
                        h
                    }
                };
                Grid::new()
                    .columns([GridLength::STAR])
                    .rows([GridLength::STAR])
                    .children((ui::page::live::live_list_ui(
                        cols,
                        cover_height,
                        &live_items,
                        live_error_snapshot,
                        // 列表非空时的翻页失败会在 tab 栏下方渲染紧凑错误条，
                        // 这两项决定"列表为空时"是加载中还是真没内容。
                        live_busy_now,
                        live_requested,
                        &live_tabs_snapshot,
                        live_cur,
                        {
                            // 切换分区：更新共享槽 + 重置页码/列表 → fire 重拉。
                            let set = set_live_cur.clone();
                            let cur_ref = live_cur_ref.clone();
                            let page = live_page.clone();
                            let has_more = live_has_more.clone();
                            let rooms = live_rooms.clone();
                            let error = live_error.clone();
                            let fire = fire_live.clone();
                            move |tab: i32| {
                                if tab == *cur_ref.lock().unwrap() {
                                    return; // 同 tab 忽略
                                }
                                *cur_ref.lock().unwrap() = tab;
                                *page.lock().unwrap() = 1;
                                *has_more.lock().unwrap() = true;
                                // 清空旧列表 → 内容区进入 loading 态
                                rooms.lock().unwrap().clear();
                                error.lock().unwrap().take();
                                // **先 fire 再 set**：两条消息入队顺序决定渲染顺序。
                                // `fire()` 让 `LiveFire` 在 `update` 里把忙槽置位，
                                // `set(tab)` 才是触发重渲染的状态变更——反过来则会
                                // 出现"列表已清空、忙槽还没置位"的一拍，那一拍在
                                // `live_list_ui` 里落进"不忙且空"的中性态，用户会看到
                                // 一闪而过的"暂时没有直播内容"。拉取读的是 `cur_ref`
                                //（上面已同步写好），与消息顺序无关。
                                fire();
                                let _ = set.call(tab);
                            }
                        },
                        live_hover,
                        live_card_handlers,
                        // 滚动观察锚点（use_effect 已注册 observe_scroll_offsets）
                        &self.live_viewer,
                        live_scroll,
                        inner_h.max(240.0),
                        {
                            let fire = fire_live.clone();
                            move || fire()
                        },
                    ),))
                    .into()
            }
            Route::Me => {
                if !logged_in {
                    // 未登录：居中登录引导（点击弹登录窗）
                    ui::page::me::login_prompt({
                        let set_open = set_login_open.clone();
                        move || {
                            let _ = set_open.call(true);
                        }
                    })
                } else {
                    // 已登录：完整"我的"页（身份卡 + 历史 / 收藏 / 收藏详情 / 稍后再看）。
                    // 数据源与回调仍是 app.rs 原有的那套共享槽；自己的 UP 空间本体
                    // 走开窗总线（`ui::page::me::me_ui` 的 `on_open_my_space`），见上方
                    // "「我的」页 / UP 空间挂载方式" 注释。
                    // TODO(恢复): me_ui 按值收 `Vec<...>`（旧 private_tabs 是持锁传
                    // 切片，避免每次重渲染深拷贝整表）——若 Me 页重渲染成为热点，
                    // 把 me_ui 的参数改成切片后这里改回持锁借用。
                    ui::page::me::me_ui(
                        logged_in,
                        self.me_acct.clone(),
                        me_view,
                        me_folders.lock().unwrap().clone(),
                        me_fav_videos.lock().unwrap().clone(),
                        me_fav_cur.lock().unwrap().1.clone(),
                        me_history.lock().unwrap().clone(),
                        me_cols,
                        me_cover_h,
                        me_history_max.lock().unwrap().is_some(),
                        {
                            let set_more = set_me_history_more.clone();
                            move || {
                                let _ = set_more.call(me_history_more + 1);
                            }
                        },
                        me_toview.lock().unwrap().clone(),
                        me_error.lock().unwrap().clone(),
                        *me_busy.lock().unwrap(),
                        me_hover_idx,
                        {
                            let set = set_me_hover_idx.clone();
                            move |h: Option<usize>| {
                                let _ = set.call(h);
                            }
                        },
                        {
                            let set_open = set_login_open.clone();
                            move || {
                                let _ = set_open.call(true);
                            }
                        },
                        {
                            let set_logged = set_logged_in.clone();
                            move || {
                                let _ = crate::api::auth::logout();
                                let _ = set_logged.call(false);
                            }
                        },
                        {
                            let set_route = set_route.clone();
                            move || {
                                let _ = set_route.call(Route::Settings);
                            }
                        },
                        move |bvid: String| player::open_player_window(bvid),
                        {
                            // 点击收藏夹卡片：同夹再点 = 收起；异夹 = 切换展开并加载
                            let cur = me_fav_cur.clone();
                            let set_req = set_fav_detail_req.clone();
                            let req_now = fav_detail_req;
                            move |id: u64, title: String| {
                                let mut c = cur.lock().unwrap();
                                if c.0 == id {
                                    *c = (0, String::new());
                                } else {
                                    *c = (id, title);
                                }
                                drop(c);
                                let _ = set_req.call(req_now + 1);
                            }
                        },
                        {
                            // 返回概览
                            let set_view = set_me_view.clone();
                            move || {
                                let _ = set_view.call(MeView::Overview);
                            }
                        },
                        {
                            // 重试 / 刷新：递增 me_refresh → "me-load" effect 的 dep
                            // 变化 → 重新拉取三套数据。
                            // 光改共享槽不够：那不会让 Root 变脏 → view 不重跑 →
                            // `use_effect("me-load", (.., *me_refresh.lock()..))` 的
                            // dep 永远不会重新求值，按钮点了完全没有反应。因此顺手
                            // 投一条 `Refresh`——它不改任何 state，只请求 reactor
                            // 重新 view 一次（与后台任务写完共享槽后投 Refresh 同源）。
                            let refresh = me_refresh.clone();
                            let sender = cx.sender();
                            move || {
                                *refresh.lock().unwrap() += 1;
                                let _ = sender.send(RootMsg::Refresh);
                            }
                        },
                        {
                            let set_view = set_me_view.clone();
                            move |v: MeView| {
                                let _ = set_view.call(v);
                            }
                        },
                        // 点身份卡 → 打开自己的 UP 空间独立窗口（mid 来自 nav 缓存）
                        move || {
                            if space_mid != 0 {
                                crate::window::up::open_up_window(space_mid);
                            }
                        },
                    )
                }
            }
            Route::Settings => {
                // CDN 测速结果持锁借用（不 clone 整表）：设置页重渲染（切换任意
                // 偏好都会触发）不再深拷贝测速结果列表
                let cdn_speeds_guard = cdn_speeds.lock().unwrap();
                ui::page::settings::settings_ui(
                    &cdn_speeds_guard,
                    *cdn_busy.lock().unwrap(),
                    {
                        let set_version = set_cdn_version.clone();
                        move |names: Vec<String>| {
                            crate::api::cdn::select_multi(&names);
                            let _ = set_version.call(cdn_version + 1); // 即时反馈选中态
                        }
                    },
                    {
                        let set_req = set_cdn_test_request.clone();
                        move || {
                            let _ = set_req.call(cdn_test_request + 1);
                        }
                    },
                    crate::prefs::appearance::get(),
                    {
                        // 打开「外观」设置窗口。材质 / 浓度 / 透明度 / 边框 / 圆角
                        // 都在那边改，改完由 `appearance::set` 广播回本窗口重绘。
                        move || {
                            crate::core::window_bus::request(
                                crate::core::window_bus::WindowRequest::Appearance,
                            )
                        }
                    },
                    prefer_qn,
                    {
                        // 偏好画质切换：持久化 + 更新 state（即时反馈选中态）。
                        // 播放窗口 detail 拉流时从文件读取生效。
                        let set_prefer = set_prefer_qn.clone();
                        let set_version = set_cdn_version.clone();
                        move |qn: u64| {
                            crate::prefs::playback::save(qn);
                            let _ = set_prefer.call(qn);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // ===== 主题色 / 音质偏好 =====
                    crate::prefs::theme::accent_argb(),
                    {
                        // 强调色切换（预设色块/选色盘）：持久化 + 立即生效
                        let set_version = set_cdn_version.clone();
                        move |argb: u32| {
                            crate::prefs::theme::set_accent(argb);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // 音质偏好：传 state（与 prefer_qn 同款；state 由持久化恢复、切换时同步写盘）
                    audio_qn,
                    {
                        // 音质偏好切换：持久化 + 即时反馈
                        let set_aq = set_audio_qn.clone();
                        let set_version = set_cdn_version.clone();
                        move |aq: u64| {
                            crate::prefs::audio::save(aq);
                            let _ = set_aq.call(aq);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // ===== 空降助手（SponsorBlock）=====
                    crate::prefs::sponsorblock::snapshot(),
                    {
                        let set_version = set_cdn_version.clone();
                        move |s: crate::prefs::sponsorblock::Settings| {
                            crate::prefs::sponsorblock::save(s);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                    // ===== 首页推荐算法：传 state（由持久化恢复、切换时同步写盘）=====
                    feed_mode_state,
                    {
                        let set_mode = set_feed_mode_state.clone();
                        let set_version = set_cdn_version.clone();
                        move |m: u8| {
                            crate::prefs::feed_mode::save_u8(m);
                            let _ = set_mode.call(m);
                            let _ = set_version.call(cdn_version + 1);
                        }
                    },
                )
                .into()
            }
            Route::About => ui::page::settings::about_ui({
                let set_route = set_route.clone();
                move || {
                    let _ = set_route.call(Route::Settings);
                }
            }),
        };
        // 页面级 key（旧 `.with_key("page:xxx")`）：新版 `.with_key` 已删除，
        // 等价写法是把页面包进 keyed fragment —— key 仍按路由取，reconciler
        // 因此能把"换页"识别为替换而非就地 diff（旧注释：避免首页重影搜索内容）。
        let content: View = View::keyed_fragment([KeyedView::new(selected_tag.clone(), content)]);

        // 导航项：新版 `NavViewItem` 已删除 → `NavigationViewItem::new()` +
        // `.slot(NavigationViewItemSlot::Icon, SymbolIcon::new().symbol(..))`；
        // 选中态不再由 `NavigationView::selected_tag` 指定（该 API 不存在），
        // 改为逐项 `.is_selected(tag == selected_tag)`，事件走
        // `on_selected_tag_changed`（payload 是 Option<String>）。
        // 注意：`NavigationViewItem` 的槽位方法（`slot`/`slots`）会消费 builder
        // 并返回 View，必须最后调用。
        let nav_item = |label: &str, symbol: Symbol, tag: &'static str| -> KeyedView {
            KeyedView::new(
                tag,
                NavigationViewItem::new()
                    .tag(tag)
                    .is_selected(selected_tag == tag)
                    .content(label)
                    .icon(SymbolIcon::new().symbol(symbol)),
            )
        };
        let menu_items = vec![
            nav_item("首页", Symbol::Home, "home"),
            // 搜索独立入口：点击即进入搜索页。`on_selected_tag_changed` 走的是
            // NavigationView 的 SelectionChanged（选中项变化才触发），所以
            // **每次从别的页面切进来**都会落到搜索首页（走 `RootMsg::SearchHome`：
            // 空关键词 = 搜索首页 tab + 热搜 + 历史），不再带上上次的关键词。
            // 结果页 → 搜索首页的"返回"入口需要 search.rs 侧加按钮（复用同一条
            // SearchHome 消息），见该消息的说明。
            nav_item("搜索", Symbol::Find, "search"),
            nav_item("直播", Symbol::Video, "live"),
            nav_item("我的", Symbol::Contact, "me"),
            nav_item("设置", Symbol::Setting, "settings"),
            // 关于：独立导航项（WinUI Gallery 同款位置——导航末尾）
            nav_item("关于", Symbol::Help, "about"),
        ];

        // 自定义标题栏 + NavigationView 主体 + FPS 面板（右下角）
        // 必须用 grid 双行（Auto/STAR）而非 vstack：vstack 沿垂直方向给子元素无限
        // 高度约束，NavigationView 高度=内容高度 → Content 区塌陷 → ScrollViewer
        // 被内容撑开、scrollable=0，首页永远滚不动。STAR 行给有限高约束，NavigationView
        // 填满窗口剩余高度，Content 区内的 ScrollViewer 才能滚动/分页。
        // 属性/槽位一律在 `.children(..)` 之前挂：新版 builder 的 `children()` /
        // `slot()` 会消费 builder 并返回 `View`。
        // 内容区让材质透出来。
        //
        // NavigationView 默认模板把 Content 底画成一层半透明的
        // `NavigationViewContentBackground`，它盖住整个客户区——材质就算生效也只在
        // 标题栏一条缝里看得见，这是"切换四种材质毫无区别"的直接原因。模板通过本
        // 元素的资源查找链解析这个键，所以覆写成全透明画刷即可；选"无"材质时保持
        // 原样，让系统主题底显示出来。
        let transparent_content = crate::prefs::appearance::get().content_should_be_transparent();

        let main_content: View = Grid::new()
            .columns([GridLength::STAR])
            .rows([GridLength::Auto, GridLength::STAR])
            // 内容区中性底色由上面的 `transparent_content` 决定（见那里的说明）。
            .children((
                TitleBar::new()
                    .title("Bili-rs")
                    .is_back_button_visible(false)
                    .grid_row(0),
                NavigationView::new()
                    .pane_title("Bili-rs")
                    .pane_display_mode(NavigationViewPaneDisplayMode::Left)
                    .open_pane_length(200.0)
                    .is_settings_visible(false)
                    .is_back_button_visible(NavigationViewBackButtonVisible::Collapsed)
                    // 没有 Header 槽位时关掉常驻表头，否则内容区上方会留一块
                    // 空表头（官方 gallery shell.rs 同款设置）。
                    .always_show_header(false)
                    .resource_overrides(transparent_content.then(|| {
                        ResourceOverrides::new().set(
                            "NavigationViewContentBackground",
                            Color {
                                a: 0,
                                r: 0,
                                g: 0,
                                b: 0,
                            },
                        )
                    }))
                    // `IsPaneOpen` 是受控属性：必须每次渲染声明 + 用反馈事件回写
                    // state，否则汉堡按钮切换后 Pane 宽度与菜单项视觉会脱节
                    // （左侧空白、只剩图标）。见 `Root::pane_open` 的说明。
                    .is_pane_open(self.pane_open)
                    .on_is_pane_open_changed(cx.callback(RootMsg::SetPaneOpen))
                    .grid_row(1)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .vertical_alignment(VerticalAlignment::Stretch)
                    .on_selected_tag_changed({
                        let set_route = set_route.clone();
                        // 导航「搜索」= 回搜索首页（热搜榜 + 最近搜索），**不带**上次
                        // 关键词：`search.rs` 只在关键词为空时才渲染搜索首页（它那边
                        // 靠 `Route::Search` 的关键词做这个分支），旧实现把上次的
                        // `search_keyword` 塞进去 → 只要搜过一次就再也回不到热搜页
                        //（关键词只在内存里，重启才恢复）。
                        // 走 `SearchHome` 消息而不是「路由 + 关键词」两条 Set：清
                        // 关键词 / 页码 / 错误是一个原子状态复位，也是结果页那个
                        // "返回搜索首页"按钮将来要复用的同一条入口。
                        // `ViewContext::callback` 要的是 `Fn(T) -> Message`（函数或
                        // 闭包），**不能**直接把枚举变体当函数传（unit 变体不是
                        // 函数项）——包一层闭包，T 取 `()`（调用点是 `.call(())`）。
                        let set_search_home = cx.callback(|_: ()| RootMsg::SearchHome);
                        move |tag: Option<String>| {
                            let Some(tag) = tag else { return };
                            crate::core::diag::diag(format!("[nav] selected {tag}"));
                            match tag.as_str() {
                                "home" => {
                                    let _ = set_route.call(Route::Home);
                                }
                                // 空关键词进搜索首页（tab + 热搜 + 历史）：见上方说明
                                "search" => {
                                    let _ = set_search_home.call(());
                                }
                                "live" => {
                                    let _ = set_route.call(Route::Live);
                                }
                                "me" => {
                                    // 重新进入"我的"回到概览（子视图状态保留，再进时展示）
                                    let set_me_view = set_me_view.clone();
                                    let _ = set_me_view.call(MeView::Overview);
                                    let _ = set_route.call(Route::Me);
                                }
                                "settings" => {
                                    let _ = set_route.call(Route::Settings);
                                }
                                "about" => {
                                    let _ = set_route.call(Route::About);
                                }
                                _ => {}
                            }
                        }
                    })
                    .menu_items(menu_items)
                    .content(content),
            ))
            .into();
        // 首页浮动刷新按钮（仅首页显示，右下角）：点击重置分页回第一页重拉。
        // 叠加在主窗口根 grid（与 FPS 面板同层）——scroll_viewer 上叠放浮动
        // 控件交互不可靠且随滚动区裁剪，根 grid 层固定视口右下角。
        let home_refresh: View = if matches!(&route, Route::Home) {
            // 加载中显示白色转圈（ProgressRing），完成后恢复 ↻——给点击明确的
            // 动画反馈，避免"以为没反应"连点触发多次刷新。
            // 旧写法 `matches!(&feed_mutation, MutationState::Loading)` → 读忙槽
            let loading = *feed_busy.lock().unwrap();
            let inner: View = if loading {
                // TODO(恢复): 旧代码给转圈设白色 foreground；新版 ProgressRing 未
                // 暴露 foreground（LayoutControl 里也没有），先用默认前景色。
                ProgressRing::new()
                    .is_active(true)
                    .is_indeterminate(true)
                    .width(22.0)
                    .height(22.0)
                    .into()
            } else {
                crate::ui::kit::text_block("↻")
                    .font_size(22.0)
                    .foreground(Color {
                        a: 255,
                        r: 0xFF,
                        g: 0xFF,
                        b: 0xFF,
                    })
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .vertical_alignment(VerticalAlignment::Center)
                    .into()
            };
            // 属性必须在 `.content(..)` 之前挂（`content()` 消费 builder 返回 View）
            Border::new()
                .background(Color {
                    a: 255,
                    r: 0xFB,
                    g: 0x72,
                    b: 0x99,
                })
                .corner_radius(24.0)
                .width(48.0)
                .height(48.0)
                .margin(16.0)
                .horizontal_alignment(HorizontalAlignment::Right)
                .vertical_alignment(VerticalAlignment::Bottom)
                // 旧 `.on_tapped(..)`：新版 Tapped 路由事件整体移除 →
                // `on_pointer_released`（鼠标/触摸抬起）等价触发。
                .on_pointer_released({
                    let fire = fire_feed.clone();
                    let refresh_flag = feed_refresh.clone();
                    let set_visible = set_feed_pull_visible.clone();
                    move |_info: PointerEventInfo| {
                        if loading {
                            return; // 加载中忽略点击，防止连发刷新
                        }
                        *refresh_flag.lock().unwrap() = true;
                        let _ = set_visible.call(true); // 弹出悬浮刷新浮窗（与滚轮/分隔卡一致）
                        fire();
                    }
                })
                .content(inner)
                .into()
        } else {
            View::empty()
        };
        Grid::new()
            .children((
                main_content,
                home_refresh,
                ui::page::login::login_dialog(ui::page::login::LoginInput {
                    open: login_open,
                    // LoginInput 的两个回调是 `Callback<()>`（不是裸闭包）：
                    // cx.message(..) 返回的 callback 每次调用 clone 消息入队。
                    on_close: cx.message(RootMsg::SetLoginOpen(false)),
                    on_logged_in: cx.message(RootMsg::SetLoggedIn(true)),
                }),
            ))
            .into()
    }
}

/// 应用入口（`main.rs` 调用）：启动根组件 Reactor 应用。
///
/// 直接返回 `App::run_component` 的结果（`windows_core::Result<()>`，与
/// `main` 的返回类型一致）——启动失败（无活动发布、线程池提交失败等）交给
/// main 统一处理，不再在这里 unwrap 崩掉（旧写法是 `..unwrap()`）。
pub fn run() -> windows_core::Result<()> {
    App::run_component::<Root>(())
}

/// 主窗口 UI 帧计数（FPS 面板）
static MAIN_UI_FRAMES: AtomicU64 = AtomicU64::new(0);

/// 首页"上次看到这里"刷新时间戳：直接从系统取本地时间 `MM-DD HH:MM`
fn now_break_time() -> String {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    unsafe extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTime);
    }
    let mut t = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut t) };
    format!("{:02}-{:02} {:02}:{:02}", t.month, t.day, t.hour, t.minute)
}

// ---- 搜索历史（本地文件持久化：static 单例 + 写盘同步）----

fn search_history_path() -> std::path::PathBuf {
    crate::core::storage::data_dir().join("search_history.txt")
}

fn search_history_load() -> Vec<String> {
    std::fs::read_to_string(search_history_path())
        .ok()
        .map(|s| {
            s.lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// 搜索历史单例（惰性载入；供顶部搜索框下拉空态读取）
fn search_history_cell() -> &'static std::sync::Mutex<Vec<String>> {
    static CELL: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| std::sync::Mutex::new(search_history_load()))
}

/// 记录一条搜索历史（去重置顶 + 上限 20 + 写盘）。UI 线程调用。
fn search_history_push(kw: &str) {
    let kw = kw.trim();
    if kw.is_empty() {
        return;
    }
    let mut h = search_history_cell().lock().unwrap();
    h.retain(|x| x != kw);
    h.insert(0, kw.to_string());
    h.truncate(20);
    let _ = std::fs::write(search_history_path(), h.join("\n"));
}

/// 删除单条搜索历史（按索引；越界忽略）+ 写盘。UI 线程调用。
fn search_history_remove(idx: usize) {
    let mut h = search_history_cell().lock().unwrap();
    if idx >= h.len() {
        return;
    }
    h.remove(idx);
    let _ = std::fs::write(search_history_path(), h.join("\n"));
}

/// 清空全部搜索历史 + 写盘。UI 线程调用。
fn search_history_clear() {
    let mut h = search_history_cell().lock().unwrap();
    h.clear();
    let _ = std::fs::write(search_history_path(), String::new());
}

/// 按 bvid 去重（保留首次出现顺序）。
///
/// 首页瀑布流卡片的 keyed 集合 key 直接取 bvid（`src/ui/home.rs` 的
/// `children.push((item.bvid.clone(), ..))`），而上游 `feed_page` 不保证唯一、
/// 刷新分支又会把游标重置回已用区间（`(13, 2)`）——重复 bvid 会撞 reactive
/// keyed 集合的唯一约束（reactor `DuplicateKey`，**整帧渲染命令被丢弃**），
/// 用户侧表现为同一张卡片出现两次、列表卡住不动。
fn dedup_feed(list: Vec<FeedItem>) -> Vec<FeedItem> {
    // 用 bvid 的 String 副本做索引：`HashSet<&str>` 会把 `list` 借出去，
    // 之后就没法把元素搬进结果集了（元素本身不复制）。
    let mut seen: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(list.len());
    list.into_iter()
        .filter(|item| seen.insert(item.bvid.clone()))
        .collect()
}

// ===== 后台任务与定时器（非 trait 方法，单独一个 impl 块）=====
// 旧 `trigger.fire(闭包)` 的"后台执行"半边：任务体跑在线程池上
// （`spawn_background` 要求闭包 Send + 'static），完成消息由 update 处理。
impl Root {
    /// 启动 / 续接 tick 自唤醒链：一拍 `set_timeout`，到点在 `update` 里
    /// 消费开窗总线并续下一拍。
    ///
    /// `ComponentTimer` 取出即 Drop（Drop = cancel），所以必须存在字段里；
    /// 续约前先 take() 显式取消上一拍，避免同一时刻存在两条链。
    fn arm_tick(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.tick_timer.take() {
            t.cancel();
        }
        match cx.set_timeout(Duration::from_millis(TICK_PERIOD_MS), RootMsg::Tick) {
            Ok(t) => self.tick_timer = Some(t),
            // 定时器创建失败（ThreadPoolTimer 分配失败）：链断在本拍，之后
            // 开窗 / 封面唤醒都收不到 tick —— 留诊断便于定位。
            Err(e) => crate::core::diag::diag(format!("[tick] 定时器创建失败，tick 链中断: {e}")),
        }
    }

    /// 提交去抖后的 content_w（`CommitContentW` 与"定时器不可用"两条路径共用）。
    fn commit_content_w(&mut self) {
        if let Some(w) = self.pending_content_w.take() {
            // 已在提交值附近（<0.5px）不重复提交，避免无谓重排
            if !self
                .content_w_committed
                .is_some_and(|c| (c - w).abs() < 0.5)
            {
                self.content_w_committed = Some(w);
            }
        }
    }

    /// 首页拉取（PiliPlus 式统一通道）：游标指向哪页拉哪页；刷新时新推荐整体
    /// 置顶、旧内容续尾（旧列表过长只留前 50）、交界插"上次看到这里"分隔卡、
    /// 分页游标重置回第 2 页。所有状态走 `Arc<Mutex>`（任务闭包要求 `Send`）。
    fn spawn_feed(&self, cx: &ComponentContext<Self>) {
        let feed = self.feed.clone();
        let err = self.feed_error.clone();
        let break_ref = self.feed_break.clone();
        let cursor = self.feed_cursor.clone();
        let refresh_flag = self.feed_refresh.clone();
        let break_time = self.feed_break_time.clone();
        cx.spawn_background_with_rejection(
            move |_cancel| {
                // 刷新标志**读取即消费**：只在成功分支清位的话，`Err(e)` 分支
                // 漏清 → 标志永久为 true → 之后所有分页/触底都按 refresh 语义
                // 执行（旧列表续尾、插分隔卡、游标重置），列表与游标全乱。
                // take() 让"谁读到谁负责"，被拒绝的任务（任务体不跑）也不会
                // 把标志留在错误状态上。
                let is_refresh = std::mem::take(&mut *refresh_flag.lock().unwrap());
                let (fresh_idx, fetch_row) = *cursor.lock().unwrap();
                // 首屏（游标 (1,1)）一次拉多页合并：瀑布流需要内容远超一屏，
                // 否则 ScrollViewer scrollable=0 → 滚轮无效、分页永不触发。
                let is_first = !is_refresh && (fresh_idx, fetch_row) == (1, 1);
                let fetched: std::result::Result<Vec<FeedItem>, String> = if is_first {
                    let mut acc = Vec::new();
                    let mut fatal = None;
                    if crate::prefs::feed_mode::mode_u8() == 1 {
                        // APP 接口：单次请求返回 8-10 条，首屏只调一次
                        // （循环多次会触发限频导致空响应）
                        match api::video::feed_page(1, 1, is_refresh) {
                            Ok(l) => acc = l,
                            Err(e) => fatal = Some(e),
                        }
                    } else {
                        for page in 0..HOME_FIRST_PAGES {
                            match api::video::feed_page(1 + page * 12, 1, is_refresh) {
                                Ok(mut l) => acc.append(&mut l),
                                Err(e) => {
                                    fatal = Some(e);
                                    break;
                                }
                            }
                        }
                    }
                    if acc.is_empty() {
                        Err(fatal.unwrap_or_else(|| "首屏加载失败".to_string()))
                    } else {
                        Ok(acc)
                    }
                } else if !is_refresh && feed.lock().unwrap().len() >= FEED_PAGE_CAP {
                    // 分页已达保留上限（FEED_PAGE_CAP）：跳过本次请求。不追加也
                    // 不丢弃 → 列表长度不变、ScrollViewer 内容高度不变，无滚动
                    // 跳动。用户反馈瀑布流保留"几十条"即可，过多看不过来；
                    // 想继续看新内容 → 回顶下拉刷新（新推荐整体置顶）。
                    Ok(Vec::new())
                } else {
                    api::video::feed_page(fresh_idx, fetch_row, is_refresh)
                };
                match fetched {
                    Ok(list) => {
                        // 后台并发预下载本页封面到磁盘缓存；完成后置 COVER_READY，
                        // 由根 tick 触发重渲染，把 Image 从网络 URI 换成本地
                        // file://（秒开）。
                        crate::core::image_cache::ensure_cached_with(
                            list.iter().map(|it| it.cover.clone()).collect(),
                            Some(Box::new(|| mark_cover_ready())),
                        );
                        let mut guard = feed.lock().unwrap();
                        if is_refresh {
                            // 刷新：新数据整体置顶，旧内容续尾，分隔卡插交界。
                            // 两侧都要按 bvid 去重：
                            //  * 新内容自身可能重复（`feed_page` 不保证唯一；
                            //    首屏更是多页合并来的）；
                            //  * 本分支又把游标重置回 `(13, 2)`——恰好落在首屏
                            //    已经用过的取值区间上，新旧列表重叠几乎是必然的。
                            // 重复 bvid 会撞 keyed 集合唯一约束（DuplicateKey，
                            // 整帧渲染命令被丢弃）→ 同一张卡片出现两次且列表卡住。
                            let old = std::mem::take(&mut *guard);
                            let mut combined = dedup_feed(list);
                            // 分隔卡位置 = 去重后的**新内容**长度（不是原始 list
                            // 长度：被去重掉的那几条不参与"新内容"计数）。
                            let b = combined.len();
                            // 旧内容过长只留前 50（原有语义，先截断再去重）
                            let mut old: Vec<FeedItem> = if old.len() > 200 {
                                old.into_iter().take(50).collect()
                            } else {
                                old
                            };
                            {
                                // `known` 借用 combined，作用域内不能再改 combined
                                // → 先筛 old、再 append。块结束即 drop 借用。
                                let known: std::collections::HashSet<&str> =
                                    combined.iter().map(|i| i.bvid.as_str()).collect();
                                old.retain(|i| !known.contains(i.bvid.as_str()));
                            }
                            combined.append(&mut old);
                            *guard = combined;
                            drop(guard);
                            *break_ref.lock().unwrap() = Some(b);
                            *break_time.lock().unwrap() = Some(now_break_time());
                            *cursor.lock().unwrap() = (13, 2);
                            // 刷新标志已在本任务开头 take() 消费掉，这里不再清位
                            // ——否则会把"本任务进行中用户又点的刷新"意图一起抹掉。
                        } else {
                            if (fresh_idx, fetch_row) == (1, 1) {
                                // 首屏：整体赋值（多页合并，跨页可能撞 bvid）
                                *guard = dedup_feed(list);
                                *break_ref.lock().unwrap() = None;
                            } else {
                                // 分页：末尾追加，但先去掉与已有列表重复的项——
                                // 重复 bvid 撞 keyed 集合唯一约束（见 `dedup_feed`）。
                                let filtered = {
                                    // `guard.iter()` 的借用必须在 extend 之前结束，
                                    // 所以把索引建在块作用域里，块结束即 drop。
                                    let known: std::collections::HashSet<&str> =
                                        guard.iter().map(|i| i.bvid.as_str()).collect();
                                    dedup_feed(list)
                                        .into_iter()
                                        .filter(|i| !known.contains(i.bvid.as_str()))
                                        .collect::<Vec<_>>()
                                };
                                guard.extend(filtered);
                                // 内存 cap（FEED_PAGE_CAP 已拦截空请求，这里是兜底）：
                                // 超过上限丢弃最旧，防止 FeedItem 无限堆积 + 瀑布流
                                // 卡片全量常驻内存。
                                if guard.len() > FEED_PAGE_CAP {
                                    let excess = guard.len() - FEED_PAGE_CAP;
                                    guard.drain(..excess);
                                }
                            }
                            drop(guard);
                            *cursor.lock().unwrap() = (fresh_idx + 12, fetch_row + 1);
                        }
                        *err.lock().unwrap() = None;
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e);
                    }
                }
                RootMsg::FeedDone
            },
            RootMsg::FeedDone,
        );
    }

    /// 直播列表拉取：按当前 tab 拉取列表 → 后台并发缓存封面（完成后置
    /// COVER_READY → 重渲染切本地 file:// URI）→ 填充列表。cur==0 走推荐
    /// （一次拉多页）；cur>0 走分区接口（每页 20 条，page==1 替换、>1 追加去重）。
    ///
    /// 忙/防连发（`live_loading`）由 `update` 的 `LiveFire` 分支在启动前置位，
    /// 任务结束时清位——旧实现在 fire 外层闭包里做同一件事。
    fn spawn_live(&self, cx: &ComponentContext<Self>) {
        let rooms = self.live_rooms.clone();
        let err = self.live_error.clone();
        let cur_ref = self.live_cur_ref.clone();
        let page_ref = self.live_page.clone();
        let has_more = self.live_has_more.clone();
        let loading = self.live_loading.clone();
        cx.spawn_background_with_rejection(
            move |_cancel| {
                let cur = *cur_ref.lock().unwrap();
                let page = *page_ref.lock().unwrap();
                let result = if cur == 0 {
                    api::live::live_recommend()
                } else {
                    api::live::live_room_by_area(cur, page)
                };
                *loading.lock().unwrap() = false;
                match result {
                    Ok(list) => {
                        // 首屏空列表（真 0 条分区，如深夜无人播的购物区）：
                        // 置空态文案让 UI 退出"正在加载"转圈分支——否则 items 空
                        // + error None 永远显示加载中（用户反馈"分区一直转圈"）。
                        if page == 1 && list.is_empty() {
                            *err.lock().unwrap() = Some("该分区暂无直播".to_string());
                        } else {
                            *err.lock().unwrap() = None;
                        }
                        crate::core::image_cache::ensure_cached_with(
                            list.iter().map(|it| it.cover.clone()).collect(),
                            Some(Box::new(|| mark_cover_ready())),
                        );
                        // 先算"是否还有更多"（list 随后被移动进列表）
                        let has_more_next = cur != 0 && list.len() >= 20;
                        let mut g = rooms.lock().unwrap();
                        if page == 1 {
                            *g = list;
                        } else {
                            // 滚动分页追加，按 room_id 去重（分区流跨页可能重复）。
                            // 用 HashSet 建一次索引再过滤，而不是对新页每一项
                            // 遍历整表 `iter().any`——那是 O(已加载 × 新页) 的
                            // 平方级扫描，分区翻到十几页后每次追加都是上万次比较。
                            // 同时 `into_iter` 直接搬走元素，省掉原来的逐项 clone。
                            let known: std::collections::HashSet<_> =
                                g.iter().map(|x| x.room_id).collect();
                            g.extend(
                                list.into_iter()
                                    .filter(|item| !known.contains(&item.room_id)),
                            );
                        }
                        drop(g);
                        *has_more.lock().unwrap() = has_more_next;
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e);
                    }
                }
                RootMsg::LiveDone
            },
            RootMsg::LiveDone,
        );
    }

    /// 直播父分区 tab 懒加载（成功才置 loaded——拉取失败可重试）。
    /// 旧实现把这个网络请求直接放在 effect（UI 线程）里同步执行，迁移到
    /// `spawn_background`：同样一次 nav 级请求，不该占 UI 线程。
    fn spawn_live_tabs(&self, cx: &ComponentContext<Self>) {
        let tabs = self.live_tabs.clone();
        let loaded = self.live_tabs_loaded.clone();
        cx.spawn_background(move |_cancel| {
            match api::live::live_area_list() {
                Ok(list) => {
                    *tabs.lock().unwrap() = list;
                    *loaded.lock().unwrap() = true;
                }
                Err(e) => crate::core::diag::diag(format!("[live] 分区列表拉取失败: {e}")),
            }
            RootMsg::Refresh
        });
    }

    /// 应用启动：拉热搜（一次；失败静默，仅影响搜索框下拉/热搜条）。
    fn spawn_hotwords(&self, cx: &ComponentContext<Self>) {
        let hot = self.search_hot.clone();
        cx.spawn_background(move |_cancel| {
            if let Ok(list) = api::video::search_hotwords() {
                *hot.lock().unwrap() = list;
            }
            RootMsg::Refresh
        });
    }

    /// 搜索：把结果写回共享槽（页 1 清空续传，其余追加）。
    ///
    /// 网络请求必须在后台线程跑：搜索接口带 WBI 签名，偶尔慢（数秒）。
    /// 原来在 UI 线程同步执行 → 提交"rust"后 UI 主线程阻塞 ~18s，用户看到
    /// "卡住不动"，XAML 文本输入管道超时 → stowed exception 崩溃
    /// （WER 异常 88000fa8）。`spawn_background` 本身就跑在线程池上，因此
    /// 不再需要旧实现里那层 `std::thread::spawn`。
    /// 并发引入"过期响应覆盖新结果"竞态：翻页/换词时旧请求可能后完成 →
    /// 用请求序号丢弃非最新响应。
    fn spawn_search(
        &self,
        cx: &ComponentContext<Self>,
        kw: String,
        page: u32,
        kind: SearchKind,
        replace: bool,
    ) {
        let items = self.search_items.clone();
        let total = self.search_total.clone();
        let err = self.search_error.clone();
        cx.spawn_background_with_rejection(
            move |_cancel| {
                let seq = SEARCH_REQ_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
                crate::core::diag::diag(format!(
                    "[search] bg start seq={seq} kw=\"{kw}\" p{page} kind={kind:?}"
                ));
                // catch_unwind：后台线程 panic 不再杀进程（Rust panic 若跨 FFI
                // 边界会以 stowed exception 崩溃），捕获记录后返回，UI 保持可用。
                let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    api::video::search_by_kind(kind, &kw, page)
                }));
                let result = match guarded {
                    Ok(r) => r,
                    Err(payload) => {
                        let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                            s.to_string()
                        } else if let Some(s) = payload.downcast_ref::<String>() {
                            s.clone()
                        } else {
                            "unknown panic".into()
                        };
                        crate::core::diag::diag(format!("[search] bg PANIC seq={seq}: {msg}"));
                        return RootMsg::SearchDone;
                    }
                };
                match result {
                    Ok((list, t)) => {
                        crate::core::diag::diag(format!(
                            "[search] bg resp ok seq={seq} {} items",
                            list.len()
                        ));
                        // 后台预下载本页封面到磁盘缓存（复用 img_cache：下次渲染
                        // local_uri 命中直接读本地文件，避免重复网络下载 + 每次渲染 stat）。
                        // on_done 在后台线程置 COVER_READY，由根 tick 触发一次重渲染。
                        let covers: Vec<String> = list.iter().map(|it| it.cover.clone()).collect();
                        crate::core::image_cache::ensure_cached_with(
                            covers,
                            Some(Box::new(|| mark_cover_ready())),
                        );
                        // 期间用户又发起新搜索/翻页（序号已递增）→ 丢弃本次过期结果
                        if SEARCH_REQ_SEQ.load(Ordering::Relaxed) != seq {
                            return RootMsg::SearchDone;
                        }
                        let mut guard = items.lock().unwrap();
                        if replace || page == 1 {
                            *guard = list;
                        } else {
                            // 追加：**绝不从头部丢弃**（旧实现在这里 drain 最旧 90 条
                            // 之外的内容，后果是用户翻到后面时列表顶部凭空消失、内容
                            // 高度反复抖动 → 触底判据反复命中 → search_page 一路失控
                            // 冲到末页）。到上限就停止追加，语义与首页 FEED_PAGE_CAP
                            // 的"到顶不再请求"一致。
                            guard.extend(list);
                            if guard.len() > SEARCH_MAX_ITEMS {
                                guard.truncate(SEARCH_MAX_ITEMS);
                            }
                        }
                        drop(guard);
                        *total.lock().unwrap() = t;
                        *err.lock().unwrap() = None;
                    }
                    Err(e) => {
                        if SEARCH_REQ_SEQ.load(Ordering::Relaxed) != seq {
                            return RootMsg::SearchDone;
                        }
                        crate::core::diag::diag(format!("[search] bg resp err seq={seq} {e:?}"));
                        *err.lock().unwrap() = Some(e);
                    }
                }
                RootMsg::SearchDone
            },
            RootMsg::SearchDone,
        );
    }

    /// "我的"页：一次性拉取历史 / 收藏夹 / 稍后再看三套数据（私密 Tab 的后端；
    /// `me_refresh` 递增可重试/刷新）。
    fn spawn_me_load(&self, cx: &ComponentContext<Self>) {
        let folders = self.me_folders.clone();
        let history = self.me_history.clone();
        let history_max = self.me_history_max.clone();
        let toview = self.me_toview.clone();
        let err = self.me_error.clone();
        cx.spawn_background_with_rejection(
            move |_cancel| {
                // 三套独立拉取；单套失败不阻塞其余（错误聚合显示在对应 Tab）
                if let Err(e) = api::fav::history_list(None).map(|(list, next)| {
                    *history.lock().unwrap() = list;
                    *history_max.lock().unwrap() = next;
                }) {
                    *err.lock().unwrap() = Some(format!("历史: {e}"));
                }
                // 收藏夹 + 稍后再看
                if let Err(e) = (|| -> std::result::Result<(), String> {
                    let mid = api::auth::nav()?.map(|u| u.mid).unwrap_or(0);
                    if mid == 0 {
                        return Err("未获取到登录用户信息".to_string());
                    }
                    api::fav::fav_folders(mid).map(|list| *folders.lock().unwrap() = list)
                })() {
                    *err.lock().unwrap() = Some(format!("收藏: {e}"));
                }
                if let Err(e) =
                    api::fav::toview_list().map(|list| *toview.lock().unwrap() = list)
                {
                    *err.lock().unwrap() = Some(format!("稍后再看: {e}"));
                }
                RootMsg::MeDone
            },
            RootMsg::MeDone,
        );
    }

    /// 历史记录"加载更多"：以游标追加下一页。
    fn spawn_me_history_more(&self, cx: &ComponentContext<Self>) {
        // 已到本地保留上限就不再请求：历史游标可以一直往下拉，不拦的话列表
        // 会无界增长（见 `ME_HISTORY_CAP`）。放在最前面是为了连网络请求都省掉。
        if self.me_history.lock().unwrap().len() >= ME_HISTORY_CAP {
            return;
        }
        let history = self.me_history.clone();
        let history_max = self.me_history_max.clone();
        let err = self.me_error.clone();
        cx.spawn_background_with_rejection(
            move |_cancel| {
                let max = *history_max.lock().unwrap();
                match api::fav::history_list(max) {
                    Ok((list, next)) => {
                        // 游标是否延续由服务层按"原始页满页"裁决（list 可能为
                        // archive 过滤后的空集，但满页时仍有下一页）——这里
                        // 不能再按 list.is_empty() 置 None，会提前误判到底。
                        let mut g = history.lock().unwrap();
                        if g.len() < ME_HISTORY_CAP {
                            g.extend(list);
                        }
                        drop(g);
                        *history_max.lock().unwrap() = next;
                        *err.lock().unwrap() = None;
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e);
                    }
                }
                RootMsg::MeDone
            },
            RootMsg::MeDone,
        );
    }

    /// 收藏夹展开：拉该夹视频（media_id == 0 表示刚收起 → 清空即可，不清忙槽）。
    fn spawn_fav_detail(&self, cx: &ComponentContext<Self>) {
        let fav_videos = self.me_fav_videos.clone();
        let media_id = self.me_fav_cur.lock().unwrap().0;
        if media_id == 0 {
            *fav_videos.lock().unwrap() = Vec::new();
            *self.me_busy.lock().unwrap() = false;
            return;
        }
        cx.spawn_background_with_rejection(
            move |_cancel| {
                match api::fav::fav_folder_videos(media_id) {
                    Ok(list) => *fav_videos.lock().unwrap() = list,
                    Err(e) => crate::core::diag::diag(format!("[me] 收藏夹 {media_id} 视频拉取失败: {e}")),
                }
                RootMsg::MeDone
            },
            RootMsg::MeDone,
        );
    }

    /// CDN 测速：串行执行（并行会分薄带宽导致每测速都很慢）。
    fn spawn_cdn_test(&self, cx: &ComponentContext<Self>) {
        let speeds = self.cdn_speeds.clone();
        cx.spawn_background_with_rejection(
            move |_cancel| {
                for cdn in crate::api::cdn::CDN_LIST {
                    if cdn.host.is_empty() {
                        continue;
                    }
                    if let Ok(r) = api::video::cdn_speed_test(cdn) {
                        let mut guard = speeds.lock().unwrap();
                        if let Some(slot) = guard.iter_mut().find(|(n, _, _)| *n == cdn.name) {
                            slot.1 = r.video_mbs;
                            slot.2 = r.audio_mbs;
                        } else {
                            guard.push((cdn.name.to_string(), r.video_mbs, r.audio_mbs));
                        }
                        drop(guard);
                        std::fs::write(
                            std::env::temp_dir().join("bili-rs-cdn-test.log"),
                            format!(
                                "{} ok V={:.2} A={:.2} MB/s\n",
                                cdn.name, r.video_mbs, r.audio_mbs
                            ),
                        )
                        .ok();
                    }
                }
                RootMsg::CdnDone
            },
            RootMsg::CdnDone,
        );
    }
}
