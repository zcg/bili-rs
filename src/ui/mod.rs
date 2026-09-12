//! UI 层：reactor 页面组件
//! （页面已迁至 `page/` 子模块；播放器详情在独立播放窗口 `crate::window::player`，
//! 不再属于页面组件）

pub mod appearance_window;
/// 排版基础件（旧 type-ramp 便捷函数的等价实现，见 MIGRATION_GUIDE.md 5.1）
pub mod kit;
pub mod page;
