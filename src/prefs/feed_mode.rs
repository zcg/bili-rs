//! 首页推荐模式：web 接口 / APP 接口（PiliPlus 同款双通道）

use std::path::PathBuf;
use std::sync::Mutex;
use crate::core::storage::data_dir;
use std::fs::read_to_string;
use std::fs::write;
use std::sync::OnceLock;

/// web：`x/web-interface/wbi/index/top/feed/rcmd`（WBI 签名，网页版推荐）
/// app：`app.bilibili.com/x/v2/feed/index`（APP 端推荐，内容源不同）
/// both：**两路一起用** —— 各拉一页、按 bvid 去重后交错合并
///       （实现见 `api::video::feed_page_both`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedMode {
    Web,
    App,
    Both,
}

impl FeedMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Web => "web 推荐",
            Self::App => "APP 推荐",
            Self::Both => "两者混排",
        }
    }

    /// 把持久化的 0/1/2 映射回枚举（越界值按 web 处理）。
    pub fn from_u8(n: u8) -> Self {
        match n {
            1 => Self::App,
            2 => Self::Both,
            _ => Self::Web,
        }
    }
}

/// 设置页下拉的三项：(值, 标签)。
const OPTIONS: [(u8, &str); 3] = [
    (0, "web 推荐"),
    (1, "APP 推荐"),
    (2, "两者混排"),
];

fn config_path() -> PathBuf {
    data_dir().join("feed_mode.json")
}

static MODE: OnceLock<Mutex<u8>> = OnceLock::new();

fn cell() -> &'static Mutex<u8> {
    MODE.get_or_init(|| Mutex::new(0))
}

/// 当前模式（0=web 1=app 2=两者混排）
pub fn mode_u8() -> u8 {
    *cell().lock().unwrap()
}

pub fn load() {
    if let Ok(v) = read_to_string(config_path()) {
        if let Ok(n) = v.trim().parse::<u8>() {
            if n <= 2 {
                *cell().lock().unwrap() = n;
            }
        }
    }
}

pub fn save_u8(n: u8) {
    if n <= 2 {
        *cell().lock().unwrap() = n;
        let _ = write(config_path(), n.to_string());
    }
}

/// 设置页下拉选项（值, 标签）
pub fn options() -> [(u8, &'static str); 3] {
    OPTIONS
}
