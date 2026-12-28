//! A single local answer, after account authentication and before enabling
//! display, input, or exchange. Dropping either endpoint cancels the prompt.
use super::{Config, Login, Studio, config, config::Session};
use crate::i18n::t;
use ard_core::{DisplayChoice, DisplayChooser, DisplayOffer, Error};
use eframe::egui::Context;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::Duration,
};

pub(super) struct Question {
    pub offer: DisplayOffer,
    pub session: Session,
    answer: SyncSender<DisplayChoice>,
}

impl Question {
    pub fn allows(&self, selection: Session, ssh: bool) -> bool {
        match selection {
            Session::Ask => false,
            Session::Share => self.offer.shared,
            Session::Virtual => self.offer.virtual_display,
            Session::HighPerformance => self.offer.high_performance && !ssh,
        }
    }
}

#[derive(Default)]
pub(super) struct Selection {
    waiting: Option<Receiver<Question>>,
    approval: Option<Arc<AtomicBool>>,
    pub question: Option<Question>,
}

impl Selection {
    pub fn submitted(
        &mut self,
        cfg: &Config,
        ctx: &Context,
    ) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.approval = None;
        if cfg.login == Login::Account {
            return cfg
                .report
                .then(|| Arc::new(|| config::signal(true, "LOGIN")) as _);
        }
        // A late callback must only affect the request that owns this flag.
        let pending = Arc::new(AtomicBool::new(false));
        self.approval = Some(pending.clone());
        let ctx = ctx.clone();
        let report = cfg.report;
        Some(Arc::new(move || {
            pending.store(true, Ordering::Release);
            config::signal(report, "CONSENT");
            ctx.request_repaint();
        }))
    }

    pub fn awaiting_approval(&self) -> bool {
        self.approval
            .as_ref()
            .is_some_and(|p| p.load(Ordering::Acquire))
    }

    pub fn handler(&mut self, config: &Config, ctx: &Context) -> Option<DisplayChooser> {
        if config.login != Login::Account {
            return None;
        }
        let report = config.report;
        if config.session != Session::Ask {
            return (report && config.is_virtual()).then(|| {
                Arc::new(move |_: DisplayOffer| {
                    config::signal(true, "DISPLAY");
                    Ok(DisplayChoice::Configured)
                }) as DisplayChooser
            });
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.waiting = Some(rx);
        let ssh = config.profile.ssh;
        let ctx = ctx.clone();
        Some(Arc::new(move |offer| {
            let (answer, receive) = mpsc::sync_channel(1);
            let session = if offer.shared {
                Session::Share
            } else if offer.high_performance && !ssh {
                Session::HighPerformance
            } else if offer.virtual_display {
                Session::Virtual
            } else {
                return Err(Error::Authentication("Mac 未授权此显示会话。"));
            };
            tx.try_send(Question {
                offer,
                session,
                answer,
            })
            .map_err(|_| Error::Cancelled)?;
            ctx.request_repaint();
            let choice = receive
                .recv_timeout(Duration::from_secs(90))
                .map_err(|_| Error::Cancelled)?;
            if matches!(choice, DisplayChoice::Virtual { .. }) {
                config::signal(report, "DISPLAY");
            }
            Ok(choice)
        }))
    }

    pub fn poll(&mut self) {
        if let Some(rx) = &self.waiting
            && let Ok(question) = rx.try_recv()
        {
            self.question = Some(question);
            self.waiting = None;
        }
    }
}

impl Studio {
    pub(super) fn answer(&mut self, ctx: &Context) -> Result<(), String> {
        let question = self.selection.question.as_ref().ok_or(t("连接已取消。"))?;
        let session = question.session;
        if !question.allows(session, self.config.profile.ssh) {
            return Err(t("Mac 未授权此显示会话。").into());
        }
        self.config.session = session;
        let profile = self.config.plan()?.profile;
        let request = self.config.request(ctx, self.content(ctx));
        let choice = if session == Session::Share {
            DisplayChoice::Shared
        } else {
            let size = request.ok_or(t("虚拟屏幕尺寸无效。"))?;
            let video = self.prepare_video(ctx, request, profile.read_only)?;
            DisplayChoice::Virtual { size, video }
        };
        self.selection
            .question
            .take()
            .unwrap()
            .answer
            .send(choice)
            .map_err(|_| t("连接已取消。"))?;
        self.session_profile = Some(profile);
        self.follow
            .start(request, self.config.profile.virtual_resolution);
        self.message = t("正在连接 Mac…").into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(args: &str) -> Config {
        Config::parse(
            format!("--host fixture.local {args}")
                .split_whitespace()
                .map(str::to_owned),
            &[][..],
        )
        .unwrap()
    }

    fn offer() -> DisplayOffer {
        DisplayOffer {
            console_user: String::new(),
            shared: true,
            high_performance: true,
            virtual_display: false,
        }
    }

    #[test]
    fn only_choose_a_mode_present_in_the_offer_and_on_this_transport() {
        let (answer, _) = mpsc::sync_channel(1);
        let question = Question {
            offer: offer(),
            session: Session::Share,
            answer,
        };
        assert!(question.allows(Session::Share, true));
        assert!(question.allows(Session::HighPerformance, false));
        assert!(!question.allows(Session::HighPerformance, true));
        assert!(!question.allows(Session::Virtual, false));
        assert!(!question.allows(Session::Ask, false));
    }

    #[test]
    fn dropping_a_login_question_cancels_only_that_login() {
        let mut selection = Selection::default();
        let ctx = Context::default();
        let previous = selection.handler(&config(""), &ctx).unwrap();
        let next = selection.handler(&config(""), &ctx).unwrap();
        assert!(matches!(previous(offer()), Err(Error::Cancelled)));
        let task = std::thread::spawn(move || next(offer()));
        let rx = selection.waiting.take().unwrap();
        let question = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(question.session, Session::Share);
        drop(question);
        assert!(matches!(task.join().unwrap(), Err(Error::Cancelled)));
    }

    #[test]
    fn awaiting_approval_is_scoped_to_a_single_submitted_guest_request() {
        let mut selection = Selection::default();
        let ctx = Context::default();
        let guest = config("--consent observe --requester Tester");
        let previous = selection.submitted(&guest, &ctx).unwrap();
        let active = selection.submitted(&guest, &ctx).unwrap();
        previous();
        assert!(!selection.awaiting_approval());
        active();
        assert!(selection.awaiting_approval());
        assert!(selection.submitted(&config(""), &ctx).is_none());
        active();
        assert!(!selection.awaiting_approval());
    }

    #[test]
    fn consent_does_not_open_an_account_display_question() {
        let ctx = Context::default();
        let mut selection = Selection::default();
        for mode in ["observe", "control"] {
            let config = config(&format!("--consent {mode} --requester Test"));
            assert!(selection.handler(&config, &ctx).is_none());
            assert!(selection.waiting.is_none());
        }
    }
}
