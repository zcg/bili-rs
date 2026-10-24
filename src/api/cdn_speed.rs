//! 「点测」结果缓存：CDN 枚举线路的**手动测速**成绩（设置页那张表唯一的数据源）。
//!
//! # 为什么必须只有一个来源（2026-10-17 修）
//!
//! 设置页原来同时显示两套数字：
//! - **点测**：用户按「重新测速」触发的 `video::cdn_speed_test`（视/音分开，1.5MB 下载）；
//! - **后台复测**：`prefs::net_adaptive` 自适应循环的低成本小样本采样（带"评分"）。
//!
//! 两者口径不同（样本量差一个数量级；一个在播放中被抢带宽、一个在空闲时突发），
//! 同一条线路能差 2~3 倍。更糟的是当时的显示优先级**把后台复测排在点测前面**，
//! 于是"用户刚测出 15 MB/s，勾选一下再看就变成 5 MB/s"——用户原话：
//! "前后不一……这确实是个问题，需要解决"。
//!
//! 现在的口径：
//! - **这张表只显示点测结果**（用户亲手触发、可复现、带时间戳），一行一种格式；
//! - 后台复测**只服务选路**，不在这张表里显示数字（要看它去诊断浮层）；
//! - 结果**落盘**，重启后仍是同一批数字，不会再"换一副样子"。

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::core::storage::data_dir;

/// 单条线路的点测成绩。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdnSpeed {
    pub name: String,
    pub video_mbs: f64,
    pub audio_mbs: f64,
    /// 测出该成绩的**墙钟毫秒**（界面用它显示"N 分钟前"）。
    pub measured_ms: u64,
}

static CACHE: OnceLock<Mutex<Vec<CdnSpeed>>> = OnceLock::new();

fn path() -> PathBuf {
    data_dir().join("cdn_speed.json")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn cache() -> &'static Mutex<Vec<CdnSpeed>> {
    CACHE.get_or_init(|| {
        let list = std::fs::read(path())
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<CdnSpeed>>(&b).ok())
            .unwrap_or_default();
        Mutex::new(list)
    })
}

/// 全部点测成绩（顺序 = 测出的先后）。
pub fn all() -> Vec<CdnSpeed> {
    cache().lock().unwrap().clone()
}

/// 某线路的点测成绩（没测过 → `None`）。
pub fn get(name: &str) -> Option<CdnSpeed> {
    cache()
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.name == name)
        .cloned()
}

/// 记录一条点测成绩（同名覆盖）并**立即落盘**。
pub fn record(name: &str, video_mbs: f64, audio_mbs: f64) {
    {
        let mut guard = cache().lock().unwrap();
        let item = CdnSpeed {
            name: name.to_string(),
            video_mbs,
            audio_mbs,
            measured_ms: now_ms(),
        };
        match guard.iter_mut().find(|s| s.name == name) {
            Some(slot) => *slot = item,
            None => guard.push(item),
        }
    }
    save();
}

fn save() {
    let list = cache().lock().unwrap().clone();
    if let Ok(json) = serde_json::to_vec(&list) {
        let _ = std::fs::write(path(), json);
    }
}
