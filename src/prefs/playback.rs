//! 播放偏好：默认画质（PiliPlus `defaultVideoQa` 同款逻辑 + 「自动」档）
//!
//! 打开视频时 playurl **直接按偏好档请求**（服务端按权限/片源自动降级，
//! actual_qn 即生效画质）——一次选定，不做"先拉最高再降档"的二次切换。
//!
//! 画质策略（用户定规，2026-08-29）：
//! - 选**固定档位**（如 1080P）→ 播放器绝不自动升降档；网络不足只换 CDN
//!   源或暂停提示，画质决定权完全在用户；
//! - 选**「自动」**→ 播放窗口进入 ABR 模式（按实测供给自适应升降档）。
//!
//! 「自动」必须由用户显式选择（设置页本选项或播放器画质菜单），不设默认。
//!
//! 持久化到应用数据目录（storage::data_dir），播放窗口独立线程直接读文件。

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// 「自动」偏好代号：ABR 按网络自适应升降档（仅用户显式选择后生效）
pub const QN_AUTO: u64 = 0;
/// B 站画质代号（qn）
pub const QN_4K: u64 = 120;
pub const QN_HDR: u64 = 125;
pub const QN_DOLBY_VISION: u64 = 126;
pub const QN_1080P60: u64 = 116;
pub const QN_1080P: u64 = 80;
pub const QN_720P: u64 = 64;
pub const QN_480P: u64 = 32;
pub const QN_360P: u64 = 16;

/// 设置页选项（值, 标签）："自动"置顶，其余按画质从高到低
pub const OPTIONS: [(u64, &str); 9] = [
    (QN_AUTO, "自动（按网速自适应升降档）"),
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

/// 当前偏好是否为「自动」（ABR 模式）
pub fn is_auto() -> bool {
    load() == QN_AUTO
}

/// 偏好对应的 play_url 请求档：「自动」以 1080P 起播（ABR 随后按实测供给
/// 自适应升降；服务端按权限/片源就近下发 actual_qn），固定档原样请求。
pub fn resolve_request_qn(prefer_qn: u64) -> u64 {
    if prefer_qn == QN_AUTO {
        QN_1080P
    } else {
        prefer_qn
    }
}

fn config_path() -> PathBuf {
    crate::core::storage::data_dir().join("playback_pref.json")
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
