//! Dynamically loaded LGPL compatibility library. Symbols are resolved with
//! their explicit version. Each user keeps its handle alive until close.

use std::{
    ffi::{CStr, c_void},
    ptr::NonNull,
};

pub(super) struct Library(NonNull<c_void>);

impl Library {
    pub(super) fn open() -> Option<Self> {
        // SAFETY: bionic resolves a fixed soname in this APK's own namespace.
        NonNull::new(unsafe {
            libc::dlopen(c"libhuaac.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
        })
        .map(Self)
    }

    pub(super) fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: handle is open and name is NUL terminated.
        NonNull::new(unsafe { libc::dlsym(self.0.as_ptr(), name.as_ptr()) }).map(NonNull::as_ptr)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: one matching successful dlopen, after the last symbol use.
        unsafe { libc::dlclose(self.0.as_ptr()) };
    }
}
