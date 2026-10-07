//! 主窗口内的页面：每页一个 `*_ui` 渲染入口或页面组件。
//!
//! 独立窗口（播放 / 直播 / UP 空间）不在这一层，见 `crate::window`。
//! `crate::ui::appearance_window` 是设置页开出的独立窗口，但仍按 UI 层归置。

pub mod home;
pub mod live;
pub mod login;
pub mod me;
pub mod pgc_rank;
pub mod search;
pub mod settings;
