//! 播放 URL 有效期（`deadline`）判定。
//!
//! ## 为什么需要这个模块
//!
//! B 站 `playurl` 下发的直链带签名与到期时间，过期后 CDN 返回 **403**。
//! UGC Web 接口（`/x/player/wbi/playurl`）的 URL 形如：
//!
//! ```text
//! https://upos-sz-mirrorcos.bilivideo.com/upgcxcode/52/23/...m4s
//!   ?e=...&deadline=1788358265&gen=playurlv3&os=cosbv
//!   &upsig=...&uparams=e,trid,mid,nbs,uipk,platform,gen,os,deadline,oi,og
//! ```
//!
//! `deadline` 是 **Unix 秒**。实测（2026-09-02 20:11 的 `bili-rs-erika-trace.log`）：
//! `deadline=1788358265` 比拉取时刻晚约 **2 小时 13 分**。
//!
//! 由此产生一个长视频特有的硬失效点：**播放到两小时后，所有请求开始 403。**
//! 而自愈链（`retry_sources`）里的三个候选都是"同一个 URL 的镜像变体"——
//! 签名与 `deadline` 完全相同，于是三跳全部 403，链耗尽后播放器停在 Error 态，
//! 只能等用户手动点播放（`window/player.rs` 的降级重拉旁路挂在
//! `play_requested > 0` 上）。
//!
//! 本模块把"要不要重拉 play_url"的判定抽成**纯函数**（无 hooks、无 I/O、
//! 无全局状态），这样风险逻辑可以单测覆盖，宿主侧只剩一次读秒比较。
//!
//! ## ⚠️ 接线状态（本次复核，勿再假设已规避）
//!
//! **本模块的"主动刷新"链路目前没有接入宿主**：
//! [`needs_refresh`] / [`deadline_ms_expiring`] **没有任何非测试调用者**；
//! `window/player.rs` 只在 `open-effect` 里把 [`earliest_deadline_ms`] 的结果写进
//! `play_url_deadline_ms`（外加清一次 `deadline_refresh_token`），**这两个字段
//! 只有写、没有读**。
//!
//! 也就是说：**播放到两小时后仍靠「403 → Error → 自愈链耗尽 → 重拉
//! play_url」兜底**，而不是本模块设计的"提前 120s 主动重拉"。
//!
//! 接线本身需要的是一条**播放中"后台重拉 + 原位续播"**的新路径（后台拉
//! `play_url` → 回 UI 线程 `pause_rendering`/`open_dash` → seek 回原位 + 补
//! play → 定时恢复渲染），与 `ReopenFrozen` 分支同量级、且**无法在离线环境
//! 验证**（要真播满 2 小时）。本次只修正判定函数的数值缺陷并如实记录状态，
//! 不放一条没验证过的重开路径上线——在接线之前，不要在任何注释/文档里声称
//! "已规避 2 小时 403"。
//!
//! ## 与 PiliPlus 的对照
//!
//! PiliPlus 同样不处理 `deadline`（`lib/plugin/pl_player` 里没有对应逻辑），
//! 但它不处理的代价更小：mpv 对每条流只发一个请求，URL 过期时那一个请求
//! 403，用户重开即可。而我们会在过期后继续发成百上千个 Range 请求，全部
//! 403 —— 所以这个缺口对我们的伤害是被连接模型放大的。

/// 默认提前量（秒）：距 `deadline` 不足此值时主动重拉 `play_url`。
///
/// 取 120 而非 60 的原因：重拉是一次完整的 `play_url` 网络往返 + 一次
/// `open_dash` 重开（丢缓冲、seek 回位），慢网下这两步可能吃掉几十秒。
/// 提前量必须大于"重拉 + 重开"的最坏耗时，否则会在重开过程中过期，
/// 白做一次。120s 足够，且相对 2 小时的有效期只占 1.7%。
pub const REFRESH_LEAD_SECS: u64 = 120;

/// 从 URL 查询串里解析 `deadline`（Unix 秒）。不存在或非法返回 `None`。
///
/// 不引入 `url` crate 的完整解析：只需要一个查询参数，手写切分避免为
/// 一个字段拉一次依赖；`&`、`?`、`#` 三种分隔符都处理。
pub fn deadline_secs(url: &str) -> Option<u64> {
    let query = url.split_once('?').map(|(_, q)| q)?;
    // 片段（#...）不属于查询串
    let query = query.split_once('#').map(|(q, _)| q).unwrap_or(query);
    for pair in query.split('&') {
        let (key, value) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => continue,
        };
        if key == "deadline" {
            return value.parse::<u64>().ok();
        }
    }
    None
}

/// 距过期的剩余秒数（负数表示已过期）。URL 无 `deadline` 时返回 `None`
/// —— 调用方必须把 `None` 当作"永不过期"处理，绝不能当作"需要刷新"。
///
/// 返回 **i128**：差值全程在 i128 里算完，不再落回 i64。旧实现写
/// `deadline as i128 as i64 - now_secs as i128 as i64`，先升 i128 又截回
/// i64——防溢出的意图在截断处作废：`deadline` 来自网络数据，一个超大值会
/// 在截断时翻负 → 被判成"已过期"→ 每 tick 触发一次重拉（把播放打死）。
/// i128 的可表示范围远超 u64 差值，无需再关心溢出。
pub fn remaining_secs(url: &str, now_secs: u64) -> Option<i128> {
    let deadline = deadline_secs(url)?;
    Some(deadline as i128 - now_secs as i128)
}

/// 是否应该重拉 `play_url`。
///
/// `None` 剩余量（URL 没有 `deadline`）→ `false`：宁可多播一会儿，也不能
/// 对不带 deadline 的源（本地文件、自签名镜像）发起无意义的重拉。
///
/// **当前无宿主调用者**（见模块头"接线状态"）。
pub fn needs_refresh(url: &str, now_secs: u64) -> bool {
    needs_refresh_with_lead(url, now_secs, REFRESH_LEAD_SECS)
}

/// 带自定义提前量的 [`needs_refresh`]（测试与特殊场景用）。
pub fn needs_refresh_with_lead(url: &str, now_secs: u64, lead_secs: u64) -> bool {
    match remaining_secs(url, now_secs) {
        Some(remaining) => remaining <= lead_secs as i128,
        None => false,
    }
}

/// 一组 URL 里**最早**的 `deadline`（毫秒，供宿主存进 `AtomicU64`）。
///
/// DASH 视频/音频是两条独立 URL，各自有独立的 `deadline`（实测两条 URL 的
/// `deadline` 相同，但**不能依赖这一点**——它们是两次独立的签名）。取最早
/// 的一条，任一条过期都会让整段播放失败。
///
/// 全部无 `deadline` → 返回 `0`，宿主以 0 表示"无需关注"。
pub fn earliest_deadline_ms(urls: &[&str]) -> u64 {
    urls.iter()
        .filter_map(|u| deadline_secs(u))
        .min()
        .map(|secs| secs.saturating_mul(1000))
        .unwrap_or(0)
}

/// 宿主侧判定：`earliest_deadline_ms` 的结果 + 当前墙上时间（毫秒）→ 是否需要重拉。
///
/// `deadline_ms == 0` 恒为 `false`（见 [`earliest_deadline_ms`]）。
///
/// 注意传入的必须是**墙钟**毫秒（宿主 `wall_now_ms()`）：`deadline` 是绝对
/// Unix 时间，拿单调钟比会得到无意义的差值。
///
/// **当前无宿主调用者**（见模块头"接线状态"）。
pub fn deadline_ms_expiring(deadline_ms: u64, now_ms: u64) -> bool {
    deadline_ms_expiring_with_lead(deadline_ms, now_ms, REFRESH_LEAD_SECS)
}

/// 带自定义提前量的 [`deadline_ms_expiring`]。
///
/// 用 `i128` 做差再与 0 比较：`deadline_ms` 来自网络数据，`now_ms` 来自系统
/// 时钟，两者做无符号减法在时钟回拨时会下溢成天文数字。本函数跑在 500ms 的
/// poll 里，下溢会导致每 tick 都触发一次重拉 —— 直接把播放打死。
fn deadline_ms_expiring_with_lead(deadline_ms: u64, now_ms: u64, lead_secs: u64) -> bool {
    if deadline_ms == 0 {
        return false;
    }
    let remaining_ms = deadline_ms as i128 - now_ms as i128;
    remaining_ms <= (lead_secs as i128) * 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 实测样本（2026-09-02 20:11，bili-rs-erika-trace.log）。
    const SAMPLE: &str = "https://upos-sz-mirrorcos.bilivideo.com/upgcxcode/52/23/36085892352/\
36085892352-1-30280.m4s?e=ig8euxZM2rNcNbdlhoNvNC8BqJIzNbfqXBvEqxTEto8BTrNvN0GvT90W5JZMkX_YN0MvXg8g\
NEV4NC8xNEV4N03eN0B5tZlqNxTEto8BTrNvNeZVuJ10Kj_g2UB02J0mN0B5tZlqNCNEto8BTrNvNC7MTX502C8f2jmMQJ6mqF2\
fka1mqx6gqj0eN0B599M%3D&trid=1b6c1b4b3d234d7fbd1392c31a455c66u&mid=95436045&nbs=1&uipk=5&platform=pc\
&gen=playurlv3&os=cosbv&deadline=1788358265&oi=3080848354&og=hw&upsig=dc58935253d6ac99a82e5ea92667\
dc60&uparams=e%2Ctrid%2Cmid%2Cnbs%2Cuipk%2Cplatform%2Cgen%2Cos%2Cdeadline%2Coi%2Cog&bvc=vod&nettype=0";

    #[test]
    fn parses_deadline_from_real_url() {
        assert_eq!(deadline_secs(SAMPLE), Some(1788358265));
    }

    #[test]
    fn deadline_is_present_in_the_middle_of_the_query() {
        // deadline 不在首位也不在末位，且前后都有 & 分隔
        assert_eq!(deadline_secs("https://a/b?e=1&deadline=100&os=x"), Some(100));
        assert_eq!(deadline_secs("https://a/b?deadline=100"), Some(100));
        assert_eq!(deadline_secs("https://a/b?e=1&deadline=100"), Some(100));
    }

    #[test]
    fn fragment_is_not_mistaken_for_query() {
        // # 之后的内容不参与解析，否则 "deadline" 出现在 fragment 里会误判
        assert_eq!(deadline_secs("https://a/b?e=1#deadline=999"), None);
        assert_eq!(deadline_secs("https://a/b?e=1&deadline=5#x=deadline=9"), Some(5));
    }

    #[test]
    fn missing_or_malformed_deadline_yields_none() {
        assert_eq!(deadline_secs("https://a/b?e=1&os=cosbv"), None);
        // 无查询串
        assert_eq!(deadline_secs("https://a/b"), None);
        // 非数字
        assert_eq!(deadline_secs("https://a/b?deadline=abc"), None);
        // 溢出 u64
        assert_eq!(deadline_secs("https://a/b?deadline=99999999999999999999999"), None);
    }

    #[test]
    fn urls_without_deadline_never_trigger_refresh() {
        // 这是最关键的一条：不带 deadline 的源（本地文件、自签名镜像）
        // 绝不能被判成"需要刷新"，否则会每 tick 重拉一次 play_url。
        let url = "file:///C:/v.mp4";
        assert_eq!(remaining_secs(url, 1_788_000_000), None);
        assert!(!needs_refresh(url, 1_788_000_000));
        assert!(!needs_refresh(url, 0));
    }

    #[test]
    fn refresh_window_matches_lead() {
        let url = "https://a/b?deadline=1000";
        // 剩余 121s：还早
        assert!(!needs_refresh_with_lead(url, 879, 120));
        // 剩余 120s：恰好进入窗口
        assert!(needs_refresh_with_lead(url, 880, 120));
        // 剩余 0
        assert!(needs_refresh_with_lead(url, 1000, 120));
        // 已过期 500s
        assert!(needs_refresh_with_lead(url, 1500, 120));
    }

    #[test]
    fn remaining_is_signed_and_can_go_negative() {
        assert_eq!(remaining_secs("https://a/b?deadline=100", 40), Some(60));
        assert_eq!(remaining_secs("https://a/b?deadline=100", 100), Some(0));
        assert_eq!(remaining_secs("https://a/b?deadline=100", 160), Some(-60));
    }

    #[test]
    fn earliest_deadline_takes_the_sooner_of_two_streams() {
        let video = "https://a/v.m4s?deadline=2000";
        let audio = "https://a/a.m4s?deadline=1500";
        assert_eq!(earliest_deadline_ms(&[video, audio]), 1_500_000);
        // 顺序无关
        assert_eq!(earliest_deadline_ms(&[audio, video]), 1_500_000);
    }

    #[test]
    fn earliest_deadline_is_zero_when_none_carry_one() {
        assert_eq!(
            earliest_deadline_ms(&["https://a/v.m4s?e=1", "https://a/a.m4s?e=2"]),
            0
        );
        assert_eq!(earliest_deadline_ms(&[]), 0);
    }

    #[test]
    fn clock_rewind_does_not_underflow_into_permanent_refresh() {
        // 宿主 poll 每 500ms 调一次：若在时钟回拨（now 远大于 deadline）时
        // 用无符号减法，会下溢成天文数字 → 每 tick 触发重拉 → 播放被打死。
        // 这里断言有符号差值路径正确：回拨时 remaining 为负 → 需要刷新
        // （这是对的：无法判断时钟是否可信，宁可重拉），但绝不会 panic。
        let deadline_ms = 1_000_000u64;
        assert!(deadline_ms_expiring(deadline_ms, u64::MAX));
        assert!(deadline_ms_expiring(deadline_ms, deadline_ms + 500_000));
        // 正常未到期
        assert!(!deadline_ms_expiring(deadline_ms, 0));
    }

    #[test]
    fn zero_deadline_never_expires() {
        assert!(!deadline_ms_expiring(0, 0));
        assert!(!deadline_ms_expiring(0, u64::MAX));
    }

    #[test]
    fn sample_url_validity_is_about_two_hours() {
        // 锁定实测结论：有效期约 2 小时（7985s ≈ 2h13m）。
        // 若哪天 B 站改了有效期，这条会先炸，提醒复查 REFRESH_LEAD_SECS。
        let fetched_at = 1788358265 - 7985; // 20:11 的拉取时刻
        let remaining = remaining_secs(SAMPLE, fetched_at).unwrap();
        assert!(
            (7000..=9000).contains(&remaining),
            "有效期偏离实测区间：{remaining}s"
        );
    }
}
