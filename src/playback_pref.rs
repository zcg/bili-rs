//! 播放偏好：默认画质（PiliPlus `defaultVideoQa` 同款逻辑）
//!
//! 打开视频时 playurl **直接按偏好档请求**（服务端按权限/片源自动降级，
//! actual_qn 即生效画质）——一次选定，不做"先拉最高再降档"的二次切换，
//! 也不做带宽感知自动升降档（用户明确要求：选了偏好就只用偏好，避免每次
//! 自动切档重新拉流导致"播一小段跳回开头"）。
//!
//! 持久化到应用数据目录（storage::data_dir），播放窗口独立线程直接读文件。

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// B 站画质代号（qn）。AUTO 仅作内部占位——设置页均为具体 qn。
pub const QN_4K: u64 = 120;
pub const QN_HDR: u64 = 125;
pub const QN_DOLBY_VISION: u64 = 126;
pub const QN_1080P60: u64 = 116;
pub const QN_1080P: u64 = 80;
pub const QN_720P: u64 = 64;
pub const QN_480P: u64 = 32;
pub const QN_360P: u64 = 16;

/// 设置页选项（值, 标签），按画质从高到低（PiliPlus defaultVideoQa 同款档位）
pub const OPTIONS: [(u64, &str); 8] = [
    (QN_DOLBY_VISION, "杜比视界"),
    (QN_HDR, "HDR 真彩"),
    (QN_4K, "4K 超清"),
    (QN_1080P60, "1080P 60帧"),
    (QN_1080P, "1080P 高清"),
    (QN_720P, "720P 高清"),
    (QN_480P, "480P 清晰"),
    (QN_360P, "360P 流畅"),
];

const DEFAULT_QN: u64 = QN_1080P;

fn config_path() -> PathBuf {
    crate::storage::data_dir().join("playback_pref.json")
}

static PREF: OnceLock<Mutex<u64>> = OnceLock::new();

fn pref_cell() -> &'static Mutex<u64> {
    PREF.get_or_init(|| Mutex::new(DEFAULT_QN))
}

/// 读取偏好画质（启动时 load() 填充；渲染路径零 I/O）
pub fn load() -> u64 {
    *pref_cell().lock().unwrap()
}

/// 启动时从磁盘加载（main 调用一次）
pub fn load_from_disk() {
    if let Some(qn) = std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str::<u64>(&s).ok())
        .filter(|q| OPTIONS.iter().any(|(v, _)| v == q))
    {
        *pref_cell().lock().unwrap() = qn;
    }
}

/// 保存偏好画质（同步写内存 + 落盘）
pub fn save(qn: u64) {
    *pref_cell().lock().unwrap() = qn;
    if let Ok(json) = serde_json::to_string(&qn) {
        let _ = std::fs::write(config_path(), json);
    }
}
