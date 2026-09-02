//! CDN 加速：B站视频 mirror 域名选择（参考 PiliPlus）
//!
//! B站 play_url 返回的直链 host 可替换为各云厂商的 mirror 域名，
//! 通过测速选择最快的 CDN 可显著缓解播放卡顿。

use std::sync::OnceLock;

/// 可选 CDN（name 持久化标识）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cdn {
    pub name: &'static str,
    pub desc: &'static str,
    pub host: &'static str,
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

// ---- 持久化（用户数据目录 JSON）----

fn config_path() -> std::path::PathBuf {
    crate::storage::data_dir().join("cdn.json")
}

static CURRENT: OnceLock<std::sync::Mutex<Vec<String>>> = OnceLock::new();

/// 最多同时启用的 CDN 源数量（多源无缝换 host：一家死，自动切下一个）。
pub const MAX_CDN: usize = 3;

fn load_names() -> Vec<String> {
    if let Some(s) = std::fs::read_to_string(config_path()).ok() {
        let s = s.trim();
        if !s.is_empty() {
            // 新格式：JSON 数组 ["default","ali","cos"]
            if let Ok(arr) = serde_json::from_str::<Vec<String>>(s) {
                let valid: Vec<String> = arr
                    .into_iter()
                    .filter(|n| find(n).name == n.as_str())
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

fn current_inner() -> &'static std::sync::Mutex<Vec<String>> {
    CURRENT.get_or_init(|| std::sync::Mutex::new(load_names()))
}

/// 当前选择的 CDN 名列表（最多 `MAX_CDN` 个，按优先级快→慢排序）。
/// 多源无缝换 host 据此构建候选；空列表退化为 ["default"]。
pub fn current_names() -> Vec<String> {
    current_inner().lock().unwrap().clone()
}

/// 当前首选 CDN 名（兼容旧调用方：降级/单源回退用）。
pub fn current_name() -> String {
    current_names()
        .into_iter()
        .next()
        .unwrap_or_else(|| "default".to_string())
}

/// 当前首选 CDN
pub fn current() -> &'static Cdn {
    find(&current_name())
}

/// 选择多个 CDN（最多 `MAX_CDN` 个）并持久化。空列表 → 退化为 ["default"]。
pub fn select_multi(names: &[String]) {
    let mut valid: Vec<String> = names
        .iter()
        .filter(|n| find(n).name == n.as_str())
        .take(MAX_CDN)
        .cloned()
        .collect();
    if valid.is_empty() {
        valid.push("default".to_string());
    }
    *current_inner().lock().unwrap() = valid.clone();
    let _ = std::fs::create_dir_all(config_path().parent().unwrap());
    let _ = std::fs::write(config_path(), serde_json::to_string(&valid).unwrap_or_default());
}

/// 单选（兼容旧 UI：等价于把唯一选择作为多源列表）。
pub fn select(name: &str) {
    select_multi(&[name.to_string()]);
}

// ---- 背景材质持久化 ----

fn backdrop_path() -> std::path::PathBuf {
    crate::storage::data_dir().join("backdrop.json")
}

static BACKDROP: OnceLock<std::sync::Mutex<String>> = OnceLock::new();

fn backdrop_inner() -> &'static std::sync::Mutex<String> {
    BACKDROP.get_or_init(|| {
        let saved = std::fs::read_to_string(backdrop_path())
            .ok()
            .and_then(|s| s.trim().parse::<String>().ok())
            .unwrap_or_else(|| "acrylic".to_string());
        std::sync::Mutex::new(saved)
    })
}

/// 保存的背景材质名
pub fn backdrop_name() -> String {
    backdrop_inner().lock().unwrap().clone()
}

/// 保存背景材质选择
pub fn select_backdrop(name: &str) {
    *backdrop_inner().lock().unwrap() = name.to_string();
    let _ = std::fs::create_dir_all(backdrop_path().parent().unwrap());
    let _ = std::fs::write(backdrop_path(), name);
}

// ---- 解码模式持久化（"hw" 硬解 / "sw" 软解，默认硬解）----

fn decode_path() -> std::path::PathBuf {
    crate::storage::data_dir().join("decode.json")
}

static DECODE_MODE: OnceLock<std::sync::Mutex<String>> = OnceLock::new();

fn decode_inner() -> &'static std::sync::Mutex<String> {
    DECODE_MODE.get_or_init(|| {
        let saved = std::fs::read_to_string(decode_path())
            .ok()
            .and_then(|s| s.trim().parse::<String>().ok())
            .filter(|s| s == "hw" || s == "sw")
            .unwrap_or_else(|| "hw".to_string());
        std::sync::Mutex::new(saved)
    })
}

/// 解码模式：默认硬件解码（用户要求），软解仅主动选择
pub fn decode_mode() -> String {
    decode_inner().lock().unwrap().clone()
}

/// 选择解码模式（"hw"/"sw"）并持久化
pub fn select_decode(mode: &str) {
    if mode == "hw" || mode == "sw" {
        *decode_inner().lock().unwrap() = mode.to_string();
        let _ = std::fs::create_dir_all(decode_path().parent().unwrap());
        let _ = std::fs::write(decode_path(), mode);
    }
}
