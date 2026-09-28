//! UI 层：reactor 页面组件
//! （页面已迁至 `page/` 子模块；播放器详情在独立播放窗口 `crate::window::player`，
//! 不再属于页面组件）

pub mod appearance_window;
/// 卡片公共件：事件回调契约（`CardHandlers`）+ 通用视频卡片渲染
pub mod card;
/// 选色盘窗口（强调色）：组件在 UI 层，偏好数据仍在 `crate::prefs::theme`
pub mod color_picker_window;
/// 排版基础件（旧 type-ramp 便捷函数的等价实现，见 MIGRATION_GUIDE.md 5.1）
pub mod kit;
pub mod page;
/// 私密 Tab（历史 / 收藏夹 / 稍后再看）："我的"页与 UP 空间窗口共用，不依赖 window
pub mod private_tabs;
/// 虚拟化网格（列分配 + 可见区间 + 占位 spacer）：首页瀑布流与直播规则网格共用
pub mod virtual_grid;
