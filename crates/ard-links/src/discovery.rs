use super::Discovered;
use std::{
    collections::BTreeMap,
    ffi::c_void,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use windows_sys::{Win32::NetworkManagement::Dns::*, core::w};

type Devices = BTreeMap<String, Discovered>;
static BROWSES: LazyLock<Mutex<BTreeMap<usize, Devices>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicUsize = AtomicUsize::new(1);

struct Records(*const DNS_RECORDW);
impl Drop for Records {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DnsFree(self.0.cast(), DnsFreeRecordList) };
        }
    }
}

unsafe fn name(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // DNSAPI owns these NUL-terminated UTF-16 names until DnsFree.
    let mut len = 0;
    while len < 1024 && unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) })
        .trim_end_matches('.')
        .to_owned()
}

unsafe extern "system" fn found(status: u32, context: *const c_void, head: *const DNS_RECORDW) {
    let _records = Records(head);
    if status != 0 {
        return;
    }
    let mut targets = Vec::new();
    let mut addresses: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();
    let mut record = head;
    while let Some(rr) = unsafe { record.as_ref() } {
        let owner = unsafe { name(rr.pName) };
        match rr.wType {
            DNS_TYPE_SRV => {
                // Each union field is selected by the record's type tag.
                let srv = unsafe { rr.Data.SRV };
                targets.push((owner, unsafe { name(srv.pNameTarget) }, srv.wPort, rr.dwTtl));
            }
            DNS_TYPE_A => addresses
                .entry(owner.to_lowercase())
                .or_default()
                .push(IpAddr::V4(Ipv4Addr::from(
                    unsafe { rr.Data.A.IpAddress }.to_ne_bytes(),
                ))),
            DNS_TYPE_AAAA => addresses
                .entry(owner.to_lowercase())
                .or_default()
                .push(IpAddr::V6(Ipv6Addr::from(unsafe {
                    rr.Data.AAAA.Ip6Address.IP6Byte
                }))),
            _ => {}
        }
        record = rr.pNext;
    }
    let Ok(mut browses) = BROWSES.lock() else {
        return;
    };
    let Some(devices) = browses.get_mut(&(context as usize)) else {
        return;
    };
    for (owner, hostname, port, ttl) in targets {
        let key = owner.to_lowercase();
        let Some(display) = key.strip_suffix("._rfb._tcp.local") else {
            continue;
        };
        if ttl == 0 {
            devices.remove(&key);
            continue;
        }
        if hostname.is_empty() || display.is_empty() || port == 0 {
            continue;
        }
        let host = addresses
            .get(&hostname.to_lowercase())
            .and_then(|ips| {
                ips.iter().find(|addr| addr.is_ipv4()).or_else(|| {
                    ips.iter()
                        .find(|addr| !matches!(addr, IpAddr::V6(v6) if v6.is_unicast_link_local()))
                })
            })
            .map(ToString::to_string)
            .unwrap_or_else(|| hostname.clone());
        let title = owner
            .get(..owner.len() - "._rfb._tcp.local".len())
            .unwrap_or(&owner);
        devices.insert(
            key,
            Discovered {
                name: title.to_owned(),
                hostname,
                host,
                port,
            },
        );
    }
}

pub fn discover(duration: Duration) -> io::Result<Vec<Discovered>> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    BROWSES
        .lock()
        .map_err(|_| io::Error::other("设备发现不可用"))?
        .insert(id, Devices::new());
    let request = DNS_SERVICE_BROWSE_REQUEST {
        Version: 1,
        InterfaceIndex: 0,
        QueryName: w!("_rfb._tcp.local"),
        Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 {
            pBrowseCallback: Some(found),
        },
        pQueryContext: id as *mut c_void,
    };
    let mut cancel = DNS_SERVICE_CANCEL::default();
    // Windows performs DNS-SD on behalf of this desktop application.
    // A numeric context also makes late callbacks after cancellation harmless.
    let status = unsafe { DnsServiceBrowse(&request, &mut cancel) };
    if status == windows_sys::Win32::Foundation::DNS_REQUEST_PENDING {
        std::thread::sleep(duration);
        unsafe { DnsServiceBrowseCancel(&cancel) };
    }
    let devices = BROWSES
        .lock()
        .map_err(|_| io::Error::other("设备发现不可用"))?
        .remove(&id)
        .unwrap_or_default();
    if status != windows_sys::Win32::Foundation::DNS_REQUEST_PENDING {
        return Err(io::Error::from_raw_os_error(status));
    }
    Ok(devices.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an authorized Mac advertising _rfb._tcp on this LAN"]
    fn supplied_service_is_returned_by_windows() {
        let expected = std::env::var("PERCHDESK_TEST_HOST").expect("set expected test address");
        let devices = discover(Duration::from_secs(3)).expect("Windows DNS-SD request");
        assert!(devices.iter().any(|d| d.host == expected && d.port > 0));
    }
}
