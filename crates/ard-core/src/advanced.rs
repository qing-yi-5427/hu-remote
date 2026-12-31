//! Opt-in extensions on the existing authenticated RFB transport. A separate
//! configuration keeps the original desktop/API defaults byte compatible.
use crate::display::{CurrentDisplay, Selection};
use crate::session::AccessFlag;
use crate::{DisplayMode, Error, RemoteDisplay};
use std::sync::{Mutex, atomic::AtomicBool};

/// Display choices the authenticated Mac will accept. A command-2 grant
/// and an HP-only route are different authorities. The latter must never
/// unlock an unconfirmed standard framebuffer.
pub struct DisplayOffer {
    pub console_user: String,
    pub shared: bool,
    pub virtual_display: bool,
    pub high_performance: bool,
}

pub enum DisplayChoice {
    /// Observer callbacks may leave an explicit launcher choice unchanged.
    Configured,
    Shared,
    Virtual {
        size: crate::hp_control::DisplayRequest,
        video: Option<crate::VideoOptions>,
    },
}

pub type DisplayChooser =
    std::sync::Arc<dyn Fn(DisplayOffer) -> Result<DisplayChoice, Error> + Send + Sync>;

#[derive(Clone, Default)]
pub struct AdvancedOptions {
    /// An initially view-only connection cannot be promoted by remote traffic.
    pub view_only: bool,
    /// A controller who locally disabled input reconnects as a viewer from
    /// the first wire record. Only local UI can resume permitted control.
    pub resume_as_viewer: bool,
    pub prefer_main: bool,
    /// An explicit user choice applies to standard pixels, including an
    /// authorized fallback. Leave the HP negotiation itself unchanged.
    pub standard_quality: Option<crate::FrameQuality>,
    /// Only carry a local selection across retries of the same shared desktop.
    pub resume_monitor: Option<crate::MonitorChoice>,
    /// Width and height in Mac points, followed by backing scale (1 or 2).
    pub virtual_size: Option<(u32, u32, u8)>,
    pub video: Option<crate::VideoOptions>,
    /// Interactive Mac-account selection before the first display request.
    pub choose_display: Option<DisplayChooser>,
    /// Local progress only. Called once after a login response is written,
    /// never when dialing or rejecting a changed host identity.
    pub on_login_submitted: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

pub enum StudioEvent {
    /// Ordered by framebuffer x then y for per-platform display menus.
    Displays {
        displays: Vec<RemoteDisplay>,
        selected: Option<u32>,
    },
    /// A body for an expired or revoked pasteboard slot was discarded
    /// while another read remains live. This is neither data nor a terminal
    /// response. Never pop a read from the UI queue for this notification.
    /// Only the owner may choose to recheck a still-authorized request.
    ClipboardAmbiguous,
    ClipboardImage {
        mime: &'static str,
        data: Vec<u8>,
    },
    TransferProgress {
        done: u64,
        total: u64,
    },
    Uploaded(String),
    Downloaded {
        name: String,
        data: Vec<u8>,
    },
    /// Only for SessionControl::download_writer. Match this token before
    /// taking the stage. Size excludes resource forks and may be zero.
    DownloadReady {
        name: String,
        token: crate::DownloadToken,
        size: u64,
    },
    TransferError(String),
    Video(crate::hp_control::StreamConfig),
    VideoState(crate::hp_control::State),
    VideoHeld,
    VideoReady(u64),
    Resizing(bool),
}

#[derive(Default)]
pub(crate) struct AdvancedState {
    pub enabled: bool,
    pub route: Option<crate::video::Route>,
    pub sync_requested: AtomicBool,
    pub transfer: Mutex<Option<crate::exchange::Job>>,
    pub reads: Mutex<crate::exchange::Reads>,
    pub info: Mutex<crate::RemoteInfo>,
    pub standard_quality: Option<crate::FrameQuality>,
    pub automatic_quality: crate::FrameQuality,
    pub bitmap: [u8; 16],
    pub observe_only: bool,
    pub view_only: AccessFlag,
    pub selection: Mutex<Selection>,
    pub current: CurrentDisplay,
    pub display: DisplayMode,
    pub virtual_size: Option<(u32, u32, u8)>,
}

impl AdvancedState {
    pub fn new(
        options: Option<AdvancedOptions>,
        display: DisplayMode,
        bitmap: [u8; 16],
        observe: bool,
    ) -> Self {
        let enabled = options.is_some();
        let options = options.unwrap_or_default();
        let mut selection = Selection::default();
        if display == DisplayMode::Shared {
            selection.prefer_main = options.prefer_main;
            selection.resume = options.resume_monitor;
        }
        let observe_only = options.view_only || observe;
        Self {
            enabled,
            route: None,
            sync_requested: AtomicBool::new(false),
            transfer: Mutex::default(),
            reads: Mutex::default(),
            info: Mutex::default(),
            standard_quality: options.standard_quality,
            automatic_quality: Default::default(),
            bitmap,
            observe_only,
            display,
            view_only: AccessFlag::new(observe_only || options.resume_as_viewer),
            selection: Mutex::new(selection),
            current: CurrentDisplay::default(),
            virtual_size: options.virtual_size,
        }
    }

    pub fn supports(&self, command: u8) -> bool {
        self.bitmap
            .get(usize::from(command / 8))
            .is_some_and(|byte| byte & (0x80 >> (command % 8)) != 0)
    }

    pub fn exchange_allowed(&self) -> bool {
        self.route.as_ref().is_none_or(|r| r.exchange())
    }
    pub fn rfb_allowed(&self) -> bool {
        // A granted virtual login may send framebuffer rectangles during
        // HP negotiation. Only the controlled fallback selects those pixels.
        self.route.as_ref().is_none_or(|r| !r.hp() && r.pixels())
    }
    pub fn writable(&self) -> Result<(), Error> {
        if !self.exchange_allowed() {
            return Err(Error::Input("正在等待确认虚拟屏画面。"));
        }
        if self.view_only.get() {
            Err(Error::Input("只读会话不能向 Mac 发送内容。"))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        VideoOptions, VideoOutcome,
        hp_control::{Failure, VideoCodec},
        video::Route,
    };
    use std::sync::Arc;

    #[test]
    fn granted_rfb_cannot_retire_hp_before_a_controlled_fallback() {
        let video = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
        let state = AdvancedState {
            enabled: true,
            route: Some(Route::new(true, Some(video), None).unwrap()),
            ..Default::default()
        };
        let route = state.route.as_ref().unwrap();
        assert!(!state.rfb_allowed());
        route.encrypted();
        assert!(!state.rfb_allowed());
        assert_eq!(
            route.finish_hp(Failure::NoMessage1, false),
            VideoOutcome::Standard
        );
        assert!(state.rfb_allowed());
        route.close();
        assert!(!state.rfb_allowed());
    }
}
