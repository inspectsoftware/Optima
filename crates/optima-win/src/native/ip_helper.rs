//! IpHelperNative: read-only view of the IPv4 TCP connection table with owning pids.

use std::net::Ipv4Addr;

use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL};

const AF_INET: u32 = 2;
const MIB_TCP_STATE_ESTABLISHED: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpConnection {
    pub owning_pid: i32,
    pub remote_address: Ipv4Addr,
    pub established: bool,
}

pub fn tcp_connections() -> Vec<TcpConnection> {
    let mut size = 0u32;
    let _ = unsafe { GetExtendedTcpTable(None, &mut size, false, AF_INET, TCP_TABLE_OWNER_PID_ALL, 0) };
    if size == 0 {
        return Vec::new();
    }
    // u32 words: the table is a count followed by rows of u32 fields.
    let mut buffer = vec![0u32; (size as usize).div_ceil(4)];
    if unsafe { GetExtendedTcpTable(Some(buffer.as_mut_ptr().cast()), &mut size, false, AF_INET, TCP_TABLE_OWNER_PID_ALL, 0) } != 0 {
        return Vec::new();
    }
    let rows = buffer[0] as usize;
    let row_words = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    buffer[1..]
        .chunks_exact(row_words)
        .take(rows)
        .map(|row| TcpConnection {
            owning_pid: row[5] as i32,
            // The address is in network order in memory, which is what new IPAddress(long) reads.
            remote_address: Ipv4Addr::from(row[3].to_le_bytes()),
            established: row[0] == MIB_TCP_STATE_ESTABLISHED,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tcp_table_can_be_read() {
        // Read-only. Any PC with a network stack lists at least one listening socket.
        let connections = tcp_connections();
        assert!(!connections.is_empty());
        assert!(connections.iter().all(|c| c.owning_pid >= 0));
    }
}
