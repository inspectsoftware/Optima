//! WindowsEndpointDiscovery: remote endpoints of the game processes, read from the IPv4 TCP table.

use std::net::IpAddr;

use optima_core::abstractions::RemoteEndpointSource;
use optima_core::error::Result;
use optima_core::network::is_public_unicast;

use crate::native::ip_helper;

#[derive(Default)]
pub struct WindowsEndpointDiscovery;

impl WindowsEndpointDiscovery {
    pub fn new() -> Self {
        Self
    }
}

impl RemoteEndpointSource for WindowsEndpointDiscovery {
    fn remote_endpoints(&self, process_ids: &[i32]) -> Result<Vec<IpAddr>> {
        let mut found: Vec<IpAddr> = Vec::new();
        for c in ip_helper::tcp_connections() {
            let address = IpAddr::V4(c.remote_address);
            if c.established && process_ids.contains(&c.owning_pid) && is_public_unicast(address) && !found.contains(&address) {
                found.push(address);
            }
        }
        Ok(found)
    }
}
