//! UI 领域模型（从 bpi-rs 类型映射，服务层与 UI 层之间传递）

use bpi_rs::video::recommend::RcmdItem;

/// 首页推荐流卡片（UI 层模型）
#[derive(Debug, Clone, PartialEq)]
pub struct FeedItem {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub duration_secs: u64,
    pub up_name: String,
    pub view: u64,
    pub danmaku: u64,
    /// 推荐理由（如"高热度"），无分区字段时的标签替代
    pub reason: Option<String>,
}

impl From<RcmdItem> for FeedItem {
    fn from(item: RcmdItem) -> Self {
        Self {
            bvid: item.bvid,
            title: item.title,
            cover: item.pic,
            duration_secs: item.duration,
            up_name: item.owner.name,
            view: item.stat.as_ref().map(|s| s.view).unwrap_or(0),
            danmaku: item.stat.as_ref().map(|s| s.danmaku).unwrap_or(0),
            reason: item.rcmd_reason.and_then(|r| r.content),
        }
    }
}

/// 视频详情（UI 层模型）
#[derive(Debug, Clone, PartialEq)]
pub struct VideoDetailModel {
    pub bvid: String,
    pub aid: u64,
    pub cid: u64,
    pub title: String,
    pub cover: String,
    pub desc: String,
    pub up_name: String,
    pub up_mid: u64,
    pub up_face: String,
    pub view: u64,
    pub danmaku: u64,
    pub like: u64,
    pub coin: u64,
    pub favorite: u64,
    pub share: u64,
    pub pages: Vec<PageModel>,
    /// 相关视频
    pub related: Vec<RelatedItem>,
    /// 播放地址（第一 P，MP4 直链）
    pub play_url: Option<String>,
    /// 原始播放地址（未替换 CDN host，CDN 源失败时回退用）
    pub raw_play_url: Option<String>,
    /// 可用画质档位 (qn, 描述)，如 (80, "1080P")
    pub qualities: Vec<(u64, String)>,
    /// 当前生效画质 qn
    pub current_qn: u64,
    /// 当前播放分P 的 cid（分P 切换后更新）
    pub current_cid: u64,
}

/// 分P
#[derive(Debug, Clone, PartialEq)]
pub struct PageModel {
    pub cid: u64,
    pub index: u32,
    pub title: String,
    pub duration_secs: u64,
}

/// 相关视频项
#[derive(Debug, Clone, PartialEq)]
pub struct RelatedItem {
    pub aid: u64,
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub duration_secs: u64,
    pub up_name: String,
    pub view: u64,
    pub danmaku: u64,
}

/// 秒数 → "12:34" / "1:02:03"
pub fn fmt_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 数量 → "12.3万"
pub fn fmt_count(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.1}亿", n as f64 / 100_000_000.0)
    } else if n >= 10_000 {
        format!("{:.1}万", n as f64 / 10_000.0)
    } else {
        n.to_string()
    }
}
