//! 开窗请求总线。
//!
//! 新版 reactor 只有在**组件生命周期调用**里才拿得到 `ComponentContext`
//! （`open_window` 是它的方法），而开窗的触发点往往是深层回调——卡片点击、
//! 搜索结果、@跳转——那些地方没有 context。这里做一层中转：
//! 回调只入队，组件的周期 tick 在 `update` 里 drain 并真正开窗。
//!
//! 为什么不用 thread_local 直接存 context：生命周期比窗口复杂，容易悬垂；
//! 队列是单向、可审计、天然去重的。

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

static QUEUE: Mutex<VecDeque<WindowRequest>> = Mutex::new(VecDeque::new());

/// 请求开一个窗口（可从任意回调调用，非阻塞）。
pub fn request(req: WindowRequest) {
    if let Ok(mut q) = QUEUE.lock() {
        q.push_back(req);
    }
}

/// 取出全部待开窗口请求（组件 tick 里调用；取出即清空）。
pub fn drain() -> Vec<WindowRequest> {
    QUEUE
        .lock()
        .map(|mut q| q.drain(..).collect::<Vec<_>>())
        .unwrap_or_default()
}
