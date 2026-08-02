//! 登录服务：扫码登录（二维码生成 + 状态轮询 + cookie 持久化）
//!
//! cookie 存 `%TEMP%/bili-rs/cookie.txt`（与 cdn.rs 配置同目录）。
//! 应用启动时 Service::init 读取并注入 BpiClient；登录成功后即时
//! 应用到运行时 client（set_account_from_cookie_str）。

use std::path::PathBuf;

use bpi_rs::login::{
    LoginAppSmsCodeParams, LoginAppSmsLoginParams, LoginQrPollParams, login_session_id,
};
use bpi_rs::AppSigner;

use super::Service;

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

/// 生成二维码：拉取 B站二维码 URL → 渲染 PNG 到临时文件
pub fn qr_generate() -> Result<QrLogin, String> {
    let service = Service::get();
    service.block_on(async {
        let data = service
            .client()
            .login()
            .qr_generate()
            .await
            .map_err(|e| e.to_string())?;
        let png_path = std::env::temp_dir()
            .join("bili-rs")
            .join("login-qr.png");
        std::fs::create_dir_all(png_path.parent().unwrap()).map_err(|e| e.to_string())?;
        crate::qr::render_to_file(&data.url, &png_path)?;
        Ok(QrLogin {
            qrcode_key: data.qrcode_key,
            qr_png_path: png_path,
        })
    })
}

/// 轮询二维码状态。成功时保存并应用 cookie。
pub fn qr_poll(qrcode_key: &str) -> Result<QrPollState, String> {
    let service = Service::get();
    service.block_on(async {
        let params = LoginQrPollParams::new(qrcode_key).map_err(|e| e.to_string())?;
        let data = service
            .client()
            .login()
            .qr_poll(params)
            .await
            .map_err(|e| e.to_string())?;
        match data.code {
            // 0 = 扫码确认成功，cookies 为 (name, value) 对
            0 => {
                let cookie_str = data
                    .cookies
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                if !cookie_str.is_empty() {
                    save_cookie(&cookie_str)?;
                    apply_cookie(&cookie_str)?;
                }
                Ok(QrPollState::Success)
            }
            86101 => Ok(QrPollState::Pending), // 未扫码
            86090 => Ok(QrPollState::Scanned), // 已扫码，待确认
            86038 => Ok(QrPollState::Expired), // 过期
            code => Ok(QrPollState::Failed(format!("{code}: {}", data.message))),
        }
    })
}

// ===================== 短信验证码登录（APP 端接口 + AppSigner 签名） =====================
// 需登录的 B 站 APP 接口走 appkey/ts/sign 签名（PiliPlus 同款 Android 密钥）。
// 流程：misc 取 buvid → app_sms_code 发验证码（返回 captcha_key）→
// login_with_app_sms 用验证码换取 cookie。B 站对短信登录常强制人机验证，
// 触发时（recaptcha_url 非空）直接提示改用扫码登录。

/// 中国大陆手机区号代码（B 站 app_sms 的 cid 参数）
const SMS_CID: &str = "86";

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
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
        let params = LoginAppSmsCodeParams::new_signed(
            tel,
            SMS_CID,
            &buvid,
            lsi,
            &signer,
            ts,
        )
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
pub fn save_cookie(cookie: &str) -> Result<(), String> {    let path = cookie_path();
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&path, cookie).map_err(|e| e.to_string())
}

/// 读取已保存 cookie（无则 None）
pub fn load_cookie() -> Option<String> {
    std::fs::read_to_string(cookie_path())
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

/// 是否已登录（基于持久化 cookie 文件存在）
pub fn is_logged_in() -> bool {
    load_cookie().is_some()
}

/// 当前登录用户信息（未登录返回 None）
#[derive(Debug, Clone, PartialEq)]
pub struct LoginUser {
    pub uname: String,
    pub face: String,
    /// B站用户 mid（查询收藏夹等接口需要）
    pub mid: u64,
}

/// 拉取当前登录用户信息（nav 接口）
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
            Some(LoginUser {
                uname: nav.uname.unwrap_or_default(),
                face: nav.face.unwrap_or_default(),
                mid: nav.mid.map(|m| m.get()).unwrap_or(0),
            })
        } else {
            None
        })
    })
}

/// 退出登录：删除持久化 cookie。
///
/// 注意：当前运行实例的 BpiClient 仍持有已注入的 cookie（bpi-rs
/// 无运行时清理接口），但推荐流/搜索/播放均不需登录；需要登录的
/// 接口（收藏/历史/评论）在下次启动时会按新 cookie 状态执行。
pub fn logout() -> Result<(), String> {
    let path = cookie_path();
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn cookie_path() -> PathBuf {
    std::env::temp_dir().join("bili-rs").join("cookie.txt")
}
