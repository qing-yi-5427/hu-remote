//! Follow the same render role used by Device::open. A notification may
//! arrive on any COM thread. Never wait, retain the device ID, or call
//! back into MMDevice there. The next audio wake handles the actual move.

use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::{
    Foundation::{ERROR_NOT_FOUND, PROPERTYKEY},
    Media::Audio::{
        DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
        IMMNotificationClient_Impl, eConsole, eRender,
    },
};
use windows_core::{ComObject, PCWSTR, Result, implement};

#[implement(IMMNotificationClient)]
struct Listener {
    changed: AtomicBool,
}

impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole {
            self.changed.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

pub(super) struct DefaultOutput {
    devices: IMMDeviceEnumerator,
    listener: ComObject<Listener>,
}

impl DefaultOutput {
    pub(super) fn watch(devices: &IMMDeviceEnumerator) -> Result<Self> {
        let listener = ComObject::new(Listener {
            changed: AtomicBool::new(false),
        });
        // SAFETY: Registration borrows the COM object. Keep both references
        // on the worker through unregistration, even if activation fails.
        unsafe { devices.RegisterEndpointNotificationCallback(listener.as_interface())? };
        Ok(Self {
            devices: devices.clone(),
            listener,
        })
    }

    pub(super) fn changed(&self) -> bool {
        self.listener.changed.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn notify(&self, flow: EDataFlow, role: ERole) {
        // SAFETY: Exercise the registered vtable without touching OS defaults.
        unsafe {
            self.listener
                .as_interface::<IMMNotificationClient>()
                .OnDefaultDeviceChanged(flow, role, PCWSTR::null())
                .unwrap();
        }
    }
}

impl Drop for DefaultOutput {
    fn drop(&mut self) {
        // SAFETY: Same enumerator, interface and COM apartment as registration.
        let result = unsafe {
            self.devices
                .UnregisterEndpointNotificationCallback(self.listener.as_interface())
        };
        if result.is_err_and(|e| e.code() != ERROR_NOT_FOUND.to_hresult()) {
            // Unless already absent, an error cannot rule out Windows borrowing
            // the callback. Keep only its atomic flag alive, never a device.
            std::mem::forget(self.listener.clone());
        }
    }
}
