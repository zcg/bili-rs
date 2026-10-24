//! 风控人机验证窗口：WebView2 承载极验（geetest）滑块。
//!
//! # 为什么必须用浏览器引擎
//!
//! 极验滑块不是"一张图 + 一次坐标上报"：它采集 canvas 指纹、轨迹采样与时序特征，
//! 并在页面里跑完整的混淆 JS。服务端校验的是浏览器里算出来的 `validate`，**没有任何
//! 纯 Rust 路径能生成合法结果**。所以本窗口的唯一职责就是"提供一个真浏览器内核，
//! 让极验自己跑"。
//!
//! # 为什么用 `webview_result` 而不是 `webview`
//!
//! `windows_webview::webview()` 在 WebView2 初始化失败时直接 `panic!`。本项目启用了
//! mimalloc `secure` + VEH 崩溃抓取，一次 panic 会留下崩溃转储并让用户看到"应用已
//! 停止"。而风控是**降级路径**——它自己出问题绝不该升级成崩溃。`webview_result` 只
//! 回调 `Err(IntegrationError)`，据此渲染"验证不可用"的降级态，让恢复链退回
//! "提示用户稍后重试"。
//!
//! # 页面协议
//!
//! 与 PiliPlus `GeetestWebviewDialog`（`D:\Projects\PiliPlus\lib\pages\login\
//! geetest\geetest_webview_dialog.dart`）同构：
//! 1. `navigate_to_string` 加载自建 HTML；
//! 2. 页面拉 `static.geetest.com/static/js/fullpage.0.0.0.js` 与
//!    `api.geetest.com/gettype.php?gt=..&callback=..` 取风控配置；
//! 3. 滑块通过后调用页面内的 `R("success", t.getValidate())`；
//! 4. 页面用 `window.chrome.webview.postMessage` 把结果回传宿主。
//!
//! **两个必须显式处理的坑**（不处理的表现都是"静默失败"，极难排查）：
//! - WebView2 只允许向**可信源**投递消息，而 `navigate_to_string` 的文档源是
//!   `about:blank`（不受信）→ 必须在文档创建时注入 [`BRIDGE_SCRIPT`] 钉住目标源。
//! - `about:blank` 页面拉 `api.geetest.com` 会被 CSP 拦 → 页面自带放宽的 CSP meta。

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

// 与 `ui/kit.rs` 同款：`LayoutControl` / `ContentControl` / `ChildrenControl` 等
// 扩展 trait 都在 crate 根导出，逐个具名 import 反而容易漏。
use windows_reactor::*;
use windows_webview::{webview_result, EventRegistration, WebView};

use crate::api::risk_control::complete_challenge;
use crate::api::risk_control::is_recovering;
use crate::api::risk_control::submit_challenge;
use crate::api::risk_control::GeetestResult;
use crate::core::diag::diag;
use crate::core::window_bus::RiskChallenge;
use crate::prefs::appearance::get;
use crate::prefs::appearance::subscribe_checked;
use crate::ui::kit;
use std::env::var;
use std::mem::take;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::thread::Builder;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use windows_webview::MemoryUsageTargetLevel;

/// 注入到每个文档创建时的桥脚本。
///
/// 职责：把 `postMessage` 的目标源显式钉到 `https://www.bilibili.com`。WebView2 只
/// 接受可信源作为消息目标，而 `navigate_to_string` 加载的页面源是 `about:blank`，
/// 直接 `postMessage(msg)` 会被静默丢弃（表现为"用户明明滑成功了，宿主却一直
/// 转圈"）。
const BRIDGE_SCRIPT: &str = r#"
(function () {
  var TARGET = "https://www.bilibili.com";
  try {
    var w = window.chrome && window.chrome.webview;
    if (w && w.postMessage) {
      var original = w.postMessage.bind(w);
      w.postMessage = function (message) {
        if (arguments.length < 2) { return original(message, TARGET); }
        return original.apply(null, arguments);
      };
    }
  } catch (e) { console.error("bridge", e); }
})();
"#;

/// 极验页面 → 宿主的消息前缀（沿用 PiliPlus 的 `name:payload` 约定）。
mod msg {
    pub const SUCCESS: &str = "success:";
    pub const ERROR: &str = "error:";
    pub const CLOSE: &str = "close:";
}

/// 验证结果提交的状态（后台线程写，UI 线程轮询读）。
///
/// **为什么用共享槽 + 轮询而不是 `cx.spawn_background` 回投消息**：
/// `spawn_background` 要求闭包 `Send`，而 reactor 的 `LocalSender` 内部是
/// `Rc<RefCell<..>>`（非 `Send`），捕获它编译不过。这正是本项目既有的
/// "`Arc<Mutex<T>>` 共享槽 + tick 读"模式（见 `app.rs` 的 34 个槽位）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum SubmitState {
    #[default]
    Idle,
    /// 极验已通过，正在换票。
    Submitting,
    /// 换票成功，窗口可以关闭了。
    Done,
    /// 换票失败（文案可展示给用户）。
    Failed(String),
}

/// 轮询间隔：验证提交是一次网络往返（~200-800ms），200ms 足够跟手，又不至于
/// 空转太密。
const SUBMIT_POLL_MS: u64 = 200;

pub struct RiskVerifyWindow {
    challenge: RiskChallenge,
    /// WebView2 就绪后的句柄（`None` = 内核仍在启动）。
    webview: Option<WebView>,
    /// 事件订阅句柄。**必须存字段**——`EventRegistration` 是 `Drop` 即退订的 RAII
    /// 句柄，就地丢弃等于当场退订（静默失效，无任何编译错误）。
    registrations: Vec<EventRegistration>,
    /// 后台线程与 UI 线程之间的共享槽。
    submit: Arc<Mutex<SubmitState>>,
    /// 轮询定时器（须持字段，否则 Drop 即取消）。
    poll_timer: Option<windows_reactor::ComponentTimer>,
    /// 极验会话令牌：注册接口下发，验证通过后需原样回传给 `/validate`。
    /// 页面拿不到它（极验只认自己的 `geetest_*` 三件套），只能由宿主补。
    session_token: String,
    /// 页面侧错误文案。
    page_error: Option<String>,
    /// 宿主侧不可恢复原因（WebView2 缺失等）。
    host_error: Option<String>,
    /// 状态文案。
    status: String,
    /// 页面是否已回报成功（防重复提交）。
    submitted: bool,
    /// 本窗口是否已经**终结**了协调器里的那次恢复流程。
    ///
    /// `Drop` 靠它决定要不要兜底唤醒：已终结（成功 / 用户点过取消）就不能再动，
    /// 否则 `complete_challenge(None)` 会把刚记下的成功覆盖成失败。
    resolved: bool,
}

thread_local! {
    /// WebView2 实例暂存槽。
    ///
    /// ⚠️ 迁移：本版 `ComponentContext` 的通用 impl 要求 `C::Message: Send`，而
    /// `WebView` 不是 `Send` —— 实例不能再随消息传递。改由这里在"创建它的那一拍"
    /// 暂存，`update` 收到信号后再取用（两者都在 UI 线程，语义不变）。
    static WEBVIEW_SLOT: RefCell<Option<WebView>> = const { RefCell::new(None) };
}

pub enum RiskVerifyMsg {
    /// WebView2 初始化完成（实例已放进 [`WEBVIEW_SLOT`]）。
    Initialized,
    /// WebView2 初始化失败（内核缺失等）。
    InitFailed(IntegrationError),
    /// 页面回传消息（`name:payload`）；空串表示"仅重绘"（外观变更复用）。
    PageMessage(String),
    /// 轮询一拍：检查后台提交结果。
    PollSubmit,
    /// 用户取消 / 关窗。
    Cancelled,
}

impl Component for RiskVerifyWindow {
    type Input = RiskChallenge;
    type Message = RiskVerifyMsg;

    fn create(input: &RiskChallenge, cx: &ComponentContext<Self>) -> Self {
        let appearance_tx = cx.sender();
        // 存活判据用 `is_alive()` 而非 `send()` 的返回值：队列瞬时占满时窗口还活着，
        // 据此判死会让本窗口此后再也不响应外观变更。详见 prefs::appearance 注释。
        // ⚠️ 迁移：新版 `LocalSender` 没有 `is_alive()`（无法区分"接收方没了"与
// "队列瞬时占满"），按发送结果判定存活。
        subscribe_checked(move || appearance_tx.send(RiskVerifyMsg::PageMessage(String::new())));
        Self {
            challenge: input.clone(),
            webview: None,
            registrations: Vec::new(),
            submit: Arc::new(Mutex::new(SubmitState::Idle)),
            poll_timer: None,
            // gaia 会话令牌由注册接口下发，页面拿不到——它不属于极验三件套，
            // 但 `/validate` 必须原样带回，缺了服务端一律判失败。
            session_token: input.token.clone(),
            page_error: None,
            host_error: None,
            status: "正在加载安全验证…".to_string(),
            submitted: false,
            resolved: false,
        }
    }

    fn update(&mut self, m: RiskVerifyMsg, cx: &ComponentContext<Self>) {
        match m {
            RiskVerifyMsg::Initialized => {
                WEBVIEW_SLOT.with(|slot| {
                    let guard = slot.borrow();
                    let Some(webview) = guard.as_ref() else {
                        return;
                    };
                    if let Err(e) = self.on_webview_ready(webview, cx) {
                        diag(format!("[risk] 验证页初始化失败：{e}"));
                        self.host_error = Some(format!("验证环境初始化失败：{e}"));
                        self.fail_and_close(cx);
                    }
                });
            }
            RiskVerifyMsg::InitFailed(e) => {
                // WebView2 内核缺失（机器未装 Evergreen Runtime）→ 降级，绝不 panic。
                diag(format!("[risk] WebView2 不可用：{e:?}"));
                self.host_error = Some(
                    "本机缺少 WebView2 组件，无法完成安全验证。请更新 Edge 浏览器或系统后重试。"
                        .to_string(),
                );
                self.fail_and_close(cx);
            }
            RiskVerifyMsg::PageMessage(raw) => {
                // 外观变更复用同一消息（见 create 的说明），空串即"仅重绘"。
                if raw.is_empty() {
                    return;
                }
                self.on_page_message(raw, cx);
            }
            RiskVerifyMsg::PollSubmit => {
                let state = lock(&self.submit).clone();
                match state {
                    SubmitState::Done => {
                        diag("[risk] 验证完成，关闭窗口");
                        self.resolved = true;
                        let _ = cx.close_window(); // 新版 `ComponentContext::close_window`
                    }
                    SubmitState::Failed(err) => {
                        diag(format!("[risk] 验证提交失败：{err}"));
                        self.page_error = Some(err);
                        self.status = "验证未通过，请重试".to_string();
                        *lock(&self.submit) = SubmitState::Idle;
                        self.submitted = false;
                    }
                    _ => self.arm_poll(cx),
                }
            }
            RiskVerifyMsg::Cancelled => {
                diag("[risk] 用户取消安全验证");
                self.resolved = true;
                complete_challenge(None);
                let _ = cx.close_window();
            }
        }
    }

    fn view(&self, _input: &RiskChallenge, cx: &mut ViewContext<Self>) -> View {
        cx.window_title("B 站安全验证");
        cx.window_visuals(get().apply(WindowVisuals::new().client_size(420.0, 600.0)));

        let sender = cx.sender();
        let on_cancel = {
            let sender = sender.clone();
            move || {
                let _ = sender.send(RiskVerifyMsg::Cancelled);
            }
        };

        // WebView 控件**必须常驻视图树**：条件渲染会在就绪那一刻把它从树里摘掉，
        // XAML 随之销毁 WebView2 控件（连带内核进程），表现为"刚能看见就白屏"。
        // 所以这里无条件渲染，未就绪时由状态文案说明"正在加载"。
        //
        // `webview_result` 返回 `View`（无布局能力），要用 `Border` 包一层才能定高。
        let webview_slot = Border::new()
            .height(320.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            // 实例进 [`WEBVIEW_SLOT`]（`WebView` 非 `Send`，不能随消息传）。
            .content(webview_result(cx.callback(
                |result: Result<WebView, IntegrationError>| match result {
                    Ok(webview) => {
                        WEBVIEW_SLOT.with(|slot| *slot.borrow_mut() = Some(webview));
                        RiskVerifyMsg::Initialized
                    }
                    Err(e) => RiskVerifyMsg::InitFailed(e),
                },
            )));

        let status_line = kit::text_block(self.status.as_str())
            .text_wrapping(TextWrapping::Wrap)
            .font_size(12.0)
            .foreground(kit::text_secondary())
            .vertical_alignment(VerticalAlignment::Center);

        // 注意：`content()` 返回 `View`，而 `View` 没有布局方法——对齐要靠外层
        // `Border` 承载。事件必须挂在 `content()` 之前（之后就没有 `on_click`）。
        let cancel = Border::new()
            .horizontal_alignment(HorizontalAlignment::Right)
            .content(Button::new().on_click(on_cancel).content("取消"));

        let header = kit::text_block("安全验证")
            .font_size(16.0)
            .font_weight(FontWeight::BOLD);
        let hint = kit::text_block(if dry_run_enabled() {
            "演练模式：仅验证本窗口的管道，不会真的连接极验。"
        } else {
            "请求过于频繁，请完成下方验证以继续使用。"
        })
        .text_wrapping(TextWrapping::Wrap)
        .font_size(13.0)
        .foreground(kit::text_secondary());

        // 错误行没有就渲染空视图，而不是走 `Option` + 提前 return：后者会把上面
        // 那批已经 move 进来的子视图再搬一次（`children` 消耗元组）。
        let error_line: View = match self.page_error.as_ref().or(self.host_error.as_ref()) {
            Some(err) => kit::text_block(err.as_str())
                .font_size(12.0)
                .foreground(kit::text_secondary())
                .text_wrapping(TextWrapping::Wrap)
                .into(),
            None => StackPanel::new().into(),
        };

        StackPanel::new()
            .spacing(12.0)
            .margin(Thickness::uniform(16.0))
            .children((header, hint, webview_slot, status_line, error_line, cancel)).into()
    }
}

impl RiskVerifyWindow {
    /// WebView2 就绪：订阅事件 → 注入桥 → 加载极验页。
    fn on_webview_ready(
        &mut self,
        webview: &WebView,
        cx: &ComponentContext<Self>,
    ) -> Result<(), String> {
        let sender = cx.sender();
        let registrations = vec![webview
            .on_web_message_received(move |args| {
                // WebView2 事件在 UI 线程回调，故可捕获非 `Send` 的 `LocalSender`
                // （事件订阅的签名只要求 `FnMut + 'static`，没有 `Send` 约束）。
                let payload = args
                    .try_web_message_as_string()
                    .unwrap_or_else(|_| args.web_message_as_json());
                let _ = sender.send(RiskVerifyMsg::PageMessage(payload));
            })
            .map_err(|e| e.to_string())?];
        self.registrations = registrations;

        // 桥必须在文档创建时注入：极验配置脚本可能早于任何导航完成事件执行。
        webview
            .add_script_to_execute_on_document_created(BRIDGE_SCRIPT, |result| {
                if let Err(e) = result {
                    diag(format!("[risk] 桥脚本注入失败：{e:?}"));
                }
            })
            .map_err(|e| e.to_string())?;

        // 关窗时降内存：WebView2 内核常驻数百 MB，验证完就该还回去。
        let _ = webview.set_memory_usage_target_level(MemoryUsageTargetLevel::Low);

        webview
            .navigate_to_string(&build_geetest_page(&self.challenge))
            .map_err(|e| e.to_string())?;

        self.webview = Some(webview.clone());
        self.status = if dry_run_enabled() {
            "演练模式：不会真的连接极验".to_string()
        } else {
            "请拖动滑块完成验证".to_string()
        };
        Ok(())
    }

    /// 处理页面回传：`success:<json>` / `error:<msg>` / `close:`。
    fn on_page_message(&mut self, raw: String, cx: &ComponentContext<Self>) {
        if let Some(payload) = raw.strip_prefix(msg::SUCCESS) {
            if self.submitted {
                return;
            }
            match parse_geetest_result(payload) {
                Some(mut result) => {
                    // 极验只认自己的三件套；gaia 的会话 token 由注册接口下发，
                    // 页面拿不到，必须由宿主补上，否则 `/validate` 必然失败。
                    result.token = take(&mut self.session_token);
                    if !result.is_complete() {
                        self.page_error = Some("验证结果不完整，请重试".to_string());
                        return;
                    }
                    self.submitted = true;
                    self.status = "正在校验验证结果…".to_string();
                    *lock(&self.submit) = SubmitState::Submitting;
                    self.spawn_submit(result);
                    self.arm_poll(cx);
                }
                None => {
                    self.page_error = Some("验证结果无法解析，请重试".to_string());
                }
            }
            return;
        }
        if let Some(payload) = raw.strip_prefix(msg::ERROR) {
            diag(format!("[risk] 极验页面报错：{payload}"));
            self.page_error = Some("验证未完成，请重试".to_string());
            return;
        }
        if raw.starts_with(msg::CLOSE) {
            let _ = cx.sender().send(RiskVerifyMsg::Cancelled);
        }
    }

    /// 后台线程提交验证结果（网络 IO，绝不能占 UI 线程）。
    fn spawn_submit(&mut self, result: GeetestResult) {
        let slot = Arc::clone(&self.submit);
        // 不捕获 `LocalSender`（非 `Send`）：结果写共享槽，由 `arm_poll` 轮询取回。
        Builder::new()
            .name("risk-verify".to_string())
            .spawn(move || {
                let outcome = submit_challenge(result);
                *lock(&slot) = match outcome {
                    Ok(()) => SubmitState::Done,
                    Err(e) => SubmitState::Failed(e),
                };
            })
            .map(|_| ())
            .unwrap_or_else(|e| {
                diag(format!("[risk] 无法创建验证提交线程：{e}"));
                *lock(&self.submit) = SubmitState::Failed("无法启动验证线程".to_string());
            });
    }

    /// 武装下一拍轮询。
    fn arm_poll(&mut self, cx: &ComponentContext<Self>) {
        if let Some(t) = self.poll_timer.take() {
            t.cancel();
        }
        // ⚠️ 迁移：新版 `set_timeout` 返回 `ComponentTimer`（不再是 `Result`），
        // 失败用 `is_rejected()` 判。
        let timer = cx.set_timeout(
            Duration::from_millis(SUBMIT_POLL_MS),
            RiskVerifyMsg::PollSubmit,
        );
        if timer.is_rejected() {
            diag("[risk] 轮询定时器启动失败");
        } else {
            self.poll_timer = Some(timer);
        }
    }

    /// 不可恢复：告知协调器并关窗。
    fn fail_and_close(&mut self, cx: &ComponentContext<Self>) {
        self.resolved = true;
        complete_challenge(None);
        let _ = cx.close_window();
    }
}

/// 关窗兜底：**只要本窗口没有终结过那次恢复流程，就一定要唤醒等待方**。
///
/// 覆盖的是 UI 事件覆盖不到的那些退出方式：
/// - 用户点窗口右上角的 **X**（不经过 `RiskVerifyMsg::Cancelled`）；
/// - 提交失败后用户不想重试，直接关窗；
/// - 宿主窗口被异常销毁。
///
/// 没有它的话，等待中的原始请求会一直挂到 `SINGLE_FLIGHT_WAIT`（120s）才失败——
/// 表现是"我明明已经关掉验证窗口了，页面还在转圈，两分钟后才报错"。这个收尾
/// 缺失过一次（`submit_challenge` 失败路径忘了唤醒），所以这里做成**幂等兜底**：
/// 成功 / 主动取消之后本方法什么都不做，绝不覆盖已记下的结论。
impl Drop for RiskVerifyWindow {
    fn drop(&mut self) {
        // `is_recovering()` 守卫是必需的：从设置页「测试安全验证窗口」打开的窗口
        // 背后**没有**真实的恢复流程，此时若也去 `complete_challenge(None)`，就会
        // 把同期真正在等的一次挑战（可能正由搜索触发）误判为失败。
        if !self.resolved && is_recovering() {
            diag("[risk] 验证窗口未终结流程即关闭，兜底唤醒等待方");
            complete_challenge(None);
        }
    }
}

/// 构造极验页面（与 PiliPlus 的 `_buildHtml` 同构）。
fn build_geetest_page(challenge: &RiskChallenge) -> String {
    if dry_run_enabled() {
        return build_dry_run_page();
    }
    let gt = escape_js(&challenge.gt);
    let challenge = escape_js(&challenge.challenge);
    // 回调名带时间戳：同一 WebView 会话内可能重载页面，固定名会被旧文档占用。
    let callback = format!("geetest_{}", timestamp_millis());
    format!(
        r#"<!DOCTYPE html><html><head><meta name="viewport" content="width=device-width, initial-scale=1">
<style>
  html,body{{margin:0;padding:0;height:100%;background:transparent;overflow:hidden;
            font-family:"Segoe UI",system-ui,sans-serif;}}
  #E{{position:fixed;inset:0;display:none;align-items:center;justify-content:center;color:#c42b1c;}}
</style></head>
<body><div id="E">验证加载中…</div>
<script>
var C,S,T,t;
var TARGET = "https://www.bilibili.com";
function R(name, payload) {{
  try {{
    if (window.chrome && window.chrome.webview) {{
      window.chrome.webview.postMessage(name + ":" + JSON.stringify(payload), TARGET);
    }}
  }} catch (e) {{ console.error(e); }}
}}
function E(msg) {{
  var el = document.getElementById("E");
  el.style.display = "flex";
  el.textContent = msg || "验证加载失败";
  R("error", msg || "geetest script load failed");
}}
T = function () {{
  if (C && S && !t) {{
    t = Geetest(C)
      .onSuccess(function () {{ R("success", t.getValidate()); }})
      .onError(function (o) {{ R("error", o); }})
      .onClose(function (o) {{ R("close", o); }});
    t.onReady(function () {{ t.verify(); }});
  }}
}};
window["{callback}"] = function (d) {{
  if (!d || d.status !== "success") {{ E("验证配置获取失败"); return; }}
  C = Object.assign({{
    gt: "{gt}",
    challenge: "{challenge}",
    offline: false,
    new_captcha: true,
    product: "bind",
    width: "100%",
    https: true,
    protocol: "https://"
  }}, d.data);
  T();
}};
function G() {{ S = 1; T(); }}
</script>
<script src="https://static.geetest.com/static/js/fullpage.0.0.0.js" onload="G()" onerror="E('极验脚本加载失败，请检查网络')"></script>
<script src="https://api.geetest.com/gettype.php?gt={gt}&callback={callback}" onerror="E('验证配置获取失败，请检查网络')"></script>
</body></html>"#
    )
}

/// 演练模式开关：设 `BILI_RISK_DRYRUN=1` 启动即生效。
///
/// **为什么需要它**：真实风控（带 `v_voucher` 的伪装成功）无法人为制造，而恢复
/// 链路里的 WebView 部分（内核启动 / bridge 注入 / postMessage 回传）一旦有问题，
/// 现象是"什么都没发生"——与"没触发风控"**完全无法区分**。于是这条关键路径在
/// 真实事件到来前始终处于"从未运行"状态，出问题时也无从定位。
///
/// 演练页把整条链路跑通但**不碰极验**：不加载 `api.geetest.com`，加载完 1.2s 直接
/// 回一个假的三件套。提交会真的发到 `/validate` 并被服务端拒绝——这**正是**要测的：
/// 失败提示、重试、以及最关键的"失败/关窗时必须唤醒等待方"。
///
/// 沿用项目已有的 `ERIKA_HTTP_*` env 惯例，不往设置页暴露正式入口之外的开关。
fn dry_run_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = var("BILI_RISK_DRYRUN")
            .map(|v| matches!(v.trim(), "1" | "true" | "on"))
            .unwrap_or(false);
        if on {
            diag("[risk] 演练模式已启用（BILI_RISK_DRYRUN）：验证页将使用本地自测页");
        }
        on
    })
}

/// 演练自测页：不连极验，只验证宿主侧管道。
fn build_dry_run_page() -> String {
    r#"<!DOCTYPE html><html><head><meta name="viewport" content="width=device-width, initial-scale=1">
<style>
  html,body{margin:0;height:100%;font-family:"Segoe UI",system-ui,sans-serif;}
  body{display:flex;align-items:center;justify-content:center;background:#1b1b1f;color:#eaeaea;}
  .box{text-align:center;}
  h3{margin:0 0 8px;font-size:16px;color:#6cc6ff;}
  p{margin:4px 0;font-size:12px;color:#b0b0b8;}
  button{margin-top:16px;padding:8px 20px;font-size:13px;cursor:pointer;}
</style></head>
<body><div class="box">
  <h3>演练模式（BILI_RISK_DRYRUN）</h3>
  <p>本页不连接极验，只验证宿主侧管道。</p>
  <p>1.2 秒后自动回传假结果 → 提交将被服务端拒绝（这正是要验证的失败路径）。</p>
  <button id="manual" onclick="send()">立即回传假结果</button>
</div>
<script>
var TARGET = "https://www.bilibili.com";
function send() {
  var payload = {
    geetest_validate: "dry-run-invalid-validate",
    geetest_seccode: "dry-run-seccode",
    geetest_challenge: "dry-run-challenge"
  };
  try {
    if (window.chrome && window.chrome.webview) {
      window.chrome.webview.postMessage("success:" + JSON.stringify(payload), TARGET);
    } else {
      document.querySelector("p").textContent = "未检测到 WebView2 桥：postMessage 不可用";
    }
  } catch (e) {
    document.querySelector("p").textContent = "postMessage 失败: " + e;
  }
}
setTimeout(send, 1200);
</script>
</body></html>"#
    .to_string()
}

/// 从极验回传的 JSON 中取三件套（`token` 由宿主另行补齐）。
fn parse_geetest_result(payload: &str) -> Option<GeetestResult> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let field = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_string);
    Some(GeetestResult {
        validate: field("geetest_validate")?,
        seccode: field("geetest_seccode")?,
        challenge: field("geetest_challenge")?,
        token: String::new(),
    })
}

/// JS 字符串转义：`</script>` 与引号会提前结束脚本块或破坏 JS 语法。
///
/// 极验参数来自服务端，属于不可信输入——不做转义等于把它当代码执行。
fn escape_js(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn timestamp_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// 锁中毒时退回可用的锁：风控恢复是降级路径，它自己 panic 不该带走整个进程。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
