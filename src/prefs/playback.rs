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
use crate::core::storage::data_dir;
use std::fs::read_to_string;
use std::fs::write;

/// 「自动」偏好代号：ABR 按网络自适应升降档（仅用户显式选择后生效）
pub const QN_AUTO: u64 = 0;
/// B 站画质代号（qn）
pub const QN_8K: u64 = 127;
pub const QN_4K: u64 = 120;
pub const QN_HDR: u64 = 125;
pub const QN_DOLBY_VISION: u64 = 126;
pub const QN_1080P60: u64 = 116;
pub const QN_1080P_PLUS: u64 = 112;
pub const QN_1080P: u64 = 80;
pub const QN_720P60: u64 = 74;
pub const QN_720P: u64 = 64;
pub const QN_480P: u64 = 32;
pub const QN_360P: u64 = 16;

/// 设置页选项（值, 标签）："自动"置顶，其余**按 qn 从高到低**。
///
/// ⚠️ **9 → 12 项**（用户 2026-09-29："我看从这个 360P 到这个 8K，这其中的所有选项
/// 我建议全部提供，这样的话用户可以选择到最好的、最想要的那个选项都可以，这样的话
/// 就不会被限制住"）。原来漏掉的三档是 `127 8K` / `112 1080P+ 高码率` /
/// `74 720P 60帧` —— 少了它们，"最想要的"那档恰好选不到。
///
/// 缺档的代价不是"少一行"而是**静默降级**：`resolve_request_qn` 把偏好原样发给
/// playurl，服务端找不到该档就下发最近的可用档，用户以为自己在看 8K、实际是 1080P，
/// 而且**界面上没有任何提示**。全量列出 = 把选择权交回用户，服务端降级时
/// `actual_qn` 会如实反映到按钮文案上。
///
/// 顺序按 qn 降序（8K 127 > 杜比 126 > HDR 125 > 4K 120 > 1080P60 116 >
/// 1080P+ 112 > 1080P 80 > 720P60 74 > 720P 64 > 480P 32 > 360P 16），
/// 与 B 站客户端的档位表顺序一致。
pub const OPTIONS: [(u64, &str); 12] = [
    (QN_AUTO, "自动（按网速自适应升降档）"),
    (QN_8K, "8K 超高清"),
    (QN_DOLBY_VISION, "杜比视界"),
    (QN_HDR, "HDR 真彩"),
    (QN_4K, "4K 超清"),
    (QN_1080P60, "1080P 60帧"),
    (QN_1080P_PLUS, "1080P+ 高码率"),
    (QN_1080P, "1080P 高清"),
    (QN_720P60, "720P 60帧"),
    (QN_720P, "720P 高清"),
    (QN_480P, "480P 清晰"),
    (QN_360P, "360P 流畅"),
];

/// 默认画质。**公开**是为了让设置页的"选中项回落"能按值反查下标，而不是写死一个
/// 魔数下标 —— `OPTIONS` 一增删项，魔数就会静默指到别的档上（原来 `unwrap_or(4)`
/// 在 9 项时指的是 1080P60，本来就不是 `DEFAULT_QN`；加到 12 项后偏差更大）。
pub const DEFAULT_QN: u64 = QN_1080P;

/// `DEFAULT_QN` 在 [`OPTIONS`] 里的下标。`OPTIONS` 里找不到时返回 0（"自动"），
/// 属于"配置与表不一致"的兜底，正常不会走到。
pub fn default_index() -> usize {
    OPTIONS
        .iter()
        .position(|(v, _)| *v == DEFAULT_QN)
        .unwrap_or(0)
}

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
    data_dir().join("playback_pref.json")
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
    if let Some(qn) = read_to_string(config_path())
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
        let _ = write(config_path(), json);
    }
}
