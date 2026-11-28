//! DNS-SD for NOODLES2 raw TCP sessions.

use std::{
    collections::BTreeMap,
    io,
    net::{IpAddr, SocketAddr, SocketAddrV6},
    time::{Duration, Instant},
};

use mdns_sd::{
    DaemonEvent, IfKind, Receiver, RecvTimeoutError, ResolvedService, ScopedIp, ServiceDaemon,
    ServiceEvent, ServiceInfo, instance_name_unescaped,
};

use crate::generated::PROTOCOL_VERSION;

/// DNS-SD service type for the NOODLES2 main TCP listener.
pub const N2_DNS_SD_SERVICE: &str = "_noodles2._tcp.local.";

#[derive(Clone, Debug, Default)]
pub struct N2DiscoverySettings {
    /// Public DNS-SD instance name, up to 63 UTF-8 bytes. Defaults to the peer name.
    pub display_name: Option<String>,
    /// Optional public description, up to 160 UTF-8 bytes.
    pub description: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct N2DiscoveredPeer {
    pub display_name: String,
    /// The full DNS-SD instance name, including the service type and domain.
    pub service_name: String,
    pub description: Option<String>,
    pub protocol_version: Option<u16>,
    pub addresses: Vec<SocketAddr>,
}

/// Block while browsing for LAN peers, then return the resolved instances.
pub fn discover_tcp_peers(timeout: Duration) -> io::Result<Vec<N2DiscoveredPeer>> {
    let daemon = DiscoveryDaemon::new().map_err(io::Error::other)?;
    let events = daemon
        .0
        .browse(N2_DNS_SD_SERVICE)
        .map_err(io::Error::other)?;
    let mut peers = BTreeMap::new();
    let start = Instant::now();
    while let Some(remaining) = timeout.checked_sub(start.elapsed()) {
        match events.recv_timeout(remaining) {
            Ok(ServiceEvent::ServiceResolved(service)) => {
                let peer = resolved_peer(*service);
                peers.insert(peer.service_name.clone(), peer);
            }
            Ok(ServiceEvent::ServiceRemoved(_, name)) => {
                peers.remove(&name);
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("mDNS browser stopped"));
            }
        }
    }
    Ok(peers
        .into_values()
        .filter(|peer| !peer.addresses.is_empty())
        .collect())
}

/// Find a unique peer by display name or full DNS-SD instance name.
pub fn resolve_tcp_peer(name: &str, timeout: Duration) -> io::Result<SocketAddr> {
    let peers = discover_tcp_peers(timeout)?;
    let peer = match peers
        .iter()
        .find(|peer| peer.service_name.eq_ignore_ascii_case(name))
    {
        Some(peer) => peer,
        None => {
            let mut matches = peers.iter().filter(|peer| peer.display_name == name);
            match (matches.next(), matches.next()) {
                (Some(peer), None) => peer,
                (None, _) => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("NOODLES2 peer {name:?} was not discovered"),
                    ));
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "More than one NOODLES2 peer matches {name:?}; select by full service name"
                        ),
                    ));
                }
            }
        }
    };
    if peer
        .protocol_version
        .is_some_and(|version| version != PROTOCOL_VERSION)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("NOODLES2 peer {name:?} advertises an incompatible protocol version"),
        ));
    }
    Ok(peer.addresses[0])
}

fn resolved_peer(service: ResolvedService) -> N2DiscoveredPeer {
    let mut addresses = Vec::new();
    for address in &service.addresses {
        let ip = address.to_ip_addr();
        if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || service.port == 0 {
            continue;
        }
        addresses.push(match address {
            ScopedIp::V6(address) if address.addr().is_unicast_link_local() => {
                let scope = address.scope_id().index;
                if scope == 0 {
                    continue;
                }
                SocketAddrV6::new(*address.addr(), service.port, 0, scope).into()
            }
            _ => SocketAddr::new(ip, service.port),
        });
    }
    addresses.sort_unstable();
    addresses.dedup();
    N2DiscoveredPeer {
        display_name: instance_name_unescaped(&service.fullname),
        description: service
            .get_property_val_str("description")
            .map(str::to_owned),
        protocol_version: service
            .get_property_val_str("version")
            .and_then(|value| value.parse().ok()),
        service_name: service.fullname,
        addresses,
    }
}

struct DiscoveryDaemon(ServiceDaemon);

impl DiscoveryDaemon {
    fn new() -> mdns_sd::Result<Self> {
        ServiceDaemon::new().map(Self)
    }
}

impl Drop for DiscoveryDaemon {
    fn drop(&mut self) {
        if let Ok(status) = self.0.shutdown() {
            let _ = status.recv_timeout(Duration::from_millis(250));
        }
    }
}

pub(super) struct TcpAdvertisement {
    daemon: DiscoveryDaemon,
    events: Receiver<DaemonEvent>,
    service_name: String,
}

impl TcpAdvertisement {
    pub(super) fn register(
        address: SocketAddr,
        settings: &N2DiscoverySettings,
        peer_name: &str,
    ) -> io::Result<Self> {
        let service = service_info(address, settings, peer_name)?;
        let service_name = service.get_fullname().to_owned();
        let daemon = DiscoveryDaemon::new().map_err(io::Error::other)?;
        let events = daemon.0.monitor().map_err(io::Error::other)?;
        daemon
            .0
            .disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6])
            .map_err(io::Error::other)?;
        daemon.0.register(service).map_err(io::Error::other)?;
        Ok(Self {
            daemon,
            events,
            service_name,
        })
    }

    pub(super) fn log_events(&self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                DaemonEvent::Error(error) => bevy::log::warn!("NOODLES2 mDNS: {error}"),
                DaemonEvent::Announce(name, _) => {
                    bevy::log::debug!("NOODLES2 mDNS announced {name:?}")
                }
                _ => {}
            }
        }
    }
}

impl Drop for TcpAdvertisement {
    fn drop(&mut self) {
        if let Ok(status) = self.daemon.0.unregister(&self.service_name) {
            // Let the daemon send the goodbye before shutting down its sockets.
            let _ = status.recv_timeout(Duration::from_millis(250));
        }
    }
}

fn service_info(
    address: SocketAddr,
    settings: &N2DiscoverySettings,
    peer_name: &str,
) -> io::Result<ServiceInfo> {
    let name = settings.display_name.as_deref().unwrap_or(peer_name);
    if name.trim().is_empty() || name.len() > 63 || name.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mDNS display name must contain 1–63 UTF-8 bytes and no control characters",
        ));
    }
    let mut properties = vec![("version", PROTOCOL_VERSION.to_string())];
    if let Some(description) = &settings.description {
        if description.len() > 160 || description.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mDNS description must contain at most 160 UTF-8 bytes and no control characters",
            ));
        }
        properties.push(("description", description.clone()));
    }

    let hostname = format!("noodles2-{}.local.", uuid::Uuid::new_v4().simple());
    let ip = address.ip();
    let (addresses, interface) = match ip {
        IpAddr::V4(ip) if ip.is_unspecified() => (vec![], IfKind::IPv4),
        IpAddr::V6(ip) if ip.is_unspecified() => (vec![], IfKind::IPv6),
        _ => (vec![ip], IfKind::Addr(ip)),
    };
    let auto = addresses.is_empty();
    let mut service = ServiceInfo::new(
        N2_DNS_SD_SERVICE,
        name,
        &hostname,
        addresses.as_slice(),
        address.port(),
        properties.as_slice(),
    )
    .map_err(io::Error::other)?;
    if auto {
        service = service.enable_addr_auto();
    }
    service.set_interfaces(vec![interface]);
    Ok(service)
}
