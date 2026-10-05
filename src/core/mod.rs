//! 基础设施层：与业务无关的通用设施（持久化目录、诊断日志、窗口总线、图片缓存）
//!
//! 不依赖上层（api / prefs / model / playback / window / ui），可被任意层调用。

/// 弹幕合并引擎（纯算法，见模块头）。
///
/// `allow(dead_code)`：本模块由已落地的算法层 + 待接线的 UI 组成——设置项读写与
/// 播放器渲染的接线点写在 `docs/research/pilinara-absorption-plan.md` §5.2，
/// 接线完成后即可移除本属性（届时未使用的符号会重新暴露出来，正是想要的效果）。
#[allow(dead_code)]
pub mod danmaku_merge;
/// 墙上时钟与公历换算的**唯一一份**实现（原先散在 player / net_adaptive / shell
/// 里各抄一份，详见模块文档）。
pub mod datetime;
pub mod diag;
pub mod image_cache;
/// 调起系统外壳（打开外部链接、保存图片到磁盘）。
pub mod shell;
/// 进度条拖动预览的雪碧图（videoshot）计划、单帧切片与帧缓存。
///
/// `allow(dead_code)`：核心切片/缓存逻辑已落地并有单测锁定，UI 接线点
/// （window/player.rs 拖动进度条 → 后台切片 → reactor `Image::source_data`）
/// 由另一代理完成，接线后移除本属性。
#[allow(dead_code)]
pub mod sprite;
pub mod storage;
pub mod window_bus;
