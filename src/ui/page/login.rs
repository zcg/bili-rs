//! 扫码登录弹窗（overlay：遮罩 + 居中卡片）
//!
//! 状态机由 `Phase` 驱动：Generating → Show（扫码）→ Scanned（待确认）
//! → Success / Expired / Error。二维码生成走后台线程（spawn_background），
//! 状态轮询用「spawn_background 自唤醒链」：后台线程睡 2s 后发回一次轮询结果，
//! update 处理完再决定是否续接下一条链。
//!
//! 登录成功：cookie 已由 api::auth 持久化并注入运行时 client，
//! 通过 `on_logged_in` 通知 app 刷新登录态，随后自动关闭弹窗。

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_reactor::*;

use crate::api;
use crate::api::auth::{QrLogin, QrPollState};
use crate::ui::kit;
use crate::core::diag::diag;
use std::thread::sleep;

// 文字 / 品牌色 / 弹窗面板底色，一律走 `crate::ui::kit` 的调色板真源（跟随系统
// 明暗的函数）。本文件此前自带一份拷贝：文字是写死的近白，面板是写死的深色，
// 浅色主题下就成了"深底压深字"，一个字都读不出来。
/// 短信验证码重发冷却（秒）。服务端本就按手机号限频，前端也压一段：
/// 按钮只判 Loading 的话，发码成功后仍能连点，等于主动把手机号送进风控。
const SMS_COOLDOWN_SECS: u32 = 60;

/// 弹窗淡入里"复位 → 抬回"两拍之间的间隔（ms）。
///
/// 必须分成两拍：同一次渲染里直接给出终值，元素就是一帧直接出现，没有任何
/// 属性变化可补间。16ms（≈ 一帧）足够让遮罩与卡片先完成挂载。
/// 补间时长不在这里：走 `kit::motion(kit::MotionRole::Overlay)`，跟「外观」里的
/// 动画档位走（标准档 180ms —— 浮层从无到有比页面切换更该被看见）。
const DIALOG_FADE_DELAY_MS: u64 = 16;

/// 卡片入场的起始下移量（DIP）：从下方 12px 补间到位，配合淡入形成"落下"感。
const DIALOG_RISE_DIP: f64 = 12.0;

/// 登录弹窗内部状态机
#[derive(Clone, PartialEq)]
enum Phase {
    /// 弹窗关闭
    Closed,
    /// 生成二维码中
    Generating,
    /// 显示二维码，等待扫码
    Show { key: String, png: String },
    /// 已扫码，待手机确认
    Scanned { key: String, png: String },
    /// 二维码过期
    Expired { key: String, png: String },
    /// 登录成功
    Success,
    /// **还没走到"登录"**就失败：二维码本身没生成出来（网络 / 签名 / 写临时文件）。
    ///
    /// 与 [`Phase::Error`] 分开是因为提示语完全不同：这里用户一次都没扫码，弹一个
    /// "登录失败"会让他以为是自己操作错了（密码错了？码扫歪了？），而实际要做的是
    /// 检查网络再重试。
    QrFailed(String),
    /// 登录失败（扫码轮询 / 短信流程里的失败）
    Error(String),
}

/// 二维码数据（后台线程返回值）
#[derive(Clone, PartialEq)]
struct QrData {
    key: String,
    png: String,
}

impl From<QrLogin> for QrData {
    fn from(q: QrLogin) -> Self {
        Self {
            key: q.qrcode_key,
            png: q.qr_png_path.to_string_lossy().into_owned(),
        }
    }
}

/// 短信「发送验证码 / 登录」的异步状态（原 use_mutation 的 MutationState）
#[derive(Clone, Default, PartialEq)]
enum SmsState {
    #[default]
    Idle,
    Loading,
    Success,
    Error(String),
}

/// 登录弹窗组件（原 login_dialog 里的 hooks 全部搬到这里）
pub struct LoginDialog {
    /// 状态机
    phase: Phase,
    /// 轮询任务（Some((key, png)) = 正在轮询该二维码）
    poll: Option<(String, String)>,
    /// 自唤醒链是否已挂起：保证同一时刻只有一条 tick 链，重复 arm 会让轮询频率翻倍
    tick_armed: bool,
    /// 轮询链代次（`on_open` 时 +1）。复位 `tick_armed` 后，旧会话那条已经在睡的
    /// tick 仍会送达——只有比对代次才能把它丢掉；否则它会认领新链的状态位，两条链
    /// 交替接力，轮询频率直接翻倍。
    tick_gen: u64,
    /// `LoginInput::open` 的镜像——`update` 拿不到 input，只能靠它判断弹窗是否还开着
    open: bool,
    /// 短信登录 tab
    sms_tab: bool,
    /// 输入非受控（值存 Arc<Mutex>，渲染读；发送/登录时读最新）
    sms_phone: Arc<Mutex<String>>,
    sms_code: Arc<Mutex<String>>,
    /// 发码返回的 captcha_key（登录接口需要；后台线程写入）
    sms_captcha: Arc<Mutex<Option<String>>>,
    sms_send: SmsState,
    sms_login: SmsState,
    /// 发码冷却剩余秒数（0 = 可再次获取）。服务端本就对短信接口限频，按钮不给
    /// 冷却的话用户连点只会把手机号送进风控名单。
    sms_cooldown: u32,
    /// 冷却自唤醒链持有的定时器。`ComponentTimer` 是 `#[must_use]` 且 **drop 即
    /// 取消投递**，所以每一环都必须存进字段里捧着，不能就地丢弃。
    sms_timer: Option<ComponentTimer>,
    /// app 侧回调（父层每次渲染都可能换闭包身份，随 input 一起同步）
    on_close: Callback<()>,
    on_logged_in: Callback<()>,
    /// 弹窗入场进度（0 = 刚打开，1 = 就位）：驱动**遮罩的 `opacity`** 与
    /// **卡片的 `translation`**，各配合同元素上的 `*_transition` 得到补间
    /// （见 [`LoginDialog::begin_fade_in`] 与 `view` 里的 mask / card）。
    ///
    /// 卡片本身**不参与**（恒定不透明，见 `view` 里 card 的说明）：这一拍即使
    /// 不来，最坏也只是遮罩不显、卡片停在偏下 12px，弹窗依旧可用。
    fade: f64,
    /// 入场第二拍的定时器。`ComponentTimer` 是 `#[must_use]` 且 **drop 即取消
    /// 投递**，必须存字段捧着；漏了它这一拍就永远不到，弹窗会停在全透明。
    fade_timer: Option<ComponentTimer>,
}

/// 弹窗消息（要 spawn_background，因此必须 Send：共享状态一律用 Arc）
#[derive(Clone)]
pub enum LoginMsg {
    /// 二维码生成结果（后台线程）
    QrGenerated(Result<QrData, String>),
    /// 自唤醒链的心跳（载荷是代次）：后台线程睡 2s 后投递
    Tick(u64),
    /// 一次轮询的结果。**必须带上被轮询的 `qrcode_key`**：刷新二维码 / 重开弹窗
    /// 之后，旧会话发出去的那次轮询仍会送达，不回带 key 就只能拿"当前的 poll"
    /// 去解读它，于是旧结果被套到新二维码上（错标 Scanned/Expired，甚至误触发
    /// `on_logged_in`）。
    Polled(String, Result<QrPollState, String>),
    /// 刷新二维码 / 失败重试
    Regenerate,
    /// 切换扫码 / 短信 tab
    SetSmsTab(bool),
    /// 获取验证码
    SmsSend,
    /// 发码结果
    SmsSent(Result<(), String>),
    /// 发码冷却倒计时的一拍（定时器投递，每秒一次）
    SmsCooldownTick,
    /// 短信登录
    SmsLogin,
    /// 短信登录结果
    SmsLogined(Result<(), String>),
    /// 关闭弹窗
    Close,
    /// 入场第二拍：把 `fade` 抬回 1（见 [`LoginDialog::begin_fade_in`]）
    FadeIn,
}

#[derive(Clone, PartialEq)]
pub struct LoginInput {
    pub open: bool,
    pub on_close: Callback<()>,
    pub on_logged_in: Callback<()>,
}

impl LoginDialog {
    /// 弹窗入场的第一拍：把 `fade` 复位到 0，并排一拍定时器到 `LoginMsg::FadeIn`
    /// 把它抬回 1。
    ///
    /// 这是 WinUI 的**隐式过渡**（`UIElement.OpacityTransition` /
    /// `TranslationTransition`，reactor 只对 `Border` 暴露，见 `windows-rs`
    /// `native/winui/generated.rs` 的 `BorderOpacityTransition` /
    /// `BorderTranslationTransition` 分支）：遮罩以 `opacity = 0`、卡片以"下移
    /// 12px"挂载，下一拍只改这两个属性 —— 组合层自己补间出"背景压暗 + 卡片落位"，
    /// 时长取当前动画档位（标准档 180ms，见 `kit::motion`），不需要逐帧重渲染。
    ///
    /// **卡片刻意不淡入**（它恒定不透明，见 `view` 里 card 的注释）：它是弹窗的
    /// 全部内容，以 `opacity = 0` 挂载而第二拍万一不来，就变成"点了登录按钮什么都
    /// 没发生"。这条链路上的两个可失败点（定时器建不出来、消息没送达）现在都只
    /// 影响外观 —— 遮罩不显 / 卡片偏下 12px —— 不影响可用性。
    fn begin_fade_in(&mut self, cx: &ComponentContext<Self>) {
        // 动画档位设成「关闭」：不复位、不排第二拍 —— 弹窗当帧就位（硬切）。
        // 这里必须挡住，否则弹窗会先以全透明挂载、再等定时器把它抬起来，用户
        // 关掉动画反而会看到一次"延迟出现"。
        if kit::motion(kit::MotionRole::Overlay).is_none() {
            self.fade = 1.0;
            return;
        }
        if let Some(t) = self.fade_timer.take() {
            t.cancel();
        }
        self.fade = 0.0;
        let timer = cx.set_timeout(Duration::from_millis(DIALOG_FADE_DELAY_MS), LoginMsg::FadeIn);
        if timer.is_rejected() {
            // 定时器创不出来（拿不到 DispatcherQueue）：宁可弹窗直接出现，也不能让
            // 它停在全透明上——那就是"点了登录按钮什么都没发生"。
            diag("[login] 入场定时器创建失败，弹窗直接显示");
            self.fade = 1.0;
        } else {
            self.fade_timer = Some(timer);
        }
    }

    /// 打开 / 重新打开弹窗：重置状态并生成新二维码
    fn on_open(&mut self, cx: &ComponentContext<Self>) {
        // 入场动画：必须在状态复位之前启动（`spawn_generate` 之后的任何一条消息
        // 都会重渲染，越早把 fade 复位到 0，首帧越确定是全透明的那一帧）。
        self.begin_fade_in(cx);
        self.phase = Phase::Generating;
        self.poll = None;
        // 旧会话的 tick 链（可能正在 sleep）就此作废：递增代次让它在送达时被丢弃，
        // 同时复位 tick_armed，新二维码的首轮轮询不必再排在旧链后面空等最多 2s。
        self.tick_gen = self.tick_gen.wrapping_add(1);
        self.tick_armed = false;
        // 上一次会话的短信输入（手机号 / 验证码 / captcha_key）必须一并清掉：
        // 这几个 Arc 是 TextBox 的**声明值来源**，只清状态不清 Arc 的话，重开
        // 弹窗会把上次输入的手机号与验证码原样回填（跨会话隐私残留），旧的
        // captcha_key 还会被"登录"按钮继续拿去用。
        self.reset_sms();
        self.spawn_generate(cx);
    }

    /// 清空短信登录的全部会话态（含 Arc 背后的文本：它们是 TextBox 的声明值）
    fn reset_sms(&mut self) {
        self.sms_tab = false;
        self.sms_phone.lock().unwrap().clear();
        self.sms_code.lock().unwrap().clear();
        *self.sms_captcha.lock().unwrap() = None;
        self.sms_send = SmsState::Idle;
        self.sms_login = SmsState::Idle;
        // 注意：`sms_cooldown` 故意不复位——短信限频是服务端按手机号 + 时间窗
        // 计的，重开弹窗就清零等于给"关掉再开"留了一条绕过冷却的后门。倒计时
        // 链会自己走完并在归零时停止。
    }

    /// 续接一秒冷却倒计时（`set_timeout` 自唤醒链：UI 线程定时器，不占线程池）
    fn arm_sms_cooldown(&mut self, cx: &ComponentContext<Self>) {
        if self.sms_cooldown == 0 {
            self.sms_timer = None;
            return;
        }
        let timer = cx.set_timeout(Duration::from_secs(1), LoginMsg::SmsCooldownTick);
        if timer.is_rejected() {
            // 定时器创建失败（拿不到 DispatcherQueue）：宁可把冷却直接归零放行
            // 重发，也不能让按钮永远卡在"xx 秒后可重发"的禁用态上。
            self.sms_cooldown = 0;
            self.sms_timer = None;
        } else {
            self.sms_timer = Some(timer);
        }
    }

    /// 生成二维码（后台线程）
    fn spawn_generate(&self, cx: &ComponentContext<Self>) {
        cx.spawn_background(move |_cancel| {
            LoginMsg::QrGenerated(api::auth::qr_generate().map(QrData::from))
        });
    }

    /// 启动 / 续接 2s 轮询链：任务睡一觉后投递 `Tick`，`update` 收到处理完再 arm 下一个
    fn arm_tick(&mut self, cx: &ComponentContext<Self>) {
        if self.tick_armed {
            return;
        }
        self.tick_armed = true;
        // 把当前代次烙进这一环：on_open 之后旧环送达时会被丢弃
        let generation = self.tick_gen;
        cx.spawn_background(move |_cancel| {
            sleep(Duration::from_secs(2));
            LoginMsg::Tick(generation)
        });
    }

    /// 轮询一次二维码状态（后台线程；结果回带被轮询的 key）
    fn spawn_poll(&self, cx: &ComponentContext<Self>) {
        let Some(key) = self.poll.as_ref().map(|(k, _)| k.clone()) else {
            return;
        };
        cx.spawn_background(move |_cancel| {
            let state = api::auth::qr_poll(&key);
            LoginMsg::Polled(key, state)
        });
    }
}

impl Component for LoginDialog {
    type Input = LoginInput;
    type Message = LoginMsg;

    fn create(input: &LoginInput, cx: &ComponentContext<Self>) -> Self {
        let mut this = Self {
            phase: Phase::Closed,
            poll: None,
            tick_armed: false,
            tick_gen: 0,
            open: input.open,
            sms_tab: false,
            sms_phone: Arc::new(Mutex::new(String::new())),
            sms_code: Arc::new(Mutex::new(String::new())),
            sms_captcha: Arc::new(Mutex::new(None)),
            sms_send: SmsState::Idle,
            sms_login: SmsState::Idle,
            sms_cooldown: 0,
            sms_timer: None,
            on_close: input.on_close.clone(),
            on_logged_in: input.on_logged_in.clone(),
            // 1.0 = 直接就位。若挂载时弹窗已经是打开态，下面 `on_open` 会
            // 立刻把它复位到 0 并排上第二拍（`begin_fade_in`）。
            fade: 1.0,
            fade_timer: None,
        };
        // 组件挂载时弹窗就已经是打开态：补一次「打开」流程
        if input.open {
            this.on_open(cx);
        }
        this
    }

    fn input_changed(&mut self, input: &LoginInput, cx: &ComponentContext<Self>) {
        // 回调身份可能每次父层渲染都变，先同步
        self.on_close = input.on_close.clone();
        self.on_logged_in = input.on_logged_in.clone();
        if input.open == self.open {
            return;
        }
        self.open = input.open;
        if input.open {
            // 打开弹窗 → 重置状态并生成新二维码
            self.on_open(cx);
        } else {
            // 关闭 → 停掉轮询（链在下一个 tick 自然终止，不再续接）
            self.poll = None;
        }
    }

    fn update(&mut self, m: LoginMsg, cx: &ComponentContext<Self>) {
        match m {
            // 二维码生成完成 → 显示 + 登记轮询任务
            LoginMsg::QrGenerated(Ok(d)) => {
                self.poll = Some((d.key.clone(), d.png.clone()));
                self.phase = Phase::Show {
                    key: d.key.clone(),
                    png: d.png.clone(),
                };
                self.arm_tick(cx);
            }
            LoginMsg::QrGenerated(Err(e)) => {
                self.poll = None;
                self.phase = Phase::QrFailed(e);
            }
            // 轮询 tick：有轮询任务且弹窗还开着才继续，否则链到此终止
            LoginMsg::Tick(generation) => {
                // 旧会话（刷新二维码 / 重开弹窗之前）那一环的 tick：直接丢弃。
                // 注意不能顺手复位 tick_armed —— 那样会抢走新链的状态位，
                // 新链再 arm 一次就有两条链交替接力，轮询频率翻倍。
                if generation != self.tick_gen {
                    return;
                }
                self.tick_armed = false;
                if self.open && self.poll.is_some() {
                    self.spawn_poll(cx);
                    self.arm_tick(cx);
                }
            }
            // 轮询结果 → 先验 key 再更新 phase
            LoginMsg::Polled(polled_key, result) => {
                let Some((key, png)) = self.poll.clone() else {
                    return;
                };
                // 结果不属于当前这张二维码（用户刷新 / 重开弹窗后，旧会话这次
                // 轮询才飞回来）：必须丢弃，否则会把旧码的状态标到新码上，
                // Success 甚至会误触发 on_logged_in。
                if key != polled_key {
                    return;
                }
                match result {
                    Ok(QrPollState::Pending) => {} // 继续等
                    Ok(QrPollState::Scanned) => self.phase = Phase::Scanned { key, png },
                    Ok(QrPollState::Success) => {
                        self.poll = None;
                        self.phase = Phase::Success;
                        self.on_logged_in.call(());
                        self.on_close.call(());
                    }
                    Ok(QrPollState::Expired) => {
                        self.poll = None;
                        self.phase = Phase::Expired { key, png };
                    }
                    Ok(QrPollState::Failed(e)) => {
                        self.poll = None;
                        self.phase = Phase::Error(e);
                    }
                    Err(e) => {
                        self.poll = None;
                        self.phase = Phase::Error(e);
                    }
                }
            }
            LoginMsg::Regenerate => self.on_open(cx),
            LoginMsg::SetSmsTab(v) => self.sms_tab = v,
            // 获取验证码（后台线程）：成功后 captcha_key 写入共享槽
            LoginMsg::SmsSend => {
                let tel = self.sms_phone.lock().unwrap().clone();
                if tel.trim().is_empty() {
                    // 原先这里直接 return：点下去毫无反应，用户只能反复点。
                    // 空输入必须把原因显示出来。
                    self.sms_send = SmsState::Error("请先输入手机号".to_string());
                    return;
                }
                self.sms_send = SmsState::Loading;
                let captcha = Arc::clone(&self.sms_captcha);
                cx.spawn_background(move |_cancel| match api::auth::sms_send_code(&tel) {
                    Ok(key) => {
                        *captcha.lock().unwrap() = Some(key);
                        LoginMsg::SmsSent(Ok(()))
                    }
                    Err(e) => LoginMsg::SmsSent(Err(e)),
                });
            }
            LoginMsg::SmsSent(Ok(())) => {
                self.sms_send = SmsState::Success;
                // 发码成功 → 进入 60s 冷却：按钮禁用 + 显示剩余秒数，
                // 避免连点发码（服务端限频，连点只会把手机号送进风控名单）
                self.sms_cooldown = SMS_COOLDOWN_SECS;
                self.arm_sms_cooldown(cx);
            }
            LoginMsg::SmsSent(Err(e)) => self.sms_send = SmsState::Error(e),
            // 冷却倒计时的一拍：递减后再续一秒，归零时 arm 自动收尾（不再定时）
            LoginMsg::SmsCooldownTick => {
                self.sms_cooldown = self.sms_cooldown.saturating_sub(1);
                self.arm_sms_cooldown(cx);
            }
            // 短信登录（后台线程）
            LoginMsg::SmsLogin => {
                let tel = self.sms_phone.lock().unwrap().clone();
                let cd = self.sms_code.lock().unwrap().clone();
                if tel.trim().is_empty() {
                    self.sms_login = SmsState::Error("请先输入手机号".to_string());
                    return;
                }
                if cd.trim().is_empty() {
                    self.sms_login = SmsState::Error("请先输入验证码".to_string());
                    return;
                }
                // 先取出成为局部变量：captcha_key 为空时要在下面写状态，
                // 不能让 MutexGuard 的临时量活到 else 块里跟 self 打架
                let captcha = self.sms_captcha.lock().unwrap().clone();
                let Some(key) = captcha else {
                    // 没取过验证码（或 captcha_key 已随重开弹窗清掉）就点登录：
                    // 原先同样是静默 return，这里把原因显示出来
                    self.sms_login = SmsState::Error("请先获取验证码".to_string());
                    return;
                };
                self.sms_login = SmsState::Loading;
                cx.spawn_background(move |_cancel| {
                    LoginMsg::SmsLogined(api::auth::sms_login(&tel, &cd, &key))
                });
            }
            // 登录成功 → 通知 app 刷新登录态并关弹窗
            LoginMsg::SmsLogined(Ok(())) => {
                self.sms_login = SmsState::Success;
                self.on_logged_in.call(());
                self.on_close.call(());
            }
            LoginMsg::SmsLogined(Err(e)) => self.sms_login = SmsState::Error(e),
            LoginMsg::Close => {
                self.on_close.call(());
            }
            // 入场第二拍：`fade` 0 → 1。遮罩与卡片上已挂着各自的过渡，这一拍只改
            // 值就够（不会重放动画：这条消息只在 `begin_fade_in` 后到达一次）。
            // 万一这条消息没送达：遮罩不显、卡片停在偏下 12px —— 弹窗依旧可用
            // （卡片刻意不参与淡入，见 `view` 里 card 的注释）。
            LoginMsg::FadeIn => {
                self.fade = 1.0;
                // one-shot 定时器 fire 时已 `Stop()` 并取走消息（reactor
                // `ComponentTimer::start` 的 Tick 回调），drop 不会撤掉正在处理的
                // 这条消息；留着则每次开关弹窗捧一个已失效的 timer。
                self.fade_timer = None;
            }
        }
    }

    fn view(&self, input: &LoginInput, cx: &mut ViewContext<Self>) -> View {
        // 弹窗关闭 → 渲染空视图（组件仍在树里，消息照常可达）
        if !input.open {
            return StackPanel::new().into();
        }

        // ===================== 短信登录（APP 接口 + AppSigner 签名） =====================
        // 输入非受控（值存 Arc<Mutex>，渲染读；发送/登录触发重渲染时读最新）
        let sms_phone_val = self.sms_phone.lock().unwrap().clone();
        let sms_code_val = self.sms_code.lock().unwrap().clone();
        // 冷却期优先判定：重开弹窗会把 sms_send 复位成 Idle，但只要冷却没走完，
        // 按钮就该继续显示剩余秒数并保持禁用（否则"关掉再开"就是绕过冷却的后门）。
        let sms_send_btn = if self.sms_cooldown > 0 {
            format!("{}s 后可重发", self.sms_cooldown)
        } else {
            match &self.sms_send {
                SmsState::Loading => "发送中…".to_string(),
                // 冷却走完还停在 Success：说明这条手机号已经发过码，再点就是重发
                SmsState::Success => "重新获取".to_string(),
                _ => "获取验证码".to_string(),
            }
        };
        // 禁用条件：正在发送，或仍在冷却期内。原先只判 Loading，
        // 发码成功后按钮依然可点 → 可连续发码触发风控。
        let sms_send_enabled =
            !matches!(self.sms_send, SmsState::Loading) && self.sms_cooldown == 0;
        let sms_login_btn = match &self.sms_login {
            SmsState::Loading => "登录中…".to_string(),
            // 不带 "✓"：按钮文案里塞一个文本符号冒充图标，字体缺字时会变成方框。
            // 成功态本来也只在极短一瞬存在（下面立刻 `on_close`），文案说清楚即可。
            SmsState::Success => "登录成功".to_string(),
            _ => "登录".to_string(),
        };
        // 发送/登录错误（优先显示登录错误）
        let sms_err = match &self.sms_login {
            SmsState::Error(e) => Some(e.clone()),
            _ => match &self.sms_send {
                SmsState::Error(e) => Some(e.clone()),
                _ => None,
            },
        };
        let sms_body: View = StackPanel::new()
            .spacing(10.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .children((
                // 先把"这个输入框要填什么"讲清楚，再讲这条通道的已知限制。
                // 原先是"中国大陆手机号（短信登录可能触发人机验证，届时请用扫码）"
                // ——一句话里既说输入格式又说故障处理，读起来像"这个框可能用不了"，
                // 而真正的处理动作（改用扫码）在失败之前没有任何可操作的入口。
                kit::text_block(
                    "仅支持中国大陆手机号（+86）。B 站可能要求人机验证，被拦下时请改用扫码登录。",
                )
                .font_size(11.0)
                .foreground(kit::text_secondary())
                .text_wrapping(TextWrapping::Wrap),
                TextBox::new()
                    .text(sms_phone_val)
                    .placeholder_text("手机号")
                    .on_text_changed({
                        let input = Arc::clone(&self.sms_phone);
                        // ⚠️ 新版 `on_text_changed` 的载荷是 `Rc<str>`（不再是 `String`）。
                        move |s: Rc<str>| *input.lock().unwrap() = s.to_string()
                    }),
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((
                        TextBox::new()
                            .text(sms_code_val)
                            .placeholder_text("验证码")
                            .on_text_changed({
                                let input = Arc::clone(&self.sms_code);
                                move |s: Rc<str>| *input.lock().unwrap() = s.to_string()
                            })
                            .horizontal_alignment(HorizontalAlignment::Stretch),
                        Button::new()
                            .is_enabled(sms_send_enabled)
                            .on_click(cx.message(LoginMsg::SmsSend))
                            .content(sms_send_btn),
                    )),
                Button::new()
                    .is_enabled(!matches!(self.sms_login, SmsState::Loading))
                    .on_click(cx.message(LoginMsg::SmsLogin))
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .content(sms_login_btn),
                // 状态提示（发送成功 / 错误）
                match sms_err {
                    // 显式 `View::from`：所有分支都写 `.into()` 时目标类型无从推断（E0283）。
                    Some(e) => View::from(
                        kit::text_block(e)
                            .font_size(12.0)
                            .foreground(kit::accent())
                            .text_wrapping(TextWrapping::Wrap),
                    ),
                    None => {
                        if matches!(self.sms_send, SmsState::Success) {
                            // 只说能确认的事：码发出去了、去哪儿看、多久能重发
                            // （重发倒计时在按钮上）。原先写"5 分钟内有效"是编的
                            // ——有效期由 B 站短信模板决定，客户端拿不到，写错会
                            // 让用户在还剩几分钟时以为已经过期。
                            kit::text_block("验证码已发送，请查看手机短信")
                                .font_size(12.0)
                                .foreground(kit::text_secondary())
                                .into()
                        } else {
                            StackPanel::new().into()
                        }
                    }
                },
            )).into();

        // ===================== 弹窗内容 =====================
        // 二维码 body（扫码 tab）或 短信 body（短信 tab）
        let body: View = if self.sms_tab {
            sms_body
        } else {
            match &self.phase {
                Phase::Closed => StackPanel::new().into(),
                Phase::Generating => StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((
                        ProgressRing::new()
                            .is_active(true)
                            .is_indeterminate(true)
                            .width(48.0)
                            .height(48.0),
                        kit::text_block("正在生成二维码…").foreground(kit::text_secondary()),
                    ))
                    .into(),
                Phase::Show { png, .. } => qr_body(png, "请使用哔哩哔哩客户端扫码登录", false),
                Phase::Scanned { png, .. } => qr_body(png, "扫码成功，请在手机上确认登录", true),
                Phase::Expired { png, .. } => StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((
                        qr_image(png, 200.0, 0.25, Stretch::Uniform),
                        kit::text_block("二维码已过期")
                            .font_size(15.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(kit::text_primary()),
                        Button::new()
                            .on_click(cx.message(LoginMsg::Regenerate))
                            .content("刷新二维码"),
                    ))
                    .into(),
                Phase::Success => StackPanel::new()
                    .spacing(8.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((
                        // 对勾走图标字体的字形，而不是正文里的 "✓"：正文字体缺这个
                        // 码位时显示的是方框，且字重/基线会随正文字体漂（见 icon_glyph）。
                        icon_glyph(ICON_ACCEPT, 40.0, kit::accent()),
                        kit::text_block("登录成功")
                            .font_size(16.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(kit::text_primary()),
                    ))
                    .into(),
                // 二维码没生成出来：标题说"二维码"，不要写成"登录失败"（见 Phase 说明）
                Phase::QrFailed(e) => StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((
                        kit::text_block("二维码加载失败")
                            .font_size(16.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(kit::text_primary()),
                        kit::text_block(e.clone())
                            .font_size(12.0)
                            .foreground(kit::text_secondary())
                            .text_wrapping(TextWrapping::Wrap),
                        Button::new()
                            .on_click(cx.message(LoginMsg::Regenerate))
                            .content("重试"),
                    ))
                    .into(),
                Phase::Error(e) => StackPanel::new()
                    .spacing(12.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((
                        kit::text_block("登录失败")
                            .font_size(16.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(kit::text_primary()),
                        kit::text_block(e.clone())
                            .font_size(12.0)
                            .foreground(kit::text_secondary())
                            .text_wrapping(TextWrapping::Wrap),
                        Button::new()
                            .on_click(cx.message(LoginMsg::Regenerate))
                            .content("重试"),
                    ))
                    .into(),
            }
        };

        // 遮罩 + 居中卡片（grid 叠放，最后者最上层）
        //
        // 入场过渡（`LoginDialog::begin_fade_in` 的两拍驱动 `self.fade`）：
        // 遮罩从全透明补到本色、卡片从下方 12px 补到居中。两者都必须
        // 是 **Border** —— reactor 只对 `Border` 暴露 `UIElement` 的
        // `OpacityTransition` / `TranslationTransition`（`windows-rs`
        // `native/winui/generated.rs` 的 `Border*Transition` 分支），换成
        // StackPanel / Grid 就只能硬切。
        // 关掉再打开是一次全新挂载（关闭态 `view` 直接返回空视图），所以这两个
        // 属性在每次打开的首帧都是 `fade = 0` 的起始值 → 动画每次都会重放。
        // **卡片不淡入**（恒定不透明，理由见下方 card 的注释）。
        let mask: View = Border::new()
            .background(Color {
                a: 140,
                r: 0,
                g: 0,
                b: 0,
            })
            .opacity(self.fade)
            // ⚠️ 迁移：新版 `*_transition` 收裸 `Duration`（不再收 `Option`），而
            // `kit::motion` 在"关闭动画"档返回 `None` —— 用零时长等价表达"无过渡"。
            .opacity_transition(kit::motion(kit::MotionRole::Overlay).unwrap_or(Duration::ZERO))
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .content(StackPanel::new()).into();
        let card: View = Border::new()
            .background(kit::panel_bg())
            .border_brush(kit::card_border())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(14.0)
            .width(340.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            // ⚠️ 卡片**不参与淡入**：不声明 `opacity`（默认即 1）、也不挂
            // `opacity_transition`。卡片是弹窗的全部内容，一旦它以 `opacity = 0`
            // 挂载、而入场第二拍（`LoginMsg::FadeIn`，由 `begin_fade_in` 排的
            // 16ms 定时器投递）因为任何原因没送达，用户看到的就是"点了登录按钮
            // 什么都没发生"——功能不可用。淡入的视觉收益抵不上这个降级风险。
            //
            // 入场只保留下方 12px 的落位：这条路径最坏也只是"卡片停在偏下 12px"，
            // 依然完整可见、可点（降级为外观问题，不是功能问题）。
            // 位移用 `translation`（组合层属性，不参与布局、不引发重排）：
            // `fade` 到 1 时归零。刻意不用 `scale` —— Border 的 `scale` 由 native
            // 侧按 `ActualWidth/Height` 反算中心点，而挂载首帧元素还没测量、
            // 尺寸是 0，缩放会从左上角展开而不是从中心展开。
            // ⚠️ 迁移（2026-10-24）：`translation` 回到 `(x, y)` 两参形态。
            .translation(0.0, (1.0 - self.fade) * DIALOG_RISE_DIP)
            .translation_transition(kit::motion(kit::MotionRole::Overlay).unwrap_or(Duration::ZERO))
            .padding(24.0)
            .content(StackPanel::new().spacing(18.0).children((
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(120.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .children((
                        kit::text_block(if self.sms_tab { "短信登录" } else { "扫码登录" })
                            .font_size(18.0)
                            .font_weight(FontWeight::BOLD)
                            .foreground(kit::text_primary()),
                        Button::new()
                            .on_click(cx.message(LoginMsg::Close))
                            .content(icon_glyph(ICON_CANCEL, 14.0, kit::text_secondary())),
                    )),
                // 登录方式切换：扫码 / 短信
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .horizontal_alignment(HorizontalAlignment::Center)
                    .children((
                        tab_button(
                            "扫码登录",
                            !self.sms_tab,
                            cx.message(LoginMsg::SetSmsTab(false)),
                        ),
                        tab_button(
                            "短信登录",
                            self.sms_tab,
                            cx.message(LoginMsg::SetSmsTab(true)),
                        ),
                    )),
                body,
                kit::caption("登录后可观看 1080P 高清视频")
                    .foreground(kit::text_secondary())
                    .font_size(11.0),
            ))).into();
        Grid::new().children((mask, card)).into()
    }
}

/// 登录弹窗入口：一个常驻组件节点，开/关只由 `LoginInput::open` 驱动
pub fn login_dialog(input: LoginInput) -> View {
    View::component::<LoginDialog>(input)
}

/// 登录方式切换（扫码 / 短信）。
///
/// 形制统一走 `kit::chip`：原先这里用 `ButtonStyle::Accent` 单独写了一份"选中态
/// 才 accent"的逻辑，与材质档/分类 tab 那两套各写各的；收敛后全站选中态只有一个
/// 来源。`Callback` 不是 `Fn`，包一层闭包转过去（`call` 的返回值是"消息是否送达"，
/// 这里没有可补救的后续动作，丢掉即可）。
fn tab_button(label: &str, selected: bool, on_click: Callback<()>) -> View {
    kit::chip(label, selected, move || {
        let _ = on_click.call(());
    })
}

/// 二维码图片（本地 PNG 路径）；加载失败降级为空视图，不让整个弹窗跟着崩
fn qr_image(png: &str, size: f64, opacity: f64, stretch: Stretch) -> View {
    match Image::new()
        .width(size)
        .height(size)
        .opacity(opacity)
        .stretch(stretch)
        .source_file(png)
    {
        Ok(img) => img.into(),
        Err(_) => StackPanel::new().into(),
    }
}

/// 二维码主体：图片 + 状态提示
fn qr_body(png: &str, hint: &str, confirm: bool) -> View {
    StackPanel::new()
        .spacing(14.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .children((
            Border::new()
                .corner_radius(8.0)
                .background(Color {
                    a: 255,
                    r: 0xFF,
                    g: 0xFF,
                    b: 0xFF,
                })
                .content(qr_image(png, 200.0, 1.0, Stretch::Uniform)),
            kit::text_block(hint)
                .font_size(13.0)
                .foreground(if confirm { kit::accent() } else { kit::text_secondary() }),
        )).into()
}

// ===================== 图标字形 =====================

/// WinUI `Symbol` 的码位（与 `Symbol::Accept` / `Symbol::Cancel` 一致；图标字体里
/// 这些码位在 Segoe MDL2 Assets（Win10）与 Segoe Fluent Icons（Win11）中相同）。
const ICON_ACCEPT: &str = "\u{E73E}";
const ICON_CANCEL: &str = "\u{E711}";

/// 渲染图标字体里的一个字形。
///
/// **为什么不用 `SymbolIcon`**：reactor 的 `SymbolIcon` 只暴露 `Symbol` 与布局属性
/// ——没有 `font_size`、也没有 `foreground`，字号只能靠"从祖先控件继承"，颜色只能
/// 靠"祖先控件的 Foreground"。而这里两样都要明确指定（40px 的 accent 色对勾）。
/// `TextBlock` + 图标字体是 `FontIcon` 内部做的同一件事，且两样都能设。
///
/// 字体名给一条回落链：Win11 是 Segoe Fluent Icons，Win10 是 Segoe MDL2 Assets。
/// 只写前者的话，Win10 上整个字形会掉回正文字体、渲染成一个方框。
fn icon_glyph(glyph: &str, size: f64, color: Color) -> TextBlock {
    kit::text_block(glyph)
        .font_family("Segoe Fluent Icons, Segoe MDL2 Assets")
        .font_size(size)
        .foreground(color)
}
