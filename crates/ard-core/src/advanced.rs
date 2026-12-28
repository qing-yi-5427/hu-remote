//! Opt-in extensions on the existing authenticated RFB transport. A separate
//! configuration keeps the original desktop/API defaults byte compatible.
use crate::display::Selection;
use crate::{DisplayMode, Error, RemoteDisplay};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub struct AdvancedOptions {
    /// An initially view-only connection cannot be promoted by remote traffic.
    pub view_only: bool,
    pub prefer_main: bool,
    /// Width and height in Mac points, followed by backing scale (1 or 2).
    pub virtual_size: Option<(u32, u32, u8)>,
}

pub enum StudioEvent {
    Displays {
        displays: Vec<RemoteDisplay>,
        selected: Option<u32>,
    },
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
    TransferError(String),
    Video(crate::hp_control::StreamConfig),
}

#[derive(Default)]
pub(crate) struct AdvancedState {
    pub enabled: bool,
    pub transfer: Mutex<Option<crate::exchange::Job>>,
    pub reads: Mutex<crate::exchange::Reads>,
    pub bitmap: [u8; 16],
    pub observe_only: bool,
    pub view_only: AtomicBool,
    pub selection: Mutex<Selection>,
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
        selection.prefer_main = options.prefer_main;
        let observe_only = options.view_only || observe;
        Self {
            enabled,
            transfer: Mutex::default(),
            reads: Mutex::default(),
            bitmap,
            observe_only,
            display,
            view_only: AtomicBool::new(observe_only),
            selection: Mutex::new(selection),
            virtual_size: options.virtual_size,
        }
    }

    pub fn supports(&self, command: u8) -> bool {
        self.bitmap
            .get(usize::from(command / 8))
            .is_some_and(|byte| byte & (0x80 >> (command % 8)) != 0)
    }

    pub fn writable(&self) -> Result<(), Error> {
        if self.view_only.load(Ordering::Acquire) {
            Err(Error::Input("只读会话不能向 Mac 发送内容。"))
        } else {
            Ok(())
        }
    }
}
