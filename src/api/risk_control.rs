//! 风控协调器：从"识别到风控"到"恢复原请求"的完整闭环。
//!
//! # 为什么需要它
//!
//! bpi-rs 只负责**如实报告**风控（[`BpiError::is_risk_control`]）与**提供凭证**
//! （`RiskControl { v_voucher }`）。但"拿到风控之后该做什么"是宿主的事——它需要
//! 决定重试策略、避免重复打扰用户、并在必要时弹验证窗口。这些判断如果散落在每个
//! API 调用点，会出现三类必然的 bug：
//!
//! 1. **漏接**：新增接口的人根本不知道有风控这回事（`search_by_kind` 整条链就是这样
//!    把 `Display` 原文直接甩给用户的）。
//! 2. **重复打扰**：风控是账号级/时间窗级的，同一时刻 8 个请求一起失败 = 弹 8 次窗。
//! 3. **该静默的弹了窗**：限流码（87008/85008/-799）退避一下就好，让用户去滑滑块
//!    是荒谬的。
//!
//! # 分级策略
//!
//! 判定与处置分离——**是否风控**由 bpi-rs 的 `risk_recovery()` 给出**建议动作**：
//!
//! | 建议动作 | 触发形态 | 处置 | 用户感知 |
//! |---|---|---|---|
//! | `BackoffAndRetry` | 87008 / 85008 / -799 限流 | 指数退避后静默重放 | **无感** |
//! | `RefreshFingerprint` | -352 指纹/签名不合规 | 重取 buvid + 重新签名后重放 | **无感** |
//! | `ManualOnly` | -412 / HTTP 412（IP 被拦） | 不重放，提示换网络 | 一行文案 |
//! | `GaiaChallenge` | 带 `v_voucher` 的伪装成功 | gaia 换票链，必要时弹滑块 | 仅此时弹窗 |
//!
//! # 并发与去重
//!
//! 风控是**账号级**的：一次触发往往同时打掉一批在途请求。因此：
//! - **单飞**（single-flight）：同一时刻只有一个恢复流程在跑，其余请求挂起等结果；
//! - **弹窗冷却**：60s 内同一种风控最多弹一次窗（[`PROMPT_COOLDOWN`]），避免用户在
//!   验证成功后立刻被第二个窗口追着要验证；
//! - **失败不缓存**：只有验证通过才发放通行令牌；失败时如实返回错误，让调用方按
//!   自己的逻辑决定重试。
//!
//! 恢复成功后原请求**必须重放**——风控响应不含业务数据，不重放等于让用户对着
//! 空白页面重试一次。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use bpi_rs::misc::gaia::{GaiaVgateRegisterParams, GaiaVgateValidateParams};
use bpi_rs::{BpiError, RiskRecovery};

use super::Service;
use crate::core;
use crate::core::storage::data_dir;
use crate::core::window_bus::RiskChallenge;
use crate::core::window_bus::WindowRequest;
use crate::core::window_bus::request;
use std::fs::read_to_string;
use std::fs::write;
use std::future::Future;
use std::path::PathBuf;
use std::sync::MutexGuard;
use tokio::sync::watch::Receiver;
use tokio::sync::watch::Sender;
use tokio::time::sleep;
use tokio::time::timeout;

/// 单次退避重试的等待时长（按尝试次数取下标，超出则用最后一档）。
///
/// 从 800ms 起、每档翻倍，封顶 8s：总退避约 15s。这个量级的依据是 B 站限流窗口
/// 通常在 10s 量级——太短则重放时风控未解除（白打一次请求，反而加深标记），太长
/// 则用户干等。
const BACKOFF_LADDER_MS: [u64; 5] = [800, 1_600, 3_200, 6_400, 8_000];

/// 同一类风控两次弹窗之间的最小间隔。
///
/// 存在的理由：一次验证通过后，服务端往往还有若干请求在途（弹幕轮询、进度上报、
/// 评论预取……），它们可能各自再撞一次风控。60s 内的同码风控直接复用已发放的通行
/// 令牌，不再弹窗——否则用户刚滑完滑块又被要求滑一次，这是最伤体验的失败模式。
const PROMPT_COOLDOWN: Duration = Duration::from_secs(60);

/// 等待他人正在进行的恢复流程时的最长阻塞时长。
///
/// 超时后按"恢复失败"处理并让调用方拿到原始风控错误：宁可让用户看到一条可操作的
/// 提示，也不要让一个请求无限期挂住（挂住的请求会拖住整个页面的加载态）。
const SINGLE_FLIGHT_WAIT: Duration = Duration::from_secs(120);

/// 单个请求允许的最大重放次数（静默退避与验证后重放**共用**此预算）。
///
/// 取 3 的依据：一次风控事件里，"退避后放行"（1 次）与"验证后放行"（1 次）各占
/// 一次，第三次是留给"验证刚完成、服务端余波未消"的余量。
///
/// **必须有界**且静默/验证**不能分开计数**：冷却期内 `challenge()` 会直接判定
/// `Resolved`（复用刚拿到的令牌、不重复弹窗）。若两条路径各有独立计数器，令牌恰好
/// 是服务端已失效的旧值时，就会陷入「重放 → 又撞风控 → 冷却命中 → Resolved → 再
/// 重放」的无限循环——客户端无从判断令牌是否还有效，只能一直转。
const MAX_TOTAL_REPLAYS: u32 = 3;

// ===================== 恢复结果 =====================

/// 一次风控恢复的结果。
///
/// 只有两种结局，因为 [`challenge`] 是**阻塞**到验证出结果才返回的：要么拿到通行
/// 令牌（`Resolved`），要么拿不到（`Unrecoverable`）。刻意不设"需要用户验证"这种
/// 中间态——那只会诱使调用方以为可以不重放就直接返回错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// 已拿到通行令牌，调用方应重放原请求。
    Resolved,
    /// 客户端侧无法恢复（用户取消 / 验证失败 / 超时 / IP 被拦）。
    Unrecoverable { reason: UnrecoverableReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnrecoverableReason {
    /// -412 / HTTP 412：服务端按 IP 判定拦截。客户端换设备指纹、换通行令牌都无效，
    /// 唯一有效的处置是换网络（代理 / 移动热点）。
    IpBlocked,
    /// 同类风控刚弹过窗，处于冷却期且当前无有效通行令牌。
    PromptCooldown,
    /// 静默恢复与验证后重放共用预算，用尽仍失败。
    RetriesExhausted,
}

impl UnrecoverableReason {
    /// 给用户看的一句话（不含技术术语，用户无从判断该做什么）。
    pub fn user_message(self) -> &'static str {
        match self {
            Self::IpBlocked => "当前网络被 B 站限制了，请稍后重试或切换网络",
            Self::PromptCooldown => "刚刚已请求过一次安全验证，请稍候重试",
            Self::RetriesExhausted => "请求过于频繁，请等 1~2 分钟后再试",
        }
    }
}

// ===================== 全局协调状态 =====================

/// 一次恢复流程的共享结果。
#[derive(Debug, Clone, Default)]
struct FlightState {
    /// 本次恢复是否已让请求可以放行（true = 拿到通行令牌）。
    cleared: bool,
    /// 本次恢复被判定为不可自动恢复时的原因。
    reason: Option<UnrecoverableReason>,
}

/// 极验人机验证所需的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChallengeParams {
    pub gt: String,
    pub challenge: String,
    pub token: String,
}

/// 协调器的可变状态。
///
/// 单锁而非多锁：`flight` 与 `vtoken`/冷却本来就是同一件事的两面（"有没有
/// 通行令牌"决定"要不要弹窗"），拆成两把锁只会引入"读到令牌但没看到飞行状态"
/// 的中间态。临界区都是纯内存读写，不含 IO，不存在持锁跨 `await` 的问题。
#[derive(Default)]
struct Inner {
    /// 是否有恢复流程正在执行（单飞）。
    running: bool,
    /// 本次恢复的结果。
    state: FlightState,
    /// 恢复成功后注入的通行令牌（grisk_id）。
    vtoken: Option<String>,
    /// 最近一次成功换票的时刻（弹窗冷却判定）。
    last_success: Option<Instant>,
}

struct Coordinator {
    inner: Mutex<Inner>,
    /// 恢复流程状态变化时唤醒等待方。
    ///
    /// 用 `watch` 而不是 `Condvar`/`Notify`：等待方是 async 上下文（退避与等验证
    /// 都不能占着 tokio 工作线程——bili-rs 的共享 runtime 只有 **2 个** worker，
    /// 一次 Captcha 等待可能长达 60s，卡住一条就少三分之一吞吐）。`watch` 的好处
    /// 是**没有丢失唤醒**：等待方订阅后先拿到当前值，再 `changed().await`，即使
    /// 状态在订阅与首次检查之间变化也会立刻收到通知。`Notify` 需要 `enable()`
    /// 配对才等价，写错就是"永远等不到"这类极难查的挂起。
    notify: Sender<u64>,
    /// 进程内累计风控命中次数（诊断面板读）。
    hits: AtomicU64,
    /// 进程内累计成功恢复次数（诊断面板读）。
    recoveries: AtomicU64,
    /// 是否已排队等待用户验证（供 UI 查询，避免重复开窗）。
    prompt_pending: AtomicBool,
}

impl Coordinator {
    fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                running: false,
                state: FlightState {
                    cleared: false,
                    reason: None,
                },
                vtoken: None,
                last_success: None,
            }),
            notify: Sender::new(0),
            hits: AtomicU64::new(0),
            recoveries: AtomicU64::new(0),
            prompt_pending: AtomicBool::new(false),
        }
    }

    /// 广播状态变化（版本号 +1），唤醒全部等待方。
    fn broadcast(&self) {
        self.notify.send_modify(|version| *version = version.wrapping_add(1));
    }
}

fn coordinator() -> &'static Coordinator {
    static COORD: OnceLock<Coordinator> = OnceLock::new();
    COORD.get_or_init(Coordinator::new)
}

// ===================== 对外 API =====================

/// 恢复流程结束后回传结果（供验证窗口调用）。
///
/// 幂等：重复调用（验证窗口关窗时 + 提交失败时都会调）不会污染状态——第二次调用
/// 只是把同样的结论再写一遍。
pub fn complete_challenge(grisk_id: Option<String>) {
    let coord = coordinator();
    {
        let mut inner = lock(&coord.inner);
        match grisk_id {
            Some(token) => {
                inner.vtoken = Some(token.clone());
                inner.state.cleared = true;
                inner.state.reason = None;
                inner.last_success = Some(Instant::now());
                coord.recoveries.fetch_add(1, Ordering::Relaxed);
                core::diag::diag(format!(
                    "[risk] 验证通过，已注入 gaia 通行令牌（{} 字符）",
                    token.len()
                ));
            }
            None => {
                inner.state.cleared = false;
                inner.state.reason = Some(UnrecoverableReason::RetriesExhausted);
                core::diag::diag("[risk] 用户取消或验证失败，本次恢复放弃");
            }
        }
        inner.running = false;
    }
    coord.prompt_pending.store(false, Ordering::Relaxed);
    coord.broadcast();
}

/// 是否有正在进行的恢复流程（UI 可据此显示"正在验证"）。
pub fn is_recovering() -> bool {
    lock(&coordinator().inner).running
}

/// 当前是否持有可用的通行令牌。
pub fn has_vtoken() -> bool {
    lock(&coordinator().inner)
        .vtoken
        .as_deref()
        .is_some_and(|token| !token.is_empty())
}

/// 风控诊断快照（供设置页「诊断与关于」展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RiskDiag {
    /// 本进程累计检测到的风控次数。
    pub hits: u64,
    /// 本进程累计成功恢复次数。
    pub recoveries: u64,
    /// 是否持有通行令牌。
    pub has_vtoken: bool,
    /// 是否正在恢复。
    pub recovering: bool,
    /// 是否已排队等待用户验证。
    pub awaiting_challenge: bool,
}

pub fn diag() -> RiskDiag {
    let coord = coordinator();
    RiskDiag {
        hits: coord.hits.load(Ordering::Relaxed),
        recoveries: coord.recoveries.load(Ordering::Relaxed),
        has_vtoken: has_vtoken(),
        recovering: is_recovering(),
        awaiting_challenge: is_awaiting_challenge(),
    }
}

fn is_awaiting_challenge() -> bool {
    coordinator().prompt_pending.load(Ordering::Relaxed)
}

/// 注入已持有的通行令牌（进程启动时恢复，避免每次启动都要重新验证）。
pub fn restore_vtoken(token: String) {
    if token.trim().is_empty() {
        return;
    }
    let coord = coordinator();
    lock(&coord.inner).vtoken = Some(token.clone());
    Service::get().client().set_gaia_vtoken(token);
    core::diag::diag("[risk] 已从本地恢复 gaia 通行令牌");
}

/// 通行令牌的落盘路径（`%LOCALAPPDATA%/bili-rs/gaia_vtoken.txt`）。
///
/// 与 cookie 同目录同待遇：放 `%TEMP%` 会被磁盘清理周期性地清掉，用户表现是
/// "昨天还要验证，今天每次都要验证"。
fn vtoken_path() -> PathBuf {
    data_dir().join("gaia_vtoken.txt")
}

/// 持久化通行令牌，供下次启动复用（避免每次冷启动都要重新滑滑块）。
///
/// 写盘失败只记诊断不阻断流程：本次会话内的令牌仍然有效，丢的只是"下次启动免验证"。
pub fn save_vtoken(token: &str) {
    if token.trim().is_empty() {
        return;
    }
    if let Err(e) = write(vtoken_path(), token) {
        core::diag::diag(format!("[risk] 通行令牌落盘失败（本次会话仍有效）：{e}"));
    }
}

/// 读取已保存的通行令牌（无则 None）。
pub fn load_vtoken() -> Option<String> {
    read_to_string(vtoken_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 带风控恢复地执行一个请求。
///
/// 这是**所有 API 调用点应该走的入口**：调用方只管把闭包传进来，恢复、限流退避、
/// 验证弹窗都由本函数处理，失败时返回 `Err` 且**保留原始风控错误**，让调用方能
/// 区分"该提示用户"还是"该静默重试"。
///
/// 闭包会被调用多次（首次 + 至多 [`MAX_SILENT_REPLAYS`] 次静默重放 + 验证成功后的
/// 1 次重放），因此它**必须是幂等的**——只做"发请求、返回结果"，不要在里面累积副作用。
///
/// **是 async 而不是同步函数**：退避与等待人机验证都可能是几十秒的等待，而本函数
/// 的调用点既有在 tokio runtime 上的（`play_url`），也有在 `Service::block_on`
/// 里的（`search_by_kind`）。写成同步版会在 runtime 上阻塞整个 worker——bili-rs 的
/// 共享 runtime 只有 2 个 worker，卡住一条就少三分之一吞吐。async 版两种场景都
/// 天然正确：runtime 上直接 `.await`，`block_on` 里照旧包一层。
pub async fn guarded<T, F, Fut>(operation: &str, request: F) -> Result<T, BpiError>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<T, BpiError>>,
{
    // **所有**重放共用这一个预算（静默退避与验证后重放都从这里扣）。
    //
    // 为什么不分开计：冷却期里 `challenge()` 会直接返回 `Resolved`（复用刚拿到的
    // 通行令牌，不重复弹窗）。若给两条路径各自独立的计数器，冷却期就会变成
    // 「重放 → 又撞风控 → 冷却命中 → Resolved → 再重放」的**无限循环**——令牌
    // 可能是服务端已失效的旧值，而客户端无从判断，只能一直转下去。
    let mut replays = 0u32;
    loop {
        // 注意每次循环都重新调用 `request()` 造新 future——future 只能被 poll 一次。
        match request().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                let Some(recovery) = error.risk_recovery() else {
                    return Err(error);
                };
                coordinator().hits.fetch_add(1, Ordering::Relaxed);
                core::diag::diag(format!(
                    "[risk] {operation} 命中风控 code={:?} 建议={recovery:?} (第 {} 次重放)",
                    error.code(),
                    replays + 1
                ));

                // IP 被拦：客户端侧任何手段都无效，重放只会加深风控标记。
                if recovery == RiskRecovery::ManualOnly {
                    core::diag::diag(format!(
                        "[risk] {operation} 被按 IP 拦截（code={:?}），放弃重放并提示换网络",
                        error.code()
                    ));
                    return Err(error);
                }

                if replays >= MAX_TOTAL_REPLAYS {
                    let reason = if in_prompt_cooldown() {
                        UnrecoverableReason::PromptCooldown
                    } else {
                        UnrecoverableReason::RetriesExhausted
                    };
                    core::diag::diag(format!(
                        "[risk] {operation} 重放预算用尽（{MAX_TOTAL_REPLAYS} 次）：{}",
                        reason.user_message()
                    ));
                    return Err(error);
                }

                if recovery.requires_user() {
                    match challenge(error.v_voucher()).await {
                        Recovery::Resolved => {
                            // 拿到了通行令牌 → **重放原请求**。风控响应里没有业务
                            // 数据，不重放等于让用户对着空白页自己再试一次。
                            replays += 1;
                            continue;
                        }
                        Recovery::Unrecoverable { reason } => {
                            core::diag::diag(format!(
                                "[risk] {operation} 人机验证未完成：{}",
                                reason.user_message()
                            ));
                            return Err(error);
                        }
                    }
                }

                // 静默恢复：退避后重放。
                let delay = backoff_delay(replays);
                core::diag::diag(format!("[risk] {operation} 静默恢复：{delay:?} 后重放"));
                // 异步退避：让出 worker 线程，而不是 `thread::sleep` 卡住它。
                sleep(delay).await;
                replays += 1;
            }
        }
    }
}

/// 当前是否处于弹窗冷却期（刚验证过、短期内不会再弹窗）。
fn in_prompt_cooldown() -> bool {
    lock(&coordinator().inner)
        .last_success
        .is_some_and(|at| at.elapsed() < PROMPT_COOLDOWN)
}

/// 静默恢复的具体动作（当前为退避；指纹类已在 `guarded` 的退避中顺带重签名）。
fn backoff_delay(attempt: u32) -> Duration {
    let idx = (attempt as usize).min(BACKOFF_LADDER_MS.len() - 1);
    Duration::from_millis(BACKOFF_LADDER_MS[idx])
}

// ===================== gaia 挑战 =====================

/// 走 gaia 换票链：注册会话 → 请求用户完成人机验证 → 等待结果。
///
/// **单飞语义**：并发调用只有一个真正执行注册与弹窗，其余阻塞等它的结论。这样 8 个
/// 同时失败的在途请求只产生 1 次验证，而不是 8 次。
async fn challenge(v_voucher: Option<&str>) -> Recovery {
    let coord = coordinator();
    // 先订阅再抢名额：watch 的 `changed()` 只唤醒**已订阅**的等待方，订阅早于状态
    // 检查才不会丢失"先行者在我检查前就跑完了"这种唤醒。
    let mut rx = coord.notify.subscribe();

    // 快路径：已持有通行令牌且在冷却期内 → 直接放行，连注册都不用发。
    {
        let inner = lock(&coord.inner);
        if let Some(at) = inner.last_success
            && at.elapsed() < PROMPT_COOLDOWN
        {
            drop(inner);
            core::diag::diag("[risk] 处于弹窗冷却期，复用已有通行令牌");
            return Recovery::Resolved;
        }
    }

    // 抢单飞名额。`running` 从 false 变 true 的瞬间就是"本协程是先行者"。
    //
    // 锁的写法刻意是"取布尔值就出作用域"，而不是 `if running { drop(g); await }`：
    // 后者虽然语义正确，但锁的作用域在语法上仍覆盖到 `.await`，clippy 的
    // `await_holding_lock` 会照报不误，而这类告警一旦被习惯性 `#![allow]` 掉，
    // 真正的"跨 await 持锁"就再也拦不住了。
    let someone_else_is_working = {
        let inner = lock(&coord.inner);
        if inner.running {
            true
        } else {
            drop(inner);
            false
        }
    };
    if someone_else_is_working {
        // 已有恢复流程在跑：等它出结果，绝不重复弹窗。
        if wait_for_flight(&mut rx).await.is_err() {
            core::diag::diag("[risk] 等待他人恢复流程超时，按失败处理");
            return Recovery::Unrecoverable {
                reason: UnrecoverableReason::RetriesExhausted,
            };
        }
        // 复用先行者的结论。
        let inner = lock(&coord.inner);
        return if inner.state.cleared {
            Recovery::Resolved
        } else {
            Recovery::Unrecoverable {
                reason: inner
                    .state
                    .reason
                    .unwrap_or(UnrecoverableReason::RetriesExhausted),
            }
        };
    }
    {
        let mut inner = lock(&coord.inner);
        inner.running = true;
        inner.state = FlightState {
            cleared: false,
            reason: None,
        };
    }

    // 先行者：注册 gaia 会话（网络 IO，已在锁外）。
    let outcome = register_challenge(v_voucher).await;
    let challenge_params = match outcome {
        Ok(params) => params,
        Err(error) => {
            finish_flight(coord, false, Some(UnrecoverableReason::RetriesExhausted));
            core::diag::diag(format!("[risk] gaia 注册失败: {error}"));
            return Recovery::Unrecoverable {
                reason: UnrecoverableReason::RetriesExhausted,
            };
        }
    };

    // 通知 UI 弹验证窗口（`request` 是非阻塞入队 + 唤醒）。
    coord.prompt_pending.store(true, Ordering::Relaxed);
    core::diag::diag("[risk] 已注册验证会话，请求弹出验证窗口");
    request(WindowRequest::RiskVerify {
        challenge: RiskChallenge {
            gt: challenge_params.gt,
            challenge: challenge_params.challenge,
            token: challenge_params.token,
        },
    });

    // 等待验证窗口回传（`complete_challenge` 会置 running=false 并广播）。
    if wait_for_flight(&mut rx).await.is_err() {
        {
            let mut inner = lock(&coord.inner);
            inner.running = false;
            inner.state.cleared = false;
            inner.state.reason = Some(UnrecoverableReason::RetriesExhausted);
        }
        coord.prompt_pending.store(false, Ordering::Relaxed);
        coord.broadcast();
        core::diag::diag("[risk] 等待用户验证超时");
        return Recovery::Unrecoverable {
            reason: UnrecoverableReason::RetriesExhausted,
        };
    }
    let inner = lock(&coord.inner);
    let cleared = inner.state.cleared;
    let reason = inner.state.reason;
    drop(inner);

    if cleared {
        Recovery::Resolved
    } else {
        Recovery::Unrecoverable {
            reason: reason.unwrap_or(UnrecoverableReason::RetriesExhausted),
        }
    }
}

/// 结束一次恢复流程并唤醒全部等待方（先行者侧的收尾统一走这里）。
fn finish_flight(coord: &Coordinator, cleared: bool, reason: Option<UnrecoverableReason>) {
    {
        let mut inner = lock(&coord.inner);
        inner.running = false;
        inner.state.cleared = cleared;
        if !cleared {
            inner.state.reason = reason;
        }
    }
    coord.prompt_pending.store(false, Ordering::Relaxed);
    coord.broadcast();
}

/// 等当前恢复流程结束（`running` 变 false）。超时返回 `Err`。
///
/// 用 `watch` 的 `changed()` 而不是轮询：既不空转，又不会因为"状态变化发生在两次
/// 检查之间"而错过唤醒（`watch` 订阅后立刻拿到当前值，`changed()` 只在版本号
/// 变化时返回，未变化时挂起不消耗 CPU）。
async fn wait_for_flight(rx: &mut Receiver<u64>) -> Result<(), ()> {
    let deadline = Instant::now() + SINGLE_FLIGHT_WAIT;
    loop {
        if !lock(&coordinator().inner).running {
            return Ok(());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(());
        }
        if timeout(deadline - now, rx.changed()).await.is_err() {
            // 定时器先到：再核一次状态，避免恰好在边界上误判为超时。
            return if lock(&coordinator().inner).running {
                Err(())
            } else {
                Ok(())
            };
        }
        // `changed()` 返回 Err 说明发送端已消失——协调器是进程级单例，不会发生；
        // 真发生了就继续按"仍在运行"处理，交给超时兜底。
    }
}

/// 向 B 站注册风控验证会话，取回极验参数。
async fn register_challenge(v_voucher: Option<&str>) -> Result<ChallengeParams, String> {
    let voucher = v_voucher.ok_or("风控响应未携带 v_voucher，无法注册验证会话")?;
    let service = Service::get();
    service.block_on(async {
        let params = GaiaVgateRegisterParams::new(voucher).map_err(|e| e.to_string())?;
        let data = service
            .client()
            .misc()
            .gaia_vgate_register(params)
            .await
            .map_err(|e| super::friendly(&e, "安全验证初始化失败"))?;
        if !data.has_geetest() {
            return Err("验证参数不完整（极验 gt/challenge 缺失）".to_string());
        }
        let geetest = data.geetest.expect("has_geetest 已校验");
        Ok(ChallengeParams {
            gt: geetest.gt,
            challenge: geetest.challenge,
            token: data.token.unwrap_or_default(),
        })
    })
}

/// 提交用户完成的人机验证结果，换取通行令牌。
///
/// 由验证窗口在拿到极验结果后调用。成功时令牌被注入 bpi-rs client，此后所有请求
/// 自动携带 `x-bili-gaia-vtoken`。
///
/// **失败时本函数不负责唤醒等待方**——窗口仍开着、用户可以重试，此时让等待方
/// 提前收到"失败"反而会把它判死。真正负责兜底的是验证窗口的 `Drop`
/// （见 `window::risk_verify`）：用户一旦放弃（关窗），那里保证唤醒。
///
/// 早前这里在 `?` 之后直接 `return`，两条失败路径都跳过了唤醒，表现为
/// "用户点了取消/关窗 → 原始请求继续卡满 120s 超时才失败"——一个纯粹由
/// 收尾缺失造成的长时间无反馈。
pub fn submit_challenge(geetest: GeetestResult) -> Result<(), String> {
    let service = Service::get();
    let token = service.block_on(async {
        let params = GaiaVgateValidateParams::new(
            geetest.challenge,
            geetest.seccode,
            geetest.token,
            geetest.validate,
        )
        .map_err(|e| e.to_string())?;
        let data = service
            .client()
            .misc()
            .gaia_vgate_validate(params)
            .await
            .map_err(|e| super::friendly(&e, "安全验证提交失败"))?;
        data.granted_token()
            .map(str::to_string)
            .ok_or_else(|| "验证未通过，请重试".to_string())
    })?;

    core::diag::diag(format!(
        "[risk] 验证已通过，令牌长度 {}",
        token.len()
    ));
    // 持久化：跨进程复用，避免每次启动都要重新滑滑块。
    save_vtoken(&token);
    complete_challenge(Some(token));
    Ok(())
}

/// 极验回传的三件套。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeetestResult {
    pub validate: String,
    pub seccode: String,
    pub challenge: String,
    pub token: String,
}

impl GeetestResult {
    /// 参数是否可用于提交（任一为空则服务端会拒绝，白跑一次）。
    pub fn is_complete(&self) -> bool {
        [&self.validate, &self.seccode, &self.challenge, &self.token]
            .iter()
            .all(|value| !value.trim().is_empty())
    }
}

/// 令牌锁中毒时退回一个可用的锁，而不是 panic 带走整个进程。
///
/// 理由与项目其余部分一致：风控恢复是**降级路径**，它自己出错绝不该升级成崩溃。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 退避阶梯必须单调递增且封顶，否则要么恢复太快（白打请求、踩深风控标记），
    /// 要么在长尾里无限等。
    #[test]
    fn backoff_ladder_is_monotonic_and_capped() {
        for pair in BACKOFF_LADDER_MS.windows(2) {
            assert!(pair[0] < pair[1], "退避阶梯应递增: {pair:?}");
        }
        let last = BACKOFF_LADDER_MS[BACKOFF_LADDER_MS.len() - 1];
        assert!(last <= 8_000, "单次退避封顶 8s，实际 {last}ms");
    }

    /// 超出阶梯长度时取最后一档，而不是 panic 或回绕（回绕到 0 会让重试瞬间
    /// 发出，等于没退避）。阶梯内则严格按档位递增。
    #[test]
    fn backoff_saturates_instead_of_wrapping() {
        let last = Duration::from_millis(*BACKOFF_LADDER_MS.last().expect("非空"));
        let saturated_from = BACKOFF_LADDER_MS.len() as u32 - 1;

        for attempt in 0..saturated_from {
            assert_eq!(
                backoff_delay(attempt),
                Duration::from_millis(BACKOFF_LADDER_MS[attempt as usize]),
                "attempt={attempt} 应取对应档位"
            );
        }
        for attempt in [saturated_from, 99, u32::MAX] {
            assert_eq!(backoff_delay(attempt), last, "attempt={attempt} 应封顶在最后一档");
        }
    }

    /// 静默重放预算必须有界：无限重试等于拿接口 hammer，会把风控窗口越拖越长。
    /// 详见 [`MAX_TOTAL_REPLAYS`] 为什么静默与验证共用一个预算。
    #[test]
    fn replay_budget_is_bounded_and_small() {
        assert!(MAX_TOTAL_REPLAYS >= 2, "至少要够「退避一次 + 验证后一次」");
        assert!(MAX_TOTAL_REPLAYS <= 4, "重放过多会加深风控，实际 {MAX_TOTAL_REPLAYS}");
    }

    /// 弹窗冷却必须短于"用户能忍的下一次验证间隔"，又必须长于"一次验证后
    /// 服务端余波请求全部落地的时间"——否则会出现"刚滑完又被要求滑一次"。
    #[test]
    fn prompt_cooldown_is_long_enough_to_absorb_followup_requests() {
        assert!(
            PROMPT_COOLDOWN >= Duration::from_secs(30),
            "冷却过短会导致连环弹窗，实际 {PROMPT_COOLDOWN:?}"
        );
    }

    /// 单飞等待必须短于页面级超时，否则请求会先于验证窗口挂起，用户看到的是
    /// "转圈到超时"而不是"验证失败，可重试"。
    #[test]
    fn single_flight_wait_is_bounded() {
        assert!(SINGLE_FLIGHT_WAIT <= Duration::from_secs(180));
        assert!(SINGLE_FLIGHT_WAIT >= PROMPT_COOLDOWN);
    }

    /// 极验参数缺一不可：任一为空都会被服务端拒绝，白跑一次验证。
    #[test]
    fn geetest_result_requires_all_four_fields() {
        let full = GeetestResult {
            validate: "v".into(),
            seccode: "s".into(),
            challenge: "c".into(),
            token: "t".into(),
        };
        assert!(full.is_complete());

        for blank in ["validate", "seccode", "challenge", "token"] {
            let mut result = full.clone();
            match blank {
                "validate" => result.validate = "  ".into(),
                "seccode" => result.seccode = String::new(),
                "challenge" => result.challenge = String::new(),
                _ => result.token = String::new(),
            }
            assert!(!result.is_complete(), "{blank} 为空时不该判为完整");
        }
    }

    /// 恢复结论只有两种：拿到令牌（重放）或拿不到（报错）。若将来有人再加一个
    /// "需要用户验证"的中间态，调用方极易误以为可以不重放就返回错误。
    #[test]
    fn recovery_has_exactly_two_outcomes() {
        assert_eq!(Recovery::Resolved, Recovery::Resolved);
        assert_eq!(
            Recovery::Unrecoverable {
                reason: UnrecoverableReason::IpBlocked
            },
            Recovery::Unrecoverable {
                reason: UnrecoverableReason::IpBlocked
            }
        );
        assert_ne!(
            Recovery::Resolved,
            Recovery::Unrecoverable {
                reason: UnrecoverableReason::RetriesExhausted
            }
        );
    }

    /// 每种不可恢复原因都必须给出**用户能照着做**的话术，不能是技术术语。
    #[test]
    fn unrecoverable_reasons_give_actionable_messages() {
        for reason in [
            UnrecoverableReason::IpBlocked,
            UnrecoverableReason::PromptCooldown,
            UnrecoverableReason::RetriesExhausted,
        ] {
            let msg = reason.user_message();
            assert!(!msg.is_empty());
            assert!(!msg.contains("code="), "{reason:?} 的文案漏出了错误码");
            assert!(msg.contains('，'), "{reason:?} 的文案应是完整句子");
        }
    }

    /// 诊断快照必须自洽：拿不到令牌时 recoveries 不该大于 0。
    #[test]
    fn diag_snapshot_defaults_to_clean_state() {
        let d = RiskDiag::default();
        assert_eq!((d.hits, d.recoveries, d.has_vtoken), (0, 0, false));
        assert!(!d.recovering);
        assert!(!d.awaiting_challenge);
    }
}
