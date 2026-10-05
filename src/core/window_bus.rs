//! 开窗请求总线。
//!
//! 新版 reactor 只有在**组件生命周期调用**里才拿得到 `ComponentContext`
//! （`open_window` 是它的方法），而开窗的触发点往往是深层回调——卡片点击、
//! 搜索结果、@跳转——那些地方没有 context。这里做一层中转：
//! 回调只入队，组件的周期 tick 在 `update` 里 drain 并真正开窗。
//!
//! 为什么不用 thread_local 直接存 context：生命周期比窗口复杂，容易悬垂；
//! 队列是单向、可审计的。
//!
//! **去重在入队侧做**（`request`，按时间窗），不是消费端：入队时用
//! [`DEDUP_WINDOW`]（600ms）的时间窗吸收"短时间内重复到达的完全相同请求"，
//! 典型是双击——
//! 两次 `Tapped` 常常跨 tick 周期（tick 120ms），只靠 `drain()` 侧"同一拍去重"
//! 吸收不掉，结果就是同一个视频开出两个播放窗口、两份 DASH 拉流（对本来就吃紧的
//! CDN 是叠加压力）；600ms 又远小于"关掉窗口再点开同一个视频"的间隔，不会误伤
//! 用户真实的重复意图。
//!
//! 消费端（`app.rs` 的 tick）另有一层兜底：同一拍 drain 出来的结果里**完全相同的
//! 请求只开第一个**。两层都留是因为入队侧的时间窗是尽力而为（跨线程、受 tick 相位
//! 影响），它不保证一拍内绝不出现两条相同请求；反过来，只有消费端那一层也不够
//! （见上）。改动其中任何一层前请先读 `app.rs::RootMsg::Tick` 的注释。

use std::collections::VecDeque;
use std::sync::Mutex;
use crate::core::diag::diag;
use std::rc::Rc;
use std::time::Duration;
use std::time::Instant;

thread_local! {
    /// UI 线程侧的「入队即唤醒」回调（根组件在 `create` 里注册一次）。
    ///
    /// **为什么是 thread_local 而不是 `static`**：reactor 的 `LocalSender` 内部是
    /// `Rc<RefCell<..>>`（非 Send/Sync），存不进 `static`；而 `request()` 的调用点
    /// 全在 UI 线程的控件回调里（卡片点击 / 按钮 / 色盘 / 开窗意图），thread_local
    /// 正好对得上。
    ///
    /// **没有注册（或从非 UI 线程调用）时是 no-op**：请求照样入队，但没人被唤醒去
    /// `drain()` —— 所以"从后台线程调 `request()`"是**错误用法**，[`wake`] 会为此
    /// 写一条诊断把它暴露出来。
    static WAKER: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

/// 注册唤醒器：由根组件在 `create` 阶段调用一次，回调体通常是
/// `sender.send(RootMsg::Tick)`（tick 里 drain 本队列并真正开窗）。
pub fn set_waker(waker: impl Fn() + 'static) {
    WAKER.with(|cell| *cell.borrow_mut() = Some(Rc::new(waker)));
}

/// 入队后唤醒消费端（一次消息投递，不阻塞）。
///
/// 先取 `Rc` 副本再调用，**不在持有 `RefCell` 借用期间执行回调**——回调里若再次
/// 入队（同线程重入）会撞上 `borrow_mut` 而 panic。
fn wake() {
    let waker = WAKER.with(|cell| cell.borrow().clone());
    match waker {
        Some(f) => f(),
        None => diag(
            "[window_bus] 当前线程没有注册唤醒器：请求已入队但不会被主动消费（调用点可能在后台线程）",
        ),
    }
}

/// 一个待开的独立窗口。
#[derive(Clone, Debug, PartialEq)]
pub enum WindowRequest {
    /// 播放窗口
    Player { bvid: String },
    /// 直播窗口
    Live { room_id: u64 },
    /// UP 主空间窗口
    Up { mid: u64 },
    /// 番剧 / 影视详情窗口（PGC，`/pgc/view/web/season`）
    Pgc { season_id: u64 },
    /// 专栏文章阅读窗口（`/x/article/view`）
    Article { cvid: i64 },
    /// 动态评论窗口
    DynamicComments {
        ctype: i64,
        oid: i64,
        excerpt: String,
    },
    /// 主题色选色盘（原 theme.rs 的独立窗口）
    ColorPicker { argb: u32 },
    /// 「外观」设置窗口（材质 / 浓度 / 透明度 / 边框 / 圆角）
    Appearance,
    /// 请求主窗口弹出登录对话框（密码 / 扫码）。UP 空间视图里的"登录"按钮
    /// 无论出现在独立窗口还是内嵌页里都用同一条意图通道 —— 弹窗本身由主窗口
    /// 的 Root 持有，这里只投递"要登录"。
    OpenLogin,
    /// 风控人机验证窗口（极验滑块，WebView2 承载）。
    ///
    /// 由 `api::risk_control` 在注册 gaia 会话成功后投递。它是**唯一**允许打扰
    /// 用户的恢复路径——限流类风控一律静默退避重放，绝不走这里。
    RiskVerify { challenge: RiskChallenge },
}

/// 极验滑块所需的三个参数（随窗口请求一起投递）。
///
/// 单独成类型而不是内联三个 `String`：`WindowRequest` 要参与 `PartialEq` 去重，
/// 内联字段在构造处无法区分"哪个是 gt、哪个是 challenge"，极易传反顺序。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RiskChallenge {
    /// 极验站点标识。
    pub gt: String,
    /// 本次挑战的挑战串。
    pub challenge: String,
    /// gaia 会话令牌，验证通过后需原样回传。
    pub token: String,
}

/// 同一请求在这个时间窗内重复到达时只保留第一条。
///
/// 为什么必须在**入队侧**做：双击产生的两次 `Tapped` 间隔可能跨过消费时机
/// （tick 不再有固定周期，见 `app.rs` 的 `COVER_POLL_MS`），只在 `drain()` 侧
/// 做"同一拍去重"吸收不了，结果就是同一个视频开出两个播放窗口、两份 DASH
/// 拉流（对本来就吃紧的 CDN 是叠加压力）。窗口取 600ms：远大于双击间隔，
/// 又远小于"关掉窗口再点开同一个视频"的间隔。
const DEDUP_WINDOW: Duration = Duration::from_millis(600);

struct Bus {
    queue: VecDeque<WindowRequest>,
    /// 最近入队的请求（吸收时间窗内的重复），随 `request` 惰性清理。
    recent: Vec<(WindowRequest, Instant)>,
}

static BUS: Mutex<Bus> = Mutex::new(Bus {
    queue: VecDeque::new(),
    recent: Vec::new(),
});

/// 请求开一个窗口（可从任意回调调用，非阻塞）。
///
/// 时间窗内完全相同的请求只入队一次（见 [`DEDUP_WINDOW`]）；入队成功后**立刻
/// 唤醒**根组件（[`set_waker`] 注册），开窗不再依赖周期轮询。
pub fn request(req: WindowRequest) {
    let now = Instant::now();
    let Ok(mut bus) = BUS.lock() else {
        return;
    };
    bus.recent
        .retain(|(_, at)| now.duration_since(*at) < DEDUP_WINDOW);
    if bus.recent.iter().any(|(r, _)| r == &req) {
        // 时间窗内已有同一请求：多半是双击的第二下，丢弃。
        return;
    }
    bus.recent.push((req.clone(), now));
    bus.queue.push_back(req);
    // 唤醒必须在**放锁之后**：回调体（send(Tick)）在极少数时序下可能立刻
    // 促成本组件重入 update → 再次 lock BUS，Mutex 不可重入。
    drop(bus);
    wake();
}

/// 取出全部待开窗口请求（组件 tick 里调用；取出即清空）。
pub fn drain() -> Vec<WindowRequest> {
    BUS.lock()
        .map(|mut bus| bus.queue.drain(..).collect::<Vec<_>>())
        .unwrap_or_default()
}
