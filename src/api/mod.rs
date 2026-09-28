//! 接口层（api/）：bpi-rs 封装（共享 tokio runtime，**调用方必须保证在后台线程调用**）
//!
//! `use_resource` 的 fetcher 在后台线程执行，经 `Service::block_on`
//! 同步化调用 bpi-rs 的 async API。
//!
//! 注意：`block_on` 是**同步阻塞**——它会把调用它的那个线程一直占住直到
//! future 完成。所以"UI 线程零阻塞"不是本模块的保证，而是**调用方的纪律**：
//! 凡是 `Service::block_on` / `Service::block_on_timeout` 的调用点，都必须已经
//! 位于后台线程（`thread::spawn` / `thread::scope` 出来的工作线程，或 UI 框架
//! 提供的后台 fetcher 线程）。在 UI 线程上直接调用会卡住消息循环。

use std::sync::OnceLock;
use std::time::Duration;

use bpi_rs::BpiClient;
use bpi_rs::err::error::ErrorCategory;
use tokio::runtime::Runtime;

pub mod auth;
pub mod cdn;
/// 专栏文章详情 + 正文块解析（`/x/article/view`）：搜索页「专栏」结果点开后的
/// 阅读窗口全部走这里。
pub mod article;
/// CDN 区域节点表（见模块头）。
///
/// `allow(dead_code)`：数据层与校验逻辑已落地，UI 入口（设置页的"从节点列表
/// 选择" / "手动输入" / "更新列表"三个入口）待接线——接线点写在
/// `docs/research/pilinara-absorption-plan.md` §5.1，接完即可移除本属性。
#[allow(dead_code)]
pub mod cdn_nodes;
pub mod comment;
pub mod fav;
pub mod http;
pub mod live;
/// PGC（番剧 / 影视）详情（`/pgc/view/web/season`）+ 追番：
/// 搜索页「番剧」「影视」结果点开后的详情窗口全部走这里。
pub mod pgc;
/// 风控协调器：识别 → 分级恢复 → 必要时弹极验验证 → 放行原请求。
///
/// 所有会打到 B 站接口的调用点都应经 [`risk_control::guarded`] 包装，否则风控
/// 只会以 `Display` 原文的形式甩给用户。
pub mod risk_control;
pub mod up;
pub mod video;

pub struct Service {
    client: BpiClient,
}

static SERVICE: OnceLock<Service> = OnceLock::new();

/// 服务层共享的 tokio runtime（进程生命周期内长存）。
///
/// 为什么不用"每调用新建一个 current-thread runtime"：runtime 是 HTTP 连接
/// 池的实际载体——hyper 的空闲连接由 runtime 的 IO 驱动保活，runtime 一旦
/// drop，池里的连接随驱动一起消失。每调用新建 runtime 时，bpi-rs 侧配置的
/// `pool_max_idle_per_host` 永远命中不了（池还没攒到第二条请求就被整个丢
/// 弃），结果是每个 API 请求都重新走一遍 TCP + TLS 握手。共享长存 runtime
/// 之后，跨调用的空闲连接才能真正复用，同时省掉每次 ~50µs 的 runtime
/// 创建/销毁开销。
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn shared_runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            // 服务层几乎全是 IO 等待（HTTP 往返），CPU 计算量极小；2 个
            // 工作线程足以并发驱动成百上千个在途请求，再多只是空转抢调度。
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio shared runtime")
    })
}

/// 兜底 runtime：**只为"在 runtime 内部调用 `block_on`"这条错误路径存在**。
///
/// 为什么需要一个独立的：
/// - `shared_runtime().handle().block_on()` 在 runtime 工作线程上会 panic；
/// - 退到 `futures` 的 executor 也不行——它不驱动 IO/定时器，网络 future
///   在那里会永远 pending（把 panic 换成静默挂死，更糟）；
/// - 起一个完全独立的 multi_thread runtime 是唯一既不再 panic、又能真正
///   跑完请求的做法。
///
/// 代价说清楚：这条路径下 HTTP 连接池与 `shared_runtime` 不共享（多一份空闲
/// 连接、多一份工作线程）。但正常调用点全是 UI 线程或 `thread::spawn` 出来的
/// 普通线程——`Handle::try_current()` 返回 `Err`，走共享 runtime，根本不碰
/// 这里；只有"在 `async` 块里图省事调了同步封装"这种写法才会掉进来。
///
/// 工作线程给 1 个足够：这条路径本来就是"同步等待一个请求"，不需要并发。
static FALLBACK_RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn fallback_runtime() -> &'static Runtime {
    FALLBACK_RUNTIME.get_or_init(|| {
        crate::core::diag::diag(
            "[service] 检测到在 tokio runtime 内部调用 block_on：已切换到兜底 runtime",
        );
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio fallback runtime")
    })
}

/// 当前线程已经在一个 tokio runtime 里（工作线程或 `block_on` 的调用线程）。
fn inside_runtime() -> bool {
    tokio::runtime::Handle::try_current().is_ok()
}

/// 把一个**不再关心结果的** async 任务丢到服务层 runtime 上执行
/// （fire-and-forget，返回值丢弃）。
///
/// 为什么需要它：`thread::spawn + block_on` 是"我只要它跑，不关心结果"的
/// 常见写法，但每调一次就创建一个 OS 线程。高频调用点（如播放中每 15s 一次
/// 的进度上报）一年下来就是几万次线程创建，纯属浪费——共享 runtime 的工作
/// 线程本来就在那里空转等任务。
///
/// 与 `block_on` 的关系：两者是**互补**的，不要混用。
/// - 本函数：调用方是同步代码、不需要结果 → task 异步跑；
/// - `block_on`：调用方是同步代码、**需要结果** → 阻塞等。
/// 绝不能在本函数产生的 task 内部再调 `block_on`（那是在 runtime 线程上
/// 嵌套阻塞，见 [`Service::block_on`] 的说明）。
///
/// 因为要交给 runtime 的工作线程执行，future 必须 `Send + 'static`
/// （`Handle::spawn` 的要求，也是 `thread::spawn` 本来就有的要求）。
pub fn spawn_background<F>(f: F)
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        // 已经在 runtime 里：直接挂到当前 runtime，不再多起一个
        handle.spawn(f);
    } else {
        shared_runtime().spawn(f);
    }
}

impl Service {
    /// 应用启动时调用一次（main 入口）
    pub fn init() {
        let _ = SERVICE.get_or_init(|| {
            let client = {
                // 复用服务层共享 runtime（初始化本身也是一次网络 IO）
                shared_runtime().block_on(async {
                    // 已登录用户：启动即注入持久化 cookie（登录状态跨会话保持）
                    let mut builder = BpiClient::builder();
                    if let Some(cookie) = auth::load_cookie() {
                        builder = builder.cookie(cookie);
                    }
                    let client = builder.build().expect("bpi client");
                    // 补齐游客 buvid3/buvid4：登录 cookie 不含 buvid，写接口（点赞/投币/收藏）
                    // 缺它会被 B 站风控 -352 拒绝（见 memory: bili-buvid-352-fix）。
                    if let Err(e) = client.ensure_buvid_cookies().await {
                        crate::core::diag::diag(format!("[service] buvid cookie 补齐失败: {e}"));
                    }
                    // APP 写接口（点赞/投币）的 access_key：TV 扫码/短信登录持久化。
                    match auth::load_access_token() {
                        Some(token) => {
                            crate::core::diag::diag(format!(
                                "[service] access_token 已注入 ({} 字符)",
                                token.len()
                            ));
                            client.set_access_token(token);
                        }
                        None => crate::core::diag::diag(
                            "[service] 无 access_token：点赞/投币需重新扫码登录获取",
                        ),
                    }
                    client
                })
            };
            let service = Service { client };
            // 恢复上次验证拿到的 gaia 通行令牌（`grisk_id`）。
            //
            // 为什么值得单独做：风控验证要用户拖一次滑块，而令牌在 B 站侧有效期
            // 以天计。不恢复的话，**每次冷启动都可能被弹一次验证**——即使中间
            // 根本没触发过风控。这正是"降低用户体验"的典型来源。
            if let Some(token) = risk_control::load_vtoken() {
                risk_control::restore_vtoken(token);
            }
            service
        });
    }

    pub fn get() -> &'static Service {
        SERVICE.get().expect("Service::init() not called")
    }

    pub fn client(&self) -> &BpiClient {
        &self.client
    }

    /// 在服务层同步执行 async 任务（供后台线程 fetcher 调用）
    ///
    /// 与旧实现（每调用新建 current-thread runtime）不同，这里复用共享的
    /// multi_thread runtime：`Handle::block_on` 允许**多个不同的 OS 线程并发**
    /// 调用——future 在各自调用线程上被 poll，IO / 定时器由 runtime 的工作
    /// 线程驱动。因此"多线程并发调用安全"这一点依然成立，不需要任何全局
    /// 锁，同时连接池得以跨调用存活（见 [`shared_runtime`]）。
    /// reqwest::Client 跨 runtime 共享安全（连接池本身线程安全）。
    ///
    /// **会阻塞当前线程**：这是同步封装的本意，调用方必须自己在后台线程上。
    /// 正常调用点是 UI 线程的 fetcher（reactor 的 `use_resource`）或
    /// `thread::spawn` 出来的普通工作线程。
    ///
    /// 嵌套调用（在 async 块 / runtime 工作线程里调本函数）不会 panic：
    /// 检测到已在 runtime 内时改走 [`fallback_runtime`]。这是**兜底而非推荐
    /// 写法**——兜底 runtime 的连接池与共享 runtime 不共享。
    /// （旧实现直接 `Handle::block_on`，嵌套时 tokio 会 panic 整个进程。）
    pub fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        if inside_runtime() {
            fallback_runtime().handle().block_on(f)
        } else {
            shared_runtime().handle().block_on(f)
        }
    }

    /// 带超时的 [`Self::block_on`]：超时返回 `None`，正常完成返回 `Some(输出)`。
    ///
    /// 为什么必须有：`block_on` 只是把 future 同步化，**本身没有任何超时**。
    /// 只要对端不回也不断（TCP 半开、CDN 黑洞），调用线程就无限期挂住——
    /// 封面下载线程池、播放信息拉取都会因此永久卡死，且持锁/占用在途标记的
    /// 副作用不会被释放。超时用 `tokio::time::timeout`（依赖 runtime 的定时器
    /// 驱动，因此必须在 runtime 上跑，不能退到 `futures` executor）。
    ///
    /// 超时后**不**保证 future 里的清理逻辑已执行：future 被 drop，代码停在
    /// 第一个 `.await` 点。调用方要按"这次尝试失败"处理（移除在途标记等）。
    pub fn block_on_timeout<F: std::future::Future>(
        &self,
        f: F,
        timeout: Duration,
    ) -> Option<F::Output> {
        self.block_on(async move { tokio::time::timeout(timeout, f).await.ok() })
    }
}

// ===================== 统一错误转写 =====================

/// 把 `BpiError` 转成**给用户看的中文**，并按语义分级写入诊断日志。
///
/// 抽这里的原因：`video.rs` 的 `friendly_play_error` 早就有一套分级判定，
/// 而 fav / up / comment / live 四个模块全在用 `.map_err(|e| e.to_string())`
/// ——bpi-rs 的 `Display` 是给开发者看的（`API错误: ... (code=-101)`），直接
/// 透传给用户既看不懂、也丢掉了"该去登录"这类可操作信息。更糟的是
/// `fav.rs` 的模块注释承诺"未登录返回 412 → 页面提示需要登录"，而代码里
/// **从来没有 412 / `requires_login()` 判定**，承诺一直是空的。
///
/// 语义优先级：登录 → 大会员 → 风控 → 权限 → 网络 → 业务原文。顺序不能反：
/// `requires_login()` 命中的 -101 同时也落在 `ErrorCategory::Auth` 里，先判
/// 分类就会把"去登录"说成"无权限"。
///
/// `prefix` 是场景名（"DASH 拉流失败" / "收藏夹加载失败"…），最终形如
/// `收藏夹加载失败：需要登录后重试`。
pub(crate) fn friendly(e: &bpi_rs::BpiError, prefix: &str) -> String {
    // 已知风控/限流业务码兜底：bpi-rs 的语义分类不一定覆盖这些码，不识别的话
    // 用户只会看到"接口错误 (code=87008)"这种**没法照着操作**的提示。
    //   87008 / 85008：风控拦流（请求过于频繁、账号异常），换 CDN 无用
    //   -352：风控校验失败   -412：请求被拦截（多数场景 = 未登录/失效）
    let code = e.code();
    let known_risk_control = matches!(code, Some(87008) | Some(85008) | Some(-352) | Some(-412));
    // **未登录判定只看明确的登录码**（-101 / -401 / 800501007 / HTTP 401，
    // 即 `requires_login()` 的口径）。
    //
    // 刻意**不**把 `-412` 并进来：虽然 B 站也用它表达"会话失效"，但它同时是
    // **风控拦截**的主力码（用户实际撞到的 `DASH 拉流失败: 接口错误 (code=87008)`
    // 就是同一族）。把 -412 一律说成"需要登录后重试"，会把"账号被限流"这种
    // 情况指向错误的操作（去登录 → 毫无作用），而原来那句"换线路也无效、
    // 请等 1~2 分钟"才是可执行的。真正的未登录场景本来就会命中 -101。
    if e.requires_login() {
        return log_and_format(prefix, "需要登录后重试", code);
    }
    // 风控文案**统一由 risk_control 出**：那边是"什么风控 → 用户该做什么"的唯一
    // 真源（`RiskRecovery` 与 `UnrecoverableReason` 都在那里定义）。在这里另写一套
    // 文案，等于把同一张映射表复制到第二个文件——改一处忘一处，用户就会在不同
    // 页面看到互相矛盾的建议。
    match e.risk_recovery() {
        // 按 IP 拦截：换设备指纹、换通行令牌都无效，唯一出路是换网络。
        Some(bpi_rs::RiskRecovery::ManualOnly) => {
            return log_and_format(
                prefix,
                risk_control::UnrecoverableReason::IpBlocked.user_message(),
                code,
            );
        }
        // 带凭证的伪装成功：协调器已尝试过恢复，走到这说明验证没通过或被取消。
        Some(bpi_rs::RiskRecovery::GaiaChallenge) => {
            return log_and_format(prefix, "安全验证未完成，请重试", code);
        }
        _ => {}
    }
    let detail = match e.semantic_error() {
        Some("requires_login") => "需要登录后重试",
        Some("requires_vip") => "该内容需要大会员",
        // 限流族：退避重试已由 risk_control::guarded 做过，走到这里说明预算用尽。
        Some("risk_control") => risk_control::UnrecoverableReason::RetriesExhausted.user_message(),
        Some("permission_denied") => "无权访问该内容",
        // business_error 落这里：**绝不能把内部英文标签回显给用户**
        // （曾出现 `DASH 拉流失败：business_error (code=-689)`）。改用接口
        // 返回的原文 `message`，它本身就是中文（如"稿件不可见"）。
        Some(_) => return log_and_format(prefix, &bpi_error_message(e), code),
        None if known_risk_control => "触发风控限流，请稍后重试或切换网络",
        None => {
            if e.category() == ErrorCategory::Network {
                "网络异常，请检查网络连接"
            } else {
                // 未识别的错误同样给接口原文，实在没有才退回带码的通用提示
                let msg = bpi_error_message(e);
                let detail = if msg.is_empty() {
                    format!("请求失败 (code={})", code.unwrap_or_default())
                } else {
                    msg
                };
                return log_and_format(prefix, &detail, code);
            }
        }
    };
    log_and_format(prefix, detail, code)
}

/// 错误转写 + 统一落一行诊断。
fn log_and_format(prefix: &str, detail: &str, code: Option<i32>) -> String {
    crate::core::diag::diag(format!(
        "[api] {prefix} {detail} (code={})",
        code.unwrap_or_default()
    ));
    format!("{prefix}：{detail}")
}

/// 从 `BpiError` 里取**给人看的原文**（多为接口返回的中文 message）。
fn bpi_error_message(e: &bpi_rs::BpiError) -> String {
    use bpi_rs::BpiError;
    match e {
        BpiError::Api { message, .. }
        | BpiError::Network { message }
        | BpiError::Parse { message }
        | BpiError::Auth { message }
        | BpiError::Authentication { message }
        | BpiError::UnsupportedResponse { message } => message.clone(),
        BpiError::InvalidParameter { field, message } => format!("{message}（参数 {field}）"),
        BpiError::Http { status } | BpiError::HttpStatus { status } => {
            format!("HTTP {status}")
        }
        BpiError::Transport { source } => source.to_string(),
        BpiError::Decode { source } => source.to_string(),
        BpiError::ResponseDecode { error } => error.to_string(),
        BpiError::RiskControl { .. } => "触发风控验证".to_string(),
        // 前置条件缺失（如缺 buvid3/cookie）。`reason` 是 bpi-rs 写好的可操作
        // 提示，直接透出——它比这里再翻译一遍更准确。
        BpiError::PrerequisiteMissing { reason } => reason.clone(),
        BpiError::MissingData => "接口未返回所需数据".to_string(),
    }
}
