//! CDN **区域节点表**：按地区列出的 B 站边缘节点 host（PiliNara `cdn_node_store.dart` 的移植）
//!
//! ## 为什么需要它（相对 [`crate::api::cdn`] 的固定枚举）
//!
//! `cdn::CDN_LIST` 是 20 个**厂商镜像域名**（`upos-sz-mirrorali.bilivideo.com`
//! 一类），由 B 站调度器决定落到哪个地区机房——用户无法指定"我要上海电信"。
//! 而实测中"同城 ISP 边缘节点"与"跨省镜像"的差距可以到数倍（PiliNara 加这个
//! 功能的原因，见其 `assets/cdn_nodes.json`：25 地区 / 362 个 `cn-xx-<isp>-nn-nn`
//! 形态的边缘节点）。本模块提供第二层选路：**用户直接指定节点 host**。
//!
//! ## 数据来源与信任模型（关键安全约束）
//!
//! 节点表**不随包内置快照**：唯一来源是 [SOURCES] 里的三个 CCB 项目 URL
//! （jsdelivr → gh-proxy → raw.githubusercontent，逐个回退）。既然数据全部来自
//! **外部不受信来源**，[parse] 会逐条校验：
//!
//! 1. 结构：`{ "地区": ["host", ...] }`，地区非空字符串、值必须是字符串数组；
//! 2. host 形态：[`is_valid_node_host`] 的字符集与层级校验；
//! 3. **后缀白名单**：[`ALLOWED_SUFFIXES`] —— 只有 B 站系媒体域才被接受，
//!    否则一份被投毒的列表就能把全部视频流量重定向到第三方（这是本模块
//!    最重要的防护，逐条对应 PiliNara `cdn_node_store.dart:138-150`）。
//!
//! 校验通过的规范化结果才会落盘（`cdn_nodes.json`），下次启动直接读它，
//! 不会再走网络。因此磁盘缓存本身是可信的——**但它仍然只在 [parse] 里被
//! 校验后使用**，不做"信文件"的假设。
//!
//! ## 与固定枚举的关系
//!
//! 二者并存不互斥：`cdn::current_names()` 仍是持久化的选路真源，节点 host 以
//! `node:<host>` 形式走同一条链（见 `cdn::resolve_host`）。

use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use crate::api::Service;
use crate::api::http::BILI_HEADERS;
use crate::api::http::BILI_UA;
use crate::api::video::prepare_sample_url;
use crate::api::video::speed_test_client;
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use reqwest::Client as ReqwestClient;
use reqwest::StatusCode;
use reqwest::blocking;
use std::collections::BTreeMap;
use std::fs::create_dir_all;
use std::fs::read_to_string;
use std::fs::write;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use url::Url;

/// 数据源（逐个回退）。顺序 = 可达性优先级：jsdelivr 直连最稳，其余两个
/// 是镜像与官方 raw——后者在国内网络常被墙，故排最后。
pub const SOURCES: &[&str] = &[
    "https://cdn.jsdelivr.net/gh/Kanda-Akihito-Kun/ccb@main/data/cdn.json",
    "https://gh-proxy.com/https://raw.githubusercontent.com/Kanda-Akihito-Kun/ccb/main/data/cdn.json",
    "https://raw.githubusercontent.com/Kanda-Akihito-Kun/ccb/main/data/cdn.json",
];

/// 地区展示顺序（PiliNara `cdn_node_store.dart:13-39` 的固定表；表外地区排末尾）。
pub const REGION_ORDER: &[&str] = &[
    "北京", "上海", "广东", "深圳", "福建", "河北", "黑省", "河南", "湖北", "湖南", "江苏", "江西",
    "辽宁", "内蒙", "山东", "山西", "陕西", "四川", "重庆", "天津", "新疆", "浙江", "外建", "香港",
    "海外",
];

/// 允许的节点 host 后缀：**只信 B 站系媒体域**。
///
/// 三个后缀覆盖 B 站国内直链（`bilivideo.com` / `bilivideo.cn`）与海外
/// Akamai 节点（`akamaized.net`）。这不是"遗漏"而是刻意的窄口径——多一个后缀
/// 就多一条把流量导向三方域名的投毒路径。
pub const ALLOWED_SUFFIXES: &[&str] = &[".bilivideo.com", ".bilivideo.cn", ".akamaized.net"];

/// 地区 → host 列表。`BTreeMap` 让序列化结果稳定（同内容不产生 diff 噪声）。
pub type Nodes = BTreeMap<String, Vec<String>>;

/// 磁盘缓存里的节点表包装（`version` 为将来格式变更留位；当前只认 1）。
#[derive(Debug, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    /// 上次刷新成功的时间戳（Unix 毫秒）。0 = 从未成功刷新过。
    updated_ms: u64,
    nodes: Nodes,
}

const CACHE_VERSION: u32 = 1;

fn cache_path() -> PathBuf {
    data_dir().join("cdn_nodes.json")
}

// 内存缓存：`None` = 尚未从磁盘读（或磁盘无有效数据）。
// 包 `Mutex` 而非 `RwLock`：读也只是一次 clone 小表，锁竞争可忽略，不必为
// 读写分离付出额外复杂度。
//
// 表内存 `Arc<Nodes>` 而不是 `Nodes`：这张表有 25 个地区 × 362 个 host（约 390 个
// String ≈ 20KB），而 `nodes()` 的调用方**每个都立刻整表深拷贝**——设置页每次
// 渲染要调 4~5 次（`flat_items` 1 次 + `label_of` 2~3 次），也就是每次渲染白拷
// 4~5 份 390 个 String。改 `Arc` 后取表是引用计数递增（O(1)），真正需要自己那份
// 副本的调用方（刷新流程）再 `Arc::make_mut`。
static NODES: OnceLock<Mutex<Option<Arc<Nodes>>>> = OnceLock::new();
static UPDATED_MS: OnceLock<Mutex<u64>> = OnceLock::new();

/// `flat_items()` 的记忆化结果（按 `updated_ms` 版本号失效）。
///
/// 设置页每次渲染都要展开这张表（362 条 × 3 个 String ≈ 1086 次分配），
/// 而表本身**只在用户点「更新节点列表」时才变**。缓存整份展开结果，
/// 版本号一变就重算——省掉每次渲染上千次分配。
pub type FlatItem = (String, String, String);

/// [`FLAT_ITEMS`] 里的一项：`(节点表版本, 展开结果)`。
type FlatItemsCache = (u64, Arc<Vec<FlatItem>>);

static FLAT_ITEMS: OnceLock<Mutex<Option<FlatItemsCache>>> = OnceLock::new();

fn nodes_cell() -> &'static Mutex<Option<Arc<Nodes>>> {
    NODES.get_or_init(|| Mutex::new(load_from_disk().map(|(n, _)| Arc::new(n))))
}

fn updated_cell() -> &'static Mutex<u64> {
    UPDATED_MS.get_or_init(|| Mutex::new(load_from_disk().map(|(_, t)| t).unwrap_or(0)))
}

/// 从磁盘读缓存。文件不存在 / JSON 坏 / **校验不通过**（`parse` 返回 None）
/// 一律当作"没有节点表"，不返回部分结果——半张表会让"上海"有节点而"北京"
/// 凭空消失，用户看到的是随机缺口而非"表没加载"这个明确状态。
fn load_from_disk() -> Option<(Nodes, u64)> {
    let raw = read_to_string(cache_path()).ok()?;
    let parsed: CacheFile = serde_json::from_str(&raw).ok()?;
    if parsed.version != CACHE_VERSION {
        return None;
    }
    let nodes = parse(&parsed.nodes)?;
    Some((nodes, parsed.updated_ms))
}

/// 获取节点表（惰性读盘，进程内只读一次）。
///
/// 返回 `None` = 尚无节点表（用户从没刷新成功过）。这是**正常状态**，不是
/// 错误：节点表要联网拉，首启/断网时就是没有，UI 应显示"未获取，点击更新"。
///
/// 返回 `Arc<Nodes>`：调用方只读，取表是 O(1) 引用计数递增而非整表深拷贝
/// （约 390 个 String）。需要自己可改的副本时用 `Arc::make_mut`。
pub fn nodes() -> Option<Arc<Nodes>> {
    nodes_cell()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// 上次刷新成功的时间（Unix 毫秒）；0 = 从未成功过。
pub fn updated_ms() -> u64 {
    *updated_cell().lock().unwrap_or_else(|p| p.into_inner())
}

/// 节点表是否已可用（UI 用它决定显示"刷新"还是"获取"）。
pub fn is_loaded() -> bool {
    nodes_cell().lock().unwrap_or_else(|p| p.into_inner()).is_some()
}

/// 校验并规范化一份节点数据；**无任何有效条目时返回 `None`**。
///
/// 逐条丢弃非法项而不是整份拒绝：上游表里混进一两个脏 host 是常态（人工维护
/// 的社区数据），为它放弃整张表不可接受；而脏数据点单独被丢是安全的。
pub fn parse(json: &Nodes) -> Option<Nodes> {
    let mut out: Nodes = Nodes::new();
    for (region, hosts) in json {
        let region = region.trim();
        if region.is_empty() {
            continue;
        }
        let valid: Vec<String> = hosts
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| is_valid_node_host(h))
            .collect();
        if !valid.is_empty() {
            out.insert(region.to_string(), valid);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// 节点 host 形态校验：域名层级 + 字符集 + **后缀白名单**。
///
/// 拒绝：含协议/路径/端口/空格的串（`http://…`、`host:443`、`host/x`）、
/// 层级不足（`localhost`）、空标签（`a..b`）、首尾连字符。
pub fn is_valid_node_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    // 只允许 ASCII 的 [a-z0-9.-]（调用方已 to_ascii_lowercase）
    if !host
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return false;
    }
    // 至少两段（必须有 TLD），且没有空标签
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|l| l.is_empty() || l.starts_with('-') || l.ends_with('-')) {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    // ⚠️ **PCDN / MCDN / 第三方 edge 调度域一律不算合法节点**（2026-10-18）。
    //
    // 后缀白名单只保证"不是外域"，但 B 站自己的 PCDN 域（`*.mcdn.bilivideo.cn`）
    // 与 `edge*` 前缀的调度域**后缀完全吻合**——它们正是"能连上但极差"的那一类
    // （实测 `edge.mountaintoys.cn`：延迟 772ms、评分 0.29，还被选成了当前线路）。
    // 必须在这一层拒掉：节点表 / 节点下拉 / 自适应候选池全部只认这一份校验。
    let first = lower.split('.').next().unwrap_or("");
    if lower.contains(".mcdn.") || first.starts_with("edge") {
        return false;
    }
    ALLOWED_SUFFIXES.iter().any(|suffix| lower.ends_with(suffix))
}

/// 排序后的地区列表：先按 [REGION_ORDER] 的固定顺序，表外地区按字典序附在末尾。
///
/// 固定顺序的意义是**跨会话稳定**：字典序会把"上海"排到"北京"后面，用户每次
/// 找同一个地区都要重新扫一遍列表。
pub fn sorted_regions(nodes: &Nodes) -> Vec<String> {
    let rank = |r: &str| {
        REGION_ORDER
            .iter()
            .position(|x| *x == r)
            .unwrap_or(REGION_ORDER.len())
    };
    let mut out: Vec<String> = nodes.keys().cloned().collect();
    out.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    out
}

/// 由 host 推断运营商/线路类型。命中不了返回 `None`（不猜）。
///
/// 判据来自 host 的线路段（B 站边缘节点命名 `cn-<城市>-<线路>-<机房>-<编号>`），
/// 与 PiliNara `cdn_node_store.dart:161-173` 同源。
pub fn isp_of(host: &str) -> Option<&'static str> {
    // 顺序有讲究：`bcache`/`gotcha` 是整段前缀特征，先于 `-ct-` 之类的中缀
    // 判据——否则 `cn-xx-bcache-01` 会被别的规则先捕获。
    if host.contains("bcache") {
        return Some("B站自建");
    }
    if host.contains("gotcha") {
        return Some("外建");
    }
    if host.contains("-ct-") {
        return Some("电信");
    }
    if host.contains("-cu-") {
        return Some("联通");
    }
    if host.contains("-cm-") {
        return Some("移动");
    }
    if host.contains("-cc-") {
        return Some("长城宽带");
    }
    if host.contains("-fx-") {
        return Some("方正宽带");
    }
    if host.contains("-gd-") {
        return Some("鹏博士");
    }
    if host.contains("-se-") {
        return Some("世纪互联");
    }
    if host.contains("-wasu-") {
        return Some("华数");
    }
    None
}

/// 节点短标签：`cn-sh-ct-01-01.bilivideo.com` → `电信 01-01`。
///
/// 只取首段与其**尾部编号**：`cn-sh-ct-01-01` 里的 `cn-sh-ct` 是地区与线路
/// （地区已在分组标题里，线路已由 [`isp_of`] 表达），重复展出让列表更难扫。
/// 推断不出运营商时退回首段原文（如 `d0--cn-gotcha09` 这类不规则的官方节点）。
pub fn node_title_of(host: &str) -> String {
    let label = host.split('.').next().unwrap_or(host);
    let Some(isp) = isp_of(host) else {
        return label.to_string();
    };
    // 尾部形如 `01-01` / `01` 的编号段（可能多位，用 `-` 连接）
    let numbers = label
        .rsplit_once('-')
        .map(|(_, tail)| tail)
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()));
    let numbers = numbers
        .and_then(|_| {
            // 向前回溯所有纯数字段，拼出完整编号（`01-01` → 起点在倒数第二段）
            let mut parts: Vec<&str> = Vec::new();
            for part in label.split('-').rev() {
                if part.bytes().all(|b| b.is_ascii_digit()) && !part.is_empty() {
                    parts.push(part);
                } else {
                    break;
                }
            }
            parts.reverse();
            (!parts.is_empty()).then(|| parts.join("-"))
        });
    match numbers {
        Some(n) => format!("{isp} {n}"),
        None => format!("{isp} {label}"),
    }
}

/// 反查 host 的完整标注：`上海·电信 01-01`。不在表中 / 表未加载返回 `None`。
pub fn label_of(host: &str) -> Option<String> {
    let nodes = nodes()?;
    nodes.iter().find_map(|(region, hosts)| {
        hosts
            .iter()
            .any(|h| h == host)
            .then(|| format!("{region}·{}", node_title_of(host)))
    })
}

/// 反查 host 所属地区（打开选择器时用来预选）。不在表中返回 `None`。
pub fn region_of(host: &str) -> Option<String> {
    let nodes = nodes()?;
    nodes
        .iter()
        .find(|(_, hosts)| hosts.iter().any(|h| h == host))
        .map(|(region, _)| region.clone())
}

/// 某地区下的全部 host（地区不存在 / 表未加载 → 空表）。
///
/// 给 `api::node_speed::start_refresh` 用："只重测最快区域"这条增量路径需要
/// 把区域展开成 host 列表。
pub fn hosts_of_region(region: &str) -> Vec<String> {
    nodes()
        .and_then(|n| n.get(region).cloned())
        .unwrap_or_default()
}

/// 表内全部 host（编辑/展示用；顺序 = 地区顺序 + 表内原序）。
pub fn all_hosts() -> Vec<String> {
    let Some(nodes) = nodes() else {
        return Vec::new();
    };
    sorted_regions(&nodes)
        .into_iter()
        .filter_map(|r| nodes.get(&r).cloned())
        .flatten()
        .collect()
}

/// 列表项供 UI 展示：`(地区, host, 短标签)`，按地区固定顺序 + 表内顺序展开。
///
/// **按表版本号记忆化**：设置页每次渲染都要展开这张表（362 条 × 3 个 String
/// ≈ 1086 次堆分配），而节点表只在用户点「更新节点列表」时才变（`updated_ms`
/// 前进）。缓存整份展开结果，版本号一变就重算。
///
/// 返回 `Arc<Vec<..>>`：调用方（`settings.rs` 的下拉）只读，且要把它同时喂给
/// `node_labels` 的构造与 ComboBox 的 items——克隆 Arc 比克隆 362 组三元组便宜
/// 两个数量级。
pub fn flat_items() -> Arc<Vec<FlatItem>> {
    let version = updated_ms();
    let cache = FLAT_ITEMS.get_or_init(|| Mutex::new(None));
    // 命中路径：一次全局锁 + 一次版本号比较，无分配。
    if let Some((cached_version, items)) = cache.lock().unwrap_or_else(|p| p.into_inner()).as_ref()
        && *cached_version == version
    {
        return items.clone();
    }
    let built: Arc<Vec<FlatItem>> = Arc::new(build_flat_items());
    *cache.lock().unwrap_or_else(|p| p.into_inner()) = Some((version, built.clone()));
    built
}

/// 真正展开节点表（`flat_items` 的未缓存实现）。
fn build_flat_items() -> Vec<FlatItem> {
    let Some(nodes) = nodes() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for region in sorted_regions(&nodes) {
        if let Some(hosts) = nodes.get(&region) {
            for host in hosts {
                out.push((region.clone(), host.clone(), node_title_of(host)));
            }
        }
    }
    out
}

/// 多源回退刷新节点表，成功则落盘并更新内存。
///
/// **必须是同步阻塞调用**（要走网络），因此只能由后台线程调用——UI 线程调用
/// 会卡住消息循环。错误信息是给用户看的中文。
pub fn refresh() -> Result<usize, String> {
    let client = ReqwestClient::builder()
        .connect_timeout(Duration::from_secs(10))
        // 整请求超时（不只是首字节）：某个源黑洞时不能让刷新挂死
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| format!("创建请求失败：{e}"))?;

    let mut last_err = String::new();
    for url in SOURCES {
        let host = url.split('/').nth(2).unwrap_or(url);
        let text = match Service::get().block_on(async {
            // 拉取的是 GitHub 数据，**不能带 B 站 referer/UA**（会触发跨域策略
            // 且无必要），用普通 UA 即可
            client
                .get(*url)
                .header("User-Agent", BILI_UA)
                .send()
                .await
                .and_then(|r| r.error_for_status())
        }) {
            Ok(resp) => match Service::get()
                .block_on(async { resp.text().await })
            {
                Ok(body) => body,
                Err(e) => {
                    last_err = format!("{host} 读取失败：{e}");
                    continue;
                }
            },
            Err(e) => {
                last_err = format!("{host} 请求失败：{e}");
                continue;
            }
        };

        let raw: Nodes = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                last_err = format!("{host} 数据格式错误：{e}");
                continue;
            }
        };
        // 校验不通过（如被投毒成三方域名）→ 换下一个源，绝不落盘
        let Some(parsed) = parse(&raw) else {
            last_err = format!(
                "{host} 数据未通过校验（需为 B 站媒体域，见 ALLOWED_SUFFIXES）"
            );
            continue;
        };

        let count: usize = parsed.values().map(|v| v.len()).sum();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        // 内存先行（本次刷新立即生效，与磁盘成败解耦——与 `cdn::select_multi`
        // 同一策略：写盘失败不该让用户刚看到的数据失效）。
        // 表与 `flat_items` 记忆化共享同一个 `Arc`：这里建一次、展平一次，
        // 渲染期两者都只克隆引用计数。
        let shared = Arc::new(parsed);
        *nodes_cell().lock().unwrap_or_else(|p| p.into_inner()) = Some(shared.clone());
        *updated_cell().lock().unwrap_or_else(|p| p.into_inner()) = now_ms;
        // 版本号已前进 → 主动失效展开缓存（`flat_items` 的版本号判据也会
        // 抓到，但这里显式清掉可以让下一帧直接重建，不必先算一遍再比）。
        *FLAT_ITEMS
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some((now_ms, Arc::new(build_flat_items())));
        save_to_disk(&shared, now_ms);
        diag(format!(
            "[cdn-nodes] 节点表已更新：{count} 个节点 / {} 个地区（来源 {host}）",
            shared.len()
        ));
        return Ok(count);
    }

    diag(format!("[cdn-nodes] 刷新失败：{last_err}"));
    Err(if last_err.is_empty() {
        "更新失败，请检查网络后重试".to_string()
    } else {
        format!("更新失败：{last_err}")
    })
}

/// 落盘（失败只记诊断，不影响本次已生效的内存数据）。
fn save_to_disk(nodes: &Nodes, updated_ms: u64) {
    let file = CacheFile {
        version: CACHE_VERSION,
        updated_ms,
        nodes: nodes.clone(),
    };
    let json = match serde_json::to_string(&file) {
        Ok(j) => j,
        Err(err) => {
            diag(format!("[cdn-nodes] 序列化失败，未写盘：{err}"));
            return;
        }
    };
    let path = cache_path();
    if let Some(parent) = path.parent()
        && let Err(err) = create_dir_all(parent)
    {
        diag(format!("[cdn-nodes] 创建目录 {} 失败：{err}", parent.display()));
        return;
    }
    if let Err(err) = write(&path, json) {
        diag(format!(
            "[cdn-nodes] 写入 {} 失败（本次刷新只在内存生效）：{err}",
            path.display()
        ));
    }
}

/// 单个节点测速：**从首包到达开始计时**，下载 2MB 或 5s 即出结果，单位 MB/s。
///
/// 与 [`crate::api::video`] 的 `measure_speed`（CDN 枚举整表测速用）的差别
/// 就是这里的计时口径，它解决的是"建连慢但带宽足"的节点排名失真：`measure_speed`
/// 从 `send()` 返回就开始计时（把 TCP + TLS 握手与首字节等待都算进分母），
/// 一个 RTT 高但吞吐正常的边缘节点会被排到很后面。口径取自 PiliNara
/// `cdn_select_dialog.dart:97-121`（`dataStart` 在第一次 `onReceiveProgress`
/// 回调时才置位，`baseline` 记下此刻已收字节，结果 = (总收字节 − baseline) /
/// (now − dataStart)）。
///
/// `sample_url` 必须是 `/upgcxcode/` 形态的直链（否则替换 host 无意义，
/// 见 [`crate::api::video`] 的 `prepare_sample_url` 说明）。
pub fn speed_test_host(sample_url: &str, host: &str) -> Result<f64, String> {
    let prepared = prepare_sample_url(sample_url, host)
        .ok_or_else(|| "样本地址不可用".to_string())?;
    Service::get().block_on(async { measure_first_byte(&prepared).await })
}

/// 首包计时测速核心（`pub(crate)`，供 `video.rs` 复用同一口径）。
pub(crate) async fn measure_first_byte(url: &str) -> Result<f64, String> {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    const MAX_DURATION: Duration = Duration::from_secs(5);

    let client = speed_test_client();
    let mut req = client.get(url);
    for (k, v) in BILI_HEADERS {
        req = req.header(*k, *v);
    }
    let mut resp = req.send().await.map_err(|e| format!("请求失败：{e}"))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        // 4xx 多半是"这个视频用该节点签不过"（镜像域名对 mcdn 直链的签名是放行的，
        // 但个别节点会拒绝），给用户一句能理解的话而不是裸状态码
        return Err(if (400..500).contains(&status) {
            format!("此节点不可用（HTTP {status}）")
        } else {
            format!("HTTP {status}")
        });
    }

    // 首包到达：计时起点。此前收到的字节（其实只有 0）都算基线。
    let mut downloaded: u64 = 0;
    let first = match resp.chunk().await {
        Ok(Some(chunk)) => chunk,
        Ok(None) => return Ok(0.0), // 空响应体：无从测速，按 0 处理
        Err(e) => return Err(format!("读取失败：{e}")),
    };
    let start = Instant::now();
    downloaded += first.len() as u64;
    while downloaded < MAX_BYTES && start.elapsed() < MAX_DURATION {
        match resp.chunk().await {
            Ok(Some(chunk)) => downloaded += chunk.len() as u64,
            Ok(None) => break,
            // 已经有足够样本时中途断流不算失败；一个字节都没读满就断报错
            Err(e) => {
                if downloaded < 64 * 1024 {
                    return Err(format!("传输中断：{e}"));
                }
                break;
            }
        }
    }
    // 分母保底 1ms：首包与读完可能落在同一毫秒，除零会得到 inf
    let secs = start.elapsed().as_secs_f64().max(0.001);
    Ok(downloaded as f64 / secs / 1024.0 / 1024.0)
}

// ---- 自适应选路用的**主动探测**（吞吐 + 延迟）----
//
// 与上面 `speed_test_host` / `measure_first_byte` 的分工：
// * `measure_first_byte`：给"用户点了某个节点，我要知道它多快"用（2MB/5s，单位 MB/s）；
// * 本节的 `probe_route`：给**后台自适应循环**用——每次只拉几十~百来 KB，
//   同时给出**吞吐**与**两段延迟**（建连 / 首字节），且必须能在播放中安全跑。
//
// 探测口径（与 `prefs::net_adaptive` 模块头的表一致，改一处必须改两处）：
// * 吞吐分母 = **首个数据字节 → 读完预算字节**（不含握手）：握手算进分母会把
//   "建连慢但带宽足"的节点排到后面（历史 `measure_speed` 的失真点）；
// * `connect_ms` = 请求发出 → 响应头到达（DNS+TCP+TLS+请求往返+服务器首响应）；
// * `ttfb_ms` = 请求发出 → 首个数据字节（含建连）；
// * 连接**每次都是冷连接**（[`probe_client`] 关掉了连接池复用），所以建连段是
//   真实握手成本——这正是"换 host 要付的代价"。

/// 自适应探测用的样本直链（进程内复用，见 `prefs::net_adaptive::SAMPLE_TTL_MS`）。
#[derive(Debug, Clone, PartialEq)]
pub struct SampleStreams {
    /// 视频流直链（`/upgcxcode/` 形态，host 可替换）。
    pub video: String,
    /// 音频流直链（未使用，留给"音频单独受限"的将来接线；当前只测视频流）。
    pub audio: Option<String>,
    /// 视频直链自身的 host（`default` 选路的展示与探测目标）。
    pub video_host: String,
    /// 取得时刻（Unix 毫秒；由调用方填）。
    pub fetched_ms: u64,
}

/// 样本视频（与 [`crate::api::video`] 的手动测速用同一个：低画质、体积小、
/// 常年可用；用同一个样本才能让两处数字可比）。
const SAMPLE_BVID: &str = "BV1fK4y1t7hj";
const SAMPLE_CID: u64 = 196_018_899;

/// 单次探测结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RouteProbe {
    /// 吞吐（MB/s；分母 = 首字节→读完）。
    pub mbps: f64,
    /// 建连段（ms；请求发出 → 响应头）。
    pub connect_ms: f64,
    /// 首字节（ms；请求发出 → 首个数据字节，含建连）。
    pub ttfb_ms: f64,
    /// 实际读到的字节数。
    pub bytes: u64,
}

/// 吞吐计量的**最短耗时**：短于它就不出数（样本丢弃，不夹分母）。
///
/// 为什么是"丢弃"而不是"把分母夹到 1ms"：夹分母会把"实际上瞬间读完"变成一个
/// **巨大的假吞吐**（96KB / 1ms ≈ 94 MB/s，更小的时间片更大）。真机面板出现过
/// `664540.6 MB/s`（≈664 TB/s）——分母过小正是这类数字的温床之一（另一个是
/// 单位混用）。宁可少一个样本，也不产出一个物理上不可能的数。
pub const MIN_MEASURE_SECS: f64 = 0.003;
/// 吞吐的**物理上限**（MB/s）：100 Gbps ≈ 12 500 MB/s。
///
/// 与 `prefs::net_adaptive::PHYSICAL_MAX_MBPS` 同一量级：那边是**入库闸**
/// （坏数不传播），这里是**出口闸**（坏数不产生）。两处都要有。
pub const MAX_PLAUSIBLE_MBPS: f64 = 12_500.0;

/// 由「字节数 + 耗时」算吞吐（**纯函数**，可单测）：不可信的组合一律 `None`。
///
/// `None` 的三种情形（单测逐条钉住）：
/// 1. `bytes == 0`（空响应体）；
/// 2. `secs` 非有限 / ≤0 / 短于 [`MIN_MEASURE_SECS`]（计时器没起、耗时≈0、
///    或"读完"与"首字节"落在同一时间片）；
/// 3. 算出来超过 [`MAX_PLAUSIBLE_MBPS`]（物理上不可能 → 是测量坏了，不是链路快）。
pub fn measured_mbps(bytes: u64, secs: f64) -> Option<f64> {
    if bytes == 0 || !secs.is_finite() || secs < MIN_MEASURE_SECS {
        return None;
    }
    let mbps = bytes as f64 / secs / 1_048_576.0;
    (mbps.is_finite() && mbps > 0.0 && mbps <= MAX_PLAUSIBLE_MBPS).then_some(mbps)
}

/// 探测专用 HTTP client：**每次都是冷连接**（连接池复用关掉）。
///
/// 为什么关掉复用：延迟的两段计时里，"建连段"必须包含 DNS+TCP+TLS 才算真实
/// 代价；若复用连接，同一 host 的第二次探测建连段会趋近 0，把一条"换过去要
/// 付 300ms 握手"的线路显示成"延迟 5ms"。探测频率很低（分钟级），冷连接的
/// 额外开销只在探测自己身上。
fn probe_client() -> Option<&'static blocking::Client> {
    static CLIENT: OnceLock<Option<blocking::Client>> =
        OnceLock::new();
    CLIENT
        .get_or_init(|| {
            blocking::Client::builder()
                .pool_max_idle_per_host(0)
                .connect_timeout(Duration::from_secs(4))
                // 默认超时给足（普通复测用）；种子探测按请求覆盖成更小的值。
                // 必须 ≥ `net_adaptive::PROBE_TIMEOUT_MS`，否则普通探测会被这里截断。
                .timeout(Duration::from_secs(8))
                .build()
                .ok()
        })
        .as_ref()
}

/// 去掉 `bw=` 带宽上限参数（B 站 CDN 会按它限速，留着测出来的是上限不是能力）。
/// 与 `api::video::strip_bw` 同一口径（那边是私有的，不跨模块改它）。
fn strip_bw_param(url: &str) -> String {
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

/// 取一份自适应探测用的样本直链（走 B 站播放接口，必须后台线程调用）。
pub fn fetch_sample_streams() -> Result<SampleStreams, String> {
    use bpi_rs::ids::{Bvid, Cid};
    use bpi_rs::video::params::VideoPlayUrlParams;

    let service = Service::get();
    service.block_on(async {
        let bvid: Bvid = SAMPLE_BVID
            .parse()
            .map_err(|e: bpi_rs::BpiError| e.to_string())?;
        let cid = Cid::new(SAMPLE_CID).map_err(|e| e.to_string())?;
        // fnval=4048 请求 DASH；quality(32)=480P（样本越小越省流量，测的是链路不是画质）
        let params = VideoPlayUrlParams::from_bvid(bvid, cid)
            .quality(32)
            .format_flags(4048);
        let data = service
            .client()
            .video()
            .play_url(params)
            .await
            .map_err(|e| format!("拉样本播放地址失败：{e}"))?;
        let dash = data
            .dash
            .ok_or_else(|| "样本视频无 DASH 地址".to_string())?;
        // **优先挑 `/upgcxcode/` 形态的直链**：镜像域名只服务该路径
        // （`prepare_sample_url` 的硬约束），拿一条 TF 直链当样本会让所有
        // 镜像线路都"替换失败"——那不是线路的问题，是样本的问题。
        let preferred = |u: &&String| !u.is_empty() && u.contains("/upgcxcode/");
        let usable = |u: &&String| !u.is_empty();
        let video = dash
            .video
            .iter()
            .map(|s| &s.base_url)
            .find(preferred)
            .or_else(|| dash.video.iter().map(|s| &s.base_url).find(usable))
            .map(|u| strip_bw_param(u))
            .ok_or_else(|| "样本视频无视频流地址".to_string())?;
        let audio = dash
            .audio
            .iter()
            .map(|s| &s.base_url)
            .find(preferred)
            .or_else(|| dash.audio.iter().map(|s| &s.base_url).find(usable))
            .map(|u| strip_bw_param(u));
        let video_host = Url::parse(&video)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        Ok(SampleStreams {
            video,
            audio,
            video_host,
            fetched_ms: 0,
        })
    })
}

/// 对一条线路做一次**限量探测**：拉 `budget_bytes` 字节，返回吞吐与两段延迟。
///
/// `host = None` → 不替换 host，直接测样本直链自身（`default` / `backup` 这类
/// "不替换"的选路，成绩就是官方直链的成绩，不做假装）。
/// `budget_bytes` 会被夹到 ≥16KB（太小的样本会让计时分辨率主导误差）并把
/// `Range` 写成 `bytes=0-(budget-1)`。
/// `timeout_ms` = 单次请求的硬超时（连接 + 全程）：开播前的种子探测会传一个
/// 更小的值，好让"开播前先测一轮"有明确的耗时上限（见 `prefs::net_adaptive` §7）。
pub fn probe_route(
    sample_url: &str,
    host: Option<&str>,
    budget_bytes: u64,
    timeout_ms: u64,
) -> Result<RouteProbe, String> {
    use reqwest::header::RANGE;
    use std::io::Read;

    const MIN_BUDGET: u64 = 16 * 1024;
    let budget = budget_bytes.max(MIN_BUDGET);
    let url = match host {
        // 只有 `/upgcxcode/` 直链可以换 host（见 video::prepare_sample_url）
        Some(h) => prepare_sample_url(sample_url, h)
            .ok_or_else(|| "样本地址不可用（非 upgcxcode 直链）".to_string())?,
        None => strip_bw_param(sample_url),
    };
    let client = probe_client().ok_or_else(|| "创建探测客户端失败".to_string())?;
    let mut req = client
        .get(&url)
        .header(RANGE, format!("bytes=0-{}", budget - 1))
        // 请求级超时覆盖客户端的默认值（种子探测只有 2s）
        .timeout(Duration::from_millis(timeout_ms.max(500)));
    for (k, v) in BILI_HEADERS {
        req = req.header(*k, *v);
    }

    let t0 = Instant::now();
    let resp = req.send().map_err(|e| format!("请求失败：{e}"))?;
    // 建连段在此结算：响应头到达 = DNS+TCP+TLS+请求往返+服务器首响应都做完了
    let connect_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let status = resp.status();
    let usable = status == StatusCode::PARTIAL_CONTENT
        || (status.is_success() && resp.content_length().is_some());
    if !usable {
        return Err(if status.as_u16() >= 400 {
            format!("此节点不可用（HTTP {}）", status.as_u16())
        } else {
            format!("HTTP {}", status.as_u16())
        });
    }

    let mut reader = resp.take(budget);
    let mut buf = [0u8; 16 * 1024];
    let mut total: u64 = 0;
    let mut ttfb_ms = 0.0f64;
    let mut t_first = t0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if total == 0 {
                    // 首个数据字节：延迟计时终点、吞吐计时起点
                    ttfb_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    t_first = Instant::now();
                }
                total += n as u64;
                if total >= budget {
                    break;
                }
            }
            Err(e) => {
                if total == 0 {
                    return Err(format!("首字节读取失败：{e}"));
                }
                // 已经读到字节：用已读字节计分——那正是这段连接的真实吞吐
                break;
            }
        }
    }
    if total == 0 {
        return Err("空响应体（该节点没有返回数据）".to_string());
    }
    // 吞吐交给 [`measured_mbps`] 结算：耗时过短 / 字节为 0 / 结果超出物理上限
    // 一律**丢弃样本**（返回 Err），**不再把分母夹成 1ms** —— 夹分母就是在制造
    // 假的高吞吐（见那边注释里的真机事故）。
    let mbps = measured_mbps(total, t_first.elapsed().as_secs_f64()).ok_or_else(|| {
        format!(
            "样本不可信（{} 字节 / {:.1}ms），已丢弃",
            total,
            t_first.elapsed().as_secs_f64() * 1000.0
        )
    })?;
    Ok(RouteProbe {
        mbps,
        connect_ms,
        ttfb_ms,
        bytes: total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes_of(pairs: &[(&str, &[&str])]) -> Nodes {
        pairs
            .iter()
            .map(|(r, hs)| (r.to_string(), hs.iter().map(|h| h.to_string()).collect()))
            .collect()
    }

    #[test]
    fn rejects_non_bili_hosts() {
        // 投毒场景：把节点表指向三方域名 → 必须整条丢弃
        assert!(!is_valid_node_host("evil.example.com"));
        assert!(!is_valid_node_host("upos-sz-mirrorali.bilivideo.com.evil.com"));
        // 合法 B 站系后缀
        assert!(is_valid_node_host("cn-sh-ct-01-01.bilivideo.com"));
        assert!(is_valid_node_host("cn-hk-eq-bcache-01.bilivideo.cn"));
        assert!(is_valid_node_host("upos-hz-mirrorakam.akamaized.net"));
    }

    #[test]
    fn rejects_malformed_hosts() {
        // 含协议/端口/路径/空格/大写之外字符 → 一律不是 host 形态
        assert!(!is_valid_node_host("https://cn-sh-ct-01-01.bilivideo.com"));
        assert!(!is_valid_node_host("cn-sh-ct-01-01.bilivideo.com:4483"));
        assert!(!is_valid_node_host("cn-sh-ct-01-01.bilivideo.com/x"));
        assert!(!is_valid_node_host("cn-sh-ct-01-01.bilivideo.com "));
        assert!(!is_valid_node_host("localhost"));
        assert!(!is_valid_node_host("a..bilivideo.com"));
        assert!(!is_valid_node_host("-a.bilivideo.com"));
        assert!(!is_valid_node_host(""));
    }

    #[test]
    fn parse_drops_bad_entries_but_keeps_table() {
        let raw = nodes_of(&[
            ("上海", &["cn-sh-ct-01-01.bilivideo.com", "EVIL.com"]),
            ("", &["cn-bj-cc-03-14.bilivideo.com"]), // 空地区名 → 丢弃该组
            ("北京", &[]),                            // 空列表 → 丢弃该组
            ("广东", &["CN-GD-ct-01-01.BILIVIDEO.COM"]), // 大小写 → 规范化后接受
        ]);
        let out = parse(&raw).expect("有有效条目");
        assert_eq!(
            out.get("上海").unwrap(),
            &vec!["cn-sh-ct-01-01.bilivideo.com".to_string()]
        );
        assert!(!out.contains_key(""));
        assert!(!out.contains_key("北京"));
        assert_eq!(
            out.get("广东").unwrap(),
            &vec!["cn-gd-ct-01-01.bilivideo.com".to_string()]
        );
    }

    #[test]
    fn parse_returns_none_when_no_valid_entry() {
        let raw = nodes_of(&[("上海", &["evil.com", "http://x.bilivideo.com"])]);
        assert!(parse(&raw).is_none(), "全非法时必须返回 None，不能给半张表");
    }

    #[test]
    fn region_order_is_table_first_then_lexical() {
        let table = nodes_of(&[
            ("浙江", &["cn-zjhz-cm-01-29.bilivideo.com"]),
            ("北京", &["cn-bj-cc-03-14.bilivideo.com"]),
            ("火星", &["cn-xx-ct-01-01.bilivideo.com"]),
            ("海外", &["upos-hz-mirrorakam.akamaized.net"]),
        ]);
        // 表内顺序：北京(0) → 浙江(21) → 海外(24)；表外「火星」排最后
        assert_eq!(
            sorted_regions(&table),
            vec!["北京", "浙江", "海外", "火星"]
        );
    }

    #[test]
    fn isp_and_title_extraction() {
        assert_eq!(isp_of("cn-sh-ct-01-01.bilivideo.com"), Some("电信"));
        assert_eq!(isp_of("cn-nmghhht-cu-01-15.bilivideo.com"), Some("联通"));
        assert_eq!(isp_of("cn-hk-eq-bcache-01.bilivideo.com"), Some("B站自建"));
        assert_eq!(isp_of("upos-sz-mirrorali.bilivideo.com"), None);
        assert_eq!(node_title_of("cn-sh-ct-01-01.bilivideo.com"), "电信 01-01");
        assert_eq!(node_title_of("cn-sh-office-bcache-01.bilivideo.com"), "B站自建 01");
        // 不规则官方节点：推断不出运营商 → 退回首段原文
        assert_eq!(
            node_title_of("d0--cn-gotcha09.bilivideo.com"),
            "外建 d0--cn-gotcha09"
        );
    }

    /// `label_of` / `region_of` / `nodes` 依赖磁盘缓存——测试**只能断言确定性
    /// 的那一侧**，绝不写文件（写 `cdn_nodes.json` 会污染真实用户数据）：
    /// 节点表未加载（或该 host 不在表里）时 `label_of` 必须返回 `None`，
    /// 而不是返回一个编造的标签。
    #[test]
    fn label_lookup_is_none_when_table_absent() {
        let bogus = "cn-zz-ct-99-99.bilivideo.com";
        // 无论本机缓存是否存在，这个编造的 host 都不该有标签
        if nodes().is_none() {
            assert_eq!(label_of(bogus), None);
            assert_eq!(region_of(bogus), None);
            assert!(flat_items().is_empty());
        }
        assert_eq!(label_of(bogus), None);
    }

    // ---- 自适应探测的纯逻辑（网络部分不在单测里跑）----

    /// **吞吐结算的物理闸**（真机故障回归）：分母过小 / 字节为 0 / 结果越界
    /// 一律返回 `None`（样本丢弃），**绝不**产生天文数字。
    ///
    /// 真机面板曾显示 `664540.6 MB/s`（≈664 TB/s）：一个成因是"读完"与"首字节"
    /// 落在同一时间片、分母被夹成 1ms；另一个成因是 bytes/s 当 MB/s 用。这里把
    /// 前者的所有形态都钉住。
    #[test]
    fn measured_mbps_rejects_impossible_samples() {
        // 正常样本照常出数（96KB / 0.2s = 480KB/s ≈ 0.469 MB/s）
        let ok = measured_mbps(96 * 1024, 0.2).expect("正常样本必须出数");
        assert!((ok - 0.468_75).abs() < 0.001, "换算口径：{ok}");
        // 耗时≈0（同一切片上读完）→ 丢弃，而不是靠夹分母产出巨值
        assert_eq!(measured_mbps(96 * 1024, 0.0), None);
        assert_eq!(measured_mbps(96 * 1024, 1e-9), None);
        assert_eq!(measured_mbps(96 * 1024, MIN_MEASURE_SECS / 2.0), None);
        // 计时器未初始化 / 非法耗时
        assert_eq!(measured_mbps(96 * 1024, f64::NAN), None);
        assert_eq!(measured_mbps(96 * 1024, f64::INFINITY), None);
        assert_eq!(measured_mbps(96 * 1024, -1.0), None);
        // 字节为 0（空响应体）→ 丢弃
        assert_eq!(measured_mbps(0, 1.0), None);
        // 字节巨大 + 耗时极小 → 越界，丢弃（不是显示成 GB/s 的怪物）
        assert_eq!(measured_mbps(8 * 1024 * 1024 * 1024, 0.01), None);
        // 一切能出数的样本都必须在物理区间内
        for (bytes, secs) in [
            (16 * 1024u64, 0.003),
            (96 * 1024, 0.01),
            (64 * 1024, 5.0),
            (2 * 1024 * 1024, 0.5),
        ] {
            if let Some(v) = measured_mbps(bytes, secs) {
                assert!(v > 0.0 && v <= MAX_PLAUSIBLE_MBPS, "{bytes}/{secs} → {v}");
            }
        }
    }

    /// `bw=` 是 B 站下发的**带宽上限**参数：留着它测出来的是上限而不是链路能力，
    /// 而它在签名校验之外，删掉不破坏签名（与 `api::video::strip_bw` 同口径）。
    #[test]
    fn strip_bw_param_drops_bandwidth_cap_only() {
        assert_eq!(
            strip_bw_param("https://x.bilivideo.com/a?bw=84445&e=1"),
            "https://x.bilivideo.com/a?e=1"
        );
        // 没有 bw 的地址原样返回（连 query 顺序都不动）
        let plain = "https://x.bilivideo.com/a?e=1&deadline=2";
        assert_eq!(strip_bw_param(plain), plain);
        // 解析不了的串原样返回，不 panic
        assert_eq!(strip_bw_param("not a url?bw=1"), "not a url?bw=1");
    }
}
