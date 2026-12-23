use std::net::IpAddr;
use std::path::Path;

use crate::network_settings::NetworkSettings;

/// Lean `NodeReach.offered`.
pub fn offered(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [a, b, ..] = address.octets();
            a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(address) => address.segments()[0] & 0xfe00 == 0xfc00,
    }
}

/// One of this computer's addresses other devices may reach the node at.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct OfferedAddress {
    pub address: IpAddr,
    /// The interface the address belongs to, as the operating system names it.
    pub interface: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ReachError {
    #[error("listing this computer's network addresses")]
    Interfaces(#[source] std::io::Error),
    #[error("{address} is not a private network address of this computer")]
    NotOffered { address: IpAddr },
    #[error("reading or recording the home's network settings")]
    Settings(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// This computer's offered addresses, in the order the operating system lists
/// its interfaces. Blocks.
pub fn offered_addresses() -> Result<Vec<OfferedAddress>, ReachError> {
    let mut offered_addresses: Vec<OfferedAddress> = if_addrs::get_if_addrs()
        .map_err(ReachError::Interfaces)?
        .into_iter()
        .filter(|interface| offered(interface.ip()))
        .map(|interface| OfferedAddress {
            address: interface.ip(),
            interface: interface.name,
        })
        .collect();
    offered_addresses.dedup_by(|next, kept| next.address == kept.address);
    Ok(offered_addresses)
}

/// Refuses `address` unless it is offered and this computer has it now.
pub fn ensure_offered_here(address: IpAddr) -> Result<(), ReachError> {
    if offered(address)
        && offered_addresses()?
            .iter()
            .any(|offered| offered.address == address)
    {
        Ok(())
    } else {
        Err(ReachError::NotOffered { address })
    }
}

/// The address the home listens on for other devices, `None` when it listens
/// only on this computer.
pub fn listen_address(home: &Path) -> Result<Option<IpAddr>, ReachError> {
    let settings =
        NetworkSettings::read(home).map_err(|error| ReachError::Settings(error.into()))?;
    Ok(settings.http_addr.filter(|address| offered(*address)))
}

/// Records where the home listens (Lean `NodeReach.listenAddress`): `Some`
/// offered address of this computer for other devices on its network, `None`
/// for this computer only. Returns whether the settings changed; the node
/// listens there from its next start.
pub fn set_listen_address(home: &Path, address: Option<IpAddr>) -> Result<bool, ReachError> {
    if let Some(address) = address {
        ensure_offered_here(address)?;
    }
    let settings =
        NetworkSettings::read(home).map_err(|error| ReachError::Settings(error.into()))?;
    NetworkSettings {
        http_addr: address,
        ..settings
    }
    .persist(home)
    .map_err(|error| ReachError::Settings(error.into()))
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;
    use gents_lean_vocab::families::{node_reach_offered_v4, node_reach_offered_v6};

    #[test]
    fn offered_v4_matches_lean() {
        node_reach_offered_v4::replay(|i| {
            let octets: [u8; 4] = i
                .octets
                .iter()
                .map(|octet| u8::try_from(*octet).expect("an octet"))
                .collect::<Vec<_>>()
                .try_into()
                .expect("four octets");
            offered(Ipv4Addr::from(octets).into())
        });
    }

    #[test]
    fn offered_v6_matches_lean() {
        node_reach_offered_v6::replay(|i| {
            let segments: [u16; 8] = i
                .segments
                .iter()
                .map(|segment| u16::try_from(*segment).expect("a segment"))
                .collect::<Vec<_>>()
                .try_into()
                .expect("eight segments");
            offered(Ipv6Addr::from(segments).into())
        });
    }

    #[test]
    fn this_computer_only_clears_the_address_and_keeps_other_settings() {
        let home = tempfile::tempdir().unwrap();
        NetworkSettings {
            http_addr: Some("192.168.99.26".parse().unwrap()),
            http_port: Some(9393),
            ..NetworkSettings::default()
        }
        .persist(home.path())
        .unwrap();

        assert!(set_listen_address(home.path(), None).unwrap());

        let settings = NetworkSettings::read(home.path()).unwrap();
        assert_eq!(settings.http_addr, None);
        assert_eq!(settings.http_port, Some(9393));
        assert_eq!(listen_address(home.path()).unwrap(), None);
    }

    #[test]
    fn an_address_this_computer_does_not_have_is_refused_and_nothing_is_written() {
        let home = tempfile::tempdir().unwrap();
        let address: IpAddr = "10.255.255.254".parse().unwrap();
        if offered_addresses()
            .unwrap()
            .iter()
            .any(|offered| offered.address == address)
        {
            return;
        }

        let error = set_listen_address(home.path(), Some(address)).unwrap_err();

        assert!(matches!(error, ReachError::NotOffered { .. }), "{error}");
        assert_eq!(
            NetworkSettings::read(home.path()).unwrap(),
            NetworkSettings::default()
        );
    }

    #[test]
    fn a_public_or_loopback_address_is_refused() {
        let home = tempfile::tempdir().unwrap();
        for address in ["8.8.8.8", "127.0.0.1"] {
            let error =
                set_listen_address(home.path(), Some(address.parse().unwrap())).unwrap_err();
            assert!(matches!(error, ReachError::NotOffered { .. }), "{error}");
        }
    }

    #[test]
    fn every_listed_address_is_offered() {
        for listed in offered_addresses().unwrap() {
            assert!(offered(listed.address), "{listed:?}");
        }
    }
}
