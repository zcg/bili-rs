//! 视频服务：首页推荐流分页 + 视频详情

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bpi_rs::danmaku::danmaku_xml::DanmakuXmlListParams;
use bpi_rs::danmaku::DanmakuViewParams;
use bpi_rs::bangumi::BangumiVideoStreamParams;
use bpi_rs::models::{Fnval, VideoQuality};
use bpi_rs::search::{
    SearchArticleParams, SearchBangumiParams, SearchBiliUserParams, SearchLiveRoomParams,
    SearchMovieParams, SearchVideoParams,
};
use bpi_rs::video::params::{
    VideoDescParams, VideoHomepageRecommendationsParams, VideoOnlineTotalParams,
    VideoPlayerInfoParams, VideoPlayUrlParams, VideoRelatedParams, VideoViewParams, VideoId,
};
use bpi_rs::historytoview::HistoryListParams;
use bpi_rs::fav::FavResourceBatchDeleteParams;
use bpi_rs::video::{SubtitleParams, VideoCoinParams, VideoFavoriteParams, VideoLikeParams, VideoRelationParams, VideoShotParams};
use bpi_rs::ids::{Bvid, Cid, MediaId, Mid};
use erika::danmaku::{DanmakuColor, DanmakuItem, DanmakuMode, DanmakuTimeline};

use crate::core::danmaku_merge::{Danmaku, MergeParams, Merged};
use crate::api::cdn::{self, Cdn};
use crate::model::{
    CategorySearchItem, FeedItem, PageModel, PlayStream, RelatedItem, SearchKind,
    SubtitleTrackModel, VideoDetailModel,
};
use super::Service;
use bpi_rs::danmaku::DanmakuSendParams;
use bpi_rs::danmaku::DanmakuViewSubtitleItem;
use bpi_rs::danmaku::danmaku_xml;
use bpi_rs::user::RelationAction;
use bpi_rs::user::RelationSource;
use bpi_rs::user::UserModifyRelationParams;
use bpi_rs::user::UserRelationQueryParams;
use bpi_rs::user::params::UserCardParams;
use bpi_rs::video::VideoFeedIndexAppParams;
use bpi_rs::video::VideoRelationStatus;
use bpi_rs::video::VideoShot;
use bpi_rs::video::VideoWatchProgressParams;
use bpi_rs::video::params::VideoTagsParams;
use bpi_rs::video::player::SubtitleItem;
use crate::api::auth::is_logged_in;
use crate::api::cdn::resolve_host;
use crate::api::http::BILI_HEADERS;
use crate::api::spawn_background;
use crate::core::danmaku_merge;
use crate::core::danmaku_merge::apply_count_mark;
use crate::core::diag::diag;
use crate::model::CollectionVideoModel;
use crate::model::UpCardModel;
use crate::model::VideoCollectionModel;
use crate::model::VideoTagModel;
use crate::model::parse_duration_clock;
use crate::model::strip_html;
use crate::playback::diag_trusted;
use crate::prefs::danmaku::describe_params;
use crate::prefs::feed_mode::mode_u8;
use crate::prefs::playback::resolve_request_qn;
use erika::danmaku::dfm_core::retainer::placement_report;
use reqwest::Client;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use tokio::time::sleep;
use tokio::time::timeout;
use url::Url;
use url::form_urlencoded::Serializer;

/// 测速样本视频（固定 BVID/cid，参考 PiliPlus）
const SPEED_TEST_BVID: &str = "BV1fK4y1t7hj";
const SPEED_TEST_CID: u64 = 196_018_899;

/// 拉取首页推荐流一页。
///
/// 分页约定（bpi-rs）：`fresh_idx` 每次 +12（与 page_size 相同），
/// `fetch_row` 每次 +1。首页 fresh_idx=1, fetch_row=1。
///
/// # 三种来源（`prefs::feed_mode`，0/1/2）
///
/// * `0` 网页版 → [`feed_page_web`]
/// * `1` 移动端 → [`feed_page_app`]
/// * `2` **两个一起用** → [`feed_page_both`]：两路各拉一份，按 bvid 去重后交错合并
pub fn feed_page(
    fresh_idx: u32,
    fetch_row: u32,
    is_refresh: bool,
) -> Result<Vec<FeedItem>, String> {
    match mode_u8() {
        1 => feed_page_app(is_refresh),
        2 => feed_page_both(fresh_idx, fetch_row, is_refresh),
        _ => feed_page_web(fresh_idx, fetch_row),
    }
}

/// 移动端（APP）推荐通道。
fn feed_page_app(is_refresh: bool) -> Result<Vec<FeedItem>, String> {
    // APP 接口：pull=true 拉新内容；idx 用时间戳（毫秒）保证每次不同
    let idx = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let payload = feed_index_app_raw(idx, is_refresh)?;
    let items = app_feed_items(&payload);
    if items.is_empty() {
        return Err("APP 推荐流为空".to_string());
    }
    Ok(items)
}

/// **两个一起用**：web 与 APP 各拉一页，按 `bvid` 去重后**交错**合并。
///
/// 为什么交错而不是拼接：拼接会让"第一屏全是网页版、第二屏全是移动端"，
/// 那和单选没有区别；交错之后每一屏都是两种来源混排，才真的叫"一起用"。
///
/// 单边失败**不算失败**：另一个通道的内容照样能看，只在诊断里留一条记录；
/// 两边都失败才返回错误（否则用户看到的会是"刷新不出内容"却毫无提示）。
fn feed_page_both(
    fresh_idx: u32,
    fetch_row: u32,
    is_refresh: bool,
) -> Result<Vec<FeedItem>, String> {
    let web = feed_page_web(fresh_idx, fetch_row);
    let app = feed_page_app(is_refresh);
    match (web, app) {
        (Ok(web), Ok(app)) => Ok(interleave_dedup(web, app)),
        (Ok(web), Err(e)) => {
            diag(format!(
                "[feed] 两个一起用：移动端通道失败（{e}），本次只用网页版"
            ));
            Ok(web)
        }
        (Err(e), Ok(app)) => {
            diag(format!(
                "[feed] 两个一起用：网页版通道失败（{e}），本次只用移动端"
            ));
            Ok(app)
        }
        (Err(web_err), Err(app_err)) => Err(format!(
            "网页版与移动端都失败：网页版 {web_err} / 移动端 {app_err}"
        )),
    }
}

/// 交错合并两路结果（web, app, web, app…），并按 `bvid` 去重。
///
/// 去重是必须的：同一个稿件两个通道都可能给，用户会看到两张一样的卡。
fn interleave_dedup(web: Vec<FeedItem>, app: Vec<FeedItem>) -> Vec<FeedItem> {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out: Vec<FeedItem> = Vec::with_capacity(web.len() + app.len());
    let mut w = web.into_iter();
    let mut a = app.into_iter();
    loop {
        let mut alive = false;
        for src in [
            &mut w as &mut dyn Iterator<Item = FeedItem>,
            &mut a as &mut dyn Iterator<Item = FeedItem>,
        ] {
            // `&mut dyn Iterator` 本身就是 Iterator，但**不能**对它调 `by_ref()`
            // （那是 trait 上的方法、trait object 上不可调用）——用 `&mut *src` 走
            // 「按引用迭代」，语义相同。
            for item in &mut *src {
                alive = true;
                if seen.insert(item.bvid.clone()) {
                    out.push(item);
                    break;
                }
            }
        }
        if !alive {
            break;
        }
    }
    out
}

/// 网页版推荐通道（WBI 签名的 `homepage_recommendations`）。
fn feed_page_web(fresh_idx: u32, fetch_row: u32) -> Result<Vec<FeedItem>, String> {
    let service = Service::get();
    service.block_on(async {
        let params = VideoHomepageRecommendationsParams::new()
            .page_size(12)
            .and_then(|p| p.fresh_idx(fresh_idx))
            .and_then(|p| p.fetch_row(fetch_row))
            .map_err(|e| e.to_string())?;

        let data = service
            .client()
            .video()
            .homepage_recommendations(params)
            .await
            .map_err(|e| e.to_string())?;

        // 只保留视频卡片（过滤直播/ogv 边栏）
        Ok(data
            .item
            .into_iter()
            .filter(|i| i.goto == "av")
            .map(FeedItem::from)
            .collect())
    })
}

/// 获取 APP 端首页推荐流（返回原始 JSON；调用方解析为 FeedItem）。
pub fn feed_index_app_raw(idx: u64, pull: bool) -> Result<serde_json::Value, String> {
    let service = Service::get();
    service.block_on(async move {
        let result = service
            .client()
            .video()
            .feed_index_app(VideoFeedIndexAppParams::new(idx, pull))
            .await;
        match &result {
            Ok(v) => diag(format!(
                "[app-feed] OK keys={:?} items={}",
                v.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
                v["items"].as_array().map(|a| a.len()).unwrap_or(0),
            )),
            Err(e) => diag(format!("[app-feed] ERR: {e}")),
        }
        result.map_err(|e| e.to_string())
    })
}

/// APP 推荐流卡片 → FeedItem。app 接口只给 aid（param），本地转 bvid；
/// 播放量/弹幕只有文本（`cover_left_text_1`，形如 `"7.8万播放"`），由
/// [`parse_cn_count`] 反解成数字填进 `view`。
pub fn app_feed_items(payload: &serde_json::Value) -> Vec<FeedItem> {
    let mut out = Vec::new();
    let Some(items) = payload["items"].as_array() else {
        diag("[sb-app] items 不存在");
        return out;
    };
    diag(format!("[sb-app] APP 推荐流返回 {} 条", items.len()));
    for it in items {
        if it["goto"].as_str() != Some("av") {
            continue;
        }
        let Some(aid) = it["param"].as_str().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let player_args = &it["player_args"];
        let left_text = it["cover_left_text_1"].as_str().unwrap_or_default();
        out.push(FeedItem::new(
            aid_to_bvid(aid),
            player_args["title"]
                .as_str()
                .or_else(|| it["title"].as_str())
                .unwrap_or_default()
                .to_string(),
            it["cover"]
                .as_str()
                .or_else(|| player_args["pic"].as_str())
                .unwrap_or_default()
                .replacen("http://", "https://", 1),
            player_args["duration"].as_u64().unwrap_or(0),
            it["args"]["up_name"]
                .as_str()
                .or_else(|| it["desc"].as_str())
                .unwrap_or_default()
                .to_string(),
            // ★ 必须真解出数字，不能留 0：首页卡片无条件渲染播放量
            // （`FeedItem::view_text` 在构造时由 `fmt_count` 算好），留 0 就是给
            // 用户显示"0播放"。此前把这段文本塞进 `reason`，但那条路径上
            // `reason` **根本没被读**——意图写在注释里，UI 侧从没接上。
            parse_cn_count(left_text).unwrap_or(0),
            0,
            it["cover_left_text_1"]
                .as_str()
                .map(|s| format!("APP·{s}播放")),
        ));
    }
    diag(format!("[sb-app] 解析出 {} 个视频卡片", out.len()));
    out
}

/// 中文计数文本 → 数字。`"7.8万"` → 78000，`"1.2亿"` → 120000000，`"545"` → 545。
///
/// 只处理 APP 推荐流封面左下角那一种格式（`cover_left_text_1`）：一个数量
/// （整数或小数）+ 可选的 `万`/`亿` 量级后缀，尾部可能还跟着"播放""次观看"
/// 之类的话。**不做更宽松的解析**——本函数只喂首页卡片的播放量，猜错的后果是
/// 显示一个错的数字，而"猜不出来"（返回 `None` → 显示 0）至少是诚实的失败。
///
/// **精度取舍**：取**最长合法数字前缀**并按 f64 整体解析，上游给几位小数就留
/// 几位（`7.85万` → 78500）。刻意不为了"和 `fmt_count` 的 `{:.1}` 对齐"而提前
/// 四舍五入到一位小数——那会让 `7.85万` 变成 7.8万，**丢掉上游明确给出的信息**。
/// 展示层 `fmt_count` 自己会按 `{:.1}` 渲染（78500 → "7.9万"），那是格式化口径，
/// 与"我们存了 78500 还是 78000"是两件事。
pub(crate) fn parse_cn_count(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    // 扫描"最长合法数字前缀"：整数位 + **至多一个**小数点及其后连续数字。
    // 刻意手工扫而不是 split/`parse`：这样 `"7.8万播放"` 与 `"545"` 走同一条
    // 路径，不需要枚举后缀；遇到第一个非数字字符即停。
    let b = t.as_bytes();
    let mut int_end = 0usize;
    while int_end < b.len() && b[int_end].is_ascii_digit() {
        int_end += 1;
    }
    if int_end == 0 {
        return None; // 开头不是数字（如 "播放"）
    }
    let mut num_end = int_end;
    if int_end + 1 < b.len() && b[int_end] == b'.' && b[int_end + 1].is_ascii_digit() {
        let mut d = int_end + 1;
        while d < b.len() && b[d].is_ascii_digit() {
            d += 1;
        }
        num_end = d;
    }
    let base: f64 = t[..num_end].parse().ok()?;

    // 量级后缀：紧跟数字前缀之后的第一个非空白字符。
    let rest = t[num_end..].trim_start();
    let mult = if rest.starts_with('亿') {
        1e8
    } else if rest.starts_with('万') || rest.starts_with('w') || rest.starts_with('W') {
        1e4
    } else {
        1.0
    };
    // 输入全是 ASCII 数字，非负且量级上限 1e8，无溢出/NaN 风险；
    // `as u64` 是向零截断（`7.85` 这种两位小数最终取整）。
    Some((base * mult) as u64)
}

/// aid → BV 号（PiliPlus `IdUtils.av2bv` 忠实移植）。
///
/// 2023-07 起的新算法：`(MAX_AID|aid) ^ XOR_CODE` 后按 base58 **从低位到
/// 高位自右向左**填充模板，再做 swap(3,9)、swap(4,7) 位置置换。三要素
/// 缺一不可——旧实现（老版字母表 fZodR… + 手写乱序 POSITIONS）生成的
/// 字符串不是合法 bvid（非 BV1 开头、含空格），view 接口根本不会发出，
/// APP 推荐卡片点开即黑屏。
/// aid → BV 号（供外部把 `av` 链接转成可入队的 bvid）。
///
/// 存在的理由：评论里的链接常是 `bilibili.com/video/av…` 这种**只有 aid** 的形态，
/// 而开窗总线（`WindowRequest::Player`）与 `PlayerWindow` 内部都以 **bvid** 为准
/// （`expected_bvid` 用来丢弃陈旧响应）—— 直接把 AV 号塞进去会让每一条响应都因
/// "期望 bvid 不符"被丢掉，页面永远转圈。
///
/// 本函数是 [`aid_to_bvid`] 的公开薄封装，**不发请求**（纯算法）。
/// 顺带挡住非法 aid：0 与超过 51 位的值转换出来不是合法 BV 号。
pub fn bvid_of_aid(aid: u64) -> Result<String, String> {
    if aid == 0 || aid >= (1u64 << 51) {
        return Err(format!("aid 超出合法范围：{aid}"));
    }
    Ok(aid_to_bvid(aid))
}

fn aid_to_bvid(aid: u64) -> String {
    const XOR_CODE: u64 = 23442827791579;
    const MAX_AID: u64 = 1 << 51;
    const BASE: u64 = 58;
    // 新版字母表（2023-07 与 XOR_CODE 同步更换；老版 fZodR… 已失效）
    const ALPHABET: &[u8; 58] = b"FcwAPNKTMug3GV5Lj7EJnHpWsx4tb8haYeviqBz6rkCy12mUSDQX9RdoZf";
    let mut bytes = *b"BV1000000000"; // B,V,1 + 9 个数字位 = 12 字符
    let mut tmp = (MAX_AID | aid) ^ XOR_CODE;
    let mut i = bytes.len() - 1;
    while tmp > 0 {
        bytes[i] = ALPHABET[(tmp % BASE) as usize];
        i -= 1;
        tmp /= BASE;
    }
    bytes.swap(3, 9);
    bytes.swap(4, 7);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// **选流排序键**：`(画质, 命中编码偏好, 兼容序)`，`max_by_key` 取最大。
///
/// 抽成函数（而不是把元组内联在两处 `max_by_key` 里）有两个理由：
/// 1. UGC 主路径与 bangumi 兜底路径**必须同一套判据**。内联写两份时，两者
///    上一次就不一致（见调用点注释里那段历史），抽出来才能一处改一处生效。
/// 2. 这个顺序**极易回归**：`id` 放第一还是放最后，行为完全不同，而两者在
///    "1080P 三条编码齐全"的常见视频上**结果一致** —— 只有老视频 / 单编码
///    视频才暴露差别。所以必须有单测钉住，不能只靠注释。
///
/// 语义（**画质优先于编码**）：
/// - 第 1 键 `id`：先取能拿到的**最高画质**。这一键必须第一 —— 见调用点关于
///   `playable_ceiling` 的那段说明：编码当前置会让"能放 1080P 却放成 720P"。
/// - 第 2 键：同画质里优先用户指定的编码。
/// - 第 3 键：都没命中偏好（老视频常只有一条编码）时按兼容序 AVC > HEVC > AV1。
///
/// **选流排序键**：`(不超天花板, 画质, 命中编码偏好, 兼容序)`，`max_by_key` 取最大。
///
/// # 第一键 `id <= ceiling` 为什么必须有（2026-10-06 真机回归）
///
/// 只按画质取最大，会让**画质切换与选流各行其是**：天花板按"请求的 qn"封顶了，
/// 选流却不管，于是请求 4K(120) 时仍会挑到 `id=126` 杜比视界。实测日志：
///
/// ```text
/// [pick] 请求 qn=120 → 选中 id=126 codec=hvc1.2.4.H150.90 | 天花板=120
/// ```
///
/// `hvc1.2.4.`**`H`**`150.90` 里的 `H` 是 **HDR** 标记（SDR 是 `hev1.1.6.L153.90`
/// 没有 `H`）。也就是用户要 SDR 4K，实际在放 **HDR/杜比**流 —— 输出链仍按 SDR
/// 合成，于是**整幅画面过曝、字幕与弹幕发白看不清**。
///
/// 加上这一键后，`ceiling` 与选流**共用同一把尺子**，标签、画面、编码三者一致。
///
/// # 退化行为
///
/// 一条流都不 ≤ ceiling 时（B 站只给了更高的），全部第一键为 `false`，退化成
/// "取画质最高" —— 与旧行为一致，不会开天窗。
///
/// 语义（**画质优先于编码**）：
/// - 第 2 键 `id`：先取能拿到的**最高画质**。这一键必须排在编码之前 —— 编码
///   前置会让 `playable_ceiling` 白算（1080P 只给 HEVC 时退回 720P AVC）。
/// - 第 3 键：同画质里优先用户指定的编码。
/// - 第 4 键：都没命中偏好（老视频常只有一条编码）时按兼容序 AVC > HEVC > AV1。
fn stream_sort_key(
    id: u64,
    codecs: &str,
    prefer: crate::model::Codec,
    ceiling: u64,
) -> (bool, u64, bool, u8) {
    (
        id <= ceiling,
        id,
        crate::model::Codec::rank_with(codecs, prefer),
        crate::model::Codec::fallback_rank(codecs),
    )
}

#[cfg(test)]
mod tests {
    // ---- 选流排序：清晰度优先于编码（离线，不依赖联网）----
    //
    // 这组测试盯的是 `stream_sort_key` 的**键序**，不是识别。识别见
    // `model::Codec::from_codecs` 自己的单测。
    //
    // 为什么值得钉：B 站对"1080P × 三条编码齐全"的常见视频下，**键序换一下
    // 结果完全一样** —— 只有老视频 / 单编码视频才暴露差别。而单编码视频正是
    // 用户最容易遇到"怎么画质反而低了"的一类。

    use crate::model::Codec;

    /// 在给定流列表里按 `stream_sort_key` 选一条，返回 `(id, codecs)`。
    ///
    /// `ceiling` 是天花板（`playable_ceiling` 的结果 = 请求档及以下可播流的最大 id）。
    fn pick(streams: &[(u64, &str)], prefer: Codec, ceiling: u64) -> (u64, String) {
        streams
            .iter()
            .max_by_key(|(id, codecs)| stream_sort_key(*id, codecs, prefer, ceiling))
            .map(|(id, c)| (*id, c.to_string()))
            .expect("流列表非空")
    }

    /// ★ **本轮过曝回归的直接钉子**：请求 4K(120) 时**绝不能**选到 126 杜比视界。
    ///
    /// 真机日志（修复前）：
    /// ```text
    /// [pick] 请求 qn=120 → 选中 id=126 codec=hvc1.2.4.H150.90 | 天花板=120
    /// ```
    /// `hvc1.2.4.H150.90` 的 `H` 是 HDR 标记 —— 用户要 SDR 4K，实际在放 HDR 流，
    /// 输出链按 SDR 合成 → 整屏过曝、字幕与弹幕发白。
    #[test]
    fn never_picks_hdr_dolby_above_requested_quality() {
        let s = [
            (126u64, "hvc1.2.4.H150.90"), // 杜比视界 / HDR
            (120, "avc1.640033"),        // 4K SDR
            (120, "hev1.1.6.L153.90"),   // 4K SDR
            (120, "av01.0.00M.10.0.110.01.01.01.0"),
        ];
        for prefer in [Codec::Avc, Codec::Hevc, Codec::Av01] {
            let (id, codecs) = pick(&s, prefer, 120);
            assert_eq!(id, 120, "请求 4K 却选到了 {id}（偏好 {prefer:?}）");
            assert!(
                !codecs.contains(".H1") && !codecs.contains("dvh1"),
                "请求 4K(SDR) 却选到 HDR/杜比流 {codecs}"
            );
        }
    }

    /// **显式请求杜比/HDR 时要真给** —— 不能为了"安全"把特殊格式一律禁掉，
    /// 那会让画质菜单里的「杜比视界」「HDR」点了没反应。
    #[test]
    fn picks_dolby_when_explicitly_requested() {
        let s = [
            (126u64, "hvc1.2.4.H150.90"),
            (120, "hev1.1.6.L153.90"),
        ];
        assert_eq!(pick(&s, Codec::Hevc, 126).0, 126);
        // 显式请求 8K(127) 而响应里只有 126 → 取 126（≤ 天花板里最大的）
        assert_eq!(pick(&s, Codec::Hevc, 127).0, 126);
    }

    /// **天花板之外全被挡掉时退化**：B 站只给了比请求档更高的流，此时仍取其中
    /// 画质最高的（`ceiling_from_playable` 的 `min` 分支已保证 ceiling 在其中，
    /// 但这里额外钉住"ceiling=0 也不该把所有流筛空"）。
    #[test]
    fn degrades_gracefully_when_nothing_under_ceiling() {
        let s = [(126u64, "hvc1.2.4.H150.90"), (120, "hev1.1.6.L153.90")];
        // ceiling = 0（异常/未知）→ 第一键全 false → 退化成"取画质最高"
        assert_eq!(pick(&s, Codec::Hevc, 0).0, 126);
    }

    /// **常规情形**：1080P 三条编码齐全 → 取 1080P 里用户偏好的那条。
    ///
    /// 这是最常见的情况，也是键序**看不出差别**的情况（所以下面两条才是关键）。
    #[test]
    fn picks_preferred_codec_at_top_quality() {
        let s = [
            (80u64, "avc1.640032"),
            (80, "hvc1.1.6.L150.90"),
            (80, "av01.0.08M.08"),
            (64, "avc1.640028"),
        ];
        assert_eq!(pick(&s, Codec::Avc, 80), (80, "avc1.640032".into()));
        assert_eq!(pick(&s, Codec::Hevc, 80), (80, "hvc1.1.6.L150.90".into()));
        assert_eq!(pick(&s, Codec::Av01, 80), (80, "av01.0.08M.08".into()));
    }

    /// ★ **画质优先于编码**（本次修复的核心）。
    ///
    /// 1080P 只有 HEVC/AV1、720P 才有 AVC，而用户偏好是 AVC。若编码排在画质
    /// 前面，会挑 720P 的 AVC —— `playable_ceiling` 明明算出"能放 1080P"，
    /// 却被选流逻辑自己丢掉，**症状与本轮修复的免登录 1080P bug 一模一样**
    /// （菜单写着 1080P，实际放 720P）。
    #[test]
    fn quality_outranks_codec_preference() {
        let s = [
            (80u64, "hvc1.1.6.L150.90"),
            (80, "av01.0.08M.08"),
            (64, "avc1.640028"),
        ];
        // 偏好 AVC 也必须拿 80（HEVC），不能退到 64（AVC）。
        assert_eq!(pick(&s, Codec::Avc, 80), (80, "hvc1.1.6.L150.90".into()));
    }

    /// **最高画质只有一种编码且不是偏好时**：按兼容序兜底，不挑更低的画质。
    #[test]
    fn falls_back_to_compat_order_within_top_quality() {
        let s = [
            (80u64, "av01.0.08M.08"),
            (80, "hvc1.1.6.L150.90"),
            (64, "avc1.640028"),
        ];
        // 偏好 AVC，80 上没有 AVC → 同清晰度内 HEVC(2) > AV1(1) → 取 HEVC。
        assert_eq!(pick(&s, Codec::Avc, 80), (80, "hvc1.1.6.L150.90".into()));
    }

    /// **老视频只有 AVC 一条编码**：偏好什么都得放它 —— 偏好不是硬要求，
    /// 拿不到就按实际有的放，绝不因为"没命中偏好"就退到更低画质。
    #[test]
    fn single_codec_video_ignores_preference() {
        let s = [(80u64, "avc1.640032"), (64, "avc1.640028")];
        assert_eq!(pick(&s, Codec::Avc, 80), (80, "avc1.640032".into()));
        assert_eq!(pick(&s, Codec::Hevc, 80), (80, "avc1.640032".into()));
        assert_eq!(pick(&s, Codec::Av01, 80), (80, "avc1.640032".into()));
    }

    /// **无法识别的 codecs 字段**（B 站将来加新编码）：不能让它排到前面，
    /// 也不能让它把同清晰度的已知编码挤掉 —— 兜底序为 0，即最低。
    #[test]
    fn unknown_codec_ranks_last_within_same_quality() {
        let s = [(80u64, "vp09.00.51.08"), (80, "avc1.640032")];
        assert_eq!(pick(&s, Codec::Av01, 80), (80, "avc1.640032".into()));
        // 但画质仍然第一：80 的未知编码胜过 64 的 AVC。
        let s2 = [(80u64, "vp09.00.51.08"), (64, "avc1.640028")];
        assert_eq!(pick(&s2, Codec::Avc, 80), (80, "vp09.00.51.08".into()));
    }

    // ---- playable_ceiling：必须以「请求的 qn」封顶 ----
    //
    // 回归背景（真机实测）：4K 限免视频里 B 站同时下发 126 杜比视界，于是
    // 只取 `max` 的天花板恒为 126 → 画质按钮恒显示「杜比视界」，且用户点
    // 4K / 1080P **毫无反应**。

    /// `PlayUrlResponseData` 不好在单测里造（依赖 bpi-rs 全部字段），故把
    /// 「可播 id 列表 + 请求 qn」的判据本身抽成纯函数来测。
    fn ceiling_of(playable: &[u64], requested: u64, quality: u64) -> u64 {
        super::ceiling_from_playable(playable, requested, quality)
    }

    #[test]
    fn ceiling_respects_requested_qn() {
        // 请求 4K(120)，服务端另附 126 杜比 → 天花板必须是 120，不能是 126。
        assert_eq!(ceiling_of(&[126, 120, 80, 64], 120, 64), 120);
        // 请求 1080P(80) → 80，杜比与 4K 都被挡在外面。
        assert_eq!(ceiling_of(&[126, 120, 80, 64], 80, 64), 80);
        // 显式请求杜比 → 126（想看杜比就能拿到）。
        assert_eq!(ceiling_of(&[126, 120, 80], 126, 64), 126);
    }

    /// 这正是 2026-10-06 修掉的免登录 1080P bug：`data.quality` 报 64，
    /// 但可播流里有 80 → 天花板取 **80**，不是 `quality` 的 64。
    #[test]
    fn ceiling_prefers_real_streams_over_reported_quality() {
        assert_eq!(ceiling_of(&[80, 64, 32, 16], 120, 64), 80);
    }

    /// 请求档及以下一条可播流都没有（B 站只给了更高的）→ 取**最小**的可播流。
    /// ⚠️ 绝不能退到 `quality`，更不能退 0：0 会被下游当成"画质未知"。
    #[test]
    fn ceiling_falls_back_to_min_playable_not_zero() {
        assert_eq!(ceiling_of(&[126, 120], 80, 0), 120);
        // quality 有值时也不采纳它 —— 它是"声称"，不是"可播"。
        assert_eq!(ceiling_of(&[126, 120], 80, 64), 120);
    }

    /// 一条可播流都没有 → 才退回 `data.quality`（与旧行为一致）。
    #[test]
    fn ceiling_falls_back_to_quality_when_nothing_playable() {
        assert_eq!(ceiling_of(&[], 120, 64), 64);
    }

    use super::*;
    use bpi_rs::danmaku::DanmakuViewResponseData;
    use bpi_rs::danmaku::DanmakuViewSubtitleItem;
    use bpi_rs::danmaku::danmaku_xml;
    use crate::core::danmaku_merge::CountMarkPosition;
    use crate::core::danmaku_merge::CountMarkStyle;
    use crate::prefs::danmaku::DanmakuMergeSettings;
    use crate::prefs::danmaku::describe_params;
    use std::ptr::eq;

    // ---- dmView 回退链路：固定字节样本离线回归（不依赖联网）----
    //
    // 字节样本 = 一次真实抓取的 `GET /x/v2/dm/view?type=1&oid=137649199`
    // （BV1GJ411x7h7，**未登录**——正是 playinfo 字幕为空、必须走 dmView
    // 回退的场景；2026-09 实测该稿件 playinfo 0 条字幕而 dmView 12 条）。
    // 样本与 bpi-rs 的 fixture 同源（bpi-rs 侧测试见 `danmaku/view.rs`），
    // 这里直接 include 同一份字节，避免两份拷贝漂移。

    const DMVIEW_MANUAL_FIXTURE: &[u8] =
        include_bytes!("../../../bpi-rs/tests/fixtures/danmaku/dm_view_manual_subtitles.json");
    const DMVIEW_AI_FIXTURE: &[u8] =
        include_bytes!("../../../bpi-rs/tests/fixtures/danmaku/dm_view_ai_subtitle.json");
    const DMVIEW_NULL_FIXTURE: &[u8] =
        include_bytes!("../../../bpi-rs/tests/fixtures/danmaku/dm_view_null_subtitles.json");

    /// 按 bili-rs 的 `subtitle_tracks` 回退分支同路径解码：bpi-rs 的
    /// `ApiEnvelope` → `data.subtitle.subtitles`。
    fn dmview_tracks(bytes: &[u8]) -> Vec<DanmakuViewSubtitleItem> {
        let data = bpi_rs::response::ApiEnvelope::<DanmakuViewResponseData>::from_slice(bytes)
        .expect("fixture 应能解码")
        .into_payload()
        .expect("payload 应能解码");
        data.subtitle.map(|s| s.subtitles).unwrap_or_default()
    }

    #[test]
    fn dmview_manual_fixture_yields_12_manual_tracks() {
        let tracks = dmview_tracks(DMVIEW_MANUAL_FIXTURE);
        assert_eq!(tracks.len(), 12, "真实样本应解出 12 条轨道");
        let (manual, ai) = split_manual_ai(&tracks);
        assert_eq!((manual, ai), (12, 0), "该样本全部为人工字幕");

        // 轨道项 → UI 模型的映射也要在同一份字节上钉住
        let models: Vec<SubtitleTrackModel> = tracks.iter().map(to_track).collect();
        assert_eq!(models[0].lan, "zh-CN");
        assert!(!models[0].is_ai);
        assert!(!models[0].lan_doc.contains("（AI）"));
        assert!(models[0].url.starts_with("http"), "url 应保留协议头");
        assert_eq!(models[0].id, 42_553_898_841_407_491);
    }

    #[test]
    fn dmview_ai_fixture_yields_one_ai_track() {
        let tracks = dmview_tracks(DMVIEW_AI_FIXTURE);
        assert_eq!(tracks.len(), 1);
        let (manual, ai) = split_manual_ai(&tracks);
        assert_eq!((manual, ai), (0, 1), "type=1 应计入 AI");
        let model = to_track(&tracks[0]);
        assert!(model.is_ai);
        assert!(model.lan_doc.contains("（AI）"), "AI 轨道 lan_doc 应带标记");
        assert!(model.url.starts_with("http"));
    }

    #[test]
    fn dmview_null_fixture_yields_empty_tracks() {
        // 稿件确实没有字幕：`subtitles: null` 必须表现为空列表而不是解码失败
        let tracks = dmview_tracks(DMVIEW_NULL_FIXTURE);
        assert!(tracks.is_empty(), "null 应归一为空列表");
    }

    // ---- 弹幕合并接线（诊断浮窗那一行 + `[danmaku-merge]` 日志行的数据源）----

    /// 构造一条算法侧弹幕（时间单位毫秒、mode 1 = 滚动）。
    ///
    /// 发送者元数据缺省为**空串/0 = 该来源不提供**（点播 XML 的真实情形，
    /// 见 `raw_from_xml`）；需要真实身份值的用例用 [`dm_from`]。
    fn dm(ms: i64, text: &str) -> Danmaku {
        Danmaku {
            id: ms,
            progress_ms: ms,
            mode: 1,
            pool: 0,
            fontsize: 25,
            color: 0xFFFFFF,
            content: text.to_string(),
            user_id: String::new(),
            user_name: String::new(),
            user_level: 0,
        }
    }

    /// 构造一条**带发送者元数据**的算法侧弹幕。`user_id` 就是内核 `<标识>`
    /// 规则拿来精确比较的那个字符串（点播来源 = XML 的 `user_hash`）。
    fn dm_from(ms: i64, text: &str, user_id: &str, user_name: &str, user_level: u32) -> Danmaku {
        Danmaku {
            user_id: user_id.to_string(),
            user_name: user_name.to_string(),
            user_level,
            ..dm(ms, text)
        }
    }

    fn stats_of(before: usize, after: usize, enabled: bool) -> DanmakuMergeStats {
        DanmakuMergeStats {
            before,
            after,
            merged_in: 0,
            max_count: 1,
            enlarged: 0,
            max_enlarge_rate: 1.0,
            elapsed_ms: 1.0,
            enabled,
            params: "窗口 20s · 字距 5 · 余弦 45 · 谐音开 · 放大开（6 条起）".to_string(),
        }
    }

    #[test]
    fn enlarge_summary_says_why_nothing_grew() {
        // 没有任何簇过门槛 → 必须说清是"没到门槛"，不是"功能坏了"
        assert!(stats_of(100, 40, true)
            .enlarge_summary()
            .contains("达到放大门槛"));
        let mut grown = stats_of(100, 40, true);
        grown.enlarged = 7;
        grown.max_enlarge_rate = 2.86;
        // 数的是**簇**（处），不是弹幕条数：文案不许写成"N 条被放大"
        assert_eq!(grown.enlarge_summary(), "7 处合并字号被放大，最大 2.9 倍");
        // 未启用合并时这一栏没有意义
        assert_eq!(stats_of(100, 100, false).enlarge_summary(), "—");
    }

    #[test]
    #[ignore = "参考基准（不判时，手动跑：cargo test --bin bili-rs -- --ignored merge_cost_reference_bench --nocapture）"]
    fn merge_cost_reference_bench() {
        // 本机 debug 构建实测（2026-09，参数 = MergeParams::default，**含拼音级**）：
        //   A 刷屏 5000 条（7 种文本）→ 3 条，  210ms
        //   B 5000 条（模板相同仅序号不同）→ 3 条，542ms
        //   C 1200 条（20 种文本，真实量级）→ 15 条， 65ms
        // 合并跑在 `spawn_background` 的线程上（见 window/player.rs::fetch_danmaku），
        // 这几百毫秒不占 UI 线程；release 构建还要快数倍。
        let a: Vec<Danmaku> = (0..5000)
            .map(|i| dm(i * 10, &format!("这是一条测试弹幕样本{}", i % 7)))
            .collect();
        let t = Instant::now();
        let (_, s) = danmaku_build(&a, Some(&MergeParams::default())).unwrap();
        println!(
            "A 刷屏 5000 条 → {} 条，耗时 {:.2}ms",
            s.after,
            t.elapsed().as_secs_f64() * 1000.0
        );

        let b: Vec<Danmaku> = (0..5000)
            .map(|i| {
                dm(
                    i * 10,
                    &format!("第{i}条完全不同的弹幕内容用于最坏情况测量"),
                )
            })
            .collect();
        let t = Instant::now();
        let (_, s) = danmaku_build(&b, Some(&MergeParams::default())).unwrap();
        println!(
            "B 全不同 5000 条 → {} 条，耗时 {:.2}ms",
            s.after,
            t.elapsed().as_secs_f64() * 1000.0
        );

        let c: Vec<Danmaku> = (0..1200)
            .map(|i| dm(i * 250, &format!("真实样本{}哈哈哈哈", i % 20)))
            .collect();
        let t = Instant::now();
        let (_, s) = danmaku_build(&c, Some(&MergeParams::default())).unwrap();
        println!(
            "C 1200 条 → {} 条，耗时 {:.2}ms",
            s.after,
            t.elapsed().as_secs_f64() * 1000.0
        );
    }

    #[test]
    fn merge_stats_summary_covers_all_three_states() {
        // 0 收益也必须能显示（用户看不到"无重复"会以为功能没生效）
        assert_eq!(
            stats_of(400, 400, true).summary(),
            "400 条 → 400 条（无重复）"
        );
        assert_eq!(
            stats_of(1234, 890, true).summary(),
            "1234 条 → 890 条（合并掉 344 条，-28%）"
        );
        assert_eq!(
            stats_of(1234, 1234, false).summary(),
            "1234 条（合并已关闭）"
        );
    }

    #[test]
    fn merge_stats_log_line_carries_cost_and_params() {
        let line = stats_of(1234, 890, true).log_line();
        assert!(line.contains("1234 条 → 890 条"), "{line}");
        assert!(line.contains("耗时 1.0ms"), "{line}");
        assert!(line.contains("窗口 20s"), "{line}");
        // 未启用时日志行也不该假装算了合并
        assert!(stats_of(400, 400, false).log_line().contains("未启用"));
    }

    #[test]
    fn danmaku_build_merges_duplicates_before_the_kernel() {
        let raw = vec![
            dm(1000, "哈哈哈哈"),
            dm(2000, "哈哈哈哈。"),
            dm(3000, "哈哈哈哈"),
            dm(60_000, "前排"),
        ];
        let (timeline, stats) = danmaku_build(&raw, Some(&MergeParams::default())).unwrap();

        // 3 条重复合成 1 条（20s 窗口内）+ 1 条窗外的单条
        assert_eq!(stats.before, 4);
        assert_eq!(stats.after, 2);
        assert_eq!(stats.merged_in, 3);
        assert_eq!(stats.max_count, 3);
        assert!(stats.enabled);

        let texts: Vec<&str> = timeline.items().iter().map(|i| i.text.as_str()).collect();
        // 条数标记走引擎的 `apply_count_mark`（pakku 默认 = 前缀下标 ₍N₎），
        // 由这里落到 Erika 的 `text` 上（DanmakuItem 没有独立的条数字段）
        assert!(texts.contains(&"₍₃₎哈哈哈哈"), "实际: {texts:?}");
        assert!(texts.contains(&"前排"), "实际: {texts:?}");
    }

    #[test]
    fn danmaku_build_sorts_out_of_order_input_for_the_engine() {
        // 引擎契约要求升序（见 danmaku_build 注释）；乱序输入必须在这层排好，
        // 否则活动簇的窗口淘汰逻辑失效、重复弹幕根本合不到一起。
        let raw = vec![dm(3000, "哈哈"), dm(1000, "哈哈"), dm(2000, "哈哈")];
        let (timeline, stats) = danmaku_build(&raw, Some(&MergeParams::default())).unwrap();
        assert_eq!(stats.after, 1);
        assert_eq!(timeline.items()[0].text, "₍₃₎哈哈");
    }

    #[test]
    fn merge_input_order_borrows_sorted_input_and_owns_unsorted_input() {
        // 有序（B 站接口的常态）：零拷贝，指针必须与输入同一块内存
        let sorted = vec![dm(0, "a"), dm(100, "b"), dm(100, "c")];
        let borrowed = merge_input_order(&sorted);
        assert!(matches!(borrowed, Cow::Borrowed(_)));
        assert!(eq(borrowed.as_ptr(), sorted.as_ptr()));

        // 乱序：才付一次拷贝，并按 progress_ms 稳定排序
        let unsorted = vec![dm(300, "c"), dm(100, "a"), dm(200, "b"), dm(200, "d")];
        let owned = merge_input_order(&unsorted);
        assert!(matches!(owned, Cow::Owned(_)));
        let times: Vec<i64> = owned.iter().map(|d| d.progress_ms).collect();
        assert_eq!(times, vec![100, 200, 200, 300]);
        // 稳定排序：同一毫秒保持原相对顺序（b 在 d 之前）
        assert_eq!(owned[1].content, "b");
        assert_eq!(owned[2].content, "d");

        // 空输入与单条输入都算有序
        assert!(matches!(merge_input_order(&[]), Cow::Borrowed(_)));
        assert!(matches!(merge_input_order(&sorted[..1]), Cow::Borrowed(_)));
    }

    #[test]
    fn human_count_shortens_only_long_numbers() {
        // 浮窗里只折叠 ≥1 万的数字：4 位以内原样显示，不做无意义的美化
        assert_eq!(human_count(0), "0");
        assert_eq!(human_count(9999), "9999");
        assert_eq!(human_count(10_000), "1.0万");
        assert_eq!(human_count(867_897), "86.8万");
    }

    #[test]
    fn danmaku_build_scales_keeps_source_font_size() {
        // 10 条同文本 → pakku 倍率 ln10/ln5=1.4307 → ceil(25×1.4307)=36
        let raw: Vec<Danmaku> = (0..10).map(|i| dm(i * 100, "666")).collect();
        let (timeline, stats) = danmaku_build(&raw, Some(&MergeParams::default())).unwrap();
        assert_eq!(stats.after, 1);
        let item = &timeline.items()[0];
        assert_eq!(item.text, "₍₁₀₎666");
        assert_eq!(item.font_size, 36.0);

        // 门槛内（pakku 默认 5）：3 条**不放大**也不缩小——倍率 1.0 → 源字号原样
        let small = vec![dm(0, "666"), dm(100, "666"), dm(200, "666")];
        let (t2, _) = danmaku_build(&small, Some(&MergeParams::default())).unwrap();
        assert_eq!(t2.items()[0].font_size, 25.0);
        assert_eq!(t2.items()[0].text, "₍₃₎666", "门槛内仍要标条数");

        // 门槛调到 2：3 条仍不缩小（ln3/ln5 ≈ 0.68 < 1，被引擎的 1.0 截断），
        // 但 10 条照常放大 —— 门槛只决定"从第几条开始放大"
        let eager = MergeParams {
            enlarge_threshold: 2,
            ..Default::default()
        };
        let (t2b, _) = danmaku_build(&small, Some(&eager)).unwrap();
        assert_eq!(t2b.items()[0].font_size, 25.0);
        let (t2c, _) = danmaku_build(&raw, Some(&eager)).unwrap();
        assert_eq!(t2c.items()[0].font_size, 36.0);

        // 放大开关关闭 → 倍率 1.0 → 源字号原样
        let mut off = MergeParams::default();
        off.enlarge = false;
        let (t3, _) = danmaku_build(&raw, Some(&off)).unwrap();
        assert_eq!(t3.items()[0].font_size, 25.0);
        // 条数标记与放大无关：关掉放大也照样标（"合并了多少"仍要看得见）
        assert_eq!(t3.items()[0].text, "₍₁₀₎666");
    }

    #[test]
    fn merged_item_marks_follow_pakku_style_and_position() {
        let raw: Vec<Danmaku> = (0..6).map(|i| dm(i * 100, "666")).collect();
        let mut p = MergeParams::default();

        // pakku 的另一种形式 + 后缀
        p.mark_style = CountMarkStyle::Bracketed;
        p.mark_position = CountMarkPosition::Suffix;
        let (t, _) = danmaku_build(&raw, Some(&p)).unwrap();
        assert_eq!(t.items()[0].text, "666[x6]");

        // 关掉标记：条数统计照旧，只是不写进文本
        p.mark_position = CountMarkPosition::Off;
        let (t2, stats2) = danmaku_build(&raw, Some(&p)).unwrap();
        assert_eq!(t2.items()[0].text, "666");
        assert_eq!(stats2.after, 1, "标记关掉不影响合并本身");

        // 标记门槛：count 不超过门槛就不加标记（默认 1 ⇒ 合并 2 条就标）
        let mut strict = MergeParams::default();
        strict.mark_threshold = 5;
        let six = (0..6).map(|i| dm(i * 100, "666")).collect::<Vec<_>>();
        let (t3, _) = danmaku_build(&six, Some(&strict)).unwrap();
        assert_eq!(t3.items()[0].text, "₍₆₎666", "6 > 5 仍要标");
        let four = (0..4).map(|i| dm(i * 100, "666")).collect::<Vec<_>>();
        let (t4, _) = danmaku_build(&four, Some(&strict)).unwrap();
        assert_eq!(t4.items()[0].text, "666", "4 <= 5 不标");
    }

    #[test]
    fn merged_item_keeps_elevated_mode_from_cluster() {
        // 模式提升要有可观察差异，必须同时打开 cross_mode：默认 false 时
        // 顶部/底部与滚动分属不同桶，压根不会进同一个簇（引擎测试
        // `mode_elevation_needs_cross_mode_to_do_anything` 钉住了这一点）。
        let cross = MergeParams {
            cross_mode: true,
            ..Default::default()
        };
        // 代表位置（20% 位 = 索引 0）是滚动那条，簇内含底部 → 提升为底部
        let mut bottom = dm(100, "666");
        bottom.mode = 4;
        let raw = vec![dm(0, "666"), bottom, dm(200, "666")];
        let (t_on, _) = danmaku_build(&raw, Some(&cross)).unwrap();
        assert_eq!(t_on.items().len(), 1);
        assert_eq!(t_on.items()[0].mode, DanmakuMode::Bottom);

        // 关掉提升 → 代表保持自己那条的模式（滚动）
        let no_elev = MergeParams {
            cross_mode: true,
            mode_elevation: false,
            ..Default::default()
        };
        let (t_off, _) = danmaku_build(&raw, Some(&no_elev)).unwrap();
        assert_eq!(t_off.items()[0].mode, DanmakuMode::Scroll);
    }

    #[test]
    fn danmaku_build_without_merge_passes_every_item_through() {
        let raw = vec![dm(1000, "哈哈哈哈"), dm(1500, "哈哈哈哈")];
        let (timeline, stats) = danmaku_build(&raw, None).unwrap();
        assert_eq!(stats.after, 2);
        assert!(!stats.enabled);
        assert_eq!(timeline.items()[0].text, "哈哈哈哈");
        assert_eq!(timeline.items()[0].font_size, 25.0);
    }

    // ---- 发送者元数据：从 API 层一路带到播放内核 ----
    //
    // 内核（Erika）的用户级屏蔽规则就认 `DanmakuItem` 上的三个字段
    // （`<标识>` 比较 `user_id`、`[用户名]` 匹配 `user_name` 子串、`level:`
    // 看 `user_level`，见 Erika `danmaku/rules.rs:360-374`）；宿主这两条路径
    // （合并 / 未合并）都得把值送到，规则才会真正生效。

    #[test]
    fn danmaku_build_carries_sender_metadata_to_the_kernel() {
        // ① 未合并路径（用户关掉合并）逐条透传：三个字段原样落到内核条目上
        let raw = vec![dm_from(1_000, "前排", "f11e5b6c-abc", "甲", 6)];
        let (timeline, _) = danmaku_build(&raw, None).unwrap();
        let item = &timeline.items()[0];
        assert_eq!(item.user_id, "f11e5b6c-abc");
        assert_eq!(item.user_name, "甲");
        assert_eq!(item.user_level, 6);

        // ② 合并路径：三条同文本、不同发送者合成一条，身份取**代表位置**
        //    （默认 20% 位 = 索引 0）那条自己的，不跨条目混合
        let raw = vec![
            dm_from(1_000, "哈哈哈哈", "hash-a", "甲", 5),
            dm_from(2_000, "哈哈哈哈。", "hash-b", "乙", 6),
            dm_from(3_000, "哈哈哈哈", "hash-c", "丙", 3),
        ];
        let (timeline, stats) = danmaku_build(&raw, Some(&MergeParams::default())).unwrap();
        assert_eq!(stats.after, 1);
        assert_eq!(stats.max_count, 3);
        let item = &timeline.items()[0];
        assert_eq!(item.user_id, "hash-a");
        assert_eq!(item.user_name, "甲");
        assert_eq!(item.user_level, 5);
        // 合并只改写文本（条数标记），不得因此动身份
        assert_eq!(item.text, "₍₃₎哈哈哈哈");
    }

    #[test]
    fn danmaku_build_keeps_unknown_sender_fields_empty() {
        // 来源不提供时（点播 XML 没有用户名、没有等级，见 `raw_from_xml`）
        // 必须如实落成空串/0 —— 内核据此**跳过**对应规则；**不得**拿别的字段
        // 冒充，也不得从同簇的其他条目借一个（借了就是冒充发送者）。
        let raw = vec![
            dm_from(1_000, "哈哈哈哈", "hash-a", "", 0),
            dm_from(2_000, "哈哈哈哈。", "hash-b", "乙", 6),
            dm_from(3_000, "哈哈哈哈", "hash-c", "丙", 3),
        ];
        // 合并路径：代表是索引 0 那条（只有 hash，没有用户名/等级）
        let (merged, _) = danmaku_build(&raw, Some(&MergeParams::default())).unwrap();
        let item = &merged.items()[0];
        assert_eq!(item.user_id, "hash-a");
        assert!(item.user_name.is_empty(), "不得借同簇「乙」的用户名");
        assert_ne!(item.user_level, 6, "不得借同簇「乙」的等级");
        assert_eq!(item.user_level, 0);

        // 未合并路径：完全未知的条目三个字段全空/0
        let unknown = vec![dm(1_000, "哈哈哈哈"), dm(2_000, "前排")];
        let (plain, _) = danmaku_build(&unknown, None).unwrap();
        for item in plain.items() {
            assert_eq!(item.user_id, "");
            assert_eq!(item.user_name, "");
            assert_eq!(item.user_level, 0);
        }
    }

    #[test]
    fn raw_from_xml_takes_the_hash_and_leaves_name_level_unknown() {
        // 走 bpi-rs 真实的 `p` 属性解析（`parse_p`），而不是手搓 `meta`：
        // 钉住"user_id 来自第 7 段"这一事实。
        let mut xml_item = danmaku_xml::Danmaku {
            content: "哈哈哈哈".to_string(),
            // 时间、模式、字号、颜色、发送时间戳、弹幕池、用户 hash、dmid、第 9 段
            p_value: "1.50000,1,25,16777215,1606037087,0,f11e5b6c-abc,41363655793049605,10"
                .to_string(),
            meta: None,
        };
        xml_item.parse_p().unwrap();
        let d = raw_from_xml(xml_item).expect("p 属性完整 → 应有 meta");
        assert_eq!(d.user_id, "f11e5b6c-abc", "user_id 必须来自 p 第 7 段");
        assert!(d.user_name.is_empty(), "XML 的 p 里没有用户名");
        assert_eq!(
            d.user_level, 0,
            "第 9 段（10，超出 B 站 Lv0-6 范围）不是发送者等级，不得冒充"
        );
        // 顺带钉住这次改动没碰其它字段的搬运
        assert_eq!(d.progress_ms, 1_500);
        assert_eq!(d.id, 41_363_655_793_049_605);
        assert_eq!(d.mode, 1);
        assert_eq!(d.color, 16_777_215);
        assert_eq!(d.content, "哈哈哈哈");

        // `meta` 缺失（`p` 不足 9 段的坏行）→ 整条丢弃，不产出半条弹幕
        assert!(
            raw_from_xml(danmaku_xml::Danmaku {
                content: "坏了".to_string(),
                p_value: "1,1,25".to_string(),
                meta: None,
            })
            .is_none()
        );
    }

    #[test]
    fn merge_param_summary_hides_disabled_cosine_level() {
        let mut p = MergeParams::default();
        p.max_cosine = 101; // >100 = 关闭该级判定
        assert!(describe_params(&p).contains("余弦 关"));
        // 关掉合并时摘要不列任何数字（那些参数根本没参与计算）
        let mut s = DanmakuMergeSettings::default();
        s.enabled = false;
        assert_eq!(s.describe(), "未启用");
    }

    #[test]
    fn aid_to_bvid_matches_real_pairs() {
        // 真实对照：aid=2 是 B 站现存最早的视频之一，bvid 经 B 站页面核验
        assert_eq!(aid_to_bvid(2), "BV1xx411c7mD");
        // 另一对真实视频（bvid 页面 200 核验 + bv2av 反算一致）
        assert_eq!(aid_to_bvid(80_433_022), "BV1GJ411x7h7");
    }

    #[test]
    fn pcdn_host_detection() {
        // 官方 mirror → Mirror；区域节点（cn-*）→ Official 非 PCDN
        assert_eq!(
            classify_source("https://upos-sz-mirrorali.bilivideo.com/upgcxcode/00/xx/v.m4s?e=1"),
            SourceClass::Mirror
        );
        assert_eq!(
            classify_source("https://cn-sh-fx-017-012.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Official
        );
        // 油猴「屏蔽视频pcdn地址」明确屏蔽的两类：mcdn / edge.* 杂牌域名
        assert_eq!(
            classify_source(
                "https://xy221x191x8x123.mcdn.bilivideo.com:4483/upgcxcode/00/xx/v.m4s"
            ),
            SourceClass::Pcdn
        );
        assert_eq!(
            classify_source(
                "https://b-baaa1fw9am30r3c4bcjn1j3j7sxb.edge.mountaintoys.cn:4483/upgcxcode/00/xx/v.m4s"
            ),
            SourceClass::Pcdn
        );
        // 扩充特征：p2p 节点 / 非标端口 / os=mcdn 参数
        assert_eq!(
            classify_source("https://upos-sz-p2pfast.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        assert_eq!(
            classify_source("https://182.44.11.5:4483/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        assert_eq!(
            classify_source(
                "https://upos-sz-mirrorali.bilivideo.com/upgcxcode/00/xx/v.m4s?os=mcdn&e=1"
            ),
            SourceClass::Pcdn
        );
        // bilibili-accelerator 黑名单：裸 P2P 厂商子域（无 edge. 前缀、标准端口）
        assert_eq!(
            classify_source(
                "https://b-9f3k2.mountaintoys.cn/upgcxcode/00/xx/v.m4s"
            ),
            SourceClass::Pcdn
        );
        assert_eq!(
            classify_source("https://cdn7.szbdyd.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        // 伪装官方 mirror 的 P2P host（bilibili.com 域名但实为 P2P）
        assert_eq!(
            classify_source("https://upos-sz-mirror14b.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        // 302 家宽 P2P 跳转节点
        assert_eq!(
            classify_source("https://upos-sz-mirror302b.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        // 裸 IP host（mcdn 调度，标准端口无端口标注）
        assert_eq!(
            classify_source("https://182.44.11.5/upgcxcode/00/xx/v.m4s"),
            SourceClass::Pcdn
        );
        // 正常官方 mirror 不被误伤（域名含 b/数字组合不受 302/后缀规则影响）
        assert_eq!(
            classify_source("https://upos-sz-mirror08h.bilivideo.com/upgcxcode/00/xx/v.m4s"),
            SourceClass::Mirror
        );
    }

    #[test]
    fn tf_direct_uses_official_proxy() {
        // TF 直链（/v1/resource/）：镜像域名不服务该路径 → 任何模式都走
        // 官方代理转发（PiliPlus _proxyTf 同款）
        let tf = "https://182.44.11.5:4483/v1/resource/xx?e=1";
        let out = finish_video_url_with(tf, Some("upos-sz-mirror08h.bilivideo.com"), false);
        assert!(out.starts_with("https://proxy-tf-all-ws.bilivideo.com/?url="));
        assert!(out.contains("%2Fv1%2Fresource%2F"));
        // 音频同样走代理
        let out = finish_audio_url(tf);
        assert!(out.starts_with("https://proxy-tf-all-ws.bilivideo.com/?url="));
    }

    #[test]
    fn replace_mirror_host_rewrites_upgcxcode_and_clears_port() {
        let out = replace_mirror_host(
            "https://b-xxx.edge.mountaintoys.cn:4483/upgcxcode/00/xx/v.m4s?e=1&bw=84445",
            PCDN_FALLBACK_MIRROR,
        );
        assert!(out.starts_with(&format!("https://{PCDN_FALLBACK_MIRROR}/upgcxcode/")));
        assert!(!out.contains(":4483"));
        assert!(!out.contains("bw="));
        // TF 直链（/v1/resource/）不可替换：镜像域名不服务该路径，原样返回
        let tf = "https://182.44.11.5:4483/v1/resource/xx";
        assert_eq!(replace_mirror_host(tf, PCDN_FALLBACK_MIRROR), strip_bw(tf));
    }

    #[test]
    fn pick_audio_url_avoids_pcdn() {
        // 全候选皆 PCDN：兜底强制替换镜像 host（绝不 PCDN）
        let all_pcdn =
            vec!["https://b-xxx.edge.mountaintoys.cn:4483/upgcxcode/00/xx/a.m4s?e=1".to_string()];
        let out = pick_audio_url(&all_pcdn).unwrap();
        assert!(out.starts_with(&format!("https://{PCDN_FALLBACK_MIRROR}/")));
        // 有官方 mirror 候选时优先 mirror，且原样保留（音频不走镜像替换）
        let mixed = vec![
            "https://b-xxx.edge.mountaintoys.cn:4483/upgcxcode/00/xx/a.m4s".to_string(),
            "https://upos-sz-mirrorzos.bilivideo.com/upgcxcode/00/xx/a.m4s".to_string(),
        ];
        let out = pick_audio_url(&mixed).unwrap();
        assert!(out.starts_with("https://upos-sz-mirrorzos.bilivideo.com/"));
    }
}

/// 分类搜索：按 `kind` 路由到对应 bpi-rs 分类接口，统一映射为 `CategorySearchItem`
/// （分类 tab 切换时结果区一致渲染）。返回 (结果列表, 总结果数)，`page` 从 1 起。
///
/// 整个函数体包在 [`risk_control::guarded`] 里：搜索是 B 站风控命中率最高的接口
/// （`v_voucher` 伪装成功就首发于这里）。包在**外层**而不是逐个分支包，是因为
/// 六个分类分支共用同一套恢复策略——在分支里各写一遍，漏一个就等于那个 tab 静默
/// 失效，而用户完全看不出差别。
pub fn search_by_kind(
    kind: SearchKind,
    keyword: &str,
    page: u32,
) -> Result<(Vec<CategorySearchItem>, u64), String> {
    let service = Service::get();
    // `guarded` 是 async 的：这里在 `block_on` **外面**包一层，而不是把 `block_on`
    // 塞进闭包里。反过来（`guarded(|| service.block_on(..))`）会让 async 退避在
    // 同步阻塞的线程上空转，白白浪费一个 worker。
    service.block_on(super::risk_control::guarded("search", || async {
        match kind {
            SearchKind::Video => {
                let params = SearchVideoParams::new(keyword)
                    ?
                    .with_page(page)
                    ?;
                let data = service
                    .client()
                    .search()
                    .video(params)
                    .await
                    ?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|v| CategorySearchItem {
                        kind: SearchKind::Video,
                        title: strip_html(&v.title),
                        cover: v.pic,
                        desc: String::new(),
                        bvid: Some(v.bvid),
                        mid: Some(v.mid as i64),
                        room_id: None,
                        season_id: None,
                        cvid: None,
                        up_name: v.author,
                        duration_secs: parse_duration_clock(&v.duration),
                        view: v.play,
                        danmaku: v.danmaku,
                        pubdate_secs: v.pubdate,
                        score: None,
                        areas: String::new(),
                        styles: String::new(),
                        badge: String::new(),
                        online: 0,
                        fans: 0,
                        videos_count: 0,
                        live_status: 0,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::Bangumi => {
                let params = SearchBangumiParams::new(keyword)
                    ?
                    .with_page(page)
                    ?;
                let data = service
                    .client()
                    .search()
                    .bangumi(params)
                    .await
                    ?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|b| CategorySearchItem {
                        kind: SearchKind::Bangumi,
                        title: strip_html(&b.title),
                        cover: b.cover,
                        desc: b.desc,
                        bvid: None,
                        mid: None,
                        room_id: None,
                        // 番剧：season_id 是详情窗口的唯一入口（`pgc/view/web/season`）。
                        // 搜索结果里它就是 PGC 季 ID，`max(0)` 挡接口偶发的负值。
                        season_id: Some(b.season_id.max(0) as u64),
                        cvid: None,
                        up_name: b.staff,
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: b.pubtime.max(0) as u64,
                        score: Some(b.media_score.score),
                        areas: b.areas,
                        styles: b.styles,
                        badge: b.index_show,
                        online: 0,
                        fans: 0,
                        videos_count: 0,
                        live_status: 0,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::Movie => {
                let params = SearchMovieParams::new(keyword)
                    ?
                    .with_page(page)
                    ?;
                let data = service
                    .client()
                    .search()
                    .movie(params)
                    .await
                    ?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|m| CategorySearchItem {
                        kind: SearchKind::Movie,
                        title: strip_html(&m.title),
                        cover: m.cover,
                        desc: m.desc,
                        bvid: None,
                        mid: None,
                        room_id: None,
                        // 影视（电影/纪录片/国创/电视剧）：与番剧同一个 PGC 详情接口
                        season_id: Some(m.season_id.max(0) as u64),
                        cvid: None,
                        up_name: m.staff,
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: m.pubtime.max(0) as u64,
                        score: Some(m.media_score.score),
                        areas: m.areas,
                        styles: m.styles,
                        badge: m.index_show,
                        online: 0,
                        fans: 0,
                        videos_count: 0,
                        live_status: 0,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::Live => {
                let params = SearchLiveRoomParams::new(keyword)
                    ?
                    .with_page(page)
                    ?;
                let data = service
                    .client()
                    .search()
                    .live_room(params)
                    .await
                    ?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|r| CategorySearchItem {
                        kind: SearchKind::Live,
                        title: strip_html(&r.title),
                        cover: r.cover,
                        desc: r.cate_name.clone(),
                        bvid: None,
                        mid: Some(r.uid),
                        room_id: Some(r.roomid.max(0) as u64),
                        season_id: None,
                        cvid: None,
                        up_name: r.uname,
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: 0,
                        score: None,
                        areas: r.cate_name,
                        styles: String::new(),
                        badge: String::new(),
                        online: r.online,
                        fans: r.attentions,
                        videos_count: 0,
                        live_status: r.live_status,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::User => {
                let params = SearchBiliUserParams::new(keyword)
                    ?
                    .with_page(page)
                    ?;
                let data = service
                    .client()
                    .search()
                    .bili_user(params)
                    .await
                    ?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|u| CategorySearchItem {
                        kind: SearchKind::User,
                        title: strip_html(&u.uname),
                        cover: u.upic,
                        desc: u.usign,
                        bvid: None,
                        mid: Some(u.mid),
                        room_id: Some(u.room_id.max(0) as u64),
                        season_id: None,
                        cvid: None,
                        up_name: String::new(),
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: 0,
                        score: None,
                        areas: String::new(),
                        styles: String::new(),
                        badge: String::new(),
                        online: 0,
                        fans: u.fans,
                        videos_count: u.videos,
                        live_status: u.is_live,
                        like: 0,
                        reply: 0,
                    })
                    .collect();
                Ok((items, total))
            }
            SearchKind::Article => {
                let params = SearchArticleParams::new(keyword)
                    ?
                    .with_page(page)
                    ?;
                let data = service
                    .client()
                    .search()
                    .article(params)
                    .await
                    ?;
                let total = data.num_results.max(0) as u64;
                let items = data
                    .result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|a| CategorySearchItem {
                        kind: SearchKind::Article,
                        title: strip_html(&a.title),
                        cover: a.image_urls.into_iter().next().unwrap_or_default(),
                        desc: a.desc,
                        bvid: None,
                        mid: Some(a.mid),
                        room_id: None,
                        season_id: None,
                        // 专栏：`Article.id` 即 cvid（阅读窗口的唯一入口）
                        cvid: Some(a.id),
                        up_name: String::new(),
                        duration_secs: 0,
                        view: 0,
                        danmaku: 0,
                        pubdate_secs: a.pub_time.max(0) as u64,
                        score: None,
                        areas: String::new(),
                        styles: String::new(),
                        badge: a.category_name,
                        online: 0,
                        fans: 0,
                        videos_count: 0,
                        live_status: 0,
                        like: a.like,
                        reply: a.reply,
                    })
                    .collect();
                Ok((items, total))
            }
        }
    }))
    .map_err(|e| super::friendly(&e, "搜索失败"))
}

/// 热搜词榜：返回 (热搜词, 热度) 列表。
pub fn search_hotwords() -> Result<Vec<(String, u64)>, String> {
    let service = Service::get();
    service.block_on(async {
        let data = service
            .client()
            .search()
            .hotwords()
            .await
            .map_err(|e| e.to_string())?;
        Ok(data
            .list
            .into_iter()
            .map(|h| (h.show_name, h.heat_score))
            .collect())
    })
}

/// `video_detail_inner` 返回的 `String` 错误是否值得重试。
///
/// 为什么需要这个判定：旧实现对 `Ok(Err(_))` **无条件**重试 3 次，每次 12s
/// 超时 + 1s backoff。对**永久性**错误（视频不存在 -404、无权限 -403、
/// 等级不足 -650、风控 -412/-352）来说，重试不可能成功，用户却要干等
/// 最坏 12×3+1×2 ≈ 38 秒才拿到"视频不存在"——比直接报错糟糕得多。
///
/// 内层错误已经被转成中文串（`video_detail_inner` 内部 `map_err` 掉了
/// `BpiError` 的具体类型），所以这里按**转写措辞**回判。措辞由
/// [`super::friendly`] 单点产生，判据集中在本函数，两处一起改才不会漂。
///
/// 反过来的口径也要守住：**未识别**的错误一律**不重试**。宁可少重试（用户
/// 立刻看到原因、可以手动再点一次），也不要多等 38 秒才看到同一个错误。
fn is_retryable_detail_error(msg: &str) -> bool {
    // 只有"这次不行、下次可能行"的种类：
    //   · 网络异常 —— ErrorCategory::Network / transport 层失败（DNS 抖动、
    //     握手失败），正是注释里说的那个场景；
    //   · 整体超时 —— 12s 没返回，多半是链路慢，重试有意义。
    //
    // **刻意不包含"请求失败 (code=N)"**（未识别错误的兜底措辞）：那个码很可能
    // 本身就是永久错误，只是 bpi-rs 没归类。分不清就不重试——用户立刻拿到
    // 具体错误码，比干等 38 秒好。
    const RETRYABLE: [&str; 2] = ["网络异常", "视频信息获取超时"];
    RETRYABLE.iter().any(|m| msg.contains(m))
}

/// 拉取视频详情（标题/UP主/统计/分P/简介/相关视频/播放地址）
/// 视频详情（含按偏好画质请求播放地址）。
///
/// `prefer_qn`：偏好画质代号（playback_pref）。PiliPlus `defaultVideoQa`
/// 同款策略——playurl **直接按偏好档请求**（服务端按账号权限/片源自动降级，
/// 返回 actual_qn 即实际生效档），一次选定不做二次切换。
pub fn video_detail(bvid: &str, prefer_qn: u64) -> Result<VideoDetailModel, String> {
    let service = Service::get();
    // **整体超时兜底 + 传输层失败自动重试**（2026-09-01：用户实测 DNS 抖动
    // / TCP 握手失败常是临时性的，单次直接"加载失败"误报多——bpi-rs 的
    // reqwest 客户端默认无超时无重试）。最多 3 次尝试，每次 12s 超时。
    // 只有可重试的错误才继续下一轮（见 is_retryable_detail_error）。
    const MAX_ATTEMPTS: u32 = 3;
    const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(12);
    const RETRY_BACKOFF: Duration = Duration::from_secs(1);
    for attempt in 1..=MAX_ATTEMPTS {
        let result = service.block_on(async {
            timeout(ATTEMPT_TIMEOUT, async {
                video_detail_inner(service, bvid, prefer_qn).await
            })
            .await
        });
        match result {
            Ok(Ok(model)) => return Ok(model),
            Ok(Err(e)) => {
                diag(format!(
                    "[detail] 失败 第{}次 bvid={bvid}: {e}",
                    attempt
                ));
                // 永久性错误（不存在/无权限/需登录/风控）：立刻返回，不重试
                if !is_retryable_detail_error(&e) {
                    diag(format!(
                        "[detail] 判定为不可重试错误，跳过剩余 {attempt}/{MAX_ATTEMPTS} 次尝试: bvid={bvid}"
                    ));
                    return Err(e);
                }
                if attempt < MAX_ATTEMPTS {
                    // ⚠️ **`sleep` 必须放进 `block_on` 的 async 块里**。
                    //
                    // `tokio::time::sleep(...)` 在**创建** `Sleep` 对象的那一刻就要
                    // `Handle::current()`；当作参数写在外面求值，等于在**调用线程**上
                    // 创建它——而调用方 `player.rs` 的 `load_detail` 跑在 reactor 的
                    // 后台线程池（`cx.spawn_background`）里，**没有 Tokio runtime**，
                    // 于是直接 panic（用户 2026-09-14 实测的"播放中转圈卡死闪退"）：
                    //   `panicked at src\api\video.rs:656:
                    //    there is no reactor running, must be called from the
                    //    context of a Tokio 1.x runtime`
                    // 放进 async 块之后，`Sleep` 在 `block_on` 建好的 runtime 里创建。
                    //
                    // 顺带更正旧注释的一处错误：`Service::block_on` 会**阻塞当前线程**
                    // 直到 future 完成，"不占调用线程"并不成立（它省掉的只是"另起一个
                    // runtime"）。它确实比 `std::thread::sleep` 好在：这个 future 由
                    // runtime 驱动，中途可以被丢弃。
                    service.block_on(async { sleep(RETRY_BACKOFF).await });
                    continue;
                }
                return Err(e);
            }
            Err(_) => {
                diag(format!(
                    "[detail] 整体超时 第{}次 bvid={bvid}（12s）",
                    attempt
                ));
                if attempt < MAX_ATTEMPTS {
                    // 同上：必须包在 async 块里，否则 panic
                    service.block_on(async { sleep(RETRY_BACKOFF).await });
                    continue;
                }
                return Err("视频信息获取超时，请检查网络后重试".to_string());
            }
        }
    }
    unreachable!()
}

async fn video_detail_inner(
    service: &Service,
    bvid: &str,
    prefer_qn: u64,
) -> Result<VideoDetailModel, String> {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        diag(format!("[detail] view 开始 bvid={}", bvid.as_str()));
        let view = service
            .client()
            .video()
            .view(VideoViewParams::from_bvid(bvid.clone()))
            .await
            // 必须走 friendly，不能 `e.to_string()`：外层重试判定
            // （is_retryable_detail_error）是按**转写措辞**匹配的，
            // 透传的 `API错误 [-404]: ...` 既匹配不上"网络异常"，也会把
            // 网络抖动误判成不可重试。同时用户看到的也是中文原因而非技术串。
            .map_err(|e| super::friendly(&e, "视频详情加载失败"))?;
        diag(format!(
            "[detail] view 完成 bvid={} aid={} cid={}",
            bvid.as_str(),
            view.aid,
            view.cid
        ));

        let aid = view.aid;
        let cid = view.cid;

        // ⚠️ UP 名片与标签**已并入下面的六路并发**（2026-10-24 性能专项）。
        // 这两段原来夹在 `view` 与四路并发之间**串行**执行，等于多等两个网络往返：
        // 它们都是"失败只记日志、不阻断"的附带信息，没有任何理由挡住 play_url。

        let pages = view
            .pages
            .iter()
            .map(|p| PageModel {
                cid: p.cid.get(),
                index: p.page,
                title: p.part.clone(),
                duration_secs: p.duration,
            })
            .collect::<Vec<_>>();

        // 并行拉取剩余六路：简介 / 相关 / 播放地址 / 在线人数 / UP 名片 / 标签。
        //
        // 原实现 5 接口全串行——网络差时总耗时 = 各接口之和（可达数十秒），
        // 播放页"正在加载视频"全屏转圈等很久的根因。改成 view 先行 + 其余并发，
        // 总耗时 ≈ view + 最慢单接口。
        //
        // ⚠️ **2026-10-24 性能专项：up 名片与标签也并进来了**（原来这两路夹在
        // view 与四条并发之间**串行**执行，等于白等两个 RTT）。它们本来就都是
        // "失败只记日志、不阻断" 的附带信息（见下方各自的注释），完全可以和
        // 其余四路平级——所以并发组从 4 路变 6 路，打开播放页少等两次往返。
        //
        // open 依赖 detail 的 play_url，detail 尽快就绪即尽快 open（预载/播放）。
        let bvid_ps = bvid.clone();
        let bvid_ol = bvid.clone();
        let bvid_tag = bvid.clone();
        let cid_ol = cid;
        let owner_mid = view.owner.mid;
        diag("[detail] 六路并发开始（desc/related/play_url/online/upcard/tags）");
        let (desc, related, (play_stream, qualities), online, up_card, tags) = tokio::join!(
            // 视频简介（锦上添花，失败空串）
            async {
                service
                    .client()
                    .video()
                    .desc(VideoDescParams::from_aid(aid))
                    .await
                    .unwrap_or_default()
            },
            // 相关视频（失败空列表）
            async {
                service
                    .client()
                    .video()
                    .related_videos(VideoRelatedParams::from_aid(aid))
                    .await
                    .map(|list| {
                        list.into_iter()
                            .map(|r| RelatedItem {
                                aid: r.aid,
                                bvid: r.bvid,
                                title: r.title,
                                cover: r.pic,
                                duration_secs: r.duration,
                                up_name: r.owner.name,
                                view: r.stat.view,
                                danmaku: r.stat.danmaku,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            },
            // 播放地址（第一 P，DASH 双流优先 + MP4 兜底）。
            // **按偏好画质请求**（PiliPlus defaultVideoQa 策略）：服务端按
            // 权限/片源自动降级，actual_qn 即实际生效档——一次选定，不做
            // "先拉最高档再降"的二次切换（每次切档 = 重开流 = 跳回开头）。
            // qualities 列表完整返回，画质选择器仍可手动换档。
            async {
                if let Some(first) = pages.first() {
                    fetch_play_stream(
                        service,
                        &bvid_ps,
                        first.cid,
                        resolve_request_qn(prefer_qn).max(16),
                        None,
                    )
                    .await
                } else {
                    Default::default()
                }
            },
            // 实时在线观看人数（x/player/online/total，匿名接口）。在线人数是
            // 展示锦上添花，接口失败静默降级为 0，不阻塞视频详情。
            async {
                service
                    .client()
                    .video()
                    .online_total(VideoOnlineTotalParams::from_bvid(bvid_ol, cid_ol))
                    .await
                    .map(|d| d.total.parse::<u64>().unwrap_or(0))
                    .unwrap_or(0)
            },
            // UP 公开名片（粉丝数 / 投稿数）：`x/web-interface/card?mid=` 是**公开**
            // 端点，一次调用两个数都有。
            //
            // "失败只记日志"：UP 名下那行小字是补充信息，不值得为它重试或拖挂。
            // B 站对高频匿名访问这个端点有限流，真被限了就是这行不显示，功能
            // 其余部分完全不受影响。
            async {
                match service
                    .client()
                    .user()
                    // `view.owner.mid` 已经是 bpi-rs 的 `Mid` 新类型（bili-rs 别处用
                    // `.get()` 取裸 u64），这里直接传，不要再包一层。
                    .card(UserCardParams::new(owner_mid))
                    .await
                {
                    Ok(c) => Some(UpCardModel {
                        follower: c.follower,
                        archive_count: c.archive_count,
                    }),
                    Err(e) => {
                        diag(format!("[detail] UP 名片加载失败（忽略）: {e}"));
                        None
                    }
                }
            },
            // 标签：详情主接口 `view` **不返回**标签列表，要单独一次
            // `x/web-interface/view/detail/tag`。
            //
            // **失败只记日志、不外传**：标签是信息区的锦上添花，为它把整个详情页
            // 拖挂（连标题/UP/进度都看不到）不划算。空列表时渲染层整段跳过。
            async {
                match service
                    .client()
                    .video()
                    .tags(VideoTagsParams::from_bvid(bvid_tag))
                    .await
                {
                    Ok(list) => list
                        .into_iter()
                        .map(|t| VideoTagModel {
                            name: t.tag_name,
                            kind: t.tag_type,
                        })
                        .filter(|t| !t.name.trim().is_empty())
                        .collect(),
                    Err(e) => {
                        diag(format!("[detail] 标签加载失败（忽略）: {e}"));
                        Vec::new()
                    }
                }
            },
        );
        diag(format!(
            "[detail] 四路并发完成 bvid={} play_error={:?} dash_v={} dash_a={}",
            bvid.as_str(),
            play_stream.error,
            play_stream.dash_video.is_some(),
            play_stream.dash_audio.is_some()
        ));

        // 账号最高可用画质：accept_quality 首项（服务端按权限过滤后的
        // 全量档位列表，高→低）。**不能再用 actual_qn**——按偏好请求后
        // actual=偏好档而非账号上限，画质菜单靠它屏蔽会员专属档位。
        let max_available_qn = qualities
            .first()
            .map(|(q, _)| *q)
            .unwrap_or(play_stream.actual_qn);
        // 服务端进度（B站「看到一半」，跨设备续播）：历史接口查本 bvid 的
        // 最近进度（未登录/无记录/进度 ≤10s → None）。+1 次轻量请求换
        // 跨设备续播；本地进度与此值取 max 后作为续播位置。
        //
        // **未登录直接跳过**：`history_list` 需要 SESSDATA/csrf，未登录时这次
        // 请求 100% 失败（`.ok()?` 把错误吞掉），却要先付一个完整 RTT + 解析
        // 20 条历史的代价——而且它在外层重试循环里，最坏白付 3 次。
        // 游客是这个客户端最常见的状态（不登录也能看视频），所以这条"必败
        // 请求"的命中率很高，值得在发请求之前就判掉。
        let server_progress_secs = async {
            if !is_logged_in() {
                return None;
            }
            let params = HistoryListParams::new().with_page_size(20).ok()?;
            let data = service
                .client()
                .historytoview()
                .history_list(params)
                .await
                .ok()?;
            data.list
                .into_iter()
            .find(|i| i.history.bvid.as_deref() == Some(view.bvid.as_str()) && i.progress > 10)
                .map(|i| i.progress as u64)
        }
        .await;
        Ok(VideoDetailModel {
            server_progress_secs,
            bvid: view.bvid.as_str().to_string(),
            aid: aid.get(),
            cid: cid.get(),
            current_cid: cid.get(),
            title: view.title,
            cover: view.pic,
            desc,
            up_name: view.owner.name,
            up_mid: view.owner.mid.get(),
            up_face: view.owner.face,
            view: view.stat.view,
            danmaku: view.stat.danmaku,
            like: view.stat.like,
            coin: view.stat.coin,
            favorite: view.stat.favorite.unwrap_or(0),
            share: view.stat.share,
            pubdate: view.pubdate,
            online,
            reply: view.stat.reply.max(0) as u64,
            up_card,
            tags,
            pages,
            related,
            collection: view.ugc_season.map(|s| VideoCollectionModel {
                id: s.id,
                title: s.title,
                cover: s.cover,
                videos: s
                    .sections
                    .iter()
                    .flat_map(|sec| sec.episodes.iter())
                    .map(|e| CollectionVideoModel {
                        bvid: e.bvid.as_str().to_string(),
                        title: e.arc.as_ref().map(|a| a.title.clone()).unwrap_or_else(|| e.title.clone()),
                        cover: e.arc.as_ref().map(|a| a.pic.clone()).unwrap_or_default(),
                        duration_secs: e.arc.as_ref().map(|a| a.duration).unwrap_or(0),
                    })
                    .collect(),
            }),
            dash_video_url: play_stream.dash_video,
            dash_audio_url: play_stream.dash_audio,
            alt_video_url: play_stream.alt_video_url,
            alt_audio_url: play_stream.alt_audio_url,
            // ★ 初始取流就在这里（不是任何 `switch_*_request`），所以这三个字段
            // **必须**在此回填。漏了的后果：首屏控制栏「编码」显示「编码 —」
            // 且菜单禁用，直到用户切一次画质/编码才正常（那三条路径都回填）。
            current_codec: play_stream.codec,
            current_codec_name: play_stream.codec_name.clone(),
            current_bandwidth: play_stream.video_bandwidth,
            qualities,
            current_qn: play_stream.actual_qn,
            max_available_qn,
            play_error: play_stream.error,
        // **权威时长必须一起搬**（2026-10-05 补）：这行当年漏了，而它正是
        // 播放器唯一可靠的时长来源。漏掉的后果是首次加载/换片后时长恒为未知
        // → `maximum = 0` → 进度条死在最左、拖不动、显示 `--:--`。
        play_duration_secs: play_stream.duration_secs,
        })
}

/// 字幕轨道项统一抽象（player_info_v2 与 dm_view 两个来源结构一致）
trait SubtitleTrackLike {
    fn id(&self) -> u64;
    fn lan(&self) -> &str;
    fn lan_doc(&self) -> &str;
    fn url(&self) -> &str;
    /// type==1 即 AI 字幕（lan 形如 ai-zh/ai-en）
    fn is_ai(&self) -> bool;
}

impl SubtitleTrackLike for SubtitleItem {
    fn id(&self) -> u64 {
        self.id
    }
    fn lan(&self) -> &str {
        &self.lan
    }
    fn lan_doc(&self) -> &str {
        &self.lan_doc
    }
    fn url(&self) -> &str {
        &self.subtitle_url
    }
    fn is_ai(&self) -> bool {
        self.subtitle_type == 1
    }
}

impl SubtitleTrackLike for DanmakuViewSubtitleItem {
    fn id(&self) -> u64 {
        self.id
    }
    fn lan(&self) -> &str {
        &self.lan
    }
    fn lan_doc(&self) -> &str {
        &self.lan_doc
    }
    fn url(&self) -> &str {
        &self.subtitle_url
    }
    fn is_ai(&self) -> bool {
        self.subtitle_type == 1
    }
}

/// 拉取字幕轨道列表（PiliPlus 式：登录走播放信息接口，未登录回退弹幕 dmView）。
///
/// AI 字幕没有独立接口——它就是字幕列表里 `type==1` 的普通条目（与 CC/普通
/// 字幕同列表返回），`lan_doc` 追加"（AI）"标记区分。
pub fn subtitle_tracks(bvid: &str, cid: u64) -> Result<Vec<SubtitleTrackModel>, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let cid = Cid::new(cid).map_err(|e| e.to_string())?;
        // 优先播放信息接口（登录时 subtitle.subtitles 完整）。
        // 失败不中断——回退分支本来就是为"playinfo 给不出字幕"设计的，
        // 但错误必须留在日志里，不能被 `if let Ok(..)` 静默吞掉。
        let playinfo_tracks = match service
            .client()
            .video()
            .player_info_v2(VideoPlayerInfoParams::from_bvid(bvid.clone(), cid))
            .await
        {
            Ok(info) => info.subtitle.map(|sub| sub.subtitles).unwrap_or_default(),
            Err(e) => {
                diag(format!("[subtitle] playinfo 失败，转 dmView 回退：{e}"));
                Vec::new()
            }
        };
        if !playinfo_tracks.is_empty() {
            let (manual, ai) = split_manual_ai(&playinfo_tracks);
            diag(format!(
                "[subtitle] playinfo 拉取成功：{} 条轨道（人工 {manual} / AI {ai}）",
                playinfo_tracks.len()
            ));
            return Ok(playinfo_tracks.iter().map(to_track).collect());
        }

        // 未登录 / playinfo 无字幕：回退弹幕 dmView 的 subtitle 轨道
        let view = match service
            .client()
            .danmaku()
            .dm_view(DanmakuViewParams::new(1, cid.get()).map_err(|e| e.to_string())?)
            .await
        {
            Ok(view) => view,
            Err(e) => {
                diag(format!(
                    "[subtitle] dmView 拉取失败 bvid={} cid={}：{e}",
                    bvid.as_str(),
                    cid.get()
                ));
                return Err(e.to_string());
            }
        };

        let tracks = view.subtitle.map(|sub| sub.subtitles).unwrap_or_default();
        let (manual, ai) = split_manual_ai(&tracks);
        if tracks.is_empty() {
            diag(format!(
                "[subtitle] dmView 无字幕轨道 bvid={} cid={}（该稿件确实没有字幕）",
                bvid.as_str(),
                cid.get()
            ));
        } else {
            diag(format!(
                "[subtitle] dmView 拉取成功：{} 条轨道（人工 {manual} / AI {ai}）",
                tracks.len()
            ));
        }

        Ok(tracks.iter().map(to_track).collect())
    })
}

/// 按 `type` 拆分轨道计数：人工 = `type != 1`，AI = `type == 1`。
fn split_manual_ai<T: SubtitleTrackLike>(tracks: &[T]) -> (usize, usize) {
    let ai = tracks.iter().filter(|t| t.is_ai()).count();
    (tracks.len() - ai, ai)
}

/// 轨道项 → UI 模型（type==1 即 AI 字幕，lan_doc 追加"（AI）"标记）
fn to_track<T: SubtitleTrackLike>(s: &T) -> SubtitleTrackModel {
    let is_ai = s.is_ai();
    SubtitleTrackModel {
        id: s.id(),
        lan: s.lan().to_string(),
        lan_doc: if is_ai {
            format!("{}（AI）", s.lan_doc())
        } else {
            s.lan_doc().to_string()
        },
        url: s.url().to_string(),
        is_ai,
    }
}

/// 把 bpi-rs 渲染出的 WEBVTT 再规范化一遍。
///
/// 这一步不是“美化”，而是绕开两个会让字幕**只闪几条就消失**的坑：
///
/// 1. `vtt_timecode` 把毫秒四舍五入到 1000 时会写出 `00:00:09.1000` 这种非法
///    时间码（VTT 只允许 3 位毫秒）。FFmpeg 的 webvtt demuxer 遇到非法时间码
///    会提前结束解析——后面的 cue 全部丢失，表现就是“字幕闪两下就没了”。
/// 2. 结束时间不晚于开始时间的 cue（AI 字幕偶发 `to == from` / `to == 0`）会被
///    libass 在 `retain_at` 里立刻移除，同样表现为“闪一下”。这里给零时长 cue
///    补一个最小可读时长。
///
/// 同时补文件末尾换行，避免最后一条 cue 因缺行尾被解析器吞掉。
fn sanitize_vtt(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    for line in input.lines() {
        let trimmed = line.trim();
        if let Some((left, right)) = trimmed.split_once(" --> ") {
            let (end_token, settings) = match right.split_once(|c: char| c.is_whitespace()) {
                Some((end, settings)) => (end, Some(settings)),
                None => (right, None),
            };
            if let (Some(start_ms), Some(mut end_ms)) =
                (parse_vtt_timecode(left), parse_vtt_timecode(end_token))
            {
                // `to` 缺失/为 0/等于 `from`：补 1 秒，至少让人能看见。
                if end_ms <= start_ms {
                    end_ms = start_ms + 1_000;
                }
                out.push_str(&format_vtt_timecode(start_ms));
                out.push_str(" --> ");
                out.push_str(&format_vtt_timecode(end_ms));
                if let Some(settings) = settings {
                    out.push(' ');
                    out.push_str(settings);
                }
                out.push('\n');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// 解析 `HH:MM:SS.mmm`（毫秒位允许 1~4 位：4 位是 bpi-rs 的 `.1000` 溢出）。
fn parse_vtt_timecode(value: &str) -> Option<u64> {
    let mut parts = value.trim().split(':');
    let hours: u64 = parts.next()?.parse().ok()?;
    let minutes: u64 = parts.next()?.parse().ok()?;
    let seconds_part = parts.next()?;
    if parts.next().is_some() || minutes >= 60 {
        return None;
    }
    let (seconds, millis) = seconds_part.split_once('.')?;
    let seconds: u64 = seconds.parse().ok()?;
    if seconds >= 60 {
        return None;
    }
    let millis: u64 = millis.parse().ok()?;
    let millis = match millis {
        0..=999 => millis,
        1000..=9999 => millis, // 交给总毫秒数进位，`1000` 会自然变成下一秒
        _ => return None,
    };
    Some(((hours * 60 + minutes) * 60 + seconds) * 1_000 + millis)
}

fn format_vtt_timecode(total_millis: u64) -> String {
    let millis = total_millis % 1_000;
    let total_seconds = total_millis / 1_000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3_600;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

/// 下载字幕正文并渲染为 WEBVTT 文本（调用方写临时 .vtt 文件供 Erika 加载）
pub fn subtitle_vtt(url: &str) -> Result<String, String> {
    let service = Service::get();
    service.block_on(async {
        let content = service
            .client()
            .video()
            .subtitle(SubtitleParams::new(url).map_err(|e| e.to_string())?)
            .await
            .map_err(|e| e.to_string())?;
        let vtt = sanitize_vtt(&content.render_vtt());
        diag(format!(
            "[subtitle] VTT 规范化：{} 字节 / {} 条 cue",
            vtt.len(),
            vtt.matches(" --> ").count()
        ));
        Ok(vtt)
    })
}

/// 一次弹幕拉取的完整结果。
pub struct DanmakuFeed {
    /// **合并前**的原始条目（保持接口给的顺序）。
    ///
    /// 留在内存里只有一个用途：设置变化时**重新合并**（播放窗口的
    /// `refeed_danmaku`）。合并是有损的（重复条目被并成一条、时间取簇内百分位），
    /// 结果反推不回原始序列——不保留原始条目就只能等下次打开视频才生效。
    pub raw: Vec<Danmaku>,
    /// 可直接喂给 Erika 的时间线
    pub timeline: DanmakuTimeline,
    /// 本次合并的真实统计
    pub stats: DanmakuMergeStats,
}

/// 弹幕合并统计：**每个数字都取自 `danmaku_merge::merge` 的真实输入/输出
/// 条数**，没有任何估算（它是诊断浮窗那一行与 `[danmaku-merge]` 日志行的
/// 唯一数据源）。
#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuMergeStats {
    /// 合并前条数（= 内核在不启用合并时会收到的条数）
    pub before: usize,
    /// 合并后条数（= 真正喂给内核的时间线条数）
    pub after: usize,
    /// 被并入某个簇的**原始条数合计**（count > 1 的簇内条目数之和）。
    /// 与 `before - after` 不是同一个口径：前者是"参与合并的条数"，
    /// 后者是"减少的条数"
    pub merged_in: usize,
    /// 条数最多的簇（= 1 表示这次没有任何重复弹幕，**也要如实展示**，
    /// 否则用户会以为功能没生效）
    pub max_count: u32,
    /// 被放大字号的条目数（倍率 > 1 的簇）。0 = 本片没有弹幕达到放大门槛
    pub enlarged: usize,
    /// 本次最大的放大倍率（1.0 = 没有任何弹幕被放大）
    pub max_enlarge_rate: f64,
    /// 合并耗时（含升序排序那一份，毫秒）
    pub elapsed_ms: f64,
    /// 本次是否真的做了合并
    pub enabled: bool,
    /// 参数摘要（`prefs::danmaku::describe_params`）
    pub params: String,
}

impl DanmakuMergeStats {
    /// 诊断浮窗那一行的文本（一句人能直接读的话）。
    ///
    /// 这里**不**追加排布段：`summary()` 的精确文案已有行为契约（见本文件测试
    /// `merge_stats_summary_*`），排布读数改从 [`Self::brief`] 出。
    pub fn summary(&self) -> String {
        if !self.enabled {
            return format!("{} 条（合并已关闭）", self.before);
        }
        let dropped = self.before.saturating_sub(self.after);
        if dropped == 0 {
            // 0 收益也要显示：否则用户看到"没变化"会以为功能没生效
            return format!("{} 条 → {} 条（无重复）", self.before, self.after);
        }
        let pct = if self.before == 0 {
            0.0
        } else {
            dropped as f64 * 100.0 / self.before as f64
        };
        format!(
            "{} 条 → {} 条（合并掉 {} 条，-{pct:.0}%）",
            self.before, self.after, dropped
        )
    }

    /// 字号放大的落地情况（诊断浮窗那一行 + 日志行）。
    ///
    /// 倍率与门槛是两个独立的东西，所以这里**没有**放大时要说清楚是"没到门槛"
    /// 而不是"功能坏了"——用户看到合并生效却字号没变，最容易以为后者。
    ///
    /// `enlarged` 数的是**簇**（一处被抬高了字号的合并结果），不是"变大了的
    /// 弹幕条数"——一个 100 条的簇只贡献 1。所以文案写"处"不写"条"，否则会被
    /// 读成"N 条弹幕变大了"。
    pub fn enlarge_summary(&self) -> String {
        if !self.enabled {
            return "—".to_string();
        }
        if self.enlarged == 0 {
            return "无（本片没有弹幕达到放大门槛）".to_string();
        }
        format!(
            "{} 处合并字号被放大，最大 {:.1} 倍",
            self.enlarged, self.max_enlarge_rate
        )
    }

    /// 播放区左上角小浮窗里的短摘要（**不开大浮窗也能看到合并有没有生效**）。
    ///
    /// 末尾追加的是**排布段**的实时读数：数字由 Erika 的排布器自己数、自己在
    /// 本轮结束时上报（`erika::danmaku::dfm_core::retainer::placement_report`），
    /// 这里只是把它排版进浮窗——弹幕排完的下一帧刷新浮窗就能看到，不需要重开
    /// 视频，也不需要专门准备测试素材。
    pub fn brief(&self) -> String {
        let base = if !self.enabled {
            format!("{} 条（合并关闭）", self.before)
        } else if self.before == self.after {
            format!("{} 条（无重复）", self.before)
        } else {
            format!("{}→{}", self.before, self.after)
        };
        match placement_brief() {
            Some(layout) => format!("{base} · {layout}"),
            None => base,
        }
    }

    /// 日志行正文（`%TEMP%\bili-rs-diag.log`）：面板要看的人话之外，再加
    /// **耗时与参数**——排查"为什么没合并"时这两项是必需的。
    pub fn log_line(&self) -> String {
        if !self.enabled {
            return format!("未启用（{} 条原样喂入内核）", self.before);
        }
        format!(
            "{} 条 → {} 条（合并掉 {} 条，参与合并 {} 条，最大簇 {} 条），放大 {}，耗时 {:.1}ms，{}",
            self.before,
            self.after,
            self.before.saturating_sub(self.after),
            self.merged_in,
            self.max_count,
            self.enlarge_summary(),
            self.elapsed_ms,
            self.params
        )
    }
}

/// 排布段的短摘要（小浮窗）：`None` = 本次加载还没有轮到它，不追加。
///
/// 数字全都是**排布器自己数出来的真数**（`placed`/`dropped`/`elapsed_ms` 由
/// `DanmakuRetainer` 在 `fix*` 与析构时累加，见 `erika::danmaku::dfm_core::retainer`），
/// 这里只负责排版；`elapsed_ms` 是这一轮排布从建表到结束的墙钟耗时。
///
/// 只显示**属于本次加载**的那一轮：Erika 的读数是进程级的，上一次视频（或上一次
/// 改设置）留下的数字不能拿来当这次的成绩单，所以用 [`PLACEMENT_ROUND_BASELINE`]
/// 划出边界——弹幕排完的那一刻轮数才会越过基线，浮窗随之显示。
///
/// **多窗口下整段不显示**（保护方式与其它诊断一致）：读数既是进程级，第二个
/// 播放窗口（本项目明确允许并存）跑完的那一轮同样会越过本窗口的基线；被内核
/// 异步 planner 丢弃的陈旧准备轮也会 `Drop` 并计一轮，归属同样不明——这时候
/// 基线判定看起来"成立了"，显示的却是别人的数字。`playback::diag_trusted()`
/// 正是既有诊断为此设的闸门（`LIVE_PLAYERS` ≤1 才可信，长注释见
/// `playback/mod.rs` 的 `LIVE_PLAYERS`），这里与它保持同一套——**不可信就
/// 整段不显示**，不要另立一套判据。
fn placement_brief() -> Option<String> {
    if !diag_trusted() {
        return None;
    }
    let report = placement_report();
    let round = report.last_round?;
    if report.rounds <= PLACEMENT_ROUND_BASELINE.load(Ordering::Relaxed) {
        return None;
    }
    let counters = round.counters;
    if counters.placed == 0 && counters.dropped == 0 {
        return None;
    }
    Some(format!(
        "排布 {} 条/{}ms",
        human_count(counters.placed),
        round.elapsed_ms
    ))
}

/// 浮窗只有一行，别塞六位数字：≥1 万折成"x.x万"。
fn human_count(value: u64) -> String {
    if value >= 10_000 {
        format!("{:.1}万", value as f64 / 10_000.0)
    } else {
        value.to_string()
    }
}

/// `danmaku_build` 时记下的排布轮数基线（见 [`placement_brief`]）。
static PLACEMENT_ROUND_BASELINE: AtomicU64 = AtomicU64::new(0);

/// 拉取弹幕 → （可选）合并 → 时间线 + 统计。
///
/// **必须在后台线程调用**：网络与解析走 `Service::block_on`，而合并是纯 CPU
/// 的两两比较（每条弹幕要与同窗口内的簇首做归一化/频次距离/拼音/余弦比较）。
/// 本机 debug 构建实测（参数 = `MergeParams::default`，含拼音级，见测试
/// `merge_cost_reference_bench`）：5000 条刷屏 ~210ms、5000 条高度相似但不同
/// ~540ms、1200 条 ~65ms——放 UI 线程就是"每开一个视频卡一次界面"，
/// 所以整条链必须留在后台（release 构建还要快数倍）。
///
/// 合并结果**只有在 `merge` 为 `None` 时才等价于接线前的行为**（逐条喂入）。
pub fn danmaku_fetch(cid: u64, merge: Option<&MergeParams>) -> Result<DanmakuFeed, String> {
    let raw = danmaku_raw(cid)?;
    let (timeline, stats) = danmaku_build(&raw, merge)?;
    Ok(DanmakuFeed {
        raw,
        timeline,
        stats,
    })
}

/// 拉取并解析原始弹幕（**合并前**，已转成算法侧条目）。
///
/// 数据量大（万级条目）时一次全量解析耗时数秒，在后台线程执行
/// （Service::block_on）；XML 弹幕没有 pool 之外的额外结构，这里也不做过滤
/// ——过滤是合并引擎按开关逐条判定的（`MergeParams::is_mergeable`）。
///
/// **来源是点播 XML**（`api.bilibili.com/x/v1/dm/list.so`），不是 protobuf：
/// 发送者元数据只有 `p` 第 7 段的 `user_hash` 可得，用户名与等级该来源不提供
/// （见 [`raw_from_xml`]）。bpi-rs 另有 protobuf 分段接口（`danmaku/web.rs` 的
/// `seg.so`，`DmSegMobileReply` 等），但它们在 bpi-rs 里**只返回未解码的字节**
/// （`web.rs:1-4` 明说"自行反序列化"），宿主这条链路没有接入。所以这里按 XML
/// 的实际可得性填；注释里不写 protobuf 的字段名——本仓库没有 protobuf 定义，
/// 那些字段名无从核实，写了就成了"照抄说法"。
pub fn danmaku_raw(cid: u64) -> Result<Vec<Danmaku>, String> {
    let service = Service::get();
    service.block_on(async {
        let cid = Cid::new(cid).map_err(|e| e.to_string())?;
        let data = service
            .client()
            .danmaku()
            .xml_list(DanmakuXmlListParams::new(cid))
            .await
            .map_err(|e| e.to_string())?;
        Ok(data.danmakus.into_iter().filter_map(raw_from_xml).collect())
    })
}

/// 一条 XML 弹幕 → 算法侧条目（`meta` 缺失的条目丢弃：`p` 属性不足 9 段的坏
/// 行，bpi-rs 的 `parse_p` 已给出解析错误）。
///
/// 发送者元数据**如实填写，缺什么就留空**——内核（Erika `danmaku/rules.rs:360-374`）
/// 拿它们做精确字符串比较，猜一个值等于让屏蔽规则命中错的人：
///
/// | 字段 | 来源 | 可得性 |
/// |------|------|--------|
/// | `user_id` | `p` 第 7 段 `user_hash`（bpi-rs `danmaku_xml.rs:22,57`） | ✅ 可得，原样填 |
/// | `user_name` | —— | ❌ 该来源不提供（`p` 里只有 hash），填空串 |
/// | `user_level` | —— | ❌ 该来源不提供，填 0 |
///
/// `p` 第 9 段被 bpi-rs 解析成 `block_level`（`danmaku_xml.rs:24` 注释为"屏蔽
/// 等级"），但它**不是发送者属性**：真实样本里同一个 `user_hash` 的多条弹幕
/// 该值并不相同（`bpi-rs/tests/contracts/danmaku/xml-read/list-so` 的 307 条
/// 样本中 `700665d9` 的 13 条各不相同），所以不拿它冒充 `user_level`。
fn raw_from_xml(d: danmaku_xml::Danmaku) -> Option<Danmaku> {
    let meta = d.meta?;
    Some(Danmaku {
        id: meta.dmid,
        // 算法侧统一用**毫秒**（`meta.time` 是秒，f32）
        progress_ms: (meta.time.max(0.0) as f64 * 1000.0).round() as i64,
        mode: meta.danmaku_type,
        pool: meta.pool_type,
        fontsize: meta.font_size,
        // B站颜色为十进制 RGB888（如 16777215 = 白色）
        color: meta.color.max(0) as u32,
        content: d.content,
        user_id: meta.user_hash,
        user_name: String::new(),
        user_level: 0,
    })
}

/// 合并 + 构造时间线（**纯 CPU，无网络**：调用方决定线程，必须放后台）。
///
/// `merge = None`（用户关掉合并）时逐条透传，行为与接线前一致。
pub fn danmaku_build(
    raw: &[Danmaku],
    merge: Option<&MergeParams>,
) -> Result<(DanmakuTimeline, DanmakuMergeStats), String> {
    let started = Instant::now();
    let (items, stats) = match merge {
        Some(params) => {
            // 引擎契约：`merge` 要求输入按 `progress_ms` **升序**——它用单遍扫描
            // + 活动簇队列，不做排序，也不为乱序兜底（见 `danmaku_merge::merge`）。
            // 接口通常有序但不保证：**有序时直接借用 `raw`，一条都不拷贝**，只有
            // 真乱序才付一次深拷贝（`Danmaku` 带 `String` 内容，万级条目时这次
            // 拷贝本身就是几十毫秒）。
            //
            // 这是 danmu2ass 那套「解析/写出全程复用同一块缓冲、不给每条弹幕留
            // 中间副本」手法在宿主层的对应物：`danmu2ass/src/xml_parser.rs:18,143`
            // 让所有 XML 事件复用同一个 `Vec<u8>`，`ass_writer.rs:171` 用
            // `Cow` + `memchr` 只在真要转义时才分配。
            let ordered = merge_input_order(raw);
            let merged = danmaku_merge::merge(ordered.as_ref(), params);
            let after = merged.len();
            let stats = DanmakuMergeStats {
                before: raw.len(),
                after,
                merged_in: merged
                    .iter()
                    .filter(|m| m.count > 1)
                    .map(|m| m.count as usize)
                    .sum(),
                max_count: merged.iter().map(|m| m.count).max().unwrap_or(0),
                // 放大落地情况：**只数真的被放大的那些簇**（引擎按门槛算出的
                // 倍率 > 1），不是"开关开着就算 1 条"。没有簇过门槛时如实为
                // 0 / 1.0——诊断浮窗会显示"无（本片没有弹幕达到放大门槛）"。
                enlarged: merged.iter().filter(|m| m.enlarge_rate > 1.0).count(),
                max_enlarge_rate: merged.iter().map(|m| m.enlarge_rate).fold(1.0f64, f64::max),
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                enabled: true,
                params: describe_params(params),
            };
            // **`into_iter` 而非 `iter()`**：这一步把 `Merged`（每条含一份 `Danmaku`
            // 克隆，~200B）转成内核的 `DanmakuItem`（又一份 ~200B）。用 `iter()`
            // 时两份表在 collect 期间**同时完整存在**，10 万条 ≈ 多压 20MB 瞬时；
            // `into_iter` 边转边释放，峰值只剩一份。
            let items: Vec<DanmakuItem> = merged
                .into_iter()
                .map(|m| merged_to_item(&m, params))
                .collect();
            (items, stats)
        }
        None => {
            let items: Vec<DanmakuItem> = raw.iter().map(raw_to_item).collect();
            let stats = DanmakuMergeStats {
                before: raw.len(),
                after: items.len(),
                merged_in: 0,
                max_count: 1,
                // 未启用合并 = 没有放大这回事（不是"0 条被放大"，而是整条链路
                // 没跑：`enabled: false` 已表达，这两个字段给中性值 1.0 / 0）
                enlarged: 0,
                max_enlarge_rate: 1.0,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                enabled: false,
                params: "未启用".to_string(),
            };
            (items, stats)
        }
    };
    let timeline = DanmakuTimeline::new(items).map_err(|e| e.to_string())?;
    // 记下"本次加载开始时"的排布轮数：Erika 的排布读数要在这一轮跑完之后
    // 才算数（见 `placement_brief`），否则浮窗会把上一次视频的数字当成本次的。
    PLACEMENT_ROUND_BASELINE.store(placement_report().rounds, Ordering::Relaxed);
    Ok((timeline, stats))
}

/// 合并引擎要求升序输入，但**有序时零拷贝**：借出一份 `Cow` 而不是先克隆一份
/// 再判断。`Cow::Owned` 只出现在真乱序的情况，此时才排序（稳定排序：同一毫秒
/// 保持接口给的顺序）。
fn merge_input_order(raw: &[Danmaku]) -> Cow<'_, [Danmaku]> {
    if raw
        .windows(2)
        .all(|w| w[0].progress_ms <= w[1].progress_ms)
    {
        return Cow::Borrowed(raw);
    }
    let mut ordered = raw.to_vec();
    ordered.sort_by_key(|d| d.progress_ms);
    Cow::Owned(ordered)
}

/// 原始条目 → Erika 条目（未合并路径，逐条透传）。
///
/// 发送者元数据**原样搬运**（三个字段由 [`Danmaku`] 带着走，点播来源的填充
/// 见 [`raw_from_xml`]）：内核的用户级屏蔽规则只认 Erika `DanmakuItem` 上的
/// 这三项，链路上任何一环漏填，`<标识>` / `[用户名]` / `level:` 就永远不命中。
/// 空串 / 0 表示"该来源不提供"，内核会自行跳过对应规则（不是错误值）。
fn raw_to_item(d: &Danmaku) -> DanmakuItem {
    DanmakuItem {
        id: d.id.max(0) as u64,
        pts: Duration::from_millis(d.progress_ms.max(0) as u64),
        text: d.content.clone(),
        mode: DanmakuMode::from_bilibili_mode(d.mode.max(0) as u32),
        font_size: d.fontsize as f32,
        color: rgb_color(d.color),
        opacity: 1.0,
        is_self: false,
        user_id: d.user_id.clone(),
        user_name: d.user_name.clone(),
        user_level: d.user_level,
    }
}

/// 合并结果 → Erika 条目。
///
/// 两处**必须由宿主层补做**的换算（引擎只给条数与倍率，落不到内核上）：
///
/// 1. **条数标记**：引擎的 `apply_count_mark` 按 pakku 的默认形式给出
///    **前缀下标** `₍₅₎文本`（`post_combine.ts` 的 `make_mark_meta`，定义在
///    55-72 行、配置变化时构造于 153 行、在 `build_text` 里落到
///    `rep_dm.content` 的 113/117 行；界面出处在 `options.html:410-411`。
///    **行号基于 401 行的 `pakkujs/core/post_combine.ts`**；
///    形式/位置由 `MergeParams::mark_style` / `mark_position` 决定）。之所以要
///    宿主落地，是因为 Erika 的 `DanmakuItem` 没有"显示条数"字段——内核里
///    `PreparedItem` 的 `count_text` 恒为 `None` 且没有任何绘制消费者
///    （Erika `danmaku/dfm.rs` 的 `PreparedItem::count_text`），所以条数只能
///    写进 `text` 本身。
/// 2. **字号**：pakku 的落地是 `ceil(这条弹幕自己的源字号 × 倍率)`
///    （`post_combine.ts:239` 的 `Math.ceil(rep_dm.fontsize * enlarge_rate)`，
///    行号同样基于 401 行的该文件；`Math.ceil` 在整条弹幕的最终字号上做），
///    而 Erika 的 `font_size` 正是 **B 站源字号**：最终像素 =
///    `用户配置字号 × (源字号 / 25)`（Erika `danmaku/typography.rs::effective_font_size`；
///    单测 `source_font_size_is_relative_to_configured_reference_size` 给出 50/30 → 60）。
///    所以这里用 `Merged::enlarge_rate`（**不是** `Merged::fontsize`——那个以
///    15 为基准字号、是 PiliNara 渲染层的口径）乘回该条自己的源字号再取整，
///    曲线与 pakku 一致：6 条 28、10 条 36、100 条 72（源字号 25 时）。
///    倍率 1.0（未达门槛/关掉放大）时字号原样，所以"没被放大"的弹幕与接线前
///    完全一致。
///
/// 发送者元数据（`user_id` / `user_name` / `user_level`）不是换算而是**搬运**：
/// [`Merged::item`] 的三个字段原样落到内核条目上，来源与可得性见 [`raw_from_xml`]。
fn merged_to_item(m: &Merged, params: &MergeParams) -> DanmakuItem {
    let text = apply_count_mark(&m.item.content, m.count, params);
    // 源字号异常（0 / 负数，XML 里不该出现，但也不能拿它去乘出一个鬼字号）时
    // 按 B 站标准 25 兜底：`DanmakuItem::normalized` 会把非有限值换成默认、把
    // 下限抬到 1.0，直接给 0 只会得到 1px 的弹幕。
    let base_fontsize = if m.item.fontsize > 0 {
        m.item.fontsize as f64
    } else {
        25.0
    };
    // pakku：`ceil(源字号 × 倍率)`；倍率本身已由引擎夹在 ≥1.0（"放大"只放大）
    let font_size = (base_fontsize * m.enlarge_rate).ceil();
    DanmakuItem {
        id: m.item.id.max(0) as u64,
        pts: Duration::from_millis(m.item.progress_ms.max(0) as u64),
        text,
        mode: DanmakuMode::from_bilibili_mode(m.item.mode.max(0) as u32),
        font_size: font_size as f32,
        color: rgb_color(m.item.color),
        opacity: 1.0,
        is_self: false,
        // 发送者元数据跟着**代表条目**走（`Cluster::finish` 的取舍：身份取代表
        // 位置那条自己的，不跨条目混合）。簇内其余条目的身份在"多条聚成一条"
        // 时丢失是必然的；但绝不能混填——内核只做精确字符串比较，混填会让
        // 屏蔽规则命中错的人。
        user_id: m.item.user_id.clone(),
        user_name: m.item.user_name.clone(),
        user_level: m.item.user_level,
    }
}

/// 十进制 RGB888 → Erika 颜色。
fn rgb_color(rgb: u32) -> DanmakuColor {
    DanmakuColor::rgb_u8(
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}


/// 把拉流错误转成对用户友好的中文原因，并写入诊断日志。
///
/// 语义优先分级：登录 → 大会员 → 风控 → 权限 → 网络，末位兜底业务码。
/// 区分这些场景才能给用户可操作的提示（如"切换网络"或"登录后播放"）。
///
/// 判定链已抽到 [`super::friendly`]（fav / up / comment / live 共用同一套
/// 口径，避免"播放错误讲人话、收藏错误透传技术串"的双标）。本函数只保留
/// **对外行为契约**：签名 `fn(&BpiError, &str) -> String` 与输出格式
/// `"{prefix}：{中文原因}"` 不变（`window/player.rs` 直接消费）。
fn friendly_play_error(e: &bpi_rs::BpiError, prefix: &str) -> String {
    super::friendly(e, prefix)
}

/// qn（B 站画质代码）→ bpi-rs 的画质枚举。未知档返回 `None`：不传 `qn`，
/// 由服务端给默认档（比瞎传一个数字强）。
fn video_quality_from_qn(qn: u64) -> Option<VideoQuality> {
    Some(match qn {
        6 => VideoQuality::P240,
        16 => VideoQuality::P360,
        32 => VideoQuality::P480,
        64 => VideoQuality::P720,
        74 => VideoQuality::P720_60,
        80 => VideoQuality::P1080,
        112 => VideoQuality::P1080Plus,
        116 => VideoQuality::P1080_60,
        120 => VideoQuality::P4K,
        125 => VideoQuality::HDR,
        127 => VideoQuality::P8K,
        _ => return None,
    })
}

/// PGC 兜底：UGC 的 playurl 被拒时，用**同一个 cid** 走
/// `/pgc/player/web/playurl` 再拉一次。
///
/// 为什么需要：番剧 / 影视的每一话在 UGC 侧都有一个 bvid，而播放窗口对外的
/// 开窗接口只收 bvid（`window/player.rs` 的 `open_player_window`）——搜索页
/// 点开番剧详情、再点某一话，走的就是"bvid → UGC playurl"这条路，而
/// **UGC 接口对一部分 PGC 稿件会直接拒绝**（地区限制 / 需要 ep 上下文的鉴权）。
/// PGC 接口吃 cid，正好把这条路补上（cid 在详情里就有，见
/// `model::PgcEpisodeModel::cid`）。
///
/// 纪律（这条路径**只**在 UGC 失败后走，不能把状况变差）：
/// * 必须真的解析出视频流才返回 `Some`，否则调用方保留 UGC 的失败原因；
/// * 源收尾沿用同一套 ["绝不 PCDN"](finish_video_url) 的函数，但**不做**镜像
///   模式 / CDN 优选——这条兜底路径的定位是"能播就行"，完整的源策略仍在
///   UGC 主路径上。
async fn pgc_fallback_stream(
    service: &Service,
    cid: u64,
    qn: u64,
) -> Option<(PlayStream, Vec<(u64, String)>)> {
    let cid = Cid::new(cid).ok()?;
    // 编码偏好：与 UGC 主路径同源（设置页 / 控制栏写同一份）
    let prefer_codec = crate::prefs::playback::codec();
    let mut params = BangumiVideoStreamParams::from_cid(cid).with_fnval(Fnval::DASH | Fnval::FOURK);
    if let Some(q) = video_quality_from_qn(qn) {
        params = params.with_quality(q);
    }
    let data = match service.client().bangumi().video_stream(params).await {
        Ok(d) => d.base,
        Err(e) => {
            diag(format!("[play_url] PGC 兜底未成功 cid={}: {e}", cid.get()));
            return None;
        }
    };
    let mut stream = PlayStream::default();
    // PGC 兜底同样不能信 `quality`：同一套 B 站行为，用声称值当天花板会白丢一档。
    //
    // ⚠️ 这里**必须用请求档封顶**，与 UGC 主路径同一把尺子（`ceiling_from_playable`）。
    // 否则会出现"标签/天花板说 4K、实际在放 HDR 杜比"—— 用户看到的是过曝画面配
    // 一个写着 4K 的按钮（2026-10-06 真机踩到）。
    //
    // 番剧路径的请求档 = 该番可用的最高档（调用方传的就是详情页给的那一档），
    // 所以封顶后仍然是"能给的都给"，只是不再越界到 HDR/8K 那些特殊格式。
    let requested_qn = u64::from(data.quality);
    let playable: Vec<u64> = data
        .dash
        .as_ref()
        .map(|d| {
            d.video
                .iter()
                .filter(|s| !s.base_url.is_empty())
                .map(|s| u64::from(s.id))
                .collect()
        })
        .unwrap_or_default();
    // `ceiling` 是**选流约束**（局部量）；`actual_qn` 稍后由真正选中的流 id 决定。
    let ceiling = ceiling_from_playable(&playable, requested_qn, requested_qn);
    // 权威时长：与 UGC 主路径同一道合理性闸门（毫秒 → 秒，0 与 >24h 视为"没有"）。
    // 漏掉它会让**所有走 PGC 兜底的番剧/影视**时长恒为未知 → 进度条
    // `maximum = 0` → 滑块死在最左、拖不动、显示 `--:--`（2026-10-05 补）。
    //
    // 类型与 UGC 那边不同：这里是 `Option<u64>`（bpi_rs 的 bangumi 模型把缺失
    // 显式建模成 `None`），UGC 是裸 `u64`。所以写法是 `and_then` 而不是 `match`。
    stream.duration_secs = data
        .timelength
        .and_then(|ms| (ms > 0 && ms <= 86_400_000).then(|| ms as f64 / 1000.0));
    let qualities: Vec<(u64, String)> = data
        .accept_quality
        .into_iter()
        .zip(data.accept_description)
        .map(|(q, d)| (u64::from(q), d))
        .collect();
    let dash = data.dash?;
    // 视频：判据与 UGC 主路径**完全同一套**（`stream_sort_key`：先不超天花板、
    // 再画质优先、编码只在同清晰度内按用户偏好比）。⚠️ 旧注释写"avc1 优先"是
    // 改用共用判据之前的残留，与代码相反 —— 实际取哪条编码取决于用户偏好。
    let video_track = dash
        .video
        .iter()
        .filter(|s| !s.base_url.is_empty())
        // 同一套判据（`stream_sort_key`）。bangumi 的流 id 是 u32，提升到 u64。
        .max_by_key(|s| stream_sort_key(u64::from(s.id), &s.codecs, prefer_codec, ceiling))?;
    stream.dash_video = Some(finish_video_url(&video_track.base_url));
    // ★ 记录**实际选中**的编码与码率（不是请求的那个）。诊断窗、控制栏按钮、
    // 「这条流到底是 HEVC 还是 AVC」都要靠它 —— 而 B 站不会在别处告诉你答案：
    // 请求 `qn` 只说明要了哪一档，返回流可以是任意 codec。
    stream.codec = crate::model::Codec::from_codecs(&video_track.codecs);
    stream.codec_name = video_track.codecs.clone();
    // 与 UGC 主路径同一条不变量：**标签 = 实际播放的流的 id**（唯一真源）。
    stream.actual_qn = u64::from(video_track.id);
    stream.video_bandwidth = Some(u64::from(video_track.bandwidth));
    stream.alt_video_url = video_track
        .backup_url
        .iter()
        .map(|u| finish_video_url(u))
        .find(|u| Some(u.as_str()) != stream.dash_video.as_deref());
    // 音频：最高音质档（与 UGC 主路径的 pick_audio_url 同一取向：官方直链、
    // 不替换 CDN host）
    if let Some(audio) = dash
        .audio
        .iter()
        .filter(|s| !s.base_url.is_empty())
        .max_by_key(|s| s.id)
    {
        let primary = finish_audio_url(&audio.base_url);
        stream.alt_audio_url = audio
            .backup_url
            .iter()
            .map(|u| finish_audio_url(u))
            .find(|u| *u != primary);
        stream.dash_audio = Some(primary);
    }
    if stream.dash_video.is_none() {
        return None;
    }
    diag(format!(
        "[play_url] PGC 兜底成功 cid={} 请求qn={qn} 生效qn={} 音频={}",
        cid.get(),
        stream.actual_qn,
        stream.dash_audio.is_some()
    ));
    Some((stream, qualities))
}

/// MP4 直链请求：返回 (CDN替换URL, 原始URL, 实际 qn, 失败原因)。
///
/// 按 qn 拉取可播放流：一次 DASH 请求（fnval=16+fourk）取流与完整画质
/// 列表。**无 MP4 兜底**——本客户端只走 DASH 播放（用户明确要求不使用
/// MP4 直链）。DASH 双流任一缺失或请求失败时，`stream.error` 已记录原因
/// （缺失/失败），UI 据此展示提示。
///
/// DASH 视频流选择 avc1（H.264）：按服务端实际生效画质就近取档
/// （登录=1080P，游客=720P），音频取首个 mp4a 流；视频套用 CDN host
/// 替换 + 去 bw 限速，音频走官方直链（PCDN/MCDN 候选强制替换镜像 host，
/// 绝不 PCDN），同样去 bw。画质列表只在 DASH 模式才返回完整档位
/// （4K/1080P60/1080P/720P/480P/360P），MP4 模式永远只给两档。
/// `cdn_override`：镜像自动降级用——Some("default") 时忽略用户镜像偏好按
/// B站自动分配选路，仅影响本次拉取（None = 用户设置）。
/// 本次响应里**真正可播**的最高档位（= 选流的天花板）。
///
/// # 为什么不能用 `data.quality`
///
/// 实测（2026-10-06，免登录提档）：请求 `qn=80`（1080P）时服务端返回
///
/// ```text
/// data.quality = 64
/// dash.video   = [id=80 avc1 1920x1080 base=有 backup=2, id=80 hvc1 …,
///                id=80 av01 …, id=64 …, id=32 …, id=16 …]
/// ```
///
/// —— **1080P 的流就在响应里、而且带可播放地址**，但 `data.quality` 报的是
/// 64（720P）。这是 B 站的老毛病，BiliDesk 侧也独立记录过同一现象
/// （`docs/技术-B站API清单.md` §4：「`data.quality` 在 qn=80 时会返回 64，
/// 看起来像只给了 720P，但 `dash.video` 里确实有 id=80 的 1920x1080 流。
/// 判断清晰度必须看 `dash.video[].id`，不能看它」）。
///
/// 之前选流判据是 `s.id <= stream.actual_qn`，而 `actual_qn` 来自
/// `data.quality` —— 于是 `80 <= 64` 为假，**1080P 被我们自己过滤掉了**，
/// 表现为「画质菜单里有 1080P，但实际只给 720P，点 1080P 切换会失败并回落」。
///
/// # 判据
///
/// 天花板 = `dash.video[]` 里所有 `base_url` 非空的流中的最大 `id`；没有
/// `dash`（durl 单文件模式）时退回 `data.quality`。
///
/// 用「实际存在的流」而不是「服务端声称的档位」，理由是前者**可证伪**：它就是
/// 我们能播的东西。
fn playable_ceiling(
    data: &bpi_rs::video::videostream_url::PlayUrlResponseData,
    requested_qn: u64,
) -> u64 {
    let Some(d) = data.dash.as_ref() else {
        return data.quality;
    };
    // 「可播」= 有带地址的视频流。判据必须与下面选流逻辑一致，否则会出现
    // "天花板说能放 X、选流却挑不到 X"的标签与事实脱节。
    let playable: Vec<u64> = d
        .video
        .iter()
        .filter(|s| !s.base_url.is_empty())
        .map(|s| s.id)
        .collect();
    ceiling_from_playable(&playable, requested_qn, data.quality)
}

/// 天花板判据本体（纯函数，便于单测）。
///
/// ★ **必须以「请求的 qn」封顶**。
///
/// 只取 `max` 会让画质切换彻底失效（真机实测）：4K 限免视频里 B 站同时下发
/// 126 杜比视界（`fnval=4048` 要来的），于是无论用户请求 4K 还是 1080P，
/// `max` 都是 126 → `current_qn` 恒为 126 → 按钮恒显示「杜比视界」，且选流
/// 也恒取 126（画质是第一排序键）。用户点 4K / 1080P **没有任何反应**。
///
/// 请求的 qn 是**用户明确要的**，B 站又不会下发高于其权限的流，所以
/// "请求档及以下的可播流里最大的那个"才是他要的。
fn ceiling_from_playable(playable: &[u64], requested_qn: u64, quality: u64) -> u64 {
    if playable.is_empty() {
        return quality;
    }
    if let Some(best) = playable.iter().copied().filter(|id| *id <= requested_qn).max() {
        return best;
    }
    // 请求档及以下一条都没有（B 站只给了更高的）：取**最小**的可播流 —— 有总比
    // 没有强。⚠️ 这里退回 `min` 而不是 `quality`，更不能退 0：0 会被下游当成
    // "画质未知"，症状是进度条/按钮空档。
    playable.iter().copied().min().unwrap_or(quality)
}

async fn fetch_play_stream(
    service: &Service,
    bvid: &Bvid,
    cid: u64,
    qn: u64,
    cdn_override: Option<&str>,
) -> (PlayStream, Vec<(u64, String)>) {
    let cid = match Cid::new(cid) {
        Ok(c) => c,
        Err(_) => return Default::default(),
    };
    // 编码偏好（设置页默认 / 控制栏临时切换都写这里）。**渲染路径可读**。
    let prefer_codec = crate::prefs::playback::codec();
    let mut stream = PlayStream::default();
    let mut qualities = Vec::new();
    let mut params = VideoPlayUrlParams::from_bvid(bvid.clone(), cid)
        .quality(qn)
        // ★ `fnval` 用 **4048** 而不是 16 —— 逐字对齐 PiliPlus
        // （`lib/http/video.dart:238`，注释「获取所有格式的视频」）。
        //   4048 = DASH(16) | 2K/4K/HDR/杜比/8K 等标志位。带 16 时服务端
        //   只把 360P/480P/720P 当作"可支持"，1080P 虽出现在 `accept_quality`
        //   列表里却**没有可播放地址** —— 这正是实测到的症状（画质菜单里有
        //   1080P，但实际只给 720P，点 1080P 切换会失败并回落）。
        //   ⚠️ 这会让 1080P+ / 4K / HDR 进入响应；`PlayStream` 侧本就按
        //   `accept_quality` 列档位（用户可见），播放仍按 `qn` 选流，所以
        //   拉得到 ≠ 会自动升上去。
        .format_flags(4048)
        .format_version(0)
        .fourk(true);
    // ★ 免登录提档：**逐字复刻** PiliPlus 的整套请求参数
    // （`lib/http/video.dart:228-249`）。
    //
    // 只在「未登录 + 用户开着开关」时加这一组。已登录时 B 站按账号等级给流，
    // 多发无意义且可能干扰。
    //
    // 逐项对应（← PiliPlus 原行）:
    //   voice_balance     ← :240  'voice_balance': voiceBalance ? 1 : 0
    //   gaia_source       ← :241  'gaia_source': 'pre-load'
    //   isGaiaAvoided     ← :242  'isGaiaAvoided': true
    //   web_location      ← :243  'web_location': 1315873
    //   try_look          ← :246  if (tryLook) 'try_look': 1
    //   dm_img_list       ← :247
    //   dm_img_str        ← :248  ← base64EncodeRandomString(16, 64)
    //   dm_cover_img_str  ← :249  ← base64EncodeRandomString(32, 128)
    //   dm_img_inter      ← :250
    //
    // **`isGaiaAvoided` 是这一组里最关键的**：它字面意思是「本次请求已经走过
    // gaia 风控，请勿重复执行」。不带它，服务端会把匿名请求**重新丢进风控**，
    // 而风控对匿名的处置通常是**降档** —— 实测症状正是「列表里有 1080P、
    // 可播放流却是 720P」。
    //
    // ⚠️ 它是**声明"本次已过风控"**。在这里成立，是因为本请求外层套了
    // `risk_control::guarded`：真撞上风控会先走分级恢复（退避 / 弹极验 /
    // gaia 换票），通过了才轮到这次 playurl。**不要**把这几个参数挪到
    // 未经 `guarded` 的调用点上。
    if super::auth::is_logged_in() {
        diag("[playurl] 已登录：不发 try_look/dm_img（按账号等级给流）");
    } else if crate::prefs::playback::no_login_1080p() {
        params = params
            .voice_balance(false)
            .gaia_source("pre-load")
            .is_gaia_avoided(true)
            .web_location(1315873)
            .try_look(true)
            .dm_img(true);
        diag("[playurl] 未登录：已按PiliPlus 全套参数请求（try_look + dm_img_* + gaia 声明, fnval=4048）");
    } else {
        diag("[playurl] 未登录：免登录 1080P 开关关闭，仅按匿名默认档取流");
    }
    // play_url 是 87008 的重灾区（用户实际撞到的 `code=87008` 就出自这里）。
    // 经 `guarded` 走一遍：限流静默退避重放，真需要人机验证才弹窗，验证通过后
    // **自动重放本请求**——否则用户只能对着"无法播放"点重试，而重试大概率还是
    // 同一个风控响应。
    let play = super::risk_control::guarded("play_url", || async {
        service.client().video().play_url(params.clone()).await
    })
    .await;
    match play {
        Ok(data) => {
            // ★ 免登录提档诊断：把服务端**实际返回**的流结构打出来。
            //
            // 为什么必须打：这个 bug 已经猜了三轮（dm_img 值形状 → gaia 声明 →
            // fnval），每一轮都靠读别的项目代码推测 B站行为，全猜错了。日志能
            // 证明「请求发出去了」，证明不了「响应里 1080P 那条有没有可播放地址」
            // ——而这两种情况的修法**完全相反**：
            //   · 响应里有 id=80 但 base_url 空 → 服务端在压档，要改参数；
            //   · 响应里 id=80 且 base_url 满 → 参数已够，是我们的**选流逻辑**
            //     挑错了，要改 `fetch_play_stream` 的 max_by_key 判据。
            //
            // 只在匿名 + 开关打开时打（这条路径本来就有 diag 上下文），避免
            // 刷屏。
            if !super::auth::is_logged_in()
                && crate::prefs::playback::no_login_1080p()
                && let Some(d) = data.dash.as_ref()
            {
                let rows: Vec<String> = d
                    .video
                    .iter()
                    .map(|s| {
                        format!(
                            "id={} codec={} w={:?}x{:?} base={} backup={}",
                            s.id,
                            s.codecs,
                            s.width,
                            s.height,
                            if s.base_url.is_empty() { "空" } else { "有" },
                            s.backup_url.len()
                        )
                    })
                    .collect();
                diag(format!(
                    "[playurl:resp] 请求 qn={qn} → data.quality={} accept_quality={:?} dash.video={} 条: [{}]",
                    data.quality,
                    data.accept_quality,
                    d.video.len(),
                    rows.join(" | ")
                ));
            }
            // ★ `ceiling` 是**选流约束**（局部量），不是"实际生效画质"。
            // 后者必须等选流完成后由**真正选中那条流的 id** 决定 —— 见下方
            // `video_pick` 里的回填。
            //
            // 为什么不能像之前那样先写进 `actual_qn`：那样标签（按 actual_qn
            // 反查 `accept_description`）与实际播放的流仍是**两个数据源靠 id
            // 拼接**，只要哪天择优与天花板不一致就再次脱节 —— 用户看到"按钮写
            // 4K、画面是 HDR"这种隐性但极伤体验的问题（2026-10-06 真实发生过）。
            // 让 `actual_qn` 直接等于选中流的 id，两者就**结构上不可能不一致**。
            let ceiling = playable_ceiling(&data, qn);
            // 权威时长：服务端自己算的、跟着 cid 走的 `timelength`（毫秒）。
            //
            // 这一步不是"顺手多带一个字段"，而是播放器**唯一可依赖**的时长来源
            // ——内核 `Player::duration()` 大多数时候报 0，且真值出现与否不可预测
            //（三种实测模式见 `model::PlayStream::duration_secs` 的文档）。
            //
            // 合理性闸门：`timelength` 偶尔是 0 或明显异常的大值。0 当"没有"；
            // 24h 上限挡住量纲错误（把毫秒当秒填进来 → 时长变成 1000 倍，进度条
            // 直接缩到最左，比不显示更糟）。
            stream.duration_secs = match data.timelength {
                ms if ms > 0 && ms <= 86_400_000 => Some(ms as f64 / 1000.0),
                _ => None,
            };
            qualities = data
                .accept_quality
                .into_iter()
                .zip(data.accept_description)
                .collect();
            if let Some(dash) = data.dash {
                // ===================== 源选择策略（绝不 PCDN/MCDN） =====================
                // 候选 = base_url + 全部 backup_url（剔除 TF 直链 /v1/resource/），
                // 按源质量分级排序（合并油猴「屏蔽视频pcdn地址」「CDN 优选」
                // 「bilibili-accelerator」「CDN Switcher」四脚本与 PiliPlus
                // getCdnUrl 的规则；CDN Switcher 为全量替换型，其镜像替换
                // 语义已由镜像模式 + PCDN 兜底覆盖）：
                //   官方 mirror（upos-*/proxy-* + bilivideo/akamaized）>
                //   官方直链（cn- 区域节点等非 mirror 但非 PCDN）>
                //   PCDN/MCDN（mcdn / *.edge.* / p2p / 非标端口）——绝不直接使用。
                // 主源：
                //   1. 镜像模式（设置选了 ali/hw/08h…）→ host 统一替换为所选镜像；
                //   2. default / backup 模式 → 保持官方直链；候选全是 PCDN 时才
                //      强制替换为兜底镜像 host（upgcxcode 路径签名不绑 host，
                //      mirror 域名对 mcdn 路径同样 200，见 replace_mirror_host 文档）。
                // 自愈链：主源失败 → alt（次优候选，同样做绝不 PCDN 后处理）。
                // 实际生效的选路名 + host：**名称优先**（override → 全局当前），
                // 由 `resolve_host` 统一解析内置枚举 / 自定义节点 / 区域节点三种
                // 选路。这里不能用 `active_cdn.host`——它对后两种返回空串，
                // 会让"防火墙式"的镜像是死的判断与 override 一并失效
                // （自定义节点会被当成"官方直链"走 PCDN 兜底路径）。
                let active_name: String = cdn_override
                    .map(str::to_string)
                    .unwrap_or_else(cdn::current_name);
                let active_host: Option<String> = cdn::resolve_host(&active_name);
                // 镜像熔断（会话级）：所选镜像 host 本会话已在换源中被跳过
                // ≥3 次（实测 08h 对部分视频/网络持续 Error）→ 本视频改用
                // 官方选路，不再每个视频都先撞一次死镜像。
                // **阈值取 3 而非 2**：2 次误杀率偏高——一次瞬时网络抖动 + 一次
                // seek 后的 open 失败就足以让用户"明明选了镜像却走官方直链"，
                // 用户会以为镜像设置失效。3 次仍远小于"每个视频都撞一次死镜像"
                // 的成本。仅本次拉取生效，设置页偏好不变；换源链仍会把该镜像
                // 排在健康源之后重试（熔断不等于永久拉黑）。
                let mirror_dead = active_host
                    .as_deref()
                    .is_some_and(|h| {
                        host_errors_cell()
                            .lock()
                            .unwrap()
                            .get(h)
                            .copied()
                            .unwrap_or(0)
                            >= 3
                    });
                if mirror_dead && let Some(h) = active_host.as_deref() {
                    diag(format!(
                        "[play_url] 镜像 {h} 本会话已失败多次 → 本视频改用官方选路"
                    ));
                }
                // 用户/降级指定的具体镜像（default/backup 时为 None → 走
                // "官方直链优先 + PCDN 兜底替换" 路径）
                let mirror_override: Option<&str> =
                    if mirror_dead { None } else { active_host.as_deref() };
                // —— 「退回官方源」必须**真的**退回 ——
                //
                // `mirror_override = None` 只表示"本次不指定镜像"，而
                // `finish_video_url_with` 在 override 为 None 时会**回落
                // `cdn::current()`**（用户偏好镜像）——于是"已临时改用官方源播放"
                // 实际仍被重写成用户镜像 host（离线审计
                // `docs/research/bili-rs-source-paths-audit.md` 用日志实测到了
                // 这一点：两次拉流的主源都是 mirror08c）。这个标志把"显式跟随
                // B 站调度"与"没有指定"区分开。
                let force_official = matches!(cdn_override.as_deref(), Some("default"));
                let prefer_backup = active_name == "backup" && cdn_override.is_none();
                // **先挑流、再为赢家建候选表**（顺序与原实现相反，结果逐字相同）。
                //
                // `stream_sort_key` 只读 `s`（id / codecs），**完全不看候选 URL**，
                // 而旧写法在 `filter_map` 里为**每一条**流都构建了完整候选表
                // （base + 全部 backup 的 String 克隆 + 一个 HashSet）——落败流的
                // 候选表建完就扔。`fnval=4048 + fourk` 把流数抬到 ~20 条，B 站还会
                // 对部分视频下发 5~10 条 backup_url ⇒ 每次 playurl 约 180 次 URL
                // 克隆（500~800B/条，~100KB 垃圾）纯属白做。现在候选表只为赢家
                // 建一次。
                //
                // 等价性：下面第二个 `filter` 与旧 `filter_map` 末尾的
                // `(!cands.is_empty()).then_some(..)` 同判（"至少有一个可播地址"），
                // 只是改成了纯字符串判定、不建 Vec；`filter` 不改变元素顺序，所以
                // `max_by_key` 的"同键取后者"平局语义与原来完全一致。
                let video_pick = dash
                    .video
                    .iter()
                    .filter(|s| !s.base_url.is_empty())
                    .filter(|s| {
                        !s.base_url.contains("/v1/resource/")
                            || s.backup_url.iter().any(|u| !u.contains("/v1/resource/"))
                    })
                    .max_by_key(|s| {
                        // ★ 判据见 `stream_sort_key` 的文档。摘要：
                        // **先看是否不超天花板**（否则请求 4K 会挑到 126 杜比 →
                        // HDR 流按 SDR 合成 = 整屏过曝，2026-10-06 真机踩到），
                        // 再**清晰度优先**，编码只在同清晰度内比胜负。
                        // `ceiling` 就是上面 `playable_ceiling(&data, qn)` 的结果
                        // （请求档及以下可播流的最大 id），与标签同源。
                        stream_sort_key(s.id, &s.codecs, prefer_codec, ceiling)
                    })
                    .map(|s| {
                        let mut cands: Vec<String> = Vec::new();
                        if !s.base_url.contains("/v1/resource/") {
                            cands.push(s.base_url.clone());
                        }
                        cands.extend(
                            s.backup_url
                                .iter()
                                .filter(|u| !u.contains("/v1/resource/"))
                                .cloned(),
                        );
                        // 去重 + 截断：B 站对部分视频下发 5~10 条 backup_url，
                        // 其中不少与 base_url 或彼此完全相同。不去重的后果是
                        // ranked[1]（自愈备用）可能就等于 ranked[0]（主源），
                        // 随后被 `filter(|a| a != primary)` 丢掉 → 自愈链塌缩成
                        // 只剩一跳，主源一挂就"无源可换"（表现为暂停/停止播放）。
                        // 截断到 4 条：排序只取前 2，再多候选纯属浪费。
                        let mut seen = HashSet::new();
                        cands.retain(|u| seen.insert(u.clone()));
                        cands.truncate(4);
                        (s, cands)
                    });
                if let Some((s, cands)) = video_pick {
                    // ★★★ **实际生效画质 = 真正选中这条流的 id**（唯一真源）。
                    //
                    // 用户要求「标签、后端码、实际流三者必须一致」，而这三者里
                    // 只有"实际流"是不可推导的（`accept_quality` 只是**声称**的
                    // 清单，`dash.video` 才是真给地址的流）。所以真相只能取自
                    // 选流结果，不能取自天花板、也不能取自请求的 qn：
                    //
                    //   · 取天花板 → 上一版的过曝 bug（标签 4K / 实际 HDR 杜比）
                    //   · 取请求 qn → 服务端降档时标签会说谎（老 bug）
                    //   · 取选中 id → 标签、编码、码率、画面**同源**，必然一致
                    stream.actual_qn = s.id;
                    // 记录实际选中的编码与码率（诊断窗 / 控制栏按钮要用）。
                    stream.codec = crate::model::Codec::from_codecs(&s.codecs);
                    stream.codec_name = s.codecs.clone();
                    stream.video_bandwidth = Some(s.bandwidth);
                    // ★ 选流结果落地处打一条诊断（每次取流一条，不是每帧）。
                    //
                    // 一行把**四个必须一致的量**摆在一起，任何一个对不上都一眼可见：
                    //   请求 qn（用户点的）· 天花板（选流约束）· 选中 id（= 标签/画面）
                    //   codecs（= 编码按钮文案）· bandwidth（= 声明码率行）
                    diag(format!(
                        "[pick] 请求 qn={qn} → 选中 id={} codec={} bw={} | 天花板={} | 候选: [{}]",
                        s.id,
                        s.codecs,
                        s.bandwidth,
                        ceiling,
                        dash.video
                            .iter()
                            .filter(|v| !v.base_url.is_empty())
                            .map(|v| format!("{}:{}", v.id, v.codecs))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                    // 自检：选中 id 必须**不超**天花板。不超即可（退化分支下可能
                    // 高于天花板 —— 那时 B 站只给了更高的流，没有更低的可选）。
                    // 超了才是 bug：说明选流判据与天花板脱节，标签会和画面对不上。
                    if s.id > ceiling {
                        diag(format!(
                            "[pick] ⚠️ 选中 id={} **超过**天花板 {ceiling} —— 标签显示的\
                             档位与实际播放的流不是同一个（格式 {}）",
                            s.id, s.codecs
                        ));
                    }
                    // **失败分在构建时算好、作为元组字段参与排序**：`host_error_score`
                    // 内部是 `Url::parse` + `host_str().to_string()` + 一次全局锁，
                    // 而 `sort_by_key` **不缓存键**——每次比较都重算，4 个候选约
                    // 5 次比较 = 10 次 URL 解析 + 10 次 String 分配。预先算一次
                    // （同仓库 `playback/mod.rs` 的既有做法），排序只比整数。
                    //
                    // 键序与旧实现一致：`(class, score, rank)` —— `idx` 不参与
                    // 比较（旧键里就没有它），它只用于诊断/稳定性。
                    let mut ranked: Vec<(SourceClass, u32, u8, usize, String)> = cands
                        .iter()
                        .enumerate()
                        .map(|(i, u)| {
                            let mut rank = if i == 0 { 0u8 } else { 1u8 };
                            if prefer_backup {
                                rank = 1 - rank;
                            }
                            (
                                classify_source(u),
                                // 第三级排序键 = 会话级 host 失败分：与播放窗口候选链
                                // 排序（`window/player.rs` 构建 retry_sources 时同样用
                                // `host_error_score`）保持一致。此前两处口径不同——本处
                                // 选主源时完全不看失败分，于是"本会话刚失败过一次（未达
                                // 熔断阈值）的镜像"仍会被选成主源，用户需要再撞一次才
                                // 知道它不可用。失败分一律为 0 时行为不变。
                                host_error_score(u),
                                rank,
                                i,
                                u.clone(),
                            )
                        })
                        .collect();
                    // **失败分必须先于 base/backup rank（2026-09-02）**：旧键序
                    // (class, rank, score) 下 base_url（rank 0）无论死过多少次都
                    // 压过健康 backup（rank 1）——镜像熔断后"改用官方选路"仍选中
                    // 同一死 host 作主源，Toast 宣称换源而实际没换（用户反馈
                    // "提示换了官方源还是播不出"的直接根源）。score 提前 → 本会话
                    // 死过的 host 在同类内沉到健康候选之后，主源真正避开它。
                    //
                    // `sort_by_key` 是稳定排序：同键保持构建顺序（= 原下标序），
                    // 与旧实现逐字一致。
                    ranked.sort_by_key(|(class, score, rank, _, _)| (*class, *score, *rank));
                    let (primary_class, _, _, primary_idx, primary_raw) = &ranked[0];
                    if *primary_class == SourceClass::Pcdn {
                        diag("[play_url] 全部候选均为 PCDN/MCDN → 主源强制替换镜像 host");
                    } else if *primary_idx != 0 {
                        diag("[play_url] base_url 为 PCDN/MCDN 节点 → 主源改用官方 backup 直链");
                    }
                    let primary =
                        finish_video_url_with(primary_raw, mirror_override, force_official);
                    stream.dash_video = Some(primary.clone());
                    // 落盘时**只留 host + 路径前缀，去掉 query**。
                    //
                    // 排查镜像 QoS/签名失效类问题时确实需要知道"主源是谁"，所以
                    // 这条日志要保留；但完整直链的 query 里带着 B 站的播放签名
                    // （`deadline` 有效期内可被任何持有者复用），而
                    // `%TEMP%\bili-rs-diag.log` 同机任意进程都能读——等于把一段
                    // 短期凭据平铺在磁盘上。host + 路径足以回答"走的是镜像还是
                    // 官方、是不是 mcdn/PCDN 路径"，签名字段对排查没有增量。
                    diag(format!(
                        "[play_url] 主源: {}",
                        redact_url_for_log(&primary)
                    ));
                    // 自愈备用：次优候选**原样**（仅 strip_bw，不做镜像重写）。
                    // 镜像模式下主源已是用户镜像重写，备用再重写等于同一镜像
                    // 换参数——毫无多样性；B站原配直链才是真正的异源退路。
                    // 原样 PCDN 候选由播放窗口候选链的"PCDN 垫底"排序兜住。
                    // ⚠️ 备用源**同样绝不 PCDN**（2026-10-16 修）：原实现只 `strip_bw`，
                    // 而 `ranked[1]` 完全可能是 PCDN/MCDN 候选（排序只是把它排到后面，
                    // 并没有剔除）→ 主源一旦失败，自愈会**切到垃圾节点**。
                    // 用 `no_pcdn_url` 而非 `finish_video_url`：后者在镜像模式下会把
                    // 备用也重写成同一个用户镜像（等于没有异源退路），而这里只要
                    // "剔除 PCDN + 保留异源"这两件事。
                    stream.alt_video_url = ranked
                        .get(1)
                        .map(|(_, _, _, _, u)| no_pcdn_url(u))
                        .filter(|a| a.as_str() != primary.as_str());
                    if let Some(alt) = stream.alt_video_url.clone() {
                        diag(format!(
                            "[play_url] 备用: {}",
                            redact_url_for_log(&alt)
                        ));
                    }
                }
                // 全 TF 直链流（/v1/resource/，镜像域名不服务该路径）或候选全被
                // 剔除：兜底取首条 base_url（PCDN 检测会替换镜像 host，TF 直链
                // 经官方代理转发；播放失败由自愈换源兜底）
                if stream.dash_video.is_none()
                    && let Some(s) = dash.video.iter().find(|s| !s.base_url.is_empty())
                {
                    stream.dash_video = Some(finish_video_url(&s.base_url));
                    // ★★★ 这条兜底路径**绕过了 `video_pick`**，所以它必须自己
                    // 回填同一组字段，否则本轮建立的不变量在这里是破的
                    // （2026-10-06 审查抓出：这是全文件唯一一处设了 `dash_video`
                    // 却没设 `actual_qn` / `codec` / `codec_name` / `bandwidth`
                    // 的地方）。
                    //
                    // 漏掉的后果不是"少几个显示字段"，而是**下游按 0 当未知**：
                    //   · `current_qn = 0` → 画质按钮显示"自动"、诊断窗显示"未知"，
                    //     分P 切换的 `.max(16)` 会**请求 360P**、自愈重拉 `qn = 0`、
                    //     编码切换也用 `qn = 0`
                    //   · `current_codec = None` → 编码按钮永久禁用显示"编码 —"，
                    //     而画面正在播
                    //   · ABR 用 `qn_demand_bps(0)` 落进兜底档，**严重低估需求**、
                    //     不会降档
                    stream.actual_qn = s.id;
                    stream.codec = crate::model::Codec::from_codecs(&s.codecs);
                    stream.codec_name = s.codecs.clone();
                    stream.video_bandwidth = Some(s.bandwidth);
                    diag(format!(
                        "[pick] TF 兜底（全候选被剔除）→ id={} codec={} bw={}（未经 stream_sort_key）",
                        s.id, s.codecs, s.bandwidth
                    ));
                }
            // **先选流、再只为它挑 URL**：`pick_audio_url` 对每个候选做 `Url::parse` +
            // `strip_bw`（带 `bw=` 时还要把 query 全量收集成 `Vec<(String,String)>`），
            // 而原实现对**每一条**音频流都跑完整套，最后只采用 id 最大的那条。
            // 音频流数量少（通常 1~3 条），但这是纯白做的部分。
            // 平局语义不变：`max_by_key` 对相等键取**后者**，`dash.audio` 的
            // 顺序与 B 站下发一致（与原来完全一样）。
            let audio_url = dash
                .audio
                .iter()
                .filter(|s| !s.base_url.is_empty())
                .max_by_key(|s| s.id)
                .and_then(|s| {
                    let mut candidates = Vec::with_capacity(1 + s.backup_url.len());
                    candidates.push(s.base_url.clone());
                    candidates.extend(s.backup_url.iter().cloned());
                    pick_audio_url(&candidates)
                })
                .or_else(|| {
                    dash.audio
                        .iter()
                        .find(|s| !s.base_url.is_empty())
                        .map(|s| finish_audio_url(&s.base_url))
                });
            if let Some(url) = audio_url {
                stream.dash_audio = Some(url);
            }
            // 音频备用链：与主音频不同源的首个 backup 直链（自愈第二跳用）。
            // 借用比较（`as_deref()`）而不是先 `clone()` 整条 URL —— 主音频直链
            // 是几百字节的签名 URL，为一次相等比较克隆一份纯属浪费。
            stream.alt_audio_url = dash
                .audio
                .iter()
                .filter(|s| !s.base_url.is_empty())
                .flat_map(|s| s.backup_url.iter().cloned())
                .map(|u| finish_audio_url(&u))
                .find(|u| Some(u.as_str()) != stream.dash_audio.as_deref());
            // DASH 双流任一缺失：记录原因，供 MP4 兜底仍失败时提示用户
            if stream.dash_video.is_none() || stream.dash_audio.is_none() {
                let missing = match (stream.dash_video.is_none(), stream.dash_audio.is_none()) {
                    (true, true) => "视频/音频流均缺失",
                    (true, false) => "视频流缺失",
                    (false, true) => "音频流缺失",
                    (false, false) => unreachable!("guard 已排除双流齐全"),
                };
                diag(format!(
                    "[play_url] DASH 不完整 bvid={} cid={} qn={qn}: {missing}",
                    bvid.as_str(),
                    cid.get()
                ));
                stream.error = Some(missing.to_string());
            }
            } else {
                diag(format!(
                    "[play_url] DASH 无流数据 bvid={} cid={} qn={qn}",
                    bvid.as_str(),
                    cid.get()
                ));
                // ★ 把**响应原貌**打全（2026-10-06 用户反馈"个别视频在官方
                // APP 能播、这里显示找不到地址"）。
                //
                // 为什么必须打全：这个分支的原因**至少有四种**，而它们的修法**完全
                // 相反**，日志若只写"未返回流数据"就等于什么也没说：
                //   1. `dash` 为 null           → 请求形状不对（fnval/平台）
                //   2. `dash.video[]` 为空      → 服务端压档 / 稿件权限
                //   3. 有流但 `base_url` 全空    → 服务端只给了 TF 试看链
                //   4. `code`/`message` 非成功但没走 Err 分支（信封层吞掉）
                // 不区分就上兜底 = 又一次"读别的项目源码猜 B 站行为"，本轮已经
                // 这样错过三轮。所以先留证据，再定兜底。
                diag(format!(
                    "[play_url:empty] bvid={} cid={} qn={qn} result={:?} message={:?} \
                     quality={} dash_is_none={} durl={} support_formats={}",
                    bvid.as_str(),
                    cid.get(),
                    data.result,
                    data.message,
                    data.quality,
                    data.dash.is_none(),
                    data.durl.as_ref().map_or(0, |d| d.len()),
                    data.support_formats.len(),
                ));
                // `accept_*` 上面已被 `qualities` 移走，这里单独从 `qualities`
                // 反查（它就是 `accept_quality` 与 `accept_description` 的 zip，
                // 信息等价，且不用再动已移走的字段）。
                diag(format!(
                    "[play_url:empty] 声称档位 accept={:?}",
                    qualities
                        .iter()
                        .map(|(q, d)| format!("{q}:{d}"))
                        .collect::<Vec<_>>()
                ));
                stream.error = Some("DASH 未返回流数据".to_string());
            }
        }
        Err(e) => {
            let msg = friendly_play_error(&e, "DASH 拉流失败");
            diag(format!(
                "[play_url] DASH 拉流失败 bvid={} cid={} qn={qn}: {e}",
                bvid.as_str(),
                cid.get()
            ));
            // 番剧 / 影视兜底：UGC 拒绝的 PGC 稿件用同一个 cid 走 PGC 接口。
            // 只有真的拿到视频流才采用（见 pgc_fallback_stream 的说明），
            // 拿不到就保留上面那条 UGC 的失败原因。
            match pgc_fallback_stream(service, cid.get(), qn).await {
                Some((pgc_stream, pgc_qualities)) => {
                    stream = pgc_stream;
                    qualities = pgc_qualities;
                }
                None => stream.error = Some(msg),
            }
        }
    }
    // 无 MP4 兜底（本客户端只走 DASH 播放，用户明确要求不使用 MP4 直链）。
    // DASH 双流任一缺失/拉流失败时 `stream.error` 已在上方记录原因，
    // UI 据此展示可操作提示；不再串行降级重试拖慢 detail 加载。
    (stream, qualities)
}

/// 切换画质：重新拉取指定 qn 的可播放流（DASH，无 MP4 兜底）。
/// 服务端按权限降级，返回的 actual_qn 即生效画质。
pub fn play_stream_for_qn(bvid: &str, cid: u64, qn: u64) -> Result<PlayStream, String> {
    play_stream_for_qn_with_cdn(bvid, cid, qn, None)
}

/// 指定 CDN 重拉播放流（镜像自动降级用）：cdn_override=Some("default") 时
/// 忽略用户镜像偏好按 B站自动分配选路。仅影响本次拉取，不改持久化设置。
pub fn play_stream_for_qn_with_cdn(
    bvid: &str,
    cid: u64,
    qn: u64,
    cdn_override: Option<&str>,
) -> Result<PlayStream, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        Ok(fetch_play_stream(service, &bvid, cid, qn, cdn_override).await.0)
    })
}

/// 探测客户端全局复用：open 视频时对 dash 双流/MP4/镜像/原始地址连续 HEAD 探测，
/// 每次新建 Client = 每次重建连接池（丢 TCP 复用 + 重复 TLS 握手），连续探测同一
/// CDN 多个地址时明显更慢。全局单例 + 请求级 3s 超时。
static URL_PROBE_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// 播放 URL 预探测（HEAD，后台执行）：可连接性快速验证，
/// 避免 Erika open 时网络卡死 UI 线程。3s 超时快速判定，
/// 缩短"点击播放 → 开始播放"的等待
pub fn probe_url(url: &str) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let client = URL_PROBE_CLIENT.get_or_init(|| {
            Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(3))
                .build()
                .expect("build probe client")
        });
        let mut req = client.head(url);
        // 身份头必须与真正拉流时一致（见 `api::http` 模块注释）：探测结论要
        // 代表播放表现，否则会挑到"探测快、拉流被限速"的地址。
        for (k, v) in BILI_HEADERS {
            req = req.header(*k, *v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("连接失败: {e}"))?;
        let status = resp.status().as_u16();
        // 2xx 或 403（CDN 拒绝 HEAD 但 GET 可用）视为可连接
        if status == 403 || (200..300).contains(&status) {
            Ok(())
        } else {
            Err(format!("HTTP {status}"))
        }
    })
}

/// PCDN/MCDN 兜底镜像：default/backup 模式下候选全是 PCDN 时强制替换的
/// 目标 host。选 ali——「屏蔽PCDN/CDN 优选」两油猴脚本均以阿里云为默认/
/// 推荐，「CDN Switcher」中文环境默认同为 ali，实测普遍最快；且 mirror
/// 域名对 mcdn 的 upgcxcode 路径同样可用。海外用户手动选 aliov/alib
/// （已在 cdn::CDN_LIST），不按系统地区自动切——兜底仅在极端场景生效，
/// 不值得为此引入地区检测 API。
const PCDN_FALLBACK_MIRROR: &str = "upos-sz-mirrorali.bilivideo.com";

/// mcdn TF 直链官方代理（PiliPlus 同款策略）：`/v1/resource/` 直链仅
/// TF 节点提供、镜像域名不服务该路径，直接 GET 常 403；B站自家代理以
/// `?url=` 转发，是 TF-only 视频唯一可靠的播放通道。
const MCDN_TF_PROXY: &str = "proxy-tf-all-ws.bilivideo.com";

/// TF 直链判定（/v1/resource/ 路径，host 为 IP 或 mcdn 域名）
fn is_tf_direct(url: &str) -> bool {
    url.contains("/v1/resource/")
}

/// 把 TF 直链包装为官方代理转发地址（PiliPlus `_proxyTf` 同款）
fn wrap_tf_proxy(url: &str) -> String {
    let encoded = Serializer::new(String::new())
        .append_pair("url", url)
        .finish();
    format!("https://{MCDN_TF_PROXY}/?{encoded}")
}

/// 候选源质量分级（绝不 PCDN 选源策略的核心，见 fetch_play_stream）。
/// Ord 序即优先级：Mirror > Official > Pcdn。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SourceClass {
    /// 官方 mirror 域名：upos-*/proxy-* + bilivideo/akamaized + /upgcxcode/
    /// + 非 302（PiliPlus `_mirrorRegex`；Range 支持好、速度稳）
    Mirror,
    /// 官方直链：非 mirror 但也非 PCDN（区域节点 cn-*、bcache、302 跳转等）
    Official,
    /// PCDN/MCDN 边缘节点——**绝不直接使用**：连接慢、并发 Range 支持差、
    /// 周期性饥饿；仅替换镜像 host 后可用
    Pcdn,
}

/// 候选 URL 分级（参考油猴「屏蔽视频pcdn地址」PCDN_REGEX
/// `mcdn\.bilivideo|edge\.mountaintoys\.cn` + bilibili-accelerator 的
/// P2P 后缀/302/裸IP 黑名单 + PiliPlus mirror 正则，并按实测扩充）。
fn classify_source(url: &str) -> SourceClass {
    let parsed = Url::parse(url).ok();
    let host = parsed
        .as_ref()
        .and_then(|u| u.host_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if is_pcdn_host(parsed.as_ref(), &host) {
        return SourceClass::Pcdn;
    }
    let is_upgcxcode = url.contains("/upgcxcode/");
    // 正常 mirror：upos-*/proxy-* + bilivideo/akamaized + /upgcxcode/ + 非 302
    let is_mirror = is_upgcxcode
        && (host.starts_with("upos-") || host.starts_with("proxy-"))
        && (host.contains(".bilivideo.") || host.contains(".akamaized."))
        && !host.contains("302");
    if is_mirror {
        SourceClass::Mirror
    } else {
        SourceClass::Official
    }
}

/// 已知 P2P/PCDN 域名后缀（油猴 bilibili-accelerator 实测清单）。按后缀
/// 匹配——同一 PCDN 厂商会给每个会话发随机子域（`b-xxx.mountaintoys.cn`），
/// 不能只盯 `edge.` 前缀。
const PCDN_HOST_SUFFIXES: &[&str] = &[
    ".szbdyd.com",      // B站 P2P 调度域名
    ".mountaintoys.cn", // PCDN 边缘（edge.mountaintoys.cn 及裸子域）
    ".nexusedgeio.com", // PCDN 边缘
    ".ahdohpiechei.com", // PCDN 边缘
];
/// 伪装成官方 mirror 的 P2P host：域名是 bilivideo.com 但实为 P2P 节点
/// （bilibili-accelerator 实测；按 host 规则会被误判成正常 Mirror）。
const PCDN_HOST_EXACT: &[&str] = &["upos-sz-mirror14b.bilivideo.com"];

/// 裸 IP host（mcdn 调度下发的直链常用；upgcxcode 路径可换镜像域名）。
fn is_bare_ip_host(host: &str) -> bool {
    let mut parts = host.split('.');
    parts.clone().count() == 4
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// PCDN/MCDN host 判定（合并三脚本规则：屏蔽PCDN + CDN优选 +
/// bilibili-accelerator，并按实测扩充）。误伤面已核对：官方 mirror 全部
/// 走标准 443，域名无 mcdn/edge/p2p/302 字样、不落在 P2P 厂商后缀内。
/// 1. `mcdn`：B站 P2P 缓存节点（`xy-*.mcdn.bilivideo.com/.cn`、`cache.mcdn`）；
/// 2. `.edge.` / `edge.` 前缀：PCDN 边缘域名（实测 `*.edge.mountaintoys.cn`）；
/// 3. 已知 P2P 厂商后缀 + 伪装 mirror 的 P2P host（见上方两个清单）；
/// 4. `p2p`：P2P 加速节点（`upos-sz-p2pfast.bilivideo.com`）；
/// 5. `upos-*` 第一段 DNS label 含 `302`：302 跳转到家宽 P2P 节点
///    （bilibili-accelerator；PiliPlus mirror 正则同样排除 302）；
/// 6. 裸 IP host、非标端口（PCDN 常用 `:4483`）、`os=mcdn` 参数
///    （mcdn 调度直链，host 可能伪装成 IP/普通域名）。
fn is_pcdn_host(parsed: Option<&url::Url>, host: &str) -> bool {
    if host.contains("mcdn")
        || host.contains(".edge.")
        || host.starts_with("edge.")
        || host.contains("p2p")
    {
        return true;
    }
    if PCDN_HOST_SUFFIXES.iter().any(|s| host.ends_with(s))
        || PCDN_HOST_EXACT.contains(&host)
    {
        return true;
    }
    if host.starts_with("upos-")
        && host.split('.').next().is_some_and(|label| label.contains("302"))
    {
        return true;
    }
    if is_bare_ip_host(host) {
        return true;
    }
    if parsed.is_some_and(|u| u.query_pairs().any(|(k, v)| k == "os" && v == "mcdn")) {
        return true;
    }
    parsed.is_some_and(|u| u.port().is_some_and(|p| p != 80 && p != 443))
}

/// 候选 URL 是否为原始 PCDN/MCDN（未被镜像重写）。pub：播放窗口构建自愈
/// 候选链时据此把原始 PCDN 候选排到末位垫底。
///
/// ✅ **BiliDesk 的「PCDN 双判」要求本项目已经满足**（2026-10-06 核对）：
/// BiliDesk 的实测结论是"只看域名会漏掉伪装 PCDN"——它拿到过
/// `mv0bz14m.edge.mountaintoys.cn`，域名完全看不出 PCDN 特征，但 query 里带
/// `os=mcdn`，所以必须同时查域名与 query。
///
/// 本函数的 `is_pcdn_host` 第 6 条就是查 `os=mcdn`（见那里的注释），
/// **且**覆盖得比 BiliDesk 更宽（另有 `p2p` / `302` / 裸 IP / 非标端口）。
/// 即 BiliDesk 那条吸收项在本项目**无需改动**，记在这里是为了让下一次对照
/// 不要重复怀疑。
///
/// ⚠️ **仍未验证的是另一件事**：可换 host 的**模板**边界。BiliDesk 实测
/// `*.mcdn.bilivideo.cn` 模板换 9 家镜像 **36/36 全 403**（签名与该 host 绑死），
/// 而本项目的 `replace_mirror_host` 只按 `/upgcxcode/` 路径判断、不看模板 host，
/// 代码注释还断言"mirror 域名对 mcdn 同样 200"（无探针记录）。
/// **在 256KB 分段模型下这个结论必须重新实测**（BiliDesk 的数字来自
/// 256KB/3s/连续 GET，本项目是 64KB/2s/含建连），实测矩阵出结果前
/// **不要**直接删掉 `PCDN_FALLBACK_MIRROR` 这条兜底替换。
/// 详见 `docs/research/bilidesk-cdn-playurl-delta.md`。
/// 会话级 host 失败计分：自愈换源跳过某源（state=Error）时记一次。
/// 用途有二：① 候选链排序——错误多的 host 垫底（用户镜像死了 → 自动先试
/// 官方/兜底镜像，不再每个视频都先撞一次死源）；② 镜像熔断——用户所选
/// 镜像本会话失败 ≥2 次 → 该视频改用官方选路（见 fetch_play_stream）。
/// 进程级（不持久化）——下次启动给镜像"改过自新"的机会。
fn host_errors_cell() -> &'static Mutex<HashMap<String, u32>> {
    use std::sync::OnceLock;
    static CELL: OnceLock<Mutex<HashMap<String, u32>>> =
        OnceLock::new();
    CELL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 失败计分表的 key 上限。
///
/// 为什么需要：值早就有 99 的封顶，key 却**只增不减**。而按本文件
/// `PCDN_HOST_SUFFIXES` 的注释，PCDN 厂商"会给每个会话发随机子域"
/// （`b-xxx.mountaintoys.cn`）——长时间播放（一次几小时、边看边换视频）会
/// 持续把新 host 塞进这张表，进程常驻内存里堆一串**永远不会再被查一次**的
/// 死 key。
///
/// 为什么是"满时淘汰"而不是"按主域归并"：归并（`xxx.bilivideo.com` →
/// `bilivideo.com`）会把**不同镜像**的失败分混在一起（mirrorali 死过 2 次
/// 会让 mirrorhw 一起垫底），直接破坏这个计分表的用途——它要排的是"哪一个
/// host 不可用"，粒度必须是 host。淘汰则只损失"很久以前失败过的 host 少了
/// 一点权重"，不影响当下排序。
///
/// 淘汰策略说明：`HashMap` 没有顺序，这里不做 LRU（要额外维护一张时序表），
/// 用"满了就整体清空"——表本来就是**短窗口经验**，清空后几条新失败会迅速把
/// 当下真正有问题的 host 重新顶上去（而真正死了的镜像走的是独立的熔断计数，
/// 不在这张表里）。256 个 host ≈ 一整个会话见过的所有镜像/PCDN 子域量级。
const HOST_ERRORS_CAP: usize = 256;

/// 记一次 host 失败（url 取 host 计数；进程内累加，封顶防溢出）
pub fn note_host_error(url: &str) {
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    if host.is_empty() {
        return;
    }
    let mut map = host_errors_cell().lock().unwrap();
    if map.len() >= HOST_ERRORS_CAP && !map.contains_key(&host) {
        // 见 HOST_ERRORS_CAP：满表整体清空，保住"当下有问题的 host"的排序质量
        diag(format!(
            "[play_url] host 失败计分表达到上限 {HOST_ERRORS_CAP}，清空重新累计"
        ));
        map.clear();
    }
    let e = map.entry(host).or_insert(0);
    *e = e.saturating_add(1).min(99);
}

/// 候选 URL 的 host 失败分（无记录 = 0）
pub fn host_error_score(url: &str) -> u32 {
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    host_errors_cell().lock().unwrap().get(&host).copied().unwrap_or(0)
}

/// 把播放直链压成"可安全落盘的排查串"：保留 scheme + host + **路径前缀**，
/// 丢掉整个 query（签名/时效/token 参数全在那里）。
///
/// 路径前缀取到第三个 `/` 之后（如在 PCDN 无关的普通路径上退化为整条路径）：
/// `https://upos-sz-mirrorali.bilivideo.com/upgcxcode/12/34/` —— 这已经足够
/// 回答排查需要的全部问题（走的哪个 host、是不是 `/upgcxcode/`、
/// 是不是 `/v1/resource/` TF 直链），而签名再也没了。
///
/// 解析失败（罕见）时连 host 都给不出来，返回固定的占位串而不是原样输出——
/// 宁可少一条排查线索，也不把带签名的串写进磁盘。
fn redact_url_for_log(url: &str) -> String {
    let Ok(parsed) = Url::parse(url) else {
        return "<无法解析的 URL，已省略>".to_string();
    };
    let host = parsed.host_str().unwrap_or("?");
    let path = parsed.path();
    // 取路径前 3 段：/upgcxcode/12/34/xxxx.m4s → /upgcxcode/12/34/
    let mut prefix = String::new();
    let mut count = 0;
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        prefix.push('/');
        prefix.push_str(seg);
        count += 1;
        if count >= 3 {
            break;
        }
    }
    if prefix.is_empty() {
        prefix.push('/');
    }
    format!("{host}{prefix}/…（已去除签名参数）")
}

pub fn is_pcdn_url(url: &str) -> bool {
    matches!(classify_source(url), SourceClass::Pcdn)
}

/// 把 `/upgcxcode/` 直链的 host 替换为指定 mirror 域名（清非标端口 + 去 bw）。
/// 非 upgcxcode 路径原样返回——mirror 域名只服务 upgcxcode 路径（TF 直链
/// `/v1/resource/` 不可替换）。
pub(crate) fn replace_mirror_host(url: &str, mirror_host: &str) -> String {
    if !url.contains("/upgcxcode/") {
        return strip_bw(url);
    }
    match Url::parse(url) {
        Ok(mut u) => {
            if u.set_host(Some(mirror_host)).is_ok() {
                // mirror 域名标准 443；原 mcdn URL 的 :4483 端口必须清掉
                let _ = u.set_port(None);
                strip_bw(u.as_str())
            } else {
                strip_bw(url)
            }
        }
        Err(_) => strip_bw(url),
    }
}

/// 视频 URL 绝不 PCDN 后处理（主源/TF 兜底共用，读全局用户设置）：
/// - 镜像模式：host 统一替换为用户所选镜像（[`finish_video_url_with`] 的
///   mirror 分支，host 来自 [`cdn::resolve_host`]）；
/// - default/backup 模式：保持官方直链；仅当候选本身是 PCDN/MCDN 时强制
///   替换为兜底镜像（签名不绑 host，见 [`replace_mirror_host`] 文档）——油猴
///   「CDN 优选」脚本对 mcdn 同样是替换镜像域名，而非使用代理。
fn finish_video_url(url: &str) -> String {
    finish_video_url_with(url, None, false)
}

/// 带镜像覆盖的版本（镜像自动降级/指定镜像重拉时用）：mirror_host 为
/// Some 时忽略全局设置，强制替换为该镜像 host。
///
/// `force_official` = **本会话已判定所选镜像不可用**（镜像熔断：同一 host
/// 连续失败 ≥3 次，见本文件 `mirror_dead`）→ 跳过一切镜像重写，落回"官方
/// 直链优先 + 仅 PCDN 兜底替换"路径。没有这个开关，熔断后仍会把 host 重写
/// 成那个已死的镜像（`mirror_override` 与熔断判据来自同一个 `active_host`），
/// 用户看到的就是"提示改用官方选路、实际还是同一个死 host"。
///
/// TF 直链任何模式下都走官方代理转发（镜像域名不服务 `/v1/resource/` 路径）。
fn finish_video_url_with(url: &str, mirror_host: Option<&str>, force_official: bool) -> String {
    if is_tf_direct(url) {
        return wrap_tf_proxy(url);
    }
    if !force_official {
        if let Some(host) = mirror_host {
            return replace_mirror_host(url, host);
        }
        // 取 host 必须走 `current_host()`：它覆盖内置枚举 + 自定义节点 + 区域
        // 节点三种选路（`cdn::current().host` 会把后两种静默当成"不替换"）
        if let Some(host) = cdn::current_host() {
            return replace_mirror_host(url, &host);
        }
    }
    if is_pcdn_url(url) {
        return replace_mirror_host(url, PCDN_FALLBACK_MIRROR);
    }
    strip_bw(url)
}

/// 按所选 CDN 生成多源候选 URL：mirror 域名替换 host（保留 path+签名），
/// default/backup（无 host）保持 B站原直链。供 player 构建无缝换 host
/// 候选列表（与 `apply_cdn` 共用同一替换逻辑，保证字节一致）。
///
/// `cdn_name` 可以是内置枚举名、[`cdn::CUSTOM_NAME`] 或 `node:<host>`
/// ——后者是 PiliNara 的区域节点表选路（`cdn::resolve_host` 统一解析）。
/// 这个 host 是否属于"**绝不用于播放**"的垃圾节点（PCDN / MCDN / 第三方 edge 域 / 裸 IP）。
///
/// 与 [`is_pcdn_url`] 是同一套意图，但**只看 host**。为什么必须单独有这个函数：
/// 自适应选路是从 Erika 的 `active_host`（"当前实际在用哪个 host"）**反推**线路名
/// 再塞进统计池的（见 `prefs::net_adaptive::Engine::plan`），那条路径拿到的是裸
/// host、**不经过任何 URL 过滤**。于是 B 站下发的 PCDN/edge 节点会从那里漏进候选池，
/// 甚至被选成"当前线路"（2026-10-18 实测：自适应模式下当前线路是
/// `grv231b.edge.mountaintoys.cn`，延迟 772ms、评分 0.29，却"保持当前线路"）。
pub(crate) fn is_junk_media_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() {
        // 空 host 不是"垃圾"，是"这条选路不替换 host"（`default` / `backup`）——
        // 它们必须留下，否则官方直链这条最后的退路会被误杀。
        return false;
    }
    // 裸 IP：PCDN 调度常见形态
    if h.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    // 任何一级标签是 `mcdn` / `edge` 的都是 B 站的分发调度域：
    // `xy112.mcdn.bilivideo.cn`、`edge.mountaintoys.cn`、
    // `grv231b.edge.mountaintoys.cn` 都在这里被拦下。
    //
    // ⚠️ **刻意不在这里做"后缀白名单"**：自定义节点允许用户填任意第三方镜像域
    // （见 `api::cdn::normalize_custom_host` 的说明），拿白名单在这里过滤会把它
    // 误杀。白名单只用于**不受信来源**——节点表解析那条路径（`cdn_nodes`）。
    h.split('.').any(|l| l == "mcdn" || l == "edge")
}

pub(crate) fn cdn_candidate_url(base: &str, cdn_name: &str) -> String {
    match resolve_host(cdn_name) {
        Some(host) => replace_mirror_host(base, &host),
        // ⚠️ 没有 host 覆盖的选项（「自动选择（B站调度）」/「官方备用地址」等）
        // **同样必须绝不 PCDN**。原实现直接 `base.to_string()`，而 B 站下发的
        // base 经常就是 PCDN/MCDN 节点（`*.mcdn.bilivideo.cn` / 裸 IP / 非标端口）
        // —— 于是最常用的"官方自己决定"选路反而把垃圾节点**原样送进候选链**，
        // 实测开播前探测最终就选中了 mcdn（2026-10-16 用户反馈：坚决不要 PCDN/MCDN）。
        None => no_pcdn_url(base),
    }
}

/// **绝不 PCDN** 的最小后处理：PCDN/MCDN → 兜底镜像；其余仅去 bw。
///
/// 与 [`finish_video_url`] 的区别是**不读全局镜像设置**（不做用户镜像重写）。
/// 用在两类位置：
/// - 必须剔除 PCDN、但要**保留异源多样性**的候选（自愈备用源、无 host 覆盖的选路）；
/// - 音频直链（音频不走用户镜像，走官方直链策略）。
fn no_pcdn_url(url: &str) -> String {
    if is_tf_direct(url) {
        return wrap_tf_proxy(url);
    }
    if is_pcdn_url(url) {
        replace_mirror_host(url, PCDN_FALLBACK_MIRROR)
    } else {
        strip_bw(url)
    }
}

/// 音频 URL 绝不 PCDN 后处理：音频不走用户镜像（官方直链策略），仅当
/// 候选本身是 PCDN/MCDN 时强制替换为兜底镜像；TF 直链走官方代理转发。
fn finish_audio_url(url: &str) -> String {
    no_pcdn_url(url)
}

/// 自愈第三跳候选：把 upgcxcode 直链 host 换成 PCDN 兜底镜像。仅当重写后
/// 与原 URL 不同（原 host 不是兜底镜像、且路径可替换）才返回 Some——
/// 镜像模式下主源=用户镜像、备用=原始直链，这条提供真正异源的最后一跳
/// （用户所选镜像整体抽风时仍能落到可用节点）。
pub fn fallback_mirror_url(url: &str) -> Option<String> {
    let rewritten = replace_mirror_host(url, PCDN_FALLBACK_MIRROR);
    (rewritten != strip_bw(url)).then_some(rewritten)
}

/// 删除 bw 带宽限速查询参数（保留其余参数——签名校验只覆盖 uparams 白名单）
fn strip_bw(url: &str) -> String {
    if !url.contains("bw=") {
        return url.to_string();
    }
    match Url::parse(url) {
        Ok(mut u) => {
            let filtered: Vec<(String, String)> = u
                .query_pairs()
                .filter(|(k, _)| k != "bw")
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            u.query_pairs_mut().clear().extend_pairs(filtered);
            u.to_string()
        }
        Err(_) => url.to_string(),
    }
}

/// 从候选 URL 列表选择可播地址（移植 PiliPlus `VideoUtils.getCdnUrl` 规则，
/// 音频版：不替换 CDN host，仅避开 mcdn 边缘节点）：
/// 1. **正常 mirror**（upos-*/tf-* 的 bilivideo/akamaized 域名 + /upgcxcode/
///    路径 + 非 os=mcdn、非 302 节点）→ 立即返回（B站直链，Range 支持好）；
/// 2. **mcdn upgcxcode 节点**（mcdn 边缘域名/302/bcache + upgcxcode 路径，
///    如 `*.edge.mountaintoys.cn:4483`）→ 次选兜底（HEAD 200 但并发 Range
///    支持差、偶发数据异常）；
/// 3. **mcdn TF 节点**（/v\d/resource 或 mcdn.bilivideo 域名）→ 最差兜底
///    （经官方代理 proxy-tf-all-ws 转发，直链常 403）；
/// 4. 全无 → 最后一个候选。
///
/// 绝不 PCDN：第 2-4 档命中 PCDN/MCDN（classify_source）时强制替换镜像
/// host（finish_audio_url）；区域节点 cn-* 等官方直链原样保留。
///
/// 统一 strip_bw（B站下发 URL 默认带 bw 带宽限速参数，如 bw=84445≈84KB/s）。
///
/// PiliPlus 原文（video_utils.dart `getCdnUrl`）：遍历 playUrls 按
/// `_mirrorRegex`（正常 mirror）/`_mCdnTfRegex`（mcdn TF）/upgcxcode 分类，
/// 正常 mirror 立即返回，mcdn 仅兜底；音频（disableAudioCDN）不换 host。
fn pick_audio_url(candidates: &[String]) -> Option<String> {
    let mut mcdn_upgcxcode: Option<String> = None;
    let mut mcdn_tf: Option<String> = None;
    let mut last: Option<String> = None;
    for url in candidates {
        let parsed = Url::parse(url).ok();
        let host = parsed.as_ref().and_then(|u| u.host_str()).unwrap_or("");
        let is_mcdn_os = parsed
            .as_ref()
            .is_some_and(|u| u.query_pairs().any(|(k, v)| k == "os" && v == "mcdn"));
        let is_upgcxcode = url.contains("/upgcxcode/");
        // 正常 mirror：upos-*/tf-* + bilivideo/akamaized + /upgcxcode/ + 非 302
        //（PiliPlus `_mirrorRegex`：upos-\w+-(?!302)\w+|(?:upos|proxy)-tf-）
        let is_mirror = is_upgcxcode
            && (host.starts_with("upos-") || host.starts_with("proxy-"))
            && (host.contains(".bilivideo.") || host.contains(".akamaized."))
            && !host.contains("302");
        if is_mirror && !is_mcdn_os {
            return Some(strip_bw(url));
        }
        // mcdn TF：IP 或 mcdn.bilivideo 域名 + /v\d/resource（PiliPlus `_mCdnTfRegex`）
        if url.contains("/v1/resource/")
            || (host.contains("mcdn") && host.contains("bilivideo"))
        {
            if mcdn_tf.is_none() {
                mcdn_tf = Some(strip_bw(url));
            }
            continue;
        }
        // 其他 upgcxcode 节点（mcdn 边缘/302/bcache）→ 次级兜底
        if is_upgcxcode && mcdn_upgcxcode.is_none() {
            mcdn_upgcxcode = Some(strip_bw(url));
            continue;
        }
        // **落点是循环体末尾**：`last` 只在"所有候选都没命中前三个分支"时才被
        // 读到，而原实现把它放在循环开头 —— 每次迭代都白克隆一条 URL（命中
        // mirror 就直接 `return`，那次克隆纯属浪费）。放末尾后语义不变：
        // 走 `continue` 的分支必然已经把 `mcdn_*` 填上（`or(last)` 不会读它），
        // 只有"一个分支都不命中"的候选才会成为 `last`。
        last = Some(url.clone());
    }
    mcdn_upgcxcode
        .or(mcdn_tf)
        .or(last)
        .map(|u| finish_audio_url(&u))
}

/// 查询当前账号对视频的互动状态（点赞/投币/收藏；账号联动，未登录报错）。
///
/// 对应 PiliPlus `VideoHttp.videoRelation`：一次请求返回 like/coin/favorite，
/// 播放页进入/换视频时查询，用于点赞/收藏按钮的状态显示（灰→亮）与取消点赞。
pub fn video_relation(bvid: &str) -> Result<VideoRelationStatus, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let params = VideoRelationParams::new(VideoId::Bvid(bvid));
        service
            .client()
            .video()
            .relation(params)
            .await
            // 未登录时这个接口返回 -101 / 412：转成"需要登录后重试"，
            // 播放页据此提示而不是把技术串塞给用户
            .map_err(|e| super::friendly(&e, "互动状态查询失败"))
    })
}

/// 点赞 / 取消点赞（账号联动；未登录返回错误）
pub fn like_video(bvid: &str, like: bool) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        // bpi-rs 语义：1=点赞、2=取消（内部映射 APP 0/1）。传 0 会被
        // validate_like_action 拒绝（"value must be 1 or 2"）→ 取消赞必然失败。
        let val = if like { 1 } else { 2 };
        let params = VideoLikeParams::from_bvid(bvid, val).map_err(|e| e.to_string())?;
        service
            .client()
            .video()
            .like(params)
            .await
            .map_err(|e| super::friendly(&e, "点赞失败"))?;
        Ok(())
    })
}

/// 投币（投 1 币；账号联动）
pub fn coin_video(bvid: &str) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let params = VideoCoinParams::from_bvid(bvid, 1).map_err(|e| e.to_string())?;
        service
            .client()
            .video()
            .coin(params)
            .await
            .map_err(|e| super::friendly(&e, "投币失败"))?;
        Ok(())
    })
}

/// 发送弹幕（账号联动；需登录，csrf 校验失败即未登录）。
/// `progress_ms` 为弹幕在视频中的时间点（毫秒）。
pub fn send_danmaku(bvid: &str, cid: u64, msg: &str, progress_ms: u32) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let cid = Cid::new(cid).map_err(|e| e.to_string())?;
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let params = DanmakuSendParams::new(cid, msg)
            .map_err(|e| e.to_string())?
            .bvid(bvid)
            .progress(progress_ms);
        service
            .client()
            .danmaku()
            .send(params)
            .await
            .map_err(|e| super::friendly(&e, "弹幕发送失败"))?;
        Ok(())
    })
}

/// 上报视频观看进度到 B 站云端（`x/v2/history/report`）。
///
/// B 站历史记录是**账号云同步**的：客户端播放时不调用本接口上报，账号的
/// 历史记录里就不会出现这些视频 → 我的页"历史记录"永远看不到本客户端看过的
/// 内容。播放轮询每 15s 调用一次（播放中 + 位置 > 1s）。
///
/// 后台执行（fire-and-forget），失败静默——上报失败不影响播放，也不应
/// 阻塞 UI 线程（网络差时同步封装会把界面卡住）。未登录跳过（接口需要 csrf）。
///
/// **为什么用 `api::spawn_background` 而不是 `std::thread::spawn`**：
/// 本函数每 15s 被调用一次，1 小时就是 240 次；每次 `thread::spawn` 都要向
/// 内核申请一个线程（默认 1MB 栈 + 一次完整创建/退出），只为跑一个请求然后
/// 立刻死掉。共享 runtime 的 2 个工作线程本来就是为此存在的——直接 `spawn`
/// 一个 task 复用它们，零线程创建。
///
/// 注意 task 内部**直接 `await`，绝不能套 `block_on`**：`spawn` 出来的 task
/// 就跑在 runtime 工作线程上，在那里调 `block_on` 正是 [`Service`] 文档里
/// 禁止的嵌套（现在有兜底 runtime 不至于 panic，但会白白再起一个 runtime，
/// 而且异步函数里本来就能 `await`）。
pub fn report_watch_progress(aid: u64, cid: u64, progress_secs: u64) {
    if aid == 0 || cid == 0 {
        return;
    }
    if !is_logged_in() {
        return;
    }
    spawn_background(async move {
        let service = Service::get();
        let Ok(params) = VideoWatchProgressParams::new(aid, cid) else {
            return;
        };
        let params = params.progress(progress_secs);
        // 失败静默：进度上报是尽力而为，用户不需要知道某一次没上报成功
        let _ = service
            .client()
            .video()
            .report_watch_progress(params)
            .await;
    });
}

/// 收藏视频到指定收藏夹（账号联动；需登录）。
/// `aid` 为视频 aid，`media_id` 为目标收藏夹 id。
///
/// ★ `11201`（已收藏）按**成功**处理：服务端对"重复收藏"回的是失败码，但用户
/// 想要的状态早已成立，弹「收藏失败」是纯误导。判定集中在
/// [`super::is_already_done`]，不要在这里散写。
pub fn favorite_video(aid: u64, media_id: u64) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let params = VideoFavoriteParams::new(aid, [media_id.to_string()], Vec::<String>::new())
            .map_err(|e| e.to_string())?;
        let res = service
            .client()
            .video()
            .favorite(params)
            .await
            .map(|_| ());
        super::swallow_already_done(res, "收藏失败")
    })
}

/// **取消收藏**视频（从指定收藏夹移除；需登录）。
///
/// 用户反馈的交互问题："已经收藏了，再点收藏按钮应该直接取消收藏，而不是又弹出
/// 收藏夹面板让我选一个"。所以需要这条与 `favorite_video` 对称的移除链路。
///
/// `resources` 的格式是 B 站约定的 `"{aid}:{type}"`，视频的 `type = 2`
/// （与收藏时 `VideoFavoriteParams` 内部使用的口径一致）。
/// ⚠️ 格式写错服务端会**静默不删**（返回成功但不生效），所以这里集中拼，
/// 不让调用方各拼各的。
///
/// ★ `11202`（已取消收藏）按**成功**处理，理由同 [`favorite_video`]。
pub fn unfavorite_video(aid: u64, media_id: u64) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let params = FavResourceBatchDeleteParams::new(
            MediaId::new(media_id).map_err(|e| e.to_string())?,
            format!("{aid}:2"),
        )
        .map_err(|e| e.to_string())?;
        let res = service
            .client()
            .fav()
            .delete_resources(params)
            .await
            .map(|_| ());
        super::swallow_already_done(res, "取消收藏失败")
    })
}

/// 关注/取关 UP 主（账号联动；需登录）。`fid` 为目标 UP 主 mid。
///
/// "已关注过"（`22002`）按**成功**处理——用户想要的状态已经成立，报错是纯误导
/// （见 [`super::is_already_done`]）。取关同理走同一出口，播放页与 UP 空间页
/// 才能对同一结果给出一致的按钮状态。
pub fn follow_up(fid: u64, follow: bool) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let action = if follow {
            RelationAction::Follow
        } else {
            RelationAction::Unfollow
        };
        let params = UserModifyRelationParams::new(fid, action)
            .map_err(|e| e.to_string())?
            // 来源：视频页（B站会按来源统计，页面右上角关注按钮即此来源）
            .source(RelationSource::Video);
        // 成功载荷是 `Option<()>`（接口 data 为空对象），归一成 `()` 才能复用
        // `swallow_already_done` 这个统一出口——错误**不要**在这里提前转成
        // String：那个函数需要 `BpiError` 才能读 `code()` 判定 22002，
        // 提前转写就把它降级成普通字符串了。
        let res = service
            .client()
            .user()
            .modify_relation(params)
            .await
            .map(|_| ());
        super::swallow_already_done(res, "关注操作失败")
    })
}

/// `/x/relation` 的 `relation.attribute` 枚举（B 站"我与目标 UP 的关系"）。
///
/// ⚠️ **这套编码和关注列表接口（`/x/relation/followings`、`/fans`）不同**——
/// 列表接口里 `2` 才是"已关注"，单查接口里 `1` 才是。把列表的编码套到单查上，
/// 最常见的"已关注"（`1`）会被判成未关注，于是播放页对**已关注的 UP 仍显示
/// 「＋ 关注」**，而 UP 空间页（走 `/x/space/acc/info` 的 `is_followed` 布尔）
/// 显示「已关注」——两个页面对同一个 UP 给出相反状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelationAttribute {
    /// 未关注
    None,
    /// 已关注
    Following,
    /// 悄悄关注（B 站已下线，保留以防回滚）
    Secret,
    /// 互相关注（我也关注了对方，且对方也关注我）
    Mutual,
    /// 我单向拉黑对方
    BlockedOneWay,
    /// 双向拉黑
    BlockedBoth,
    /// 特别关注
    Special,
    /// 互相拉黑
    BlockedMutual,
    /// 未知编码（服务端新增）
    Unknown,
}

impl RelationAttribute {
    /// 按 B 站单查接口的编码解析。
    fn from_code(code: u64) -> Self {
        match code {
            0 => Self::None,
            1 => Self::Following,
            2 => Self::Secret,
            3 => Self::Mutual,
            4 => Self::BlockedOneWay,
            5 => Self::BlockedBoth,
            6 => Self::Special,
            128 => Self::BlockedMutual,
            _ => Self::Unknown,
        }
    }

    /// 是否算"当前账号关注了这个 UP"（决定按钮显示「＋ 关注」还是「已关注」）。
    ///
    /// 拉黑态（`4/5/128`）**不算已关注**：拉黑与关注是互斥关系，把拉黑显示成
    /// 「已关注」会让用户点一下得到服务端报错（拉黑中无法关注），按钮与真实
    /// 状态对不上。`Unknown` 按未关注处理——宁可让用户多点一次关注（幂等、
    /// 服务端会返回"已关注"），也不要显示一个假的「已关注」。
    fn is_followed(self) -> bool {
        matches!(
            self,
            Self::Following | Self::Secret | Self::Mutual | Self::Special
        )
    }

    /// 是否处于拉黑态（按钮需要给出与普通"未关注"不同的反馈）。
    fn is_blocked(self) -> bool {
        matches!(
            self,
            Self::BlockedOneWay | Self::BlockedBoth | Self::BlockedMutual
        )
    }
}

/// 查询当前账号与 UP 主的关注关系。
///
/// 返回值让调用方能区分三态，而不是只有一个 `bool`：
/// - `followed`：已关注（含悄悄/互关/特别关注）
/// - `blocked`：处于拉黑态，按钮不该显示成普通的「＋ 关注」
/// - 两者皆 `false`：确实未关注
///
/// 三个调用点（播放页关注按钮、UP 空间页关注按钮、后续复用）都读这一个结果，
/// 因此不会出现"空间页说已关注、播放页说未关注"的分裂。
pub fn up_followed(fid: u64) -> Result<bool, String> {
    up_relation(fid).map(|r| r.followed)
}

/// 查询当前账号与 UP 主的关系详情（关注 / 拉黑）。
pub fn up_relation(fid: u64) -> Result<RelationState, String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(fid).map_err(|e| e.to_string())?;
        let params = UserRelationQueryParams::new(mid);
        let detail = service
            .client()
            .user()
            .relation_detail(params)
            .await
            .map_err(|e| super::friendly(&e, "关注状态查询失败"))?;
        // relation 为 null（接口异常/未登录）时按未关注处理，不当作错误
        let attr = detail
            .relation
            .as_ref()
            .and_then(|v| v.get("attribute").and_then(|attr| attr.as_u64()))
            .map(RelationAttribute::from_code)
            .unwrap_or(RelationAttribute::None);
        Ok(RelationState {
            followed: attr.is_followed(),
            blocked: attr.is_blocked(),
        })
    })
}

/// 当前账号与某个 UP 主的关系（关注 / 拉黑）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelationState {
    /// 已关注（含悄悄关注、互相关注、特别关注）
    pub followed: bool,
    /// 处于拉黑态（与 `followed` 互斥）
    pub blocked: bool,
}

/// 测速专用 HTTP client（进程内复用）。
///
/// 测速对多个 CDN 串行执行，此前每个 CDN 都新建一个 client——等于每次都
/// 重建连接池，握手开销（TCP + TLS 各一次 RTT）被算进被测带宽里，低速
/// CDN 的排名因此失真，整体测速也更慢。复用单例后同 host 的连接可续用。
static SPEED_TEST_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

pub(crate) fn speed_test_client() -> &'static reqwest::Client {
    SPEED_TEST_CLIENT.get_or_init(|| {
        Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            // 池化：测速虽然串行，但同一 host 的后续请求（重测、同 CDN
            // 多流）可复用连接，握手不再计入测量窗口。
            .pool_max_idle_per_host(4)
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .expect("build speed test client")
    })
}

/// 把样本直链的 host 换成指定节点，供区域节点表逐节点测速
/// （[`crate::api::cdn_nodes::speed_test_host`]）复用。
///
/// 只有 `/upgcxcode/` 路径可替换（与 [`replace_mirror_host`] 同一约束）；
/// 不可替换或 URL 非法时返回 `None`——此时"测这个节点"本身就是无意义的
/// 操作，应由调用方给出明确失败而不是悄悄测了官方直链。
pub(crate) fn prepare_sample_url(sample_url: &str, host: &str) -> Option<String> {
    if host.is_empty() || !sample_url.contains("/upgcxcode/") {
        return None;
    }
    let mut u = Url::parse(sample_url).ok()?;
    u.set_host(Some(host)).ok()?;
    // 节点都是标准 443（原 mcdn 直链可能带 :4483）
    let _ = u.set_port(None);
    Some(strip_bw(u.as_str()))
}

/// 对单个 CDN 测速：下载样本视频流（最多 8MB / 15s），返回 MB/s
/// 参考 PiliPlus：使用 DASH 视频流（dash baseUrl）测速——dash 走 CDN 优化节点，
/// 速度更能反映真实 CDN 带宽（MP4 durl 直链会被限速/防盗链影响）
/// CDN 测速结果：视频流 + 音频流各自的实际下载速度（MB/s）。
/// 音频流同样是播放关键路径（音频下载停滞 → 音频队列空 → 整个播放等待），
/// 故必须单独测，不能只看视频流——「视频快但音频被限速」的源同样不可用。
pub struct CdnSpeedTest {
    pub video_mbs: f64,
    pub audio_mbs: f64,
}

/// 样本直链（视频 + 音频，低画质 DASH）——**同步包装**。
///
/// 只给"自有线程、不在 runtime 里"的调用方用（`api::node_speed` 的扫描线程）。
/// **已经在 async 上下文里的调用方必须用 [`sample_stream_urls_async`]**，否则会在
/// runtime 里再 `block_on` 一次 → tokio panic（见那个函数的说明）。
pub fn sample_stream_urls() -> Result<(String, Option<String>), String> {
    Service::get().block_on(sample_stream_urls_async())
}

/// 样本直链（视频 + 音频，低画质 DASH）——**async 版本**。
///
/// 抽出来的两个理由：
/// 1. **区域节点全量扫描**要对几百个 host 复用同一条样本直链 —— 每个 host 都重新
///    拉一次 `play_url`，等于把测速变成"对 B 站 API 压测"，也慢得多；
/// 2. **必须提供 async 版本**：`cdn_speed_test` 自己的 async 块里若调同步包装，就会
///    在 runtime 里再 `block_on` 一次 → `Cannot start a runtime from within a
///    runtime`，而那条路径跑在界面库的线程上 → **整个进程 abort**
///    （2026-10-16 用户实测："点开始测速就崩，转两下就没了"）。
async fn sample_stream_urls_async() -> Result<(String, Option<String>), String> {
    let service = Service::get();
    async move {
        let bvid: Bvid = SPEED_TEST_BVID
            .parse()
            .map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let cid = Cid::new(SPEED_TEST_CID).map_err(|e| e.to_string())?;
        // fnval=4048 请求 DASH（含 hdr/4k 标志位，dash 数据在响应里）
        let params = VideoPlayUrlParams::from_bvid(bvid, cid)
            .quality(32)
            .format_flags(4048);
        let data = service
            .client()
            .video()
            .play_url(params)
            .await
            .map_err(|e| e.to_string())?;
        let dash = data.dash.ok_or_else(|| "样本视频无 DASH 地址".to_string())?;
        let video_base = dash
            .video
            .into_iter()
            .filter(|s| !s.base_url.is_empty())
            .map(|s| s.base_url)
            .next()
            .ok_or_else(|| "样本视频无 DASH 视频流".to_string())?;
        let audio_base = dash
            .audio
            .into_iter()
            .filter(|s| !s.base_url.is_empty())
            .map(|s| s.base_url)
            .next();
        Ok((video_base, audio_base))
    }
    .await
}

#[cfg(test)]
mod sample_url_tests {
    use super::*;

    /// 复刻 `main.rs` 的启动序列（数据目录 → `Service::init`）。
    ///
    /// 测试进程不会走 `main`，而 `Service::get()` 在未初始化时会 panic
    /// （`"Service::init() not called"`）—— 那是**测试环境问题**，不是被测逻辑的
    /// 问题，所以这里显式补上。`Once` 保证多测试并行时只跑一次。
    fn ensure_service() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            crate::core::storage::init();
            Service::init();
        });
    }

    /// 回归测试：**在 runtime 内的 async 块里取样本直链不得 panic**。
    ///
    /// 2026-10-16 的真事故：`cdn_speed_test` 的 async 块里调了**同步**包装（其内部
    /// 再 `block_on` 一次）→ tokio 抛 `Cannot start a runtime from within a runtime`
    /// → 那条路径跑在界面库线程上 → **整个进程 abort**（用户侧现象："点开始测速
    /// 就崩，动画转两下就没了"）。
    ///
    /// 网络失败（未登录 / 无网 / 风控）是**允许**的 —— 本测试唯一断言的是"不 panic"。
    #[test]
    fn sample_urls_from_inside_runtime_does_not_panic() {
        ensure_service();
        let r = Service::get().block_on(async { sample_stream_urls_async().await });
        // 能走到这里就说明没 panic；结果本身（Ok/Err）不计较。
        let _ = r;
    }

    /// 对照：自有线程（无 runtime context）调同步包装必须可用 ——
    /// `api::node_speed` 的全量扫描线程走的就是这条。
    #[test]
    fn sync_sample_urls_works_on_a_plain_thread() {
        ensure_service();
        let h = std::thread::spawn(|| sample_stream_urls().is_ok());
        assert!(
            h.join().is_ok(),
            "自有线程里调同步包装不应 panic（否则说明又出现了嵌套 block_on）"
        );
    }

    /// **治本验证**：在 runtime 内的 async 块里调**同步**包装，**不再 panic**。
    ///
    /// 这条替换掉了原先的 `#[should_panic]` 版本 —— 那个版本锁的是"嵌套
    /// `block_on` 必炸"的**旧缺陷**。2026-10-16 把 `Service::block_on` 改成
    /// "在 runtime 内就借一条干净线程跑"之后，这个形状从"必炸"变成了"能跑通"，
    /// 所以断言也跟着反过来：**它必须能返回**。
    ///
    /// 锁住的行为：即使有人再写出"在 async 块里图省事调同步封装"，也不会再把
    /// 整个进程 abort 掉（当天的两次线上崩溃正是这么来的）。
    #[test]
    fn sync_wrapper_inside_runtime_works_after_root_fix() {
        ensure_service();
        let r = Service::get().block_on(async { sample_stream_urls() });
        // 不 panic 即通过；网络失败（Err）是允许的。
        let _ = r;
    }
}

pub fn cdn_speed_test(cdn: &Cdn) -> Result<CdnSpeedTest, String> {
    let service = Service::get();
    service.block_on(async {
        // 1. 取样本播放地址（DASH 流，低画质）
        //    ⚠️ 必须用 **async 版本**：这里是 async 块内部，调同步包装会在 runtime
        //    里再 `block_on` 一次 → tokio panic → 整进程 abort（见其函数说明）。
        let (video_base, audio_base) = sample_stream_urls_async().await?;

        // 2. 组装被测直链：**与播放路径同源**的后处理（TF 代理 / 绝不 PCDN / 去 bw），
        //    再叠加"被测 CDN"的 host 覆盖。
        //
        //    ⚠️ 这里原实现只做 `u.set_host(被测 host)` + 去 bw，**漏了 PCDN 判定**。
        //    而样本直链经常就是 PCDN/MCDN 节点（`*.mcdn.bilivideo.cn` / 裸 IP /
        //    非标端口），这类节点**不对非播放器请求服务** —— 于是视频流测速恒为
        //    `0.00 MB/s`，而音频因为恰好不是 PCDN 一直正常（2026-10-16 实测：
        //    UI 上整列"视 0 KB/s"配"音 14.9 MB/s"）。复用播放路径的两个后处理
        //    函数，测速与播放看到的 URL 就永远同源。
        //
        //    host 走 `resolve_host`：内置枚举 / 自定义节点 / 区域节点三种选路
        //    都能测（早期读 `cdn.host` 会把后两种测成"官方直链速度"）。
        let target_host = resolve_host(cdn.name);
        let video_url: Option<String> = Some(match target_host.as_deref() {
            Some(host) => finish_video_url_with(&video_base, Some(host), false),
            None => finish_video_url(&video_base),
        });
        let audio_url = audio_base.as_deref().map(|base| match target_host.as_deref() {
            Some(host) => replace_mirror_host(&finish_audio_url(base), host),
            None => finish_audio_url(base),
        });

        // 3. 视频流 + 音频流并行测速（音频也是关键路径，不能只看视频）
        //
        // ⚠️ 失败必须**留痕**：原实现 `unwrap_or(0.0)` 把原因吞掉，UI 上只看到
        // `视 0 KB/s`，分不清是"节点不可用"还是"URL 组装错了" —— 2026-10-16 那次
        // 整列视频测速恒为 0 的真因（测速 URL 用了 PCDN 直链）就是被这一点掩盖的。
        // 测速只在设置页手动触发，每次留一行不会刷屏。
        let (video_mbs, audio_mbs) = tokio::join!(
            async {
                match &video_url {
                    Some(u) => match measure_speed(u).await {
                        Ok(v) => v,
                        Err(e) => {
                            diag(format!("[cdn-speed] 视频流测速失败: {e}"));
                            0.0
                        }
                    },
                    None => 0.0,
                }
            },
            async {
                match &audio_url {
                    Some(u) => match measure_speed(u).await {
                        Ok(v) => v,
                        Err(e) => {
                            diag(format!("[cdn-speed] 音频流测速失败: {e}"));
                            0.0
                        }
                    },
                    None => 0.0,
                }
            },
        );
        Ok(CdnSpeedTest {
            video_mbs,
            audio_mbs,
        })
    })
}

/// 下载测速。身份头与拉流同源（Safari UA，B站 CDN 对 Chrome UA 有限速）——
/// 见 [`crate::api::http`]。
async fn measure_speed(test_url: &str) -> Result<f64, String> {
    let mut req = speed_test_client().get(test_url);
    for (k, v) in BILI_HEADERS {
        req = req.header(*k, *v);
    }
    let mut resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }

    // 测速上限：**1.5MB / 3 秒**。整表测速是串行的，单条时限直接决定总时长
    // （旧值 3MB/6s 让"点一次测速"最坏要等两分多钟，体感就是"点了没反应"）。
    // 1.5MB 足够区分带宽档位（本机实测主流节点 10~15MB/s，约 0.1 秒即刷满），
    // 慢节点在 3 秒窗口内也能给出可比较的读数。
    const MAX_BYTES: u64 = 3 * 1024 * 1024 / 2;
    const MAX_DURATION: Duration = Duration::from_secs(3);
    let start = Instant::now();
    let mut downloaded: u64 = 0;
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        downloaded += chunk.len() as u64;
        if downloaded >= MAX_BYTES || start.elapsed() >= MAX_DURATION {
            break;
        }
    }
    let secs = start.elapsed().as_secs_f64().max(0.1);
    Ok(downloaded as f64 / secs / 1024.0 / 1024.0)
}

/// 进度条预览雪碧图元数据（未登录可用；失败一律 Err，调用方降级）。
/// 用法见 window\player.rs 的 sprite 接线；响应字段以 bpi_rs::video::VideoShot 为准。
pub fn videoshot(bvid: &str, cid: u64) -> Result<VideoShot, String> {
    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = bvid.parse().map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let cid = Cid::new(cid).map_err(|e| e.to_string())?;
        let shot = service
            .client()
            .video()
            .videoshot(
                VideoShotParams::new(VideoId::Bvid(bvid))
                    .cid(cid)
                    .with_index(true),
            )
            .await
            .map_err(|e| e.to_string())?;
        // 空 image / 零网格 = 该稿件确实没有预览（上游会返回空表，不视为错误码）
        if shot.image.is_empty() || shot.img_x_len == 0 || shot.img_y_len == 0 {
            return Err("该视频无进度条预览雪碧图".to_string());
        }
        diag(format!(
            "[viewpoint] videoshot 响应：{} 张雪碧图 {}×{} 格，每格 {}×{}，采样 {} 点",
            shot.image.len(),
            shot.img_x_len,
            shot.img_y_len,
            shot.img_x_size,
            shot.img_y_size,
            shot.index.len()
        ));
        Ok(shot)
    })
}

/// 进度条预览雪碧图单页字节的硬超时。
///
/// 与封面下载同理由（`image_cache` 的 `DOWNLOAD_TIMEOUT` 注释）：CDN 黑洞式
/// 挂起时没有超时的 `block_on` 会把后台解码线程永久占住，拖进度条预览从此失联。
/// 8s 取值：一页雪碧图（1600×900 JPEG，数百 KB）比单张封面缩略图大一个量级。
const VIDEOSHOT_FETCH_TIMEOUT: Duration = Duration::from_secs(8);

/// 按 URL 拉取图片字节（进度条预览雪碧图等静态资源；调用方必须在后台线程）。
///
/// 走 `BpiClient`（自带 B 站身份头：UA / Referer / Origin，见 `client.rs` 的
/// `apply_default_headers`）——`//i0.hdslb.com/..` 这类协议相对 URL 需先经
/// [`absolutize_image_url`] 补全 scheme，否则 reqwest 无法解析。
pub fn fetch_image_bytes(url: &str) -> Result<Vec<u8>, String> {
    let service = Service::get();
    service
        .block_on_timeout(
            async {
                let resp = service.client().get(url).send().await?;
                let bytes = resp.bytes().await?.to_vec();
                Ok::<_, reqwest::Error>(bytes)
            },
            VIDEOSHOT_FETCH_TIMEOUT,
        )
        .ok_or_else(|| "获取图片超时".to_string())?
        .map_err(|e| e.to_string())
}

/// 协议相对 URL（`//host/..`）补全为 `https:`；其余原样返回（纯函数，可单测）。
pub fn absolutize_image_url(url: &str) -> String {
    if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_string()
    }
}

#[cfg(test)]
mod relation_attribute_tests {
    use super::*;

    /// 本 bug 的核心断言：`attribute = 1`（**最常见的"已关注"**）必须判为已关注。
    ///
    /// 旧实现写的是 `attr >= 2`（照搬了关注**列表**接口的编码），于是 `1` 被判成
    /// 未关注——播放页对已关注的 UP 显示「＋ 关注」，而 UP 空间页显示「已关注」，
    /// 同一账号两个页面状态相反。
    #[test]
    fn attribute_1_is_followed() {
        assert!(RelationAttribute::from_code(1).is_followed());
    }

    /// `0` 是未关注，不能反过来。
    #[test]
    fn attribute_0_is_not_followed() {
        assert!(!RelationAttribute::from_code(0).is_followed());
    }

    /// 悄悄关注(2) / 互相关注(3) / 特别关注(6) 都是**已关注**，按钮都该显示「已关注」。
    #[test]
    fn all_following_states_count_as_followed() {
        for code in [2, 3, 6] {
            assert!(
                RelationAttribute::from_code(code).is_followed(),
                "attribute={code} 应算已关注"
            );
        }
    }

    /// 拉黑三态（4 单向 / 5 双向 / 128 互相）**不算已关注**——
    /// 显示成「已关注」会让用户点一下撞上服务端拒绝。
    #[test]
    fn blocked_states_are_not_followed_and_marked_blocked() {
        for code in [4, 5, 128] {
            let attr = RelationAttribute::from_code(code);
            assert!(!attr.is_followed(), "attribute={code} 拉黑态不该算已关注");
            assert!(attr.is_blocked(), "attribute={code} 应识别为拉黑态");
        }
    }

    /// 未关注(0) 与拉黑(4/5/128) 都**不是**拉黑态。
    #[test]
    fn unfollowed_states_are_not_blocked() {
        for code in [0, 1, 2, 3, 6] {
            assert!(
                !RelationAttribute::from_code(code).is_blocked(),
                "attribute={code} 不该是拉黑态"
            );
        }
    }

    /// 未知编码按"未关注 + 未拉黑"处理：宁可让用户多点一次关注（幂等、服务端
    /// 会回"已关注"并被按成功吞掉），也不要凭空显示一个假的「已关注」。
    #[test]
    fn unknown_attribute_falls_back_to_unfollowed() {
        for code in [7, 42, 999] {
            let attr = RelationAttribute::from_code(code);
            assert!(!attr.is_followed(), "未知编码 {code} 不该判为已关注");
            assert!(!attr.is_blocked(), "未知编码 {code} 不该判为拉黑");
        }
    }

    /// 关注与拉黑互斥：任何编码都不许同时是两态。这条不变量保证 UI 三分支
    /// （已拉黑 / 已关注 / ＋关注）永远互斥可判。
    #[test]
    fn followed_and_blocked_are_mutually_exclusive() {
        for code in 0..=130u64 {
            let attr = RelationAttribute::from_code(code);
            assert!(
                !(attr.is_followed() && attr.is_blocked()),
                "attribute={code} 同时被判成已关注和拉黑"
            );
        }
    }

    /// 「已关注过」（`22002`）按成功处理——目标状态已达成，报错是纯误导。
    #[test]
    fn already_followed_business_code_is_success() {
        let err = bpi_rs::BpiError::Api {
            code: 22002,
            message: "已经关注过TA了".to_string(),
            category: bpi_rs::ErrorCategory::Business,
        };
        assert!(
            crate::api::is_already_done(&err),
            "22002（已关注过）应按成功处理"
        );
    }
}

#[cfg(test)]
mod videoshot_tests {
    use super::*;
    use crate::api;

    /// 临时实测探针（跑完删除）
    #[test]
    fn probe_videoshot_index_live() {
        api::Service::init();
        for (bvid, cid) in [
            ("BV1NGZtBwELa", 36085892352u64),
            ("BV1RxDVYcEKZ", 26644776245u64),
        ] {
            match videoshot(bvid, cid) {
                Ok(shot) => println!(
                    "[probe] {bvid}/{cid} → image={} index={} first={:?}",
                    shot.image.len(),
                    shot.index.len(),
                    shot.index.first()
                ),
                Err(e) => println!("[probe] {bvid}/{cid} → Err {e}"),
            }
        }
    }

    /// 真实响应形态：协议相对 CDN 地址（见 sprite.rs 模块注释的实测样例）
    #[test]
    fn protocol_relative_url_gets_https_scheme() {
        assert_eq!(
            absolutize_image_url("//i0.hdslb.com/bfs/videoshot/123.jpg"),
            "https://i0.hdslb.com/bfs/videoshot/123.jpg"
        );
    }

    #[test]
    fn absolute_urls_pass_through_unchanged() {
        assert_eq!(
            absolutize_image_url("https://i0.hdslb.com/bfs/videoshot/123.jpg"),
            "https://i0.hdslb.com/bfs/videoshot/123.jpg"
        );
        assert_eq!(
            absolutize_image_url("http://example.com/a.jpg"),
            "http://example.com/a.jpg"
        );
        assert_eq!(absolutize_image_url(""), "");
    }
}


/// `playable_ceiling` 的行为锁定 —— **本 bug 的核心**。
///
/// 现象（2026-10-06 实测）：请求 `qn=80` 时服务端返回 `data.quality = 64`
/// （像"只给了 720P"），但 `dash.video[]` 里 **id=80 的 1920x1080 流确实存在
/// 且带可播放地址**。用 `data.quality` 当选流天花板会把 1080P 过滤掉。
#[cfg(test)]
mod ceiling_tests {
    use super::playable_ceiling;

    /// 复刻那次实测的响应形状：`quality` 报 64，但 dash 里有 id=80。
    #[test]
    fn ceiling_uses_dash_streams_not_reported_quality() {
        let raw = serde_json::json!({ "from": "local", "result": "suc", "message": "", "format": "", "timelength": 100, "accept_format": "", "accept_description": [], "accept_quality": [], "video_codecid": 0, "seek_param": "start", "seek_type": "offset", "support_formats": [], "last_play_time": -1, "last_play_cid": 0, "quality": 64,
            "dash": { "audio": [], "duration": 100, "video": [
                { "id": 80, "codecs": "avc1.x", "bandwidth": 1000, "mimeType": "video/mp4", "baseUrl": "https://x/80.m4s", "backupUrl": [] },
                { "id": 64, "codecs": "avc1.x", "bandwidth": 1000, "mimeType": "video/mp4", "baseUrl": "https://x/64.m4s", "backupUrl": [] },
                { "id": 32, "codecs": "avc1.x", "bandwidth": 1000, "mimeType": "video/mp4", "baseUrl": "https://x/32.m4s", "backupUrl": [] },
                { "id": 16, "codecs": "avc1.x", "bandwidth": 1000, "mimeType": "video/mp4", "baseUrl": "https://x/16.m4s", "backupUrl": [] }
            ]}
        });
        let d: bpi_rs::video::videostream_url::PlayUrlResponseData =
            serde_json::from_value(raw).expect("实测形状应能解析");
        assert_eq!(d.quality, 64, "服务端确实声称 64");
        assert_eq!(
            playable_ceiling(&d, 120),
            80,
            "天花板必须是 dash 里真实存在的 80，而不是声称的 64"
        );
    }

    /// 没有可播地址的流**不参与**天花板（否则会选到一个空地址的流）。
    #[test]
    fn streams_without_base_url_do_not_raise_the_ceiling() {
        let raw = serde_json::json!({ "from": "local", "result": "suc", "message": "", "format": "", "timelength": 100, "accept_format": "", "accept_description": [], "accept_quality": [], "video_codecid": 0, "seek_param": "start", "seek_type": "offset", "support_formats": [], "last_play_time": -1, "last_play_cid": 0, "quality": 64,
            "dash": { "audio": [], "duration": 100, "video": [
                { "id": 80, "codecs": "avc1.x", "bandwidth": 1000, "mimeType": "video/mp4", "baseUrl": "", "backupUrl": [] },
                { "id": 64, "codecs": "avc1.x", "bandwidth": 1000, "mimeType": "video/mp4", "baseUrl": "https://x/64.m4s", "backupUrl": [] }
            ]}
        });
        let d: bpi_rs::video::videostream_url::PlayUrlResponseData =
            serde_json::from_value(raw).expect("应能解析");
        assert_eq!(
            playable_ceiling(&d, 120),
            64,
            "base_url 为空的 id=80 不能当天花板 —— 那条流播不了"
        );
    }

    /// 没有 dash（durl 单文件模式）时退回 `quality`，不能返回 0。
    #[test]
    fn falls_back_to_quality_when_no_dash() {
        let raw = serde_json::json!({ "from": "local", "result": "suc", "message": "", "format": "", "timelength": 100, "accept_format": "", "accept_description": [], "accept_quality": [], "video_codecid": 0, "seek_param": "start", "seek_type": "offset", "support_formats": [], "last_play_time": -1, "last_play_cid": 0, "quality": 720, "durl": [] });
        let d: bpi_rs::video::videostream_url::PlayUrlResponseData =
            serde_json::from_value(raw).expect("应能解析");
        assert_eq!(playable_ceiling(&d, 120), 720);
    }

    /// dash 存在但一条可播地址都没有 → 退回 `quality`（而不是 0，
    /// 0 会让 `id <= 0` 把所有流都过滤掉）。
    #[test]
    fn falls_back_when_dash_has_no_playable_stream() {
        let raw = serde_json::json!({ "from": "local", "result": "suc", "message": "", "format": "", "timelength": 100, "accept_format": "", "accept_description": [], "accept_quality": [], "video_codecid": 0, "seek_param": "start", "seek_type": "offset", "support_formats": [], "last_play_time": -1, "last_play_cid": 0, "quality": 480,
            "dash": { "audio": [], "duration": 100, "video": [
                { "id": 80, "codecs": "avc1.x", "bandwidth": 1000, "mimeType": "video/mp4", "baseUrl": "", "backupUrl": [] }
            ]}
        });
        let d: bpi_rs::video::videostream_url::PlayUrlResponseData =
            serde_json::from_value(raw).expect("应能解析");
        assert_eq!(playable_ceiling(&d, 120), 480);
    }
}

/// `parse_cn_count` 的行为锁定。
///
/// 单独一个模块而不是并进上面那些：那些测的是 URL 规范化，这里测的是
/// **中文计数文本 → 数字**，两者唯一的共同点是都在同一个源文件里。
#[cfg(test)]
mod cn_count_tests {
    use super::parse_cn_count;

    /// 纯整数（无量级后缀）。
    #[test]
    fn plain_integers() {
        assert_eq!(parse_cn_count("545"), Some(545));
        assert_eq!(parse_cn_count("0"), Some(0));
        assert_eq!(parse_cn_count("9999"), Some(9999));
    }

    /// `万` 量级：这是首页推荐流最常见的形态（`7.8万播放`）。
    #[test]
    fn ten_thousands() {
        assert_eq!(parse_cn_count("7.8万"), Some(78_000));
        assert_eq!(parse_cn_count("7.8万播放"), Some(78_000));
        assert_eq!(parse_cn_count("1万"), Some(10_000));
        assert_eq!(parse_cn_count("20.4万"), Some(204_000));
    }

    /// `亿` 量级。
    #[test]
    fn hundred_millions() {
        assert_eq!(parse_cn_count("1.2亿"), Some(120_000_000));
        assert_eq!(parse_cn_count("1.2亿播放"), Some(120_000_000));
    }

    /// 上游给几位小数就留几位 —— **不做提前四舍五入**。
    /// `7.85万` → 78500，而不是为了"和 `fmt_count` 的 `{:.1}` 对齐"降成 7.8万。
    /// 锁定这条是因为它反直觉：改的人会觉得"对齐展示口径"是显然的改进，
    /// 而那实际上是在丢上游明确给出的信息。
    #[test]
    fn extra_decimal_digits_are_kept_not_pre_rounded() {
        assert_eq!(parse_cn_count("7.85万"), Some(78_500));
        assert_eq!(parse_cn_count("7.85"), Some(7)); // 无量级时按 f64→u64 向零截断
        assert_eq!(parse_cn_count("7.99万"), Some(79_900));
    }

    /// 开头不是数字 → 认不出来，返回 `None`（调用方落 `view = 0`）。
    ///
    /// 覆盖"诚实失败"这条设计意图：宁可显示 0，也不显示一个猜出来的错数字。
    #[test]
    fn non_numeric_input_is_rejected() {
        assert_eq!(parse_cn_count(""), None);
        assert_eq!(parse_cn_count("   "), None);
        assert_eq!(parse_cn_count("播放"), None);
        assert_eq!(parse_cn_count("已看过"), None);
        assert_eq!(parse_cn_count("-5万"), None);
        assert_eq!(parse_cn_count(".5万"), None);
        // 小数点后没有数字 → 小数部分整体不成立，只取整数部分
        assert_eq!(parse_cn_count("7."), Some(7));
        // 多个小数点只认第一个：`7.8.9` 的数字前缀是 `7.8`，`万` 被第二个点挡住
        assert_eq!(parse_cn_count("7.8.9万"), Some(7));
    }

    /// 尾部有别的词也不影响——只取**最长合法数字前缀**。
    #[test]
    fn trailing_words_after_the_number_are_ignored() {
        assert_eq!(parse_cn_count("545次观看"), Some(545));
        assert_eq!(parse_cn_count("3.2万次播放"), Some(32_000));
        // 未知量级后缀按"无后缀"处理（B 站若新增单位，宁可少乘也不乘错）
        assert_eq!(parse_cn_count("5千"), Some(5));
    }

    /// 前后空白要容忍（上游字段常带 padding）。
    #[test]
    fn surrounding_whitespace_is_tolerated() {
        assert_eq!(parse_cn_count("  7.8万播放  "), Some(78_000));
    }
}

#[cfg(test)]
mod subtitle_vtt_sanitize_tests {
    use super::*;

    #[test]
    fn four_digit_millis_carry_into_the_next_second() {
        let out = sanitize_vtt("WEBVTT\n\n00:00:09.1000 --> 00:00:10.1000\nHello\n");
        assert!(out.contains("00:00:10.000 --> 00:00:11.000"), "{out}");
        assert_eq!(out.as_bytes().last(), Some(&b'\n'));
    }

    #[test]
    fn zero_length_cue_gets_a_readable_duration() {
        let out = sanitize_vtt("WEBVTT\n\n00:00:06.000 --> 00:00:06.000\nHello\n");
        assert!(out.contains("00:00:06.000 --> 00:00:07.000"), "{out}");
    }

    #[test]
    fn cue_settings_after_end_timestamp_are_preserved() {
        let out = sanitize_vtt("WEBVTT\n\n00:00:01.000 --> 00:00:02.000 align:start\nHi\n");
        assert!(out.contains("00:00:01.000 --> 00:00:02.000 align:start"), "{out}");
    }
}
