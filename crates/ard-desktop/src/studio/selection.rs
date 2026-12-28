//! A single local answer, after account authentication and before enabling
//! display, input, or exchange. Dropping either endpoint cancels the prompt.
use super::{Config, Login, Studio, config, config::Session};
use crate::i18n::t;
use ard_core::{DisplayChoice, DisplayChooser, DisplayOffer, Error};
use eframe::egui::Context;
use std::{
    sync::{
        Arc,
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
    pub question: Option<Question>,
}

impl Selection {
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
            let video = self.prepare_video(request, profile.read_only)?;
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
        self.last_request = request;
        self.message = t("正在连接 Mac…").into();
        Ok(())
    }
}
