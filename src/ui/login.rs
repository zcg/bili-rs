//! 扫码登录弹窗（overlay：遮罩 + 居中卡片）
//!
//! 状态机由 `Phase` 驱动：Generating → Show（扫码）→ Scanned（待确认）
//! → Success / Expired / Error。二维码生成走 use_mutation（后台线程），
//! 状态轮询用 DispatcherTimer 每 2s 触发一次后台 poll mutation。
//!
//! 登录成功：cookie 已由 service::auth 持久化并注入运行时 client，
//! 通过 `on_logged_in` 通知 app 刷新登录态，随后自动关闭弹窗。

use std::time::Duration;

use windows_reactor::*;

use crate::service;
use crate::service::auth::{QrLogin, QrPollState};

const BILI_PINK: Color = Color {
    a: 255,
    r: 0xFB,
    g: 0x72,
    b: 0x99,
};
/// 弹窗文字（深色卡片上 → 浅色）
const TEXT_PRIMARY: Color = Color {
    a: 255,
    r: 0xEF,
    g: 0xEF,
    b: 0xF3,
};
const TEXT_SECONDARY: Color = Color {
    a: 255,
    r: 0xA2,
    g: 0xA7,
    b: 0xB0,
};
/// 弹窗卡片背景：深色浮层（与主窗口亚克力一致）
const DIALOG_BG: Color = Color {
    a: 245,
    r: 0x1E,
    g: 0x1F,
    b: 0x24,
};
/// 描边
const DIALOG_BORDER: Color = Color {
    a: 0x99,
    r: 0xFF,
    g: 0xFF,
    b: 0xFF,
};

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
    /// 失败
    Error(String),
}

/// 二维码数据（use_mutation 返回值，需 Send+Clone+PartialEq）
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

#[allow(clippy::too_many_arguments)]
pub fn login_dialog(
    cx: &mut RenderCx,
    open: bool,
    on_close: impl Fn() + Clone + 'static,
    on_logged_in: impl Fn() + Clone + 'static,
) -> Element {
    // ===================== 固定 hooks 序列 =====================
    let phase = cx.use_state(Phase::Closed);
    // 轮询任务（Some((key,png)) = 正在轮询该二维码）
    let poll_job = cx.use_ref::<Option<(String, String)>>(None);
    let poll_timer = cx.use_ref::<Option<DispatcherTimer>>(None);
    // 生成二维码 / 轮询状态（后台线程执行，结果经 mutation 回 UI）
    let (qr_mutation, qr_trigger) = cx.use_mutation::<QrData>();
    let (poll_mutation, poll_trigger) = cx.use_mutation::<QrPollState>();

    // 打开弹窗 → 重置状态并生成新二维码
    cx.use_effect(open, {
        let set_phase = phase.1.clone();
        let trigger = qr_trigger.clone();
        move || {
            if !open {
                return;
            }
            set_phase.call(Phase::Generating);
            trigger.fire(move || {
                service::auth::qr_generate().map(QrData::from)
            });
        }
    });

    // 二维码生成完成 → 显示 + 登记轮询任务
    cx.use_effect(qr_mutation.clone(), {
        let set_phase = phase.1.clone();
        let poll_job = poll_job.clone();
        move || match &qr_mutation {
            MutationState::Success(d) => {
                *poll_job.borrow_mut() = Some((d.key.clone(), d.png.clone()));
                set_phase.call(Phase::Show {
                    key: d.key.clone(),
                    png: d.png.clone(),
                });
            }
            MutationState::Error(e) => {
                *poll_job.borrow_mut() = None;
                set_phase.call(Phase::Error(e.clone()));
            }
            _ => {}
        }
    });

    // 轮询结果 → 更新 phase
    cx.use_effect(poll_mutation.clone(), {
        let set_phase = phase.1.clone();
        let poll_job = poll_job.clone();
        let on_close = on_close.clone();
        let on_logged_in = on_logged_in.clone();
        move || match &poll_mutation {
            MutationState::Success(state) => {
                let Some((key, png)) = poll_job.borrow().clone() else {
                    return;
                };
                match state {
                    QrPollState::Pending => {} // 继续等
                    QrPollState::Scanned => set_phase.call(Phase::Scanned { key, png }),
                    QrPollState::Success => {
                        *poll_job.borrow_mut() = None;
                        set_phase.call(Phase::Success);
                        on_logged_in();
                        on_close();
                    }
                    QrPollState::Expired => {
                        *poll_job.borrow_mut() = None;
                        set_phase.call(Phase::Expired { key, png });
                    }
                    QrPollState::Failed(e) => {
                        *poll_job.borrow_mut() = None;
                        set_phase.call(Phase::Error(e.clone()));
                    }
                }
            }
            MutationState::Error(e) => {
                *poll_job.borrow_mut() = None;
                set_phase.call(Phase::Error(e.clone()));
            }
            _ => {}
        }
    });

    // 弹窗开关 → 启动/停止 2s 轮询 timer
    cx.use_effect(open, {
        let poll_timer = poll_timer.clone();
        let poll_job = poll_job.clone();
        let trigger = poll_trigger.clone();
        move || {
            if !open {
                *poll_timer.borrow_mut() = None;
                *poll_job.borrow_mut() = None;
                return;
            }
            if poll_timer.borrow().is_none()
                && let Ok(t) = DispatcherTimer::new(Duration::from_secs(2), move || {
                    // 有轮询任务才触发。UI 线程读 job，key 克隆进后台闭包
                    let key = poll_job.borrow().clone().map(|(k, _)| k);
                    let trig = trigger.clone();
                    trig.fire(move || match key {
                        Some(k) => service::auth::qr_poll(&k),
                        None => Ok(QrPollState::Pending),
                    });
                })
            {
                *poll_timer.borrow_mut() = Some(t);
            }
        }
    });

    // 弹窗关闭 → 渲染 Empty（hooks 已全部调用）
    if !open {
        return Element::Empty;
    }

    // ===================== 弹窗内容 =====================
    let body: Element = match &phase.0 {
        Phase::Closed => Element::Empty,
        Phase::Generating => vstack((
            ProgressRing::indeterminate().width(48.0).height(48.0),
            text_block("正在生成二维码…").foreground(TEXT_SECONDARY),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .into(),
        Phase::Show { png, .. } => qr_body(png, "请使用哔哩哔哩客户端扫码登录", false),
        Phase::Scanned { png, .. } => qr_body(png, "扫码成功，请在手机上确认登录", true),
        Phase::Expired { png, .. } => {
            vstack((
                Image::new_with_uri(png)
                    .width(200.0)
                    .height(200.0)
                    .opacity(0.25),
                text_block("二维码已过期")
                    .font_size(15.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                button("刷新二维码").on_click({
                    let set_phase = phase.1.clone();
                    let trigger = qr_trigger.clone();
                    move || {
                        set_phase.call(Phase::Generating);
                        trigger.fire(move || service::auth::qr_generate().map(QrData::from));
                    }
                }),
            ))
            .spacing(12.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .into()
        }
        Phase::Success => vstack((
            text_block("✓").font_size(40.0).foreground(BILI_PINK),
            text_block("登录成功").font_size(16.0).bold().foreground(TEXT_PRIMARY),
        ))
        .spacing(8.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .into(),
        Phase::Error(e) => vstack((
            text_block("登录失败").font_size(16.0).bold().foreground(TEXT_PRIMARY),
            text_block(e).font_size(12.0).foreground(TEXT_SECONDARY).wrap(),
            button("重试").on_click({
                let set_phase = phase.1.clone();
                let trigger = qr_trigger.clone();
                move || {
                    set_phase.call(Phase::Generating);
                    trigger.fire(move || service::auth::qr_generate().map(QrData::from));
                }
            }),
        ))
        .spacing(12.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .into(),
    };

    // 遮罩 + 居中卡片（grid 叠放，最后者最上层）
    let mask: Element = border(Element::Empty)
        .background(Color {
            a: 140,
            r: 0,
            g: 0,
            b: 0,
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .vertical_alignment(VerticalAlignment::Stretch)
        .into();
    let card: Element = border(
        vstack((
            hstack((
                text_block("扫码登录")
                    .font_size(18.0)
                    .bold()
                    .foreground(TEXT_PRIMARY),
                button("✕")
                    .foreground(TEXT_SECONDARY)
                    .on_click({
                        let on_close = on_close.clone();
                        move || on_close()
                    }),
            ))
            .spacing(120.0)
            .horizontal_alignment(HorizontalAlignment::Stretch),
            body,
            caption("登录后可观看 1080P 高清视频")
                .foreground(TEXT_SECONDARY)
                .font_size(11.0),
        ))
        .spacing(18.0)
        .padding(24.0),
    )
    .background(DIALOG_BG)
    .border_brush(DIALOG_BORDER)
    .border_thickness(Thickness::uniform(1.0))
    .corner_radius(14.0)
    .width(340.0)
    .horizontal_alignment(HorizontalAlignment::Center)
    .vertical_alignment(VerticalAlignment::Center)
    .into();
    grid((mask, card)).into()
}

/// 二维码主体：图片 + 状态提示
fn qr_body(png: &str, hint: &str, confirm: bool) -> Element {
    vstack((
        border(
            Image::new_with_uri(png)
                .stretch(Stretch::UniformToFill)
                .width(200.0)
                .height(200.0),
        )
        .corner_radius(8.0)
        .background(Color {
            a: 255,
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        }),
        text_block(hint)
            .font_size(13.0)
            .foreground(if confirm { BILI_PINK } else { TEXT_SECONDARY }),
    ))
    .spacing(14.0)
    .horizontal_alignment(HorizontalAlignment::Center)
    .into()
}
