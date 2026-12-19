//! Windows IPv4 adapter. The DLL must reside beside the executable.
use super::*;
use std::{io, sync::Arc};
use windows_sys::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::*};

pub(super) struct Tun {
    session: Arc<wintun::Session>,
    packets: tokio::sync::Mutex<mpsc::Receiver<Vec<u8>>>,
    index: u32,
}

impl Drop for Tun {
    fn drop(&mut self) {
        let _ = self.session.shutdown();
    }
}

fn check(code: u32) -> Result<()> {
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32).into());
    }
    Ok(())
}

fn addr(ip: Ipv4Addr) -> SOCKADDR_INET {
    let mut a = SOCKADDR_IN {
        sin_family: AF_INET,
        ..Default::default()
    };
    a.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
    SOCKADDR_INET { Ipv4: a }
}

fn sync(config: &Config, peer: Ipv4Addr, index: u32) -> Result<()> {
    use std::fmt::Write;
    let mut table = String::new();
    let mut ours = HashMap::new();
    // SAFETY: GetIpForwardTable2 supplies NumEntries IPv4 rows, copied before FreeMibTable.
    unsafe {
        let mut ptr = std::ptr::null_mut();
        check(GetIpForwardTable2(AF_INET, &mut ptr))?;
        for row in std::slice::from_raw_parts((*ptr).Table.as_ptr(), (*ptr).NumEntries as usize) {
            let p = row.DestinationPrefix;
            if p.PrefixLength == 0 {
                continue;
            }
            let ip = Ipv4Addr::from(p.Prefix.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes());
            let Ok(net) = Ipv4Net::new(ip, p.PrefixLength) else {
                continue;
            };
            if row.InterfaceIndex == index {
                if row.Protocol == MIB_IPPROTO_NETMGMT && row.Metric == 3 {
                    ours.insert(net, *row);
                }
            } else if !ip.is_multicast() && !ip.is_broadcast() {
                let _ = writeln!(table, "{net}");
            }
        }
        FreeMibTable(ptr.cast());
    }
    let wanted = desired(config, peer, &table);
    for (n, row) in &ours {
        if !wanted.contains(n) {
            // SAFETY: row is a copy from this adapter's route table.
            check(unsafe { DeleteIpForwardEntry2(row) })?;
        }
    }
    for n in wanted {
        if ours.contains_key(&n) {
            continue;
        }
        let mut row = MIB_IPFORWARD_ROW2::default();
        // SAFETY: initialized local row, valid until CreateIpForwardEntry2 returns.
        unsafe { InitializeIpForwardEntry(&mut row) };
        row.InterfaceIndex = index;
        row.DestinationPrefix.Prefix = addr(n.network());
        row.DestinationPrefix.PrefixLength = n.prefix_len();
        row.NextHop = addr(Ipv4Addr::UNSPECIFIED);
        row.Metric = 3;
        row.Protocol = MIB_IPPROTO_NETMGMT;
        check(unsafe { CreateIpForwardEntry2(&row) })?;
    }
    Ok(())
}

pub(super) async fn create_tun(config: &Config, peer: Ipv4Addr) -> Result<Tun> {
    let dll = std::env::current_exe()?.with_file_name("wintun.dll");
    // SAFETY: use only the administrator-installed Wintun DLL, never search the PATH.
    let library = unsafe { wintun::load_from_path(dll) }
        .context("install official amd64 wintun.dll beside szut-link.exe")?;
    let adapter = wintun::Adapter::create(&library, "szut0", "szut-link", None)
        .context("create Wintun adapter (administrator required)")?;
    let index = adapter.get_adapter_index()?;
    let session = Arc::new(adapter.start_session(0x400000)?);
    adapter.set_mtu(1400)?;
    // A route may be visible before Windows has a usable source address.
    let mut row = MIB_UNICASTIPADDRESS_ROW::default();
    // SAFETY: all IP Helper calls use a local row and the live adapter index.
    unsafe { InitializeUnicastIpAddressEntry(&mut row) };
    row.InterfaceIndex = index;
    row.Address = addr(Ipv4Addr::new(198, 18, 0, 1));
    row.OnLinkPrefixLength = 32;
    check(unsafe { CreateUnicastIpAddressEntry(&row) }).context("assign Wintun IPv4")?;
    timeout(Duration::from_secs(10), async {
        loop {
            check(unsafe { GetUnicastIpAddressEntry(&mut row) })?;
            if row.DadState == IpDadStatePreferred && !row.SkipAsSource {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("waiting for Wintun source address")??;
    sync(config, peer, index)?;
    let (tx, rx) = mpsc::channel(256);
    let reader = session.clone();
    std::thread::Builder::new()
        .name("wintun-rx".into())
        .spawn(move || {
            while let Ok(pkt) = reader.receive_blocking() {
                if tx.blocking_send(pkt.bytes().to_vec()).is_err() {
                    break;
                }
            }
        })?;
    Ok(Tun {
        session,
        index,
        packets: tokio::sync::Mutex::new(rx),
    })
}

pub(super) async fn read_packet(t: &Tun, b: &mut [u8]) -> Result<usize> {
    let pkt = t
        .packets
        .lock()
        .await
        .recv()
        .await
        .context("adapter stopped")?;
    b[..pkt.len()].copy_from_slice(&pkt);
    Ok(pkt.len())
}
pub(super) async fn write_packet(t: &Tun, b: &[u8]) -> Result<()> {
    let mut p = t.session.allocate_send_packet(b.len().try_into()?)?;
    p.bytes_mut().copy_from_slice(b);
    t.session.send_packet(p);
    Ok(())
}
pub(super) async fn watch_routes(config: &Config, peer: Ipv4Addr, tun: &Tun) -> Result<()> {
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        sync(config, peer, tun.index)?;
    }
}
