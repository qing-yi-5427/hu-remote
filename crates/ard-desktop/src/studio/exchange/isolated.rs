// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Opt-in Win32 fixture. Start a dedicated process, create a brand-new
//! invisible WINDOW STATION, then a desktop within that station. A desktop
//! on WinSta0 would share the user's clipboard, so that path is forbidden.
use clipboard_win::{Clipboard, formats::CF_DIBV5, raw};
use macdesk_studio::{Images, image_sequence};
use std::{
    cell::Cell,
    io,
    os::windows::process::CommandExt,
    process::Command,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, HWND},
    System::{
        StationsAndDesktops::*,
        Threading::{CREATE_NO_WINDOW, GetCurrentThreadId},
    },
    UI::WindowsAndMessaging::{
        CWF_CREATE_ONLY, CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINSTA_ACCESSCLIPBOARD,
        WINSTA_ACCESSGLOBALATOMS, WINSTA_CREATEDESKTOP, WINSTA_ENUMDESKTOPS, WINSTA_READATTRIBUTES,
        WSF_VISIBLE,
    },
};

const CHILD: &str = "HU_QA_ISOLATED_EXCHANGE";
const TEST: &str = "studio::exchange::isolated::windows_clipboard";
pub(super) const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 244, 34, 127, 138, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 96, 100, 98, 254, 207, 37,
    34, 215, 0, 0, 6, 76, 1, 194, 68, 159, 130, 159, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn named(handle: HANDLE, expected: &[u16]) -> bool {
    let mut name = [0u16; 256];
    let mut used = 0;
    // SAFETY: fixed size UTF-16 buffer and separate initialized length.
    unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut used,
        ) != 0
            && used as usize == size_of_val(expected)
            && name.starts_with(expected)
    }
}

struct Sandbox {
    original: HWINSTA,
    original_desktop: HDESK,
    station: HWINSTA,
    desktop: HDESK,
    owner: HWND,
    label: Vec<u16>,
}
impl Sandbox {
    fn create() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("HuClipboardQA_")
            .tempdir()
            .unwrap();
        let label = wide(temp.path().file_name().unwrap().to_str().unwrap());
        // SAFETY: the dedicated child owns no displayed windows. All
        // process/thread associations and handles belong to the child.
        unsafe {
            let mut scope = Self {
                original: GetProcessWindowStation(),
                original_desktop: GetThreadDesktop(GetCurrentThreadId()),
                station: null_mut(),
                desktop: null_mut(),
                owner: null_mut(),
                label,
            };
            scope.station = CreateWindowStationW(
                scope.label.as_ptr(),
                CWF_CREATE_ONLY,
                (WINSTA_ACCESSCLIPBOARD
                    | WINSTA_ACCESSGLOBALATOMS
                    | WINSTA_READATTRIBUTES
                    | WINSTA_CREATEDESKTOP
                    | WINSTA_ENUMDESKTOPS) as u32,
                null(),
            );
            assert!(
                !scope.station.is_null(),
                "CreateWindowStationW: {}",
                io::Error::last_os_error()
            );
            assert_ne!(scope.original, scope.station);
            assert_ne!(
                SetProcessWindowStation(scope.station),
                0,
                "SetProcessWindowStation: {}",
                io::Error::last_os_error()
            );
            scope.desktop = CreateDesktopW(
                wide("Fixture").as_ptr(),
                null(),
                null(),
                0,
                DESKTOP_CREATEWINDOW
                    | DESKTOP_READOBJECTS
                    | DESKTOP_WRITEOBJECTS
                    | DESKTOP_CREATEMENU,
                null(),
            );
            assert!(
                !scope.desktop.is_null(),
                "CreateDesktopW: {}",
                io::Error::last_os_error()
            );
            assert_ne!(
                SetThreadDesktop(scope.desktop),
                0,
                "SetThreadDesktop: {}",
                io::Error::last_os_error()
            );
            assert!(scope.verified(), "clipboard isolation unavailable");
            scope.owner = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide("Hu test").as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(
                !scope.owner.is_null(),
                "hidden owner: {}",
                io::Error::last_os_error()
            );
            scope
        }
    }
    fn verified(&self) -> bool {
        let mut flags = USEROBJECTFLAGS::default();
        // SAFETY: the returned handle names and flags are queried before
        // any call to the clipboard API. The user station is never opened.
        unsafe {
            let station = GetProcessWindowStation();
            let desktop = GetThreadDesktop(GetCurrentThreadId());
            station != self.original
                && desktop != self.original_desktop
                && named(station, &self.label)
                && named(desktop, &wide("Fixture"))
                && GetUserObjectInformationW(
                    station,
                    UOI_FLAGS,
                    (&mut flags as *mut USEROBJECTFLAGS).cast(),
                    size_of::<USEROBJECTFLAGS>() as u32,
                    null_mut(),
                ) != 0
                && flags.dwFlags & WSF_VISIBLE as u32 == 0
        }
    }
    fn seed(&self, text: &str) -> u32 {
        assert!(self.verified());
        {
            let _clip = Clipboard::new_for(self.owner.cast()).unwrap();
            raw::set_string(text).unwrap();
        }
        raw::seq_num().unwrap().get()
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        // SAFETY: only owned, non-interactive objects are destroyed. The
        // process exits right after this fixture, even on failure.
        unsafe {
            if !self.owner.is_null() {
                DestroyWindow(self.owner);
            }
            SetThreadDesktop(self.original_desktop);
            SetProcessWindowStation(self.original);
            if !self.desktop.is_null() {
                CloseDesktop(self.desktop);
            }
            if !self.station.is_null() {
                CloseWindowStation(self.station);
            }
        }
    }
}

#[test]
#[ignore = "explicit QA only, requires a new non-interactive window station"]
fn windows_clipboard() {
    if std::env::var_os(CHILD).is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                TEST,
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .unwrap();
        println!("{}", String::from_utf8_lossy(&out.stdout));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("verified isolated station"));
        return;
    }
    let station = Sandbox::create();
    assert!(station.verified());
    let initial = station.seed("fixture-initial");
    let mut images = Images::new(station.owner as isize);
    assert_eq!(images.read(initial, false).unwrap(), None);
    let calls = Cell::new(0);
    let blocked = images.write_if(PNG, initial, || {
        calls.set(calls.get() + 1);
        station.verified() && calls.get() < 3
    });
    assert_eq!(blocked.unwrap_err().as_u16(), 409);
    assert_eq!(calls.get(), 3);
    assert_eq!(raw::seq_num().unwrap().get(), initial);
    let newer = station.seed("fixture-newer");
    assert_ne!(initial, newer);
    assert_eq!(
        images
            .write_if(PNG, initial, || station.verified())
            .unwrap_err()
            .as_u16(),
        409
    );
    assert_eq!(raw::seq_num().unwrap().get(), newer);
    let published = images.write_if(PNG, newer, || station.verified()).unwrap();
    assert!(station.verified());
    assert_eq!(image_sequence(), Some(published));
    assert_ne!(published, newer);
    {
        let _clip = Clipboard::new().unwrap();
        let mut dib = Vec::new();
        raw::get_vec(CF_DIBV5, &mut dib).unwrap();
        assert_eq!(&dib[124..], &[3, 2, 1, 255, 30, 20, 10, 128]);
    }
    assert!(images.read(published, false).unwrap().is_none());
    let png = images.read(published, true).unwrap().unwrap();
    assert!(png.starts_with(&PNG[..8]));
    ard_core::PreparedClipboardImage::prepare(&png).unwrap();
    let repeat = images
        .write_if(PNG, published, || station.verified())
        .unwrap();
    assert_eq!(repeat, published);
    println!("verified isolated station, sequence guards, PNG and DIBV5, manual read, no echo");
}
