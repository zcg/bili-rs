//! 音质偏好：默认音频档（PiliPlus `defaultAudioQa` 同款）
//!
//! 打开视频拉流时按偏好选择音轨（服务端按权限/片源自动降级）。
//! 持久化到应用数据目录。

use std::path::PathBuf;

/// B 站音质代号（quality）
pub const AQ_HIRES: u64 = 30251; // Hi-Res 无损
pub const AQ_DOLBY: u64 = 30250; // 杜比全景声
pub const AQ_192K: u64 = 30280; // 高码率
pub const AQ_132K: u64 = 30232; // 标准
pub const AQ_64K: u64 = 30216; // 流畅

/// 设置页选项（值, 标签），按音质从高到低
pub const OPTIONS: [(u64, &str); 5] = [
    (AQ_HIRES, "Hi-Res 无损"),
    (AQ_DOLBY, "杜比全景声"),
    (AQ_192K, "高码率 192K"),
    (AQ_132K, "标准 132K"),
    (AQ_64K, "流畅 64K"),
];

const DEFAULT_AQ: u64 = AQ_192K;

fn config_path() -> PathBuf {
    crate::storage::data_dir().join("audio_pref.json")
}

/// 读取偏好音质（文件缺失/损坏回退默认高码率）
pub fn load() -> u64 {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str::<u64>(&s).ok())
        .filter(|q| OPTIONS.iter().any(|(v, _)| v == q))
        .unwrap_or(DEFAULT_AQ)
}

/// 保存偏好音质
pub fn save(aq: u64) {
    if let Ok(json) = serde_json::to_string(&aq) {
        let _ = std::fs::write(config_path(), json);
    }
}
