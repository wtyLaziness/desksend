use localsend::discovery::{HttpChannel, StatefulDevice};
use localsend::model::discovery::ProtocolType;
use localsend::multicast::DEFAULT_PORT;
use std::net::{IpAddr, SocketAddrV4};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ScopedIp {
    pub(super) ip: IpAddr,
    pub(super) scope: Option<u32>,
}

impl ScopedIp {
    pub(super) fn parse(host: &str) -> anyhow::Result<Option<Self>> {
        let (bare, zone) = host.split_once('%').map_or((host, None), |(ip, zone)| (ip, Some(zone)));
        let Ok(ip) = bare.parse::<IpAddr>() else { return Ok(None) };
        let scope = match zone {
            None => None,
            Some(zone) => {
                anyhow::ensure!(ip.is_ipv6() && !zone.is_empty(), "Invalid IPv6 interface in {host}");
                let index = if zone.bytes().all(|b| b.is_ascii_digit()) {
                    zone.parse::<u32>()?
                } else {
                    localsend::util::interface::ipv6_interface_index(zone)?
                        .ok_or_else(|| anyhow::anyhow!("Unknown IPv6 interface: {zone}"))?
                };
                anyhow::ensure!(index != 0, "Invalid IPv6 interface index 0");
                Some(index)
            }
        };
        Ok(Some(Self { ip, scope }))
    }

    pub(super) fn matches(self, peer: Self) -> bool {
        self.ip.to_canonical() == peer.ip.to_canonical()
            && self.scope.is_none_or(|scope| peer.scope == Some(scope))
    }
}

impl std::fmt::Display for ScopedIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.ip)?;
        if let Some(scope) = self.scope {
            write!(f, "%{scope}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum TargetSelector {
    Alias(String),
    Address(ScopedIp, Option<u16>),
}

impl TargetSelector {
    pub(super) fn parse(value: &str) -> anyhow::Result<Self> {
        let value = value.trim();
        anyhow::ensure!(!value.is_empty(), "Destination cannot be empty");
        if let Some(host) = ScopedIp::parse(value)? {
            return Ok(Self::Address(host, None));
        }
        if let Ok(addr) = value.parse::<SocketAddrV4>() {
            return Ok(Self::Address(ScopedIp { ip: IpAddr::V4(*addr.ip()), scope: None }, Some(addr.port())));
        }
        if let Some((host, port)) = value.strip_prefix('[').and_then(|v| v.split_once("]:"))
            && let Some(host) = ScopedIp::parse(host)?
            && host.ip.is_ipv6()
        {
            return Ok(Self::Address(host, Some(port.parse()?)));
        }
        Ok(Self::Alias(value.to_string()))
    }

    pub(super) fn direct_channel(&self) -> Option<HttpChannel> {
        match self {
            Self::Address(host, port) => Some(HttpChannel {
                host: host.to_string(),
                port: port.unwrap_or(DEFAULT_PORT),
                protocol: ProtocolType::Https,
            }),
            Self::Alias(_) => None,
        }
    }

    pub(super) fn matching_channel(&self, device: &StatefulDevice) -> Option<HttpChannel> {
        let Self::Address(host, port) = self else { return None };
        device.get_ranked_channels().into_iter().filter_map(|ch| ch.http()).find(|ch| {
            ch.protocol == ProtocolType::Https && ch.port == port.unwrap_or(DEFAULT_PORT)
                && ScopedIp::parse(&ch.host).ok().flatten().is_some_and(|peer| host.matches(peer))
        }).cloned()
    }

    pub(super) fn resolve(&self, devices: &[StatefulDevice]) -> Result<String, String> {
        let matching: Vec<&StatefulDevice> = devices
            .iter()
            .filter(|device| self.matches(device))
            .collect();
        match matching.as_slice() {
            [] => Err(format!("Destination {self} was not discovered")),
            [device] => Ok(device.device.fingerprint.clone()),
            devices => Err(format!(
                "Destination {self} is ambiguous ({} devices matched); use an IP address",
                devices.len()
            )),
        }
    }

    fn matches(&self, device: &StatefulDevice) -> bool {
        match self {
            Self::Alias(alias) => device.device.alias == *alias,
            Self::Address(..) => self.matching_channel(device).is_some(),
        }
    }
}

impl std::fmt::Display for TargetSelector {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Alias(alias) => write!(formatter, "alias {alias:?}"),
            Self::Address(host, None) => write!(formatter, "IP address {host}"),
            Self::Address(host, Some(port)) if host.ip.is_ipv6() => write!(formatter, "address [{host}]:{port}"),
            Self::Address(host, Some(port)) => write!(formatter, "address {host}:{port}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ScopedIp, TargetSelector};
    use localsend::discovery::{
        ChannelStatus, DeviceChannel, DiscoveredDevice, HttpChannel, StatefulDevice,
    };
    use localsend::model::discovery::ProtocolType;
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr};

    fn device(alias: &str, fingerprint: &str, host: &str) -> StatefulDevice {
        let channel = DeviceChannel::Http(HttpChannel {
            host: host.to_string(),
            port: 53317,
            protocol: ProtocolType::Https,
        });
        StatefulDevice {
            device: DiscoveredDevice {
                alias: alias.to_string(),
                version: "2.2".to_string(),
                device_model: None,
                device_type: None,
                fingerprint: fingerprint.to_string(),
                channel: channel.clone(),
                download: false,
            },
            channels: HashMap::from([(channel, ChannelStatus::Available)]),
            logs: Vec::new(),
        }
    }

    #[test]
    fn parses_aliases_and_ip_addresses() {
        assert_eq!(
            TargetSelector::parse("Cute Tomato").unwrap(),
            TargetSelector::Alias("Cute Tomato".to_string())
        );
        assert_eq!(
            TargetSelector::parse("192.168.27.26").unwrap(),
            TargetSelector::Address(ScopedIp { ip: IpAddr::V4(Ipv4Addr::new(192, 168, 27, 26)), scope: None }, None)
        );
    }

    #[test]
    fn rejects_an_empty_destination() {
        assert!(TargetSelector::parse("  ").is_err());
    }

    #[test]
    fn scoped_target_dials_only_the_selected_interface() {
        let devices = [device("first", "a", "fe80::1%2"), device("second", "b", "fe80::1%3")];
        for text in ["fe80::1%3", "[fe80::1%3]:53317"] {
            let target = TargetSelector::parse(text).unwrap();
            assert_eq!(target.direct_channel().unwrap().host, "fe80::1%3");
            assert_eq!(target.resolve(&devices).unwrap(), "b");
            assert_eq!(target.matching_channel(&devices[1]).unwrap().host, "fe80::1%3");
        }
        assert!(TargetSelector::parse("[fe80::1%3]:53318").unwrap().resolve(&devices).is_err());
        assert!(TargetSelector::parse("fe80::1").unwrap().resolve(&devices).is_err());
        assert_eq!(TargetSelector::parse("fe80::1").unwrap().matching_channel(&devices[0]).unwrap().host, "fe80::1%2");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn named_scope_uses_the_kernel_interface_index() {
        let Ok(interfaces) = std::fs::read_dir("/sys/class/net") else { return };
        for interface in interfaces.flatten() {
            let Ok(index) = std::fs::read_to_string(interface.path().join("ifindex")) else { continue };
            let name = interface.file_name();
            let target = TargetSelector::parse(&format!("[fe80::1%{}]:53318", name.to_string_lossy())).unwrap();
            assert_eq!(target.direct_channel().unwrap().host, format!("fe80::1%{}", index.trim()));
        }
    }

    #[test]
    fn creates_a_direct_https_channel_for_an_ip() {
        let selector = TargetSelector::parse("192.168.27.26").unwrap();

        assert_eq!(
            selector.direct_channel(),
            Some(HttpChannel {
                host: "192.168.27.26".to_string(),
                port: 53317,
                protocol: ProtocolType::Https,
            })
        );
    }

    #[test]
    fn resolves_an_exact_alias() {
        let devices = vec![
            device("Cute Tomato", "windows", "192.168.27.26"),
            device("Wise Cherry", "linux", "192.168.27.33"),
        ];

        assert_eq!(
            TargetSelector::parse("Cute Tomato")
                .unwrap()
                .resolve(&devices),
            Ok("windows".to_string())
        );
    }

    #[test]
    fn resolves_an_ip_address() {
        let devices = vec![device("Cute Tomato", "windows", "192.168.27.26")];

        assert_eq!(
            TargetSelector::parse("192.168.27.26")
                .unwrap()
                .resolve(&devices),
            Ok("windows".to_string())
        );
    }

    #[test]
    fn rejects_an_ambiguous_alias() {
        let devices = vec![
            device("Cute Tomato", "first", "192.168.27.26"),
            device("Cute Tomato", "second", "192.168.27.27"),
        ];

        assert!(
            TargetSelector::parse("Cute Tomato")
                .unwrap()
                .resolve(&devices)
                .unwrap_err()
                .contains("ambiguous")
        );
    }

    #[test]
    fn rejects_a_destination_that_was_not_discovered() {
        let devices = vec![device("Wise Cherry", "linux", "192.168.27.33")];

        assert!(
            TargetSelector::parse("Cute Tomato")
                .unwrap()
                .resolve(&devices)
                .unwrap_err()
                .contains("was not discovered")
        );
    }
}
