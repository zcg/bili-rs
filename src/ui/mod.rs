//! UI 层：reactor 页面组件
//! （播放器详情已迁至独立播放窗口 player_window.rs，不再属于页面组件）

pub mod appearance_window;
pub mod home;
/// 排版基础件（旧 type-ramp 便捷函数的等价实现，见 MIGRATION_GUIDE.md 5.1）
pub mod kit;
pub mod live;
pub mod login;
pub mod me;
pub mod search;
pub mod settings;
