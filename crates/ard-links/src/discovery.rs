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
static BROWSES: LazyLock<Mutex<BTreeMap<usize, Devices>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicUsize = AtomicUsize::new(1);
type HostQueries = BTreeMap<usize, (String, SyncSender<IpAddr>)>;
static HOST_QUERIES: LazyLock<Mutex<HostQueries>> = LazyLock::new(Mutex::default);

struct Records(*const DNS_RECORDW);
impl Drop for Records {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 非空的 self.0 是 DNSAPI 回调交给我们的记录链表头，只由本守卫释放一次，
            // 且释放后不再访问；DnsFreeRecordList 与该链表的分配方式匹配。
            unsafe { DnsFree(self.0.cast(), DnsFreeRecordList) };
        }
    }
}

/// # Safety
/// `ptr` 必须为空，或指向在本调用期间有效、以 NUL 结尾的 UTF-16 字符串（最多读取 1024 个单元）。
unsafe fn name(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // DNSAPI owns these NUL-terminated UTF-16 names until DnsFree.
    let mut len = 0;
    // SAFETY: 调用方保证 ptr 非空且指向以 NUL 结尾的字符串；循环在遇到 NUL 或 1024 处
    // 停止，读取不会越过结尾 NUL。
    while len < 1024 && unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: 上面的循环已确认 [ptr, ptr+len) 均为有效且已初始化的 u16，借用不超出本语句，
    // 字符串内容在 DnsFree 之前不会被修改。
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) })
        .trim_end_matches('.')
        .to_owned()
}

/// # Safety
/// 仅由 DnsServiceBrowse 作为回调调用：`head` 为空或指向 DNSAPI 分配、以 pNext 串联的记录链表，
/// 其所有权转交给本函数；`context` 是 discover 传入的数字键，不会被解引用。
unsafe extern "system" fn found(status: u32, context: *const c_void, head: *const DNS_RECORDW) {
    let _records = Records(head);
    if status != 0 {
        return;
    }
    let mut targets = Vec::new();
    let mut addresses: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();
    let mut record = head;
    // SAFETY: record 为空或指向链表中仍有效的记录；_records 在函数结束前才释放整条链表。
    while let Some(rr) = unsafe { record.as_ref() } {
        // SAFETY: pName 由 DNSAPI 填写，为空或以 NUL 结尾，生命期同链表。
        let owner = unsafe { name(rr.pName) };
        match rr.wType {
            DNS_TYPE_SRV => {
                // Each union field is selected by the record's type tag.
                // SAFETY: wType 为 DNS_TYPE_SRV 时，DNSAPI 写入的正是 Data.SRV 这一联合体成员。
                let srv = unsafe { rr.Data.SRV };
                // SAFETY: SRV 目标名由 DNSAPI 填写，为空或以 NUL 结尾，生命期同链表。
                targets.push((owner, unsafe { name(srv.pNameTarget) }, srv.wPort, rr.dwTtl));
            }
            DNS_TYPE_A => addresses
                .entry(owner.to_lowercase())
                .or_default()
                .push(IpAddr::V4(Ipv4Addr::from(
                    // SAFETY: wType 为 DNS_TYPE_A 时有效成员是 Data.A；u32 读取无无效位模式。
                    unsafe { rr.Data.A.IpAddress }.to_ne_bytes(),
                ))),
            DNS_TYPE_AAAA => addresses
                .entry(owner.to_lowercase())
                .or_default()
                // SAFETY: wType 为 DNS_TYPE_AAAA 时有效成员是 Data.AAAA；字节数组无无效位模式。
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
    // SAFETY: request 与 cancel 在调用期间有效；QueryName 是静态 UTF-16 字面量，回调 found
    // 的签名与 PDNS_SERVICE_BROWSE_CALLBACK 一致，上下文只是数字键，不指向任何栈内存。
    let status = unsafe { DnsServiceBrowse(&request, &mut cancel) };
    if status == windows_sys::Win32::Foundation::DNS_REQUEST_PENDING {
        std::thread::sleep(duration);
        // SAFETY: cancel 由上面成功（PENDING）的 DnsServiceBrowse 填写，且只取消这一次。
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

fn record_ip(record: &DNS_RECORDA) -> Option<IpAddr> {
    match record.wType {
        // SAFETY: wType 为 DNS_TYPE_A 时有效成员是 Data.A；u32 读取无无效位模式。
        DNS_TYPE_A => Some(Ipv4Addr::from(unsafe { record.Data.A.IpAddress }.to_ne_bytes()).into()),
        DNS_TYPE_AAAA => {
            // SAFETY: wType 为 DNS_TYPE_AAAA 时有效成员是 Data.AAAA；字节数组无无效位模式。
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
    // SAFETY: Flags 联合体的两个成员都是 32 位整数视图，任何位模式读取 DW 都有效。
    let charset = ((unsafe { record.Flags.DW } >> 3) & 3) as i32;
    if charset == DnsCharSetUnicode {
        // SAFETY: CharSet 为 Unicode 时 pName（上面已判非空）指向 DNSAPI 或调用方提供的
        // 以 NUL 结尾的 UTF-16 名称，在 record 借用期间有效。
        host.eq_ignore_ascii_case(&unsafe { name(record.pName.cast()) })
    } else if charset == DnsCharSetUtf8 || charset == DnsCharSetAnsi {
        // SAFETY: CharSet 为 UTF-8/ANSI 时 pName（上面已判非空）指向以 NUL 结尾的字节串，
        // 在 record 借用期间有效。
        unsafe { CStr::from_ptr(record.pName.cast()) }
            .to_str()
            .is_ok_and(|owner| host.eq_ignore_ascii_case(owner.trim_end_matches('.')))
    } else {
        false
    }
}

/// # Safety
/// 仅由 DnsStartMulticastQuery 作为回调调用：`result` 为空或指向本次回调期间有效的结果，
/// 其中记录链表的所有权转交给本函数；`context` 是 lookup_host 传入的数字键，不会被解引用。
unsafe extern "system" fn host_answer(
    context: *const c_void,
    _handle: *mut MDNS_QUERY_HANDLE,
    result: *mut DNS_QUERY_RESULT,
) {
    // SAFETY: DNSAPI 保证 result 为空或在本回调期间指向有效的 DNS_QUERY_RESULT。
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
    // SAFETY: record 为空或指向链表中仍有效的记录；_records 在函数结束前才释放整条链表。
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
    // SAFETY: requests 中的 Query 指向 query_name（NUL 结尾），它与 handles 都活到下面的
    // DnsStopMulticastQuery 之后；回调 host_answer 的签名与 SDK 一致。
    for i in 0..handles.len() {
        // SAFETY: requests 的 Query 指向 query_name（NUL 结尾），它与 handles 都活到
        // 下面的 DnsStopMulticastQuery 之后；回调 host_answer 的签名与 SDK 一致。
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
            // SAFETY: handle 由成功启动的 DnsStartMulticastQuery 填写，且每个只停止一次。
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
    #[ignore = "requires an authorized Mac advertising _rfb._tcp on this LAN"]
    fn supplied_service_is_returned_by_windows() {
        let expected = std::env::var("PERCHDESK_TEST_HOST").expect("set expected test address");
        let devices = discover(Duration::from_secs(3)).expect("Windows DNS-SD request");
        assert!(devices.iter().any(|d| d.host == expected && d.port > 0));
    }
}
