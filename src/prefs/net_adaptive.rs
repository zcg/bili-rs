//! **网络自适应选路**：自感应（测吞吐+延迟）→ 自评分 → 自选路 → 自展示，
//! 并为全链路提供一个**统一的供给事实**口径（[`supply_estimate_bps`]）。
//!
//! 为什么放在 `prefs/`：它拥有一份持久化设置（**选路模式**：自适应 / 手动），
//! 与 `prefs/feed_mode.rs` 同型；测量与排名是这份设置的服务层。选路名本身
//! （`default` / `ali` / `node:<host>` / `custom`）的真源仍在 `api/cdn.rs`，
//! 本模块只负责"哪一条更好"以及"当前该用哪一条"。
//!
//! ## 1. 用户视角的契约
//!
//! * **自适应是默认**（新用户开箱即用）：软件自己挑当前最快、延迟最低的线路，
//!   用户不需要认识 `upos-sz-mirror08c` 这类代号。
//! * 自适应**不参与手动测速/排序**——它是模式开关，不是节点。
//! * 手动指定时**绝不自动切换**（用户的明确选择优先）。
//! * 面板/设置页展示的每个数字都来自真实测量，绝不回显配置。
//!
//! ## 2. 测量口径（吞吐 + 延迟）
//!
//! 对候选线路各维护两个**滚动估计**（EMA，`α=0.35`）：
//!
//! | 量 | 口径 | 单位 |
//! |---|---|---|
//! | 吞吐 | 首个数据字节 → 读完预算字节（**不含握手**） | MB/s |
//! | 延迟 | 请求发出 → 首个数据字节（含握手），同时单独记"建连段" | ms |
//! | 建连段 | 请求发出 → 响应头到达（DNS + TCP + TLS + 请求往返 + 服务器首响应） | ms |
//!
//! * **吞吐分母不含握手**（与 `cdn_nodes::measure_first_byte` 同口径）：把 TCP/TLS
//!   握手算进分母，会把"建连慢但带宽足"的节点排到很后面（历史 `measure_speed`
//!   的失真就是这么来的）。
//! * **延迟用"建连 + 首字节"两段计时**，而不是整段下载耗时：整段耗时是"吞吐"
//!   的另一种写法（下载量÷时间），它把"服务器慢慢吐字节"与"链路 RTT 高"混在
//!   一起。这里分开两段：建连段反映路径长度（RTT 数量），首字节剩余段反映
//!   服务器侧排队。探测走**冷连接**（专用 client 关掉连接池复用），所以建连段
//!   是真实的握手成本——这正是"换 host 要付的代价"（换源=新连接，用户能看见
//!   的卡顿就来自它）。
//! * **省流量**：每次探测只拉 `budget` 字节（播放前/空闲 64~96 KiB），
//!   `Range` 请求，读完即断；**数据在流时（播放中）一次主动探测都不发**
//!   （见 §6：那时既不该切换、也不该抢带宽），只做**被动观测**（读内核已经
//!   测出来的填窗吞吐，不产生任何流量）。
//! * **绝不阻塞 UI 线程**：全部探测在后台线程 `net-adaptive` 上跑（历史
//!   `playback::probe_speeds` 由 `open_streams` 在 UI 线程同步调用，是反面教材：
//!   点播放后卡住数秒）。唯一的例外是**开播前的种子探测**（§7，用户选 A）——
//!   它有硬上限 [`SEED_TOTAL_MAX_MS`]，且只在"开播/预热"这条本来就要等网络的
//!   路径上发生，不会落到设置页渲染这类高频路径上（后者改走纯读的
//!   [`top_rows`] / [`current_route_line`]）。
//!
//! ### ⚠️ 为什么**不用**播放中的 `est_bps` 当吞吐样本（内核背压坑）
//!
//! 内核改成顺序长读 + 环形窗口后，窗口填满时读线程**停止从 socket 读**（背压
//! 本体，见 `playback::mod.rs` 的 `video_read_ahead_bytes` 与
//! `policy::is_read_ahead_saturated`）。`SourceDiagSnapshot::est_bps` 的差分基准
//! 是"线路上真实到达的字节"，于是窗口满时它**收敛到 demux 的消费速率 ≈ 当前
//! 档位需求**，而不是链路能力——同一个 100Mbps 链路，播 360P 时它可能只有
//! 0.3 MB/s。拿它当"这条线路有多快"会得出严重低估的结论（这正是另一个代理
//! 在 `policy::LinkThroughput` 里处理的同一个坑）。
//!
//! 本模块的吞吐样本**只来自自己的主动探测**：独立连接 + 独立 socket，不受
//! 播放流的背压影响。若要复用内核信号，必须用**只在窗口未满时采样**的那个量
//! （`SourceDiagSnapshot::fill_throughput_bps`，内核侧已按此口径写入，"0.0 =
//! 尚未测得"），见 [`supply_snapshot`]：那里只用它做交叉核对/保守取小，
//! **绝不用 `est_bps`**。
//!
//! ## 3. 统一供给事实（全链路唯一口径）
//!
//! [`supply_estimate_bps`] / [`latency_ms`] / [`supply_snapshot`] 是本模块对外
//! 的**供给事实接口**：
//!
//! * 单位一律 **bits/s**（与 `policy` 侧一致；`est_bps` 是字节/秒，换算 ×8 是
//!   调用方的事——本模块内部只用 MB/s 展示，出口一律 bps）。
//! * **`None` = 未知，不是充裕**。任何调用方拿到 `None` 都必须回退保守行为
//!   （不升档 / 不换源 / 显示"未知"），**绝不能当成"链路很大"**。
//! * 新鲜度：主动探测样本超过 [`SUPPLY_FRESH_MS`] 视为过期（返回 `None`）；
//!   内核填窗信号只在有活动源时才算数（且它自带"窗口满期间不更新"的口径，
//!   可能停在旧值上，见 [`SupplySnapshot::kernel_fill_bps`] 的说明）。
//! * 给出了两个来源时取**较小者**（保守）：高估的后果是"升档后饿死"（用户
//!   看见反复升降档），低估的后果只是"少升一档"，代价不对称。
//!
//! ### 与 `policy::LinkThroughput` 的分工（**不要各自再维护一个 EMA**）
//!
//! | | 本模块 `LinkStats` | `policy::LinkThroughput` |
//! |---|---|---|
//! | 采样对象 | **线路**（候选 host，独立探测连接） | **当前打开的那条源**（内核实际在拉的流） |
//! | 采样时机 | 后台定时轮换，播放中 60s / 空闲 5min | 宿主 500ms tick，且只在"窗口未满"时采 |
//! | 输入 | 自己的 Range 探测 | `Snapshot::supply_bps`（窗口未满时是实测到达速率） |
//! | 寿命 | 跨播放会话（换视频不清零） | 绑源身份指纹，换源/换 host 立刻作废重学 |
//! | 用途 | **选路**（挑哪条线路）+ 展示 | **升档判据**（这条链路能不能带更高档） |
//! | 缺失时 | `None`（未知） | `None`（回落实测供给，宁可不升档） |
//!
//! 两者**不能合并**：`LinkThroughput` 只在播放中存在、且必须跟着源身份重学
//! （否则换 host 后拿旧链路的历史值判升档）；本模块必须在**没有播放**时也有
//! 数据（否则第一次开播只能瞎选）。但两者**必须互相知情**：
//!
//! 1. 单位、`None` 语义、新鲜度口径由本模块统一规定（上表 + 接口文档）；
//! 2. 本模块用内核的 `fill_throughput_bps`（与 `LinkThroughput` 同源、
//!    同为"窗口未满才更新"的口径，见 `SupplySnapshot`）做交叉核对，
//!    两者对**同一条线路**的估计相差 ≥ [`DIVERGENCE_RATIO`] 倍时写一条
//!    `[net] 口径分歧` 诊断（限频），让"两个数打架"在日志里可见而不是
//!    悄悄各说各话。
//!
//! ## 4. 评分函数（`score = f(吞吐, 延迟)`，见 [`score_of`]）
//!
//! ```text
//! t_norm = clamp( ln(吞吐(MB/s) / 0.25) / ln(16 / 0.25), 0, 1)   // 对数刻度，每翻倍 +1/6
//! l_norm = clamp((400 - 延迟(ms)) / (400 - 20), 0, 1)            // 20ms 满分，400ms 零分
//! base   = 0.65 * t_norm + 0.35 * l_norm
//! score  = base / (1 + 失败权重)                                  // 失败 +1；每次成功 ×0.5
//! 不可用（无成功样本 / 非有限值 / 吞吐 ≤ 0）→ 0.0
//! ```
//!
//! 权重与归一化的理由（都要在面板上能讲清楚）：
//!
//! * **吞吐 0.65 > 延迟 0.35**：吞吐不足是"卡顿"的唯一充分原因（1080P60 需求
//!   约 8Mbps，4K 约 16Mbps），它必须占主导；延迟决定"起播/seek/抖动恢复要等
//!   多久"，是次要但不可忽略的因素——TCP 慢启动的吞吐爬升速率 ∝ 1/RTT，
//!   高延迟在小分段请求上会实实在在拖低**有效**吞吐。
//! * **吞吐用对数刻度**（`0.25 → 0`、`16 MB/s → 1`，每翻一倍 +0.17）：视频码率
//!   是"够用即无差别"的，线性刻度会把 16→32MB/s 的差距放大到与 0.5→1MB/s 同
//!   量级，与用户感知不符。**直接后果是：当两条线路的吞吐都已充足时，名次由
//!   延迟决定**——这是刻意的：都够快时，用户能感知到的差异只剩延迟。
//! * **不做"除以本次最大值"的归一**：绝对口径让"0.95 分"在任何时候都表示
//!   "真的快"（跨会话可比，用户能记住"这条线路是 0.9 档"），而且不会因为
//!   出现一条更快的线路就把其它线路的分数整体压低（那会造成排名抖动，
//!   与"防抖"目标直接冲突）。
//! * **20ms 满分 / 400ms 零分**：20ms 是同城/同省边缘节点的正常 RTT，400ms 是
//!   跨省绕行或境外节点的量级——到这个延迟，用户已经能感到起播与 seek 的停顿。
//! * **失败惩罚**：探测失败（404/403/连接失败）是"这条线路现在不能用"的硬
//!   证据，比任何分数都强；权重每次成功减半，让"很久以前失败过、现在正常"
//!   的线路自然恢复（不清零惩罚会让一条线路被永久钉死）。
//!
//! ## 5. 自动选路的触发与防抖/滞回（见 [`evaluate_switch`]）
//!
//! **播放中能不切就不切**（用户决策）：播放中的体验好坏用户是能感觉到的，所以
//! * 普通劣化（当前线路比别的差、但还能播）→ **不切**：只更新排名，
//!   **下次开播时生效**（`pinned` 的变化只在 Idle/Holding 阶段被采纳）；
//! * **例外（必须保留）**：当前线路**彻底不可用**（停滞/判死/连接失败）时的
//!   **自愈换源**。那不属于"优化性切换"，而是"故障恢复"，由既有机制负责：
//!   内核 `policy::decide` → `request_host_switch`（Erika K1~K4 零缓存丢失切
//!   候选）+ 宿主 `window/player.rs` 的 Error 自愈链。本模块**不碰这两条路径**，
//!   只决定"候选顺序"（见下面的协调说明）——砍掉它等于砍掉弱网下唯一的救生索。
//!
//! 滞回规则（用于"什么时候允许把排名第 1 换成别的线路"）：
//!
//! * 评估每 [`EVAL_INTERVAL_MS`]（30s）一次；**连续 [`CONFIRM_ROUNDS`]（2）次
//!   都是同一个挑战者胜出**才切换 —— 一次抖动绝不切换。
//! * 挑战者必须同时过两道门槛：**相对**（≥ 当前线路 ×1.15）与**绝对**
//!   （分差 ≥ 0.05）。相对门槛防"两条都很好时的无意义折腾"（0.90 → 0.92 不切），
//!   绝对门槛防"两条都很差时的比例放大"（0.02 → 0.03 是 +50% 但毫无意义）。
//!   顺带得到一个好性质：分数封顶 1.0 时，**当前线路 ≥ 0.87 就几乎不可能被
//!   换掉**（需要 1.15× 才够）。
//! * 切换后 [`SWITCH_COOLDOWN_MS`]（120s）冷却。
//! * **当前线路的样本过期（>[`STATS_FRESH_MS`]）时不切换**：拿"3 分钟前的旧
//!   成绩"把一条正在用的线路换掉，是把"没测到"当成了"测出来很差"。
//! * 手动模式**永不切换**（`evaluate_switch` 里判模式，不是靠调用方自觉）。
//! * **开播边界例外**：开播前的那次种子探测（见 §7）拿到新排名后**直接采纳
//!   第 1 名**，不等 15% 领先——那一刻没有"正在用的线路"需要保护，滞回是给
//!   "播放中不折腾"用的，不该拖慢"下一次开播就用最新的"。
//!
//! ### 与既有"换 host 自愈"的协调
//!
//! 内核自愈（`policy::decide` → `request_host_switch`）与宿主的不适重拉
//! （`window/player.rs` 的 Error 自愈链）**都在换"候选里的下一个 host"**，
//! 而候选顺序正是本模块给出的（`build_cdn_candidates(base, cdn::current_names())`）。
//! 因此协调方式是**不做第二套换源通道**：
//!
//! 1. 本模块**不直接换源**，只改"谁排第一"（+ 其余候选的顺序）；
//!    真正生效的时机是下一次 `open_streams`（开播/切档/自愈重开自然边界），
//!    与既有机制同路，不会出现"两套逻辑同时换 host"。
//! 2. 既有机制留下的失败证据（`api::video::host_error_score`，会话级 host
//!    失败分）被**计入选路**：本模块在评分上压低失败过的线路（见 [`score_of`]
//!    的失败惩罚），于是内核刚换掉的 host 不会立刻被本模块又推回第一位。
//! 3. 顺序本身也把"官方直链"（`default`）钉在候选链末尾（见 [`ranked_names`]），
//!    内核自愈永远有一条非镜像的退路。
//!
//! ## 6. 探测时机与打扰控制（**触发式，不是固定节奏**）
//!
//! 用户决策：**不要按固定节奏探测**（那会有很多浪费），只在"该重测的时候"与
//! "不打扰的时刻"测。因此探测必须是三者的交集：**有理由** × **时机允许** ×
//! **冷却已过**。
//!
//! | 触发事件 | 判定依据（全部被动读内核诊断槽） | 时机要求 | 冷却/上限 | 用户能否察觉 |
//! |---|---|---|---|---|
//! | **系统网络变化**（最高优先级） | [`network_fingerprint`]（连接配置文件 + SSID + 连通级别）变化 ⇒ 旧排名作废 | 任意阶段（含播放中） | ≥[`PROBE_COOLDOWN_MS`] 60s 合并；只测 2 条 ×48KB | 播放中最多 ~96KB 突发，理论上有一次极短竞争 |
//! | **体验差**（停滞且缓冲被吃空） | 字节 ≥[`BAD_EXPERIENCE_STALL_SEC`] 6s 无增长 **且** demux 缓冲窗 < 预读窗口 1/4（区分"暂停/预读满"与"真断粮"） | **只打标记**；到"数据不在流"（暂停/缓冲满/空闲）或开播前才执行 | 标记 10 分钟内只打一次；执行 ≥60s/次 | 执行时链路本来就空闲 ⇒ 无 |
//! | **排名过期** | 样本年龄 >[`STALE_REPROBE_AFTER_MS`] 180s | 仅 Idle / Holding（**数据在流时不测**） | Idle ≥180s；Holding（暂停/缓冲充足）≥300s | 无（≤64KB/次，且此时链路空闲） |
//! | **开播前**（种子探测，见 §7） | 数据缺失或年龄 >[`SEED_STALE_MS`] 90s | 详情就绪 / 开播前（宿主调 [`kick_seed_probe`]，**后台线程**） | ≥[`SEED_COOLDOWN_MS`] 60s；总耗时 ≤[`SEED_TOTAL_MAX_MS`] 4s | 无（UI 零等待；赶得上就用新排名开播，赶不上供下一次开播） |
//!
//! **禁止探测的时机**（③ 明确要求）：用户正在拖进度条 / 正在切画质 / 缓冲告急。
//! 前两者本模块**看不到**（那是宿主 UI 状态），因此用更保守的等价规则兜住：
//! **只要数据还在流（[`Phase::Streaming`]）就一律不做主动探测**——拖拽与切画质
//! 都发生在播放中，缓冲告急时更不可能去抢带宽。
//!
//! ## 7. 开播前探测（**后台线程，UI 绝不等待**）
//!
//! 进播放页/开播前对**前几条候选**并行做微量化探测（延迟 + 短时吞吐），拿到
//! 评分后**直接采纳第 1 名**（开播边界例外，见 §5）：
//!
//! * **异步**：[`kick_seed_probe`] 只 `spawn` 一条 `net-seed-probe` 线程就返回，
//!   调用者（详情就绪的宿主回调）零等待；成绩写回统计表后**排名随即生效**——
//!   赶在 open 提交之前跑完就用新排名开播，没赶上就供下一次开播（切档 /
//!   自愈重开 / 下一个视频）使用。
//! * **并行**（每候选一条线程，`std::thread::scope`）、**微量化**
//!   （[`SEED_BUDGET_BYTES`] 96KB/条）、**限速**（最多 [`SEED_ROUTES`] 4 条）；
//! * **总耗时上限 [`SEED_TOTAL_MAX_MS`] 4s**（含样本直链获取）：超时就用当前
//!   排名，绝不无限等——探测永远不能把"能播"变成"播不了"；
//! * **回退开关**：`SEED_PROBE_FIRST = false` 即不做这次开播前探测，只靠后台
//!   轮换测量（下一次开播生效）；其余逻辑（触发式重测、不切即用）完全不变。
//!
//! ⚠️ **历史上这一步是同步的**：`ranked_names_now` 在调用者线程上直接跑
//! `seed_probe`（最长 4s），而那条路径正是 UI 线程上的
//! `open_streams` → `cdn::current_names`——于是"每次进播放页先冻住界面一两秒"。
//! 现在探测与 UI 线程彻底解耦：UI 只 `spawn`，一秒都不等。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::api::cdn::{self, Mode};
use crate::api::cdn_nodes;
use crate::api::cdn::AUTO_NAME;
use crate::core::diag::diag;
use crate::playback::diag_trusted;
use crate::playback::policy::last_supply_decision;
use crate::playback::video_read_ahead_bytes;
use erika::source::source_diag_snapshot_slot;
use std::cmp;
use std::sync::MutexGuard;
use std::thread::Builder;
use std::thread::scope;
use std::thread::sleep;
use std::time::Instant;
use tokio::runtime::Handle;

// ===================== 参数（每个都有理由，见模块头对应的说明） =====================

/// 吞吐参考下限：0.25 MB/s（2Mbps ≈ 最低可用档的下限）→ 吞吐项 0 分。
pub const T_REF_MIN_MBPS: f64 = 0.25;
/// 吞吐参考上限：16 MB/s（128Mbps）→ 吞吐项满分（比 4K 需求高一个数量级）。
pub const T_REF_MAX_MBPS: f64 = 16.0;
/// 延迟满分参考：20ms（同城边缘节点的正常 RTT）。
pub const L_IDEAL_MS: f64 = 20.0;
/// 延迟零分参考：400ms（跨省绕行/境外的量级）。
pub const L_BAD_MS: f64 = 400.0;
/// 吞吐权重（主因：吞吐不够必卡）。
pub const W_THROUGHPUT: f64 = 0.65;
/// 延迟权重（次因：起播/seek/恢复的等待，且拖低有效吞吐）。
pub const W_LATENCY: f64 = 0.35;

/// 滚动估计的 EMA 系数：时间常数 ≈ 2~3 个样本。
///
/// 为什么是 0.35：太小（0.1）则线路劣化后要十几分钟才反映出来（用户已经卡了
/// 十分钟还没换）；太大（1.0 = 只取最近一次）则每次探测的抖动都会改写排名
/// ——单次探测受 TCP 慢启动、瞬时拥塞影响很大，排名会跳来跳去。
pub const EMA_ALPHA: f64 = 0.35;

/// 相对门槛：挑战者分数必须 ≥ 当前线路 ×(1+本值)。
///
/// **取值 0.10 的理由（2026-10-16 按用户要求从 0.15 下调）**：评分封顶 1.0，而
/// 实测常见的高分线路就在 0.7 量级；门槛越高，"明明有更快的线路却一直不换"越
/// 常见——面板上会长期显示"保持当前线路"。用户原话："保持竞争，大家都有机会"。
/// 0.10 让"确实快一截"的线路更容易上位（0.80 → 0.88 即可挑战），同时仍挡住
/// "两条都很好时的无意义折腾"（0.90 → 0.92 依然不切）。
/// 防抖主力始终是 [`CONFIRM_ROUNDS`]（连续 2 轮）+ [`SWITCH_COOLDOWN_MS`]
/// （120s 冷却），本值只决定"快多少才算快"。
pub const SWITCH_MARGIN_REL: f64 = 0.10;
/// 绝对门槛：分差还必须 ≥ 本值。
pub const SWITCH_MARGIN_ABS: f64 = 0.05;
/// 连续多少次评估都满足门槛才算数（防抖本体）。
pub const CONFIRM_ROUNDS: u32 = 2;
/// 切换后的冷却（ms）。
pub const SWITCH_COOLDOWN_MS: u64 = 120_000;
/// 样本新鲜度：超过它就视为"未知"，不参与切换比较。
pub const STATS_FRESH_MS: u64 = 180_000;
/// 供给事实的样本新鲜度（比 STATS_FRESH_MS 更严：供给要"现在还能用"）。
pub const SUPPLY_FRESH_MS: u64 = 120_000;
/// 与内核填窗信号的"口径分歧"告警倍数。
pub const DIVERGENCE_RATIO: f64 = 3.0;

/// 后台线程的 tick。
const TICK_MS: u64 = 5_000;
/// 切换评估间隔（比探测间隔短：评估本身零网络成本，纯算术）。
const EVAL_INTERVAL_MS: u64 = 30_000;
/// **两次主动探测之间的最小间隔**（任何理由都要先过它；唯一能跳过的是开播前的
/// 种子探测——那是"必须新鲜"的时刻，见模块头 §7）。
const PROBE_COOLDOWN_MS: u64 = 60_000;
/// 空闲（无活动源）时最多等这么久就复测一轮（空闲没有播放带宽可抢）。
const IDLE_SWEEP_MS: u64 = 180_000;
/// 不推进（暂停 / 缓冲充足 / 停滞）时最多等这么久复测一轮。
///
/// 取 5 分钟而不是更短：这个阶段最常见的成因是**缓冲充足**（播放一切正常，
/// 只是内核把预读窗口填满了、暂时不从 socket 读），此时复测只为"下次开播"
/// 备一份新鲜排名，没必要频繁打扰。
const HOLD_SWEEP_MS: u64 = 300_000;
/// 空闲每轮探测条数（其中 [`TARGETS_CATALOG`] 条轮换"全表测绘"）。
const TARGETS_IDLE: usize = 4;
/// 不推进每轮探测条数（微量化：不推进≠没人用网——可能是缓冲充足、随时恢复播放）。
const TARGETS_HOLD: usize = 2;
/// "全表测绘"条数：把内置镜像线路一个个测过来，让设置页的手动列表有真实数值。
const TARGETS_CATALOG: usize = 2;
/// 空闲每条线路的字节预算。
const BUDGET_IDLE_BYTES: u64 = 64 * 1024;
/// 不推进时每条线路的字节预算（更小：随时可能恢复播放）。
const BUDGET_HOLD_BYTES: u64 = 48 * 1024;
/// 单次探测的 HTTP 超时（种子探测传更小的 [`SEED_PROBE_TIMEOUT_MS`]）。
const PROBE_TIMEOUT_MS: u64 = 6_000;
/// 判定"数据还在流"的回看窗口：这段时间内有字节增长就算 [`Phase::Streaming`]。
const STREAMING_GROWTH_WINDOW_SEC: f64 = 5.0;
/// 多久没有字节增长就认为"不推进"（暂停 / 缓冲充足 / 停滞）→ 允许微量化复测。
const HOLD_IDLE_SEC: f64 = 10.0;
/// 体验差判定：视频侧连续多久没有字节增长即打"需要重测"标记。
const BAD_EXPERIENCE_STALL_SEC: f64 = 6.0;
/// "需要重测"标记的冷却（长时间卡顿时不要反复打标记）。
const BAD_EXPERIENCE_MARK_COOLDOWN_MS: u64 = 600_000;
/// 排名过期阈值（样本超过它就认为该复测；与 STATS_FRESH_MS 同源）。
const STALE_REPROBE_AFTER_MS: u64 = STATS_FRESH_MS;
/// 网络指纹的检查间隔（配置文件/SSID 查询是本地调用，不必每 5s 一次）。
const NET_FINGERPRINT_INTERVAL_MS: u64 = 15_000;

/// **开播前探测的开关**（探测本身永远是异步的，见 [`kick_seed_probe`]）。
///
/// `true` = 开播前对前几条候选并行微量化探测一次，拿到评分后直接采纳第 1 名
/// （开播边界例外，见模块头 §5）；`false` = 不做这次探测，只靠后台轮换测量
/// （下一次开播生效）。
///
/// ⚠️ 这个开关**不再**决定"是否阻塞开播"：旧实现 `true` = 在调用者线程上同步
/// 等探测跑完（上限 [`SEED_TOTAL_MAX_MS`]），而那条路径正是 UI 线程——
/// 这就是"点播放后界面整块空白"的元凶。现在无论取值如何，探测都只在
/// `net-seed-probe` 线程上跑。
pub const SEED_PROBE_FIRST: bool = true;
/// 种子探测的总耗时上限（ms，含样本直链获取）：超时就用当前排名直接开播。
const SEED_TOTAL_MAX_MS: u64 = 4_000;
/// 单次种子探测的 HTTP 超时（并行执行，所以总时长 ≈ 本值）。
const SEED_PROBE_TIMEOUT_MS: u64 = 2_000;
/// 种子探测并行几条线路。
const SEED_ROUTES: usize = 4;
/// 种子探测每条线路的字节预算。
const SEED_BUDGET_BYTES: u64 = 96 * 1024;
/// 种子探测最小间隔（宿主在"详情就绪 / 开播前"都会调 [`kick_seed_probe`]，
/// 这条冷却 + 那把 `INFLIGHT` 闸保证 60s 内只真测一次）。
const SEED_COOLDOWN_MS: u64 = 60_000;
/// 数据多久算"开播前够旧、值得再测一次"（新鲜数据不再重复探测）。
const SEED_STALE_MS: u64 = 90_000;
/// 候选池上限（参与自动排名的线路数）。
const POOL_MAX: usize = 6;
/// 样本直链的复用期（超时或 403 时立即重取）。
const SAMPLE_TTL_MS: u64 = 600_000;

/// **物理上限**（MB/s）：100 Gbps ≈ 12 500 MB/s。
///
/// 超过它一律视为**坏样本**（拒绝入库、不参与评分、不参与排名、面板也不显示）。
/// 为什么必须有这条：真机上曾出现面板显示 `664540.6 MB/s`（≈664 TB/s，物理上
/// 不可能）——根因是**单位混用**（内核 `fill_throughput_bps` 是 **bytes/s**，
/// 曾被当成 MB/s 写进 [`LinkStats::mbps`]，误差正好 1 048 576×）。单位错了还能
/// 一眼看出来，靠的就是"物理上限"这道闸；没有它，那个值会一路绕过评分、
/// 排名、选路，把一条线路刷成第 1 名（污染是真实的，见 `usable()`）。
pub const PHYSICAL_MAX_MBPS: f64 = 12_500.0;
/// 物理下限（MB/s）：低于它视为噪声（0.0001 MB/s ≈ 0.8 kbps，比任何可用流都低）。
pub const PHYSICAL_MIN_MBPS: f64 = 0.000_1;

/// 采样值是否落在物理合理区间（**纯函数**，可单测）。
///
/// 注意这是"样本有效性"判据，不是"好坏"判据：真实慢链路（0.05 MB/s）依然有效，
/// 只是分数低；而 **0 / 负数 / NaN / 超过 100Gbps** 一律无效——它们是坏样本。
pub fn physically_plausible(mbps: f64) -> bool {
    mbps.is_finite() && mbps > 0.0 && mbps <= PHYSICAL_MAX_MBPS && mbps >= PHYSICAL_MIN_MBPS
}

// ===================== 播放阶段（决定"能不能探测"） =====================

/// 播放阶段：**"数据还在流"时一切主动探测都停**（用户决策 ②/③）。
///
/// 为什么不叫"暂停/播放"：宿主拿不到播放位置（那是播放窗口的状态，本模块不在
/// 那条调用链上），能被动读到的只有内核源快照。于是判据只能是"线路上还有没有
/// 字节在到达"——它恰好覆盖了要保护的场景：拖进度条、切画质、缓冲告急都发生在
/// 数据在流（或立刻要继续流）的时候。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// 没有活动源（没开播 / 已停播）→ 可以自由探测（含全表测绘）。
    Idle,
    /// 数据还在流（播放中、缓冲填充中、拖拽后重拉中）→ **不主动探测、不切换**。
    Streaming,
    /// 有源但不推进（暂停 / 缓冲充足而背压 / 停滞）→ 允许微量化复测。
    Holding,
}

/// 阶段判定（**纯函数**，可单测）。
///
/// * 没有活动源 → [`Phase::Idle`]；
/// * `growth_age_sec` ≤ [`STREAMING_GROWTH_WINDOW_SEC`]（刚有字节到达）→ [`Phase::Streaming`]；
/// * 静默超过 [`HOLD_IDLE_SEC`] → [`Phase::Holding`]（暂停 / 缓冲充足 / 停滞）；
/// * 中间的灰区（静默 5~10s）→ 保守按 [`Phase::Streaming`]（宁可少测一次）。
pub fn classify_phase(active: bool, growth_age_sec: f64) -> Phase {
    if !active {
        return Phase::Idle;
    }
    if !growth_age_sec.is_finite() || growth_age_sec <= STREAMING_GROWTH_WINDOW_SEC {
        return Phase::Streaming;
    }
    if growth_age_sec >= HOLD_IDLE_SEC {
        return Phase::Holding;
    }
    Phase::Streaming
}

// ===================== 基础类型 =====================

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 单条线路的滚动测量（**真实测量值**，不是配置回显）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkStats {
    /// 吞吐 EMA（MB/s；分母 = 首字节→读完，不含握手）。
    pub mbps: f64,
    /// 首字节 EMA（ms；含建连）。
    pub ttfb_ms: f64,
    /// 建连段 EMA（ms；DNS+TCP+TLS+请求往返+服务器首响应）。
    pub connect_ms: f64,
    /// 成功样本数。
    pub samples: u32,
    /// 其中**被动**样本数（播放中从内核填窗吞吐读数得来，不额外发请求）。
    pub passive_samples: u32,
    /// 失败权重：每次失败 +1，每次成功 ×0.5（见模块头"失败惩罚"）。
    pub fails_decay: f64,
    /// 最近一次成功样本的时间（Unix ms；0 = 从未）。
    pub last_ok_ms: u64,
    /// 最近一次失败的时间（Unix ms；0 = 从未）。
    pub last_fail_ms: u64,
    /// 最近一次探测实际使用的 host（展示用；`default` 走官方直链时为直链自己的 host）。
    pub host: String,
}

impl LinkStats {
    /// 是否有可用的成功样本。
    ///
    /// **物理区间检查在这里**（不只是抽样入库时查一遍）：一个越界的
    /// `mbps`（0 / NaN / 664540 MB/s 那种）一律算"不可用" → 分数 0 → 不进候选链、
    /// 不参与排名。这样即使将来某条写入路径忘了校验，坏样本也**不可能**把一条
    /// 线路刷成第 1 名（真机事故见 [`PHYSICAL_MAX_MBPS`] 的注释）。
    pub fn usable(&self) -> bool {
        self.samples > 0 && physically_plausible(self.mbps)
    }

    /// 样本是否新鲜（相对 `now_ms`）。
    pub fn fresh(&self, now_ms: u64) -> bool {
        self.usable() && now_ms.saturating_sub(self.last_ok_ms) <= STATS_FRESH_MS
    }

    /// 记一次成功样本（EMA 更新）。
    fn observe_ok(&mut self, mbps: f64, ttfb_ms: f64, connect_ms: f64, host: &str, now_ms: u64) {
        // 坏样本一律**丢弃**（不是截断成一个巨大的数）：NaN/∞/非正/越界都要拦在
        // 这里，否则会污染 EMA（NaN 会把整条线路永久变成 NaN）、或者把一条线路
        // 刷成天文数字的第 1 名。
        if !physically_plausible(mbps) {
            diag(format!(
                "[net] 丢弃坏样本（吞吐 {mbps} MB/s 不在物理区间 {}~{}）：host={host}",
                PHYSICAL_MIN_MBPS, PHYSICAL_MAX_MBPS
            ));
            return;
        }
        if !ttfb_ms.is_finite() || !connect_ms.is_finite() || ttfb_ms <= 0.0 {
            return;
        }
        let a = EMA_ALPHA;
        if self.samples == 0 {
            self.mbps = mbps;
            self.ttfb_ms = ttfb_ms;
            self.connect_ms = connect_ms;
        } else {
            self.mbps += (mbps - self.mbps) * a;
            self.ttfb_ms += (ttfb_ms - self.ttfb_ms) * a;
            self.connect_ms += (connect_ms - self.connect_ms) * a;
        }
        self.samples = self.samples.saturating_add(1);
        self.last_ok_ms = now_ms;
        self.fails_decay *= 0.5;
        if !self.host.is_empty() && self.host != host {
            // host 变了（用户手动改了同名的自定义节点）：旧成绩不再代表这条线路
            self.host = host.to_string();
        } else if self.host.is_empty() {
            self.host = host.to_string();
        }
    }

    /// 记一次**被动**样本：只有吞吐、没有新的延迟/建连数据。
    ///
    /// 来源是内核 `fill_throughput_bps`（**只在窗口未满时采样**，所以它不会被
    /// 背压钳成消费速率——这正是我们不能用 `est_bps` 的原因，见模块头 §2）。
    /// 调用方还负责"只在值发生变化时"调用它（值不变说明内核这段时间没在填窗，
    /// 读数可能是旧的；这条廉价的新鲜度判据在 [`step`] 里）。
    ///
    /// ⚠️ **单位是 bytes/s，不是 MB/s**（参数名把单位写死就是为了不再搞错）：
    /// 内核侧 `inst = self.bytes / elapsed.as_secs_f64()`（`erika::source` 的
    /// `FillMeter::publish`）——**字节/秒**。真机上曾把它当 MB/s 直接写进
    /// [`LinkStats::mbps`]，误差 1 048 576×，面板因此显示出 `664540.6 MB/s`
    /// （≈664 TB/s）这种物理上不可能的数，而且那个值会胜出排名、污染选路。
    ///
    /// 延迟与建连**原样保留**：这条通路量不到它们，编一个数比留旧值更糟。
    fn observe_passive_bytes_per_sec(&mut self, bytes_per_sec: f64, now_ms: u64) {
        // 单位换算只在这一处（bytes/s → MB/s，1024² 而非 1000²，与全模块一致）
        let mbps = bytes_per_sec / 1_048_576.0;
        if !physically_plausible(mbps) {
            return;
        }
        if self.samples == 0 {
            // 没有任何主动样本时不做"只有吞吐"的估计：延迟未知会让评分虚高
            // （`score_of` 对 ttfb=0 的处理见那里），不如等一次真探测。
            return;
        }
        let a = EMA_ALPHA;
        self.mbps += (mbps - self.mbps) * a;
        // 换算后越界（EMA 输出）也拦一次：坏值绝不落进估计
        if !physically_plausible(self.mbps) {
            self.mbps = mbps;
        }
        self.samples = self.samples.saturating_add(1);
        self.passive_samples = self.passive_samples.saturating_add(1);
        self.last_ok_ms = now_ms;
        self.fails_decay *= 0.5;
    }

    /// 记一次失败（连接失败 / 403 / 空响应体）。
    fn observe_fail(&mut self, now_ms: u64) {
        self.fails_decay += 1.0;
        self.last_fail_ms = now_ms;
    }

    fn seed_host(&mut self, host: &str) {
        if self.host.is_empty() {
            self.host = host.to_string();
        }
    }
}

/// 一条线路的排序结果（用于展示与切换决策）。
#[derive(Debug, Clone, PartialEq)]
pub struct RankedRow {
    /// 选路名（`default` / `ali` / `node:<host>` / `custom`）。
    pub name: String,
    /// 实际 host（展示用；解析不到时为空）。
    pub host: String,
    /// 吞吐（MB/s）。
    pub mbps: f64,
    /// 首字节延迟（ms）。
    pub ttfb_ms: f64,
    /// 建连段（ms）。
    pub connect_ms: f64,
    /// 评分（0..1）。
    pub score: f64,
    /// 样本数。
    pub samples: u32,
    /// 样本是否已过期。
    pub stale: bool,
}

/// 展示用短标签：`12.3 MB/s · 延迟 28ms · 评分 0.92`。
pub fn describe_row(r: &RankedRow) -> String {
    if !r.samples_usable() {
        return format!("{} · 尚未测速", r.host_or_name());
    }
    format!(
        "{} · {} · 延迟 {} · 评分 {:.2}{}",
        r.host_or_name(),
        fmt_mbps(r.mbps),
        fmt_ms(r.ttfb_ms),
        r.score,
        if r.stale { "（数据已过期）" } else { "" }
    )
}

impl RankedRow {
    fn samples_usable(&self) -> bool {
        self.samples > 0 && self.mbps.is_finite() && self.mbps > 0.0
    }

    fn host_or_name(&self) -> &str {
        if self.host.is_empty() { &self.name } else { &self.host }
    }
}

/// 速率展示：<1 MB/s 用 KB/s（整数），≥1 MB/s 用 MB/s（1 位小数），
/// ≥1000 MB/s 用 GB/s（2 位小数）。
///
/// **越界值不显示数字**：> [`PHYSICAL_MAX_MBPS`] 一律返回"异常值"——面板上任何
/// 速度值都必须落在物理合理区间（用户真机上看到过 `664540.6 MB/s`，那是坏样本，
/// 正确的做法是显示"异常值"并由 `usable()` 把它挡在排名之外，而不是把天文数字
/// 印在面板上）。
pub fn fmt_mbps(mbps: f64) -> String {
    if !mbps.is_finite() || mbps <= 0.0 {
        return "未知".to_string();
    }
    if mbps > PHYSICAL_MAX_MBPS {
        return "异常值".to_string();
    }
    if mbps >= 1000.0 {
        format!("{:.2} GB/s", mbps / 1024.0)
    } else if mbps < 1.0 {
        format!("{:.0} KB/s", mbps * 1024.0)
    } else {
        format!("{mbps:.1} MB/s")
    }
}

/// 延迟展示：<1s 用 ms（整数），否则 s（2 位小数）。
pub fn fmt_ms(ms: f64) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        return "未知".to_string();
    }
    if ms < 1000.0 {
        format!("{ms:.0}ms")
    } else {
        format!("{:.2}s", ms / 1000.0)
    }
}

/// 评分口径的人话（面板与设置页共用同一份文案，避免两处描述漂移）。
pub fn score_formula_text() -> String {
    format!(
        "0.65×吞吐（对数刻度：{} 得 0 分、{} 满分，每翻一倍 +{:.2}）+0.35×延迟（{} 满分、{} 零分）；连续 {} 次领先 {:.0}% 才切换",
        fmt_mbps(T_REF_MIN_MBPS),
        fmt_mbps(T_REF_MAX_MBPS),
        1.0 / (T_REF_MAX_MBPS / T_REF_MIN_MBPS).log2(),
        fmt_ms(L_IDEAL_MS),
        fmt_ms(L_BAD_MS),
        CONFIRM_ROUNDS,
        SWITCH_MARGIN_REL * 100.0
    )
}

/// 探测时机的人话（设置页/面板共用；逐条对应模块头 §6 的表）。
pub fn probe_policy_text() -> String {
    format!(
        "播放中不主动探测（不抢带宽，也不中途换线路）；暂停/空闲时复测前几条；网络环境变化时立刻重测；\
         开播前最多 {}s 并行预探测（超时就用现有排名开播）。每次只拉 {}~{}KB，读完即断。",
        SEED_TOTAL_MAX_MS / 1000,
        BUDGET_HOLD_BYTES / 1024,
        BUDGET_IDLE_BYTES / 1024
    )
}

// ===================== 评分（纯函数） =====================

fn clamp01(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    v.clamp(0.0, 1.0)
}

/// 吞吐归一（**对数刻度**，见模块头"评分函数"）。
///
/// `t_norm = ln(吞吐 / 0.25) / ln(16 / 0.25)`，夹在 0..1：0.25 MB/s 得 0 分、
/// 16 MB/s 得满分，**每翻一倍固定 +1/6 分**（因为 log2(16/0.25) = 6）。
///
/// 为什么是"对数"而不是"除以最大值"或"线性"：
/// * 视频码率需求是"够用即无差别"的——0.5 → 1 MB/s 是天壤之别（480P 都卡 vs
///   流畅），而 16 → 32 MB/s 用户完全感知不到。线性刻度会把后者的差距放大到与
///   前者同量级（与体验不符），对数刻度让"每翻一倍涨同样的分"，与感知一致；
/// * 不做"除以本次最大值"归一：那样的分数跨会话不可比（第一名永远是 1.0），
///   而且一条更快的线路出现会让其它线路的分数整体被压低 → 排名抖动，与"防抖"
///   目标直接冲突。
pub fn normalize_throughput(mbps: f64) -> f64 {
    if !mbps.is_finite() || mbps <= 0.0 {
        return 0.0;
    }
    let ratio = mbps / T_REF_MIN_MBPS;
    if ratio <= 1.0 {
        return 0.0;
    }
    let span = (T_REF_MAX_MBPS / T_REF_MIN_MBPS).ln();
    if span <= 0.0 {
        return 0.0;
    }
    clamp01(ratio.ln() / span)
}

/// 延迟归一：`L_IDEAL_MS` 满分、`L_BAD_MS` 零分，中间线性。
pub fn normalize_latency(ttfb_ms: f64) -> f64 {
    clamp01((L_BAD_MS - ttfb_ms) / (L_BAD_MS - L_IDEAL_MS))
}

/// 评分函数（纯函数，可单测）：`0.65×吞吐 + 0.35×延迟`，再按失败权重打折。
///
/// 不可用线路（无成功样本、吞吐非正/非有限）一律 **0.0**——最低分，排在所有
/// 可用线路之后。极端值（NaN / ±inf / 天文数字 / 负数）不会 panic，也不会
/// 产生 NaN 分数。
pub fn score_of(s: &LinkStats) -> f64 {
    if !s.usable() || !s.ttfb_ms.is_finite() {
        return 0.0;
    }
    let base = W_THROUGHPUT * normalize_throughput(s.mbps) + W_LATENCY * normalize_latency(s.ttfb_ms);
    let penalty = if s.fails_decay.is_finite() && s.fails_decay > 0.0 {
        1.0 / (1.0 + s.fails_decay)
    } else {
        1.0
    };
    let out = base * penalty;
    if out.is_finite() { out.clamp(0.0, 1.0) } else { 0.0 }
}

/// f64 的全序比较（NaN 视为最小）；避免 `partial_cmp` 返回 `None` 时
/// 排序结果不确定（那会让同一份数据两次排序得到不同顺序）。
fn cmp_f64(a: f64, b: f64) -> cmp::Ordering {
    match a.partial_cmp(&b) {
        Some(o) => o,
        None => {
            let a_nan = a.is_nan();
            let b_nan = b.is_nan();
            match (a_nan, b_nan) {
                (true, true) => cmp::Ordering::Equal,
                (true, false) => cmp::Ordering::Less,
                (false, true) => cmp::Ordering::Greater,
                (false, false) => cmp::Ordering::Equal,
            }
        }
    }
}

/// 把测量表排成名次（纯函数）：分数降序 → 吞吐降序 → 名字升序（确定性）。
/// 这条统计记录是否是**垃圾线路**（PCDN / MCDN / 第三方 edge 域 / 裸 IP）。
///
/// 判据来自 [`crate::api::video::is_junk_media_host`]（与播放候选链同一套口径）。
/// 先看记录里实际观测到的 host，没有再看名字里的 `node:<host>`。
fn is_junk_line(name: &str, s: &LinkStats) -> bool {
    if !s.host.is_empty() {
        return crate::api::video::is_junk_media_host(&s.host);
    }
    match cdn::node_host_of(name) {
        Some(h) => crate::api::video::is_junk_media_host(h),
        None => false,
    }
}

pub fn rank_all(stats: &HashMap<String, LinkStats>, now_ms: u64) -> Vec<RankedRow> {
    let mut rows: Vec<RankedRow> = stats
        .iter()
        // ⚠️ **垃圾线路在这里被最终拦下**（2026-10-18，第三次补漏）。
        //
        // 统计表是**持久化**的：旧版本写进去的 PCDN/edge 线路，升级后照样被
        // 加载回来 —— 只在"入口"过滤挡不住存量数据（实测：修完入口后诊断面板
        // 仍显示 `grv231b.edge.mountaintoys.cn` 是当前线路）。`rank_all` 是排名、
        // 选路与诊断面板的**唯一读侧收口**，在这里滤掉才算真的干净。
        .filter(|(name, s)| !is_junk_line(name, s))
        .map(|(name, s)| RankedRow {
            name: name.clone(),
            host: s.host.clone(),
            mbps: if s.mbps.is_finite() { s.mbps } else { 0.0 },
            ttfb_ms: if s.ttfb_ms.is_finite() { s.ttfb_ms } else { 0.0 },
            connect_ms: if s.connect_ms.is_finite() { s.connect_ms } else { 0.0 },
            score: score_of(s),
            samples: s.samples,
            stale: !s.fresh(now_ms),
        })
        .collect();
    rows.sort_by(|a, b| {
        cmp_f64(b.score, a.score)
            .then_with(|| cmp_f64(b.mbps, a.mbps))
            .then_with(|| a.name.cmp(&b.name))
    });
    rows
}

/// 候选名单（纯函数）：**当前选中的线路排第一**，其后按评分降序，
/// 并保证官方直链（`default`）一定在名单里（内核自愈的最后一跳）。
///
/// 为什么把 `default` 钉进来：候选链是内核"无缝换 host"的弹药，镜像域名可能
/// 整片区域挂掉，官方直链是唯一不依赖第三方镜像的退路。代价只是 3 个候选位里
/// 最多占 1 个。没有任何可用测量时**整份退回 `["default"]`**——"没数据"绝不
/// 等于"随便挑一条"。
pub fn ranked_names(pinned: Option<&str>, ranked: &[RankedRow], max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut out: Vec<String> = Vec::with_capacity(max);
    let push = |n: &str, out: &mut Vec<String>| {
        if out.len() < max && !out.iter().any(|x| x == n) {
            out.push(n.to_string());
        }
    };
    if let Some(p) = pinned
        && ranked
            .iter()
            .any(|r| r.name == p && r.samples > 0 && r.score > 0.0)
    {
        // 只在**这条线路确实有可用数据**时才让它领跑：坏样本（越界值 / 全是失败）
        // 绝不能因为"曾经被选中"就继续占着候选链第 1 位（那会把流量交给一条我们
        // 已经知道有问题的 host）。
        push(p, &mut out);
    }
    for r in ranked {
        // 没测过的（samples == 0）**和**"有样本但不可用"的（评分 0：越界值、
        // 样本全是失败）都不进候选链：宁可少一个候选，也不让内核把流量交给一条
        // 我们已经知道有问题的 host。
        if r.samples == 0 || r.score <= 0.0 {
            continue;
        }
        push(&r.name, &mut out);
    }
    if out.is_empty() {
        out.push("default".to_string());
        return out;
    }
    if !out.iter().any(|n| n == "default") {
        if out.len() >= max {
            // 末位让给官方直链（自愈的保底退路优先于"第 3 条镜像"）
            out.pop();
        }
        out.push("default".to_string());
    }
    out
}

// ===================== 防抖 / 滞回（纯逻辑 + 可变状态） =====================

/// 滞回状态（谁在挑战、连了几次、上次切换什么时候）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SwitchState {
    /// 当前挑战者（连续胜出的那条）。
    pub challenger: Option<String>,
    /// 连续胜出次数。
    pub streak: u32,
    /// 上次真正切换的时间（0 = 从未）。
    pub last_switch_ms: u64,
}

impl SwitchState {
    /// 当前滞回状态的人话说明（面板"切换判断"行 / 设置页说明共用）。
    pub fn note(&self, now_ms: u64, pinned: &str) -> String {
        if now_ms.saturating_sub(self.last_switch_ms) < SWITCH_COOLDOWN_MS && self.last_switch_ms != 0
        {
            let left = (SWITCH_COOLDOWN_MS - now_ms.saturating_sub(self.last_switch_ms)) / 1000;
            return format!("冷却中（{left}s 内不再切换）");
        }
        match self.challenger.as_deref() {
            Some(c) if c != pinned => format!(
                "挑战者 {c} 已领先 {}/{} 次（还需 {:.0}% 与 0.05 分差）",
                self.streak,
                CONFIRM_ROUNDS,
                SWITCH_MARGIN_REL * 100.0
            ),
            _ => format!(
                "保持当前线路（换线需连续 {CONFIRM_ROUNDS} 次领先 {:.0}%）",
                SWITCH_MARGIN_REL * 100.0
            ),
        }
    }

    /// 手动模式/无数据时的说明。
    pub fn note_manual() -> String {
        "手动指定：不自动切换".to_string()
    }
}

/// 一次切换决策（纯函数，除了 `state` 自身的推进）。
///
/// 返回 `Some(name)` = 应当把自适应选中的线路换成 `name`；`None` = 保持。
/// 规则（每条都有对应单测）：
///
/// 1. 手动模式 → 永不切换（连挑战者计数都不该累积）；
/// 2. **[`Phase::Streaming`]（数据还在流）→ 永不切换**（用户决策 ②："能不切就
///    不切"）：普通劣化只更新排名，**下次开播生效**。注意这里**不**影响故障
///    恢复——当前线路彻底不可用时的换源由内核/宿主的自愈链负责，与本函数无关
///    （见模块头 §5 的边界说明）。计数仍然推进，于是"暂停/空闲时"能立刻生效；
/// 3. 没有当前线路（首次）→ 直接采用第 1 名（没有"当前"可比较，不该等两轮）；
/// 4. 第 1 名就是当前线路 → 清挑战者；
/// 5. 当前线路样本过期/不可用 → 不切换（不知道它现在怎么样，就不动）；
/// 6. 第 1 名必须过**相对 + 绝对**两道门槛；
/// 7. 同一个挑战者连续 [`CONFIRM_ROUNDS`] 次胜出才算数；换了挑战者 → 重新计数；
/// 8. 冷却期内不切换，但**继续计数**（条件持续成立时冷却一过就切）。
pub fn evaluate_switch(
    mode: Mode,
    phase: Phase,
    state: &mut SwitchState,
    now_ms: u64,
    pinned: Option<&str>,
    ranked: &[RankedRow],
) -> Option<String> {
    if mode != Mode::Auto {
        state.challenger = None;
        state.streak = 0;
        return None;
    }
    let best = ranked.first()?;
    if best.samples == 0 || best.score <= 0.0 {
        // 第 1 名也没有可用数据（或分数为 0 = 不可用）→ 不动
        return None;
    }
    let Some(cur_name) = pinned else {
        // 首次选定：不需要 15% 领先（那时还没有"当前线路"可比）
        return Some(best.name.clone());
    };
    if best.name == cur_name {
        state.challenger = None;
        state.streak = 0;
        return None;
    }
    let cur = ranked.iter().find(|r| r.name == cur_name);
    let Some(cur) = cur else {
        // 当前线路掉出了统计表（数据被清）：不拿"未知"当"更差"
        return None;
    };
    if cur.stale {
        // 当前线路样本过期：拿"3 分钟前的旧成绩"把它换掉，等于把"没测到"
        // 当成了"测出来很差"（见模块头防抖一节）
        return None;
    }
    let rel_ok = best.score >= cur.score * (1.0 + SWITCH_MARGIN_REL);
    let abs_ok = best.score - cur.score >= SWITCH_MARGIN_ABS;
    if !(rel_ok && abs_ok) {
        state.challenger = None;
        state.streak = 0;
        return None;
    }
    if state.challenger.as_deref() == Some(best.name.as_str()) {
        state.streak = state.streak.saturating_add(1);
    } else {
        state.challenger = Some(best.name.clone());
        state.streak = 1;
    }
    if state.streak < CONFIRM_ROUNDS {
        return None;
    }
    // ② 播放中能不切就不切：条件成立也只记着，等不推进/空闲/下次开播再落。
    if phase == Phase::Streaming {
        return None;
    }
    if state.last_switch_ms != 0 && now_ms.saturating_sub(state.last_switch_ms) < SWITCH_COOLDOWN_MS
    {
        return None;
    }
    Some(best.name.clone())
}

// ===================== 统一供给事实（全链路唯一口径） =====================

/// 内核填窗期实测吞吐（bits/s）。`None` = 未知。
///
/// 口径来自 `SourceDiagSnapshot::fill_throughput_bps`：内核对**窗口未满**的
/// 时间片采样，所以不会被背压钳成消费速率；`0.0` = 尚未测得 → 这里映射成
/// `None`（**未知，不是 0 bps，也不是无限**）。多播放窗口并存时内核诊断槽
/// 归属不明（进程级 2 槽），此时返回 `None`（口径见 `playback::diag_trusted`）。
fn kernel_fill_bps() -> Option<f64> {
    if !diag_trusted() {
        return None;
    }
    let v = source_diag_snapshot_slot(0).fill_throughput_bps;
    let a = source_diag_snapshot_slot(1).fill_throughput_bps;
    let alive = |x: f64| x.is_finite() && x > 0.0;
    if alive(v) {
        return Some(v * 8.0);
    }
    if alive(a) {
        return Some(a * 8.0);
    }
    None
}

/// 全链路共用的供给事实快照（见模块头"统一供给事实"）。
///
/// **`None` 一律表示"未知"，调用方必须回退保守行为**（不升档 / 不换源 /
/// UI 显示"未知"），绝不能把未知当充裕。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SupplySnapshot {
    /// 本模块的估计所指的线路名（内核正在拉的那条；反查不到为 None）。
    pub route: Option<String>,
    /// **这条估计是针对谁的**：主动探测时实际用的那个 host
    /// （`LinkStats::host`，可能与"内核当前活跃 host"**不同**）。
    ///
    /// ⚠️ 判据侧拿这份估计去压当前链路之前，**必须**先与 [`Self::active_host`]
    /// 比对（见 [`supply_for_host`] 与 `playback::policy::supply_sources` 的注释：
    /// 跨线路取小 = 用一个不相干的测量否定当下真实能力）。
    pub host: Option<String>,
    /// 内核**当前实际在用**的 host（诊断槽给的）。与 [`Self::host`] 不同即说明
    /// "这份估计不是针对当下这条线路的"。
    pub active_host: Option<String>,
    /// 本模块主动探测得到的该线路吞吐（bits/s）。
    pub probe_bps: Option<f64>,
    /// 内核填窗期实测吞吐（bits/s）。**只在有活动源时才有值**，且窗口满期间
    /// 会停在旧值上（内核不更新）——所以它只用于交叉核对与保守取小。
    pub kernel_fill_bps: Option<f64>,
    /// 首字节延迟（ms）。
    pub latency_ms: Option<f64>,
    /// 建连段（ms）。
    pub connect_ms: Option<f64>,
    /// 主动探测样本的新鲜度（ms；`u64::MAX` = 无样本）。
    pub probe_age_ms: u64,
    /// 是否有可用供给事实（false ⇒ 所有下游必须回退保守行为）。
    pub known: bool,
}

/// host 是否算"同一条线路"（**纯函数**，可单测）：大小写不敏感、去空白；
/// **任一为空即不同**（空 = 未知，未知不能当"相同"——那正是跨线路取小的入口）。
///
/// 判据侧的用法（`playback::policy::supply_sources`）：比对
/// [`SupplySnapshot::active_host`]（内核当下在用的 host）与
/// [`SupplySnapshot::host`]（这条估计针对的 host），**只有相同才允许取小**。
pub fn host_matches(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    !a.is_empty() && !b.is_empty() && a.eq_ignore_ascii_case(b)
}

impl SupplySnapshot {
    /// 保守供给估计（bps）：两个来源都有时取**较小者**（见模块头理由）。
    ///
    /// ⚠️ 这是**选路/展示**用的线路能力估计（可以跨线路比较，用于"下次开播选谁"）；
    /// **不要**拿它去压"当下正在播的那条链路"的实测值——那必须先确认 host 一致
    /// （见 [`supply_for_host`]，以及 `playback::policy::supply_sources` 的注释）。
    pub fn estimate_bps(&self) -> Option<f64> {
        match (self.probe_bps, self.kernel_fill_bps) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }
}

/// MB/s → bits/s（供给事实的唯一单位换算点；`est_bps` 是字节/秒，×8 之后
/// 再乘 1024² 才是 bps，见模块头"统一供给事实"）。
fn mbps_to_bps(mbps: f64) -> f64 {
    mbps * 8.0 * 1_048_576.0
}

/// 供给事实：[`supply_estimate_bps`] 的完整版（含来源与新鲜度）。
pub fn supply_snapshot() -> SupplySnapshot {
    let now = now_ms();
    let probe = stream_probe();
    // 内核当前活跃 host（诊断槽给的）——**它与下面 `host` 可能不同**：那说明
    // 这份估计不是针对当下这条线路的，判据侧必须据此拒绝使用。
    let active_host = (!probe.active_host.is_empty()).then(|| probe.active_host.clone());
    // 估计所指的线路：内核给了 host 才能反查（反查不到就是"这条不是我们管的线路"）
    let route = active_host.as_deref().and_then(route_of_host);
    let stats = route.as_deref().and_then(route_stats);
    let fresh = stats
        .as_ref()
        .filter(|s| s.usable() && now.saturating_sub(s.last_ok_ms) <= SUPPLY_FRESH_MS);
    let probe_age = stats
        .as_ref()
        .filter(|s| s.usable())
        .map(|s| now.saturating_sub(s.last_ok_ms))
        .unwrap_or(u64::MAX);
    let snap = SupplySnapshot {
        route,
        // **估计针对的 host 取自探测样本本身**（`LinkStats::host`，探测时实际用的
        // 那个），不是内核的活跃 host：只有前者才回答"这条估计是针对谁的"。
        host: fresh.as_ref().map(|s| s.host.clone()).filter(|h| !h.is_empty()),
        active_host,
        probe_bps: fresh.as_ref().map(|s| mbps_to_bps(s.mbps)),
        kernel_fill_bps: kernel_fill_bps(),
        latency_ms: fresh.as_ref().map(|s| s.ttfb_ms),
        connect_ms: fresh.as_ref().map(|s| s.connect_ms),
        probe_age_ms: probe_age,
        known: false,
    };
    SupplySnapshot {
        known: snap.estimate_bps().is_some(),
        ..snap
    }
}

/// **全链路供给口径**：当前活跃线路的链路能力估计（bits/s）。
///
/// `None` = **未知**（没有新鲜样本 / 没有活动源 / 多窗口导致诊断不可信）。
/// 下游拿到 `None` 必须回退保守行为，**绝不能当成"充裕"**。
pub fn supply_estimate_bps() -> Option<f64> {
    supply_snapshot().estimate_bps()
}

/// 当前活跃线路的首字节延迟（ms）。`None` = 未知。
pub fn latency_ms() -> Option<f64> {
    supply_snapshot().latency_ms
}

/// 诊断浮窗"供给口径（统一）"一行的文本。
///
/// 这一行是给用户/排查看的**同一份事实**：下游（缓冲预算 / 画质升降档）读的就是
/// [`supply_estimate_bps`] 与 [`latency_ms`] 这两个入口；`policy` 侧实际采用了
/// 哪个值也一并列出（读 `policy::last_supply_decision()`——那份留证的唯一
/// 消费者）。`未知` 也原样显示成"未知"——它**不等于充裕**。
pub fn supply_line() -> String {
    let snap = supply_snapshot();
    let bps = |v: Option<f64>| {
        v.map(|b| format!("{:.1} Mbps", b / 1_000_000.0))
            .unwrap_or_else(|| "未知".to_string())
    };
    let policy_txt = match last_supply_decision() {
        Some(d) => {
            // **不许把"不需要下载"显示成"没有了"**：整片已缓冲完时判据采用的
            // 供给必然是 0（后边没有要下的字节了），直接显示 `0.0 Mbps` 会让
            // 这一栏读起来像断网——事实正相反。
            let adopted = if d.whole_file_cached {
                "已完整缓冲（本片已下完，无需再下载）".to_string()
            } else {
                bps(Some(d.chosen))
            };
            format!(
                "{}（三源：实测 {} · 记忆 {} · 自适应 {}{} · {}）",
                adopted,
                bps(d.sources.measured),
                bps(d.sources.memory),
                bps(d.sources.adaptive),
                // **host 校验的可见化**：确认"跨线路压制"没有发生（真机事故的验收点）
                if d.adaptive_gated {
                    format!(
                        "（针对 {}，与当前 {} 不同源，已忽略）",
                        if d.adaptive_host.is_empty() { "未知 host" } else { &d.adaptive_host },
                        if d.active_host.is_empty() { "未知 host" } else { &d.active_host },
                    )
                } else {
                    String::new()
                },
                if d.saturated { "窗口已满" } else { "窗口未满" }
            )
        }
        None => "尚未判定".to_string(),
    };
    format!(
        "估计 {} · 探测 {} · 内核填窗 {} · 延迟 {}｜升降档采用 {}（未知一律回退保守：不升档、不换源）",
        bps(supply_estimate_bps()),
        bps(snap.probe_bps),
        bps(snap.kernel_fill_bps),
        latency_ms().map(fmt_ms).unwrap_or_else(|| "未知".to_string()),
        policy_txt,
    )
}

/// 取某条线路的原始测量（设置页排序/展示用；`None` = 没测过）。
pub fn route_stats(name: &str) -> Option<LinkStats> {
    lock().stats.get(name).cloned()
}

/// 测量表的**代际号**：每次有线路的测量被写入 / 清空就 +1。
///
/// 用途是给"按测量结果派生的渲染缓存"一个 O(1) 的失效判据：设置页要把 362 个
/// 节点的实测值拼进下拉标签，旧实现每次渲染都重算（≈2000 次分配 + 362 次全局
/// 锁），而表本身只在后台探测线程拿到新样本时才变——代际号没变就说明派生结果
/// 一定还有效，**比逐个 String 比值便宜几个数量级**。
///
/// 语义边界：这是**单调计数器**，不回绕到 0 之前不会溢出（`u64`，每秒至多
/// 一次探测 × 数十条线路）。它只判"变没变"，不参与任何播放决策。
static STATS_GEN: AtomicU64 = AtomicU64::new(0);

/// 当前测量表代际（见 [`STATS_GEN`]）。
pub fn stats_generation() -> u64 {
    STATS_GEN.load(Ordering::Relaxed)
}

/// 记一次"测量表变了"。**所有写 `stats` 的路径都必须过这里**，否则派生缓存
/// 会读到过期的值。当前写入口只有两处（`seed_host` 与探测结果落库）。
fn bump_stats_gen() {
    STATS_GEN.fetch_add(1, Ordering::Relaxed);
}

/// 设置页**排序**用的可比分数（`None` = 一点数据都没有，排最后）。
///
/// 优先级：
/// 1. 引擎实测（吞吐 + 延迟，后台持续复测）→ [`score_of`]；
/// 2. 没有引擎数据时退回"手动测速的吞吐"折算分：**只有吞吐口径、延迟未知**，
///    因此**降半档**——不同口径不能直接比，让"真正按吞吐+延迟评过分"的线路
///    稳定排在它前面，比硬拼成一个数诚实。
pub fn display_score(name: &str, manual_mbs: f64) -> Option<f64> {
    if let Some(s) = route_stats(name)
        && s.usable()
    {
        return Some(score_of(&s));
    }
    (manual_mbs.is_finite() && manual_mbs > 0.0).then(|| normalize_throughput(manual_mbs) * 0.5)
}

/// 单行"当前线路"文本（设置页诊断区用）：**实测值**，测不出就说明原因。
pub fn current_route_line() -> String {
    let now = now_ms();
    let (pinned, ranked) = {
        let e = lock();
        (e.pinned.clone(), rank_all(&e.stats, now))
    };
    let live: Vec<RankedRow> = ranked.into_iter().filter(|r| r.samples > 0).collect();
    let name = pinned.or_else(|| live.first().map(|r| r.name.clone()));
    match name {
        Some(n) => match live.iter().find(|r| r.name == n) {
            Some(r) => format!("{}（{}）", describe_row(r), why_text(&live, &n)),
            None => format!("{n}（尚无测量细节）"),
        },
        None => "尚未测出（后台测量中；在此之前走 B 站官方直链）".to_string(),
    }
}

// ===================== 播放侧观测（只读，不写任何东西） =====================

/// 从内核诊断槽读到的一拍播放实况（**只读**，不参与任何写路径）。
#[derive(Debug, Clone, Default)]
struct StreamProbe {
    /// 是否有活动源。
    active: bool,
    /// 活跃 host（内核给的，反查选路名用）。
    active_host: String,
    /// 视频槽累计已收字节（差分出"数据还在不在流"）。
    video_bytes: u64,
    /// 音频槽累计已收字节（视频槽为空时兜底判断）。
    audio_bytes: u64,
    /// 内核**填窗期实测吞吐**（字节/秒；`0.0` = 尚未测得）。
    ///
    /// 这是唯一可以在播放中安全采信的内核吞吐信号：内核只在**窗口未满**的
    /// 时间片采样（见 `SourceDiagSnapshot::fill_throughput_bps`），不会被背压
    /// 钳成消费速率——与 `est_bps` 的区别正在这里（模块头 §2）。
    fill_bps: f64,
    /// demux 缓冲窗字节（`demux_cache_end - cache_start`）。
    ///
    /// 用法只有一个：区分"停下是因为**缓冲满了**（窗口大，一切正常）还是
    /// "停下是因为**断粮了**"（窗口被吃空，用户正在看转圈）。前者不该报
    /// "体验差"（那只是个暂停/预读满），后者要打"需要重测"标记。
    window_bytes: u64,
}

/// 读一拍内核诊断槽。多播放窗口并存时槽位归属不明（进程级 2 槽）→ 当作"无源"
/// （口径见 `playback::diag_trusted`）。
fn stream_probe() -> StreamProbe {
    if !diag_trusted() {
        return StreamProbe::default();
    }
    let v = source_diag_snapshot_slot(0);
    let a = source_diag_snapshot_slot(1);
    let active = v.content_length.is_some()
        || v.cache_end > 0
        || v.prefetch_in_flight > 0
        || v.est_bps > 0.0
        || a.content_length.is_some()
        || a.cache_end > 0
        || a.prefetch_in_flight > 0;
    let host = if !v.active_host.is_empty() {
        v.active_host.clone()
    } else {
        a.active_host.clone()
    };
    let fill = if v.fill_throughput_bps > 0.0 {
        v.fill_throughput_bps
    } else {
        a.fill_throughput_bps
    };
    StreamProbe {
        active,
        active_host: host,
        video_bytes: v.downloaded_bytes,
        audio_bytes: a.downloaded_bytes,
        fill_bps: if fill.is_finite() && fill > 0.0 { fill } else { 0.0 },
        window_bytes: v
            .demux_cache_end
            .saturating_sub(v.cache_start)
            .max(a.demux_cache_end.saturating_sub(a.cache_start)),
    }
}

/// host → 选路名。内核只给 host，选路名要靠它反查（内置枚举按 host 匹配，
/// 区域节点按 `node:<host>` 形态重建）。反查不到返回 `None`——"这条不是我们
/// 配置的线路"（例如官方 PCDN/边缘节点），不编造一个名字。
fn route_of_host(host: &str) -> Option<String> {
    if host.is_empty() {
        return None;
    }
    for c in cdn::CDN_LIST {
        if !c.host.is_empty() && c.host.eq_ignore_ascii_case(host) {
            return Some(c.name.to_string());
        }
    }
    let custom = cdn::custom_host();
    if custom.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(host)) {
        return Some(cdn::CUSTOM_NAME.to_string());
    }
    if cdn_nodes::is_valid_node_host(host) {
        return Some(cdn::node_name(host));
    }
    None
}

// ===================== 引擎状态与后台 worker =====================

struct Engine {
    stats: HashMap<String, LinkStats>,
    /// 自适应当前选中的线路（滞回决定；None = 尚未选定）。
    pinned: Option<String>,
    sw: SwitchState,
    /// 参与自动排名的候选池。
    pool: Vec<String>,
    /// 候选池轮换游标。
    pool_cursor: usize,
    /// 全表（内置镜像）测绘轮换游标（空闲时填充手动列表的实测值）。
    catalog_cursor: usize,
    /// 上次探测时间。
    last_probe_ms: u64,
    /// 上次切换评估时间。
    last_eval_ms: u64,
    /// 上一轮的第 1 名（面板展示/稳定性）。
    last_leader: Option<String>,
    /// 样本直链缓存。
    sample: Option<cdn_nodes::SampleStreams>,
    /// 最近一次"口径分歧"告警时间（限频）。
    divergence_ms: u64,
    /// 最近一次样本获取失败的时间（限频重试）。
    sample_fail_ms: u64,
    /// 最近一次诊断文本（面板"切换判断"行的来源）。
    note: String,
    // ---- 播放阶段与触发（模块头 §6）----
    /// 上一拍读到的累计字节（差分出"数据还在不在流"）。
    last_bytes: u64,
    /// 最近一次"字节有增长"的时间（0 = 还没观察过）。
    last_growth_ms: u64,
    /// 上一拍采信的填窗吞吐（**只在值变化时**才当新样本——见 [`step`]）。
    last_fill_bps: f64,
    /// "体验差"标记：等到下一个允许的时刻再测（播放中不测）。
    reprobe_wanted: bool,
    /// 上一次打"体验差"标记的时间（限频）。
    bad_mark_ms: u64,
    /// 上一次网络指纹（变化 = 网络环境切换，最高优先级触发）。
    net_fp: Option<String>,
    /// 上一次检查网络指纹的时间。
    net_check_ms: u64,
    /// 上一次开播前种子探测的时间。
    last_seed_ms: u64,
    /// 开播前种子探测**正在飞**（[`kick_seed_probe`] 起的后台线程尚未收工）。
    ///
    /// 用途只有一个：让后台 worker 的常规轮换测量让路——两者测的是同一件事
    /// （"哪条线路更好"），同时跑只是双份流量、双份抢带宽。
    seed_inflight: bool,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            stats: HashMap::new(),
            pinned: None,
            sw: SwitchState::default(),
            pool: Vec::new(),
            pool_cursor: 0,
            catalog_cursor: 0,
            last_probe_ms: 0,
            last_eval_ms: 0,
            last_leader: None,
            sample: None,
            divergence_ms: 0,
            sample_fail_ms: 0,
            note: String::new(),
            last_bytes: 0,
            last_growth_ms: 0,
            last_fill_bps: 0.0,
            reprobe_wanted: false,
            bad_mark_ms: 0,
            net_fp: None,
            net_check_ms: 0,
            last_seed_ms: 0,
            seed_inflight: false,
        }
    }
}

static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();

fn lock() -> MutexGuard<'static, Engine> {
    ENGINE
        .get_or_init(|| Mutex::new(Engine::default()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// 确保后台测量线程在跑（幂等）。
///
/// **单测里绝不拉起它**：它会走网络（拉样本直链 + 探测），而单测只验证纯逻辑。
/// 这条守卫也让 `cargo test --bin bili-rs` 在"本机配置恰好是自适应"时不会
/// 意外探测真实网络。
pub fn ensure_worker() {
    if cfg!(test) {
        return;
    }
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = Builder::new()
        .name("net-adaptive".to_string())
        .spawn(|| {
            diag("[net] 自适应测量线程已启动（后台，5s 一跳）");
            loop {
                sleep(Duration::from_millis(TICK_MS));
                step();
            }
        });
    if let Err(err) = spawned {
        STARTED.store(false, Ordering::SeqCst);
        diag(format!("[net] 自适应测量线程启动失败：{err}"));
    }
}

/// 一次 tick：读实况 → 被动观测 → 判定阶段与触发 → （允许时）探测 → 评估。
fn step() {
    let now = now_ms();
    let mode = cdn::mode();
    let probe = stream_probe();
    let total_bytes = probe.video_bytes.saturating_add(probe.audio_bytes);

    // ---- 1. 被动观测 + 阶段判定（锁内只做算术）----
    let (phase, forced) = {
        let mut e = lock();
        // 字节在涨 → 记录增长时刻（本模块唯一的"数据还在流"判据）
        if total_bytes > e.last_bytes {
            e.last_growth_ms = now;
        }
        e.last_bytes = total_bytes;
        let growth_age = if e.last_growth_ms == 0 {
            0.0
        } else {
            now.saturating_sub(e.last_growth_ms) as f64 / 1000.0
        };
        let phase = classify_phase(probe.active, growth_age);
        // **体验差 → 打标记**（不在播放中探测，见模块头 §6）：连续 6s 没有字节
        // 增长**且缓冲窗已被吃空**才是"用户正看着转圈"。只看"没字节"会把
        // "暂停 / 预读窗口填满"也算成体验差（那两件事恰恰是正常的、也是我们
        // 允许复测的时机），于是每按一次暂停都报一次假警。
        let starved = probe.window_bytes < video_read_ahead_bytes() / 4;
        if probe.active
            && growth_age >= BAD_EXPERIENCE_STALL_SEC
            && starved
            && now.saturating_sub(e.bad_mark_ms) >= BAD_EXPERIENCE_MARK_COOLDOWN_MS
        {
            e.bad_mark_ms = now;
            e.reprobe_wanted = true;
            diag(format!(
                "[net] 检测到播放停滞 {growth_age:.0}s（缓冲窗只剩 {}MB）：标记「需要重测」，将在暂停/空闲/下次开播前执行（播放中不抢带宽）",
                probe.window_bytes / 1_048_576
            ));
        }
        // **网络变化 = 最高优先级触发**：旧排名作废。每 15s 查一次本地网络指纹
        // （本地查询，无流量）。
        let forced = if now.saturating_sub(e.net_check_ms) >= NET_FINGERPRINT_INTERVAL_MS {
            e.net_check_ms = now;
            let fp = network_fingerprint();
            let changed = match (&e.net_fp, &fp) {
                (Some(old), Some(new)) => old != new,
                // 第一次观测不算"变化"（否则每次启动都白测一轮）
                (None, _) => false,
                // 指纹从"查得到"变成"查不到"（或反之）：可能是网络栈抖动，
                // 不当作变化（宁可不测，也不要因为 API 抖动乱测）
                (Some(_), None) => false,
            };
            e.net_fp = fp;
            if changed {
                e.reprobe_wanted = true;
                diag("[net] 网络环境变化（连接配置/SSID/连通级别）：排名作废，本轮重测");
            }
            changed
        } else {
            false
        };
        // 被动样本：播放中唯一能拿到的吞吐证据。**只在值变化时采信**——
        // 值不变说明内核这段时间没在填窗（窗口满/暂停），旧值不是新观测。
        if probe.active && phase == Phase::Streaming && probe.fill_bps > 0.0 {
            let changed = (probe.fill_bps - e.last_fill_bps).abs() > probe.fill_bps * 0.01;
            e.last_fill_bps = probe.fill_bps;
            if changed
                && let Some(name) = route_of_host(&probe.active_host)
            {
                e.stats
                    .entry(name)
                    .or_default()
                    // **单位是 bytes/s**（内核 `fill_throughput_bps`）；函数名把单位
                    // 写死，避免再出现"把 bytes/s 当 MB/s"那种 1048576× 的事故。
                    .observe_passive_bytes_per_sec(probe.fill_bps, now);
            }
        }
        (phase, forced)
    };

    // ---- 2. 取本轮探测计划（锁内只算，不发网络请求）----
    let host = (!probe.active_host.is_empty()).then(|| probe.active_host.clone());
    let plan = {
        let mut e = lock();
        e.plan(now, mode, phase, forced, host.as_deref())
    };
    // ---- 3. 探测（锁外）----
    if let Some(plan) = plan {
        probe_targets(&plan, now);
    }
    // ---- 4. 评估切换（锁外算完再回填）----
    let due = {
        let e = lock();
        now.saturating_sub(e.last_eval_ms) >= EVAL_INTERVAL_MS
    };
    if due {
        evaluate(now, mode, phase);
    }
    // ---- 5. 与内核填窗信号交叉核对（发现"两个数打架"）----
    cross_check(now);
}

/// 本机网络环境指纹（**最高优先级的重测触发**，模块头 §6）。
///
/// 组成：Internet 连接配置文件 + 连通级别 + WiFi SSID。任一变化都说明网络
/// 环境切换（换 WiFi / 插网线 / 热点断开），此前的排名随之作废。
/// 纯本地查询（不走网络、不发探测请求），读不到就返回 `None`——那时本触发
/// 不可用，其余触发（体验差 / 排名过期 / 开播前）照常工作。
fn network_fingerprint() -> Option<String> {
    use windows::Networking::Connectivity::NetworkInformation;
    let profile = NetworkInformation::GetInternetConnectionProfile().ok()?;
    let name = profile
        .ProfileName()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let level = profile
        .GetNetworkConnectivityLevel()
        .map(|l| format!("{l:?}"))
        .unwrap_or_default();
    let ssid = profile
        .WlanConnectionProfileDetails()
        .ok()
        .and_then(|d| d.GetConnectedSsid().ok())
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let fp = format!("{name}|{level}|{ssid}");
    (!fp.trim_matches('|').is_empty()).then_some(fp)
}

/// 本轮探测计划。
struct ProbePlan {
    targets: Vec<String>,
    budget: u64,
    timeout_ms: u64,
}

impl Engine {
    /// 计算本轮该探测什么（纯状态运算，无 IO）。
    ///
    /// `phase` = 播放阶段（决定"时机允不允许"），`forced` = 网络变化这类
    /// 最高优先级触发（可以越过"数据在流就不测"这条）。
    fn plan(
        &mut self,
        now: u64,
        mode: Mode,
        phase: Phase,
        forced: bool,
        active_host: Option<&str>,
    ) -> Option<ProbePlan> {
        // 正在生效的 host 一定要进统计表（它至少是"当前实际在用"的证据）
        //
        // ⚠️ **但垃圾节点绝不进池**（2026-10-18）：`active_host` 是 Erika 报的
        // "当前实际在用哪个 host"，而 B 站下发的直链里常常就是 PCDN/MCDN/第三方
        // edge 域。不拦的话，这类节点会因为"正在用"而被 seed 进统计池、再被选成
        // "当前线路"（实测：自适应模式下当前线路 =
        // `grv231b.edge.mountaintoys.cn`，772ms 延迟、评分 0.29）。
        // 判据见 `api::video::is_junk_media_host`（与播放候选链同一套口径）。
        if let Some(h) = active_host
            && !crate::api::video::is_junk_media_host(h)
            && let Some(name) = route_of_host(h)
        {
            self.stats.entry(name.clone()).or_default().seed_host(h);
            // 派生缓存失效（见 `STATS_GEN`）：这条线路刚被写进测量表。
            bump_stats_gen();
            if !self.pool.contains(&name) && self.pool.len() < POOL_MAX {
                self.pool.push(name);
            }
        }
        // **自动模式的候选池必须够大**（2026-10-18 用户实测："只评估了 1 条"）。
        //
        // 之前池子只有两个种子来源：`active_host`（当前恰好在用的那一条）和手动
        // 名单。自适应模式下手动名单是空的 → 池子里只剩 1 条 → 系统只能把"当前
        // 正好在用的那条"当成第一名（诊断面板显示"已评估 1 条线路 · 当前第 1 名"），
        // 根本没有比较。这里用**内置 CDN 枚举**打底：它们都是不分地区的国内镜像，
        // 正是用户要求的"常见源"。海外节点一并纳入也没关系（测不出速度自然沉底）。
        if mode == Mode::Auto {
            for entry in crate::api::cdn::CDN_LIST {
                if self.pool.len() >= POOL_MAX {
                    break;
                }
                // 无 host 的（`default` / `backup`）不参与换 host 比较
                if entry.host.is_empty() {
                    continue;
                }
                let n = entry.name.to_string();
                if !self.pool.contains(&n) {
                    self.pool.push(n);
                }
            }
        }
        // 用户手动列表里的线路（含自定义节点）：作为候选种子进池——它们是用户
        // 表达过的偏好，实测更好时自适应会用它们，实测差时自然沉底。
        for n in cdn::manual_names() {
            if self.pool.len() >= POOL_MAX {
                break;
            }
            // 垃圾节点**永不进池**（与上面 `active_host` 那条同口径）：
            // 手动名单里可能残留旧版本写入的 `node:<垃圾域>`，或用户手填过垃圾 host。
            if let Some(h) = cdn::node_host_of(&n)
                && crate::api::video::is_junk_media_host(h)
            {
                continue;
            }
            if n != cdn::AUTO_NAME && !self.pool.contains(&n) {
                self.pool.push(n);
            }
        }
        // **实测前列**也进池：它们才是真正的挑战者，而"只有被复测才可能被选中"
        // ——不把当前前几名放进轮换，播放中就不会再有它们的样本，分数会一直
        // 停在历史值上（空有排名却不再被验证）。
        let mut top: Vec<(String, f64)> = self
            .stats
            .iter()
            .map(|(n, s)| (n.clone(), score_of(s)))
            .collect();
        top.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        for (name, score) in top.into_iter().take(3) {
            if score > 0.0 && !self.pool.contains(&name) && self.pool.len() < POOL_MAX {
                self.pool.push(name);
            }
        }
        if self.pool.is_empty() {
            self.pool.push("default".to_string());
        }

        // 开播前种子探测在飞 → 本轮不另起探测：两者测的是同一件事（"哪条线路
        // 更好"），同时跑只会双份流量、双份抢带宽。让路的只是**本轮**：探测
        // 收工后（`seed_inflight` 清位）轮换测量照常继续。
        if self.seed_inflight {
            return None;
        }

        // ---- 探测时机闸门（用户决策 ②/③：触发式 + 不打扰）----
        //
        // 三道闸门全过才探测：**有理由** × **时机允许** × **冷却已过**。
        // 1) 时机：数据在流（Streaming）一律不测——播放中既不该切换、也不该抢带宽，
        //    除了"网络刚变了"这个最高优先级例外（旧排名已作废，见下）；
        // 2) 理由：网络变化 / 体验差标记 / 排名过期；
        // 3) 冷却：两次探测之间至少 PROBE_COOLDOWN_MS。
        //
        // 注意这里**不看"播放中"这个字面状态**，只看阶段：暂停（无字节在流）时
        // 复测是允许的（用户明确列出的时机之一），而拖拽/切画质都发生在数据在流时。
        let network_changed = forced;
        if phase == Phase::Streaming && !network_changed {
            return None;
        }
        let stale = now.saturating_sub(last_sample_at(self)) >= STALE_REPROBE_AFTER_MS;
        let want = network_changed || self.reprobe_wanted || stale;
        if !want {
            return None;
        }
        // 冷却：**网络变化与"体验差"标记可以更快**（它们代表"旧排名已经不可信了"），
        // 其余理由走各阶段的长间隔。
        let urgent = network_changed || self.reprobe_wanted;
        let interval = if urgent {
            PROBE_COOLDOWN_MS
        } else {
            match phase {
                Phase::Idle => IDLE_SWEEP_MS,
                Phase::Holding => HOLD_SWEEP_MS,
                Phase::Streaming => PROBE_COOLDOWN_MS,
            }
        };
        if self.last_probe_ms != 0 && now.saturating_sub(self.last_probe_ms) < interval {
            return None;
        }

        // 网络变化时只测最关键的少数几条（把打扰压到最小）；其余时机按阶段给槽位。
        let slots = if network_changed {
            TARGETS_HOLD
        } else {
            match phase {
                Phase::Idle => TARGETS_IDLE,
                Phase::Holding => TARGETS_HOLD,
                Phase::Streaming => TARGETS_HOLD,
            }
        };
        // 空闲时给"全表测绘"**预留**槽位（播放在场时不预留：不抢带宽）。不预留的话
        // 候选池轮换会把槽位占满，全表测绘永远轮不到——设置页的手动列表就会一直
        // 停在"尚未测出"（用户截图里那一片 `-` 的同类问题）。
        let catalog_slots = if phase == Phase::Idle && !network_changed {
            TARGETS_CATALOG
        } else {
            0
        };
        let pool_slots = slots.saturating_sub(catalog_slots).max(1);
        let mut targets: Vec<String> = Vec::with_capacity(slots);
        // 决策对象优先：
        //  * 自适应模式 → 当前选中那条（切换决策就是拿它跟挑战者比，必须新鲜）；
        //  * 手动模式 → 用户勾选的线路（它们是下一次开播要用的，也必须新鲜）。
        if mode == Mode::Auto {
            if let Some(p) = self.pinned.clone() {
                targets.push(p);
            }
        } else {
            for n in cdn::manual_names() {
                if targets.len() >= slots {
                    break;
                }
                if n != cdn::AUTO_NAME && !targets.contains(&n) {
                    targets.push(n);
                }
            }
        }
        // 第二优先：内核正在实际使用的那条
        if let Some(name) = active_host.and_then(route_of_host)
            && targets.len() < slots
            && !targets.contains(&name)
        {
            targets.push(name);
        }
        // 其余槽位：候选池轮换（保证每条线路都会被复测到）
        if !self.pool.is_empty() {
            for _ in 0..self.pool.len() {
                if targets.len() >= pool_slots {
                    break;
                }
                let name = self.pool[self.pool_cursor % self.pool.len()].clone();
                self.pool_cursor = self.pool_cursor.wrapping_add(1);
                if !targets.contains(&name) {
                    targets.push(name);
                }
            }
        }
        // 空闲时的"全表测绘"：轮换把内置镜像线路都测一遍，让设置页的手动列表
        // 一进去就有真实数值（而不是一片 `-`）。
        if catalog_slots > 0 {
            let catalog: Vec<String> = cdn::CDN_LIST
                .iter()
                .filter(|c| !c.host.is_empty())
                .map(|c| c.name.to_string())
                .collect();
            if !catalog.is_empty() {
                for _ in 0..catalog.len() {
                    if targets.len() >= slots {
                        break;
                    }
                    let name = catalog[self.catalog_cursor % catalog.len()].clone();
                    self.catalog_cursor = self.catalog_cursor.wrapping_add(1);
                    if !targets.contains(&name) {
                        targets.push(name);
                    }
                }
            }
        }
        if targets.is_empty() {
            return None;
        }
        self.last_probe_ms = now;
        // 这一轮就是"回应了那些理由"：标记与过期都清掉（网络变化是即时状态，
        // 不需要清——它下一拍就自然为 false）。
        self.reprobe_wanted = false;
        Some(ProbePlan {
            targets,
            budget: match phase {
                Phase::Idle => BUDGET_IDLE_BYTES,
                _ => BUDGET_HOLD_BYTES,
            },
            timeout_ms: PROBE_TIMEOUT_MS,
        })
    }
}

/// 最近一次成功样本的时间（0 = 从未测出）。
fn last_sample_at(e: &Engine) -> u64 {
    e.stats.values().map(|s| s.last_ok_ms).max().unwrap_or(0)
}

/// 执行一轮探测并回填（**网络调用一律在锁外**）。
fn probe_targets(plan: &ProbePlan, now: u64) {
    let sample = ensure_sample(now);
    let Some(sample) = sample else {
        return;
    };
    // 样本不是 `/upgcxcode/` 直链时**不做换 host 探测**：镜像域名只服务该路径，
    // 拿它去测只会给每条线路记一次"失败"，把评分表污染成全是失败（原因在样本
    // 而不在线路）。这种情况老实跳过，等下次取到可用样本。
    let replaceable = sample.video.contains("/upgcxcode/");
    if !replaceable {
        diag("[net] 样本直链不是 /upgcxcode/ 形态：本轮只测官方直链（跳过换 host 探测）");
    }
    for name in &plan.targets {
        // `default` / `backup` 这类"不替换 host"的选路解析出 None → 探测实现
        // 直接测样本直链自身（那就是它们的真实成绩，不做假装）。
        let probe_host = cdn::resolve_host(name);
        if probe_host.is_some() && !replaceable {
            continue;
        }
        let result = cdn_nodes::probe_route(
            &sample.video,
            probe_host.as_deref(),
            plan.budget,
            plan.timeout_ms,
        );
        let mut e = lock();
        let entry = e.stats.entry(name.clone()).or_default();
        match result {
            Ok(p) => {
                let used_host = probe_host
                    .clone()
                    .unwrap_or_else(|| sample.video_host.clone());
                entry.observe_ok(p.mbps, p.ttfb_ms, p.connect_ms, &used_host, now);
            }
            Err(reason) => {
                entry.observe_fail(now);
                diag(format!("[net] 探测失败 {name}：{reason}"));
            }
        }
        // 探测目标里的 host 也要被记下（展示用）
        if let Some(h) = &probe_host {
            e.stats.entry(name.clone()).or_default().seed_host(h);
            // 派生缓存失效（见 `STATS_GEN`）：本轮探测落库。
            bump_stats_gen();
        }
    }
}

/// 取（或复用）样本直链；过期/失败时限频重取。
fn ensure_sample(now: u64) -> Option<cdn_nodes::SampleStreams> {
    {
        let e = lock();
        if let Some(s) = e.sample.as_ref()
            && now.saturating_sub(s.fetched_ms) < SAMPLE_TTL_MS
        {
            return Some(s.clone());
        }
    }
    if now.saturating_sub(lock().sample_fail_ms) < 60_000 {
        return None;
    }
    match cdn_nodes::fetch_sample_streams() {
        Ok(s) => {
            diag(format!(
                "[net] 已取得测速样本直链 host={}（{} 分钟内复用）",
                s.video_host,
                SAMPLE_TTL_MS / 60_000
            ));
            let mut e = lock();
            let s = cdn_nodes::SampleStreams { fetched_ms: now, ..s };
            e.sample = Some(s.clone());
            Some(s)
        }
        Err(reason) => {
            let mut e = lock();
            e.sample_fail_ms = now;
            drop(e);
            diag(format!("[net] 取样本直链失败（60s 内不重试）：{reason}"));
            None
        }
    }
}

/// 切换评估：算最新名次 → 滞回决策 → 回填 pinned。
///
/// `phase` 参与决策：**数据在流（[`Phase::Streaming`]）时绝不改 `pinned`**
/// （用户决策 ②，见 [`evaluate_switch`]）。
fn evaluate(now: u64, mode: Mode, phase: Phase) {
    // 一次加锁取齐（状态/名次/当前线路必须来自同一拍，否则滞回计数会错位）
    let (mut state, ranked, pinned_now) = {
        let e = lock();
        (e.sw.clone(), rank_all(&e.stats, now), e.pinned.clone())
    };
    // 决策是纯函数（锁外算，避免持锁做逻辑）
    let decision = evaluate_switch(mode, phase, &mut state, now, pinned_now.as_deref(), &ranked);
    let mut e = lock();
    e.last_eval_ms = now;
    // 第 1 名（面板/诊断用；不再用于探测退避——探测已经是触发式的了）
    e.last_leader = ranked.first().map(|r| r.name.clone());
    e.sw = state;
    match decision {
        Some(name) => {
            let prev = e.pinned.replace(name.clone());
            e.sw.last_switch_ms = now;
            e.sw.challenger = None;
            e.sw.streak = 0;
            let host = cdn::resolve_host(&name).unwrap_or_else(|| name.clone());
            let score = ranked
                .iter()
                .find(|r| r.name == name)
                .map(|r| r.score)
                .unwrap_or(0.0);
            let first_pick = prev.is_none();
            let prev_txt = prev.unwrap_or_else(|| "无".to_string());
            let kind = if first_pick { "自适应初选" } else { "自适应切换" };
            e.note = if first_pick {
                format!("已选用 {name}")
            } else {
                format!("已从 {prev_txt} 切到 {name}")
            };
            drop(e);
            diag(format!(
                "[net] {kind}：{prev_txt} → {name}（{host}，评分 {score:.2}；相位 {phase:?}）"
            ));
        }
        None => {
            let pinned = e.pinned.clone();
            e.note = if mode != Mode::Auto {
                SwitchState::note_manual()
            } else {
                match pinned {
                    // 播放中条件已成立但按决策②不切：把这件事说清楚，
                    // 否则用户会以为"检测到更快的却没换"是 bug。
                    Some(_)
                        if phase == Phase::Streaming
                            && e.sw.streak >= CONFIRM_ROUNDS
                            && e.sw.challenger.is_some() =>
                    {
                        let c = e.sw.challenger.clone().unwrap_or_default();
                        format!("播放中：保持当前线路（{c} 已领先，下次开播生效）")
                    }
                    Some(p) => e.sw.note(now, &p),
                    None => "尚未选出线路（等第一轮测量）".to_string(),
                }
            };
        }
    }
}

/// 口径分歧检查（限频 5 分钟）：把**本模块的主动探测**、**内核填窗实测**、
/// **`policy` 升降档实际采用的值**三者放在一起比，任意两者相差 ≥
/// [`DIVERGENCE_RATIO`] 倍就写一条 `[net] 口径分歧`。
///
/// 为什么要有它：这三处本来各自维护估计（本模块跨会话、内核按窗口、`policy`
/// 按源身份 EMA），**不合并**是刻意的（寿命与用途不同，见模块头 §3），但也绝不
/// 允许它们悄悄各说各话——分歧必须出现在日志里，才谈得上"是一体的"。
fn cross_check(now: u64) {
    let snap = supply_snapshot();
    let policy_chosen = last_supply_decision()
        .map(|d| d.chosen)
        .filter(|v| v.is_finite() && *v > 0.0);
    // 三处里可用者（未知一律跳过）
    let mut named: Vec<(&str, f64)> = Vec::new();
    if let Some(v) = snap.probe_bps.filter(|v| v.is_finite() && *v > 0.0) {
        named.push(("主动探测", v));
    }
    if let Some(v) = snap.kernel_fill_bps.filter(|v| v.is_finite() && *v > 0.0) {
        named.push(("内核填窗", v));
    }
    if let Some(v) = policy_chosen {
        named.push(("升降档采用", v));
    }
    if named.len() < 2 {
        return;
    }
    let lo = named.iter().map(|(_, v)| *v).fold(f64::INFINITY, f64::min);
    let hi = named.iter().map(|(_, v)| *v).fold(0.0f64, f64::max);
    if lo <= 0.0 {
        return;
    }
    let ratio = hi / lo;
    if ratio < DIVERGENCE_RATIO {
        return;
    }
    if now.saturating_sub(lock().divergence_ms) < 300_000 {
        return;
    }
    lock().divergence_ms = now;
    let detail = named
        .iter()
        .map(|(n, v)| format!("{n} {:.2} MB/s", v / 8.0 / 1_048_576.0))
        .collect::<Vec<_>>()
        .join(" · ");
    diag(format!(
        "[net] 口径分歧：线路 {} 的三处估计相差 {ratio:.1} 倍（{detail}）——三者口径不同（主动探测=独立连接实测；内核填窗=窗口未满时的真实到达；升降档采用=policy 三源取小后的结果），差这么多说明其中至少一处已经不代表当下链路",
        snap.route.as_deref().unwrap_or("?")
    ));
}

// ===================== 开播前种子探测（后台线程，模块头 §7） =====================

/// 开播前是否值得再测一次（数据缺失或已经够旧）。
fn seed_needed(e: &Engine, now: u64) -> bool {
    if !SEED_PROBE_FIRST {
        return false;
    }
    if now.saturating_sub(e.last_seed_ms) < SEED_COOLDOWN_MS {
        return false;
    }
    let last = last_sample_at(e);
    last == 0 || now.saturating_sub(last) >= SEED_STALE_MS
}

/// **异步**发起一次"开播前探测"（幂等、非阻塞，可在任何线程调用）。
///
/// 调用者（宿主：详情就绪 / 开播前的那一拍）**零等待**：本函数只 `spawn` 一条
/// `net-seed-probe` 线程就返回。探测跑完把成绩写进统计表，排名随即生效——
/// 赶在 open 提交之前跑完就用新排名开播，没赶上就供下一次开播（切档 /
/// 自愈重开 / 下一个视频）使用。
///
/// 幂等：同一时刻只允许一条种子探测（`INFLIGHT`）；60s 冷却与数据新鲜度门槛
/// 由 [`seed_probe`] 自己判，所以重复调用是免费的。
///
/// ⚠️ 与旧实现的区别见模块头 §7：旧路径由 [`ranked_names_now`] 在**调用者线程**
/// 上同步跑完探测（最长 [`SEED_TOTAL_MAX_MS`]），而那条路径在 UI 线程上——
/// "点播放后界面整块空白"就是这么来的。现在 UI 线程只 `spawn`。
pub fn kick_seed_probe() {
    // 单测里绝不发起网络探测（与 [`ensure_worker`] 同一守卫）：本函数会拉样本
    // 直链并并行测速，任何测试都不该意外打到真实网络。
    if cfg!(test) {
        return;
    }
    static INFLIGHT: AtomicBool = AtomicBool::new(false);
    if INFLIGHT.swap(true, Ordering::SeqCst) {
        return; // 已有一条在跑：不排队、不重复（重复测只会抢带宽）
    }
    let spawned = Builder::new()
        .name("net-seed-probe".to_string())
        .spawn(|| {
            let ok = seed_probe(now_ms());
            INFLIGHT.store(false, Ordering::SeqCst);
            if ok {
                diag("[net] 开播前探测收工（后台线程）");
            }
        });
    if spawned.is_err() {
        INFLIGHT.store(false, Ordering::SeqCst);
    }
}

/// 真正执行一次开播前探测（**只在 [`kick_seed_probe`] 起的后台线程上跑**）：
/// 并行微量化探测前几条候选，拿到评分后**直接采纳第 1 名**（开播边界例外，
/// 见模块头 §5）。
///
/// 硬约束：
/// * 并行（`thread::scope`，每候选一条线程）——绝不串行等 N 个候选；
/// * 微量化 [`SEED_BUDGET_BYTES`] 96KB/条 × 最多 [`SEED_ROUTES`] 4 条；
/// * 单条 HTTP 超时 [`SEED_PROBE_TIMEOUT_MS`] 2s、**总耗时上限
///   [`SEED_TOTAL_MAX_MS`] 4s**（含样本直链获取）：超时/失败就用当前排名，
///   绝不无限等——探测永远不能把"能播"变成"播不了"；
/// * 60s 内只做一次（`seed_needed` 的冷却门槛）。
///
/// 返回 `true` = 这次真的测了（供调用方记一条收工日志）。
fn seed_probe(now: u64) -> bool {
    // 单测里绝不发起网络探测（与 [`ensure_worker`] 同一守卫）：本函数会拉样本
    // 直链并并行测速，任何测试都不该意外打到真实网络。
    if cfg!(test) {
        return false;
    }
    // 不在 tokio runtime 线程上做种子探测：它最长阻塞 [`SEED_TOTAL_MAX_MS`]，而
    // 服务层共享 runtime 只有 2 个工作线程——在 runtime 线程上阻塞会拖住别的
    // API 请求（`Service::block_on` 的兜底 runtime 只是"不 panic"，并不解决占用）。
    // 宿主经 [`kick_seed_probe`] 起的专用线程不在任何 runtime 里，这道守卫不会
    // 挡住那次探测。
    if Handle::try_current().is_ok() {
        return false;
    }
    let targets: Vec<String> = {
        let mut e = lock();
        if e.seed_inflight || !seed_needed(&e, now) {
            return false;
        }
        // 占位：本轮探测在飞期间，worker 的常规轮换测量让路（见 `Engine::plan`）。
        // 出口统一在函数末尾清位（成功/失败都清）。
        e.seed_inflight = true;
        // 候选顺序 = 当前排名（含池里的挑战者）+ 官方直链保底，取前 SEED_ROUTES 条
        let ranked = rank_all(&e.stats, now);
        let mut list = ranked_names(e.pinned.as_deref(), &ranked, SEED_ROUTES);
        for n in &e.pool {
            if list.len() >= SEED_ROUTES {
                break;
            }
            if !list.contains(n) {
                list.push(n.clone());
            }
        }
        if list.is_empty() {
            list.push("default".to_string());
        }
        list.truncate(SEED_ROUTES);
        list
    };
    let ok = seed_probe_body(&targets, now);
    lock().seed_inflight = false;
    ok
}

/// 种子探测主体（网络调用全在锁外；`targets` 由 [`seed_probe`] 在锁内备好）。
fn seed_probe_body(targets: &[String], now: u64) -> bool {
    let started = Instant::now();
    let Some(sample) = ensure_sample(now) else {
        // 样本都拿不到（未登录/网络不通）：直接用当前排名开播
        return false;
    };
    if !sample.video.contains("/upgcxcode/") {
        // 换不了 host 的样本只说明官方直链的成绩：种子探测没有意义
        return false;
    }
    // 并行探测：每候选一条线程（绝不串行等 N 个候选），每线程自带 2s 超时，
    // 所以整段 ≈ max(单条) ≤ SEED_PROBE_TIMEOUT_MS ✔
    let mut ok_count = 0usize;
    let total = targets.len();
    scope(|scope| {
        let handles: Vec<_> = targets
            .iter()
            .map(|name| {
                let name = name.clone();
                let video = sample.video.clone();
                let host = cdn::resolve_host(&name);
                scope.spawn(move || {
                    let r = cdn_nodes::probe_route(
                        &video,
                        host.as_deref(),
                        SEED_BUDGET_BYTES,
                        SEED_PROBE_TIMEOUT_MS,
                    )
                    .ok();
                    (name, host, r)
                })
            })
            .collect();
        for h in handles {
            let Ok((name, host, r)) = h.join() else {
                continue;
            };
            if let Some(p) = &r {
                ok_count += 1;
                let mut e = lock();
                let used = host.unwrap_or_else(|| sample.video_host.clone());
                e.stats.entry(name).or_default().observe_ok(
                    p.mbps,
                    p.ttfb_ms,
                    p.connect_ms,
                    &used,
                    now,
                );
            }
        }
    });
    // 开播边界：**直接采纳当前第 1 名**（不等 15% 领先、不等两轮确认——滞回是给
    // "播放中不折腾"用的，这里恰恰是"要用最新排名"的时刻）。
    let (chosen, churn) = {
        let mut e = lock();
        e.last_seed_ms = now;
        let ranked = rank_all(&e.stats, now);
        let Some(best) = ranked.iter().find(|r| r.samples > 0).cloned() else {
            return false;
        };
        let churn = e.pinned.as_deref() != Some(best.name.as_str());
        if churn {
            e.pinned = Some(best.name.clone());
        }
        (best, churn)
    };
    let elapsed = started.elapsed().as_millis();
    diag(format!(
        "[net] 开播前探测：{total} 条候选并行测速（成功 {ok_count} 条，耗时 {elapsed}ms，上限 {SEED_TOTAL_MAX_MS}ms）→ {}（评分 {:.2}）{}",
        chosen.host_or_name(),
        chosen.score,
        if churn { "，已改用新排名开播" } else { "" }
    ));
    true
}

// ===================== 对外查询（UI / 选路） =====================

/// **自动模式的候选名单**：自适应选中的排第一，其后按评分，官方直链保底。
///
/// 这是 `cdn::current_names()` 在自适应模式下的返回值，也是内核"无缝换 host"
/// 的候选顺序来源（见模块头"与既有换 host 自愈的协调"）。
///
/// ⚠️ **本函数只读，绝不探测**（也不阻塞）：它挂在 UI 线程的
/// `open_streams` → `cdn::current_names` 上，任何在这里发起的网络等待都会直接
/// 变成"点播放后界面卡住"。开播前的探测由宿主另行调 [`kick_seed_probe`]
/// 在后台线程做（详情就绪时），本函数只把已测出的排名读出来。
pub fn ranked_names_now() -> Vec<String> {
    ensure_worker();
    let now = now_ms();
    let e = lock();
    let ranked = rank_all(&e.stats, now);
    let pinned = e.pinned.clone();
    drop(e);
    let mut names = ranked_names(pinned.as_deref(), &ranked, cdn::MAX_CDN);
    // 全量扫描（`api::node_speed`）测出的**最优区域节点**也进候选池 ——
    // 用户原话："所有的都可以成为用户的候选池，始终使用最优的"。
    //
    // 只取一条：候选链会对名单逐条实测选优，多塞几条会把开播前探测拖慢，
    // 而"当前最快的那个节点"本来就是这份名单里最该出现的一个。
    // 只读内存（`all_speeds` 不探测、不阻塞），符合本函数的既有约束。
    if let Some(best) = crate::api::node_speed::all_speeds().first() {
        let name = cdn::node_name(&best.host);
        if !names.iter().any(|n| n == &name) {
            names.insert(0, name);
            names.truncate(cdn::MAX_CDN);
        }
    }
    names
}

/// 诊断浮窗/设置页共用的名次表（前 `n` 名，含过期标记）。
///
/// 只列**可用**的线路（有样本 **且**分数 > 0）：坏样本（越界值 / 全是失败）不会
/// 出现在面板上——否则用户会看到一行"尚未测速"的僵尸记录，或者在最坏情况下
/// 看到一个天文数字（真机事故）。
pub fn top_rows(n: usize) -> Vec<RankedRow> {
    let now = now_ms();
    let e = lock();
    let mut rows = rank_all(&e.stats, now);
    rows.retain(|r| r.samples > 0 && r.score > 0.0);
    rows.truncate(n.max(1));
    rows
}

/// 已评估的线路条数（有成功样本的）。
pub fn evaluated_count() -> usize {
    let e = lock();
    e.stats.values().filter(|s| s.usable()).count()
}

/// 最近一次成功测量的时间（0 = 从未）。
pub fn last_sample_ms() -> u64 {
    let e = lock();
    e.stats.values().map(|s| s.last_ok_ms).max().unwrap_or(0)
}

/// 面板/设置页共用的"为什么是它"：第 1 名领先第 2 名多少（无第 2 名或第 2 名为 0 分时为空）。
fn why_text(rows: &[RankedRow], pinned: &str) -> String {
    let first = rows.iter().find(|r| r.name == pinned).or_else(|| rows.first());
    let Some(first) = first else {
        return String::new();
    };
    match rows
        .iter()
        .find(|r| r.name != first.name && r.score > 0.0)
        .filter(|s| s.score > 0.0)
    {
        Some(s) => format!("领先第 2 名 {:.0}%", (first.score - s.score) / s.score * 100.0),
        None => String::new(),
    }
}

/// **诊断浮窗展示行的纯函数版本**（面板文案的唯一定义处，可单测）。
///
/// 与 [`diag_rows`] 分开的原因：面板文本是"用户会看到什么"的一部分，必须能
/// 在单测里用**人造数据**逐字断言（真实运行时的数据来自网络，测不了）。
pub fn panel_rows_for(
    mode: Mode,
    pinned: Option<&str>,
    note: &str,
    ranked: &[RankedRow],
    manual: &[String],
) -> Vec<(String, String)> {
    let live: Vec<RankedRow> = ranked
        .iter()
        .filter(|r| r.samples > 0 && r.score > 0.0)
        .cloned()
        .collect();
    let mut out: Vec<(String, String)> = Vec::new();
    match mode {
        Mode::Auto => {
            let cur = pinned
                .map(str::to_string)
                .or_else(|| live.first().map(|r| r.name.clone()));
            let head = match &cur {
                Some(name) => {
                    let lead = why_text(&live, name);
                    let lead = if lead.is_empty() {
                        String::new()
                    } else {
                        format!(" · {lead}")
                    };
                    format!("已评估 {} 条线路 · 当前 第 1 名{lead}", live.len())
                }
                None => "已评估 0 条线路 · 等待首轮测量（后台探测中）".to_string(),
            };
            out.push(("自适应选路".to_string(), head));
            match cur.as_deref().and_then(|n| live.iter().find(|r| r.name == n)) {
                Some(r) => out.push(("当前线路".to_string(), describe_row(r))),
                None => out.push((
                    "当前线路".to_string(),
                    "尚未测出（不确定时不乱选，先走 B 站官方直链）".to_string(),
                )),
            }
            for (i, r) in live
                .iter()
                .filter(|r| Some(r.name.as_str()) != cur.as_deref())
                .take(2)
                .enumerate()
            {
                out.push((format!("备选 {}", i + 1), describe_row(r)));
            }
            out.push((
                "切换判断".to_string(),
                if note.is_empty() {
                    "保持当前线路".to_string()
                } else {
                    note.to_string()
                },
            ));
        }
        Mode::Manual => {
            let desc = manual
                .iter()
                .filter(|n| *n != AUTO_NAME)
                .map(|n| match live.iter().find(|r| &r.name == n) {
                    Some(r) => describe_row(r),
                    None => format!(
                        "{} · 尚未测速",
                        cdn::resolve_host(n).unwrap_or_else(|| n.clone())
                    ),
                })
                .collect::<Vec<_>>()
                .join("　/　");
            out.push(("选路方式".to_string(), "手动指定（不自动切换）".to_string()));
            out.push((
                "手动线路".to_string(),
                if desc.is_empty() {
                    "未指定".to_string()
                } else {
                    desc
                },
            ));
            if let Some(best) = live.first()
                && !manual.iter().any(|n| n == &best.name)
            {
                out.push((
                    "实测更优".to_string(),
                    format!("{}（当前未选用）", describe_row(best)),
                ));
            }
        }
    }
    out.push(("评分口径".to_string(), score_formula_text()));
    out.push((
        "探测流量".to_string(),
        format!(
            "播放中不主动探测（不抢带宽）· 暂停/空闲复测 {} 条 × {}KB · 空闲全表测绘 {} 条 × {}KB · 开播前并行预探测（≤{}s）· 播放中的吞吐来自被动采样（不额外发请求）",
            TARGETS_HOLD,
            BUDGET_HOLD_BYTES / 1024,
            TARGETS_CATALOG,
            BUDGET_IDLE_BYTES / 1024,
            SEED_TOTAL_MAX_MS / 1000
        ),
    ));
    out
}

/// **诊断浮窗的展示行**（label, value）。全部来自真实测量，绝不回显配置。
///
/// 面板只需要 `for (k, v) in rows { diag_body.push(diag_row(&k, v)) }`，
/// 文案与数据口径都封在本模块里（换口径只改这里一处）。
pub fn diag_rows() -> Vec<(String, String)> {
    let now = now_ms();
    let (pinned, note, ranked, manual) = {
        let e = lock();
        (
            e.pinned.clone(),
            e.note.clone(),
            rank_all(&e.stats, now),
            cdn::manual_names(),
        )
    };
    let mut rows = panel_rows_for(cdn::mode(), pinned.as_deref(), &note, &ranked, &manual);
    // 复测新鲜度：真实运行时有，纯函数版拿不到（它没有"最近采样时间"的概念）
    if let Some(head) = rows.first_mut() {
        head.1 = format!("{} · {}", head.1, age_text(now));
    }
    rows
}

/// 设置页「自适应」行的只读说明（**模式开着时展示"它替我选了什么、为什么"**）。
pub fn settings_summary() -> String {
    let now = now_ms();
    let (pinned, ranked) = {
        let e = lock();
        (e.pinned.clone(), rank_all(&e.stats, now))
    };
    let live: Vec<RankedRow> = ranked.into_iter().filter(|r| r.samples > 0).collect();
    match pinned.or_else(|| live.first().map(|r| r.name.clone())) {
        Some(name) => {
            let row = live.iter().find(|r| r.name == name);
            match row {
                Some(r) => format!(
                    "已评估 {} 条 · 当前选中：{}（{}）· {}",
                    evaluated_count(),
                    r.host_or_name(),
                    why_text(&live, &name),
                    age_text(now)
                ),
                None => format!("当前选中：{name}（尚无测量细节）· {}", age_text(now)),
            }
        }
        None => "正在后台测量各条线路…（还没测出结果前，先走 B 站官方直链）".to_string(),
    }
}

/// 自适应模式下"备选"的只读展示（设置页；第 2、3 名的速度/延迟/评分）。
pub fn settings_alternatives(max: usize) -> Vec<String> {
    let rows = top_rows(max + 1);
    rows.into_iter()
        .skip(1)
        .enumerate()
        .map(|(i, r)| format!("第 {} 名 {}", i + 2, describe_row(&r)))
        .collect()
}

fn age_text(now: u64) -> String {
    let t = last_sample_ms();
    if t == 0 {
        "尚未测出".to_string()
    } else {
        format!("{}s 前复测", now.saturating_sub(t) / 1000)
    }
}

// ===================== 单测（纯函数） =====================

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(mbps: f64, ttfb_ms: f64) -> LinkStats {
        LinkStats {
            mbps,
            ttfb_ms,
            connect_ms: 10.0,
            samples: 3,
            passive_samples: 0,
            fails_decay: 0.0,
            last_ok_ms: 1_000,
            last_fail_ms: 0,
            host: "h.example".to_string(),
        }
    }

    /// 刚刚测过的线路（时间戳跟 `now` 走）。
    ///
    /// 切换测试必须用它：`last_ok_ms` 停在过去会被判成**样本过期**，而过期样本
    /// 按设计**不参与切换比较**（见 `evaluate_switch` 第 4 条），测试就会误以为
    /// "防抖生效"从而放过真正的逻辑错误。
    fn fresh_stats(mbps: f64, ttfb_ms: f64, now: u64) -> LinkStats {
        LinkStats {
            last_ok_ms: now,
            ..stats(mbps, ttfb_ms)
        }
    }

    fn row(name: &str, s: &LinkStats, now: u64) -> RankedRow {
        RankedRow {
            name: name.to_string(),
            host: s.host.clone(),
            mbps: s.mbps,
            ttfb_ms: s.ttfb_ms,
            connect_ms: s.connect_ms,
            score: score_of(s),
            samples: s.samples,
            stale: !s.fresh(now),
        }
    }

    // ---- 评分函数 ----

    /// 高吞吐 + 低延迟 必须赢过低吞吐 + 高延迟（用户诉求的直译）。
    #[test]
    fn score_prefers_high_throughput_low_latency() {
        let good = score_of(&stats(12.0, 25.0));
        let bad = score_of(&stats(1.5, 320.0));
        assert!(good > bad, "good={good} bad={bad}");
        assert!(good > 0.85, "12MB/s/25ms 应当接近满分：{good}");
        assert!(bad < 0.45, "1.5MB/s/320ms 应当是很低的分：{bad}");
        // 吞吐**不足**时，再低的延迟也救不了（吞吐是主因）
        let scarce = score_of(&stats(0.5, 20.0));
        let ample = score_of(&stats(4.0, 200.0));
        assert!(
            ample > scarce,
            "吞吐是主因（4MB/s@200ms 必须赢 0.5MB/s@20ms）：{ample} vs {scarce}"
        );
        // 两条都够快时，名次由延迟决定——这是**刻意**的（见模块头：对数刻度下
        // 吞吐的边际收益递减，此时用户唯一能感知的差异就是延迟）
        let snappy = score_of(&stats(4.0, 20.0));
        let fat_pipe = score_of(&stats(8.0, 200.0));
        assert!(
            snappy > fat_pipe,
            "都够快时该选延迟低的：{snappy} vs {fat_pipe}"
        );
    }

    /// 极端值不 panic、不产生 NaN。
    #[test]
    fn score_extremes_never_panic() {
        let cases = [
            (0.0, 0.0),
            (-1.0, -1.0),
            (f64::MAX, f64::MAX),
            (f64::MIN, f64::MIN),
            (f64::INFINITY, f64::INFINITY),
            (f64::NEG_INFINITY, 0.0),
            (f64::NAN, 12.0),
            (12.0, f64::NAN),
            (1e300, 1e-300),
        ];
        for (mbps, ttfb) in cases {
            let s = stats(mbps, ttfb);
            let sc = score_of(&s);
            assert!(sc.is_finite(), "score 必须有限：{mbps}/{ttfb} → {sc}");
            assert!((0.0..=1.0).contains(&sc), "score 必须落在 0..1：{sc}");
        }
    }

    /// 不可用线路（无成功样本 / 全失败）拿最低分，并排在可用线路之后。
    #[test]
    fn unusable_route_scores_min_and_ranks_last() {
        let dead = LinkStats {
            samples: 0,
            fails_decay: 4.0,
            ..Default::default()
        };
        assert_eq!(score_of(&dead), 0.0);
        let broken = LinkStats {
            mbps: 0.0,
            ttfb_ms: 0.0,
            samples: 0,
            fails_decay: 1.0,
            ..Default::default()
        };
        assert_eq!(score_of(&broken), 0.0);
        let mut table = HashMap::new();
        table.insert("dead".to_string(), dead);
        table.insert("live".to_string(), stats(3.0, 80.0));
        let ranked = rank_all(&table, 1_500);
        assert_eq!(ranked[0].name, "live");
        assert_eq!(ranked[1].name, "dead");
        assert_eq!(ranked[1].score, 0.0);
    }

    /// 失败惩罚要有记忆、也要能恢复：连续失败迅速沉底，成功几次后回到接近满分。
    #[test]
    fn failure_penalty_decays_and_recovers() {
        let mut s = stats(10.0, 30.0);
        let clean = score_of(&s);
        s.observe_fail(2_000);
        assert!(
            score_of(&s) < clean * 0.6,
            "失败一次必须明显压分：{} vs {clean}",
            score_of(&s)
        );
        for _ in 0..4 {
            s.observe_ok(10.0, 30.0, 10.0, "h.example", 3_000);
        }
        assert!(
            score_of(&s) > clean * 0.9,
            "连续成功之后必须能恢复：{} vs {clean}",
            score_of(&s)
        );
    }

    // ---- 防抖 / 滞回 ----

    /// **核心断言：一次抖动绝不切换**（第 1 名换了一次人，但只领先一轮）。
    #[test]
    fn single_jitter_does_not_switch() {
        let mut state = SwitchState::default();
        let now = 1_000_000;
        let cur = fresh_stats(4.0, 120.0, now); // 评分 ~0.35
        let jump = fresh_stats(12.0, 25.0, now); // 评分 ~0.95：一次抖动式的大幅领先
        let ranked = vec![row("jump", &jump, now), row("cur", &cur, now)];
        // 第 1 轮：只领先 1 次 → 不动
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, Some("cur"), &ranked),
            None
        );
        assert_eq!(state.streak, 1);
        // 第 2 轮换了个挑战者（比如另一条线路短暂冒头）→ 计数清零，不动
        let other = fresh_stats(11.5, 30.0, now);
        let ranked2 = vec![
            row("other", &other, now),
            row("cur", &cur, now),
            row("jump", &jump, now),
        ];
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, Some("cur"), &ranked2),
            None
        );
        assert_eq!(state.streak, 1, "换了挑战者必须重新计数");
        assert_eq!(state.challenger.as_deref(), Some("other"));
        // 第 3 轮第 1 名又变回 jump（抖动回来了）→ 仍然不动
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, Some("cur"), &ranked),
            None
        );
        assert_eq!(state.streak, 1, "挑战者反复切换时必须一直在第 1 次");
    }

    /// 条件持续成立（连续两轮同一个挑战者）→ 切换。
    #[test]
    fn sustained_advantage_switches_after_confirm_rounds() {
        let mut state = SwitchState::default();
        let now = 1_000_000;
        let cur = fresh_stats(4.0, 120.0, now);
        let jump = fresh_stats(12.0, 25.0, now);
        let ranked = vec![row("jump", &jump, now), row("cur", &cur, now)];
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, Some("cur"), &ranked),
            None
        );
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, Some("cur"), &ranked),
            Some("jump".to_string())
        );
    }

    /// 胜出幅度不够（相对或绝对门槛）→ 不切换：0.90 → 0.92 这种"都很好"的差异
    /// 不该折腾，0.02 → 0.03 这种"都很差"的比例放大同样不该折腾。
    #[test]
    fn marginal_advantages_never_switch() {
        let mut state = SwitchState::default();
        let now = 1_000_000;
        // 都很好：相对门槛卡住
        let cur = fresh_stats(15.0, 22.0, now);
        let close = fresh_stats(16.0, 20.0, now);
        let ranked = vec![row("close", &close, now), row("cur", &cur, now)];
        for _ in 0..5 {
            assert_eq!(
                evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, Some("cur"), &ranked),
                None
            );
        }
        // 都很差：相对过（0.13 比 0.10 高 30%）、绝对不过（只差 0.03 分）
        let cur2 = fresh_stats(0.25, 291.0, now);
        let best2 = fresh_stats(0.25, 259.0, now);
        let ranked2 = vec![row("best2", &best2, now), row("cur2", &cur2, now)];
        let mut s2 = SwitchState::default();
        for _ in 0..5 {
            assert_eq!(
                evaluate_switch(Mode::Auto, Phase::Idle, &mut s2, now, Some("cur2"), &ranked2),
                None,
                "绝对门槛必须挡住「两条都很差」时的比例放大"
            );
        }
        assert_eq!(s2.streak, 0, "被门槛挡下时必须清零挑战计数");
    }

    /// **相对门槛放宽的锁（用户真机反馈调整，0.25 → 0.15）**。
    ///
    /// 用户看到面板上长期显示"保持当前线路（换线需连续 2 次领先 25%）"后反馈
    /// "太苛刻"。数学上确实：评分封顶 1.0，而当前线路常见在 0.7~0.8 分，
    /// 0.25 门槛要求挑战者 ≥ 0.88~1.0 分——等于**几乎换不掉**。
    ///
    /// 本测试同时锁住两件相反的事（缺任何一件都不合格）：
    /// * 领先约 17%（旧门槛不够、新门槛够）**必须能切**；
    /// * 领先约 11%（新门槛也不够）**仍然不切**——证明是"放宽"而不是"取消"。
    ///
    /// 用例自身会断言比值确实落在那个区间；若将来有人把门槛调回去或调得太松，
    /// 这里会先失败。
    #[test]
    fn relaxed_margin_allows_moderate_advantage_yet_still_requires_a_real_one() {
        let now = 1_000_000;
        let cur = fresh_stats(5.0, 40.0, now);

        // —— 用例 1：领先约 17% → 新门槛（10%）够、旧门槛（25%）不够 ——
        let best = fresh_stats(12.0, 40.0, now);
        let ratio = score_of(&best) / score_of(&cur);
        assert!(
            ratio > 1.0 + SWITCH_MARGIN_REL && ratio < 1.25,
            "本用例必须落在「新门槛够、旧门槛不够」的区间：实际 ratio={ratio:.4}"
        );
        let mut state = SwitchState::default();
        let ranked = vec![row("best", &best, now), row("cur", &cur, now)];
        let mut switched = None;
        for _ in 0..CONFIRM_ROUNDS {
            switched = evaluate_switch(
                Mode::Auto,
                Phase::Idle,
                &mut state,
                now,
                Some("cur"),
                &ranked,
            );
            if switched.is_some() {
                break;
            }
        }
        assert_eq!(
            switched.as_deref(),
            Some("best"),
            "领先 {:.0}% 在新门槛下必须能切换（这正是本次放宽的目的）",
            (ratio - 1.0) * 100.0
        );

        // —— 用例 2：小幅优势（约 5%）→ 仍然不切（放宽有度，不是形同虚设）——
        //
        // ⚠️ 故意不用"刚好卡在门槛下方"的比值：门槛是用户可调的（15% → 10% 调过
        // 一次），写死"门槛 − ε"会让每次调门槛都要改测试。这里用一个明显够不上
        // 任何合理门槛的小优势，于是它对门槛调整免疫。
        let mild = fresh_stats(7.0, 40.0, now);
        let ratio2 = score_of(&mild) / score_of(&cur);
        assert!(
            ratio2 < 1.0 + SWITCH_MARGIN_REL,
            "本用例必须低于门槛：实际 ratio={ratio2:.4}"
        );
        let mut state2 = SwitchState::default();
        let ranked2 = vec![row("mild", &mild, now), row("cur", &cur, now)];
        for round in 0..5 {
            assert_eq!(
                evaluate_switch(
                    Mode::Auto,
                    Phase::Idle,
                    &mut state2,
                    now,
                    Some("cur"),
                    &ranked2
                ),
                None,
                "第 {round} 轮：领先只有 {:.0}% 不该切",
                (ratio2 - 1.0) * 100.0
            );
        }
    }

    /// 手动模式永不切换（哪怕连续十轮都该切）。
    #[test]
    fn manual_mode_never_switches() {
        let mut state = SwitchState::default();
        let now = 1_000_000;
        let cur = fresh_stats(0.5, 300.0, now);
        let jump = fresh_stats(18.0, 20.0, now);
        let ranked = vec![row("jump", &jump, now), row("cur", &cur, now)];
        for _ in 0..10 {
            assert_eq!(
                evaluate_switch(Mode::Manual, Phase::Idle, &mut state, now, Some("cur"), &ranked),
                None
            );
        }
        assert_eq!(state.streak, 0, "手动模式不该累积挑战计数");
    }

    /// **播放中能不切就不切**（用户决策 ②）：数据在流时，哪怕挑战者连续十轮
    /// 大胜也只记着——`pinned` 不动，等不推进/空闲/下次开播再落。
    #[test]
    fn streaming_phase_never_switches_but_keeps_counting() {
        let mut state = SwitchState::default();
        let now = 1_000_000;
        let cur = fresh_stats(0.5, 300.0, now);
        let jump = fresh_stats(18.0, 20.0, now);
        let ranked = vec![row("jump", &jump, now), row("cur", &cur, now)];
        for _ in 0..10 {
            assert_eq!(
                evaluate_switch(
                    Mode::Auto,
                    Phase::Streaming,
                    &mut state,
                    now,
                    Some("cur"),
                    &ranked
                ),
                None,
                "播放中不做优化性切换（故障恢复由既有自愈链负责，与本函数无关）"
            );
        }
        assert!(
            state.streak >= CONFIRM_ROUNDS,
            "播放中仍要继续计数，这样一暂停/空闲就能立刻生效：{}",
            state.streak
        );
        // 同一份排名，换成"不推进"阶段 → 条件早已成立，立刻切
        assert_eq!(
            evaluate_switch(
                Mode::Auto,
                Phase::Holding,
                &mut state,
                now,
                Some("cur"),
                &ranked
            ),
            Some("jump".to_string())
        );
    }

    /// 阶段判定（纯函数）：无源 = Idle；数据在流 = Streaming；静默超 10s = Holding。
    #[test]
    fn phase_classification_matches_probe_policy() {
        assert_eq!(classify_phase(false, 0.0), Phase::Idle);
        assert_eq!(classify_phase(false, 999.0), Phase::Idle);
        assert_eq!(classify_phase(true, 0.0), Phase::Streaming);
        assert_eq!(classify_phase(true, 5.0), Phase::Streaming);
        // 灰区（5~10s 静默）保守按"还在流"处理：宁可少测一次
        assert_eq!(classify_phase(true, 7.5), Phase::Streaming);
        assert_eq!(classify_phase(true, 10.0), Phase::Holding);
        assert_eq!(classify_phase(true, 3600.0), Phase::Holding);
        // 非有限值绝不 panic，且按"还在流"（保守）
        assert_eq!(classify_phase(true, f64::NAN), Phase::Streaming);
        assert_eq!(classify_phase(true, f64::INFINITY), Phase::Streaming);
    }

    /// 种子探测的门槛：只在新用户/数据过期时触发，且带冷却。
    #[test]
    fn seed_probe_is_gated_by_freshness_and_cooldown() {
        let now = 1_000_000;
        // 数据新鲜 → 不测（省流量）
        let mut e = Engine::default();
        e.stats
            .insert("ali".to_string(), fresh_stats(5.0, 40.0, now));
        assert!(!seed_needed(&e, now), "刚测过的数据不该再测一遍");
        // 数据过期 → 测
        assert!(seed_needed(&e, now + SEED_STALE_MS + 1));
        // 刚做过种子探测 → 冷却期内不测（宿主在详情就绪/开播前会重复调 kick）
        let mut e2 = Engine::default();
        e2.last_seed_ms = now;
        assert!(!seed_needed(&e2, now + 1));
        assert!(seed_needed(&e2, now + SEED_COOLDOWN_MS + 1));
        // 从来没有数据 → 一开始就该测一次
        assert!(seed_needed(&Engine::default(), now));
    }

    /// **种子探测在飞时，后台轮换测量让路**：两者测的是同一件事（"哪条线路更好"），
    /// 同时跑只是双份流量、双份抢带宽。
    #[test]
    fn worker_plan_yields_while_seed_probe_is_inflight() {
        let now = 1_000_000;
        // 默认引擎（从未测过 ⇒ 排名过期）在空闲阶段本来就该探测
        let mut e = Engine::default();
        assert!(
            e.plan(now, cdn::Mode::Auto, Phase::Idle, false, None)
                .is_some(),
            "没有数据时后台轮换测量应当探测"
        );
        // 种子探测在飞 → 让路（本轮不另起探测）
        let mut e2 = Engine::default();
        e2.seed_inflight = true;
        assert!(
            e2.plan(now, cdn::Mode::Auto, Phase::Idle, false, None)
                .is_none(),
            "种子探测在飞时不该再起一轮探测"
        );
    }

    /// 被动样本（播放中读内核填窗吞吐）：没有主动样本时**不采信**（延迟未知会
    /// 让评分虚高），有主动样本时才更新吞吐、且不动延迟。
    #[test]
    fn passive_samples_need_a_real_probe_first() {
        let mut s = LinkStats::default();
        s.observe_passive_bytes_per_sec(9.0 * 1_048_576.0, 1);
        assert_eq!(s.samples, 0, "没有真探测过就不该采信被动样本");
        let mut s = fresh_stats(4.0, 80.0, 1);
        let ttfb_before = s.ttfb_ms;
        s.observe_passive_bytes_per_sec(8.0 * 1_048_576.0, 2);
        assert!(s.mbps > 4.0 && s.mbps < 8.0, "EMA 必须落在两点之间：{}", s.mbps);
        assert_eq!(s.ttfb_ms, ttfb_before, "被动样本量不到延迟，必须保留旧值");
        assert_eq!(s.passive_samples, 1);
        assert_eq!(s.last_ok_ms, 2, "被动样本也要刷新新鲜度（链路刚被测到过）");
    }

    /// **真机事故的回归**：内核 `fill_throughput_bps` 是 **bytes/s**，曾被当成
    /// MB/s 直接写进 `LinkStats.mbps` → 面板显示 `664540.6 MB/s`（≈664 TB/s），
    /// 而且那个值会胜出排名、污染选路。
    ///
    /// 这里同时钉住三件事：① 单位换算（bytes/s → MB/s 只差 1024²，不再差
    /// 1 048 576×）；② 越界值被丢弃（不产生天文数字）；③ 越界值**不可能**
    /// 拿到高分/排进候选链。
    #[test]
    fn passive_sample_unit_is_bytes_per_sec_and_absurd_values_are_dropped() {
        // ① 单位：0.7 MB/s 的链路（700 000 B/s）必须记成 0.67 MB/s 量级。
        // 旧写法（把 bytes/s 当 MB/s）会得到 ≈700 000 MB/s —— 真机截图里那个数。
        let mut s = fresh_stats(1.0, 60.0, 1);
        s.observe_passive_bytes_per_sec(700_000.0, 2);
        assert!(
            s.mbps < 1.0 && s.mbps > 0.6,
            "bytes/s 当 MB/s 用会放大 1048576×，这里必须落在 0.67~1.0 之间：{}",
            s.mbps
        );
        assert!(
            s.mbps < 10.0,
            "绝不允许出现 10⁵ MB/s 量级（旧写法就是这个症状）：{}",
            s.mbps
        );
        // ② 越界值直接丢弃（NaN/0/负/超过 100Gbps）
        let mut s2 = fresh_stats(3.0, 50.0, 1);
        let before = s2.mbps;
        s2.observe_passive_bytes_per_sec(f64::NAN, 2);
        s2.observe_passive_bytes_per_sec(0.0, 2);
        s2.observe_passive_bytes_per_sec(-1.0, 2);
        // 8_000 GB/s 量级 → 越界
        s2.observe_passive_bytes_per_sec(8.0 * 1024.0 * 1024.0 * 1_048_576.0, 2);
        assert_eq!(s2.mbps, before, "越界样本必须被丢弃，不能改写估计");
        assert_eq!(s2.passive_samples, 0);
        // ③ 主动样本同样有闸：天文数字进不来
        let mut s3 = LinkStats::default();
        s3.observe_ok(664_540.6, 28.0, 10.0, "h", 1);
        s3.observe_ok(f64::NAN, 28.0, 10.0, "h", 1);
        assert_eq!(s3.samples, 0, "越界/非有限样本一律丢弃");
        assert!(!s3.usable());
        assert_eq!(score_of(&s3), 0.0);
        // ④ 就算有人绕过 observe_ok 硬塞一个越界值，`usable()`/评分/排名也不认它
        let poisoned = LinkStats {
            mbps: 664_540.6,
            ttfb_ms: 28.0,
            samples: 5,
            last_ok_ms: 1_000,
            ..Default::default()
        };
        assert!(!poisoned.usable(), "越界值必须判为不可用");
        assert_eq!(score_of(&poisoned), 0.0, "污染值不能拿到分数");
        let mut table = HashMap::new();
        table.insert("poisoned".to_string(), poisoned);
        table.insert("sane".to_string(), stats(3.0, 60.0));
        let ranked = rank_all(&table, 1_500);
        assert_eq!(ranked[0].name, "sane", "坏样本绝不能排到正常线路前面");
        assert!(
            !ranked_names(Some("poisoned"), &ranked, 3)
                .iter()
                .any(|n| n == "poisoned"),
            "坏样本也不能进候选链（否则内核会去用它）"
        );
    }

    /// 物理区间判据本身（纯函数）：合理值放行、越界值拒绝。
    #[test]
    fn physically_plausible_bounds_are_explicit() {
        assert!(physically_plausible(0.05), "真实慢链路仍然有效");
        assert!(physically_plausible(3.0));
        assert!(physically_plausible(PHYSICAL_MAX_MBPS));
        assert!(!physically_plausible(0.0));
        assert!(!physically_plausible(-1.0));
        assert!(!physically_plausible(f64::NAN));
        assert!(!physically_plausible(f64::INFINITY));
        assert!(!physically_plausible(PHYSICAL_MAX_MBPS * 2.0));
        assert!(!physically_plausible(664_540.6), "真机截图里那个值");
        assert!(!physically_plausible(1e-9), "噪声级样本");
    }

    /// 展示口径：越界值**不显示数字**（"异常值"），大值换 GB/s，任何速度文本
    /// 都很短（面板行不会被一个超长数字顶出面板）。
    #[test]
    fn speed_text_never_shows_absurd_numbers_and_stays_short() {
        assert_eq!(fmt_mbps(664_540.6), "异常值");
        assert_eq!(fmt_mbps(1.0e9), "异常值");
        assert_eq!(fmt_mbps(2048.0), "2.00 GB/s");
        assert_eq!(fmt_mbps(12.3), "12.3 MB/s");
        assert_eq!(fmt_mbps(0.5), "512 KB/s");
        for v in [
            0.0,
            1e-9,
            0.5,
            12.3,
            1024.0,
            12_500.0,
            1e12,
            f64::NAN,
            f64::INFINITY,
        ] {
            let text = fmt_mbps(v);
            assert!(
                text.chars().count() <= 12,
                "速度文本必须短（面板排版）：{v} → {text}"
            );
        }
    }

    /// host 同源判据（纯函数）：大小写/空白等价，**空值永远不算相同**
    /// （空 = 未知，未知若能算"相同"，跨线路压制就会从这道缝里溜回来）。
    #[test]
    fn host_matching_rules() {
        assert!(host_matches("a.bilivideo.com", "A.biliVideo.com"));
        assert!(host_matches(" a.bilivideo.com ", "a.bilivideo.com"));
        assert!(!host_matches("a.bilivideo.com", "b.bilivideo.com"));
        assert!(!host_matches("", ""));
        assert!(!host_matches("", "a.bilivideo.com"));
        assert!(!host_matches("a.bilivideo.com", "   "));
    }

    /// 冷却期内不切换（但冷却一过、条件仍成立就切）。
    #[test]
    fn cooldown_blocks_then_allows() {
        let mut state = SwitchState {
            last_switch_ms: 1_000_000,
            ..Default::default()
        };
        let t1 = 1_010_000;
        let cur = fresh_stats(4.0, 120.0, t1);
        let jump = fresh_stats(12.0, 25.0, t1);
        let ranked = vec![row("jump", &jump, t1), row("cur", &cur, t1)];
        // 两轮都在冷却期内 → 不切
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, t1, Some("cur"), &ranked),
            None
        );
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, t1, Some("cur"), &ranked),
            None
        );
        // 冷却过后（>120s）条件仍成立 → 切
        let later = 1_000_000 + SWITCH_COOLDOWN_MS + 1;
        let cur2 = fresh_stats(4.0, 120.0, later);
        let jump2 = fresh_stats(12.0, 25.0, later);
        let ranked2 = vec![row("jump", &jump2, later), row("cur", &cur2, later)];
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, later, Some("cur"), &ranked2),
            Some("jump".to_string())
        );
    }

    /// 当前线路样本过期 → 不切换（"没测到"不等于"测出来很差"）。
    #[test]
    fn stale_incumbent_blocks_switch() {
        let mut state = SwitchState::default();
        let now = 10_000_000;
        let mut cur = stats(4.0, 120.0);
        cur.last_ok_ms = now - STATS_FRESH_MS - 1_000;
        let jump = stats(12.0, 25.0);
        let ranked = vec![row("jump", &jump, now), row("cur", &cur, now)];
        for _ in 0..5 {
            assert_eq!(
                evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, Some("cur"), &ranked),
                None
            );
        }
    }

    /// 首次选定：没有"当前线路"可比，直接采用第 1 名（不必等两轮）。
    #[test]
    fn first_pick_takes_leader_immediately() {
        let mut state = SwitchState::default();
        let now = 1_000_000;
        let a = stats(3.0, 60.0);
        let b = stats(9.0, 30.0);
        let ranked = vec![row("b", &b, now), row("a", &a, now)];
        assert_eq!(
            evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, None, &ranked),
            Some("b".to_string())
        );
        // 没有任何可用数据时绝不乱选
        let empty: Vec<RankedRow> = vec![];
        assert_eq!(evaluate_switch(Mode::Auto, Phase::Idle, &mut state, now, None, &empty), None);
    }

    // ---- 候选名单 ----

    /// 名单：选中的排第一，官方直链保底，未测过的线路不进名单。
    #[test]
    fn ranked_names_keeps_official_fallback_and_drops_unmeasured() {
        let now = 1_000_000;
        let mut table = HashMap::new();
        table.insert("ali".to_string(), stats(9.0, 40.0));
        table.insert("hw".to_string(), stats(7.0, 60.0));
        table.insert("cos".to_string(), stats(5.0, 90.0));
        table.insert("unmeasured".to_string(), LinkStats::default());
        let ranked = rank_all(&table, now);
        let names = ranked_names(Some("hw"), &ranked, 3);
        assert_eq!(names[0], "hw", "选中的线路必须排第一");
        assert!(names.contains(&"default".to_string()), "官方直链必须保底");
        assert!(!names.contains(&"unmeasured".to_string()), "没测过的不进候选链");
        assert_eq!(names.len(), 3, "候选数不超过 MAX_CDN");
        // 完全没有数据 → 退回官方直链（不瞎挑）
        assert_eq!(ranked_names(None, &[], 3), vec!["default".to_string()]);
    }

    /// 排序必须确定：分数相同按吞吐、再按名字，两次排序结果一致。
    #[test]
    fn ranking_is_deterministic() {
        let now = 1_000_000;
        let mut table = HashMap::new();
        table.insert("b".to_string(), stats(4.0, 50.0));
        table.insert("a".to_string(), stats(4.0, 50.0));
        table.insert("c".to_string(), stats(4.0, 50.0));
        let r1: Vec<String> = rank_all(&table, now).into_iter().map(|r| r.name).collect();
        let r2: Vec<String> = rank_all(&table, now).into_iter().map(|r| r.name).collect();
        assert_eq!(r1, r2);
        assert_eq!(r1, vec!["a", "b", "c"]);
    }

    // ---- 滚动估计 ----

    /// EMA：向样本靠拢、且拒绝非有限样本（NaN 不能污染估计）。
    #[test]
    fn ema_moves_toward_sample_and_rejects_non_finite() {
        let mut s = LinkStats::default();
        s.observe_ok(10.0, 30.0, 10.0, "h", 1);
        assert_eq!(s.mbps, 10.0, "首个样本直接采用");
        s.observe_ok(2.0, 300.0, 100.0, "h", 2);
        assert!(s.mbps < 10.0 && s.mbps > 2.0, "必须落在两点之间：{}", s.mbps);
        assert_eq!(s.samples, 2);
        s.observe_ok(f64::NAN, 30.0, 10.0, "h", 3);
        s.observe_ok(5.0, f64::INFINITY, 10.0, "h", 3);
        assert_eq!(s.samples, 2, "非有限样本必须被丢弃");
        assert!(s.mbps.is_finite() && s.ttfb_ms.is_finite());
    }

    /// 时间换算与展示口径（单位不能漂）。
    #[test]
    fn display_units_are_stable() {
        assert_eq!(fmt_mbps(0.5), "512 KB/s");
        assert_eq!(fmt_mbps(12.34), "12.3 MB/s");
        assert_eq!(fmt_mbps(0.0), "未知");
        assert_eq!(fmt_ms(28.4), "28ms");
        assert_eq!(fmt_ms(1500.0), "1.50s");
        let text = score_formula_text();
        assert!(text.contains("0.65"), "面板必须能解释评分怎么来的：{text}");
        // 供给事实的出口单位 = bits/s（2 MB/s → 16.78 Mbps）
        assert!((mbps_to_bps(2.0) - 16_777_216.0).abs() < 1.0);
        assert_eq!(mbps_to_bps(0.0), 0.0);
    }

    /// 供给快照：两个来源取小（保守）；都没有 → `None`（未知）。
    #[test]
    fn supply_snapshot_takes_conservative_min_and_none_means_unknown() {
        let probe = SupplySnapshot {
            probe_bps: Some(40_000_000.0),
            kernel_fill_bps: Some(12_000_000.0),
            ..Default::default()
        };
        assert_eq!(probe.estimate_bps(), Some(12_000_000.0), "必须取较小者");
        let unknown = SupplySnapshot::default();
        assert_eq!(unknown.estimate_bps(), None, "未知必须是 None，不是 0/无限");
        assert!(!unknown.known);
        let only_probe = SupplySnapshot {
            probe_bps: Some(8_000_000.0),
            ..Default::default()
        };
        assert_eq!(only_probe.estimate_bps(), Some(8_000_000.0));
    }

    /// **面板文本**：标签与"真实测量值"必须出现在行里，且**能解释评分怎么来的**。
    ///
    /// 这条测试同时是"用户会看到什么"的规格：行文本若被改动（比如把评分口径
    /// 那一行删掉），这里会失败——展示是用户诉求里明确要求的部分，不能悄悄退化。
    #[test]
    fn panel_rows_show_measured_values_not_config_echo() {
        let now = 1_000_000;
        let mut table = HashMap::new();
        let best = LinkStats {
            host: "upos-sz-mirror08c.bilivideo.com".to_string(),
            ..fresh_stats(12.3, 28.0, now)
        };
        let second = LinkStats {
            host: "upos-sz-mirrorali.bilivideo.com".to_string(),
            ..fresh_stats(9.1, 61.0, now)
        };
        table.insert("node:upos-sz-mirror08c.bilivideo.com".to_string(), best);
        table.insert("ali".to_string(), second);
        let ranked = rank_all(&table, now);
        let rows = panel_rows_for(
            Mode::Auto,
            Some("node:upos-sz-mirror08c.bilivideo.com"),
            "保持当前线路（换线需连续 2 次领先 15%）",
            &ranked,
            &["default".to_string()],
        );
        // 人工核对面板文案用：
        // `cargo test --bin bili-rs panel_rows -- --nocapture`
        println!("--- 诊断浮窗（自适应）---");
        for (k, v) in &rows {
            println!("{k:<18}{v}");
        }
        let get = |k: &str| {
            rows.iter()
                .find(|(label, _)| label == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        assert_eq!(
            get("自适应选路"),
            "已评估 2 条线路 · 当前 第 1 名 · 领先第 2 名 9%"
        );
        assert_eq!(
            get("当前线路"),
            "upos-sz-mirror08c.bilivideo.com · 12.3 MB/s · 延迟 28ms · 评分 0.95"
        );
        assert!(
            get("备选 1").starts_with("upos-sz-mirrorali.bilivideo.com · 9.1 MB/s · 延迟 61ms · 评分 "),
            "备选行必须带真实测量值：{}",
            get("备选 1")
        );
        assert!(get("评分口径").contains("0.65×吞吐"));
        assert!(
            get("探测流量").contains("播放中不主动探测"),
            "面板必须如实说明探测时机：{}",
            get("探测流量")
        );
        // 手动模式：给出当前线路与"实测更优"（用户可能想换）
        let rows = panel_rows_for(
            Mode::Manual,
            None,
            "手动指定：不自动切换",
            &ranked,
            &["ali".to_string()],
        );
        println!("--- 诊断浮窗（手动）---");
        for (k, v) in &rows {
            println!("{k:<18}{v}");
        }
        println!("--- 设置页（自适应模式的只读说明）---");
        println!("探测时机：{}", probe_policy_text());
        println!("--- 诊断浮层「选路方式」交互行（两种模式各一行）---");
        for m in [crate::api::cdn::Mode::Auto, crate::api::cdn::Mode::Manual] {
            println!("选路方式    {}（当前）    [{}]", m.label(), m.switch_action_label());
            println!("            {}", m.explain());
        }
        println!("--- 诊断浮窗「供给口径（统一）」行（真实取值随运行时变化）---");
        println!("{}", supply_line());
        let get = |k: &str| {
            rows.iter()
                .find(|(label, _)| label == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        assert_eq!(get("选路方式"), "手动指定（不自动切换）");
        assert!(get("手动线路").starts_with("upos-sz-mirrorali.bilivideo.com · 9.1 MB/s"));
        assert!(get("实测更优").contains("当前未选用"));
    }
}
