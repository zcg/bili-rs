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
use crate::player_window;
use crate::service;
use crate::service::auth::LoginUser;
use crate::ui;
use crate::ui::me::MeView;

/// 首页首屏合并拉取页数：瀑布流需要内容远超一屏才可滚动/分页。
/// 每页约 12 条，5 页 = 60 条（4 列下约 15 行，远超窗口高度）。
const HOME_FIRST_PAGES: u32 = 5;

/// 首页列表保留上限（滑动窗口）：滚动分页超过该数丢弃最旧，防止 FeedItem
/// 无限堆积 + 瀑布流卡片全量常驻内存（用户反馈 240 条看不完、内存大）。
/// 90 ≈ 3-4 屏（4 列约 24 行），"最新的一屏多"量级；想继续看新内容 → 回顶
/// 下拉刷新（PiliPlus 式刷新会把新推荐整体置顶）。与刷新路径的旧内容 50 上限
/// 同量级。
const FEED_PAGE_CAP: usize = 90;

// ===================== 性能测量（resize 卡顿定位）=====================
// app() 每次 render 累计构建耗时，每秒输出一行 [perf]：render 平均耗时 +
// 每秒 render 次数。resize 拖拽时 SizeChanged 每帧触发 render → 次数暴涨、
// 平均耗时反映 Element 树构建成本；若构建快但窗口仍卡，则卡在 reconciler/
// WinUI 布局（数据会给出方向）。
static RENDER_ELAPSED_NS: AtomicU64 = AtomicU64::new(0);
static RENDER_COUNT: AtomicU64 = AtomicU64::new(0);
static RENDER_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
/// 首页负载测量节流（每秒一行：卡片数 + 列布局）
static HOME_LOG_AT_MS: AtomicU64 = AtomicU64::new(0);
/// 真实 UI 帧率统计（MAIN_UI_FRAMES 差分）
static UI_FRAMES_LAST: AtomicU64 = AtomicU64::new(0);
/// 帧间隔测量：每次 Rendering 回调记录两帧间隔，取每秒最大值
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
                // 真实 UI 帧率 + 帧间隔（Rendering 回调测量）
                let ui_frames = MAIN_UI_FRAMES.load(Ordering::Relaxed);
                let ui_fps = ui_frames.saturating_sub(UI_FRAMES_LAST.swap(ui_frames, Ordering::Relaxed));
                let gap_max = FRAME_GAP_MAX_MS.swap(0, Ordering::Relaxed);
                let gap_sum = FRAME_GAP_SUM_MS.swap(0, Ordering::Relaxed);
                let gap_n = FRAME_GAP_COUNT.swap(0, Ordering::Relaxed);
                crate::diag(format!(
                    "[perf] render {:.2}ms/帧 × {n}帧/s | UI {ui_fps} fps | 帧间隔 max {gap_max}ms avg {:.0}ms",
                    total_ns as f64 / n as f64 / 1e6,
                    if gap_n > 0 { gap_sum as f64 / gap_n as f64 } else { 0.0 },
                ));
            }
        }
    }
}


/// 背景材质名 → 选项（持久化恢复）
fn backdrop_from_name(name: &str) -> ui::settings::BackdropOption {
    match name {
        "mica_alt" => ui::settings::BackdropOption::MicaAlt,
        "acrylic" => ui::settings::BackdropOption::Acrylic,
        "none" => ui::settings::BackdropOption::None,
        _ => ui::settings::BackdropOption::Acrylic,
    }
}

/// 页面路由（无 Detail——详情在独立播放窗口）
#[derive(Clone, PartialEq, Debug)]
enum Route {
    Home,
    Search(String),
    Live,
    Me,
    Settings,
    /// 关于页（从设置底部进入；模仿 WinUI Gallery About 页）
    About,
}

/// 独立 FPS 覆盖层组件：内部持有 fps 状态 + 1s 计时器。
///
/// ⚠️ 已移除（2026-08）：任何 set_state 都触发全局 request_render →
/// `render_once_inner` 每次重新调用根渲染回调 app()（engine.rs），子组件
/// 隔离只保证「UI 更新收敛在子树」，拦不住「app() 函数体每秒重跑 + 全树
/// reconcile」。fps 的每秒 set_fps 成为搜索页持续重渲染的唯一来源，干扰
/// 微信输入法 TSF 组合。移除以做排除实验；如需 fps 显示，须走不触发
/// request_render 的通道（直接更新控件 Text，不经 reactor state）。
pub fn app(cx: &mut RenderCx) -> Element {
    // 渲染耗时测量（resize 卡顿定位）：Drop 时累计，每秒输出 [perf] 行
    let _render_perf = RenderPerfGuard::new();
    // ===================== 固定 hooks 序列 =====================
    let route = cx.use_state(Route::Home);
    // 窗口客户区尺寸（DIP；resize 时自动重渲染——首页瀑布流列数随宽度调整）
    let inner_size = cx.use_inner_size();

    // 瀑布流列数 resize 去抖：直接读 inner_size 会在拖拽/最大化还原时每帧
    // 重算 content_w → cols/col_w/cover_height 全变 → 240 卡在列间全量重排 +
    // 封面高度重设 + 布局 → 掉帧到十几帧。改为 debounce：resize 持续中保持
    // 提交的 content_w（卡片 Element 稳定 → can_skip_update 命中、reconciler
    // 不触碰 WinUI 树，STAR 列被窗口拉伸而非重排），停顿 250ms 后一次性提交
    // 新尺寸重排。live_content_w 每帧变化触发 use_effect 重启 timer，稳定 250ms 才提交。
    let live_content_w = (inner_size.width - 244.0).max(220.0);
    // 提交的是 content_w（而非 cols）：col_w/cover_height 都依赖它，一起稳定。
    let content_w_committed = cx.use_state(None::<f64>);
    // DispatcherTimer 非 Clone：包 Arc<Mutex> 共享（get_cloned 得 owned Arc）。
    let resize_timer = cx.use_ref(Arc::new(Mutex::new(None::<DispatcherTimer>)));
    let content_w = content_w_committed.0.unwrap_or(live_content_w);
    // 列数随窗口宽度连续自适应：列数 = ceil((内容宽+16)/256)，列宽 = 均分。
    // 卡片随列宽等比缩放（封面 16:10），窗口缩放时卡片实时跟随（用户否决过
    // 固定列宽——缩放中卡片应随窗口拉伸，而非固定 226 只增减列）。
    let cols = (((content_w + 16.0) / 256.0).ceil() as usize).max(2);
    let col_w = (content_w - 16.0 * (cols as f64 - 1.0)) / cols as f64;
    cx.use_effect(live_content_w, {
        let set_cw = content_w_committed.1.clone();
        // get_cloned 返回 owned Arc（borrow().clone() 对 Ref<T:Clone> 只会再包一层 Ref）
        let timer_cell = resize_timer.get_cloned();
        let committed = content_w_committed.0;
        move || {
            if committed.is_some_and(|c| (c - live_content_w).abs() < 0.5) {
                return;
            }
            // 重启 debounce timer（旧 timer drop 自动 Stop）
            if let Some(t) = timer_cell.lock().unwrap().take() {
                let _ = t.stop();
            }
            let set = set_cw.clone();
            // 内层闭包用 clone 的 Arc（move 捕获会移走 timer_cell，外层无法再 lock）
            let tc = timer_cell.clone();
            if let Ok(t) = DispatcherTimer::new_one_shot(Duration::from_millis(250), move || {
                *tc.lock().unwrap() = None;
                set.call(Some(live_content_w));
            }) {
                *timer_cell.lock().unwrap() = Some(t);
            }
        }
    });

    // 首页数据（PiliPlus 式：统一 fire 通道处理 首屏/分页/刷新）
    let feed = cx.use_ref(Arc::new(Mutex::new(Vec::<FeedItem>::new())));
    let feed_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    // "上次看到这里"分隔卡索引（刷新后新内容条数；None = 无分隔卡）
    let feed_break = cx.use_ref(Arc::new(Mutex::new(None::<usize>)));
    // 下一页分页游标（fresh_idx, fetch_row），每次成功 +12/+1
    let feed_cursor = cx.use_ref(Arc::new(Mutex::new((1u32, 1u32))));
    // 下次 fire 是否走刷新（true：新置顶 + 旧续尾 + 分隔卡 + 游标重置）
    let feed_refresh = cx.use_ref(Arc::new(Mutex::new(false)));
    // "上次看到这里"刷新时间戳（分隔线中间显示；None = 尚未刷新）
    let feed_break_time = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    // 首屏是否已加载（防切走再切回重复拉首屏）
    let feed_init = cx.use_ref(Arc::new(Mutex::new(false)));
    let (feed_mutation, feed_trigger) = cx.use_mutation::<()>();
    // 封面缓存完成信号：后台并发下载完本页封面后 fire → UI 重渲染，
    // home_ui 重新读 local_uri 命中的 file://（避免 WinUI 网络栈加载慢）
    let (_cover_mutation, cover_trigger) = cx.use_mutation::<()>();
    // 首页滚动交互共享状态（on_view_changed 事件只在 ScrollViewer 首次 mount
    // 注册一次，回调须读共享值而非捕获 bool 快照，否则分页判断失效）
    let feed_loading = cx.use_ref(Arc::new(Mutex::new(false)));
    // 下拉刷新（RefreshContainer）：home_ui 回调存入 deferral，异步刷新完成
    // 后 fire 线程 complete() 收回指示器
    let feed_pull = cx.use_ref(Arc::new(Mutex::new(None::<windows_reactor::RefreshDeferral>)));
    // 顶部"正在刷新"指示条可见性（滚轮贴顶下拉 / 右下角按钮触发时弹出动画）
    let feed_pull_visible = cx.use_state(false);
    // 首页 ScrollViewer 当前滚动 offset（on_view_changed 写入、on_pointer_wheel
    // 读取判断"贴顶"；事件回调捕获共享 Arc 避免快照过期）
    let feed_offset = cx.use_ref(Arc::new(Mutex::new(0.0)));
    // 首页滚动 offset（虚拟化窗口驱动）：on_view_changed 更新 → 触发重渲染，
    // home_ui 只挂载可见窗口内的卡片。setter 跨渲染稳定，事件回调捕获安全。
    let feed_scroll = cx.use_state(0.0);
    // 路由切回首页 → 虚拟窗口 offset 归零：ScrollViewer 离开路由后内容区
    // 被卸载，回来时控件滚动位置已归零（显示最顶部），而 feed_scroll 仍是
    // 离开前的大值 → 虚拟窗口从中间开始，顶部全是估算 spacer（截图红框的
    // "大片空白"，刷新复位 offset 才恢复）。归零使窗口与控件状态一致。
    // shared 槽（滚轮贴顶判断用）一并归零。闭包无参（use_effect 契约），
    // 从捕获的 state 快照读路由。
    cx.use_effect(route.0.clone(), {
        let set_scroll = feed_scroll.1.clone();
        let offset_sh = feed_offset.borrow().clone();
        let route_now = route.0.clone();
        move || {
            if matches!(route_now, Route::Home) {
                *offset_sh.lock().unwrap() = 0.0;
                set_scroll.call(0.0);
            }
        }
    });

    // 搜索数据（keyword 驱动；切走再切回保留上次结果）
    let search_keyword = cx.use_state(String::new());
    // 搜索输入框当前文本（受控；独立于已提交 keyword，输入只更新本 state，
    // 提交（按钮）才触发网络搜索。不再用 NavigationView AutoSuggestBox：
    // 顶栏位置怪 + 每字符触发 mutation 重渲染打断 IME 中文合成）。
    let search_input = cx.use_state(String::new());
    let search_items = cx.use_ref(Arc::new(Mutex::new(Vec::<CategorySearchItem>::new())));
    let search_total = cx.use_ref(Arc::new(Mutex::new(0u64)));
    let search_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    let search_page = cx.use_state(1u32);
    // 分页跳转标记：分页栏点击 = true（清空替换当前结果），滚动加载 = false（追加）
    let search_replace = cx.use_ref(Arc::new(Mutex::new(false)));
    let (search_mutation, search_trigger) = cx.use_mutation::<()>();
    // 搜索加载中共享状态（on_view_changed 动态读，防滚动触底连发分页）
    let search_loading = cx.use_ref(Arc::new(Mutex::new(false)));
    // 搜索分类 tab（当前选中；切换时重置分页重拉）
    let search_kind = cx.use_state(SearchKind::Video);
    // 热搜词（应用启动拉一次：搜索首页热搜榜 + 搜索页热搜条）
    let search_hot = cx.use_ref(Arc::new(Mutex::new(Vec::<(String, u64)>::new())));
    let (_hot_mutation, hot_trigger) = cx.use_mutation::<()>();
    // 搜索历史区折叠（搜索首页 chips 折叠/展开）+ 变更计数器（删除/清除/折叠后
    // bump → 强制重渲染读最新 cell 内容）
    let search_history_collapsed = cx.use_state(false);
    let search_history_bump = cx.use_state(0u32);

    // 登录：弹窗开关 + 登录态（从持久化 cookie 恢复）
    let login_open = cx.use_state(false);
    let logged_in = cx.use_state(crate::service::auth::is_logged_in());

    // ===== 直播页（分区 tab 列表 + 虚拟化网格，fire 通道同首页）=====
    let live_rooms = cx.use_ref(Arc::new(Mutex::new(Vec::<LiveRoomItem>::new())));
    let live_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    // 首屏是否已加载（防切走再切回重复拉列表）
    let live_init = cx.use_ref(Arc::new(Mutex::new(false)));
    let (_live_mutation, live_trigger) = cx.use_mutation::<()>();
    // 封面缓存完成信号（下载完 → fire → 重渲染切本地 file:// URI）
    let (_live_cover_mutation, live_cover_trigger) = cx.use_mutation::<()>();
    // hover 用 room_id（Option<u64>）而非全局索引：索引随虚拟窗口平移/滑窗
    // 变化会失效，room_id 稳定 → 卡片事件回调可安全按 room_id 缓存复用（同首页 bvid）。
    let live_hover = cx.use_state(None::<u64>);
    // 直播父分区 tab（懒加载一次；成功才置 loaded——拉取失败可重试）
    let live_tabs = cx.use_ref(Arc::new(Mutex::new(Vec::<LiveAreaTab>::new())));
    let live_tabs_loaded = cx.use_ref(Arc::new(Mutex::new(false)));
    // 当前选中 tab（0 = 推荐，>0 = 父分区 id）；共享槽供 fire 闭包读取
    let live_cur = cx.use_state(0i32);
    let live_cur_ref = cx.use_ref(Arc::new(Mutex::new(0i32)));
    // 当前分区已加载页码 + 是否还有更多（每页 20 条，滚动触底 +1 追加）
    let live_page = cx.use_ref(Arc::new(Mutex::new(1u32)));
    let live_has_more = cx.use_ref(Arc::new(Mutex::new(true)));
    // 加载中标志（fire 防连发 + 滚动触底防连发）
    let live_loading = cx.use_ref(Arc::new(Mutex::new(false)));
    // 直播虚拟化滚动：state 值驱动重渲染（on_view_changed 写回 live_scroll）
    let live_scroll = cx.use_state(0.0);
    // 直播卡片事件回调缓存（key = room_id，同首页 home_handlers）
    let live_handlers = cx.use_ref(Arc::new(Mutex::new(
        std::collections::HashMap::<u64, ui::live::LiveHandlers>::new(),
    )));

    // ===== 页面组件 hooks（固定序列）=====
    // 路由切换时 app() 的 match 只改变"渲染哪个页面"，不改变 hook 槽位。
    // 任何页面组件内部都不得再调用 cx.use_* —— hooks 必须全部在此声明，
    // 否则切路由时槽位类型错配 → reactor panic（"hook called in different order"）。
    // 首页/搜索页 hover 索引
    // 首页 hover 用 bvid（Option<String>）而非全局索引：索引随列表刷新/滑窗
    // 变化会失效，bvid 稳定 → 卡片事件回调可安全地按 bvid 缓存复用。
    let home_hover = cx.use_state(None::<String>);
    let search_hover = cx.use_state(None::<usize>);
    // 首页卡片事件回调缓存（key = bvid）：每个 bvid 的三个 Callback 只构建一次，
    // 跨渲染复用同一 Arc（Callback PartialEq 是 Arc::ptr_eq）→ 重渲染时
    // can_skip_update 命中、未变化卡片跳过 diff 与事件重挂（拖拽/滚动 FPS
    // 卡顿根因）。回调捕获的 set_hover（memo_handle 缓存，跨渲染稳定）与
    // open_player_window（无状态），不依赖列表位置。列表刷新/滑窗后死键
    // 在渲染分支惰性清理。
    let home_handlers = cx.use_ref(Arc::new(Mutex::new(
        std::collections::HashMap::<String, ui::home::CardHandlers>::new(),
    )));
    // 我的页用户信息（后台 nav 接口；登录态变化时自动重拉）
    let _me_acct = cx.use_resource(
        |(logged_in,): (bool,)| -> std::result::Result<Option<LoginUser>, String> {
            if logged_in {
                service::auth::nav()
            } else {
                Ok(None)
            }
        },
        (logged_in.0,),
    );

    // 我的页多视图（概览 / 历史 / 收藏 / 收藏详情 / 稍后再看）：
    // 子视图切换时按需拉取各自数据；重试计数递增触发重新拉取。
    let me_view = cx.use_state(MeView::Overview);
    let me_folders = cx.use_ref(Arc::new(Mutex::new(Vec::<FavFolderModel>::new())));
    let me_fav_videos = cx.use_ref(Arc::new(Mutex::new(Vec::<FavVideoModel>::new())));
    // 当前打开的收藏夹 (media_id, title)
    let me_fav_cur = cx.use_ref(Arc::new(Mutex::new((0u64, String::new()))));
    // 收藏夹展开加载触发（点击收藏夹卡片 → 递增 → effect 拉该夹视频）
    let fav_detail_req = cx.use_state(0u32);
    let me_history = cx.use_ref(Arc::new(Mutex::new(Vec::<HistoryItemModel>::new())));
    // 历史记录分页游标（cursor.max；None = 已到末尾）。加载更多时以它为
    // 下一页游标追加（B 站 history/cursor 是游标分页，非页码）。
    let me_history_max = cx.use_ref(Arc::new(Mutex::new(None::<u64>)));
    let me_toview = cx.use_ref(Arc::new(Mutex::new(Vec::<ToViewItemModel>::new())));
    let me_error = cx.use_ref(Arc::new(Mutex::new(None::<String>)));
    // fire 通道读当前视图（effect 闭包每次运行 clone 最新快照）
    let me_cur_view = cx.use_ref(Arc::new(Mutex::new(MeView::Overview)));
    // 重试计数：递增触发 effect 重新拉取当前视图数据
    let me_refresh = cx.use_ref(Arc::new(Mutex::new(0u32)));
    let (me_mutation, me_trigger) = cx.use_mutation::<()>();
    // 收藏夹展开：点击收藏夹卡片 → fav_detail_req 递增 → 拉该夹视频
    cx.use_effect(fav_detail_req.0, {
        let fav_cur = me_fav_cur.borrow().clone();
        let fav_videos = me_fav_videos.borrow().clone();
        let trig = me_trigger.clone();
        move || {
            if fav_detail_req.0 == 0 {
                return;
            }
            let media_id = fav_cur.lock().unwrap().0;
            if media_id == 0 {
                *fav_videos.lock().unwrap() = Vec::new();
                return;
            }
            let vids2 = fav_videos.clone();
            let t = trig.clone();
            t.fire(move || match service::fav::fav_folder_videos(media_id) {
                Ok(list) => {
                    *vids2.lock().unwrap() = list;
                    Ok(())
                }
                Err(e) => Err(e),
            });
        }
    });
    // 我的页 hover 用 bvid（稳定标识）而非全局索引：索引随分页追加/列表
    // 刷新而漂移，按索引缓存的卡片回调会跟着失效（首页同款教训）。
    let me_hover = cx.use_state(None::<String>);
    // 我的页卡片事件回调缓存（key = bvid），与 home_handlers 同源：历史 /
    // 收藏视频 / 稍后再看的卡片此前每次渲染都要新建三个闭包（数百张卡 =
    // 数百次闭包分配 + 事件重挂），是滚动与 hover 掉帧的主因之一。缓存后
    // 跨渲染复用同一 Arc（Callback 的 PartialEq 是 Arc::ptr_eq）→ 未变化
    // 卡片命中 can_skip_update，跳过 diff 与事件重挂。
    let me_handlers = cx.use_ref(Arc::new(Mutex::new(
        std::collections::HashMap::<String, ui::home::CardHandlers>::new(),
    )));
    // 历史记录"加载更多"触发计数（点击按钮递增；游标追加下一页）
    let me_history_more = cx.use_state(0u32);

    // CDN 测速结果 + 请求开关 + 选择版本
    let cdn_speeds = cx.use_ref(Arc::new(Mutex::new(Vec::<(String, f64, f64)>::new())));
    let cdn_test_request = cx.use_state(0u32);
    let cdn_version = cx.use_state(0u32);
    let (cdn_mutation, cdn_trigger) = cx.use_mutation::<()>();
    // 背景材质（从持久化恢复）
    let backdrop = cx.use_state(backdrop_from_name(&crate::cdn::backdrop_name()));
    // 偏好画质（从持久化恢复；设置页选择后 save + 更新 state）
    let prefer_qn = cx.use_state(crate::playback_pref::load());
    // 音质偏好（同款模式）
    let audio_qn = cx.use_state(crate::audio_pref::load());
    // 首页推荐模式（web/APP）
    let feed_mode_state = cx.use_state(crate::feed_mode::mode_u8());
    // Rendering revoker 持有（丢弃即注销事件）
    let rendering = cx.use_ref::<Option<Rendering>>(None);

    // ===================== effects =====================
    // 首页加载统一 fire 通道（PiliPlus 式）：游标指向哪页拉哪页；刷新时新推荐
    // 整体置顶、旧内容续尾（旧列表过长只留前 50）、交界插"上次看到这里"分隔卡、
    // 分页游标重置回第 2 页。所有状态走 Arc<Mutex>（fire 闭包要求 Send）。
    // 显式标注 Rc<dyn Fn()>：固定 Fn 类型（闭包本身借用 trig，是 Fn 不是
    // FnOnce），否则编译器在 on_tapped 的 IntoUnitCallback（要求 Fn）处
    // 因未固化的闭包推断报 E0525。
    let fire_feed: std::rc::Rc<dyn Fn()> = std::rc::Rc::new({
        let feed = feed.borrow().clone();
        let err = feed_error.borrow().clone();
        let break_ref = feed_break.borrow().clone();
        let cursor = feed_cursor.borrow().clone();
        let refresh_flag = feed_refresh.borrow().clone();
        let break_time = feed_break_time.borrow().clone();
        let trig = feed_trigger.clone();
        let ctrig = cover_trigger.clone();
        move || {
            // 每次调用克隆局部副本再交给内层闭包：内层 move 捕获局部，外层
            // 环境只被借用（clone 读取），外层因此实现 Fn 而非 FnOnce。
            let feed = feed.clone();
            let err = err.clone();
            let break_ref = break_ref.clone();
            let cursor = cursor.clone();
            let refresh_flag = refresh_flag.clone();
            let break_time = break_time.clone();
            let trig = trig.clone();
            let ctrig = ctrig.clone();
            trig.fire(move || {
                let is_refresh = *refresh_flag.lock().unwrap();
                let (fresh_idx, fetch_row) = *cursor.lock().unwrap();
                // 首屏（游标 (1,1)）一次拉多页合并：瀑布流需要内容远超一屏，
                // 否则 ScrollViewer scrollable=0 → 滚轮无效、分页永不触发。
                let is_first = !is_refresh && (fresh_idx, fetch_row) == (1, 1);
                let fetched: std::result::Result<Vec<FeedItem>, String> = if is_first {
                    let mut acc = Vec::new();
                    let mut fatal = None;
                    if crate::feed_mode::mode_u8() == 1 {
                        // APP 接口：单次请求返回 8-10 条，首屏只调一次
                        // （循环多次会触发限频导致空响应）
                        match service::video::feed_page(1, 1, is_refresh) {
                            Ok(l) => acc = l,
                            Err(e) => fatal = Some(e),
                        }
                    } else {
                        for page in 0..HOME_FIRST_PAGES {
                            match service::video::feed_page(1 + page * 12, 1, is_refresh) {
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
                    service::video::feed_page(fresh_idx, fetch_row, is_refresh)
                };
                match fetched {
                    Ok(list) => {
                        // 后台并发预下载本页封面到磁盘缓存；完成后 fire 触发首页
                        // 重渲染，把 Image 从网络 URI 换成本地 file://（秒开）。
                        crate::img_cache::ensure_cached_with(
                            list.iter().map(|it| it.cover.clone()).collect(),
                            Some(Box::new(move || {
                                let t = ctrig.clone();
                                t.fire(|| Ok(()));
                            })),
                        );
                        let mut guard = feed.lock().unwrap();
                        if is_refresh {
                            // 刷新：新数据整体置顶，旧内容续尾，分隔卡插交界
                            let old = std::mem::take(&mut *guard);
                            let mut combined = list;
                            let b = combined.len();
                            if old.len() > 200 {
                                combined.extend(old.into_iter().take(50));
                            } else {
                                combined.extend(old);
                            }
                            *guard = combined;
                            drop(guard);
                            *break_ref.lock().unwrap() = Some(b);
                            *break_time.lock().unwrap() = Some(now_break_time());
                            *cursor.lock().unwrap() = (13, 2);
                            *refresh_flag.lock().unwrap() = false;
                        } else {
                            if (fresh_idx, fetch_row) == (1, 1) {
                                *guard = list; // 首屏：整体赋值
                                *break_ref.lock().unwrap() = None;
                            } else {
                                guard.extend(list); // 分页：末尾追加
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
                        Ok(())
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e.clone());
                        Err(e)
                    }
                }
            });
        }
    });

    // 直播统一 fire 通道：按当前 tab 拉取列表 → 后台并发缓存封面（完成后 fire
    // 触发重渲染切本地 file:// URI）→ 填充列表。cur==0 走推荐（一次拉多页）；
    // cur>0 走分区接口（每页 20 条，page==1 替换、>1 追加去重）。
    let fire_live: std::rc::Rc<dyn Fn()> = std::rc::Rc::new({
        let rooms = live_rooms.borrow().clone();
        let err = live_error.borrow().clone();
        let trig = live_trigger.clone();
        let ctrig = live_cover_trigger.clone();
        let cur_ref = live_cur_ref.borrow().clone();
        let page_ref = live_page.borrow().clone();
        let has_more = live_has_more.borrow().clone();
        let loading = live_loading.borrow().clone();
        move || {
            let rooms = rooms.clone();
            let err = err.clone();
            let trig = trig.clone();
            let ctrig = ctrig.clone();
            let cur_ref = cur_ref.clone();
            let page_ref = page_ref.clone();
            let has_more = has_more.clone();
            let loading = loading.clone();
            if *loading.lock().unwrap() {
                return; // 加载中防连发
            }
            *loading.lock().unwrap() = true;
            let cur = *cur_ref.lock().unwrap();
            let page = *page_ref.lock().unwrap();
            trig.fire(move || {
                let result = if cur == 0 {
                    service::live::live_recommend()
                } else {
                    service::live::live_room_by_area(cur, page)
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
                        crate::img_cache::ensure_cached_with(
                            list.iter().map(|it| it.cover.clone()).collect(),
                            Some(Box::new(move || {
                                let t = ctrig.clone();
                                t.fire(|| Ok(()));
                            })),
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
                        Ok(())
                    }
                    Err(e) => {
                        *err.lock().unwrap() = Some(e.clone());
                        Err(e)
                    }
                }
            });
        }
    });

    // 直播列表首屏（仅 Route::Live 且未加载过时执行一次；切走再切回保留列表）
    cx.use_effect(route.0.clone(), {
        let route = route.0.clone();
        let init = live_init.borrow().clone();
        let fire = fire_live.clone();
        move || {
            if !matches!(&route, Route::Live) {
                return;
            }
            if *init.lock().unwrap() {
                return;
            }
            *init.lock().unwrap() = true;
            fire();
        }
    });

    // 直播父分区 tab 懒加载（仅 Route::Live 时执行；成功才置 loaded，失败可重试）
    cx.use_effect(route.0.clone(), {
        let route = route.0.clone();
        let tabs = live_tabs.borrow().clone();
        let loaded = live_tabs_loaded.borrow().clone();
        move || {
            if !matches!(&route, Route::Live) {
                return;
            }
            if *loaded.lock().unwrap() {
                return;
            }
            match service::live::live_area_list() {
                Ok(list) => {
                    *tabs.lock().unwrap() = list;
                    *loaded.lock().unwrap() = true;
                }
                Err(e) => crate::diag(format!("[live] 分区列表拉取失败: {e}")),
            }
        }
    });

    // 首页首屏加载（仅 Route::Home 且未加载过时执行一次；切走再切回保留列表）
    cx.use_effect(route.0.clone(), {
        let route = route.0.clone();
        let init = feed_init.borrow().clone();
        let fire = fire_feed.clone();
        move || {
            if !matches!(&route, Route::Home) {
                return;
            }
            if *init.lock().unwrap() {
                return;
            }
            *init.lock().unwrap() = true;
            fire();
        }
    });

    // 下拉刷新指示器收回（UI 线程）：feed 拉取完成（成功或失败）时 complete()
    // 之前 home_ui 的 RefreshContainer 回调存的 deferral。Deferral 是 STA COM
    // 对象，必须在 UI 线程 Complete——不能直接放在 fire（后台 block_on 线程）。
    cx.use_effect(feed_mutation.clone(), {
        let pull = feed_pull.borrow().clone();
        let state = feed_mutation.clone();
        let set_visible = feed_pull_visible.1.clone();
        move || {
            let done = matches!(state, MutationState::Success(_))
                || matches!(state, MutationState::Error(_));
            if done {
                set_visible.call(false);
                if let Some(d) = pull.lock().unwrap().take() {
                    d.complete();
                }
            }
        }
    });

    // 应用启动：拉热搜（一次；失败静默，仅影响搜索框下拉/热搜条）
    {
        let hot = search_hot.borrow().clone();
        let trig = hot_trigger.clone();
        cx.use_effect((), move || {
            let hot = hot.clone();
            let trig = trig.clone();
            std::thread::spawn(move || {
                if let Ok(list) = service::video::search_hotwords() {
                    *hot.lock().unwrap() = list;
                }
                trig.fire(|| Ok(()));
            });
        });
    }

    // 搜索：keyword/page/分类变化时拉取（页 1 清空续传，其余追加）
    // ⚠️ 网络请求必须在后台线程跑：搜索接口带 WBI 签名，偶尔慢（数秒）。
    // 原来在 trig.fire 闭包内同步执行 → 提交"rust"后 UI 主线程阻塞 ~18s，
    // 用户看到"卡住不动"，XAML 文本输入管道超时 → stowed exception 崩溃
    // （WER 异常 88000fa8）。热搜榜（search_hotwords）就是 thread::spawn +
    // fire 的正确范例，照抄。线程化引入"过期响应覆盖新结果"竞态：翻页/换词
    // 时旧请求可能后完成 → 用请求序号丢弃非最新响应。
    static SEARCH_REQ_SEQ: AtomicU64 = AtomicU64::new(0);
    cx.use_effect((search_keyword.0.clone(), search_page.0, search_kind.0), {
        let kw = search_keyword.0.clone();
        let kind = search_kind.0;
        let items = search_items.borrow().clone();
        let total = search_total.borrow().clone();
        let err = search_error.borrow().clone();
        let trigger = search_trigger.clone();
        // 进入 effect 时快照页码（deps 含 page，page 变 → effect 重建 → 新快照）
        let page = search_page.0;
        // 分页跳转标记：goto 置 true → 清空替换；load_more 置 false → 追加
        let replace_flag = search_replace.borrow().clone();
        move || {
            if kw.is_empty() {
                return;
            }
            let replace = *replace_flag.lock().unwrap();
            let kw2 = kw.clone();
            let kind2 = kind;
            let items2 = items.clone();
            let total2 = total.clone();
            let err2 = err.clone();
            let trig = trigger.clone();
            let seq = SEARCH_REQ_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            std::thread::spawn(move || {
                crate::diag(format!(
                    "[search] bg start seq={seq} kw=\"{kw2}\" p{page} kind={kind2:?}"
                ));
                // catch_unwind：后台线程 panic 不再杀进程（Rust panic 若跨 FFI
                // 边界会以 stowed exception 崩溃），捕获记录后返回，UI 保持可用。
                let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    service::video::search_by_kind(kind2, &kw2, page)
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
                        crate::diag(format!("[search] bg PANIC seq={seq}: {msg}"));
                        return;
                    }
                };
                match result {
                    Ok((list, t)) => {
                        crate::diag(format!(
                            "[search] bg resp ok seq={seq} {} items",
                            list.len()
                        ));
                        // 后台预下载本页封面到磁盘缓存（复用 img_cache：下次渲染
                        // local_uri 命中直接读本地文件，避免重复网络下载 + 每次渲染 stat）。
                        // on_done 在后台线程 fire，只触发一次重渲染，无副作用。
                        let covers: Vec<String> = list.iter().map(|it| it.cover.clone()).collect();
                        let ctrig = trig.clone();
                        crate::img_cache::ensure_cached_with(covers, Some(Box::new(move || {
                            let t = ctrig.clone();
                            t.fire(|| Ok(()));
                        })));
                        // 期间用户又发起新搜索/翻页（序号已递增）→ 丢弃本次过期结果
                        if SEARCH_REQ_SEQ.load(Ordering::Relaxed) != seq {
                            return;
                        }
                        let mut guard = items2.lock().unwrap();
                        if replace || page == 1 {
                            *guard = list;
                        } else {
                            guard.extend(list);
                            // 内存上限：搜索结果分页追加无上限，封面位图常驻
                            // （decode_width 480 → 0.55MB/张）会拖垮内存。与首页
                            // 瀑布流一致截断到 90 条（保留最新，drain 最旧——滚回
                            // 顶部时重新分页拉取，不会空白）。
                            const SEARCH_CAP: usize = 90;
                            if guard.len() > SEARCH_CAP {
                                let overflow = guard.len() - SEARCH_CAP;
                                guard.drain(0..overflow);
                            }
                        }
                        drop(guard);
                        *total2.lock().unwrap() = t;
                        *err2.lock().unwrap() = None;
                        trig.fire(|| Ok(()));
                    }
                    Err(e) => {
                        if SEARCH_REQ_SEQ.load(Ordering::Relaxed) != seq {
                            return;
                        }
                        crate::diag(format!("[search] bg resp err seq={seq} {e:?}"));
                        *err2.lock().unwrap() = Some(e.clone());
                        trig.fire(|| Err(e));
                    }
                }
            });
        }
    });

    // 我的页：子视图切换 / 重试时拉取对应数据（未登录视图由 UI 拦截）
    // 进入"我的"页（已登录）→ 一次性拉取历史/收藏夹/稍后再看三套数据
    // （空间页的私密 Tab 纯渲染这些数据；me_refresh 递增触发重试/刷新）
    cx.use_effect((route.0.clone(), *me_refresh.borrow().lock().unwrap()), {
        let cur_view = me_cur_view.borrow().clone();
        let folders = me_folders.borrow().clone();
        let fav_videos = me_fav_videos.borrow().clone();
        let fav_cur = me_fav_cur.borrow().clone();
        let history = me_history.borrow().clone();
        let history_max = me_history_max.borrow().clone();
        let toview = me_toview.borrow().clone();
        let err = me_error.borrow().clone();
        let trig = me_trigger.clone();
        let on_me = route.0.clone() == Route::Me;
        move || {
            if !on_me {
                return;
            }
            *cur_view.lock().unwrap() = MeView::History;
            let folders2 = folders.clone();
            let _fav_videos2 = fav_videos.clone();
            let _fav_cur2 = fav_cur.clone();
            let history2 = history.clone();
            let history_max2 = history_max.clone();
            let toview2 = toview.clone();
            let err2 = err.clone();
            let trig2 = trig.clone();
            trig2.fire(move || {
                // 三套独立拉取；单套失败不阻塞其余（错误聚合显示在对应 Tab）
                if let Err(e) = service::fav::history_list(None).map(|(list, next)| {
                    *history2.lock().unwrap() = list;
                    *history_max2.lock().unwrap() = next;
                }) {
                    *err2.lock().unwrap() = Some(format!("历史: {e}"));
                }
                // 收藏夹 + 稍后再看
                if let Err(e) = (|| -> std::result::Result<(), String> {
                    let mid = service::auth::nav()?.map(|u| u.mid).unwrap_or(0);
                    if mid == 0 {
                        return Err("未获取到登录用户信息".to_string());
                    }
                    service::fav::fav_folders(mid)
                        .map(|list| *folders2.lock().unwrap() = list)
                })() {
                    *err2.lock().unwrap() = Some(format!("收藏: {e}"));
                }
                if let Err(e) =
                    service::fav::toview_list().map(|list| *toview2.lock().unwrap() = list)
                {
                    *err2.lock().unwrap() = Some(format!("稍后再看: {e}"));
                }
                Ok(())
            });
        }
    });

    // 历史记录"加载更多"：以游标追加下一页（仅历史视图有效；其他视图点击
    // 忽略——递增计数不会在非历史视图触发）。只在历史视图渲染该按钮。
    cx.use_effect(me_history_more.0, {
        let history = me_history.borrow().clone();
        let history_max = me_history_max.borrow().clone();
        let err = me_error.borrow().clone();
        let trig = me_trigger.clone();
        move || {
            if me_history_more.0 == 0 {
                return;
            }
            let h2 = history.clone();
            let hm2 = history_max.clone();
            let e2 = err.clone();
            let trig2 = trig.clone();
            trig2.fire(move || {
                let max = *hm2.lock().unwrap();
                match service::fav::history_list(max) {
                    Ok((list, next)) => {
                        // 游标是否延续由服务层按"原始页满页"裁决（list 可能为
                        // archive 过滤后的空集，但满页时仍有下一页）——这里
                        // 不能再按 list.is_empty() 置 None，会提前误判到底。
                        h2.lock().unwrap().extend(list);
                        *hm2.lock().unwrap() = next;
                        *e2.lock().unwrap() = None;
                        Ok(())
                    }
                    Err(e) => {
                        *e2.lock().unwrap() = Some(e.clone());
                        Err(e)
                    }
                }
            });
        }
    });

    // CDN 测速：串行执行（并行会分薄带宽导致每测速都很慢）
    cx.use_effect(cdn_test_request.0, {
        let speeds = cdn_speeds.borrow().clone();
        let trigger = cdn_trigger.clone();
        move || {
            if cdn_test_request.0 == 0 {
                return;
            }
            let speeds2 = speeds.clone();
            let trig = trigger.clone();
            trig.fire(move || {
                for cdn in crate::cdn::CDN_LIST {
                    if cdn.host.is_empty() {
                        continue;
                    }
                    if let Ok(r) = service::video::cdn_speed_test(cdn) {
                        let mut guard = speeds2.lock().unwrap();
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
                Ok(())
            });
        }
    });

    // UI 帧计数（FPS 面板：Rendering 事件计数）
    cx.use_effect((), {
        let rendering = rendering.clone();
        move || {
            if let Ok(r) = on_rendering(move || {
                MAIN_UI_FRAMES.fetch_add(1, Ordering::Relaxed);
                // 帧间隔测量（resize 卡顿定位）：每次合成帧间隔反映布局/渲染
                // 管线耗时。render 构建快（~2ms）但帧间隔大 → 卡在 reconciler/
                // WinUI 布局/合成（render 之外的部分）。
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
            }) {
                rendering.set(Some(r));
            }
        }
    });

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
            crate::diag(format!(
                "[route] {:?} kw={:?} input={:?}",
                route.0, search_keyword.0, search_input.0
            ));
        }
    }
    let selected_tag = match &route.0 {
        Route::Home => "home",
        Route::Search(_) => "search",
        Route::Live => "live",
        Route::Me => "me",
        Route::Settings => "settings",
        Route::About => "about",
    }
    .to_string();

    let _set_route = route.1.clone();
    // ===== 空间视图 hooks（无条件顶层声明，槽位稳定）=====
    // "我的"页内嵌自己的 UP 主空间（投稿/合集/动态 + 私密 Tab）。非 Me 路由
    // 时 enabled=false：effects 空转、渲染为空——hooks 不能按路由条件调用
    // （槽位按全局顺序索引，条件调用 = "hook called in different order" 闪退）。
    let on_me_route = route.0.clone() == Route::Me;
    // 进 Me 页 → 后台确保 my_mid 缓存已填充（不在渲染路径做网络调用）
    cx.use_effect(on_me_route, {
        move || {
            if on_me_route {
                crate::service::auth::ensure_my_mid();
            }
        }
    });
    let space_mid = if on_me_route {
        crate::service::auth::my_mid_cached().unwrap_or(0)
    } else {
        0
    };
    let space_private = if on_me_route {
        // 私密 Tab（历史/收藏/稍后）卡片更小更密：列宽 ~220px、3-5 列
        let cols = ((content_w / 220.0).ceil() as usize).clamp(3, 5);
        let cover_h = (content_w - 16.0 * (cols as f64 - 1.0)) / cols as f64 / 1.6;
        // 我的页卡片回调：按 bvid 缓存复用（与首页 home_card_handlers 同源）。
        // 点击打开播放窗口 + hover 高亮；捕获的是稳定的 hook setter 与 bvid，
        // 不依赖列表位置，因此可跨渲染复用同一 Arc。
        let me_card_handlers = {
            let cache = me_handlers.borrow().clone();
            let set_hover = me_hover.1.clone();
            move |bvid: &str| -> ui::home::CardHandlers {
                let mut map = cache.lock().unwrap();
                // 死键清理：历史/稍后再看的 bvid 随翻页不断累积，只增不减
                // 即为泄漏。用"超阈值整体清空"的粗粒度策略——清空后最多重建
                // 一屏回调，代价远低于维护 LRU，也避免在渲染路径上反复收集
                // 活跃键集合（首页那套精细清理是必要的，因为首页卡片常驻）。
                if map.len() > 600 {
                    map.clear();
                }
                if let Some(h) = map.get(bvid) {
                    return h.clone();
                }
                let id = bvid.to_string();
                let tapped =
                    Callback::<()>::new(move |()| player_window::open_player_window(id.clone()));
                let set = set_hover.clone();
                let id = bvid.to_string();
                let entered =
                    Callback::<PointerEventInfo>::new(move |_| set.call(Some(id.clone())));
                let set = set_hover.clone();
                let exited = Callback::<()>::new(move |()| set.call(None));
                let h = (tapped, entered, exited);
                map.insert(bvid.to_string(), h.clone());
                h
            }
        };
        // 渲染路径持锁借用（不 clone 整表）：历史/收藏夹/稍后再看列表可达
        // 数百条（每条 3-4 个 String），每次 Me 页重渲染（hover / FPS 打点 /
        // resize 都会触发）把整表连同全部 String 深拷贝一遍纯属浪费。
        // guard 存活到本块结束，private_tabs 全程只读借用（该函数已按切片
        // 签名设计，调用方持锁传引用是它的预期用法）。
        let me_history_ref = me_history.borrow();
        let me_history_data = me_history_ref.lock().unwrap();
        let me_history_max_ref = me_history_max.borrow();
        let me_folders_ref = me_folders.borrow();
        let me_folders_data = me_folders_ref.lock().unwrap();
        let me_toview_ref = me_toview.borrow();
        let me_toview_data = me_toview_ref.lock().unwrap();
        let me_error_ref = me_error.borrow();
        let me_error_data = me_error_ref.lock().unwrap();
        let me_fav_cur_ref = me_fav_cur.borrow();
        let me_fav_videos_ref = me_fav_videos.borrow();
        let me_fav_videos_data = me_fav_videos_ref.lock().unwrap();
        ui::me::private_tabs(
            &me_history_data,
            me_history_max_ref.lock().unwrap().is_some(),
            {
                let set_more = me_history_more.1.clone();
                move || set_more.call(me_history_more.0 + 1)
            },
            &me_folders_data,
            &me_toview_data,
            &me_error_data,
            matches!(&me_mutation, MutationState::Loading),
            me_hover.0,
            {
                let set = me_hover.1.clone();
                move |h: Option<String>| set.call(h)
            },
            me_card_handlers,
            {
                // 点击收藏夹卡片：同夹再点 = 收起；异夹 = 切换展开并加载
                let cur = me_fav_cur.borrow().clone();
                let set_req = fav_detail_req.1.clone();
                let req_now = fav_detail_req.0;
                move |id: u64, title: String| {
                    let mut c = cur.lock().unwrap();
                    if c.0 == id {
                        *c = (0, String::new());
                    } else {
                        *c = (id, title);
                    }
                    drop(c);
                    set_req.call(req_now + 1);
                }
            },
            cols,
            cover_h,
            // 收藏夹展开状态：当前展开 media_id + 其视频 + 加载态
            me_fav_cur_ref.lock().unwrap().0,
            &me_fav_videos_data,
            matches!(&me_mutation, MutationState::Loading),
        )
    } else {
        Vec::new()
    };
    // 退出登录按钮：嵌入"我的"页时传入空间视图资料行
    let me_logout: Option<Element> = if on_me_route && logged_in.0 {
        Some(
            button("退出登录")
                .subtle()
                .on_click({
                    let set_logged = logged_in.1.clone();
                    move || {
                        let _ = crate::service::auth::logout();
                        set_logged.call(false);
                    }
                })
                .into(),
        )
    } else {
        None
    };
    let space_el = crate::up_window::up_space_view(
        cx,
        space_mid,
        space_private,
        on_me_route,
        me_logout,
    );
    let content: Element = match &route.0 {
        Route::Home => {
            // 渲染路径持锁传引用（不 clone 全列表）：hover/每秒 FPS/窗口 resize
            // 都触发 app() 重渲染，每帧 clone 60-200 条 FeedItem（每个含 6-8 个
            // 堆分配 String）是无谓的分配 + 拷贝。hold 引用直到 home_ui 构建完。
            let feed_ref = feed.borrow();
            let feed_items = feed_ref.lock().unwrap();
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
                    crate::diag(format!(
                        "[perf] 首页 {} 卡片 × {cols} 列 col_w={col_w:.0} cover_h={cover_height:.0} 可见 {}",
                        feed_items.len(),
                        ui::home::VIRTUAL_VISIBLE.swap(0, Ordering::Relaxed),
                    ));
                }
            }
            // 同步当前加载态到共享 Arc（home_ui 滚动回调动态读取，非快照）
            *feed_loading.borrow().lock().unwrap() =
                matches!(&feed_mutation, MutationState::Loading);
            // grid 单 cell：子元素默认 Stretch 填满 NavigationView 内容区，
            // 否则首页 scroll_viewer 高度=内容高度，不满一屏时无法滚动/分页。
            // 卡片事件回调：按 bvid 缓存复用稳定 Callback（Callback PartialEq 是
            // Arc::ptr_eq）→ 重渲染时 can_skip_update 命中、未变化卡片跳过 diff
            // 与事件重挂（拖拽/滚动 FPS 卡顿根因）。回调捕获 set_hover（hook 的
            // setter 跨渲染稳定）+ bvid（稳定标识），不依赖全局索引。列表刷新/
            // 滑窗后残留死键（旧 bvid）惰性清理——比当前列表多则清。
            {
                let cache = home_handlers.borrow().clone();
                let mut map = cache.lock().unwrap();
                if map.len() > feed_items.len() {
                    let alive: std::collections::HashSet<&str> =
                        feed_items.iter().map(|i| i.bvid.as_str()).collect();
                    map.retain(|k, _| alive.contains(k.as_str()));
                }
            }
            let home_card_handlers = {
                let cache = home_handlers.borrow().clone();
                let set_hover = home_hover.1.clone();
                move |bvid: &str| -> ui::home::CardHandlers {
                    let mut map = cache.lock().unwrap();
                    if let Some(h) = map.get(bvid) {
                        return h.clone();
                    }
                    // 每个 bvid 的三个回调只构建一次：tapped 打开播放窗口；
                    // enter/exit 更新 hover（捕获稳定 setter + bvid）。
                    let id = bvid.to_string();
                    let tapped = Callback::<()>::new(move |()| {
                        player_window::open_player_window(id.clone())
                    });
                    let set = set_hover.clone();
                    let id = bvid.to_string();
                    let entered = Callback::<PointerEventInfo>::new(move |_| set.call(Some(id.clone())));
                    let set = set_hover.clone();
                    let exited = Callback::<()>::new(move |()| set.call(None));
                    let h = (tapped, entered, exited);
                    map.insert(bvid.to_string(), h.clone());
                    h
                }
            };
            let feed_grid: Element = grid((ui::home::home_ui(
                cols,
                cover_height,
                &feed_items,
                *feed_break.borrow().lock().unwrap(),
                feed_break_time.borrow().lock().unwrap().clone(),
                feed_error.borrow().lock().unwrap().clone(),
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
                    let refresh_flag = feed_refresh.borrow().clone();
                    let loading = matches!(&feed_mutation, MutationState::Loading);
                    let set_visible = feed_pull_visible.1.clone();
                    move || {
                        if loading {
                            return; // 加载中忽略，防连发
                        }
                        *refresh_flag.lock().unwrap() = true;
                        set_visible.call(true);
                        fire();
                    }
                },
                feed_pull.borrow().clone(),
                feed_loading.borrow().clone(),
                feed_offset.borrow().clone(),
                // 虚拟化：当前滚动 offset + 更新回调（滚动时驱动重渲染，
                // 只挂载可见窗口卡片）+ 视口高估算（窗口上下各扩展一屏）
                feed_scroll.0,
                {
                    let set_scroll = feed_scroll.1.clone();
                    move |offset: f64| set_scroll.call(offset)
                },
                inner_size.height.max(240.0),
                feed_pull_visible.0,
                home_hover.0,
                home_card_handlers,
            ),))
            .columns([GridLength::STAR])
            .rows([GridLength::STAR])
            .into();
            // 首页 = 纯推荐流（用户要求回归：顶部不再常驻搜索栏，搜索入口走
            // 导航栏「搜索」项 → 搜索页）。feed_grid 内层已是 grid 单 cell 填满。
            feed_grid.with_key("page:home")
        }
        Route::Search(keyword) => {
            // 同步当前加载态到共享 Arc（search_ui 滚动回调动态读取，防分页连发）
            *search_loading.borrow().lock().unwrap() =
                matches!(&search_mutation, MutationState::Loading);
            // 渲染路径持锁传引用（hover/加载重渲染不 clone 结果列表）
            let search_items_ref = search_items.borrow();
            let search_items_guard = search_items_ref.lock().unwrap();
            // 热搜榜 / 搜索历史同样持锁借用（见下方 search_ui 调用处注释）
            let hot_ref = search_hot.borrow();
            let hot_guard = hot_ref.lock().unwrap();
            let history_guard = search_history_cell().lock().unwrap();
            crate::diag(format!(
                "[render] Search START kw={keyword:?} items={} mut_loading={} err={}",
                search_items_guard.len(),
                matches!(&search_mutation, MutationState::Loading),
                search_error.borrow().lock().unwrap().is_some(),
            ));
            let search_page_el: Element = vstack((fragment(vec![ui::search::search_ui(
                keyword.clone(),
                // 输入框初始 value（非受控：用户输入不回流此 state，tree value 恒定
                // → reconcile 不 SetText → 不打断 IME 组合）
                search_input.0.clone(),
                {
                    // 输入变化：仅更新本地 state（不触发网络，避免打断 IME 中文）
                    let set_input = search_input.1.clone();
                    move |s: String| set_input.call(s)
                },
                {
                    // 提交搜索：推历史、回写关键词、重置分页、跳搜索页。
                    // 注意：绝不 set_input 回写搜索栏 value！TextBox 渲染 SetText
                    // 会打断正在进行的 IME 组合（微信输入法打中文时点按钮/热词 →
                    // WinRT stowed exception 崩溃，WER 异常 88000fa8，加载模块
                    // msctf.dll / textinputframework.dll）。搜索栏完全非受控：
                    // tree value 恒定 → reconcile 判定无变化 → 不 SetText，
                    // 用户输入保留在控件内部，由用户自己编辑。
                    let set_keyword = search_keyword.1.clone();
                    let set_page = search_page.1.clone();
                    let set_route = route.1.clone();
                    let trig = search_trigger.clone();
                    move |raw: String| {
                        let kw = raw.trim().to_string();
                        if kw.is_empty() {
                            return;
                        }
                        crate::diag(format!("[search] submit \"{kw}\""));
                        search_history_push(&kw);
                        // 先标记 Loading（先于 set_* 的 render 入队 → 渲染时
                        // search_loading=true）→ ScrollViewer 复用旧 offset 触发
                        // ViewChanged 时 on_view_changed 有连发保护，不会在无保护
                        // 窗口反复 load_more（首页有 fire Loading 保护，搜索此前缺失）。
                        trig.begin();
                        set_keyword.call(kw.clone());
                        set_page.call(1);
                        set_route.call(Route::Search(kw));
                    }
                },
                search_kind.0,
                &search_items_guard,
                *search_total.borrow().lock().unwrap(),
                search_page.0,
                search_error.borrow().lock().unwrap().clone(),
                matches!(&search_mutation, MutationState::Loading),
                search_loading.borrow().clone(),
                // 热搜/历史持锁借用（不 clone 整表）：两个 20 条 String 表，
                // 搜索页每次重渲染（hover/滚动/输入都会触发）克隆一遍纯属浪费。
                &hot_guard,
                &history_guard,
                // 历史区折叠状态 + 操作回调（删除/清除后 bump → 重渲染读最新 cell）
                search_history_collapsed.0,
                {
                    // 折叠/展开历史 chips
                    let set_collapsed = search_history_collapsed.1.clone();
                    let bump = search_history_bump.1.clone();
                    move || {
                        set_collapsed.call(!search_history_collapsed.0);
                        bump.call(search_history_bump.0 + 1);
                    }
                },
                {
                    // 全部清除历史
                    let bump = search_history_bump.1.clone();
                    move || {
                        crate::diag("[search] clear history");
                        search_history_clear();
                        bump.call(search_history_bump.0 + 1);
                    }
                },
                {
                    // 删除单条历史
                    let bump = search_history_bump.1.clone();
                    move |idx: usize| {
                        crate::diag(format!("[search] remove history #{idx}"));
                        search_history_remove(idx);
                        bump.call(search_history_bump.0 + 1);
                    }
                },
                {
                    // 切分类 tab：重置页码 → deps(kind, page=1) 变化自动重拉；
                    // 同步跳搜索页（首页顶部 tab 点击也进对应分类）
                    let set_kind = search_kind.1.clone();
                    let set_page = search_page.1.clone();
                    let set_route = route.1.clone();
                    let cur_kw = search_keyword.0.clone();
                    move |k: SearchKind| {
                        set_page.call(1);
                        set_kind.call(k);
                        set_route.call(Route::Search(cur_kw.clone()));
                    }
                },
                {
                    // 点击视频结果 → 打开独立播放窗口
                    move |bvid: String| {
                        player_window::open_player_window(bvid);
                    }
                },
                {
                    // 点击直播结果 → 弹窗播放直播间
                    move |room_id: u64| {
                        crate::live_window::open_live_window(room_id);
                    }
                },
                {
                    // 热搜词 / 历史点击 → 直接发起搜索。同样不回写输入框 value
                    //（见提交分支注释：SetText 打断 IME 组合 → stowed exception 崩溃）。
                    let set_keyword = search_keyword.1.clone();
                    let set_page = search_page.1.clone();
                    let set_route = route.1.clone();
                    let trig = search_trigger.clone();
                    move |w: String| {
                        let kw = w.trim().to_string();
                        if kw.is_empty() {
                            return;
                        }
                        crate::diag(format!("[search] word \"{kw}\""));
                        search_history_push(&kw);
                        trig.begin();
                        set_keyword.call(kw.clone());
                        set_page.call(1);
                        set_route.call(Route::Search(kw));
                    }
                },
                {
                    // 滚动触底加载更多：append 模式（replace=false → effect 里 extend）。
                    let set_page = search_page.1.clone();
                    let set_replace = search_replace.borrow().clone();
                    move || {
                        *set_replace.lock().unwrap() = false;
                        set_page.call(search_page.0 + 1);
                    }
                },
                {
                    // 分页栏跳转：整页替换当前结果（replace=true → effect 里清空
                    // 后写入，避免与旧结果拼接错位）。页码越界由 UI 按钮 enabled
                    // 约束，这里只保下限。
                    let set_page = search_page.1.clone();
                    let set_replace = search_replace.borrow().clone();
                    let trig = search_trigger.clone();
                    move |p: u32| {
                        crate::diag(format!("[search] goto page {p}"));
                        *set_replace.lock().unwrap() = true;
                        trig.begin();
                        set_page.call(p.max(1));
                    }
                },
                search_hover.0,
                {
                    let set = search_hover.1.clone();
                    move |h: Option<usize>| set.call(h)
                },
            )]),))
        .with_key("page:search")
        .into();
            crate::diag("[render] Search DONE");
            search_page_el
        },
        Route::Live => {
            // 列数随窗口宽度连续自适应（同首页）：内容区宽 = 窗口客户区宽
            // - 导航栏 200 - scroll_viewer 内边距 32 - 滚动条 ~12；卡片最大宽
            // 240（列间距 16）。直播封面 16:9，随列宽变化。col_w 由上方去抖提供。
            let cover_height = col_w / 16.0 * 9.0;
            // 直播卡片事件回调缓存死键惰性清理（切换分区后旧 room_id 残留）
            {
                let cache = live_handlers.borrow().clone();
                let mut map = cache.lock().unwrap();
                let alive: std::collections::HashSet<u64> =
                    live_rooms.borrow().lock().unwrap().iter().map(|i| i.room_id).collect();
                map.retain(|k, _| alive.contains(k));
            }
            // 渲染路径持锁借用（不 clone 整表）：直播列表随分区可达数百条，
            // 滚动虚拟化窗口每帧 on_scroll 都触发重渲染，旧实现每次把整表
            // 连同全部 String 深拷贝一遍。guard 存活到本分支结束。
            let live_rooms_ref = live_rooms.borrow();
            let live_items = live_rooms_ref.lock().unwrap();
            let live_tabs_snapshot = live_tabs.borrow().lock().unwrap().clone();
            let live_error_snapshot = live_error.borrow().lock().unwrap().clone();
            // 按 room_id 缓存稳定卡片回调（同首页 home_card_handlers）：三个
            // Callback 只构建一次，跨渲染复用同一 Arc（Callback PartialEq 是
            // Arc::ptr_eq）→ can_skip_update 命中、重渲染跳过 diff（虚拟化
            // 滚动 FPS 卡顿根因消除）。
            let live_card_handlers = {
                let cache = live_handlers.borrow().clone();
                let set_hover = live_hover.1.clone();
                move |room_id: u64| -> ui::live::LiveHandlers {
                    let mut map = cache.lock().unwrap();
                    if let Some(h) = map.get(&room_id) {
                        return h.clone();
                    }
                    let tapped = Callback::<()>::new(move |()| {
                        crate::diag(format!("[live] 点击直播卡片 room_id={room_id}，直接弹窗"));
                        crate::live_window::open_live_window(room_id);
                    });
                    let set = set_hover.clone();
                    let entered = Callback::<PointerEventInfo>::new(move |_| set.call(Some(room_id)));
                    let set = set_hover.clone();
                    let exited = Callback::<()>::new(move |()| set.call(None));
                    let h = (tapped, entered, exited);
                    map.insert(room_id, h.clone());
                    h
                }
            };
            grid((ui::live::live_list_ui(
                cols,
                cover_height,
                &*live_items,
                live_error_snapshot,
                &live_tabs_snapshot,
                live_cur.0,
                {
                    // 切换分区：更新共享槽 + 重置页码/列表 → fire 重拉。
                    let set = live_cur.1.clone();
                    let cur_ref = live_cur_ref.borrow().clone();
                    let page = live_page.borrow().clone();
                    let has_more = live_has_more.borrow().clone();
                    let rooms = live_rooms.borrow().clone();
                    let error = live_error.borrow().clone();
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
                        set.call(tab); // 更新 state 触发重渲染
                        fire();
                    }
                },
                live_hover.0,
                live_card_handlers,
                live_scroll.0,
                {
                    let set_scroll = live_scroll.1.clone();
                    move |offset: f64| set_scroll.call(offset)
                },
                inner_size.height.max(240.0),
                {
                    // 滚动触底加载下一页（加载中/无更多时忽略）
                    let loading = live_loading.borrow().clone();
                    let has_more = live_has_more.borrow().clone();
                    let page = live_page.borrow().clone();
                    let fire = fire_live.clone();
                    move || {
                        if *loading.lock().unwrap() {
                            return;
                        }
                        if !*has_more.lock().unwrap() {
                            return;
                        }
                        let p = *page.lock().unwrap();
                        *page.lock().unwrap() = p + 1;
                        fire();
                    }
                },
                {
                    let fire = fire_live.clone();
                    move || fire()
                },
            ),))
            .columns([GridLength::STAR])
            .rows([GridLength::STAR])
            .with_key("page:live")
            .into()
        }
    Route::Me => {
        if !logged_in.0 {
            // 未登录：居中登录引导（点击弹登录窗）
            vstack(fragment(vec![ui::me::login_prompt({
                let set_open = login_open.1.clone();
                move || set_open.call(true)
            })]))
            .with_key("page:me-login")
            .into()
        } else {
            // 已登录：内嵌自己的 UP 主空间（hooks 已在顶层无条件声明，
            // 这里只取渲染结果；私密 Tab 历史/收藏/稍后再看已注入）
            space_el.with_key("page:me").into()
        }
    }
        Route::Settings => {
            // CDN 测速结果持锁借用（不 clone 整表）：设置页重渲染（切换任意
            // 偏好都会触发）不再深拷贝测速结果列表
            let cdn_speeds_ref = cdn_speeds.borrow();
            let cdn_speeds_guard = cdn_speeds_ref.lock().unwrap();
            ui::settings::settings_ui(
            &cdn_speeds_guard,
            matches!(&cdn_mutation, MutationState::Loading),
            {
                let set_version = cdn_version.1.clone();
                move |names: Vec<String>| {
                    crate::cdn::select_multi(&names);
                    set_version.call(cdn_version.0 + 1); // 即时反馈选中态
                }
            },
            {
                let set_req = cdn_test_request.1.clone();
                move || {
                    set_req.call(cdn_test_request.0 + 1);
                }
            },
            backdrop.0,
            {
                let set_state = backdrop.1.clone();
                move |option| {
                    use windows_reactor::Backdrop as B;
                    let b = match option {
                        ui::settings::BackdropOption::Mica => Some(B::Mica),
                        ui::settings::BackdropOption::MicaAlt => Some(B::MicaAlt),
                        ui::settings::BackdropOption::Acrylic => Some(B::Acrylic),
                        ui::settings::BackdropOption::None => None,
                    };
                    windows_reactor::set_backdrop(b);
                    let name = match option {
                        ui::settings::BackdropOption::Mica => "mica",
                        ui::settings::BackdropOption::MicaAlt => "mica_alt",
                        ui::settings::BackdropOption::Acrylic => "acrylic",
                        ui::settings::BackdropOption::None => "none",
                    };
                    crate::cdn::select_backdrop(name);
                    set_state.call(option);
                }
            },
            prefer_qn.0,
            {
                // 偏好画质切换：持久化 + 更新 state（即时反馈选中态）。
                // 播放窗口 detail 拉流时从文件读取生效。
                let set_prefer = prefer_qn.1.clone();
                let set_version = cdn_version.1.clone();
                move |qn: u64| {
                    crate::playback_pref::save(qn);
                    set_prefer.call(qn);
                    set_version.call(cdn_version.0 + 1);
                }
            },
            // ===== 主题色 / 音质偏好 =====
            crate::theme::accent_argb(),
            {
                // 强调色切换（预设色块/选色盘）：持久化 + 立即生效
                let set_version = cdn_version.1.clone();
                move |argb: u32| {
                    crate::theme::set_accent(argb);
                    set_version.call(cdn_version.0 + 1);
                }
            },
            crate::audio_pref::load(),
            {
                // 音质偏好切换：持久化 + 即时反馈
                let set_aq = audio_qn.1.clone();
                let set_version = cdn_version.1.clone();
                move |aq: u64| {
                    crate::audio_pref::save(aq);
                    set_aq.call(aq);
                    set_version.call(cdn_version.0 + 1);
                }
            },
            // ===== 空降助手（SponsorBlock）=====
            crate::sponsorblock::snapshot(),
            {
                let set_version = cdn_version.1.clone();
                move |s: crate::sponsorblock::Settings| {
                    crate::sponsorblock::save(s);
                    set_version.call(cdn_version.0 + 1);
                }
            },
            // ===== 首页推荐算法 =====
            crate::feed_mode::mode_u8(),
            {
                let set_mode = feed_mode_state.1.clone();
                let set_version = cdn_version.1.clone();
                move |m: u8| {
                    crate::feed_mode::save_u8(m);
                    set_mode.call(m);
                    set_version.call(cdn_version.0 + 1);
                }
            },
        )
        .with_key("page:settings")
        .into()
        }
        Route::About => vstack(fragment(vec![ui::settings::about_ui({
            let set_route = route.1.clone();
            move || set_route.call(Route::Settings)
        })]))
        .with_key("page:about")
        .into(),
    };

    let menu_items = vec![
        NavViewItem::new("首页").icon(Symbol::Home).tag("home"),
        // 搜索独立入口：点击即进入搜索页（保留上次关键词；空关键词=搜索首页
        // tab+热搜+历史）。此前只有顶栏搜索框，且它因 reactor bug 从未渲染。
        NavViewItem::new("搜索").icon(Symbol::Find).tag("search"),
        NavViewItem::new("直播").icon(Symbol::Video).tag("live"),
        NavViewItem::new("我的").icon(Symbol::Contact).tag("me"),
        NavViewItem::new("设置").icon(Symbol::Setting).tag("settings"),
        // 关于：独立导航项（WinUI Gallery 同款位置——导航末尾）
        NavViewItem::new("关于").icon(Symbol::Help).tag("about"),
    ];

    // 自定义标题栏 + NavigationView 主体 + FPS 面板（右下角）
    // 必须用 grid 双行（Auto/STAR）而非 vstack：vstack 沿垂直方向给子元素无限
    // 高度约束，NavigationView 高度=内容高度 → Content 区塌陷 → ScrollViewer
    // 被内容撑开、scrollable=0，首页永远滚不动。STAR 行给有限高约束，NavigationView
    // 填满窗口剩余高度，Content 区内的 ScrollViewer 才能滚动/分页。
    let main_content: Element = grid((
        TitleBar::new("Bili-rs")
            .back_button_visible(false)
            .grid_row(0),
        NavigationView::new(menu_items, content)
            .selected_tag(selected_tag)
            .on_selection_changed({
                let set_route = route.1.clone();
                // 搜索入口保留上次关键词（快照在闭包外 clone，move 闭包安全）
                let last_kw = search_keyword.0.clone();
                move |tag: String| {
                    crate::diag(format!("[nav] selected {tag}"));
                    match tag.as_str() {
                    "home" => set_route.call(Route::Home),
                    // 空关键词也进入：search_ui 渲染搜索首页（tab+热搜+历史）
                    "search" => set_route.call(Route::Search(last_kw.clone())),
                    "live" => set_route.call(Route::Live),
                    "me" => {
                        // 重新进入"我的"回到概览（子视图状态保留，再进时展示）
                        let set_me_view = me_view.1.clone();
                        set_me_view.call(MeView::Overview);
                        set_route.call(Route::Me);
                    }
                    "settings" => set_route.call(Route::Settings),
                    "about" => set_route.call(Route::About),
                    _ => {}
                }
                }
            })
            .pane_title("Bili-rs")
            .pane_display_mode(NavigationViewPaneDisplayMode::Left)
            .open_pane_length(200.0)
            .settings_visible(false)
            .back_button_visible(false)
            .grid_row(1)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch),
    ))
    .columns([GridLength::STAR])
    .rows([GridLength::Auto, GridLength::STAR])
    // 内容区透出 Mica：NavigationView 默认模板的 Content 底是半透明
    // Layer 填充（视觉上灰蒙蒙一层，盖住 title bar / 导航栏的通透背景）。
    // 覆写为全透明画刷后页面底与导航栏一致；页面卡片自带底色，可读性
    // 不受影响。挂在根 grid 上对全部页面生效。
    .resources([(
        "NavigationViewContentBackground",
        ResourceValue::SolidColorBrush(Color {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        }),
    )])
    .into();
    // 首页浮动刷新按钮（仅首页显示，右下角）：点击重置分页回第一页重拉。
    // 叠加在主窗口根 grid（与 FPS 面板同层）——scroll_viewer 上叠放浮动
    // 控件交互不可靠且随滚动区裁剪，根 grid 层固定视口右下角。
    let home_refresh: Element = if matches!(&route.0, Route::Home) {
        // 加载中显示白色转圈（ProgressRing），完成后恢复 ↻——给点击明确的
        // 动画反馈，避免"以为没反应"连点触发多次刷新。
        let loading = matches!(&feed_mutation, MutationState::Loading);
        let inner: Element = if loading {
            ProgressRing::indeterminate()
                .width(22.0)
                .height(22.0)
                .foreground(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                })
                .into()
        } else {
            text_block("↻")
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
        border(inner)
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
            .on_tapped({
                let fire = fire_feed.clone();
                let refresh_flag = feed_refresh.borrow().clone();
                let set_visible = feed_pull_visible.1.clone();
                move || {
                    if loading {
                        return; // 加载中忽略点击，防止连发刷新
                    }
                    *refresh_flag.lock().unwrap() = true;
                    set_visible.call(true); // 弹出悬浮刷新浮窗（与滚轮/分隔卡一致）
                    fire();
                }
            })
            .into()
    } else {
        Element::Empty
    };
    grid((main_content, home_refresh, ui::login::login_dialog(
        cx,
        login_open.0,
        {
            let set_open = login_open.1.clone();
            move || set_open.call(false)
        },
        {
            let set_logged = logged_in.1.clone();
            move || set_logged.call(true)
        },
    )))
    .into()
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
    crate::storage::data_dir().join("search_history.txt")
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
    static CELL: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> =
        std::sync::OnceLock::new();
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
