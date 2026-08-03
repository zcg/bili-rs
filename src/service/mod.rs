//! 服务层：bpi-rs 封装（独立 tokio runtime，UI 线程零阻塞）
//!
//! `use_resource` 的 fetcher 在后台线程执行，经 `Service::block_on`
//! 同步化调用 bpi-rs 的 async API。

use std::sync::OnceLock;

use bpi_rs::BpiClient;

pub mod auth;
pub mod comment;
pub mod fav;
pub mod live;
pub mod video;

pub struct Service {
    runtime: tokio::runtime::Runtime,
    client: BpiClient,
}

static SERVICE: OnceLock<Service> = OnceLock::new();

impl Service {
    /// 应用启动时调用一次（main 入口）
    pub fn init() {
        let _ = SERVICE.get_or_init(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            let client = runtime.block_on(async {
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
            });
            Service { runtime, client }
        });
    }

    pub fn get() -> &'static Service {
        SERVICE.get().expect("Service::init() not called")
    }

    pub fn client(&self) -> &BpiClient {
        &self.client
    }

    /// 在服务 runtime 上同步执行 async 任务（供后台线程 fetcher 调用）
    pub fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        self.runtime.block_on(f)
    }
}
