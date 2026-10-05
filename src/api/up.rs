//! UP 主空间服务：空间信息 + 投稿视频列表（bpi-rs user 模块封装）
//!
//! 空间页数据：`x/space/acc/info`（昵称/头像/签名/等级/空间头图/关注态）+
//! `x/relation/stat`（关注数/粉丝数）并发拉取。投稿列表走
//! `x/space/wbi/arc/search`（每页 30，带总数 → 无限滚动判底）。
//!
//! 网络请求一律经 [`super::friendly`] 转写成中文：空间页是**未登录也会打开**
//! 的页面（搜 UP 主、点头像都能进来），而 `x/space/*` 对未登录/被隐私设置的
//! 账号会返回 -404/-403 之类业务码——`friendly` 能把它们说成"需要登录后重试"
//! "无权访问该内容"，比透传 `API错误 [-404]: ...` 有用得多。
//!
//! 注意：**参数构造**失败（`Mid::new`、`with_page` 越界）走的是
//! `e.to_string()`——那是本地校验错，属于编程错误而非网络/业务错误，
//! 转写层没有更贴切的说法，保持原样便于定位。

use bpi_rs::ids::Mid;

use super::Service;
use bpi_rs::dynamic::DynamicSpaceFeedParams;
use bpi_rs::dynamic::all::DynamicItem;
use bpi_rs::ids::SeasonId;
use bpi_rs::user::UserRelationStatParams;
use bpi_rs::user::UserSpaceParams;
use bpi_rs::user::UserUploadedVideosParams;
use bpi_rs::video::VideoCollectionHomeSeasonsSeriesParams;
use bpi_rs::video::VideoCollectionSeasonsArchivesParams;
use bpi_rs::video::VideoCollectionSeriesArchivesParams;
use bpi_rs::video::collection::Archive;
use crate::core::diag::diag;

/// B 站图片 URL 协议补全：动态/合集接口常返回 `//i0.hdslb.com/...`
/// 协议相对路径，直接喂给 WinUI Image 加载失败（投稿接口是完整 http）。
fn fix_url(u: &str) -> String {
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u.to_string()
    }
}

/// UP 主空间信息（UI 层模型）
#[derive(Debug, Clone)]
pub struct UpSpaceModel {
    pub mid: u64,
    pub name: String,
    pub face: String,
    pub sign: String,
    pub level: u8,
    /// 空间头图（个人页顶部 banner；部分用户无 → None）
    pub top_photo: Option<String>,
    /// 当前登录态是否已关注该用户（查自己时恒为 false，UI 隐藏关注按钮）
    pub is_followed: bool,
    /// TA 关注的人数
    pub following: u64,
    /// 关注 TA 的人数（粉丝）
    pub follower: u64,
}

/// UP 主投稿视频（UI 层模型）
#[derive(Debug, Clone)]
pub struct UpVideoItem {
    pub bvid: String,
    pub title: String,
    pub cover: String,
    /// 时长文本（B 站直接返回 "10:30" 形式）
    pub length: String,
    pub play: u64,
    /// 发布时间戳（秒）→ 卡片"3 天前 / MM-DD"相对时间
    pub created: u64,
    /// 弹幕数（动态接口为字符串数字）
    pub danmaku: u64,
}

/// UP 主的合集/系列（UI 层模型）。is_season 区分合集（season）与系列（series），
/// 两者拉视频的接口不同。
#[derive(Debug, Clone, PartialEq)]
pub struct UpCollection {
    /// season_id 或 series_id
    pub id: u64,
    pub is_season: bool,
    pub name: String,
    pub cover: String,
    pub total: u64,
}

/// UP 主动态（UI 层模型；从原始 JSON 抽取渲染所需字段）
#[derive(Debug, Clone)]
pub struct UpDynamic {
    pub id: String,
    /// 发布者头像（动态卡片头部）
    pub avatar: String,
    /// 发布者昵称
    pub uname: String,
    /// 类型标记："视频"/"图文"/"文字"/"转发"（渲染徽标用）
    pub kind: &'static str,
    /// 正文文本（转发 = 转发者的话）
    pub text: String,
    /// 被转发内容摘要（仅转发动态）
    pub orig_text: Option<String>,
    /// 发布时间展示串（"3小时前"/"昨天"/"02-14 10:30"）
    pub pub_time: String,
    /// 配图（≤3 张；视频动态为空）
    pub images: Vec<String>,
    /// 视频动态附带的稿件卡片
    pub video: Option<UpVideoItem>,
    /// **专栏（opus）id**：图文 / 文字动态的正文载体。
    ///
    /// 没有它这类动态就点不开——用户看到一整条图文动态，点了没反应（既没有视频
    /// 可跳播放器，也没有 cvid 可开阅读窗）。B 站动态接口把它放在
    /// `major.opus.id`（图文的 `major.opus` 节点）与 `major.opusJumpUrl` 里的
    /// `opus/<id>` 两种位置，两处都取，取不到就 `None`（卡片不提供点击）。
    pub opus_id: Option<i64>,
    /// 点赞数
    pub like: u64,
    /// 评论数
    pub comment: u64,
}

/// 投稿视频分页页。
#[derive(Debug, Clone)]
pub struct UpVideoPage {
    pub items: Vec<UpVideoItem>,
    /// 投稿总数（page.count；"投稿 · N" + 无限滚动判底用）
    pub total: u64,
}

/// 拉取 UP 主空间信息（头像/昵称/签名/等级/头图/关注态 + 粉丝/关注数）。
/// 两个接口顺序拉取（各自短超时；任一失败整体报错——头部缺数据不如报错重试）。
pub fn up_space(mid: u64) -> Result<UpSpaceModel, String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(mid).map_err(|e| e.to_string())?;
        let info = service
            .client()
            .user()
            .space_info(UserSpaceParams::new(mid))
            .await
            .map_err(|e| super::friendly(&e, "UP 主空间加载失败"))?;
        // 关系数独立请求：失败不致命（粉丝数显示 0，头部照常渲染）
        let (following, follower) = match service
            .client()
            .user()
            .relation_stat(UserRelationStatParams::new(mid))
            .await
        {
            Ok(stat) => (stat.following, stat.follower),
            Err(e) => {
                // diag 而非 eprintln：见 core/diag.rs 模块注释（GUI stderr 可能丢弃）。
                diag(format!(
                    "[up_space] relation_stat mid={mid} 失败（按 0 显示）: {e}"
                ));
                (0, 0)
            }
        };
        Ok(UpSpaceModel {
            mid: info.mid.get(),
            name: info.name,
            face: info.face,
            sign: info.sign,
            level: info.level,
            top_photo: info.top_photo.filter(|s| !s.is_empty()),
            is_followed: info.is_followed,
            following,
            follower,
        })
    })
}

/// 拉取 UP 主投稿视频列表（分页；B 站每页最大 30，带总数）。
/// `order`: 0=最新发布(Pubdate) 1=最多播放(Click)——PiliPlus 同款排序切换。
pub fn up_videos_ordered(mid: u64, page: u32, order: u8) -> Result<UpVideoPage, String> {
    use bpi_rs::user::UserUploadedVideoOrder;
    let order = match order {
        1 => UserUploadedVideoOrder::Click,
        _ => UserUploadedVideoOrder::Pubdate,
    };
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(mid).map_err(|e| e.to_string())?;
        let params = UserUploadedVideosParams::new(mid)
            .with_order(order)
            .with_page(page.max(1))
            .map_err(|e| e.to_string())?;
        let data = service
            .client()
            .user()
            .uploaded_videos(params)
            .await
            .map_err(|e| super::friendly(&e, "UP 主投稿加载失败"))?;
        let items = data
            .list
            .videos
            .into_iter()
            .map(|v| UpVideoItem {
                bvid: v.bvid.as_str().to_string(),
                title: v.title,
                cover: v.pic,
                length: v.length,
                play: v.play,
                created: v.created,
                danmaku: 0,
            })
            .collect();
        Ok(UpVideoPage {
            items,
            total: data.page.count,
        })
    })
}

/// 兼容入口：默认最新发布。
pub fn up_videos(mid: u64, page: u32) -> Result<UpVideoPage, String> {
    up_videos_ordered(mid, page, 0)
}

/// UP 主的合集/系列列表（home/seasons_series 一次拉全，含每个合集的封面与数量）。
pub fn up_collections(mid: u64) -> Result<Vec<UpCollection>, String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(mid).map_err(|e| e.to_string())?;
        let data = service
            .client()
            .video()
            .home_seasons_series(VideoCollectionHomeSeasonsSeriesParams::new(
                mid,
            ))
            .await
            .map_err(|e| super::friendly(&e, "合集列表加载失败"))?;
        let lists = data.items_lists;
        let mut out: Vec<UpCollection> = lists
            .seasons_list
            .into_iter()
            .map(|s| UpCollection {
                id: s.meta.season_id,
                is_season: true,
                name: s.meta.name,
                cover: s.meta.cover,
                total: s.meta.total,
            })
            .collect();
        out.extend(lists.series_list.into_iter().map(|s| UpCollection {
            id: s.meta.series_id,
            is_season: false,
            name: s.meta.name,
            cover: s.meta.cover.unwrap_or_default(),
            total: s.meta.total,
        }));
        Ok(out)
    })
}

/// 拉取合集/系列内的视频（分页，每页 30）。
pub fn up_collection_videos(
    mid: u64,
    coll: &UpCollection,
    page: u32,
) -> Result<UpVideoPage, String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(mid).map_err(|e| e.to_string())?;
        let (items, total) = if coll.is_season {
            let data = service
                .client()
                .video()
                .seasons_archives_list(
                    VideoCollectionSeasonsArchivesParams::new(
                        mid,
                        SeasonId::new(coll.id).map_err(|e| e.to_string())?,
                    )
                    .with_page_num(page.max(1) as u64)
                    .map_err(|e| e.to_string())?
                    .with_page_size(30)
                    .map_err(|e| e.to_string())?,
                )
                .await
                .map_err(|e| super::friendly(&e, "合集内容加载失败"))?;
            let total = data.page.total;
            (archives_to_items(data.archives), total)
        } else {
            let data = service
                .client()
                .video()
                .series_archives(
                    VideoCollectionSeriesArchivesParams::new(mid, coll.id)
                        .map_err(|e| e.to_string())?
                        .with_page_num(page.max(1) as u64)
                        .map_err(|e| e.to_string())?
                        .with_page_size(30)
                        .map_err(|e| e.to_string())?,
                )
                .await
                .map_err(|e| super::friendly(&e, "合集内容加载失败"))?;
            let total = data.page.total;
            (archives_to_items(data.archives), total)
        };
        Ok(UpVideoPage { items, total })
    })
}

/// bpi Archive → UI 视频条目（时长秒 → "mm:ss"，播放量取 stat.view）
fn archives_to_items(archives: Vec<Archive>) -> Vec<UpVideoItem> {
    archives
        .into_iter()
        .map(|a| UpVideoItem {
            bvid: a.bvid,
            title: a.title,
            cover: a.pic,
            length: format!("{}:{:02}", a.duration / 60, a.duration % 60),
            play: a.stat.view,
            created: a.pubdate,
            danmaku: 0,
        })
        .collect()
}

/// UP 主空间动态（游标分页）。返回 (条目, 下一页 offset, has_more)。
pub fn up_dynamics(
    mid: u64,
    offset: Option<String>,
) -> Result<(Vec<UpDynamic>, Option<String>, bool), String> {
    let service = Service::get();
    service.block_on(async {
        let mid = Mid::new(mid).map_err(|e| e.to_string())?;
        let mut params = DynamicSpaceFeedParams::new(mid);
        if let Some(o) = &offset {
            params = params.offset(o.clone());
        }
        let data = service
            .client()
            .dynamic()
            .space_feed(params)
            .await
            .map_err(|e| super::friendly(&e, "UP 主动态加载失败"))?;
        let items = data.items.into_iter().map(parse_dynamic).collect();
        let next = if data.offset.is_empty() {
            None
        } else {
            Some(data.offset)
        };
        Ok((items, next, data.has_more))
    })
}

/// 从原始 JSON 抽取动态渲染字段（modules 是无类型 Value；结构见
/// bilibili-API-collect dynamic 文档——字段缺失按空值兜底，脏数据跳过）。
/// 段落 JSON → 纯文本（para_type=1 文本 + 4 引用的文字节点；RICH 节点取 text）
fn collect_paragraphs_text(paragraphs: &serde_json::Value) -> String {
    let mut out = String::new();
    if let Some(arr) = paragraphs.as_array() {
        for p in arr {
            if p["para_type"].as_i64() != Some(1) && p["para_type"].as_i64() != Some(4) {
                continue;
            }
            if let Some(nodes) = p["text"]["nodes"].as_array() {
                for n in nodes {
                    if let Some(w) = n["word"]["words"].as_str() {
                        out.push_str(w);
                    } else if let Some(t) = n["rich"]["text"].as_str() {
                        out.push_str(t);
                    }
                }
            }
            out.push('\n');
        }
    }
    out.trim().to_string()
}

/// 被转发内容摘要（递归嵌套转发，最多 3 层；带 "@作者: " 前缀——B 站官方样式）
fn collect_orig_summary(orig: &DynamicItem, depth: usize) -> String {
    let author = orig.modules["module_author"]["name"]
        .as_str()
        .unwrap_or_default();
    let mut text = collect_paragraphs_text(&orig.modules["module_content"]["paragraphs"]);
    if text.is_empty() {
        for key in ["description", "title"] {
            if let Some(t) = orig.modules["module_dynamic"]["major"]["opus"][key].as_str() {
                if !t.is_empty() {
                    text = t.to_string();
                    break;
                }
            }
        }
    }
    if text.is_empty() {
        if let Some(t) = orig.modules["module_dynamic"]["major"]["archive"]["title"].as_str() {
            text = format!("【视频】{t}");
        }
    }
    // 嵌套转发：本层无内容 → 递归取被转发内容
    if text.is_empty() && depth < 3 {
        if let Some(inner) = &orig.orig {
            text = collect_orig_summary(inner, depth + 1);
        }
    }
    if text.is_empty() {
        text = "转发动态".to_string();
    }
    if author.is_empty() {
        text
    } else {
        format!("@{author}: {text}")
    }
}

fn parse_dynamic(item: DynamicItem) -> UpDynamic {
    let modules = &item.modules;
    let author = &modules["module_author"];
    let content = &modules["module_content"];
    let mdyn = &modules["module_dynamic"];

    // 类型标记
    let kind = match item.type_field.as_str() {
        "DYNAMIC_TYPE_AV" => "视频",
        "DYNAMIC_TYPE_DRAW" => "图文",
        "DYNAMIC_TYPE_WORD" => "文字",
        "DYNAMIC_TYPE_FORWARD" => "转发",
        _ => "动态",
    };

    // 正文兜底链：paragraphs 文本 → major.opus.description → major.opus.title
    // （新图文动态的正文常在 opus 里，module_content 为空——用户反馈动态空白横条）
    let mut text = collect_paragraphs_text(&content["paragraphs"]);
    if text.is_empty() {
        for key in ["description", "title"] {
            if let Some(t) = mdyn["major"]["opus"][key].as_str() {
                if !t.is_empty() {
                    text = t.to_string();
                    break;
                }
            }
        }
    }
    // 转发：orig 在条目顶层，递归提取被转发内容（带 @作者 前缀）
    let orig_text = if item.type_field == "DYNAMIC_TYPE_FORWARD" {
        item.orig
            .as_deref()
            .map(|o| collect_orig_summary(o, 0))
    } else {
        None
    };

    // 视频稿件卡片（DYNAMIC_TYPE_AV 的 major.archive；封面字段为 cover 非 pic）
    let archive = &mdyn["major"]["archive"];
    let video = if archive["bvid"].as_str().is_some() {
        let pic_raw = archive["cover"]
            .as_str()
            .or_else(|| archive["pic"].as_str())
            .unwrap_or_default();
        Some(UpVideoItem {
            bvid: archive["bvid"].as_str().unwrap_or_default().to_string(),
            title: archive["title"].as_str().unwrap_or_default().to_string(),
            cover: fix_url(pic_raw),
            length: archive["duration_text"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            play: archive["stat"]["view"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
            danmaku: archive["stat"]["danmaku"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            created: author["pub_ts"].as_i64().unwrap_or(0).max(0) as u64,
        })
    } else {
        None
    };

    // 配图：draw.items[].src（旧）或 opus.pictures[].url（新图文），最多 3 张
    let mut images: Vec<String> = Vec::new();
    if let Some(arr) = mdyn["major"]["draw"]["items"].as_array() {
        for it in arr {
            if let Some(src) = it["src"].as_str() {
                images.push(fix_url(src));
            }
        }
    }
    if images.is_empty() {
        if let Some(arr) = mdyn["major"]["opus"]["pictures"].as_array() {
            for it in arr {
                if let Some(u) = it["url"].as_str() {
                    images.push(fix_url(u));
                }
            }
        }
    }
    images.truncate(3);

    // 互动数（点赞/评论；动态接口的 stat.count 是数字）
    let like = modules["module_stat"]["like"]["count"].as_i64().unwrap_or(0);
    let comment = modules["module_stat"]["comment"]["count"]
        .as_i64()
        .unwrap_or(0);

    // 专栏 id：图文/文字动态的正文载体，**两处都取**（实测两种形态都存在）
    //   ① `major.opus.id`                     —— 图文动态
    //   ② `major.opusJumpUrl` 里的 `opus/<id>` —— 文字动态
    // 取不到就 `None`：这类动态没有可打开的目标，卡片不给整卡点击（宁可不可点，
    // 也不要点了没反应）。
    let opus_id = mdyn["major"]["opus"]["id"]
        .as_i64()
        .or_else(|| mdyn["major"]["opus"]["jump_url"].as_str().and_then(parse_opus_id))
        .or_else(|| {
            mdyn["major"]["opusJumpUrl"]
                .as_str()
                .and_then(parse_opus_id)
        });

    UpDynamic {
        id: item.id_str,
        avatar: fix_url(author["face"].as_str().unwrap_or_default()),
        uname: author["name"].as_str().unwrap_or_default().to_string(),
        kind,
        text,
        orig_text,
        pub_time: author["pub_time"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        images,
        video,
        opus_id,
        like: like.max(0) as u64,
        comment: comment.max(0) as u64,
    }
}

/// 从 `opusJumpUrl` 里抠出专栏 id。
///
/// 形如 `//www.bilibili.com/opus/1234567890` 或
/// `https://www.bilibili.com/opus/1234567890/?...` —— 取路径段里最后一段数字即可。
/// 抠不出返回 `None`（不猜：猜错了会打开别人的文章）。
///
/// **必须先剥掉 query / fragment**。旧实现直接对整串 `rsplit('/')`，而它自己的
/// 文档就列了 `…/opus/123/?…` 这种形态 —— 那种 URL 的最后一段是 `123`（`/?` 在
/// 后面）或 `123?x=1`（无尾斜杠时），后一种含 `?` **不是纯数字** → 直接返回
/// `None`。而 `None` 的后果是这类动态**不给整卡点击**（见调用点的设计），用户
/// 看到的是"点了没反应"，且没有任何报错。
fn parse_opus_id(jump_url: &str) -> Option<i64> {
    let path = jump_url
        .split(['?', '#'])
        .next()
        .unwrap_or(jump_url)
        .trim_end_matches('/');
    path.rsplit('/')
        .find(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|seg| seg.parse::<i64>().ok())
}

#[cfg(test)]
mod tests {
    use super::parse_opus_id;

    /// `opusJumpUrl` 的真实形态（协议相对 + 绝对 + 带 query 两种）。
    ///
    /// 这条测试的价值全在**带 query 的两种**上：旧实现对它们返回 `None`，而 `None`
    /// 的后果是"动态点了没反应"（不给整卡点击），既无报错也无提示。
    #[test]
    fn parse_opus_id_handles_the_shapes_the_bili_api_actually_returns() {
        // 文档里列的两种
        assert_eq!(parse_opus_id("//www.bilibili.com/opus/1234567890"), Some(1234567890));
        assert_eq!(
            parse_opus_id("https://www.bilibili.com/opus/1234567890/?from=weibo"),
            Some(1234567890)
        );
        // 无尾斜杠 + query：最后一段是 `123?from=weibo`，含 `?` 不是纯数字 ——
        // 这正是旧实现漏掉的那一���（剥 query 是本函数存在的理由）
        assert_eq!(
            parse_opus_id("https://www.bilibili.com/opus/1234567890?from=weibo"),
            Some(1234567890)
        );
        // fragment 也要剥
        assert_eq!(
            parse_opus_id("https://www.bilibili.com/opus/123#reply"),
            Some(123)
        );
        // query 出现在更早的段里也不能干扰（只取最后一段**路径**数字）
        assert_eq!(
            parse_opus_id("https://www.bilibili.com/opus/456?x=/opus/999"),
            Some(456)
        );
    }

    /// 抠不出必须返回 `None`，不能瞎猜 —— 猜错会打开别人的专栏。
    #[test]
    fn parse_opus_id_refuses_to_guess() {
        // 别的路径形状：不能把 `cv123` / `read/cv123` 里的数字当 opus id
        assert_eq!(parse_opus_id("//www.bilibili.com/read/cv12345"), None);
        assert_eq!(parse_opus_id("//www.bilibili.com/read/cv12345?x=1"), None);
        assert_eq!(parse_opus_id(""), None);
        assert_eq!(parse_opus_id("https://www.bilibili.com/"), None);
        // 纯 query 里的数字不算路径段
        assert_eq!(parse_opus_id("//www.bilibili.com/opus?id=999"), None);
    }
}
