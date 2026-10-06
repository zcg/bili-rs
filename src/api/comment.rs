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
    types, CommentActionParams, CommentAddParams, CommentMainMode, CommentMainParams,
    CommentRepliesParams, CommentTarget, CommentType,
};

use crate::model::{CommentEmote, CommentItem, CommentPicture};
use crate::api::Service;
use bpi_rs::BpiClient;
use bpi_rs::BpiError;
use bpi_rs::comment::CommentListParams;
use crate::core::diag::diag;
use std::result::Result;
use std::sync::OnceLock;

/// B 站图片 URL 协议补全：评论接口的 `pictures[].img_src` / `emote[].url` 走
/// hdslb 图床，常返回协议相对路径 `//i0.hdslb.com/...`，直接喂 WinUI Image 会加载
/// 失败（WinUI 只认 `http(s)://` / `ms-appx:///` / `file:///`）。
///
/// 刻意**不复用** `api::up::fix_url`（那是 up 模块的私有用）：跨模块共用得先把它
/// 提到 `api::` 层，为两行字符串拼接扩大公共 API 不划算；重复这两行比这个代价小。
fn fix_url(u: &str) -> String {
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u.to_string()
    }
}

/// 挑"该楼总回复数"：优先 `rcount`，为 0 才退回 `count`。
///
/// 单独抽成纯函数，是为了能直接单测这两个极易混的字段（`to_item` 里那行三元
/// 表达式的语义就是"永远优先 rcount"，包在 `to_item` 里就测不到了）。
///
/// 实测依据见 [`to_item`] 的注释与活体探针 `probe_reply_count_fields`。
fn pick_reply_count(rcount: i64, count: i64) -> i64 {
    // 两支**都要夹 0**。旧实现只让 `rcount` 过 `> 0` 这一关，`count` 原样返回，
    // 于是 `count` 为负（接口异常）时负数会一路进 UI —— 而本函数自己的测试注释
    // 写着"负数按 0 处理，不让负数进 UI"，只测了 `rcount` 为负的那一支，把这个洞
    // 放过去了。结果直接赋给 `CommentItem::reply_count`（同结构其它字段都做了
    // `.max(0)`），页眉就会显示"共 -3 条回复"。
    if rcount > 0 { rcount } else { count.max(0) }
}

#[cfg(test)]
mod reply_count_field_tests {
    use super::*;

    /// `rcount` 是总数、`count` 是内联预览数 —— 用错字段会让"共 N 条回复"
    /// 虚高、且与点进去后的页眉对不上（用户反馈"数量对不上"）。
    #[test]
    fn prefers_rcount_over_count() {
        // 实测样本：count 系统性大于 rcount
        assert_eq!(pick_reply_count(13, 17), 13);
        assert_eq!(pick_reply_count(114, 138), 114);
        assert_eq!(pick_reply_count(330, 335), 330);
        // 一致的场合两种都对
        assert_eq!(pick_reply_count(4, 4), 4);
        // 兜底：老接口只填 count 时不能显示 0（否则「共 0 条回复」但点进去有内容）
        assert_eq!(pick_reply_count(0, 7), 7);
        // 两者都 0 = 真的没有回复
        assert_eq!(pick_reply_count(0, 0), 0);
        // 负数（接口异常）按 0 处理，不让负数进 UI
        assert_eq!(pick_reply_count(-1, 5), 5);
        // **两支都要夹 0**：旧实现只夹了 rcount 这支，`count` 为负时原样返回，
        // 于是"共 -3 条回复"能进 UI。这两条就是那个洞的钉子。
        assert_eq!(pick_reply_count(0, -1), 0);
        assert_eq!(pick_reply_count(-1, -1), 0);
        assert_eq!(pick_reply_count(-9, -4), 0);
        // 夹取不能误伤正常值
        assert_eq!(pick_reply_count(0, 7), 7);
        assert_eq!(pick_reply_count(3, -1), 3);
    }
}

/// bpi-rs 评论条目 → UI 模型
fn to_item(c: types::Comment) -> CommentItem {
    CommentItem {
        rpid: c.rpid,
        root: c.root,
        uname: c.member.uname,
        avatar: c.member.avatar,
        message: c.content.message,
        like: c.like,
        // action: 0=无 1=已点赞 2=已点踩。只有 1 算"已赞"。
        liked: c.action == 1,
        ctime: c.ctime,
        // ⚠️ **必须用 `rcount`，不是 `count`**（用户反馈"共 20 条回复"点进去变成
        // "共 12 条"，两个数字对不上）。
        //
        // 这两个字段极易混（`bpi-rs` 的注释都只写"条数"，没写清语义）：
        //   `rcount` = 该楼**总回复数**
        //   `count`  = 主列表里**内联预览**的回复条数（≤ 总数，常显著偏小）
        //
        // 实测（`probe_reply_count_fields` 活体探针，12 个样本零例外）：
        //   rpid 314153695281  count=17  rcount=13  回复接口 page.count=13  → rcount 对
        //   rpid 317876884656  count=19  rcount=14  回复接口 page.count=14  → rcount 对
        //   rpid 290439178401 count=138 rcount=114  回复接口 page.count=114 → rcount 对
        //   rpid 292543315968 count=335 rcount=330  回复接口 page.count=330 → rcount 对
        // 也就是说**楼中楼接口自己给的总数 == `rcount`**，用 `count` 必然虚高。
        //
        // 兜底：`rcount` 为 0 时才退回 `count` —— 某些老接口/旧客户端可能只填
        // `count`（宁可显示一个偏大的数，也不要一条回复都不显示）。
        reply_count: pick_reply_count(c.rcount, c.count),
        // 官方客户端在昵称右侧挂 LV 药丸、在时间后挂 IP 属地；两者都来自
        // 同一条评论的不同字段，缺省就留空让渲染层跳过（不编造默认值）。
        level: i64::from(c.member.level_info.current_level),
        location: c.reply_control.location.unwrap_or_default(),
        // 接口给的是字符串 mid；解析失败落 0（此时不渲染 UP 徽章，而不是误标）。
        mid: c.member.mid.parse::<u64>().unwrap_or(0),
        // 附图 / 表情包：两条链（wbi/main 与老接口 x/v2/reply）都填，缺省即空，
        // 由渲染层跳过。`emote` 是 map（键 = 转义串），只取有图的项。
        pictures: c
            .content
            .pictures
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|p| !p.img_src.is_empty())
            .map(|p| CommentPicture {
                url: fix_url(&p.img_src),
                width: p.img_width.unwrap_or(0),
                height: p.img_height.unwrap_or(0),
            })
            .collect(),
        emotes: c
            .content
            .emote
            .as_ref()
            .map(|m| {
                m.values()
                    .filter(|e| !e.text.is_empty() && !e.url.is_empty())
                    .map(|e| CommentEmote {
                        token: e.text.clone(),
                        url: fix_url(&e.url),
                        title: e
                            .jump_title
                            .clone()
                            .filter(|t| !t.is_empty())
                            .unwrap_or_else(|| e.text.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// 视频评论 target。错误类型保持 `BpiError`（不转字符串）：调用点在
/// [`replies_page`] 的 `guarded` 闭包里，`guarded_block_on` 统一按 operation
/// 转写文案，这里再 `to_string()` 就转不回来了。
fn target(aid: u64) -> Result<CommentTarget, BpiError> {
    CommentTarget::new(1, aid as i64)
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
    // 包 `guarded`：主接口（wbi/main）与它的老接口回退打的是同一份数据的两种形态，
    // 风控命中任意一条都该走同一套静默退避/极验流程；包在**外层**（含回退分支），
    // 否则漏掉的那条链会静默失效而用户完全看不出差别。
    service.guarded_block_on("评论加载失败", || async {
        let mut params = CommentMainParams::new(comment_type as u32, oid as u64)?;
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
                    // 走 diag 落盘（不是 eprintln）：GUI 进程 stderr 句柄可能失效丢弃，
                    // 且 stderr 重定向文件不参与启动清理（见 core/diag.rs 模块注释）。
                    diag(format!(
                        "[comment] wbi/main 失败，回退老接口 x/v2/reply: {main_err}"
                    ));
                    let lp = CommentListParams::new(
                        CommentTarget::new(comment_type as i32, oid)?,
                    );
                    let legacy = service
                        .client()
                        .comment()
                        .list(lp)
                        .await
                        // 老链的原始错误**只落 diag、不再拼进用户文案**：外层
                        // `guarded_block_on` 已按"评论加载失败"统一转写（拼进去等于
                        // 同一个错误转写两遍，套上两层前缀）。主链错误上方已有 diag，
                        // 两条都留痕了，可排查性不变。
                        .map_err(|e| {
                            diag(format!("[comment] 老接口 x/v2/reply 也失败: {e}"));
                            e
                        })?;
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
    // 包 `guarded`：楼中楼列表和主评论同属风控接口，且这个数据源同时喂给
    // "回复是否上屏"检测——它静默失效时用户看到的是"检测不出"，无从归因。
    // （闭包用 `async` 而非 `async move`：`guarded` 要能多次重新调用它造新 future。）
    service.guarded_block_on("回复加载失败", || async {
        let params = CommentRepliesParams::new(target(aid)?, root)?
            .with_page(page.max(1))?
            .with_page_size(20)?;
        let data = service.client().comment().replies(params).await?;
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
    // ★ 刻意**不**包 `guarded`：`guarded` 的契约是"闭包可被多次调用"（静默退避 +
    // 验证后重放），而发评论不是幂等的——B 站风控最阴的形态恰恰是
    // `BpiError::RiskControl`：接口**回 code=0 的成功响应**、只在 data 里塞一个
    // `v_voucher`。那一刻评论已经上屏了，重放就会发第二条，用户凭空多一条评论。
    // 漏一次静默退避只是少一次自动恢复；重放则是不可撤回的用户可见数据损坏。
    service.raw_block_on(async {
        let mut params = CommentAddParams::new(
            CommentType::Video,
            aid,
            message.to_string(),
        )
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
            .map_err(|e| super::friendly(&e, "评论发送失败"))?;
        Ok(data.rpid)
    })
}

/// 评论点赞 / 取消点赞（需登录）。
///
/// `like = true` → 点赞，`false` → 取消。bpi-rs 的 `action` 是**二值**参数
/// （`validate_binary_action` 拒绝其他值）：1=赞、0=取消赞。
///
/// 注意这是**切换**语义而不是"设置"语义：服务端只认"翻到某个状态"，
/// 所以调用方必须自己知道当前状态（`CommentItem::liked`）再决定传 0 还是 1。
pub fn set_like(aid: u64, rpid: i64, like: bool) -> Result<(), String> {
    if rpid <= 0 {
        return Err("评论 rpid 非法".to_string());
    }
    let service = Service::get();
    // 包 `guarded`：`action` 是二值（1=赞 / 0=取消赞），重放只是把同一个目标状态
    // 再设一遍，**幂等**——满足 `guarded` 对闭包的要求（对照 `add` 的例外说明）。
    service.guarded_block_on("点赞失败", || async {
        let params = CommentActionParams::new(
            CommentType::Video,
            aid,
            rpid as u64,
            u8::from(like),
        )?;
        service.client().comment().like(params).await?;
        Ok(())
    })
}

/// 游客态 client（无 cookie）：评论风控检测的"游客视角"请求。
/// 惰性构建一次复用（reqwest 连接池跨 runtime 共享安全，见 `api/mod.rs` 的
/// `shared_runtime()` 注释）。
fn guest_client() -> &'static bpi_rs::BpiClient {
    static GUEST: OnceLock<bpi_rs::BpiClient> = OnceLock::new();
    GUEST.get_or_init(|| BpiClient::builder().build().expect("guest client"))
}

/// 游客视角：在评论列表（时间序，含置顶）里找自己的 rpid。
fn guest_find_in_list(aid: u64, rpid: u64) -> Result<bool, String> {
    let client = guest_client();
    let service = Service::get();
    // 刻意保留裸 `block_on`：这是 `check_comment` 的**诊断**链路（发完评论后查自己
    // 有没有上屏），它的产出是给用户看的结论而不是页面数据。为一次"检测"弹极验窗
    // 会把"发评论"变成"发评论 → 被追问是不是人"，代价大于收益。要改的话应连同
    // `check_comment` 的调用侧一起评估（那里还牵着 shadow ban 的判定分支）。
    let mut params =
        CommentMainParams::new(1, aid).map_err(|e| e.to_string())?;
    params = params.mode(CommentMainMode::TimeOnly);
    let data = service
        .block_on(async { client.comment().main(params).await })
        .map_err(|e| super::friendly(&e, "评论加载失败"))?;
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
) -> Result<bool, i64> {
    find_in_replies(guest_client(), aid, root_rpid, needle_rpid)
}

/// 登录视角：同一份查询，但用持有账号 cookie 的 client。
///
/// 这是 shadow ban 判定的**对照臂**：同一份数据，游客看得见 / 登录看不见，
/// 才有信息量。两步都用游客 client 等于"同一件事做两遍"，第二次的结果必然
/// 等于第一次——`Err(12022)`（"仅自己可见"）这条分支永远不可达，
/// shadow ban 与"评论区戒严"因此无法区分。
fn self_find_in_replies(
    aid: u64,
    root_rpid: i64,
    needle_rpid: u64,
) -> Result<bool, i64> {
    find_in_replies(Service::get().client(), aid, root_rpid, needle_rpid)
}

/// 在 root 楼中楼里找 needle rpid（第 1 页），client 由调用方决定视角。
/// Err(code) = 接口报错（12022 等业务码原样返回，供上层区分处置）。
fn find_in_replies(
    client: &bpi_rs::BpiClient,
    aid: u64,
    root_rpid: i64,
    needle_rpid: u64,
) -> Result<bool, i64> {
    let params = CommentRepliesParams::new(
        CommentTarget::new(1, aid as i64).expect("valid aid"),
        root_rpid,
    )
    .and_then(|p| p.with_page(1))
    .and_then(|p| p.with_page_size(20))
    .expect("valid replies params");
    // 走 Service 统一 runtime：此前此处自建 current-thread runtime，每调用
    // 新建/销毁一个 runtime（含 IO 驱动与线程栈），且脱离共享连接池——
    // 风控检测连翻多页时开销被放大。client 与 runtime 无关，可自由搭配。
    //
    // 刻意保留裸 `block_on`：返回值是 `Err(12022)` 这样的**裸业务码**，shadow ban
    // 判定分支直接读它；`guarded` 的错误通道会把错误统一转成中文 String，码就丢了。
    match Service::get().block_on(client.comment().replies(params)) {
        Ok(data) => Ok(data
            .replies
            .unwrap_or_default()
            .iter()
            .any(|c| c.rpid as u64 == needle_rpid)),
        Err(BpiError::Api { code, .. }) => Err(code as i64),
        Err(_) => Err(-1),
    }
}

/// 评论发送后风控检测（PiliPlus/biliSendCommAntifraud 同款逻辑，纯 API 路径）。
///
/// 发送成功 ≠ 上屏：B 站会静默吞评（返回成功但进审核/shadow ban）。
/// 检测流程（根评论）——**三个视角各不相同，不能复用同一个 client**：
/// 1. **游客视角**拉评论首页（时间序）找自己 → 找到 = 正常上屏；
/// 2. 没找到 → **登录视角**查自己楼中楼 → 接口失败 = 被吞/审核中；
/// 3. 楼中楼能查到（= 自己看得见）→ **游客视角**再查一次 →
///    失败(12022)/查不到 = **shadow ban**（仅自己可见）；
///    成功 = 疑似评论区戒严（或这是 UP 自己的视频）。
///
/// 第 2、3 步必须是**不同身份**：旧实现两步都调 `guest_client()`，同 aid /
/// 同 root / 同 page 的请求连发两次，结果必然相同——`Err(12022)` 分支永远
/// 不可达，shadow ban 与"戒严"根本区分不了（注释写着"登录视角"，代码却是
/// 游客，属于注释与实现两套话）。
///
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
            // 同上：统一走 Service runtime，避免每页新建 runtime。也刻意不包
            // `guarded`——这一层的错误被 `.unwrap_or(false)` 吃掉成"没找到"，
            // 没有 BpiError 能逃出去，包了等于没包，还要为它重排重试预算。
            let found = Service::get()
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

    // 游客列表没找到 → **登录视角**查自己楼中楼（root=自己 rpid，找自己）。
    //
    // 这里必须是登录 client：`check_comment` 判定的是"这条评论到底上没上屏"，
    // 而"自己看得见 / 游客看不见"正是 shadow ban 的定义。旧实现两步都用
    // `guest_client()`——同 aid / 同 root / 同 page 的同一个请求连发两次，
    // 第二次结果必然等于第一次，于是：
    //   · `Err(12022)` 分支（仅自己可见 = shadow ban）**永远不可达**；
    //   · `Ok(true)` 分支也永远等价于"游客看得见"，与上面 `guest_find_in_list`
    //     已经排除过的结论自相矛盾。
    // 注释与实现当时是两套话，现在对齐注释（登录视角）。
    let self_visible = self_find_in_replies(aid, rpid as i64, rpid);
    match self_visible {
        Err(code) => {
            // 登录视角都查不到 → 真的被吞/审核中（与 shadow ban 不是一回事）
            Err(format!(
                "评论被吞或审核中（楼中楼查询失败 code={code}）。你的评论: {message}"
            ))
        }
        Ok(true) => {
            // 登录看得见 → 换成游客视角再查一次：
            //   游客也报错/查不到 = 仅自己可见 = shadow ban
            //   游客也看得见     = 评论区整体被折叠（戒严），或这是 UP 自己的视频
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

#[cfg(test)]
mod live_probes {
    use super::*;
    use crate::api::video::video_detail;

    /// **活体探针**：比对"同一条评论的回复数"在三个不同来源里的取值。
    ///
    /// 用户反馈的症状是**数量对不上**：主列表写「共 20 条回复」，点进去的回复
    /// 详情写「共 12 条」。两个数字来自**两个接口的两个不同字段**，靠读代码
    /// 分不清谁对：
    ///   ① 主列表 `types::Comment.count`  —— 注释写「二级评论条数」
    ///   ② 主列表 `types::Comment.rcount` —— 注释写「回复评论条数」
    ///   ③ 楼中楼接口 `page.count`        —— 实测就是该楼总回复数
    ///
    /// 这段把三个值并排打出来，**用真实响应定论**，不去猜。
    ///
    /// 默认 `#[ignore]`（要联网）。手动跑：
    /// `cargo test -p bili-rs probe_reply_count_fields -- --ignored --nocapture`
    #[test]
    #[ignore = "活体探针，需要网络；手动跑"]
    fn probe_reply_count_fields() {
        Service::init();
        // 用 bvid 起步：aid 得先从详情换（直接猜 aid 会拿到 -404，探针白跑）。
        for bvid in ["BV1w8ew6cE6t", "BV1NGZtBwELa"] {
            let detail = match video_detail(bvid, 0) {
                Ok(d) => d,
                Err(e) => {
                    println!("\n {bvid}：详情失败 {e}");
                    continue;
                }
            };
            let aid = detail.aid;
            println!("\n {bvid} → aid={aid}");
            let service = Service::get();
            // 刻意保留裸 `block_on`：这里返回的是 `(rows, err)` 元组而不是
            // `Result`——错误在闭包内部就已被转成 `err` 字符串收走，没有
            // `BpiError` 能逃到 `guarded` 的错误通道里去（包了等于没包，
            // 还得改掉整个探针的返回形状）。且这是 `#[ignore]` 的活体探针，
            // 不在产品路径上。
            let (rows, err) = service.block_on(async {
                let params = match CommentMainParams::new(1, aid) {
                    Ok(p) => p.mode(CommentMainMode::HotOnly),
                    Err(e) => return (Vec::new(), format!("params: {e}")),
                };
                match service.client().comment().main(params).await {
                    Ok(data) => (
                        data.replies
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|v| serde_json::from_value::<types::Comment>(v).ok())
                            .filter(|c| c.root == 0 && (c.count > 0 || c.rcount > 0))
                            .take(6)
                            .map(|c| (c.rpid, c.member.uname.clone(), c.count, c.rcount))
                            .collect::<Vec<_>>(),
                        String::new(),
                    ),
                    // 错误必须打出来：静默 `return Vec::new()` 会让"接口拉不到"
                    // 与"这视频没评论"在输出里长得一样，探针就白跑了。
                    Err(e) => (Vec::new(), e.to_string()),
                }
            });
            if !err.is_empty() {
                println!("\n aid={aid}：拉不到 → {err}");
            }
            if rows.is_empty() {
                if err.is_empty() {
                    println!("\n aid={aid}：接口通了但没有带回复的一级评论（跳过）");
                }
                continue;
            }
            println!("\n aid={aid} —— 有回复的一级评论：");
            println!(
                " {:>12}  {:<12} {:>7} {:>7} {:>7}   判定",
                "rpid", "用户", "count", "rcount", "回复接口"
            );
            for (rpid, uname, count, rcount) in rows {
                let api_total = replies_page(aid, rpid, 1)
                    .map(|p| p.total)
                    .unwrap_or(0) as i64;
                // 哪个字段与「回复接口 page.count」一致，那个才是总数
                let verdict = if rcount == api_total {
                    "✅ rcount 对"
                } else if count == api_total {
                    "✅ count 对"
                } else {
                    "⚠️ 两者都不对"
                };
                println!(
                    " {rpid:>12}  {uname:<12} {count:>7} {rcount:>7} {api_total:>7}   {verdict}"
                );
            }
        }
    }
}
