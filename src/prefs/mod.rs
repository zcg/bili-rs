//! 偏好层：用户设置的读写 + 磁盘持久化（与 UI 解耦，任意层可调用）
//!
//! 各子模块统一形如 `load*()` / `save*()` 的入口，进程内以 `OnceLock` 或
//! 全局状态缓存，渲染路径零文件 IO；落盘位置统一走 `crate::core::storage`
//! 的 `data_dir()`（LOCALAPPDATA，含旧路径迁移）。

pub mod appearance;
pub mod audio;
pub mod danmaku;
pub mod feed_mode;
/// 字体偏好（字体族 + 全局字号缩放）。
///
/// 独立成文件而不是塞进 `appearance`：`appearance` 管的是"颜色/主题/诊断浮层"
/// 这类**看**的设置；字体同时影响**读起来**的舒适度，以及一堆按字号手算出来的
/// 固定布局（评论折行宽度、图标占位、简介区高度），单独一个文件更醒目，出问题时
/// 也能一眼看出该一起回退哪些地方。
pub mod font;
pub mod net_adaptive;
pub mod playback;
pub mod sponsorblock;
pub mod subtitle;
pub mod theme;
