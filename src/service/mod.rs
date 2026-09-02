//! 服务层：bpi-rs 封装（共享 tokio runtime，UI 线程零阻塞）
//!
//! `use_resource` 的 fetcher 在后台线程执行，经 `Service::block_on`
//! 同步化调用 bpi-rs 的 async API。

use std::sync::OnceLock;

use bpi_rs::BpiClient;
use tokio::runtime::Runtime;

pub mod auth;
pub mod comment;
pub mod fav;
pub mod live;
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
                        eprintln!("[service] buvid cookie 补齐失败: {e}");
                    }
                    // APP 写接口（点赞/投币）的 access_key：TV 扫码/短信登录持久化。
                    match auth::load_access_token() {
                        Some(token) => {
                            eprintln!("[service] access_token 已注入 ({} 字符)", token.len());
                            client.set_access_token(token);
                        }
                        None => eprintln!(
                            "[service] 无 access_token：点赞/投币需重新扫码登录获取"
                        ),
                    }
                    client
                })
            };
            Service { client }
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
    /// 约束：**不可在 runtime 工作线程内部调用**（`Handle::block_on` 会
    /// panic）。这与旧实现的约束完全相同（`Runtime::block_on` 同样禁止嵌
    /// 套），实际调用点都是 UI 线程或 `thread::spawn` 出来的普通后台线程。
    pub fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        shared_runtime().handle().block_on(f)
    }
}
