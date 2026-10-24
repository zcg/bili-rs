//! CDN 加速：B站视频 mirror 域名选择（参考 PiliPlus）
//!
//! B站 play_url 返回的直链 host 可替换为各云厂商的 mirror 域名，
//! 通过测速选择最快的 CDN 可显著缓解播放卡顿。
//!
//! ## 选路是"模式"，不是"在一堆节点里勾一个"（用户产品决定）
//!
//! 本模块的对外真源是**两种模式**（[`Mode`]）：
//!
//! * [`Mode::Auto`]「自适应（推荐）」——用户**什么都不选**，交给
//!   [`crate::prefs::net_adaptive`] 的测量/评分/防抖机制挑当前最快、延迟最低的
//!   线路。自适应**不参与手动测速、不出现在排序列表里**：它不是一条线路，
//!   而是一个模式开关（用户原话："『自适应』选项不参与测速，因为它是不确定的"）。
//! * [`Mode::Manual`]「手动指定」——用户在列表里自己勾线路（最多 [`MAX_CDN`] 条，
//!   勾多条 = 允许软件在这几条里挑最快的一条，**不是**锁定某一条）。
//!
//! 两个真源分开存：**模式**在 `cdn_route_mode.json`，**手动名单**仍在 `cdn.json`。
//! 这样"切到自适应"不会销毁用户的手动选择（切回来立刻恢复），而 `default` 这类
//! 具体选路名也不会再被误当成"自动"。
//!
//! ## 本模块的职责边界（清理历史双源后的现状）
//!
//! 只负责 **CDN 选路**：`CDN_LIST` / `find` / `current*` / `select*` / [`mode`]。
//!
//! **背景材质不再属于这里**：旧版的 `backdrop_name()` / `select_backdrop()`
//! 读写 `backdrop.json`，而 `prefs/appearance.rs`（`appearance.json`）才是
//! 窗口外观的唯一真源——两条写入路径并存 = 设置页写一处、渲染读另一处，
//! 是典型的双源 bug 温床。已确认 `backdrop_name()` 无任何调用方（只命中
//! `app.rs` 的一条历史注释），随本次清理一并删除；`backdrop.json` 文件本身
//! 仍由 `prefs::appearance` 一次性迁移读取，不受影响。
//!
//! **解码模式（`decode.json`）已删除**：`decode_mode()` / `select_decode()`
//! 在当前代码树里没有任何调用者；播放侧的解码偏好在 `playback::…` 里写死
//! `VideoDecodePreference::default()`（硬解，失败由 Erika 内建回退），与
//! `decode.json` 完全脱钩。既无读者也无写者的持久化路径，实际效果只剩"可能在
//! 磁盘上留一个无人看的文件"，因此整段（含 `decode_path` / `DECODE_MODE` /
//! `decode_inner`）随本次死代码清理一并删除。若将来要恢复"用户可选解码偏好"，
//! 真源应当直接建在 `prefs/` 下，**不要**再回到这里。

use std::sync::OnceLock;
use crate::api::cdn_nodes::is_valid_node_host;
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use crate::playback::invalidate_candidates;
use crate::prefs::net_adaptive::ranked_names_now;
use std::fs::create_dir_all;
use std::fs::read_to_string;
use std::fs::remove_file;
use std::fs::write;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Mutex;
use url::Url;

/// 可选 CDN（name 持久化标识）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cdn {
    pub name: &'static str,
    pub desc: &'static str,
    pub host: &'static str,
}

/// **自定义节点**的持久化标识。
///
/// 它不是一个 [`Cdn`] 条目（`CDN_LIST` 是 `&'static` 常量表，装不进运行期
/// 字符串），而是与 `default`/`backup` 并列的第三种"选路模式"：host 来自
/// 用户在设置里手填或从 [`crate::api::cdn_nodes`] 的区域节点表里挑的那个
/// 域名。所有取 host 的路径都必须经过 [`resolve_host`]，否则自定义节点会被
/// 静默忽略（设置页显示已选中、实际仍走官方直链）。
pub const CUSTOM_NAME: &str = "custom";

/// **自适应模式**的历史标记。
///
/// 它是"模式"而不是线路：[`Mode`] 的真源是 `cdn_route_mode.json`，本常量只在
/// 一处用得上——**读老配置**（`cdn.json` 里若写着 `auto`，说明那是"自适应"
/// 模式被当成列表项存下来的旧格式，[`legacy_mode_from`] 会把它认出来）。
/// [`select_multi`] **不再写它**（模式与名单分开存，见模块头）。
pub const AUTO_NAME: &str = "auto";

/// 区域节点表节点的名称前缀：`node:cn-sh-ct-01-01.bilivideo.com`。
///
/// 用前缀而不是再加一份"当前节点 host"的存储：名称本身就是 host，落盘只需
/// 一个字符串，`current_names()` / [`MAX_CDN`] 多源候选链 / 设置页选中态
/// 全部原样复用，不产生第二份真源。
const NODE_PREFIX: &str = "node:";

/// 名称是否为区域节点（是则返回其 host；host 非法时返回 `None`）。
pub fn node_host_of(name: &str) -> Option<&str> {
    let host = name.strip_prefix(NODE_PREFIX)?;
    (!host.is_empty() && is_valid_node_host(host)).then_some(host)
}

/// 构造区域节点名称（调用方保证 host 已通过 [`crate::api::cdn_nodes::is_valid_node_host`]）。
///
/// 待接线：设置页"从节点列表选择"入口应调本函数后写入 [`select_multi`]
/// （接线点见 `docs/research/pilinara-absorption-plan.md` §5.1）。
#[allow(dead_code)]
pub fn node_name(host: &str) -> String {
    format!("{NODE_PREFIX}{host}")
}

/// 归一化用户输入的自定义 CDN 地址 → 纯 host。
///
/// 语义照搬 PiliNara `video_utils.dart:44-64` 的 `normalizeCustomCDNHost`：
/// - 完整 URL（带 scheme）→ 只取 host 部分；
/// - 纯 host → 不得含路径 `/`、查询 `?`、锚点 `#`、空格；
/// - 空白 / 取不到 host → `None`（调用方据此提示"请输入有效的 host 或完整 URL"）。
///
/// **刻意不做后缀白名单校验**：区域节点表来自远程不受信数据，必须窄口径
/// （见 `cdn_nodes::ALLOWED_SUFFIXES`）；而这里是用户亲手输入并主动选中的
/// 地址，属于用户自己的决定，限制它只会让"我有别的可用镜像"这类真实需求
/// 无法表达。两者信任模型不同，不能共用一条校验。
pub fn normalize_custom_host(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 带 scheme 的完整 URL：交给 url crate 解析，拿 host
    if let Some((scheme, _)) = trimmed.split_once("://") {
        if scheme.is_empty() {
            return None;
        }
        let parsed = Url::parse(trimmed).ok()?;
        let host = parsed.host_str()?;
        return (!host.is_empty()).then(|| host.to_ascii_lowercase());
    }
    // 无 scheme 且带路径/查询/锚点/空格 → 不是 host
    if trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.chars().any(char::is_whitespace)
    {
        return None;
    }
    // 形态校验：与节点表同一套字符集规则，避免把 `::1` / `a=1` 之类的串存下来
    let lower = trimmed.to_ascii_lowercase();
    (lower.contains('.')
        && lower
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-'))
    .then_some(lower)
}

pub const CDN_LIST: &[Cdn] = &[
    Cdn { name: "default", desc: "默认（B站自动分配）", host: "" },
    Cdn { name: "backup", desc: "备用 URL", host: "" },
    Cdn { name: "ali", desc: "ali（阿里云）", host: "upos-sz-mirrorali.bilivideo.com" },
    Cdn { name: "alib", desc: "alib（阿里云）", host: "upos-sz-mirroralib.bilivideo.com" },
    Cdn { name: "alio1", desc: "alio1（阿里云）", host: "upos-sz-mirroralio1.bilivideo.com" },
    Cdn { name: "cos", desc: "cos（腾讯云）", host: "upos-sz-mirrorcos.bilivideo.com" },
    Cdn { name: "cosb", desc: "cosb（腾讯云 VOD）", host: "upos-sz-mirrorcosb.bilivideo.com" },
    Cdn { name: "coso1", desc: "coso1（腾讯云）", host: "upos-sz-mirrorcoso1.bilivideo.com" },
    Cdn { name: "hw", desc: "hw（华为云融合CDN）", host: "upos-sz-mirrorhw.bilivideo.com" },
    Cdn { name: "hwb", desc: "hwb（华为云融合CDN）", host: "upos-sz-mirrorhwb.bilivideo.com" },
    Cdn { name: "hwo1", desc: "hwo1（华为云融合CDN）", host: "upos-sz-mirrorhwo1.bilivideo.com" },
    Cdn { name: "hw08c", desc: "08c（华为云融合CDN）", host: "upos-sz-mirror08c.bilivideo.com" },
    Cdn { name: "hw08h", desc: "08h（华为云融合CDN）", host: "upos-sz-mirror08h.bilivideo.com" },
    Cdn { name: "hw08ct", desc: "08ct（华为云融合CDN）", host: "upos-sz-mirror08ct.bilivideo.com" },
    Cdn { name: "tf_hw", desc: "tf_hw（华为云）", host: "upos-tf-all-hw.bilivideo.com" },
    Cdn { name: "tf_tx", desc: "tf_tx（腾讯云）", host: "upos-tf-all-tx.bilivideo.com" },
    Cdn { name: "akamai", desc: "akamai（Akamai海外）", host: "upos-hz-mirrorakam.akamaized.net" },
    Cdn { name: "aliov", desc: "aliov（阿里云海外）", host: "upos-sz-mirroraliov.bilivideo.com" },
    Cdn { name: "cosov", desc: "cosov（腾讯云海外）", host: "upos-sz-mirrorcosov.bilivideo.com" },
    Cdn { name: "hwov", desc: "hwov（华为云海外）", host: "upos-sz-mirrorhwov.bilivideo.com" },
];

pub fn find(name: &str) -> &'static Cdn {
    CDN_LIST
        .iter()
        .find(|c| c.name == name)
        .unwrap_or(&CDN_LIST[0])
}

/// 按名称解析**实际要替换的 host**：`None` = 不替换（`default`/`backup`）。
///
/// 这是全模块唯一应当被"取 CDN host"调用的入口——`find(name).host` 只覆盖
/// 内置枚举，会把 `custom` 与 `node:<host>` 两种选路静默降级成 `default`
/// （`find` 对未知名称返回 `CDN_LIST[0]`，其 host 为空 = 不替换）。
pub fn resolve_host(name: &str) -> Option<String> {
    match name {
        CUSTOM_NAME => custom_host(),
        // `auto` 是**模式**不是线路：`current_names()` 永远不会返回它。这里做一层
        // 防御——真有人直接拿 "auto" 取 host 时，给出"当前自适应选中的那条"的
        // host，而不是静默回落到"不替换 host"（那会让自适应看起来没生效）。
        AUTO_NAME => ranked_names_now()
            .into_iter()
            .find(|n| n != AUTO_NAME)
            .and_then(|n| resolve_host(&n)),
        _ => {
            if let Some(host) = node_host_of(name) {
                return Some(host.to_string());
            }
            let cdn = find(name);
            (!cdn.host.is_empty()).then(|| cdn.host.to_string())
        }
    }
}

/// 当前生效的 host（[`current_names`] 的首选，多源候选链取第一个）。
pub fn current_host() -> Option<String> {
    resolve_host(&current_name())
}

/// 把"本次拉流实际采用的选路名"解析成 host（`override_name` 优先）。
///
/// 名称优先的原因：播放侧会先算出一个**本次生效的名称**（可能被镜像熔断或
/// 自动降级覆盖，见 `window/player.rs` 的 `cdn_override`），显示、失败计分、
/// 候选重建都用同一个名称，只有取 host 这一处需要解析——若这里又去读全局
/// 当前值，降级/覆盖就会被全局设置覆盖掉。
///
/// 待接线：播放侧现用 `resolve_host` + 自行取名称的组合；改用本函数可把
/// "名称优先"这条规则收敛到一处（接线点见
/// `docs/research/pilinara-absorption-plan.md` §5.2）。
#[allow(dead_code)]
pub fn resolve_name(override_name: Option<&str>) -> Option<String> {
    match override_name {
        Some(name) => resolve_host(name),
        None => current_host(),
    }
}

/// 当前选路模式是否"非官方直链"（切过 CDN 就算）——降级提示与源策略判断用。
/// `custom` / `node:` 同为非默认，语义上都必须计入。
///
/// 待接线：`window/player.rs` 现用 `current_name() != "default"` 表达同一语义
/// （行为一致），接线时可换成本函数让判据有一处定义。
#[allow(dead_code)]
pub fn is_non_default() -> bool {
    current_name() != "default"
}

// ---- 选路模式（自适应 / 手动）----

/// 选路模式（见模块头）。**默认自适应**：新用户开箱即用，不需要认识任何代号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 自适应（推荐）：由 [`crate::prefs::net_adaptive`] 按实测吞吐 + 延迟自动挑。
    Auto,
    /// 手动指定：只走用户勾选的线路（勾多条 = 允许在其中挑最快的一条）。
    Manual,
}

impl Mode {
    fn token(self) -> &'static str {
        match self {
            Self::Auto => AUTO_NAME,
            Self::Manual => "manual",
        }
    }

    fn from_token(s: &str) -> Option<Self> {
        match s {
            AUTO_NAME => Some(Self::Auto),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    /// 设置页下拉/单选标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自适应（推荐）",
            Self::Manual => "手动指定",
        }
    }

    /// 另一个模式（诊断浮层那颗切换按钮的目标）。
    pub fn toggled(self) -> Self {
        match self {
            Self::Auto => Self::Manual,
            Self::Manual => Self::Auto,
        }
    }

    /// 诊断浮层切换按钮的文案：**当前是 A 时按钮给"切到 B"**。
    ///
    /// 与 [`Mode::label`] / [`Mode::explain`] 同一份词汇：面板与设置页说的是
    /// 同一件事、同一套词，用户在两处看到的是同一个模式名。
    pub fn switch_action_label(self) -> &'static str {
        match self {
            Self::Auto => "切到手动指定",
            Self::Manual => "回到自适应（推荐）",
        }
    }

    /// 两种模式的一句话说明（设置页与诊断面板共用同一份文案）。
    pub fn explain(self) -> &'static str {
        match self {
            Self::Auto => {
                "软件自己挑当前最快、延迟最低的线路（后台持续实测，会自动换）。你不需要懂这些。"
            }
            Self::Manual => {
                "只用你勾选的线路；勾多条表示「允许软件在这几条里挑最快的一条」，不是锁定某一条。"
            }
        }
    }
}

/// 模式文件（`cdn_route_mode.json`，内容就是 `"auto"` / `"manual"`）。
///
/// 与 `cdn.json` 分开存的原因：**模式与名单是两个真源**。混在一起就会出现
/// "用户切到自适应 → 名单被改写 → 切回手动时选择没了"，而"名单里的一条叫
/// auto 的伪线路"又会让 `resolve_host` 这类取 host 的地方拿到一个不是 host
/// 的名字。分开之后：切模式只动模式文件，手动名单原样留着。
fn mode_path() -> PathBuf {
    data_dir().join("cdn_route_mode.json")
}

static MODE: OnceLock<Mutex<Option<Mode>>> = OnceLock::new();

/// 老配置 → 选路模式（**纯函数**，可单测；`None` = cdn.json 不存在）。
///
/// 迁移规则（用户产品决定：默认自适应，但**尊重用户已经做过的手动选择**）：
///
/// | cdn.json 内容 | 模式 | 理由 |
/// |---|---|---|
/// | 文件不存在 | 自适应 | 新用户：默认就用自适应 |
/// | 含 `auto` | 自适应 | 旧格式把模式存成了名单项，认出来即可 |
/// | 空 / 全是 `auto` | 自适应 | 没有任何线路选择 = 没表达过偏好 |
/// | 恰好 `["default"]` | 自适应 | 旧版把它呈现为"自动选择（B站调度，推荐）"：用户意图就是"我不挑，交给软件/官方"，与自适应同义；且 `default` 不是某一条**具体线路** |
/// | 其它（ali/hw/backup/node:…/custom） | 手动 | 这是用户亲手指定的线路，**保持不动** |
pub fn legacy_mode_from(legacy: Option<&[String]>) -> Mode {
    let Some(list) = legacy else {
        return Mode::Auto;
    };
    if list.iter().any(|n| n == AUTO_NAME) {
        return Mode::Auto;
    }
    let concrete: Vec<&String> = list.iter().filter(|n| n.as_str() != AUTO_NAME).collect();
    if concrete.is_empty() || (concrete.len() == 1 && concrete[0] == "default") {
        Mode::Auto
    } else {
        Mode::Manual
    }
}

/// 读 cdn.json 的**原始**名单（不校验、不补默认值；迁移判据要用原样内容）。
fn read_legacy_names() -> Option<Vec<String>> {
    let raw = read_to_string(config_path()).ok()?;
    let raw = raw.trim().to_string();
    if raw.is_empty() {
        return None;
    }
    serde_json::from_str::<Vec<String>>(&raw).ok()
}

/// 载入模式：优先读模式文件；没有则按 [`legacy_mode_from`] 迁移**并落盘**
/// （一次性——否则"用户后来只勾了 `default`"会被反复改写成自适应）。
fn load_mode() -> Option<Mode> {
    if let Ok(raw) = read_to_string(mode_path()) {
        let token: String = serde_json::from_str(raw.trim()).unwrap_or_default();
        if let Some(m) = Mode::from_token(token.trim()) {
            return Some(m);
        }
    }
    let legacy = read_legacy_names();
    let migrated = legacy_mode_from(legacy.as_deref());
    save_mode(migrated);
    diag(format!(
        "[cdn] 选路模式：{}（{}）",
        migrated.label(),
        if legacy.is_none() {
            "新用户默认"
        } else {
            "由既有配置迁移"
        }
    ));
    Some(migrated)
}

fn mode_inner() -> &'static Mutex<Option<Mode>> {
    MODE.get_or_init(|| Mutex::new(load_mode()))
}

/// 当前选路模式（**默认自适应**：模式文件缺失且无老配置时就是它）。
pub fn mode() -> Mode {
    mode_inner()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .unwrap_or(Mode::Auto)
}

/// 是否处于自适应模式（UI/播放侧读这一个入口）。
pub fn is_auto() -> bool {
    mode() == Mode::Auto
}

/// 切换选路模式（并落盘）。写盘失败只记诊断：本次已生效。
pub fn set_mode(m: Mode) {
    *mode_inner().lock().unwrap_or_else(|p| p.into_inner()) = Some(m);
    save_mode(m);
    // 切到手动但手头一条具体线路都没有（名单里只剩 `auto` 或为空）→ 落一条
    // `default`，否则"手动模式"会落到"名单里只有一个不是线路的名字"这种半态。
    if m == Mode::Manual && !load_names().iter().any(|n| n != AUTO_NAME) {
        write_enum_file(&["default".to_string()]);
    }
    // **模式变了 = 候选链的来源变了**（自适应走实测排名、手动走用户名单）：
    // 作废 `playback` 的候选缓存，否则下一次开播会沿用"上一个模式"排出来的顺序，
    // 用户会以为"切了模式没生效"。
    invalidate_candidates();
    diag(format!("[cdn] 选路模式切换为 {}", m.label()));
}

fn save_mode(m: Mode) {
    let path = mode_path();
    if let Some(parent) = path.parent()
        && let Err(err) = create_dir_all(parent)
    {
        diag(format!(
            "[cdn] 创建目录 {} 失败（模式只在内存生效）：{err}",
            parent.display()
        ));
        return;
    }
    let json = serde_json::to_string(m.token()).unwrap_or_else(|_| format!("\"{}\"", m.token()));
    if let Err(err) = write(&path, json) {
        diag(format!(
            "[cdn] 写入 {} 失败（模式只在内存生效，重启会回到旧值）：{err}",
            path.display()
        ));
    }
}

// ---- 持久化（用户数据目录 JSON）----

/// 内置枚举的选择（`cdn.json`，格式 `["default","ali","cos"]`）。
fn config_path() -> PathBuf {
    data_dir().join("cdn.json")
}

/// 自定义节点 host（`cdn_custom.json`，格式 `"cn-sh-ct-01-01.bilivideo.com"`）。
///
/// 与 `cdn.json` 分开存的原因：自定义节点是**排他性**选择（它生效时枚举语义
/// 被完全旁路，见 PiliNara `video_utils.dart:77-92` 的 `customHost != null`
/// 分支）。若混在一个数组里，"用户之前选过 ali 且现在有自定义"就会产生两种
/// 互斥的读法——文件里有两份真源，谁在生效取决于读的人怎么解释。分成两个
/// 文件后，[`current_names`] 的优先级是**确定的**：自定义 > 枚举。
fn custom_path() -> PathBuf {
    data_dir().join("cdn_custom.json")
}

static CURRENT: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
/// 自定义 host 的内存缓存：`None` = 未设置（或已清除）。
static CUSTOM: OnceLock<Mutex<Option<String>>> = OnceLock::new();

/// 最多同时启用的 CDN 源数量（多源无缝换 host：一家死，自动切下一个）。
pub const MAX_CDN: usize = 3;

/// 从磁盘读自定义 host（**读时即校验**：文件可能被手改，非法值当作未设置，
/// 否则一个 `"   "` 就会被当成有效 host 一路带进替换逻辑）。
fn load_custom() -> Option<String> {
    let raw = read_to_string(custom_path()).ok()?;
    let val: String = serde_json::from_str(raw.trim()).ok()?;
    normalize_custom_host(&val)
}

fn custom_inner() -> &'static Mutex<Option<String>> {
    CUSTOM.get_or_init(|| Mutex::new(load_custom()))
}

/// 当前生效的自定义节点 host（未设置返回 `None`）。
pub fn custom_host() -> Option<String> {
    custom_inner()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// 用户挑的区域节点 host（**独立的第 4 个候选槽**）。
static NODE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn node_path() -> std::path::PathBuf {
    crate::core::storage::data_dir().join("cdn_node.json")
}

fn load_node() -> Option<String> {
    let raw = read_to_string(node_path()).ok()?;
    let val: String = serde_json::from_str(raw.trim()).ok()?;
    // 读时即校验（文件可能被手改）：非法 host 当作未设置。
    node_host_of(&node_name(val.trim())).map(str::to_string)
}

fn node_inner() -> &'static Mutex<Option<String>> {
    NODE.get_or_init(|| Mutex::new(load_node()))
}

/// 当前选中的区域节点 host（未选 → `None`）。
///
/// 它是**独立的第 4 个候选槽**，与枚举名单（[`MAX_CDN`] 条）互不挤占：
/// [`current_names`] 会把 `node:<host>` 追加到名单末尾，于是**无论当前是自适应
/// 还是手动模式**，这个节点都参与候选链竞优（用户原话："下面选择之后自动加入
/// 到上面，一起用、一起优化；上面选自适应或手动都无所谓"）。
pub fn selected_node_host() -> Option<String> {
    node_inner()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// 选中 / 清除区域节点。**不改变选路模式**（2026-10-16 重构）。
///
/// 旧实现把节点塞进枚举名单再调 [`select_multi`]，两个后果都直接伤到用户：
/// 1. `select_multi` 里有 `.take(MAX_CDN)` 截断，而节点排在最后 → **被静默丢掉**，
///    现象正是"选了显示不出来、也选不上"；
/// 2. `select_multi` 会顺带把模式切成「手动」→ 用户觉得"没要求联动却被联动"。
pub fn select_node(host: Option<&str>) {
    let normalized = host.and_then(|h| node_host_of(&node_name(h.trim())).map(str::to_string));
    *node_inner().lock().unwrap_or_else(|p| p.into_inner()) = normalized.clone();
    if let Ok(json) = serde_json::to_string(&normalized.unwrap_or_default()) {
        let _ = std::fs::write(node_path(), json);
    }
    // 名单变了 = 候选链要重排（同 [`write_enum_file`] 的理由：不作废就会
    // "改了线路但下次开播还是老顺序"）。
    invalidate_candidates();
}

fn load_names() -> Vec<String> {
    if let Some(s) = read_to_string(config_path()).ok() {
        let s = s.trim();
        if !s.is_empty() {
            // 新格式：JSON 数组 ["default","ali","cos"]
            if let Ok(arr) = serde_json::from_str::<Vec<String>>(s) {
                let valid: Vec<String> = arr
                    .into_iter()
                    .filter(|n| is_selectable(n))
                    // 文件可能被手改 / 由旧版本写入超过上限的条目：读取侧同样钳制，
                    // 否则 `current_names()` 会把超出部分一路带进候选链（渲染/测速
                    // 都按 MAX_CDN 假设规模）。
                    .take(MAX_CDN)
                    .collect();
                if !valid.is_empty() {
                    return valid;
                }
            }
            // 旧格式：单行字符串（兼容升级前的 cdn.json）
            if find(s).name == s {
                return vec![s.to_string()];
            }
        }
    }
    vec!["default".to_string()]
}

/// 名称是否可选：内置枚举名 / [`CUSTOM_NAME`] / 合法的 `node:<host>`。
///
/// **不能只判内置枚举**：那样自定义节点与区域节点的选择会被读盘/写入两条
/// 路径分别丢一次，表现为"设置页点了没反应、重启也没了"。
///
/// **[`AUTO_NAME`] 故意不在这里**：自适应是**模式**（[`Mode`]），不是一条线路。
/// 让它通过这道过滤就会以两种身份同时存在（名单项 + 模式），取 host 的地方
/// 会拿到一个不是 host 的名字。老配置里的 `auto` 由 [`legacy_mode_from`] 认出来，
/// [`load_names`] 会把它丢掉。
fn is_selectable(name: &str) -> bool {
    if name == CUSTOM_NAME {
        return true;
    }
    if node_host_of(name).is_some() {
        return true;
    }
    CDN_LIST.iter().any(|c| c.name == name)
}

fn current_inner() -> &'static Mutex<Vec<String>> {
    CURRENT.get_or_init(|| {
        // 自定义节点优先：它一旦存在就完全旁路枚举选择（PiliNara 同款语义）。
        // 只给 `[CUSTOM_NAME]` 一项——此时枚举的旧值仍留在 cdn.json 里，用户
        // 清掉自定义后立刻回到原选择，不需要重新挑一次。
        //
        // 注意：这条优先级**只在手动模式下生效**（见 [`current_names`]）。自适应
        // 模式下自定义 host 仍然被保存着、但不参与选路——用户开了自适应就是
        // "交给软件挑"，一个早就填过的 host 不该偷偷夺回控制权。
        if custom_host().is_some() {
            Mutex::new(vec![CUSTOM_NAME.to_string()])
        } else {
            Mutex::new(load_names())
        }
    })
}

/// 当前实际生效的 CDN 名列表（最多 `MAX_CDN` 个，按优先级快→慢排序）。
///
/// * **自适应模式**（默认）：返回 [`crate::prefs::net_adaptive`] 算出的候选名单
///   ——自适应当前选中的那条排第一，其后按实测评分，官方直链保底。这是"自动"
///   落到内核候选链的那一步：`playback::build_cdn_candidates(base, names)` 与
///   `video::fetch_play_stream` 都读它，因此**选路只有这一处真源**。
/// * **手动模式**：就是 [`manual_names`]（自定义节点仍是排他选择）。
///
/// 自适应还没测出任何数据时，`ranked_names_now()` 会退回 `["default"]`：不确定
/// 的时候走 B 站官方直链，绝不随机挑一条。
pub fn current_names() -> Vec<String> {
    let mut names = if is_auto() {
        ranked_names_now()
    } else {
        manual_names()
    };
    // 区域节点 = **独立的第 4 个槽**（见 [`selected_node_host`]）：不论自适应还是
    // 手动模式，它都参与候选链竞优。放末尾不影响优先级——候选链自己会实测排序。
    if let Some(host) = selected_node_host() {
        let name = node_name(&host);
        if !names.iter().any(|n| n == &name) {
            names.push(name);
        }
    }
    names.truncate(MAX_CDN + 1);
    names
}

/// **用户手动指定的线路名单**（原始持久化值；自适应模式下它是"上次的手动选择"）。
///
/// 与 [`current_names`] 的分工：它是"用户选了什么"，`current_names` 是"本次
/// 实际走什么"。设置页的勾选态、自适应候选池的种子、诊断面板的"手动线路"
/// 都用它——切到自适应之后，用户的选择仍然看得见、也还在磁盘上，切回手动
/// 立刻恢复。
pub fn manual_names() -> Vec<String> {
    current_inner()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// 当前首选 CDN 名（兼容旧调用方：降级/单源回退用）。
pub fn current_name() -> String {
    current_names()
        .into_iter()
        .next()
        .unwrap_or_else(|| "default".to_string())
}

/// 当前首选 CDN（**内置枚举条目**）。
///
/// ⚠️ 取 host 请用 [`current_host`] / [`resolve_host`]：本函数对 `custom` 与
/// `node:<host>` 一并返回 `CDN_LIST[0]`（`default`，host 为空），它表达的
/// 只是"这一项不属于内置枚举"，**不是**"不替换 host"。误用它做取 host 的
/// 判断就会让自定义节点静默失效。
///
/// 待接线：`settings.rs` 的选中态渲染与 `video.rs` 的镜像熔断读 CDN 元信息
/// 时用得上（接线点见 `docs/research/pilinara-absorption-plan.md` §5.1）。
#[allow(dead_code)]
pub fn current() -> &'static Cdn {
    find(&current_name())
}

// ---- 模式切换：两处入口（设置页 / 诊断浮层）共用的唯一映射与判定 ----

/// 模式 → `select_multi` 的入参（**唯一映射**：设置页下拉与诊断浮层按钮都用它，
/// 不许各自写一份 `match`）。
///
/// * `Auto` → `["auto"]`：`select_multi` 认这个标记为"只切模式、**不动**手动名单"；
/// * `Manual` → 当前的手动名单：切回手动时**原样保留用户上次的选择**
///   （名单为空时 `select_multi` 会落成 `["default"]`）。
pub fn mode_selection_input(m: Mode) -> Vec<String> {
    match m {
        Mode::Auto => vec![AUTO_NAME.to_string()],
        Mode::Manual => manual_names(),
    }
}

/// `select_multi` 入参 → 目标模式（**纯函数**，模式判定的唯一定义处）。
///
/// 名单里出现 [`AUTO_NAME`] 即自适应（那是模式标记，不是线路）；否则手动。
pub fn mode_for_selection(names: &[String]) -> Mode {
    if names.iter().any(|n| n == AUTO_NAME) {
        Mode::Auto
    } else {
        Mode::Manual
    }
}

/// 切换选路模式的**唯一动作入口**（诊断浮层按钮调它；设置页经 `on_multi_select`
/// → [`select_multi`]；两者最终都走同一份映射 + 同一份判定 + 同一个真源）。
///
/// 只改模式与（手动模式下的）名单，**不做任何网络动作**：探测由
/// `prefs::net_adaptive` 按既有的触发式规则自行决定——切换本身不额外探测一次。
pub fn switch_mode(m: Mode) {
    select_multi(&mode_selection_input(m));
}

/// 选择多个 CDN（最多 `MAX_CDN` 个）并持久化。空列表 → 退化为 ["default"]。
///
/// **两个入口（设置页模式下拉 / 诊断浮层按钮）都走本函数**：入参由
/// [`mode_selection_input`] 生成，模式判定由 [`mode_for_selection`] 做——
/// 面板里**不另存一份状态**，所以两处读到的永远是同一个真源
/// （`cdn_route_mode.json` + `cdn.json`）。
///
/// **自定义节点是排他选择**：本函数一旦选中非 `custom` 的名称（`default` 也算），
/// 就顺手清掉自定义节点——与 PiliNara 的单选语义一致
/// （`cdn_select_dialog.dart:45-59`：选内置项必 `delete(customCDNUrl)`）。
/// 多选混合（`["ali","node:…"]`）是 bili-rs 特有的增强，照常保留。
///
/// 写盘失败**不再静默**（`let _ =` 会让"UI 显示已保存、重启回旧值"无从排查），
/// 序列化失败**不写文件**（旧写法 `unwrap_or_default()` 会把失败变成"成功写入
/// 一个 0 字节文件"，下次启动反序列化失败即静默丢弃用户的选择）。
pub fn select_multi(names: &[String]) {
    let list: Vec<String> = names.to_vec();
    // **自适应是模式而不是线路**：名单里出现 `auto` 就只切模式，**不动手动名单**
    // ——这样"切到自适应 → 再切回手动"时，用户上次挑的线路原样还在。
    // 模式判定走 [`mode_for_selection`]（设置页下拉与诊断浮层按钮喂进来的
    // 入参都由 [`mode_selection_input`] 生成，两处入口共用同一份映射与同一份
    // 判定——见那两个函数的注释）。
    match mode_for_selection(&list) {
        Mode::Auto => {
            set_mode(Mode::Auto);
            return;
        }
        Mode::Manual => set_mode(Mode::Manual),
    }
    // 只勾了「自定义节点」这一项：清掉枚举文件，让下次启动由 `current_inner`
    // 的"自定义优先"分支重建 `[custom]`（而不是留下上一次的枚举值）。
    if list.len() == 1 && list[0] == CUSTOM_NAME {
        write_enum_file(&["default".to_string()]);
        return;
    }
    // 选了任何非自定义项 → 自定义节点失效（它的 host 会被 `current_inner`
    // 的优先级覆盖，但不清盘就会在用户下次勾它时"复活"成旧 host）
    if custom_host().is_some() {
        clear_custom();
    }
    // 名单里若混进区域节点 → 转到**独立槽**（[`select_node`]），枚举名单只留非
    // 节点项。这样"节点参与候选池"的语义不变，而它不再挤占 `MAX_CDN` 名额、
    // 也不会被下面的 `.take` 截断丢掉（旧实现正是这么丢掉用户选的节点的）。
    let mut migrated_node = false;
    for name in &list {
        if let Some(host) = node_host_of(name) {
            select_node(Some(host));
            migrated_node = true;
        }
    }
    let mut valid: Vec<String> = list
        .iter()
        .filter(|n| node_host_of(n).is_none())
        .filter(|n| is_selectable(n))
        .take(MAX_CDN)
        .cloned()
        .collect();
    if valid.is_empty() {
        // 名单里**只有**区域节点（旧写法的残留）：枚举名单保持原样，别把它
        // 清成 `default`——用户并没有要求改枚举选择。
        if migrated_node {
            return;
        }
        valid.push("default".to_string());
    }
    write_enum_file(&valid);
}

/// 把枚举选择写盘（并立即更新内存）。空列表 → ["default"]。
fn write_enum_file(names: &[String]) {
    // **名单写入 = 候选链要重排**：作废 `playback` 的候选缓存（它按 base 存的是
    // 上一份名单排出来的顺序）。不作废的话，用户会看到"改了线路但下次开播还是
    // 老顺序"，直到 60s TTL 过期——那就是明显的"设置没生效"。
    // 放在函数入口（而不是"内存更新之后"）：序列化失败也会更新内存并提前返回，
    // 那种边角下同样需要作废。
    invalidate_candidates();
    let valid: Vec<String> = if names.is_empty() {
        vec!["default".to_string()]
    } else {
        names.to_vec()
    };

    // 序列化在更新内存之前：失败时磁盘保持旧文件（不产生空文件）。
    let json = match serde_json::to_string(&valid) {
        Ok(json) => json,
        Err(err) => {
            diag(format!("[cdn] 选择结果序列化失败，未写盘：{err}"));
            *current_inner().lock().unwrap_or_else(|p| p.into_inner()) = valid;
            return;
        }
    };
    // 内存先行（本次选择立即生效，与磁盘成败解耦）。
    *current_inner().lock().unwrap_or_else(|p| p.into_inner()) = valid;

    let path = config_path();
    if let Some(parent) = path.parent()
        && let Err(err) = create_dir_all(parent)
    {
        diag(format!("[cdn] 创建目录 {} 失败：{err}", parent.display()));
        return;
    }
    if let Err(err) = write(&path, json) {
        diag(format!(
            "[cdn] 写入 {} 失败（本次选择只在内存生效，重启会回到旧值）：{err}",
            path.display()
        ));
    }
}

// ---- 自定义节点持久化 ----

/// 设置自定义节点 host 并立即生效。host 会先归一化+校验，非法返回 `Err(中文原因)`。
///
/// 生效语义 = **完全旁路枚举选择**（`current_names()` 只返回 `[custom]`）：
/// 这正是 PiliNara `video_utils.dart:85-92` 的做法（`customHost != null` 时
/// 直接短路掉 `defaultCDNService` 判断）。枚举的旧值留在 `cdn.json` 里不动，
/// 用户 [`clear_custom`] 后自动回到原选择。
///
/// 待接线：设置页"手动输入节点 host"入口（接线点见
/// `docs/research/pilinara-absorption-plan.md` §5.1）。
#[allow(dead_code)]
pub fn select_custom(value: &str) -> Result<String, String> {
    let host = normalize_custom_host(value)
        .ok_or_else(|| "请输入有效的 host 或完整 URL".to_string())?;

    // 手填节点 = 用户点名要用的线路 → 自动切到手动模式（否则"填了却没生效"：
    // 自适应模式下这份 host 只是被保存，不参与选路）。
    set_mode(Mode::Manual);
    *custom_inner().lock().unwrap_or_else(|p| p.into_inner()) = Some(host.clone());
    *current_inner().lock().unwrap_or_else(|p| p.into_inner()) = vec![CUSTOM_NAME.to_string()];

    // 写盘失败只记诊断：本次已生效，与 `select_multi` 同一策略
    match serde_json::to_string(&host) {
        Ok(json) => {
            let path = custom_path();
            if let Some(parent) = path.parent()
                && let Err(err) = create_dir_all(parent)
            {
                diag(format!(
                    "[cdn] 创建目录 {} 失败：{err}",
                    parent.display()
                ));
            } else if let Err(err) = write(&path, json) {
                diag(format!(
                    "[cdn] 写入 {} 失败（自定义节点只在内存生效，重启会丢失）：{err}",
                    path.display()
                ));
            }
        }
        Err(err) => diag(format!("[cdn] 自定义节点序列化失败：{err}")),
    }
    diag(format!("[cdn] 已设置自定义节点：{host}"));
    Ok(host)
}

/// 清除自定义节点并回到枚举选择（`cdn.json` 里的旧值即刻恢复）。
pub fn clear_custom() {
    *custom_inner().lock().unwrap_or_else(|p| p.into_inner()) = None;
    // 删文件（不存在不算错）
    if let Err(err) = remove_file(custom_path())
        && err.kind() != ErrorKind::NotFound
    {
        diag(format!("[cdn] 删除自定义节点文件失败：{err}"));
    }
    // 回到枚举选择：重新从磁盘读（而不是复用当前内存值——当前内存值此刻
    // 仍是 `[custom]`，直接复用会把自定义节点又装回来）
    *current_inner().lock().unwrap_or_else(|p| p.into_inner()) = load_names();
    // **名单变了 = 候选链要重排**，与 `set_mode` / `write_enum_file` 同一条理由。
    // 这次改动给那两条路径都补了作废，漏了这条 —— 而它是**活路径**
    // （设置页的"清除自定义节点"）。不补的后果被放大是因为 `playback` 的松回退
    // **只比候选 `base`、不比名单**（见 `playback/mod.rs` 的回退比较），所以旧
    // 顺序会一直命中到 60s 的 `CANDIDATE_CACHE_TTL` 过期为止：用户清完自定义
    // 节点，接下来一分钟多点几次播放都还在按已删掉的线路顺序试。
    invalidate_candidates();
    diag(format!(
        "[cdn] 已清除自定义节点，回到 {}",
        current_name()
    ));
}

// ---- 背景材质持久化：**已删除** ----
//
// 这里原有 `backdrop_name()` / `select_backdrop()` / `backdrop_path()` /
// `backdrop_inner()` 四个函数（读写 `backdrop.json`）。删除的原因：
//
// 1. **无调用方**：`backdrop_name()` 全仓只命中 `app.rs` 的一条历史注释
//    （"旧 hooks：cx.use_state(backdrop_from_name(...))"），`select_backdrop()`
//    一次都没被调用过——设置页早已改走 `prefs::appearance`。
// 2. **双源风险**：材质选择一旦有两个写入路径（本模块的 `backdrop.json`
//    与 `prefs/appearance.rs` 的 `appearance.json`），就会出现"设置页写 A、
//    渲染读 B"的不一致。窗口外观的真源只能有一个，就是
//    `prefs::appearance`（它的模块注释也是这么声明的）。
//
// `backdrop.json` 这个**文件**不受影响：`prefs::appearance::load_from_disk`
// 仍会读它一次做老用户迁移，迁完即不再参与。

// ---- 解码模式持久化：**已删除**（见模块头「解码模式」段）----
//
// 这里原有 `decode_path()` / `DECODE_MODE` / `decode_inner()` / `decode_mode()`
// / `select_decode()` 五个符号（读写 `decode.json`）。删除依据：全仓 grep 确认
// 它们**零调用方**，播放侧解码偏好走 `playback::…` 的
// `VideoDecodePreference::default()`，两处完全脱钩。

#[cfg(test)]
mod tests {
    use super::*;

    // ---- 自定义 host 归一化 ----

    #[test]
    fn normalize_custom_host_extracts_from_full_url() {
        assert_eq!(
            normalize_custom_host("https://upos-sz-mirrorali.bilivideo.com/upgcxcode/x?y=1"),
            Some("upos-sz-mirrorali.bilivideo.com".to_string())
        );
        assert_eq!(
            normalize_custom_host("http://CN-SH-CT-01-01.BILIVIDEO.COM"),
            Some("cn-sh-ct-01-01.bilivideo.com".to_string())
        );
        // 带端口的 URL 只取 host（端口由替换逻辑统一清掉）
        assert_eq!(
            normalize_custom_host("https://a-b.bilivideo.com:4483/x"),
            Some("a-b.bilivideo.com".to_string())
        );
    }

    #[test]
    fn normalize_custom_host_rejects_paths_and_junk() {
        // 无 scheme 时不得含路径/查询/锚点/空格
        assert_eq!(normalize_custom_host("a.bilivideo.com/x"), None);
        assert_eq!(normalize_custom_host("a.bilivideo.com?x=1"), None);
        assert_eq!(normalize_custom_host("a.bilivideo.com#f"), None);
        assert_eq!(normalize_custom_host("a.bilivideo.com 1"), None);
        // 空白 / 无法解析的 scheme
        assert_eq!(normalize_custom_host("   "), None);
        assert_eq!(normalize_custom_host("://"), None);
        // 形态不合：无点 / 含非法字符
        assert_eq!(normalize_custom_host("localhost"), None);
        assert_eq!(normalize_custom_host("a=1.bilivideo.com"), None);
        // 大小写与首尾空白被正常化
        assert_eq!(
            normalize_custom_host("  A.Bilivideo.COM  "),
            Some("a.bilivideo.com".to_string())
        );
    }

    // ---- 选路名称解析 ----

    #[test]
    fn node_name_round_trips_and_validates() {
        let host = "cn-sh-ct-01-01.bilivideo.com";
        let name = node_name(host);
        assert_eq!(name, "node:cn-sh-ct-01-01.bilivideo.com");
        assert_eq!(node_host_of(&name), Some(host));
        // 前缀存在但 host 非法 → None（不能把脏数据当节点）
        assert_eq!(node_host_of("node:evil.example.com"), None);
        assert_eq!(node_host_of("node:"), None);
        // 非节点名称一律 None
        assert_eq!(node_host_of("ali"), None);
        assert_eq!(node_host_of(CUSTOM_NAME), None);
    }

    #[test]
    fn resolve_host_covers_all_three_kinds() {
        // 内置枚举：有 host
        assert_eq!(
            resolve_host("ali").as_deref(),
            Some("upos-sz-mirrorali.bilivideo.com")
        );
        // default / backup：不替换
        assert_eq!(resolve_host("default"), None);
        assert_eq!(resolve_host("backup"), None);
        // 区域节点：名称里就是 host
        let name = node_name("cn-bj-cc-03-14.bilivideo.com");
        assert_eq!(
            resolve_host(&name).as_deref(),
            Some("cn-bj-cc-03-14.bilivideo.com")
        );
        // 未知名称：按 default 处理（`find` 的既有语义），不替换
        assert_eq!(resolve_host("不存在的名字"), None);
    }

    #[test]
    fn is_selectable_accepts_custom_and_nodes_only_with_valid_host() {
        assert!(is_selectable("default"));
        assert!(is_selectable("ali"));
        assert!(is_selectable(CUSTOM_NAME));
        assert!(is_selectable("node:cn-sh-ct-01-01.bilivideo.com"));
        // 脏节点名称必须被拒（否则会被写进 cdn.json，下次启动又读出来）
        assert!(!is_selectable("node:evil.example.com"));
        assert!(!is_selectable("node:"));
        assert!(!is_selectable("乱写的"));
    }

    /// **自适应不是线路**：它必须被拒绝进"可选线路"名单（否则会以两种身份
    /// 同时存在：名单项 + 模式，取 host 的地方会拿到一个不是 host 的名字）。
    #[test]
    fn auto_is_a_mode_not_a_route() {
        assert!(!is_selectable(AUTO_NAME));
        assert_eq!(Mode::from_token("auto"), Some(Mode::Auto));
        assert_eq!(Mode::from_token("manual"), Some(Mode::Manual));
        assert_eq!(Mode::from_token("阿达"), None);
        assert_eq!(Mode::Auto.label(), "自适应（推荐）");
    }

    /// **面板切换与设置页切换读到同一真源**（用户要求"两处不许各自为政"）。
    ///
    /// 证据链（这条测试钉住的是"两处入口共用同一份映射 + 同一份判定"，而真源
    /// （`cdn_route_mode.json` / `cdn.json`）由 `set_mode` / `write_enum_file`
    /// 单点写入）：
    /// * 设置页下拉：`cdn::mode_selection_input(m)` →（app.rs）→ `select_multi`
    ///   —— 见 `ui/page/settings.rs` 的 `combo_row("选路方式", …)` 闭包；
    /// * 诊断浮层按钮：`cdn::switch_mode(m)` —— 见 `window/player.rs` 的
    ///   `PlayerMsg::RouteModeChanged` 分支（`switch_mode` 就是
    ///   `select_multi(&mode_selection_input(m))`）；
    /// * 两者喂进 `select_multi` 的入参完全相同 ⇒ 落到同一个模式、同一个名单。
    #[test]
    fn panel_and_settings_share_one_mode_source() {
        for m in [Mode::Auto, Mode::Manual] {
            let input = mode_selection_input(m);
            assert_eq!(
                mode_for_selection(&input),
                m,
                "同一份映射喂进同一个判定必须回到同一个模式（{m:?}）"
            );
        }
        // 自适应的入参是模式标记（不是线路名），手动模式的入参就是当前名单
        assert_eq!(mode_selection_input(Mode::Auto), vec![AUTO_NAME.to_string()]);
        assert_eq!(mode_selection_input(Mode::Manual), manual_names());
        // 名单里混进 auto（手改配置）也仍判为自适应——判定只有一处定义
        assert_eq!(
            mode_for_selection(&[AUTO_NAME.to_string(), "ali".to_string()]),
            Mode::Auto
        );
        assert_eq!(mode_for_selection(&["ali".to_string()]), Mode::Manual);
    }

    /// 浮层那颗按钮的文案与目标模式：**两个方向都可达**（用户"懂了可以自己调、
    /// 不懂就让它自动"）。
    #[test]
    fn mode_toggle_is_reachable_both_ways() {
        assert_eq!(Mode::Auto.switch_action_label(), "切到手动指定");
        assert_eq!(Mode::Manual.switch_action_label(), "回到自适应（推荐）");
        assert_eq!(Mode::Auto.toggled(), Mode::Manual);
        assert_eq!(Mode::Manual.toggled(), Mode::Auto);
        assert_eq!(Mode::Manual.explain().is_empty(), false);
    }

    /// 老配置迁移（用户产品决定）：**默认自适应**，但用户亲手指定的线路保持不动。
    #[test]
    fn legacy_config_migration_keeps_manual_choice() {
        // 新用户（没有 cdn.json）→ 自适应
        assert_eq!(legacy_mode_from(None), Mode::Auto);
        // 空名单 / 只有旧格式的 auto 项 → 自适应
        assert_eq!(legacy_mode_from(Some(&[])), Mode::Auto);
        assert_eq!(
            legacy_mode_from(Some(&[AUTO_NAME.to_string()])),
            Mode::Auto
        );
        // 旧版把 `default` 呈现为"自动选择（B站调度，推荐）"——用户意图就是
        // "我不挑，交给软件/官方"，与自适应同义
        assert_eq!(
            legacy_mode_from(Some(&["default".to_string()])),
            Mode::Auto
        );
        // 具体线路 = 用户的明确选择 → 保持手动
        assert_eq!(
            legacy_mode_from(Some(&["ali".to_string()])),
            Mode::Manual
        );
        assert_eq!(
            legacy_mode_from(Some(&["node:cn-sh-ct-01-01.bilivideo.com".to_string()])),
            Mode::Manual
        );
        assert_eq!(
            legacy_mode_from(Some(&[CUSTOM_NAME.to_string()])),
            Mode::Manual
        );
        assert_eq!(
            legacy_mode_from(Some(&["backup".to_string()])),
            Mode::Manual
        );
        // 混合（default + 具体线路）→ 有具体线路就是手动
        assert_eq!(
            legacy_mode_from(Some(&["default".to_string(), "hw".to_string()])),
            Mode::Manual
        );
    }

    /// `find` 的兼容语义：`custom` / `node:` 会回落到 `CDN_LIST[0]`（host 为空）。
    /// 这个测试的意义是把"为什么取 host 不能用 `current()`"钉在代码里——
    /// 一旦有人把 `current().host` 当成 `resolve_host()` 用，这里会失败。
    #[test]
    fn current_is_not_a_host_resolver() {
        let entry = find(CUSTOM_NAME);
        assert_eq!(entry.name, "default");
        assert!(entry.host.is_empty());
    }
}
