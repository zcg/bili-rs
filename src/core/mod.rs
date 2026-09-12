//! 基础设施层：与业务无关的通用设施（持久化目录、诊断日志、窗口总线、图片缓存）
//!
//! 不依赖上层（api / prefs / model / playback / window / ui），可被任意层调用。

pub mod diag;
pub mod image_cache;
pub mod storage;
pub mod window_bus;
