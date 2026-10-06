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

// ===================== 免登录 1080P =====================
//
// 匿名请求 `/x/player/wbi/playurl` 时，B 站默认只下发 360P/480P
// （`dash.video[].id = [16,32]`）。带上 `try_look=1` **加**四个 `dm_img_*`
// 设备指纹参数后能解锁到 `[16,32,64,80]`（720P + 1080P）。
//
// 参数组合的实测必要性矩阵、为什么"只发 try_look"无效、以及"四个一个都不能少"
// 的证据，见 `bpi_rs::video::params::VideoPlayUrlParams::dm_img` 的文档。
//
// 能力上限：**只到 1080P(id=80)**。1080P+(112) / 60帧(116) / 4K(120) / HDR
// 匿名拿不到——那是账号等级限制，不是参数问题。别指望这里能白拿 4K。
//
// **为什么单独一个文件**而不是并进 `playback_pref.json`：那份文件存的是一个
// **裸 u64**（见 `load_from_disk` 的 `from_str::<u64>`），改成对象就要写迁移，
// 为一个独立开关付这个代价不值得。本仓库的惯例本来就是"一concern 一文件"
// （`feed_mode.json` / `buvid.json` / `appearance.json`…）。
//
// **默认开**：这不改变任何已有能力（开着最多拿到 1080P，拿不到就退回 360P/480P），
// 而默认关的话新用户会一直卡在 480P 却不知道为什么。关掉它只对"想确认
// 匿名到底能拿多少档"这种排查场景有意义。

fn no_login_1080p_path() -> PathBuf {
    data_dir().join("no_login_1080p.json")
}

static NO_LOGIN_1080P: OnceLock<Mutex<bool>> = OnceLock::new();

fn no_login_1080p_cell() -> &'static Mutex<bool> {
    NO_LOGIN_1080P.get_or_init(|| Mutex::new(true))
}

/// 未登录时是否请求免登录 1080P（`try_look` + `dm_img_*` 四件套）。默认 `true`。
///
/// 渲染路径可安全调用（只读内存）。
pub fn no_login_1080p() -> bool {
    *no_login_1080p_cell().lock().unwrap()
}

/// 启动时从磁盘加载。**文件缺失时保持默认 `true`**——与 `load_from_disk` 对画质
/// 的处理相反：那里"文件缺失"意味着"用默认值覆盖"，而这里"文件缺失"就该是
/// 默认开启，所以不需要写盘。
pub fn load_no_login_1080p_from_disk() {
    if let Some(v) = read_to_string(no_login_1080p_path())
        .ok()
        .and_then(|s| serde_json::from_str::<bool>(&s).ok())
    {
        *no_login_1080p_cell().lock().unwrap() = v;
    }
}

/// 设置并落盘（设置页开关）。
pub fn set_no_login_1080p(on: bool) {
    *no_login_1080p_cell().lock().unwrap() = on;
    if let Ok(json) = serde_json::to_string(&on) {
        let _ = write(no_login_1080p_path(), json);
    }
}

// ===================== 视频编码偏好 =====================
//
// B 站对**同一清晰度**通常同时下发三条流：AVC(H.264) / HEVC(H.265) / AV1。
// 兼容性递减、同画质码率也递减（见 [`crate::model::Codec`] 的表）。
//
// **默认 AVC**：兼容最好。老设备/老解码器/远程播放场景下选 HEVC/AV1 可能直接
// 黑屏或走软解卡成幻灯片。愿意为了省码率的用户自己在设置页或控制栏切。
//
// 为什么值得做成开关而不写死：同画质下 HEVC 的码率只有 AVC 的一半左右
// （BiliDesk 实测省 37~50%）。带宽受限或被 CDN 限速时，这一半直接换成流畅度。
//
// ⚠️ 早期这里写的理由是「Erika 每 256KB 一个 Range 请求，省码率 = 请求数等比
// 减少，收益被放大数倍」—— **那是旧状态**。Erika 现在是**顺序长读**（单条
// 持续读的长连接，生产默认），旧分段路径只作兜底。所以收益就是朴素的省带宽。

fn codec_path() -> PathBuf {
    data_dir().join("video_codec.json")
}

static CODEC: OnceLock<Mutex<crate::model::Codec>> = OnceLock::new();

fn codec_cell() -> &'static Mutex<crate::model::Codec> {
    CODEC.get_or_init(|| Mutex::new(crate::model::Codec::default()))
}

/// 当前编码偏好（渲染路径可安全调用，只读内存）。
pub fn codec() -> crate::model::Codec {
    *codec_cell().lock().unwrap()
}

/// 启动时从磁盘加载。文件缺失 / 认不出 → 保持默认 AVC（**不**覆写磁盘）。
pub fn load_codec_from_disk() {
    if let Some(s) = read_to_string(codec_path()).ok() {
        if let Ok(name) = serde_json::from_str::<String>(&s) {
            let picked = crate::model::Codec::ALL
                .into_iter()
                .find(|c| c.label() == name);
            if let Some(c) = picked {
                *codec_cell().lock().unwrap() = c;
            }
        }
    }
}

/// 设置并落盘。返回是否**真的改了**（用于决定要不要重拉流）。
///
/// **两段式**：先写内存并释放 guard，再落盘。与同文件 `save()` /
/// `set_no_login_1080p()` 同款。
///
/// ⚠️ 别把 `write()` 挪进 guard 作用域（2026-10-06 审查）：`codec()` 标注了
/// "渲染路径可安全调用"，而渲染路径要拿同一把锁 —— 一次同步写盘期间整条渲染
/// 路径会阻塞在这里。原先就是这个写法，属于本文件自己的约定被破例。
pub fn set_codec(c: crate::model::Codec) -> bool {
    {
        let mut cell = codec_cell().lock().unwrap();
        if *cell == c {
            return false;
        }
        *cell = c;
    } // guard 在此释放 —— 下面的阻塞 I/O 不再占着渲染路径要抢的锁
    if let Ok(json) = serde_json::to_string(&c.label()) {
        let _ = write(codec_path(), json);
    }
    true
}
