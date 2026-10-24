//! 区域节点测速：全量后台扫描 + 结果缓存。
//!
//! # 为什么不是"按用户选的地区测"
//!
//! 那样只会在一个**本身可能就很差**的地区里"矮子里拔将军"：用户随手选了
//! 「湖北·移动」，就算该地区整体很慢，也总能测出一个"该地区最快的"节点 ——
//! 而它可能比其他地区最慢的还慢。要的是**全局最优**，不是局部最优。
//!
//! # 做法（2026-10-16 按用户方案定）
//!
//! 1. **全量扫一遍**（当前 496 条），**逐条落盘**：用户不必守着，扫完自然生效；
//! 2. **增量**：未过期的成绩直接跳过（见 [`TTL_MS`]）；重测只针对"最快区域"
//!    （见 [`start_refresh`]），外加用户所在地区（待接入），而不是"用户点了哪个"；
//! 3. **区域聚合**（[`region_ranking`]）：供界面显示"哪个区域最快"；
//! 4. 单条成本 = [`BUDGET_BYTES`] + [`TIMEOUT_MS`] 硬超时，复用
//!    [`cdn_nodes::probe_route`] 的限量 Range 探测（每次只拉几十~几百 KB）。
//!
//! # 中断与恢复
//!
//! 扫描跑在独立线程里，[`stop_scan`] 置位即停；每条测完**立即合并落盘**，
//! 所以任何时刻被打断（关窗 / 崩溃 / 用户取消）都不会丢掉已测出的成绩。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::api::cdn_nodes;
use crate::api::video;
use crate::core::diag::diag;
use crate::core::storage::data_dir;

/// 单节点成绩。**成功与失败共用一张表** —— 失败也要留痕，否则界面上只剩下
/// "这条没数字"，而用户明确问过"为什么没结果"。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeSpeed {
    pub host: String,
    /// 所属地区（来自节点表；表更新后以最新一次扫描写入的为准）。
    pub region: String,
    /// 吞吐 MB/s（口径见 [`cdn_nodes::RouteProbe::mbps`]）；失败时为 0。
    #[serde(default)]
    pub mbps: f64,
    /// 建连延迟 ms（请求发出 → 响应头）；失败时为 0。
    #[serde(default)]
    pub latency_ms: f64,
    /// 测出该成绩的**墙钟毫秒**（过期判定用）。
    pub measured_ms: u64,
    /// 探测是否成功。旧版本文件没有这个字段 → 默认按成功处理（那时只存成功条目）。
    #[serde(default = "yes")]
    pub ok: bool,
    /// 失败原因（成功时为空串）。
    #[serde(default)]
    pub note: String,
}

/// `serde` 默认值：旧文件缺 `ok` 字段时认作成功。
fn yes() -> bool {
    true
}

/// 成绩有效期：7 天。节点质量变化慢，过期后自然回到待测集合。
pub const TTL_MS: u64 = 7 * 24 * 3600 * 1000;

/// 失败记录的有效期：1 小时。
///
/// 它的作用**不是结论，而是"先别重试"**：海外节点 / 已下线节点如果每轮扫描都
/// 重打一遍，3 秒超时 × 上百条会让整轮扫描白等好几分钟。1 小时后自动重试。
pub const FAIL_TTL_MS: u64 = 60 * 60 * 1000;

/// 单条探测预算（字节）。够区分带宽档位（256KB 在 10MB/s 下约 25ms 读完），
/// 又不会让几百条的总流量失控。
const BUDGET_BYTES: u64 = 256 * 1024;
/// 单条硬超时（毫秒）。
const TIMEOUT_MS: u64 = 3_000;
/// 两条之间的小睡：给正常播放让路，也不至于把 CDN 打成压测。
const PACE_MS: u64 = 60;

static CACHE: OnceLock<Mutex<HashMap<String, NodeSpeed>>> = OnceLock::new();
static SCAN_RUNNING: AtomicBool = AtomicBool::new(false);
static SCAN_TOTAL: AtomicUsize = AtomicUsize::new(0);
static SCAN_DONE: AtomicUsize = AtomicUsize::new(0);
static SCAN_AT_MS: AtomicU64 = AtomicU64::new(0);
/// 成绩代际号：每写入一条新成绩 +1。
///
/// 设置页的节点下拉标签是**记忆化**的（几百个 `String`），失效判定必须是 O(1)
/// ——比"逐项比速度值"便宜得多，这也是 `net_adaptive::stats_generation` 的同款做法。
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// 成绩代际号（界面缓存失效判定用）。
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

fn cache() -> &'static Mutex<HashMap<String, NodeSpeed>> {
    CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        if let Ok(bytes) = std::fs::read(path())
            && let Ok(list) = serde_json::from_slice::<Vec<NodeSpeed>>(&bytes)
        {
            for item in list {
                map.insert(item.host.clone(), item);
            }
        }
        Mutex::new(map)
    })
}

fn path() -> PathBuf {
    data_dir().join("node_speed.json")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 落盘（先写 `.tmp` 再 rename：半截文件会毁掉整份缓存）。
fn write_disk() {
    let list: Vec<NodeSpeed> = cache().lock().unwrap().values().cloned().collect();
    let Ok(json) = serde_json::to_vec(&list) else {
        return;
    };
    let target = path();
    let tmp = target.with_extension("json.tmp");
    if std::fs::write(&tmp, &json).is_ok() {
        let _ = std::fs::rename(&tmp, &target);
    }
}

/// 成绩是否仍有效（在 [`TTL_MS`] 内）。
fn is_fresh(s: &NodeSpeed, now: u64) -> bool {
    now.saturating_sub(s.measured_ms) < TTL_MS
}

/// 某 host 的有效成绩（**只可能是成功条目**）。
pub fn speed_of(host: &str) -> Option<NodeSpeed> {
    let now = now_ms();
    cache()
        .lock()
        .unwrap()
        .get(host)
        .filter(|s| s.ok && is_fresh(s, now))
        .cloned()
}

/// 某 host 的**失败原因** `(原因, 时刻)`。
///
/// 界面用它回答"这条为什么没数字"—— 只显示"暂无结果"对用户毫无帮助，
/// 而这正是用户明确提过的疑问。
pub fn failure_of(host: &str) -> Option<(String, u64)> {
    let now = now_ms();
    cache()
        .lock()
        .unwrap()
        .get(host)
        .filter(|s| !s.ok && now.saturating_sub(s.measured_ms) < FAIL_TTL_MS)
        .map(|s| (s.note.clone(), s.measured_ms))
}

/// 有效成绩条数（只算成功）。
pub fn measured_count() -> usize {
    let now = now_ms();
    cache()
        .lock()
        .unwrap()
        .values()
        .filter(|s| s.ok && is_fresh(s, now))
        .count()
}

/// 失败条数（[`FAIL_TTL_MS`] 内）。
pub fn failure_count() -> usize {
    let now = now_ms();
    cache()
        .lock()
        .unwrap()
        .values()
        .filter(|s| !s.ok && now.saturating_sub(s.measured_ms) < FAIL_TTL_MS)
        .count()
}

/// 全部有效成绩，按速度降序。
pub fn all_speeds() -> Vec<NodeSpeed> {
    let now = now_ms();
    let mut list: Vec<NodeSpeed> = cache()
        .lock()
        .unwrap()
        .values()
        .filter(|s| s.ok && is_fresh(s, now))
        .cloned()
        .collect();
    list.sort_by(|a, b| {
        b.mbps
            .partial_cmp(&a.mbps)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    list
}

/// 区域成绩聚合。
#[derive(Debug, Clone)]
pub struct RegionRank {
    pub region: String,
    /// 该区域已测节点里的最快速度（MB/s）。
    pub best_mbps: f64,
    /// 最快节点的 host。
    pub best_host: String,
    /// 已测条数 / 该区域总条数。
    pub measured: usize,
    pub total: usize,
}

/// 按"区域最快速度"降序的区域排名（只含已有成绩的区域）。
pub fn region_ranking() -> Vec<RegionRank> {
    let Some(nodes) = cdn_nodes::nodes() else {
        return Vec::new();
    };
    let speeds = all_speeds();
    let mut best: HashMap<String, NodeSpeed> = HashMap::new();
    let mut measured: HashMap<String, usize> = HashMap::new();
    for s in &speeds {
        *measured.entry(s.region.clone()).or_insert(0) += 1;
        best.entry(s.region.clone())
            .and_modify(|cur| {
                if s.mbps > cur.mbps {
                    *cur = s.clone();
                }
            })
            .or_insert_with(|| s.clone());
    }
    let mut out: Vec<RegionRank> = best
        .into_iter()
        .map(|(region, s)| RegionRank {
            total: nodes.get(&region).map(|v| v.len()).unwrap_or(0),
            measured: measured.get(&region).copied().unwrap_or(0),
            region,
            best_mbps: s.mbps,
            best_host: s.host,
        })
        .collect();
    out.sort_by(|a, b| {
        b.best_mbps
            .partial_cmp(&a.best_mbps)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// 扫描进度 `(已完成, 总数, 是否在跑)`。
pub fn scan_progress() -> (usize, usize, bool) {
    (
        SCAN_DONE.load(Ordering::Relaxed),
        SCAN_TOTAL.load(Ordering::Relaxed),
        SCAN_RUNNING.load(Ordering::Relaxed),
    )
}

/// 上次扫描结束的墙钟毫秒（0 = 从未扫完过）。
pub fn last_scan_ms() -> u64 {
    SCAN_AT_MS.load(Ordering::Relaxed)
}

/// 停止当前扫描（已测出的成绩保留，且已经落盘）。
pub fn stop_scan() {
    SCAN_RUNNING.store(false, Ordering::Relaxed);
}

/// 启动一次扫描。`only = None` → 全量；`Some(hosts)` → 只测这些。
///
/// 已在跑 / 节点表为空 / 拿不到样本直链 → `false`（调用方据此提示）。
pub fn start_scan(only: Option<Vec<String>>) -> bool {
    if SCAN_RUNNING.swap(true, Ordering::SeqCst) {
        return false;
    }
    let hosts = match only {
        Some(list) => list,
        None => cdn_nodes::all_hosts(),
    };
    if hosts.is_empty() {
        SCAN_RUNNING.store(false, Ordering::Relaxed);
        return false;
    }
    SCAN_TOTAL.store(hosts.len(), Ordering::Relaxed);
    SCAN_DONE.store(0, Ordering::Relaxed);
    std::thread::spawn(move || {
        diag(format!("[node-speed] 扫描开始：{} 条", hosts.len()));
        let Ok((sample, _audio)) = video::sample_stream_urls() else {
            diag("[node-speed] 拿不到样本直链，扫描取消");
            SCAN_RUNNING.store(false, Ordering::Relaxed);
            return;
        };
        let now = now_ms();
        let mut fresh_skip = 0usize;
        for host in hosts {
            if !SCAN_RUNNING.load(Ordering::Relaxed) {
                diag("[node-speed] 扫描被中止（已测结果已落盘）");
                break;
            }
            // 增量：未过期的直接跳过（成功按 [`TTL_MS`]、失败按 [`FAIL_TTL_MS`]）
            if cache().lock().unwrap().get(&host).is_some_and(|s| {
                if s.ok {
                    is_fresh(s, now)
                } else {
                    now.saturating_sub(s.measured_ms) < FAIL_TTL_MS
                }
            }) {
                fresh_skip += 1;
                SCAN_DONE.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let region = cdn_nodes::region_of(&host).unwrap_or_default();
            let item = match cdn_nodes::probe_route(&sample, Some(&host), BUDGET_BYTES, TIMEOUT_MS) {
                Ok(p) if p.mbps > 0.0 => NodeSpeed {
                    region,
                    host: host.clone(),
                    mbps: p.mbps,
                    latency_ms: p.connect_ms,
                    measured_ms: now_ms(),
                    ok: true,
                    note: String::new(),
                },
                // 读到了样本但吞吐为 0：也算失败并**留原因**，否则界面只剩"没数字"
                Ok(p) => NodeSpeed {
                    region,
                    host: host.clone(),
                    mbps: 0.0,
                    latency_ms: p.connect_ms,
                    measured_ms: now_ms(),
                    ok: false,
                    note: format!("样本过短（{} 字节）", p.bytes),
                },
                // 失败是常态（节点下线 / 该地区不可达）：**留痕**，但不进可用榜
                Err(e) => NodeSpeed {
                    region,
                    host: host.clone(),
                    mbps: 0.0,
                    latency_ms: 0.0,
                    measured_ms: now_ms(),
                    ok: false,
                    note: e,
                },
            };
            cache().lock().unwrap().insert(host.clone(), item);
            // 代际 +1：设置页的节点标签据此失效重建（见 `generation`）
            GENERATION.fetch_add(1, Ordering::Relaxed);
            // **逐条落盘**：任何时刻被打断都不丢已测结果
            write_disk();
            SCAN_DONE.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(PACE_MS));
        }
        write_disk();
        SCAN_RUNNING.store(false, Ordering::Relaxed);
        SCAN_AT_MS.store(now_ms(), Ordering::Relaxed);
        let (done, total, _) = scan_progress();
        diag(format!(
            "[node-speed] 扫描结束：{done}/{total}（跳过未过期 {fresh_skip} 条）：可用 {} 条，不可用 {} 条",
            measured_count(),
            failure_count()
        ));
    });
    true
}

/// 增量重测：只测**当前最快区域 + 用户本地区域**里的节点。
///
/// 与全量扫描共用同一条链路（`start_scan(Some(..))`），中断与落盘语义一致。
/// 两者都拿不到（还没扫过 + 定位失败）→ 退回全量。
pub fn start_refresh() -> bool {
    let mut targets: Vec<String> = Vec::new();
    if let Some(top) = region_ranking().first() {
        targets.extend(cdn_nodes::hosts_of_region(&top.region));
    }
    if let Some(local) = local_region() {
        targets.extend(cdn_nodes::hosts_of_region(&local));
    }
    targets.sort();
    targets.dedup();
    if targets.is_empty() {
        return start_scan(None);
    }
    start_scan(Some(targets))
}

/// 用户所在地区（按 IP 地理定位），形如「湖北·移动」。
///
/// 数据源 = B 站 `/x/web-interface/zone`（公开接口，返回 `province` / `isp`）。
/// 与节点表的地区命名做**两段对齐**：先精确匹配 `省·ISP`，不中再退到"同省任意
/// 地区" —— 节点表里的 ISP 写法比 B 站杂（同一个省下有「移动」「方正宽带」等），
/// 精确匹配失败是常态而不是异常。
///
/// ⚠️ **绝不阻塞调用方**（2026-10-16 修）：它被设置页的**渲染路径**调用，而首次
/// 调用要发一次 HTTP（最长 5s）—— 同步做会把 UI 线程钉住 5 秒。改为"首次调用踢
/// 一条后台线程去查，查到之前返回 `None`"，后续渲染自然读到值。
pub fn local_region() -> Option<String> {
    static SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    static KICKED: AtomicBool = AtomicBool::new(false);
    let slot = SLOT.get_or_init(|| Mutex::new(None));
    if !KICKED.swap(true, Ordering::Relaxed) {
        std::thread::Builder::new()
            .name("cdn-local-region".to_string())
            .spawn(move || {
                let found = fetch_local_region();
                *slot.lock().unwrap() = found;
            })
            .ok();
    }
    slot.lock().unwrap().clone()
}

/// 真正去查一次用户地区（**只在后台线程调用**，会阻塞到请求结束）。
fn fetch_local_region() -> Option<String> {
    let client = http_client()?;
            let resp = client
                .get("https://api.bilibili.com/x/web-interface/zone")
                .header("Referer", crate::api::http::BILI_REFERER)
                .header("User-Agent", crate::api::http::BILI_UA)
                .send()
                .ok()?;
            let json: serde_json::Value = resp.json().ok()?;
            let province = json["data"]["province"].as_str()?.trim();
            let isp = json["data"]["isp"].as_str().unwrap_or("").trim();
            if province.is_empty() {
                return None;
            }
            let nodes = cdn_nodes::nodes()?;
            let regions = cdn_nodes::sorted_regions(&nodes);
            let wanted = format!("{province}·{isp}");
            if let Some(hit) = regions.iter().find(|r| r.as_str() == wanted) {
                diag(format!("[node-speed] 用户地区 = {hit}（精确命中）"));
                return Some(hit.clone());
            }
            let prefix = format!("{province}·");
            let hit = regions.into_iter().find(|r| r.starts_with(&prefix));
            if let Some(h) = &hit {
                diag(format!(
                    "[node-speed] 用户地区 = {h}（同省近似；B 站报的是 {wanted}）"
                ));
            }
    hit
}

/// 定位/扫描共用的短超时阻塞客户端。
fn http_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .ok()
        })
        .as_ref()
}
