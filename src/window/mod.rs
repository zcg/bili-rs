//! 独立窗口层：每个窗口一个 Component（各自独立的窗口声明生命周期）
//!
//! 主窗口内的页面组件见 `crate::ui`；这里只放经 `open_window` 打开的独立窗口
//! （播放窗 / 直播窗 / UP 空间窗），它们各自声明自己的 `window_title` 与
//! `window_visuals`。

pub mod live;
pub mod player;
pub mod up;
