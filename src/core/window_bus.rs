//! 开窗请求总线。
//!
//! 新版 reactor 只有在**组件生命周期调用**里才拿得到 `ComponentContext`
//! （`open_window` 是它的方法），而开窗的触发点往往是深层回调——卡片点击、
//! 搜索结果、@跳转——那些地方没有 context。这里做一层中转：
//! 回调只入队，组件的周期 tick 在 `update` 里 drain 并真正开窗。
//!
//! 为什么不用 thread_local 直接存 context：生命周期比窗口复杂，容易悬垂；
//! 队列是单向、可审计的。**去重在消费端做**（`drain()` 只是取出全部请求，
//! 同一拍内完全相同的请求由 app.rs 的 tick 只开一个窗口）——这里不做去重，
//! 否则"同一张卡片点两次"这种语义就分不清了。

use std::collections::VecDeque;
use std::sync::Mutex;

/// 一个待开的独立窗口。
#[derive(Clone, Debug, PartialEq)]
pub enum WindowRequest {
    /// 播放窗口
    Player { bvid: String },
    /// 直播窗口
    Live { room_id: u64 },
    /// UP 主空间窗口
    Up { mid: u64 },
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
}

/// 同一请求在这个时间窗内重复到达时只保留第一条。
///
/// 为什么必须在**入队侧**做：tick 周期 120ms，而双击产生的两次 `Tapped`
/// 间隔常常大于一拍——只在 `drain()` 侧做"同一拍去重"吸收不了，结果就是
/// 同一个视频开出两个播放窗口、两份 DASH 拉流（对本来就吃紧的 CDN 是叠加压力）。
/// 窗口取 600ms：远大于双击间隔，又远小于"关掉窗口再点开同一个视频"的间隔。
const DEDUP_WINDOW: std::time::Duration = std::time::Duration::from_millis(600);

struct Bus {
    queue: VecDeque<WindowRequest>,
    /// 最近入队的请求（吸收时间窗内的重复），随 `request` 惰性清理。
    recent: Vec<(WindowRequest, std::time::Instant)>,
}

static BUS: Mutex<Bus> = Mutex::new(Bus {
    queue: VecDeque::new(),
    recent: Vec::new(),
});

/// 请求开一个窗口（可从任意回调调用，非阻塞）。
///
/// 时间窗内完全相同的请求只入队一次（见 [`DEDUP_WINDOW`]）。
pub fn request(req: WindowRequest) {
    let now = std::time::Instant::now();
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
}

/// 取出全部待开窗口请求（组件 tick 里调用；取出即清空）。
pub fn drain() -> Vec<WindowRequest> {
    BUS.lock()
        .map(|mut bus| bus.queue.drain(..).collect::<Vec<_>>())
        .unwrap_or_default()
}
