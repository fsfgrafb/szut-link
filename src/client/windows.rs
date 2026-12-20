//! Windows IPv4 adapter.
use super::*;
use std::{io, sync::Arc};
use windows_sys::Win32::{
    Foundation::ERROR_BUFFER_OVERFLOW,
    NetworkManagement::{IpHelper::*, Ndis::IF_MAX_STRING_SIZE},
    Networking::WinSock::*,
};

#[cfg(feature = "portable")]
mod embedded;

pub(super) struct Tun {
    session: Arc<wintun::Session>,
    index: u32,
    initial_routes: usize,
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

pub(super) fn via_tun(ip: Ipv4Addr) -> Result<bool> {
    let mut index = 0;
    let mut luid = Default::default();
    let mut alias = [0u16; IF_MAX_STRING_SIZE as usize + 1];
    // SAFETY: address is in network byte order; all outputs point to live
    // locals and the alias buffer length is given in UTF-16 code units.
    unsafe {
        check(GetBestInterface(
            u32::from_ne_bytes(ip.octets()),
            &mut index,
        ))?;
        check(ConvertInterfaceIndexToLuid(index, &mut luid))?;
        check(ConvertInterfaceLuidToAlias(
            &luid,
            alias.as_mut_ptr(),
            alias.len(),
        ))?;
    }
    let len = alias.iter().position(|&c| c == 0).unwrap_or(alias.len());
    Ok(String::from_utf16_lossy(&alias[..len]).eq_ignore_ascii_case("szut0"))
}

fn ipv4_interface(index: u32) -> Result<MIB_IPINTERFACE_ROW> {
    let mut interface = MIB_IPINTERFACE_ROW {
        Family: AF_INET,
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: the row specifies the address family and interface index.
    check(unsafe { GetIpInterfaceEntry(&mut interface) })?;
    Ok(interface)
}

fn connected(index: u32) -> bool {
    // A static on-link route may still be Alive after unplugging Ethernet.
    // Preserve existing routes if the OS cannot confirm a disconnection.
    ipv4_interface(index).map_or(true, |interface| interface.Connected)
}

fn set_tun_mtu(index: u32) -> Result<()> {
    // wintun's set_mtu spawns netsh with its own visible console.
    let mut interface = ipv4_interface(index)?;
    if interface.NlMtu != udp_frag::MTU as u32 {
        interface.NlMtu = udp_frag::MTU as u32;
        // Windows requires zero here when writing IPv4 interface settings.
        interface.SitePrefixLength = 0;
        // SAFETY: use the row read from the live adapter, retaining its LUID.
        check(unsafe { SetIpInterfaceEntry(&mut interface) })?;
    }
    Ok(())
}

fn sync(config: &Config, peer: IpAddr, index: u32) -> Result<usize> {
    let mut table = Vec::new();
    let mut ours = HashMap::new();
    // Cache only for this snapshot. A reconnect must restore LAN priority.
    let mut links = HashMap::new();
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
            } else if !ip.is_multicast()
                && !ip.is_broadcast()
                && *links
                    .entry(row.InterfaceIndex)
                    .or_insert_with(|| connected(row.InterfaceIndex))
            {
                table.push(net);
            }
        }
        FreeMibTable(ptr.cast());
    }
    let wanted = route_plan(config, peer, table);
    // Install replacement prefixes before removing their previous coverage.
    for n in &wanted {
        if ours.contains_key(n) {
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
    for (n, row) in &ours {
        if wanted.binary_search(n).is_err() {
            // SAFETY: row is a copy from this adapter's route table.
            check(unsafe { DeleteIpForwardEntry2(row) })?;
        }
    }
    Ok(wanted.len())
}

pub(super) async fn create_tun(
    config: &Config,
    peer: IpAddr,
) -> Result<(Tun, mpsc::Receiver<Vec<u8>>)> {
    #[cfg(feature = "portable")]
    let library = embedded::load().context("load embedded wintun.dll")?;
    #[cfg(not(feature = "portable"))]
    let library = {
        let dll = std::env::current_exe()?.with_file_name("wintun.dll");
        // SAFETY: use only the administrator-installed Wintun DLL, never search the PATH.
        unsafe { wintun::load_from_path(dll) }
            .context("install official amd64 wintun.dll beside szut-link.exe")?
    };
    let adapter = wintun::Adapter::create(&library, "szut0", "szut-link", None)
        .context("create Wintun adapter (administrator required)")?;
    let index = adapter.get_adapter_index()?;
    let session = Arc::new(adapter.start_session(0x400000)?);
    set_tun_mtu(index).context("configure Wintun IPv4 MTU")?;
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
    let initial_routes = sync(config, peer, index)?;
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
    Ok((
        Tun {
            session,
            index,
            initial_routes,
        },
        rx,
    ))
}

// A full Wintun ring is transient. Let the runtime run other work once,
// then drop only this packet if the OS still hasn't drained the ring.
async fn allocate<T>(
    drops: &Drops,
    mut reserve: impl FnMut() -> wintun::Result<T>,
) -> Result<Option<T>> {
    for attempt in 0..2 {
        match reserve() {
            Ok(packet) => return Ok(Some(packet)),
            Err(wintun::Error::Io(e)) if e.raw_os_error() == Some(ERROR_BUFFER_OVERFLOW as i32) => {
                if attempt == 0 {
                    tokio::task::yield_now().await;
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    drops.wintun();
    Ok(None)
}

pub(super) async fn write_packet(t: &Tun, b: &[u8], drops: &Drops) -> Result<usize> {
    let size = b.len().try_into()?;
    let Some(mut p) = allocate(drops, || t.session.allocate_send_packet(size)).await? else {
        return Ok(0);
    };
    p.bytes_mut().copy_from_slice(b);
    t.session.send_packet(p);
    Ok(b.len())
}

pub(super) async fn watch_routes(config: &Config, peer: IpAddr, tun: &Tun) -> Result<()> {
    let mut previous = None;
    report_routes(&mut previous, tun.initial_routes);
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        report_routes(&mut previous, sync(config, peer, tun.index)?);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn full_ring_can_recover_or_drop_one_packet_only() -> Result<()> {
        let full = || io::Error::from_raw_os_error(ERROR_BUFFER_OVERFLOW as i32).into();
        let drops = Drops::default();
        let mut tries = 0;
        let result = allocate(&drops, || {
            tries += 1;
            if tries == 1 { Err(full()) } else { Ok(42) }
        })
        .await?;
        assert_eq!(result, Some(42));
        assert_eq!(drops.wintun_count(), 0);
        let mut tries = 0;
        assert!(
            allocate::<()>(&drops, || {
                tries += 1;
                Err(full())
            })
            .await?
            .is_none()
        );
        assert_eq!(tries, 2);
        assert!(
            allocate::<()>(&drops, || Err(wintun::Error::ShuttingDown))
                .await
                .is_err()
        );
        assert_eq!(drops.wintun_count(), 1);
        Ok(())
    }
}
