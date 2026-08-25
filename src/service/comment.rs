//! 评论区服务：bpi-rs comment 封装（list 主评论 + replies 二级回复）
//!
//! 主评论统一走新版 `x/v2/reply/wbi/main` 游标接口（PiliPlus 同款方案）：
//! WBI 签名、登录/游客通用，不受老接口 `x/v2/reply` 的 412 风控影响。
//! 分页为游标式（pagination_str offset），与无限滚动的语义天然一致——
//! "加载下一页"就是带上一次的 next_offset 再请求一次。
//! 二级回复仍走 `x/v2/reply/reply`（该接口无风控问题）。
//!
//! 注意：type=1（视频）的 oid 是视频 **aid**，不是分 P 的 cid。

use bpi_rs::comment::{
    types, CommentAddParams, CommentMainMode, CommentMainParams, CommentRepliesParams,
    CommentTarget, CommentType,
};

use crate::model::CommentItem;
use crate::service::Service;

/// bpi-rs 评论条目 → UI 模型
fn to_item(c: types::Comment) -> CommentItem {
    CommentItem {
        rpid: c.rpid,
        root: c.root,
        uname: c.member.uname,
        avatar: c.member.avatar,
        message: c.content.message,
        like: c.like,
        ctime: c.ctime,
        reply_count: c.count,
    }
}

fn target(aid: u64) -> Result<CommentTarget, String> {
    CommentTarget::new(1, aid as i64).map_err(|e| e.to_string())
}

/// 评论列表页（游标式）
#[derive(Debug, Clone)]
pub struct CommentPage {
    pub items: Vec<CommentItem>,
    /// 评论总数（cursor.all_count）
    pub total: u64,
    /// 下一页偏移串；None = 已到底
    pub next_offset: Option<String>,
    pub is_end: bool,
}

/// 主评论列表（游标式分页）。`hot`=按热度（mode=3，默认）；否则按时间
/// （mode=2，官方时序最新在前）。`offset`：上一页返回的 next_offset，
/// 首页传 None。置顶评论并入列表头部。
pub fn list(aid: u64, hot: bool, offset: Option<String>) -> Result<CommentPage, String> {
    list_typed(1, aid as i64, hot, offset)
}

/// 泛化入口：`comment_type` 1=视频 11=图片动态 17=文字动态（B 站原始 type），
/// `oid` = 对应对象 id（视频 aid / 动态 dynamic_id）。
pub fn list_typed(
    comment_type: i64,
    oid: i64,
    hot: bool,
    offset: Option<String>,
) -> Result<CommentPage, String> {
    let service = Service::get();
    service.block_on(async {
        let mut params =
            CommentMainParams::new(comment_type as u32, oid as u64).map_err(|e| e.to_string())?;
        params = params.mode(if hot {
            CommentMainMode::HotOnly
        } else {
            CommentMainMode::TimeOnly
        });
        if let Some(offset) = &offset {
            params = params.offset(offset.clone());
        }
        // 主接口（wbi/main）失败（个别视频风控/解码失败）→ 回退老接口
        // x/v2/reply（无 WBI，风控更宽松；仅首页，游标置尽）
        let data = match service
            .client()
            .comment()
            .main(params)
            .await
            {
                Ok(d) => d,
                Err(main_err) => {
                    eprintln!("[comment] wbi/main 失败，回退老接口 x/v2/reply: {main_err}");
                    let lp = bpi_rs::comment::CommentListParams::new(
                        CommentTarget::new(comment_type as i32, oid).map_err(|e| e.to_string())?,
                    );
                    let legacy = service
                        .client()
                        .comment()
                        .list(lp)
                        .await
                        .map_err(|e| format!("{main_err}; 老接口也失败: {e}"))?;
                    let items: Vec<CommentItem> = legacy
                        .replies
                        .unwrap_or_default()
                        .into_iter()
                        .map(to_item)
                        .collect();
                    return Ok(CommentPage {
                        is_end: true,
                        next_offset: None,
                        total: legacy
                            .page
                            .as_ref()
                            .map(|p| p.count)
                            .unwrap_or(items.len() as u64),
                        items,
                    });
                }
            };

        // bpi-rs 保留原始 JSON（条目结构常变），这里转强类型模型；
        // 单条解析失败跳过，不因个别脏数据丢整页
        let mut items: Vec<CommentItem> = Vec::new();
        if let Some(tops) = &data.top_replies {
            for v in tops {
                if let Ok(c) = serde_json::from_value::<types::Comment>(v.clone()) {
                    items.push(to_item(c));
                }
            }
        }
        if let Some(list) = &data.replies {
            for v in list {
                if let Ok(c) = serde_json::from_value::<types::Comment>(v.clone()) {
                    items.push(to_item(c));
                }
            }
        }

        let cursor = &data.cursor;
        let total = cursor.all_count.unwrap_or(items.len() as u64);
        Ok(CommentPage {
            is_end: cursor.is_end,
            next_offset: cursor
                .pagination_reply
                .as_ref()
                .filter(|p| !p.next_offset.is_empty())
                .map(|p| p.next_offset.clone()),
            items,
            total,
        })
    })
}

/// 楼中楼回复分页页。
#[derive(Debug, Clone)]
pub struct ReplyPage {
    pub items: Vec<CommentItem>,
    /// 该楼总回复数（page.count；接口缺失时为 0，调用方退化为按页判底）
    pub total: u64,
}

/// 根评论下的二级回复（分页）。`page` 从 1 开始，每页 20 条。
/// 楼中楼详情视图的无限滚动：滚到底 → page+1 续拉，几十上百条的楼不再
/// 一次全量拉取。
pub fn replies_page(aid: u64, root: i64, page: u32) -> Result<ReplyPage, String> {
    let service = Service::get();
    service.block_on(async move {
        let params = CommentRepliesParams::new(target(aid)?, root)
            .map_err(|e| e.to_string())?
            .with_page(page.max(1))
            .map_err(|e| e.to_string())?
            .with_page_size(20)
            .map_err(|e| e.to_string())?;
        let data = service
            .client()
            .comment()
            .replies(params)
            .await
            .map_err(|e| e.to_string())?;
        let items = data
            .replies
            .unwrap_or_default()
            .into_iter()
            .map(to_item)
            .collect();
        let total = data.page.as_ref().map(|p| p.count).unwrap_or(0);
        Ok(ReplyPage { items, total })
    })
}

/// 发表评论 / 回复（账号联动；需登录）。
/// root==0 && parent==0 → 一级评论；root>0 → 楼中楼回复（parent 为被回复的
/// 二级评论，0 表示直接回根评论）。返回服务端分配的 rpid（风控检测用：
/// rpid=0 表示被吞/进审核）。
pub fn add(aid: u64, message: &str, root: i64, parent: i64) -> Result<u64, String> {
    let service = Service::get();
    service.block_on(async {
        let mut params = CommentAddParams::new(CommentType::Video, aid, message.to_string())
            .map_err(|e| e.to_string())?;
        if root > 0 {
            params = params.root(root as u64).map_err(|e| e.to_string())?;
        }
        if parent > 0 {
            params = params.parent(parent as u64).map_err(|e| e.to_string())?;
        }
        let data = service
            .client()
            .comment()
            .add(params)
            .await
            .map_err(|e| e.to_string())?;
        Ok(data.rpid)
    })
}

/// 游客态 client（无 cookie）：评论风控检测的"游客视角"请求。
/// 惰性构建一次复用（reqwest 连接池跨 runtime 共享安全，见 service/mod）。
fn guest_client() -> &'static bpi_rs::BpiClient {
    static GUEST: std::sync::OnceLock<bpi_rs::BpiClient> = std::sync::OnceLock::new();
    GUEST.get_or_init(|| bpi_rs::BpiClient::builder().build().expect("guest client"))
}

/// 游客视角：在评论列表（时间序，含置顶）里找自己的 rpid。
fn guest_find_in_list(aid: u64, rpid: u64) -> Result<bool, String> {
    let client = guest_client();
    let service = Service::get();
    let mut params =
        CommentMainParams::new(1, aid).map_err(|e| e.to_string())?;
    params = params.mode(CommentMainMode::TimeOnly);
    let data = service
        .block_on(async { client.comment().main(params).await })
        .map_err(|e| e.to_string())?;
    let find = |vals: &Option<Vec<serde_json::Value>>| -> bool {
        vals.as_ref()
            .map(|list| {
                list.iter().any(|v| {
                    v.get("rpid")
                        .and_then(|r| r.as_u64())
                        .map(|r| r == rpid)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    };
    Ok(find(&data.replies) || find(&data.top_replies))
}

/// 游客视角：在 root 楼中楼里找 needle rpid（第 1 页）。Err(code) = 接口报错。
fn guest_find_in_replies(
    aid: u64,
    root_rpid: i64,
    needle_rpid: u64,
) -> std::result::Result<bool, i64> {
    let client = guest_client();
    let params = CommentRepliesParams::new(
        CommentTarget::new(1, aid as i64).expect("valid aid"),
        root_rpid,
    )
    .and_then(|p| p.with_page(1))
    .and_then(|p| p.with_page_size(20))
    .expect("valid replies params");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("check runtime");
    match rt.block_on(client.comment().replies(params)) {
        Ok(data) => Ok(data
            .replies
            .unwrap_or_default()
            .iter()
            .any(|c| c.rpid as u64 == needle_rpid)),
        Err(bpi_rs::BpiError::Api { code, .. }) => Err(code as i64),
        Err(_) => Err(-1),
    }
}

/// 评论发送后风控检测（PiliPlus/biliSendCommAntifraud 同款逻辑，纯 API 路径）。
///
/// 发送成功 ≠ 上屏：B 站会静默吞评（返回成功但进审核/shadow ban）。
/// 检测流程（根评论）：
/// 1. **游客视角**拉评论首页（时间序）找自己 → 找到 = 正常上屏；
/// 2. 没找到 → **登录视角**查自己楼中楼 → 接口失败 = 被吞/审核中；
/// 3. 楼中楼能查到 → **游客视角**再查一次 → 失败(12022) = **shadow ban**
///    （仅自己可见）；成功 = 疑似评论区戒严（或这是 UP 自己的视频）。
/// 楼中楼回复（root>0）：游客翻根评论楼中楼各页找自己。
///
/// 返回给 UI 的人话结论（正常为 Ok，被风控为 Err 提示）。
pub fn check_comment(
    aid: u64,
    rpid: u64,
    message: &str,
    root: i64,
) -> Result<String, String> {
    if rpid == 0 {
        return Err("评论被吞（服务端未返回 rpid），可能进入审核或被风控拦截".into());
    }
    if root != 0 {
        // 楼中楼回复：游客翻根评论楼中楼找自己（最多 5 页）
        for page in 1..=5u32 {
            let client = guest_client();
            let params = CommentRepliesParams::new(
                CommentTarget::new(1, aid as i64).expect("valid aid"),
                root,
            )
            .and_then(|p| p.with_page(page))
            .and_then(|p| p.with_page_size(20))
            .expect("valid replies params");
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("check runtime");
            let found = rt
                .block_on(client.comment().replies(params))
                .map(|d| {
                    d.replies
                        .unwrap_or_default()
                        .iter()
                        .any(|c| c.rpid as u64 == rpid)
                })
                .unwrap_or(false);
            if found {
                return Ok("回复已上屏（游客视角可见，正常）".into());
            }
        }
        return Err("游客视角找不到你的回复，可能被 shadow ban（仅自己可见）".into());
    }

    // 根评论：游客列表找自己
    match guest_find_in_list(aid, rpid) {
        Ok(true) => {
            return Ok("评论已上屏（游客视角可见，正常）".into());
        }
        Err(e) => {
            return Err(format!("检测时拉取评论列表失败: {e}"));
        }
        Ok(false) => {}
    }

    // 游客列表没找到 → 登录视角查自己楼中楼（root=自己 rpid，找自己）
    let self_visible = guest_find_in_replies(aid, rpid as i64, rpid);
    match self_visible {
        Err(code) => {
            Err(format!(
                "评论被吞或审核中（楼中楼查询失败 code={code}）。你的评论: {message}"
            ))
        }
        Ok(true) => {
            // 自己可见 → 游客再查一次（区分 shadow ban / 戒严）
            match guest_find_in_replies(aid, rpid as i64, rpid) {
                Err(12022) => {
                    Err(
                        "你的评论被 shadow ban（仅自己可见）！".to_string(),
                    )
                }
                Err(_) => {
                    Err(format!("评论不可见。你的评论: {message}"))
                }
                Ok(_) => {
                    Ok(
                        "评论状态可疑：游客列表看不到，但楼中楼接口可见（疑似评论区戒严）"
                            .into(),
                    )
                }
            }
        }
        Ok(false) => {
            Err(format!(
                "无法找到你的评论（可能被吞/审核中）。你的评论: {message}"
            ))
        }
    }
}
