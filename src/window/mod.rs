//! 独立窗口层：每个窗口一个 Component（各自独立的窗口声明生命周期）
//!
//! 主窗口内的页面组件见 `crate::ui`；这里只放经 `open_window` 打开的独立窗口
//! （播放窗 / 直播窗 / UP 空间窗 / 番剧影视详情窗 / 专栏阅读窗 / 风控验证窗），
//! 它们各自声明自己的 `window_title` 与 `window_visuals`。

pub mod article;
pub mod live;
pub mod pgc;
pub mod player;
/// 风控人机验证窗口（WebView2 承载极验滑块）。
///
/// 放在独立窗口而非主窗口遮罩层：验证是阻塞式长流程（用户要拖滑块，可能失败要
/// 重试），期间必须让主窗口照常可用——遮罩会把它整个盖住，用户连"取消去干别的"
/// 都做不到。
pub mod risk_verify;
pub mod up;
