//! One Windows copy has one automatic destination, including across Studio
//! processes. The shared word contains only an HWND and the clipboard sequence
//! at handoff. Neither text, addresses nor account identifiers leave a viewer.
use clipboard_win::raw;
use eframe::egui;
use std::{
    cell::RefCell,
    collections::HashMap,
    os::windows::io::{FromRawHandle, OwnedHandle},
    ptr::null,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
use windows_sys::{
    Win32::{
        Foundation::{HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener},
            Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE},
            StationsAndDesktops::{
                GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
            },
            SystemInformation::GetTickCount64,
            Threading::GetCurrentThreadId,
        },
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                EnumWindows, GetForegroundWindow, GetPropW, IsIconic, RemovePropW, SetPropW,
                WM_ACTIVATE, WM_CLIPBOARDUPDATE, WM_NCDESTROY, WM_SETFOCUS,
            },
        },
    },
    core::{PCWSTR, w},
};

#[cfg(not(test))]
const VIEWER: PCWSTR = w!("HuRemote.Clipboard.Viewer.1");
#[cfg(test)]
const VIEWER: PCWSTR = w!("HuRemote.Clipboard.Test.Viewer.1");
thread_local! {
    static WAKE: RefCell<HashMap<isize, egui::Context>> = RefCell::default();
}

fn object_name(handle: HANDLE) -> Option<String> {
    let mut name = [0u16; 256];
    let mut used = 0;
    // SAFETY: read the name of this process's own station or desktop.
    unsafe {
        if GetUserObjectInformationW(
            handle,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut used,
        ) == 0
        {
            return None;
        }
    }
    String::from_utf16(&name[..name.iter().position(|v| *v == 0)?]).ok()
}

fn slot() -> Option<&'static AtomicU64> {
    // A view alone keeps the data alive but loses the section's name.
    // Hold the handle too, or the next process gets a different slot.
    static SLOT: OnceLock<Option<(OwnedHandle, &'static AtomicU64)>> = OnceLock::new();
    // SAFETY: map one page-aligned word for the lifetime of this viewer
    // process. Windows releases the anonymous section with the last view.
    // Access it only through interlocked 64-bit operations, never as bytes.
    SLOT.get_or_init(|| unsafe {
        let station = object_name(GetProcessWindowStation())?;
        let desktop = object_name(GetThreadDesktop(GetCurrentThreadId()))?;
        #[cfg(test)]
        let desktop = format!("{desktop}.Test.{}", test_parent());
        let name: Vec<u16> = format!(r"Local\HuRemote.Clipboard.1.{station}.{desktop}")
            .encode_utf16()
            .chain([0])
            .collect();
        let handle = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            null(),
            PAGE_READWRITE,
            0,
            8,
            name.as_ptr(),
        );
        if handle.is_null() {
            return None;
        }
        let section = OwnedHandle::from_raw_handle(handle);
        let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, 8);
        (!view.Value.is_null()).then(|| (section, AtomicU64::from_ptr(view.Value.cast())))
    })
    .as_ref()
    .map(|(_, value)| *value)
}

fn stamp(hwnd: HWND) -> usize {
    // SAFETY: read only Hu's marker. No cross-process pointers or messages.
    unsafe { GetPropW(hwnd, VIEWER) as usize }
}

fn word(hwnd: HWND) -> u64 {
    // Windows user handles have 32 significant bits even on x64.
    let sequence = raw::seq_num().map_or(0, |s| s.get());
    (u64::from(sequence) << 32) | u64::from(hwnd as u32)
}

fn owner(value: u64) -> HWND {
    value as i32 as isize as HWND
}

unsafe extern "system" fn recent(hwnd: HWND, data: LPARAM) -> i32 {
    // SAFETY: EnumWindows passes our stack value synchronously.
    let best = unsafe { &mut *(data as *mut (usize, HWND)) };
    let time = stamp(hwnd);
    if time > best.0 {
        *best = (time, hwnd);
    }
    1
}

fn selected() -> Option<u64> {
    let slot = slot()?;
    let current = slot.load(Ordering::Acquire);
    if current != 0 && stamp(owner(current)) != 0 {
        return Some(current);
    }
    // A clean disconnect or an exited process must not make its last copy
    // eligible for the preceding viewer. Start a new baseline on fallback.
    let mut best = (0usize, std::ptr::null_mut::<std::ffi::c_void>());
    // SAFETY: only consider windows marked by connected Hu viewers.
    if unsafe { EnumWindows(Some(recent), (&raw mut best) as LPARAM) } == 0 {
        return None;
    }
    let next = if best.1.is_null() { 0 } else { word(best.1) };
    Some(
        slot.compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire)
            .map_or_else(|winner| winner, |_| next),
    )
}

fn activate(hwnd: HWND) {
    // SAFETY: called on our UI thread. A delayed focus event must not steal
    // the route back from a newer foreground viewer.
    unsafe {
        if GetForegroundWindow() != hwnd || IsIconic(hwnd) != 0 {
            return;
        }
        let Some(slot) = slot() else { return };
        SetPropW(hwnd, VIEWER, (GetTickCount64() as usize).max(2) as HANDLE);
        let old = slot.load(Ordering::Acquire);
        if owner(old) != hwnd {
            let new = word(hwnd);
            if GetForegroundWindow() == hwnd {
                let _ = slot.compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }
}

pub(crate) fn automatic(hwnd: isize, sequence: u32) -> bool {
    if hwnd == 0 || sequence == 0 {
        return false;
    }
    // Block immediately if the next viewer is foreground but has not yet
    // processed WM_ACTIVATE. Ordinary local applications keep the route.
    let front = unsafe { GetForegroundWindow() };
    (front as isize == hwnd || front.is_null() || stamp(front) == 0)
        && selected()
            .is_some_and(|word| owner(word) as isize == hwnd && (word >> 32) as u32 != sequence)
}

unsafe extern "system" fn events(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_SETFOCUS => activate(hwnd),
        WM_ACTIVATE if wp & 0xffff != 0 => activate(hwnd),
        WM_CLIPBOARDUPDATE => {
            let _ = WAKE.try_with(|all| {
                let ctx = all.borrow().get(&(hwnd as isize)).cloned();
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            });
        }
        WM_NCDESTROY => detach(hwnd),
        _ => (),
    }
    // SAFETY: forward the original arguments to the rest of the chain.
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn detach(hwnd: HWND) {
    let _ = WAKE.try_with(|all| all.borrow_mut().remove(&(hwnd as isize)));
    // SAFETY: invoked once for the live registration on this UI thread.
    unsafe {
        if RemoveWindowSubclass(hwnd, Some(events), 1) != 0 {
            RemoveClipboardFormatListener(hwnd);
            RemovePropW(hwnd, VIEWER);
            if slot().is_some_and(|s| owner(s.load(Ordering::Acquire)) == hwnd) {
                selected();
            }
        }
    }
}

pub(super) struct Route {
    hwnd: isize,
    pub listening: bool,
}

impl Route {
    pub fn register(hwnd: isize) -> Option<Self> {
        if hwnd == 0 || slot().is_none() {
            return None;
        }
        let h = hwnd as HWND;
        // A read-only or sync-disabled viewer also participates: selecting
        // it must silence the previous Mac, never redirect to that Mac.
        unsafe {
            if SetWindowSubclass(h, Some(events), 1, 0) == 0 {
                return None;
            }
            if SetPropW(h, VIEWER, 1 as HANDLE) == 0 {
                RemoveWindowSubclass(h, Some(events), 1);
                return None;
            }
            activate(h);
            selected();
            Some(Self {
                hwnd,
                listening: AddClipboardFormatListener(h) != 0,
            })
        }
    }

    pub fn watch(&self, ctx: &egui::Context, on: bool) {
        WAKE.with(|all| {
            let mut all = all.borrow_mut();
            if on && self.listening {
                all.entry(self.hwnd).or_insert_with(|| ctx.clone());
            } else {
                all.remove(&self.hwnd);
            }
        });
    }
}

impl Drop for Route {
    fn drop(&mut self) {
        detach(self.hwnd as HWND);
    }
}

#[cfg(test)]
fn test_parent() -> u32 {
    std::env::var("HU_TEST_ROUTE_PARENT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(std::process::id)
}

#[test]
fn one_destination_across_processes() {
    use std::{process::Command, ptr::null_mut};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
    };
    // Hidden windows and synthetic sequence numbers. Neither process opens
    // the user's clipboard or activates a window on their desktop.
    let h = unsafe {
        CreateWindowExW(
            0,
            w!("STATIC"),
            null(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            32,
            32,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!h.is_null());
    let route = Route::register(h as isize).unwrap();
    let shared = slot().unwrap();
    if test_parent() == std::process::id() {
        assert_eq!(owner(selected().unwrap()), h);
        let initial = (77u64 << 32) | u64::from(h as u32);
        shared.store(initial, Ordering::Release);
        assert!(!automatic(h as isize, 77));
        assert!(automatic(h as isize, 78));
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "clipboard::route::one_destination_across_processes",
            ])
            .env("HU_TEST_ROUTE_PARENT", std::process::id().to_string())
            .env("HU_TEST_ROUTE_INITIAL", initial.to_string())
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        // Closing the selected child must have reselected this window.
        assert_eq!(owner(shared.load(Ordering::Acquire)), h);
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    } else {
        let initial: u64 = std::env::var("HU_TEST_ROUTE_INITIAL")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(selected(), Some(initial));
        let other = owner(initial) as isize;
        assert!(!automatic(h as isize, 78));
        shared.store((78u64 << 32) | u64::from(h as u32), Ordering::Release);
        assert!(!automatic(h as isize, 78));
        assert!(!automatic(other, 79));
        assert!(automatic(h as isize, 79));
    }
    drop(route);
    unsafe { DestroyWindow(h) };
}
