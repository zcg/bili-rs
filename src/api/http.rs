//! B 站接口 / 播放地址共用的请求身份头（反盗链 + CDN 限速规避）。
//!
//! **为什么必须只有一份**：B 站 CDN 对 `User-Agent` 敏感——Safari 身份不被
//! 限速，Chrome 身份会被周期性限速（播起来一顿一顿，即"饥饿"；参考 PiliPlus
//! 的测速代码同款结论）。同一进程里「探测/测速」与「真正拉流」如果用不同
//! 身份，探测得到的"哪些 CDN 快、哪些是死的"就不代表真实播放表现：选源会
//! 挑中"探测时快、拉流时被限速"的地址。此前仓库里有三份副本，其中
//! `probe_url` 那份恰好是 Chrome 味 UA——正是踩在这个坑上。
//!
//! **为什么放 api 层而不是 core**：`core` 的模块契约是"与业务无关的通用设施"，
//! 而这里是 B 站业务身份；且 `playback` 早已依赖 `crate::api`
//! （`api::video::{cdn_candidate_url, host_error_score}`），反向引用不新增依赖环。
//!
//! **超时未统一**（有意）：本模块只统一"身份"，不统一超时——三处超时用途
//! 不同且各自有取舍，见 [`crate::api::video::probe_url`]（HEAD 快速判活 3s）、
//! `api::video::measure_speed`（下载测速上限 6s）、`playback::probe_one`
//! （单候选限时测速 2s）；把它们折成一个数字只会让某一处失真。

/// 防盗链 Referer：B 站播放地址/CDN 直链都要求带它，否则 403。
pub const BILI_REFERER: &str = "https://www.bilibili.com";

/// 请求身份 UA（**必须 Safari**，理由见模块注释）。
pub const BILI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.2 Safari/605.1.15";

/// 反盗链头整表：`(header, value)` 形式，便于整批发给 Erika
/// （`MediaRequest::with_http_headers`）或逐个塞进 reqwest 的 `RequestBuilder`。
pub const BILI_HEADERS: &[(&str, &str)] = &[("Referer", BILI_REFERER), ("User-Agent", BILI_UA)];
