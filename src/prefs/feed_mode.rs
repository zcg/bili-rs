//! 首页推荐模式：web 接口 / APP 接口（PiliPlus 同款双通道）

use std::path::PathBuf;
use std::sync::Mutex;
use crate::core::storage::data_dir;
use std::fs::read_to_string;
use std::fs::write;
use std::sync::OnceLock;

/// web：`x/web-interface/wbi/index/top/feed/rcmd`（WBI 签名，网页版推荐）
/// app：`app.bilibili.com/x/v2/feed/index`（APP 端推荐，内容源不同）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedMode {
    Web,
    App,
}

impl FeedMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Web => "web 推荐",
            Self::App => "APP 推荐",
        }
    }
}

const OPTIONS: [(u8, &str); 2] = [(0, "web 推荐"), (1, "APP 推荐")];

fn config_path() -> PathBuf {
    data_dir().join("feed_mode.json")
}

static MODE: OnceLock<Mutex<u8>> = OnceLock::new();

fn cell() -> &'static Mutex<u8> {
    MODE.get_or_init(|| Mutex::new(0))
}

/// 当前模式（0=web 1=app）
pub fn mode_u8() -> u8 {
    *cell().lock().unwrap()
}

pub fn load() {
    if let Ok(v) = read_to_string(config_path()) {
        if let Ok(n) = v.trim().parse::<u8>() {
            if n <= 1 {
                *cell().lock().unwrap() = n;
            }
        }
    }
}

pub fn save_u8(n: u8) {
    if n <= 1 {
        *cell().lock().unwrap() = n;
        let _ = write(config_path(), n.to_string());
    }
}

/// 设置页下拉选项（值, 标签）
pub fn options() -> [(u8, &'static str); 2] {
    OPTIONS
}
