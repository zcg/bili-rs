//! 登录服务：扫码登录（二维码生成 + 状态轮询 + cookie 持久化）
//!
//! cookie 存 `%LOCALAPPDATA%/bili-rs/cookie.txt`（由 `core/storage::data_dir()`
//! 决定，非临时目录；早期版本确实写在 `%TEMP%/bili-rs/`，已迁走）。
//! 应用启动时 Service::init 读取并注入 BpiClient；登录成功后即时
//! 应用到运行时 client（set_account_from_cookie_str）。

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use bpi_rs::BpiError;
use bpi_rs::login::{
    LoginAppSmsCodeParams, LoginAppSmsLoginParams, LoginTvQrParams, login_session_id,
};
use bpi_rs::AppSigner;

use super::Service;
use crate::core::diag::diag;
use crate::core::storage::data_dir;
use crate::qr::render_to_file;
use std::env::temp_dir;
use std::fs::create_dir_all;
use std::fs::read_to_string;
use std::fs::remove_file;
use std::fs::write;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// 登录态缓存条目：值 + 回源时刻。
///
/// 带时刻是为了让缓存在一段 TTL 后回源读 cookie 文件。旧实现只缓存
/// `Option<bool>` 且永不失效：cookie 文件被外部删除（非 logout 途径，如用户
/// 清理 %LOCALAPPDATA%、目录迁移失败）后，UI 会一直显示已登录，而写接口
/// 全部失败，用户看不出真实原因。
struct LoginCache {
    value: Option<bool>,
    /// 上次回源读 cookie 文件的时刻。
    read_at: Option<Instant>,
}

/// 缓存有效期：超过后 `is_logged_in` 回源读一次 cookie 文件。
///
/// 取 30s 的权衡：`is_logged_in` 跑在渲染热路径上，不能每次读文件；而两次写
/// 操作（点赞/投币/评论）之间的间隔通常远大于 30s，用户感知不到这次回源。
const LOGIN_CACHE_TTL: Duration = Duration::from_secs(30);

static LOGGED_IN: OnceLock<Mutex<LoginCache>> = OnceLock::new();

fn login_cache() -> &'static Mutex<LoginCache> {
    LOGGED_IN.get_or_init(|| {
        Mutex::new(LoginCache {
            value: None,
            read_at: None,
        })
    })
}

/// 设置登录态缓存（幂等；未初始化时先初始化），并把回源时刻推到当前。
fn set_logged_in(v: bool) {
    let mut g = login_cache().lock().unwrap();
    g.value = Some(v);
    g.read_at = Some(Instant::now());
}


/// 登录二维码（UI 层）
pub struct QrLogin {
    pub qrcode_key: String,
    /// 渲染好的二维码 PNG 路径（reactor Image 直接显示）
    pub qr_png_path: PathBuf,
}

/// 轮询结果
#[derive(Debug, Clone, PartialEq)]
pub enum QrPollState {
    /// 未扫码（继续轮询）
    Pending,
    /// 已扫码待确认（提示用户去手机确认）
    Scanned,
    /// 登录成功（cookie 已保存并应用到 client）
    Success,
    /// 二维码过期（需重新生成）
    Expired,
    /// 其他失败
    Failed(String),
}

/// 生成二维码（TV 端扫码登录，返回 access_token + cookie，与 PiliPlus 一致）。
///
/// 走 `passport-tv-login` 而非 web 扫码：TV 登录返回的 `access_token` 是
/// APP 端写接口（点赞/投币）必需的凭据，web 扫码登录只有 cookie、拿不到它。
pub fn qr_generate() -> Result<QrLogin, String> {
    let service = Service::get();
    service.block_on(async {
        let signer = AppSigner::android();
        let params =
            LoginTvQrParams::new_signed(&signer, AppSigner::now()).map_err(|e| e.to_string())?;
        let data = service
            .client()
            .login()
            .tv_qr_generate(params)
            .await
            .map_err(|e| e.to_string())?;
        let png_path = temp_dir()
            .join("bili-rs")
            .join("login-qr.png");
        create_dir_all(png_path.parent().unwrap()).map_err(|e| e.to_string())?;
        render_to_file(&data.url, &png_path)?;
        Ok(QrLogin {
            qrcode_key: data.auth_code,
            qr_png_path: png_path,
        })
    })
}

/// 轮询 TV 扫码状态。成功时保存并应用 cookie + access_token。
pub fn qr_poll(qrcode_key: &str) -> Result<QrPollState, String> {
    let service = Service::get();
    service.block_on(async {
        let signer = AppSigner::android();
        let params = LoginTvQrParams::new_signed(&signer, AppSigner::now())
            .map_err(|e| e.to_string())?
            .signed_for_poll(qrcode_key, &signer, AppSigner::now())
            .map_err(|e| e.to_string())?;
        match service
            .client()
            .login()
            .tv_qr_poll(params, qrcode_key)
            .await
        {
            Ok(data) => {
                let cookie_str = extract_tv_cookie_info(data.cookie_info.as_ref())?;
                if !cookie_str.is_empty() {
                    save_cookie(&cookie_str)?;
                    apply_cookie(&cookie_str)?;
                }
                if !data.access_token.is_empty() {
                    save_access_token(&data.access_token)?;
                    apply_access_token(&data.access_token)?;
                }
                Ok(QrPollState::Success)
            }
            Err(e) => Ok(classify_tv_poll_error(&e)),
        }
    })
}

/// 把 TV 轮询的 API 错误分类为轮询状态（未扫码/已扫/过期/失败）。
fn classify_tv_poll_error(e: &BpiError) -> QrPollState {
    match e {
        BpiError::Api { code, message, .. } => match *code {
            86038 => QrPollState::Expired,       // 二维码过期
            86039 | 86101 => QrPollState::Pending, // 未扫码
            86090 => QrPollState::Scanned,       // 已扫码，待确认
            other => QrPollState::Failed(format!("{other}: {message}")),
        },
        other => QrPollState::Failed(other.to_string()),
    }
}

/// 从 TV 登录响应 `cookie_info` 提取 cookie 串（`cookie_info.cookies` 数组）。
fn extract_tv_cookie_info(cookie_info: Option<&serde_json::Value>) -> Result<String, String> {
    let Some(cookie_info) = cookie_info else {
        return Ok(String::new());
    };
    let cookies = cookie_info
        .get("cookies")
        .and_then(|c| c.as_array())
        .ok_or_else(|| "登录响应缺少 cookie_info.cookies".to_string())?;
    let pairs: Vec<String> = cookies
        .iter()
        .filter_map(|c| {
            let name = c.get("name").and_then(|n| n.as_str())?;
            let value = c.get("value").and_then(|v| v.as_str()).unwrap_or("");
            Some(format!("{name}={value}"))
        })
        .collect();
    Ok(pairs.join("; "))
}

// ===================== 短信验证码登录（APP 端接口 + AppSigner 签名） =====================
// 需登录的 B 站 APP 接口走 appkey/ts/sign 签名（PiliPlus 同款 Android 密钥）。
// 流程：misc 取 buvid → app_sms_code 发验证码（返回 captcha_key）→
// login_with_app_sms 用验证码换取 cookie。B 站对短信登录常强制人机验证，
// 触发时（recaptcha_url 非空）直接提示改用扫码登录。

/// 中国大陆手机区号代码（B 站 app_sms 的 cid 参数）
const SMS_CID: &str = "86";

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 获取设备 buvid（app 短信接口的 buvid/buvid3 参数）
async fn fetch_buvid(service: &Service) -> Result<String, String> {
    service
        .client()
        .misc()
        .buvid()
        .await
        .map_err(|e| e.to_string())
        .map(|d| d.buvid3)
}

/// 发送短信验证码。成功返回 `captcha_key`（登录接口需要）；触发人机验证
/// 返回 Err 提示改用扫码登录。
pub fn sms_send_code(tel: &str) -> Result<String, String> {
    let service = Service::get();
    service.block_on(async {
        let buvid = fetch_buvid(service).await?;
        let signer = AppSigner::android();
        let ts = AppSigner::now();
        let lsi = login_session_id(&buvid, now_millis());
        let params = LoginAppSmsCodeParams::new_signed(tel, SMS_CID, &buvid, lsi, &signer, ts)
        .map_err(|e| e.to_string())?;
        let data = service
            .client()
            .login()
            .app_sms_code(params)
            .await
            .map_err(|e| e.to_string())?;
        if !data.recaptcha_url.is_empty() {
            return Err("该手机号触发人机验证（需滑动验证），请改用扫码登录".to_string());
        }
        Ok(data.captcha_key)
    })
}

/// 用短信验证码登录。成功保存并应用 cookie（与扫码登录一致）。
pub fn sms_login(tel: &str, code: &str, captcha_key: &str) -> Result<(), String> {
    let service = Service::get();
    service.block_on(async {
        let buvid = fetch_buvid(service).await?;
        let signer = AppSigner::android();
        let ts = AppSigner::now();
        let params = LoginAppSmsLoginParams::new_signed(
            tel,
            SMS_CID,
            code,
            captcha_key,
            &buvid,
            "vivo",
            &signer,
            ts,
        )
        .map_err(|e| e.to_string())?;
        let data = service
            .client()
            .login()
            .login_with_app_sms(params)
            .await
            .map_err(|e| e.to_string())?;
        let cookie_str = extract_cookie_str(&data.raw)?;
        if !cookie_str.is_empty() {
            save_cookie(&cookie_str)?;
            apply_cookie(&cookie_str)?;
        }
        // APP 写接口（点赞/投币）的 access_key：短信登录响应 `token_info` 里有。
        let access_token = data
            .raw
            .get("token_info")
            .and_then(|t| t.get("access_token"))
            .and_then(|v| v.as_str());
        if let Some(token) = access_token.filter(|s| !s.trim().is_empty()) {
            save_access_token(token)?;
            apply_access_token(token)?;
        }
        Ok(())
    })
}

/// 从短信登录响应（raw = data 对象）提取 `cookie_info.cookies` 为 cookie 串。
fn extract_cookie_str(raw: &serde_json::Map<String, serde_json::Value>) -> Result<String, String> {
    let cookies = raw
        .get("cookie_info")
        .and_then(|c| c.get("cookies"))
        .and_then(|c| c.as_array())
        .ok_or_else(|| "登录响应缺少 cookie_info".to_string())?;
    let pairs: Vec<String> = cookies
        .iter()
        .filter_map(|c| {
            let name = c.get("name").and_then(|n| n.as_str())?;
            let value = c.get("value").and_then(|v| v.as_str()).unwrap_or("");
            Some(format!("{name}={value}"))
        })
        .collect();
    Ok(pairs.join("; "))
}

/// 持久化 cookie 到本地
pub fn save_cookie(cookie: &str) -> Result<(), String> {
    let path = cookie_path();
    create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    write(&path, cookie).map_err(|e| e.to_string())?;
    set_logged_in(true);
    Ok(())
}

/// 读取已保存 cookie（无则 None）
pub fn load_cookie() -> Option<String> {
    read_to_string(cookie_path())
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// 把 cookie 应用到运行时 client
pub fn apply_cookie(cookie: &str) -> Result<(), String> {
    Service::get()
        .client()
        .set_account_from_cookie_str(cookie)
        .map_err(|e| e.to_string())
}

/// 是否已登录（内存缓存；未初始化时从 cookie 文件懒加载一次）
pub fn is_logged_in() -> bool {
    let mut g = login_cache().lock().unwrap();
    let fresh = matches!(
        (g.value, g.read_at),
        (Some(_), Some(at)) if at.elapsed() < LOGIN_CACHE_TTL
    );
    if fresh {
        return g.value.unwrap();
    }
    let v = load_cookie().is_some();
    g.value = Some(v);
    g.read_at = Some(Instant::now());
    v
}

/// 当前登录用户信息（未登录返回 None）
#[derive(Debug, Clone, PartialEq)]
pub struct LoginUser {
    pub uname: String,
    pub face: String,
    /// B站用户 mid（查询收藏夹等接口需要）
    pub mid: u64,
}

/// 当前登录用户 mid 缓存（nav 接口结果；logout 清空）。
static MY_MID: OnceLock<Mutex<Option<u64>>> = OnceLock::new();

/// 当前登录用户 mid——**只读缓存，绝不发起网络请求**。
/// 渲染路径安全（up_space_view 每帧调用）。
/// 缓存未命中返回 None；真正的 nav 拉取由 `ensure_my_mid()` 在后台 effect 里做。
pub fn my_mid_cached() -> Option<u64> {
    *MY_MID.get_or_init(|| Mutex::new(None)).lock().unwrap()
}

/// 后台确保 mid 缓存已填充（effect 调用，不在渲染路径）
pub fn ensure_my_mid() {
    if my_mid_cached().is_some() {
        return;
    }
    match nav() {
        Ok(Some(u)) if u.mid != 0 => {
            *MY_MID.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(u.mid);
        }
        _ => {}
    }
}

/// 拉取当前登录用户信息（nav 接口；成功时同步填充 my_mid 缓存）
pub fn nav() -> Result<Option<LoginUser>, String> {
    let service = Service::get();
    service.block_on(async {
        let nav = service
            .client()
            .login()
            .nav()
            .await
            .map_err(|e| e.to_string())?;
        Ok(if nav.is_login {
            let mid = nav.mid.map(|m| m.get()).unwrap_or(0);
            if mid != 0 {
                *MY_MID.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(mid);
            }
            Some(LoginUser {
                uname: nav.uname.unwrap_or_default(),
                face: nav.face.unwrap_or_default(),
                mid,
            })
        } else {
            None
        })
    })
}

/// 退出登录：删除持久化 cookie 与 access_token，并**清空运行时 client 的凭据**。
///
/// 为什么必须清运行时 client：`logout()` 原先只删文件 + 置 `LOGGED_IN` /
/// `MY_MID`，而 `Service.client` 里注入的 cookie（含 `SESSDATA` / `bili_jct`）
/// 与 `access_key` 原封不动。结果是**UI 显示未登录、写接口却仍以原账号成功**——
/// 发评论、点赞、投币、收藏、直播弹幕、稍后再看全部照旧。用户以为登出了，
/// 实际还能以那个身份发言，这是正确性问题（不是体验问题）。
///
/// `bpi-rs` 提供 [`bpi_rs::BpiClient::clear_account`] 一次性清空
/// account / cookie header / access_token，并让 jar 里的鉴权 cookie 过期
/// （`DedeUserID` / `SESSDATA` / `bili_jct`），所以不需要重建 `Service`
/// （重建会连带丢掉共享连接池，且本函数的调用方持有 `&'static Service`，
/// 重建等于要改所有引用点）。
///
/// **设备指纹的处理（本轮闭环）**：`clear_account` 的 `AUTH_COOKIE_NAMES` 里也
/// 包含 `buvid3`，所以这次登出会连游客设备指纹一起过期。它不影响"已登出"这个
/// 结论（`SESSDATA`/`bili_jct` 都没了，写接口不可能再以原账号成功），但**本次
/// 进程内**后续匿名请求（推荐流/搜索）会少一个指纹，更容易被风控 `-352` 拦。
/// 因此登出后要立刻调 `ensure_buvid_cookies()` 重新种一次。
///
/// **补种已改为后台线程**（[`spawn_buvid_reseed`]），调用方在 `logout()` 之后
/// 调它即可。原先是在这里同步 `block_on` 的，而本函数的两个调用点都在
/// **UI 线程**（设置页按钮回调 / UP 空间窗口的 `UpMsg::Logout`）——那会把
/// 消息循环冻结一整个 RTT，被墙时可达数秒，表现为"点退出登录后整个窗口卡住"。
/// 补种失败**不**影响登出结论（身份已经清干净了），只留诊断，所以放后台无损。
pub fn logout() -> Result<(), String> {
    let path = cookie_path();
    if path.exists() {
        remove_file(&path).map_err(|e| e.to_string())?;
    }
    let at = access_token_path();
    if at.exists() {
        remove_file(&at).map_err(|e| e.to_string())?;
    }
    // 运行时凭据：内存缓存 + client 本体一起清（两者必须同进同退，否则
    // "缓存说没登录、client 还能发评论"的错配会换个地方复现）
    clear_access_token_cache();
    Service::get().client().clear_account();
    set_logged_in(false);
    // my_mid 缓存同步清空（退出后"我的空间"判定回到未登录态）
    *MY_MID.get_or_init(|| Mutex::new(None)).lock().unwrap() = None;
    Ok(())
}

/// 登出后**异步**补种 buvid3（理由见 [`logout`] 的文档注释）。
///
/// 为什么独立于 [`logout`]：它要走网络（DNS + TCP + TLS + 请求），而
/// `logout()` 的两个调用点都在 **UI 线程**（设置页的按钮回调、UP 空间窗口的
/// `UpMsg::Logout`）——同步 `block_on` 会把消息循环冻结一整个 RTT，被墙/
/// 黑洞时可达数秒，表现为"点了退出登录之后整个窗口卡住"。
///
/// 补种本身**不影响登出结论**（失败只记诊断），所以放到后台线程正合适：
/// 副作用仅限于"匿名请求的 buvid 种子"，晚几十毫秒拿到没有任何区别。
pub fn spawn_buvid_reseed() {
    std::thread::spawn(|| {
        let client = Service::get().client();
        // ★ 优先把**落盘的那一对**塞回 jar，而不是重新向 spi 领新的。
        //
        // `logout()` 走 `clear_account()`，它的 `AUTH_COOKIE_NAMES` 含 `buvid3`，
        // 登出会把 jar 里的游客指纹一起清掉。这里若直接 `ensure_buvid_cookies()`，
        // 拿到的是**全新一对** —— 语义上等于"退出登录就换一台设备"，而用户明明
        // 还在同一台机器上。B 站侧看到的是同一用户反复以新设备出现，对风控不利。
        //
        // 补种失败不影响登出结论（身份已清干净），放后台无损。
        if let Some((b3, b4)) = load_buvid() {
            client.set_buvid_cookies(&b3, &b4);
            diag("[auth] 登出后已还原落盘的 buvid 对（同设备复用，未重新申请）");
            return;
        }
        if let Err(e) =
            Service::get().block_on(async { Service::get().client().ensure_buvid_cookies().await })
        {
            diag(format!(
                "[auth] 登出后补种 buvid 失败（本次进程内匿名请求可能更易被风控拦）：{e}"
            ));
            return;
        }
        // 无落盘对（首次运行）→ 这次领到的就是"本机的那一对"，立刻存下来。
        persist_buvid(client);
    });
}

fn cookie_path() -> PathBuf {
    data_dir().join("cookie.txt")
}

// ===================== buvid（设备指纹）持久化 =====================
//
// **为什么必须落盘**：buvid3/buvid4 是 B 站侧的设备指纹。写接口（点赞/投币/
// 收藏/评论）缺它会被风控 `-352` 拒（见 `api/mod.rs` 的 `Service::init`）。
// 此前它只活在 cookie jar 里，而 jar 是**进程内**的：
//   ① 冷启动 → `ensure_buvid_cookies()` 向 `/x/frontend/finger/spi` 领全新一对；
//   ② 登出 → `clear_account()` 把 jar 里的 buvid3 过期 → 补种时又领全新一对。
// 两者叠加的结果是**每次开机、每次登出都换一台"设备"**。B 站的风险模型看的
// 恰恰是"这个指纹是否稳定"，反复换新设备本身就是一个可疑信号。
//
// **为什么不写进 cookie.txt**：`cookie.txt` 是**账号凭据**，`logout()` 会删它。
// buvid 是**设备属性、与账号无关**——登出换账号不该让机器"换脸"。两者生命周期
// 不同，所以分开存（也因此 `logout()` 不会碰这个文件）。
//
// 顺带一个 BiliDesk 踩过的坑（`Services/ApiClient.cs:204-214`）：`spi` 每次
// 都发全新对、**不做 round-trip 校验**。所以落盘的就是"spi 发了什么"，
// 不要为了"验证一下有效性"多打一次接口——那只会多一次风控暴露面。

/// 落盘的 buvid 对。字段名带 `v` 前缀是为了与将来的其它元数据共处一个文件。
#[derive(serde::Serialize, serde::Deserialize)]
struct BuvidFile {
    v3: String,
    v4: String,
}

fn buvid_path() -> PathBuf {
    data_dir().join("buvid.json")
}

/// 读取落盘的 buvid 对。任一为空 / 解析失败都返回 `None`（视为没有，走首次申请）。
pub fn load_buvid() -> Option<(String, String)> {
    let raw = read_to_string(buvid_path()).ok()?;
    let f: BuvidFile = serde_json::from_str(&raw).ok()?;
    if f.v3.trim().is_empty() || f.v4.trim().is_empty() {
        return None;
    }
    Some((f.v3, f.v4))
}

/// 落盘当前 client jar 里的 buvid 对。
///
/// 只在"确实拿到了新对"时调用（首次启动、或无落盘对时的补种）。
/// 复用已有对时**不要**调用：同一份内容反复写盘是无意义的 IO，还平白开一个掉电窗口。
pub(crate) fn persist_buvid(client: &bpi_rs::BpiClient) {
    let Some((v3, v4)) = client.buvid_pair() else {
        return;
    };
    let path = buvid_path();
    let Some(dir) = path.parent() else {
        return;
    };
    if create_dir_all(dir).is_err() {
        return;
    }
    match serde_json::to_string(&BuvidFile { v3, v4 }) {
        Ok(json) => {
            if write(&path, json).is_err() {
                diag("[auth] buvid 落盘失败（下次冷启动会重新申请一对设备指纹）");
            }
        }
        Err(e) => diag(format!("[auth] buvid 序列化失败：{e}")),
    }
}

/// 供 [`super::Service::init`] 注入 builder 的 cookie 片段。
///
/// 返回 `buvid3=…; buvid4=…`，没有落盘对时返回 `None`。
///
/// **安全性**：builder cookie 里混进 buvid 不会造成误判——`build()` 的
/// `Account::from_cookie_pairs` 需要 SESSDATA + bili_jct + DedeUserID 才算完整
/// 账号，而 `contains_login_cookie` 只认 SESSDATA，所以带 buvid 不会被当成已登录。
pub(crate) fn buvid_cookie_fragment() -> Option<String> {
    let (v3, v4) = load_buvid()?;
    Some(format!("buvid3={v3}; buvid4={v4}"))
}

// ===================== access_token（APP 写接口凭据） =====================
// 点赞/投币走 `app.bilibili.com/x/v2/view/*`，鉴权需 `access_key`（APP 登录
// 令牌）。TV 扫码登录与短信登录返回它，web 扫码登录没有。持久化到
// `core/storage::data_dir()`（`%LOCALAPPDATA%`，非临时目录），
// 应用启动时注入 BpiClient。

fn access_token_path() -> PathBuf {
    data_dir().join("access_token.txt")
}

/// access_token 内存缓存，语义与 [`LOGGED_IN`] 一致：**高频路径不读文件**。
///
/// 为什么需要：`live_room_by_area`（直播页无限滚动，每翻一页一次）每次都
/// `fs::read_to_string`，把一次磁盘 IO 放进了翻页关键路径。文件本身只有
/// 登录/登出两个时刻会变，读一次缓存住即可。
///
/// 三个状态必须区分（用 `Option<Option<String>>` 的三态）：
/// - `None`      = 本进程还没查过 → 懒加载读文件
/// - `Some(None)` = 查过了，**没有** token → 不再读文件
/// - `Some(Some(t))` = 查过了，有 token（登录/启动注入时写入）
///
/// 少了中间那态（比如直接用 `Option<String>`）就会把"确实没有"和"还没查"
/// 混为一谈，未登录用户每翻一页继续读文件——优化白做。
static ACCESS_TOKEN: OnceLock<Mutex<Option<Option<String>>>> = OnceLock::new();

fn access_token_cell() -> &'static Mutex<Option<Option<String>>> {
    ACCESS_TOKEN.get_or_init(|| Mutex::new(None))
}

/// 写入缓存（登录成功 / 启动注入）
fn set_access_token_cache(token: &str) {
    *access_token_cell().lock().unwrap() = Some(Some(token.to_string()));
}

/// 清空缓存（logout）：回到"没有 token"的已查状态，下次访问不会去读文件
/// （文件这时已经被删了，读也是白读）。
fn clear_access_token_cache() {
    *access_token_cell().lock().unwrap() = Some(None);
}

/// 持久化 access_token
fn save_access_token(token: &str) -> Result<(), String> {
    let path = access_token_path();
    create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    write(&path, token).map_err(|e| e.to_string())?;
    // 先落盘再进缓存：缓存写入成功而落盘失败会得到"本次运行能点赞、重启就没了"
    // 的迷惑状态，顺序反过来（落盘失败 → `?` 提前返回 → 缓存不更新）语义一致。
    set_access_token_cache(token);
    Ok(())
}

/// 读取已保存 access_token（无则 None）。走内存缓存，不每次读文件。
pub fn load_access_token() -> Option<String> {
    let mut guard = access_token_cell().lock().unwrap();
    if let Some(cached) = guard.as_ref() {
        return cached.clone();
    }
    // 首次访问：读一次文件（带 trim 空串过滤），结果写回缓存
    let loaded = read_to_string(access_token_path())
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string());
    *guard = Some(loaded.clone());
    loaded
}

/// 把 access_token 应用到运行时 client
pub fn apply_access_token(token: &str) -> Result<(), String> {
    Service::get().client().set_access_token(token);
    set_access_token_cache(token);
    Ok(())
}
