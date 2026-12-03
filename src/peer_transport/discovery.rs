//! DNS-SD for NOODLES2 main listeners.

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

/// Shared DNS-SD service type for NOODLES2 main listeners.
pub const N2_DNS_SD_SERVICE: &str = "_noodles2._tcp.local.";

pub(super) const WS_MAIN_PATH: &str = "/main";

#[derive(Clone, Copy)]
pub(super) enum DiscoveryScope {
    Tcp,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DiscoveryTransport {
    Tcp,
    WebSocket,
}

#[derive(Clone, Copy)]
pub(super) struct DiscoveryEndpoint {
    pub address: SocketAddr,
    pub transport: DiscoveryTransport,
}

#[derive(Clone, Debug, Default)]
pub struct N2DiscoverySettings {
    /// Public base name, up to 63 UTF-8 bytes. Defaults to the peer name.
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

/// Block while browsing for LAN peers that advertise a raw TCP main listener.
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
                if let Some(peer) = resolved_tcp_peer(&service) {
                    peers.insert(peer.service_name.clone(), peer);
                } else {
                    peers.remove(&service.fullname);
                }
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
    Ok(peers.into_values().collect())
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

fn resolved_tcp_peer(service: &ResolvedService) -> Option<N2DiscoveredPeer> {
    if service.get_property_val_str("transport") != Some("tcp") {
        return None;
    }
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
    if addresses.is_empty() {
        return None;
    }
    Some(N2DiscoveredPeer {
        display_name: service
            .get_property_val_str("name")
            .map_or_else(|| instance_name_unescaped(&service.fullname), str::to_owned),
        description: service
            .get_property_val_str("description")
            .map(str::to_owned),
        protocol_version: service
            .get_property_val_str("version")
            .and_then(|value| value.parse().ok()),
        service_name: service.fullname.clone(),
        addresses,
    })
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

pub(super) struct Advertisement {
    daemon: DiscoveryDaemon,
    events: Receiver<DaemonEvent>,
    service_names: Vec<String>,
}

impl Advertisement {
    pub(super) fn register(
        endpoints: &[DiscoveryEndpoint],
        settings: &N2DiscoverySettings,
        peer_name: &str,
    ) -> io::Result<Self> {
        let mut counts = [0, 0];
        let services = endpoints
            .iter()
            .map(|&endpoint| {
                let index = usize::from(endpoint.transport == DiscoveryTransport::WebSocket);
                counts[index] += 1;
                service_info(endpoint, counts[index], settings, peer_name)
            })
            .collect::<io::Result<Vec<_>>>()?;
        let daemon = DiscoveryDaemon::new().map_err(io::Error::other)?;
        let events = daemon.0.monitor().map_err(io::Error::other)?;
        daemon
            .0
            .disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6])
            .map_err(io::Error::other)?;
        let mut advertisement = Self {
            daemon,
            events,
            service_names: Vec::new(),
        };
        for service in services {
            let name = service.get_fullname().to_owned();
            advertisement
                .daemon
                .0
                .register(service)
                .map_err(io::Error::other)?;
            advertisement.service_names.push(name);
        }
        Ok(advertisement)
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

impl Drop for Advertisement {
    fn drop(&mut self) {
        for name in &self.service_names {
            if let Ok(status) = self.daemon.0.unregister(name) {
                // Let the daemon send the goodbye before shutting down its sockets.
                let _ = status.recv_timeout(Duration::from_millis(250));
            }
        }
    }
}

fn service_info(
    endpoint: DiscoveryEndpoint,
    ordinal: usize,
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
    let (transport, label) = match endpoint.transport {
        DiscoveryTransport::Tcp => ("tcp", "TCP"),
        DiscoveryTransport::WebSocket => ("ws", "WS"),
    };
    let suffix = if ordinal == 1 {
        format!(" ({label})")
    } else {
        format!(" ({label} {ordinal})")
    };
    let instance = format!(
        "{}{suffix}",
        &name[..name.floor_char_boundary(63 - suffix.len())]
    );
    let mut properties = vec![
        ("transport", transport.to_owned()),
        ("name", name.to_owned()),
        ("version", PROTOCOL_VERSION.to_string()),
    ];
    if endpoint.transport == DiscoveryTransport::WebSocket {
        properties.push(("path", WS_MAIN_PATH.to_owned()));
    }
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
    let ip = endpoint.address.ip();
    let (addresses, interface) = match ip {
        IpAddr::V4(ip) if ip.is_unspecified() => (vec![], IfKind::IPv4),
        IpAddr::V6(ip) if ip.is_unspecified() => (vec![], IfKind::IPv6),
        _ => (vec![ip], IfKind::Addr(ip)),
    };
    let auto = addresses.is_empty();
    let mut service = ServiceInfo::new(
        N2_DNS_SD_SERVICE,
        &instance,
        &hostname,
        addresses.as_slice(),
        endpoint.address.port(),
        properties.as_slice(),
    )
    .map_err(io::Error::other)?;
    if auto {
        service = service.enable_addr_auto();
    }
    service.set_interfaces(vec![interface]);
    Ok(service)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_listener_records_identify_transport_and_path() {
        let settings = N2DiscoverySettings::default();
        let tcp = DiscoveryEndpoint {
            address: "192.0.2.10:51023".parse().unwrap(),
            transport: DiscoveryTransport::Tcp,
        };
        let ws = DiscoveryEndpoint {
            address: "192.0.2.10:53045".parse().unwrap(),
            transport: DiscoveryTransport::WebSocket,
        };
        let name = "é".repeat(31);
        let tcp_info = service_info(tcp, 1, &settings, &name).unwrap();
        let ws_info = service_info(ws, 1, &settings, &name).unwrap();
        let second_ws = service_info(ws, 2, &settings, &name).unwrap();

        assert_eq!(tcp_info.get_port(), 51023);
        assert_eq!(tcp_info.get_property_val_str("transport"), Some("tcp"));
        assert_eq!(tcp_info.get_property_val_str("path"), None);
        assert_eq!(tcp_info.get_property_val_str("name"), Some(name.as_str()));
        assert_eq!(ws_info.get_port(), 53045);
        assert_eq!(ws_info.get_property_val_str("transport"), Some("ws"));
        assert_eq!(ws_info.get_property_val_str("path"), Some("/main"));
        for (info, suffix) in [
            (&tcp_info, " (TCP)"),
            (&ws_info, " (WS)"),
            (&second_ws, " (WS 2)"),
        ] {
            let instance = instance_name_unescaped(info.get_fullname());
            assert!(instance.len() <= 63);
            assert!(instance.ends_with(suffix));
        }

        let resolved = resolved_tcp_peer(&tcp_info.as_resolved_service()).unwrap();
        assert_eq!(resolved.display_name, name);
        assert_eq!(resolved.addresses, vec![tcp.address]);
        assert!(resolved_tcp_peer(&ws_info.as_resolved_service()).is_none());

        let missing_transport = ServiceInfo::new(
            N2_DNS_SD_SERVICE,
            "Legacy",
            "legacy.local.",
            "192.0.2.10",
            51023,
            &[("version", "0")][..],
        )
        .unwrap();
        assert!(resolved_tcp_peer(&missing_transport.as_resolved_service()).is_none());
    }
}
