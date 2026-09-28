//! 偏好层：用户设置的读写 + 磁盘持久化（与 UI 解耦，任意层可调用）
//!
//! 各子模块统一形如 `load*()` / `save*()` 的入口，进程内以 `OnceLock` 或
//! 全局状态缓存，渲染路径零文件 IO；落盘位置统一走 `crate::core::storage`
//! 的 `data_dir()`（LOCALAPPDATA，含旧路径迁移）。

pub mod appearance;
pub mod audio;
pub mod danmaku;
pub mod feed_mode;
pub mod net_adaptive;
pub mod playback;
pub mod sponsorblock;
pub mod subtitle;
pub mod theme;
