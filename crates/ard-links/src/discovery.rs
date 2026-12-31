use super::Discovered;
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_void},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, SyncSender},
    },
    time::{Duration, Instant},
};
use windows_sys::{Win32::NetworkManagement::Dns::*, core::w};

type Devices = BTreeMap<String, Discovered>;
struct Browse {
    devices: Devices,
    addresses: BTreeMap<String, Vec<IpAddr>>,
    changed: SyncSender<()>,
}

impl Browse {
    // DNS-SD can report a service and its addresses in separate callbacks.
    // Keep them together only for this browse. A subsequent scan starts empty.
    fn merge(
        &mut self,
        targets: Vec<(String, String, u16, u32)>,
        addresses: Vec<(String, IpAddr, u32)>,
    ) -> bool {
        let mut changed = false;
        let mut address_changed = false;
        for (owner, ip, ttl) in addresses {
            if owner.is_empty() || matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()) {
                continue;
            }
            let key = owner.to_lowercase();
            if ttl == 0 {
                if let Some(ips) = self.addresses.get_mut(&key) {
                    let n = ips.len();
                    ips.retain(|old| *old != ip);
                    address_changed |= ips.len() != n;
                    if ips.is_empty() {
                        self.addresses.remove(&key);
                    }
                }
            } else {
                let ips = self.addresses.entry(key).or_default();
                if !ips.contains(&ip) {
                    ips.push(ip);
                    address_changed = true;
                }
            }
        }

        for (owner, hostname, port, ttl) in targets {
            const SUFFIX: &str = "._rfb._tcp.local";
            let key = owner.to_lowercase();
            let Some(display) = key.strip_suffix(SUFFIX) else {
                continue;
            };
            if ttl == 0 {
                changed |= self.devices.remove(&key).is_some();
                continue;
            }
            if hostname.is_empty() || display.is_empty() || port == 0 {
                continue;
            }
            let title = owner.get(..owner.len() - SUFFIX.len()).unwrap_or(&owner);
            if self.devices.get(&key).is_some_and(|old| {
                old.name == title && old.hostname == hostname && old.port == port
            }) {
                continue;
            }
            self.devices.insert(
                key,
                Discovered {
                    name: title.to_owned(),
                    host: hostname.clone(),
                    hostname,
                    port,
                },
            );
            changed = true;
        }

        if changed || address_changed {
            for service in self.devices.values_mut() {
                let host = self
                    .addresses
                    .get(&service.hostname.to_lowercase())
                    .and_then(|ips| ips.iter().find(|ip| ip.is_ipv4()).or_else(|| ips.first()))
                    .map(ToString::to_string)
                    .unwrap_or_else(|| service.hostname.clone());
                if service.host != host {
                    service.host = host;
                    changed = true;
                }
            }
        }
        changed
    }
}

static BROWSES: LazyLock<Mutex<BTreeMap<usize, Browse>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicUsize = AtomicUsize::new(1);
type HostQueries = BTreeMap<usize, (String, SyncSender<IpAddr>)>;
static HOST_QUERIES: LazyLock<Mutex<HostQueries>> = LazyLock::new(Mutex::default);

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
    let mut addresses = Vec::new();
    let mut record = head;
    while let Some(rr) = unsafe { record.as_ref() } {
        let owner = unsafe { name(rr.pName) };
        match rr.wType {
            DNS_TYPE_SRV => {
                // Each union field is selected by the record's type tag.
                let srv = unsafe { rr.Data.SRV };
                targets.push((owner, unsafe { name(srv.pNameTarget) }, srv.wPort, rr.dwTtl));
            }
            DNS_TYPE_A => addresses.push((
                owner,
                IpAddr::V4(Ipv4Addr::from(unsafe { rr.Data.A.IpAddress }.to_ne_bytes())),
                rr.dwTtl,
            )),
            DNS_TYPE_AAAA => addresses.push((
                owner,
                IpAddr::V6(Ipv6Addr::from(unsafe { rr.Data.AAAA.Ip6Address.IP6Byte })),
                rr.dwTtl,
            )),
            _ => {}
        }
        record = rr.pNext;
    }
    let Ok(mut browses) = BROWSES.lock() else {
        return;
    };
    let Some(browse) = browses.get_mut(&(context as usize)) else {
        return;
    };
    if browse.merge(targets, addresses) {
        // Do not wait for the UI or call application code from DNSAPI.
        let _ = browse.changed.try_send(());
    }
}

pub fn discover(duration: Duration) -> io::Result<Vec<Discovered>> {
    discover_with_updates(duration, |_| {})
}

/// Report full snapshots from the caller's thread as services change.
/// The final return includes any last additions and goodbyes during cancellation.
pub fn discover_with_updates(
    duration: Duration,
    mut publish: impl FnMut(Vec<Discovered>),
) -> io::Result<Vec<Discovered>> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (changed, updates) = mpsc::sync_channel(1);
    BROWSES
        .lock()
        .map_err(|_| io::Error::other("设备发现不可用"))?
        .insert(
            id,
            Browse {
                devices: Devices::new(),
                addresses: BTreeMap::new(),
                changed,
            },
        );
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
        let start = Instant::now();
        while let Some(left) = duration.checked_sub(start.elapsed()) {
            if updates.recv_timeout(left).is_err() {
                break;
            }
            let snapshot = BROWSES.lock().ok().and_then(|b| {
                b.get(&id)
                    .map(|browse| browse.devices.values().cloned().collect())
            });
            let Some(snapshot) = snapshot else { break };
            publish(snapshot);
        }
        unsafe { DnsServiceBrowseCancel(&cancel) };
    }
    let devices = BROWSES
        .lock()
        .map_err(|_| io::Error::other("设备发现不可用"))?
        .remove(&id)
        .map(|browse| browse.devices)
        .unwrap_or_default();
    if status != windows_sys::Win32::Foundation::DNS_REQUEST_PENDING {
        return Err(io::Error::from_raw_os_error(status));
    }
    Ok(devices.into_values().collect())
}

fn record_ip(record: &DNS_RECORDA) -> Option<IpAddr> {
    match record.wType {
        DNS_TYPE_A => Some(Ipv4Addr::from(unsafe { record.Data.A.IpAddress }.to_ne_bytes()).into()),
        DNS_TYPE_AAAA => {
            let ip = Ipv6Addr::from(unsafe { record.Data.AAAA.Ip6Address.IP6Byte });
            // DNS_QUERY_RESULT does not identify the response interface. The
            // system resolver can still supply scoped link-local IPv6 addresses.
            (!ip.is_unicast_link_local()).then_some(ip.into())
        }
        _ => None,
    }
}

fn answer_matches(record: &DNS_RECORDA, host: &str) -> bool {
    if record.pName.is_null() || record.dwTtl == 0 {
        return false;
    }
    // Windows sets DNS_RECORD_FLAGS.CharSet (bits 3–4). The generated
    // DNS_QUERY_RESULT type uses an ANSI pointer independent of that tag.
    let charset = ((unsafe { record.Flags.DW } >> 3) & 3) as i32;
    if charset == DnsCharSetUnicode {
        host.eq_ignore_ascii_case(&unsafe { name(record.pName.cast()) })
    } else if charset == DnsCharSetUtf8 || charset == DnsCharSetAnsi {
        unsafe { CStr::from_ptr(record.pName.cast()) }
            .to_str()
            .is_ok_and(|owner| host.eq_ignore_ascii_case(owner.trim_end_matches('.')))
    } else {
        false
    }
}

unsafe extern "system" fn host_answer(
    context: *const c_void,
    _handle: *mut MDNS_QUERY_HANDLE,
    result: *mut DNS_QUERY_RESULT,
) {
    let Some(result) = (unsafe { result.as_ref() }) else {
        return;
    };
    let head = result.pQueryRecords;
    let _records = Records(head.cast());
    if result.QueryStatus != 0 {
        return;
    }
    let Ok(queries) = HOST_QUERIES.lock() else {
        return;
    };
    let Some((hostname, answers)) = queries.get(&(context as usize)) else {
        return;
    };
    let mut record = head;
    while let Some(rr) = unsafe { record.as_ref() } {
        if answer_matches(rr, hostname)
            && let Some(ip) = record_ip(rr)
        {
            let _ = answers.try_send(ip);
        }
        record = rr.pNext;
    }
}

pub(super) fn lookup_host(
    host: &str,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Vec<IpAddr> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (send, answers) = mpsc::sync_channel(16);
    let Ok(mut queries) = HOST_QUERIES.lock() else {
        return Vec::new();
    };
    queries.insert(id, (host.to_owned(), send));
    drop(queries);

    let query_name: Vec<_> = host.encode_utf16().chain(Some(0)).collect();
    let requests = [DNS_TYPE_A, DNS_TYPE_AAAA].map(|query_type| MDNS_QUERY_REQUEST {
        Version: DNS_QUERY_REQUEST_VERSION1,
        Query: query_name.as_ptr(),
        QueryType: query_type,
        pQueryCallback: Some(host_answer),
        pQueryContext: id as *mut c_void,
        ..MDNS_QUERY_REQUEST::default()
    });
    let mut handles = [MDNS_QUERY_HANDLE::default(); 2];
    let mut started = [false; 2];
    // DNSAPI owns the asynchronous operation. Keep the UTF-16 query and
    // handles in place until stopped; a late callback sees only a numeric key.
    for i in 0..handles.len() {
        started[i] = unsafe { DnsStartMulticastQuery(&requests[i], &mut handles[i]) } == 0;
    }
    let mut ips = Vec::new();
    let mut end = deadline.min(Instant::now() + Duration::from_millis(1400));
    while started.contains(&true) && ips.len() < 8 && !cancelled() {
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Ok(ip) = answers.recv_timeout(remaining.min(Duration::from_millis(50))) {
            if ips.is_empty() {
                end = end.min(Instant::now() + Duration::from_millis(120));
            }
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
    }
    for (handle, active) in handles.iter_mut().zip(started) {
        if active {
            unsafe { DnsStopMulticastQuery(handle) };
        }
    }
    if let Ok(mut queries) = HOST_QUERIES.lock() {
        queries.remove(&id);
    }
    ips
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multicast_only_accepts_live_records_for_the_exact_owner() {
        let mut unicode = "Mac-Mini.Local."
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let mut record = DNS_RECORDA {
            pName: unicode.as_mut_ptr().cast(),
            Flags: DNS_RECORDA_0 {
                DW: (DnsCharSetUnicode as u32) << 3,
            },
            dwTtl: 60,
            wType: DNS_TYPE_A,
            ..DNS_RECORDA::default()
        };
        record.Data.A = DNS_A_DATA {
            IpAddress: u32::from_ne_bytes([192, 0, 2, 25]),
        };
        assert!(answer_matches(&record, "mac-mini.local"));
        assert!(!answer_matches(&record, "guest.local"));
        assert_eq!(
            record_ip(&record),
            Some(Ipv4Addr::new(192, 0, 2, 25).into())
        );

        let mut utf8 = *b"mac-mini.local.\0";
        record.pName = utf8.as_mut_ptr();
        record.Flags = DNS_RECORDA_0 {
            DW: (DnsCharSetUtf8 as u32) << 3,
        };
        assert!(answer_matches(&record, "Mac-Mini.local"));
        record.dwTtl = 0; // mDNS goodbye.
        assert!(!answer_matches(&record, "mac-mini.local"));
    }

    #[test]
    fn split_browse_records_converge_and_goodbyes_retire_only_their_owner() {
        let mut scan = Browse {
            devices: Devices::new(),
            addresses: BTreeMap::new(),
            changed: mpsc::sync_channel(1).0,
        };
        let service = || ("Desk._rfb._tcp.local".into(), "Mac.local".into(), 5900, 120);
        let v4: IpAddr = "192.0.2.5".parse().unwrap();
        let v6: IpAddr = "2001:db8::5".parse().unwrap();
        let addr = |ip, ttl| ("mac.LOCAL".into(), ip, ttl);
        let row = |b: &Browse| b.devices.values().next().unwrap().host.clone();

        assert!(scan.merge(vec![service()], vec![]));
        assert_eq!(row(&scan), "Mac.local");
        assert!(!scan.merge(vec![], vec![("other.local".into(), v4, 120)]));
        assert!(scan.merge(vec![], vec![addr(v6, 120)]));
        assert_eq!(row(&scan), v6.to_string());
        assert!(scan.merge(vec![], vec![addr(v4, 120)]));
        assert_eq!(row(&scan), v4.to_string());
        assert!(!scan.merge(vec![service()], vec![addr(v4, 120)]));
        assert!(scan.merge(vec![], vec![addr(v4, 0)]));
        assert_eq!(row(&scan), v6.to_string());
        let mut goodbye = service();
        goodbye.3 = 0;
        assert!(scan.merge(vec![goodbye], vec![]));
        assert!(scan.devices.is_empty());
        assert!(scan.merge(vec![service()], vec![]));
        assert_eq!(row(&scan), v6.to_string());
        assert!(scan.merge(vec![], vec![addr(v6, 0)]));
        assert_eq!(row(&scan), "Mac.local");
    }

    #[test]
    #[ignore = "requires an authorized Mac advertising _rfb._tcp on this LAN"]
    fn supplied_service_is_returned_by_windows() {
        let expected = std::env::var("PERCHDESK_TEST_HOST").expect("set expected test address");
        let contains =
            |devices: &[Discovered]| devices.iter().any(|d| d.host == expected && d.port > 0);
        let start = Instant::now();
        let mut first = None;
        let devices = discover_with_updates(Duration::from_secs(3), |snapshot| {
            if first.is_none() && contains(&snapshot) {
                first = Some(start.elapsed());
            }
        })
        .expect("Windows DNS-SD request");
        let first = first.expect("expected an incremental service update");
        assert!(contains(&devices));
        eprintln!("known service first {first:?}, final {:?}", start.elapsed());
    }
}
