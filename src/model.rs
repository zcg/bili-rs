//! UI 领域模型（从 bpi-rs 类型映射，服务层与 UI 层之间传递）

use bpi_rs::video::recommend::RcmdItem;
use jiff::{Span, SpanRound, Unit};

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

/// APP 推荐流卡片 → FeedItem。app 接口只给 aid（param），本地转 bvid；
/// 播放量接口不直接给数字，取 0（首页卡显示"0播放"不可接受 → 用
/// cover_left_text1 文本回填到 reason 位展示）。
pub fn app_feed_items(payload: &serde_json::Value) -> Vec<FeedItem> {
    let mut out = Vec::new();
    let Some(items) = payload["data"]["items"].as_array() else {
        return out;
    };
    for it in items {
        if it["goto"].as_str() != Some("av") {
            continue;
        }
        let aid = it["param"].as_str().and_then(|s| s.parse::<u64>().ok());
        let Some(aid) = aid else { continue };
        let player_args = &it["player_args"];
        out.push(FeedItem {
            bvid: aid_to_bvid(aid),
            title: player_args["title"]
                .as_str()
                .or_else(|| it["title"].as_str())
                .unwrap_or_default()
                .to_string(),
            cover: it["cover"]
                .as_str()
                .or_else(|| player_args["pic"].as_str())
                .unwrap_or_default()
                .replacen("http://", "https://", 1),
            duration_secs: player_args["duration"].as_u64().unwrap_or(0),
            up_name: it["args"]["up_name"]
                .as_str()
                .or_else(|| player_args["author"].as_str())
                .unwrap_or_default()
                .to_string(),
            view: 0,
            danmaku: player_args["danmaku"].as_u64().unwrap_or(0),
            reason: it["cover_left_text1"]
                .as_str()
                .map(|s| format!("APP·{s}")),
        });
    }
    out
}

/// aid → BV 号（bilibili-API-collect 标准算法）
fn aid_to_bvid(mut aid: u64) -> String {
    const XOR_CODE: u64 = 23442827791579;
    const MASK_CODE: u64 = 2251799813685247;
    const BASE: u64 = 58;
    const ALPHABET: &[u8; 58] = b"fZodR9XQDSUm21yCkr6zBqiveYah8bt4xsWpHnJE7jL5VG3guMTKNPAwcF";
    const POSITIONS: [usize; 6] = [9, 8, 1, 6, 2, 4];
    let mut bytes = *b"BV1  4 1 7  ";
    aid = (MASK_CODE | aid) ^ XOR_CODE;
    for (i, pos) in POSITIONS.iter().enumerate() {
        bytes[*pos] = ALPHABET[(aid / BASE.pow(i as u32) % BASE) as usize];
    }
    String::from_utf8_lossy(&bytes).into_owned()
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

/// 可播放流：DASH 双流（video/audio m4s）。本客户端只走 DASH 播放，
/// 无 MP4 直链兜底（用户明确要求不使用 MP4）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayStream {
    /// DASH 视频流（avc1 m4s，已应用 CDN）
    pub dash_video: Option<String>,
    /// DASH 音频流（m4s，已应用 CDN）
    pub dash_audio: Option<String>,
    /// 备用视频流（官方 backup_url 直链，不替换 host）——自愈换源第二跳
    pub alt_video_url: Option<String>,
    /// 备用音频流（官方 backup_url 直链）——自愈换源第二跳
    pub alt_audio_url: Option<String>,
    /// 服务端实际生效画质
    pub actual_qn: u64,
    /// 拉流失败原因（DASH 双流缺失/失败时填充，供诊断面板/提示用）
    pub error: Option<String>,
}

/// 字幕轨道（控制条字幕菜单项；B站播放接口 `subtitle.subtitles`，type==1 即 AI）
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleTrackModel {
    pub id: u64,
    pub lan: String,
    pub lan_doc: String,
    pub url: String,
    /// type==1 即 AI 字幕（lan 形如 ai-zh/ai-en）
    pub is_ai: bool,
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
    /// 发布时间（unix 秒）
    pub pubdate: i64,
    /// 实时在线观看人数（x/player/online/total，匿名接口）
    pub online: u64,
    pub pages: Vec<PageModel>,
    /// 相关视频
    pub related: Vec<RelatedItem>,
    /// 所属合集（仅当视频在合集内时存在；播放页展示合集标题并支持合集内切换）
    pub collection: Option<VideoCollectionModel>,
    /// DASH 视频流地址（avc1 m4s）
    pub dash_video_url: Option<String>,
    /// DASH 音频流地址（m4s）
    pub dash_audio_url: Option<String>,
    /// 备用视频流（官方直链，主源自愈换源第二跳）
    pub alt_video_url: Option<String>,
    /// 备用音频流（官方直链，自愈换源第二跳）
    pub alt_audio_url: Option<String>,
    /// 可用画质档位 (qn, 描述)，如 (80, "1080P")
    pub qualities: Vec<(u64, String)>,
    /// 当前生效画质 qn
    pub current_qn: u64,
    /// 当前账号对该视频（当前分P）的最高可用画质。详情页首次拉流请求最高档
    /// （qn=120+fourk），服务端按账号权限降级 → actual_qn 即本账号上限：
    /// 会员 4K 视频非会员=80，免费 4K 视频=120。`qn > max_available_qn` 的档位
    /// 即为会员专属 → 画质菜单置灰不可点（免费 4K 不受影响）。
    pub max_available_qn: u64,
    /// 当前播放分P 的 cid（分P 切换后更新）
    pub current_cid: u64,
    /// 播放地址获取失败的具体原因（无地址时展示，区分网络/风控/权限/登录）
    pub play_error: Option<String>,
}

/// 分P
#[derive(Debug, Clone, PartialEq)]
pub struct PageModel {
    pub cid: u64,
    pub index: u32,
    pub title: String,
    pub duration_secs: u64,
}

/// 视频合集（UI 层模型，来自 view 接口 `ugc_season`）。播放页展示合集标题
/// 与合集内全部视频（含当前视频），可点击切换到合集内其他视频。
#[derive(Debug, Clone, PartialEq)]
pub struct VideoCollectionModel {
    pub id: u64,
    pub title: String,
    pub cover: String,
    /// 合集内全部视频（按合集顺序，含当前播放的）
    pub videos: Vec<CollectionVideoModel>,
}

/// 合集内的单个视频
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionVideoModel {
    pub bvid: String,
    pub title: String,
    pub cover: String,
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

/// 评论条目（UI 层模型，评论区楼中楼）
#[derive(Debug, Clone, PartialEq)]
pub struct CommentItem {
    /// 评论 rpid
    pub rpid: i64,
    /// 根评论 rpid（一级评论为 0）
    pub root: i64,
    /// 发送者昵称
    pub uname: String,
    /// 发送者头像 URL
    pub avatar: String,
    /// 评论内容
    pub message: String,
    /// 获赞数
    pub like: i64,
    /// 发送时间戳（秒）
    pub ctime: i64,
    /// 回复数（一级评论）
    pub reply_count: i64,
}

// ---- 搜索页模型（PiliPlus 式分类搜索）----

/// 搜索分类 tab
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Video,
    Bangumi,
    Movie,
    Live,
    User,
    Article,
}

impl SearchKind {
    /// 全部 tab（UI 顺序）
    pub const ALL: [SearchKind; 6] = [
        SearchKind::Video,
        SearchKind::Bangumi,
        SearchKind::Movie,
        SearchKind::Live,
        SearchKind::User,
        SearchKind::Article,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            SearchKind::Video => "视频",
            SearchKind::Bangumi => "番剧",
            SearchKind::Movie => "影视",
            SearchKind::Live => "直播",
            SearchKind::User => "用户",
            SearchKind::Article => "专栏",
        }
    }

    /// 结果空态提示（"没有找到相关视频/番剧…"）
    pub fn empty_tip(&self) -> &'static str {
        match self {
            SearchKind::Video => "视频",
            SearchKind::Bangumi => "番剧",
            SearchKind::Movie => "影视",
            SearchKind::Live => "直播间",
            SearchKind::User => "用户",
            SearchKind::Article => "专栏文章",
        }
    }
}

/// 分类搜索结果项：各搜索分类统一到一个模型，UI 按 `kind` 取对应字段渲染。
/// （视频/番剧/影视/直播/用户/专栏字段并集，未命中分类的字段保持默认值）
#[derive(Debug, Clone, PartialEq)]
pub struct CategorySearchItem {
    pub kind: SearchKind,
    pub title: String,
    pub cover: String,
    pub desc: String,
    /// 视频：bvid（点击打开播放窗口）
    pub bvid: Option<String>,
    /// 用户 mid
    pub mid: Option<i64>,
    /// 直播 room_id（点击打开直播间）
    pub room_id: Option<u64>,
    pub up_name: String,
    /// 视频时长（秒）
    pub duration_secs: u64,
    pub view: u64,
    pub danmaku: u64,
    /// 发布时间戳（秒）
    pub pubdate_secs: u64,
    /// 番剧/影视评分（如 9.5）
    pub score: Option<f32>,
    /// 番剧/影视：地区、类型标签
    pub areas: String,
    pub styles: String,
    /// 番剧/影视角标（"完结"/"连载"/"会员"等）
    pub badge: String,
    /// 直播在线人数
    pub online: i64,
    /// 用户粉丝数
    pub fans: i64,
    /// 用户投稿视频数
    pub videos_count: i64,
    /// 用户/直播：是否直播中
    pub live_status: i64,
    /// 专栏点赞 / 评论
    pub like: i64,
    pub reply: i64,
}

/// 剥离 HTML 标签（搜索结果标题的 `<em class="keyword">` 等）
pub(crate) fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '<' {
            for c2 in chars.by_ref() {
                if c2 == '>' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// 解析 "mm:ss" / "h:mm:ss" 时钟格式 → 秒
pub(crate) fn parse_duration_clock(s: &str) -> u64 {
    let parts: Vec<&str> = s.split(':').collect();
    match parts.len() {
        3 => {
            parts[0].parse::<u64>().unwrap_or(0) * 3600
                + parts[1].parse::<u64>().unwrap_or(0) * 60
                + parts[2].parse::<u64>().unwrap_or(0)
        }
        2 => {
            parts[0].parse::<u64>().unwrap_or(0) * 60
                + parts[1].parse::<u64>().unwrap_or(0)
        }
        _ => 0,
    }
}

/// 把时长归一化为 时分/时:分:秒 三段（jiff 处理进位，避免手写单位换算出错）
fn fmt_duration_parts(ms: u64) -> String {
    // jiff 归一化到「最大单位=小时」：>0 小时 → "1:02:03"，否则 "02:03"
    let span = Span::new()
        .milliseconds(ms as i64)
        .round(SpanRound::new().largest(Unit::Hour))
        .unwrap_or_default();
    let h = span.get_hours();
    let m = span.get_minutes();
    let s = span.get_seconds();
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 秒数 → "12:34" / "1:02:03"
pub fn fmt_duration(secs: u64) -> String {
    fmt_duration_parts(secs.saturating_mul(1000))
}

/// 毫秒数 → "12:34" / "1:02:03"（进度条 tooltip 等毫秒级时刻）
pub fn fmt_duration_ms(ms: u64) -> String {
    fmt_duration_parts(ms)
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

// ---- 我的页数据模型（收藏 / 历史 / 稍后再看）----

/// 收藏夹（来自 fav created_list）
#[derive(Clone)]
pub struct FavFolderModel {
    pub id: u64,
    pub title: String,
    pub media_count: u32,
}

/// 收藏夹内视频（来自 fav list_detail）
#[derive(Clone)]
pub struct FavVideoModel {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    pub duration_secs: u32,
    pub view: u64,
}

/// 云历史记录项（来自 historytoview history_list）
#[derive(Clone)]
pub struct HistoryItemModel {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    /// 观看时间戳（秒）
    pub view_at: u64,
    /// 已观看进度（秒）
    pub progress_secs: u32,
    pub duration_secs: u32,
}

/// 稍后再看视频（来自 historytoview toview_list）
#[derive(Clone)]
pub struct ToViewItemModel {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    pub duration_secs: u32,
    pub view: u64,
    /// 已观看进度（秒；0 = 未开始）
    pub progress_secs: u32,
}

/// 时间戳 → 相对时间（"今天" / "x天前" / "x个月前" / "x年前"）
pub fn fmt_relative(secs: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = now.saturating_sub(secs) / 86_400;
    if days == 0 {
        "今天".to_string()
    } else if days < 30 {
        format!("{days}天前")
    } else if days < 365 {
        format!("{}个月前", days / 30)
    } else {
        format!("{}年前", days / 365)
    }
}

// ---- 直播页数据模型 ----

/// 直播父分区 tab（UI 层模型，来自 web Area/getList）
#[derive(Debug, Clone, PartialEq)]
pub struct LiveAreaTab {
    pub id: i32,
    pub name: String,
}

/// 直播推荐列表项（UI 层模型）
#[derive(Debug, Clone, PartialEq)]
pub struct LiveRoomItem {
    pub room_id: u64,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    pub face: String,
    pub online: u64,
    pub area: String,
}

/// 直播间详情（UI 层模型）
#[derive(Debug, Clone, PartialEq)]
pub struct LiveRoomDetail {
    pub room_id: u64,
    pub title: String,
    pub cover: String,
    pub up_name: String,
    pub face: String,
    pub uid: u64,
    pub online: i64,
    pub area: String,
    /// 直播状态：1 = 直播中
    pub live_status: i32,
    /// 关注数
    pub attention: i64,
    /// 粉丝数
    pub follower_num: i64,
    /// 主播签名
    pub sign: String,
    /// 房间简介
    pub description: String,
    /// 直播流地址（Erika 当前 ffmpeg 构建无网络/flv demuxer，暂不能播放）
    pub stream_url: Option<String>,
    /// 最近历史弹幕
    pub danmaku: Vec<LiveDanmakuLine>,
}

/// 直播间历史弹幕
#[derive(Debug, Clone, PartialEq)]
pub struct LiveDanmakuLine {
    pub uname: String,
    pub message: String,
    /// 发送时间文本（"HH:MM:SS"）
    pub time: String,
}
