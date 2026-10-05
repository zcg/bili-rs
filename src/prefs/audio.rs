//! 音质偏好：默认音频档（PiliPlus `defaultAudioQa` 同款）
//!
//! 打开视频拉流时按偏好选择音轨（服务端按权限/片源自动降级）。
//! 持久化到应用数据目录。

use std::path::PathBuf;
use crate::core::storage::data_dir;
use std::fs::read_to_string;
use std::fs::write;
use std::sync::Mutex;
use std::sync::OnceLock;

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
    data_dir().join("audio_pref.json")
}

static AQ: OnceLock<Mutex<u64>> = OnceLock::new();

fn aq_cell() -> &'static Mutex<u64> {
    AQ.get_or_init(|| Mutex::new(DEFAULT_AQ))
}

/// 读取偏好音质（启动时 load_from_disk 填充；渲染路径零 I/O）
pub fn load() -> u64 {
    *aq_cell().lock().unwrap()
}

/// 启动时从磁盘加载
pub fn load_from_disk() {
    if let Some(aq) = read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str::<u64>(&s).ok())
        .filter(|q| OPTIONS.iter().any(|(v, _)| v == q))
    {
        *aq_cell().lock().unwrap() = aq;
    }
}

/// 保存偏好音质（同步写内存 + 落盘）
pub fn save(aq: u64) {
    *aq_cell().lock().unwrap() = aq;
    if let Ok(json) = serde_json::to_string(&aq) {
        let _ = write(config_path(), json);
    }
}
