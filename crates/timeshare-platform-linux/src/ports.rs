use crate::procfs;
use nix::errno::Errno;
use nix::sys::socket::{
    AddressFamily, SockFlag, SockType, SockaddrIn, SockaddrIn6, SockaddrLike, bind, setsockopt,
    socket, sockopt,
};
use std::net::{Ipv6Addr, SocketAddrV6};
use std::os::fd::AsRawFd;
use timeshare_app::ports::port_probe::{ListenerInfo, PortProbe};

const NET_TCP: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];
const TCP_LISTEN: &str = "0A";
const MAX_CMD_CHARS: usize = 200;

/// Checks loopback TCP ports through bind tests and `/proc/net/tcp{,6}`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinuxPortProbe;

impl PortProbe for LinuxPortProbe {
    /// Binds `127.0.0.1:port` and `[::1]:port` with `SO_REUSEADDR`, as servers do: on Linux
    /// that still fails on any LISTEN socket for the port (wildcard ones too) but not on
    /// `TIME_WAIT` leftovers. Both close at once. Without IPv6 only the v4 bind counts.
    fn bindable(&self, port: u16) -> bool {
        let v4 = try_bind(AddressFamily::Inet, &SockaddrIn::new(127, 0, 0, 1, port));
        let v6 = try_bind(
            AddressFamily::Inet6,
            &SockaddrIn6::from(SocketAddrV6::new(Ipv6Addr::LOCALHOST, port, 0, 0)),
        );
        v4.is_ok()
            && match v6 {
                Ok(()) => true,
                Err(e) => matches!(e, Errno::EAFNOSUPPORT | Errno::EADDRNOTAVAIL),
            }
    }

    /// A LISTEN row for `port` in `/proc/net/tcp{,6}`, with the owning process when its
    /// fds can be read.
    fn listener(&self, port: u16) -> Option<ListenerInfo> {
        let tables: Vec<String> = NET_TCP
            .iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .collect();
        listener_in(&tables, port, owner_of)
    }
}

/// The listener on `port` in `tables`; `owner` maps its socket inodes to a pid.
fn listener_in(
    tables: &[String],
    port: u16,
    owner: impl FnOnce(&[u64]) -> Option<u32>,
) -> Option<ListenerInfo> {
    let inodes: Vec<u64> = tables
        .iter()
        .flat_map(|table| listen_inodes(table, port))
        .collect();
    if inodes.is_empty() {
        return None;
    }
    let pid = owner(&inodes);
    Some(ListenerInfo {
        pid,
        cmd: pid.and_then(cmdline),
    })
}

fn try_bind(family: AddressFamily, addr: &dyn SockaddrLike) -> Result<(), Errno> {
    let fd = socket(family, SockType::Stream, SockFlag::SOCK_CLOEXEC, None)?;
    setsockopt(&fd, sockopt::ReuseAddr, &true)?;
    bind(fd.as_raw_fd(), addr)
}

/// Socket inodes of the LISTEN rows whose local port is `port`.
fn listen_inodes(table: &str, port: u16) -> Vec<u64> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let local_port = f.get(1)?.rsplit_once(':')?.1;
            let matches =
                u16::from_str_radix(local_port, 16).ok()? == port && *f.get(3)? == TCP_LISTEN;
            matches.then(|| f.get(9)?.parse().ok()).flatten()
        })
        .collect()
}

/// The first process with an fd that is one of the sockets `inodes`.
fn owner_of(inodes: &[u64]) -> Option<u32> {
    let wanted: Vec<String> = inodes.iter().map(|i| format!("socket:[{i}]")).collect();
    procfs::pids().ok()?.into_iter().find(|pid| {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            return false;
        };
        fds.flatten().any(|fd| {
            std::fs::read_link(fd.path())
                .is_ok_and(|t| wanted.iter().any(|w| t.as_os_str() == w.as_str()))
        })
    })
}

fn cmdline(pid: u32) -> Option<String> {
    let cmd = procfs::read_argv(pid)?.join(" ");
    (!cmd.is_empty()).then(|| cmd.chars().take(MAX_CMD_CHARS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const TABLE: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0000000000000000 100 0 0 10 0
   1: 0100007F:1F90 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000        0 5151 1 0000000000000000 20 4 30 10 -1
   2: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 777 1 0000000000000000 100 0 0 10 0
";

    #[test]
    fn only_listen_rows_on_the_port_count() {
        assert_eq!(listen_inodes(TABLE, 8080), vec![4242]);
        assert_eq!(listen_inodes(TABLE, 22), vec![777]);
        assert_eq!(listen_inodes(TABLE, 9999), Vec::<u64>::new());
        assert_eq!(
            listen_inodes("garbage\n not a row\n", 8080),
            Vec::<u64>::new()
        );
    }

    #[test]
    fn unreadable_owner_gives_a_listener_without_pid() {
        let tables = [TABLE.to_owned()];
        assert_eq!(
            listener_in(&tables, 8080, |_| None),
            Some(ListenerInfo {
                pid: None,
                cmd: None
            })
        );
        let asked = Cell::new(false);
        let none = listener_in(&tables, 9999, |_| {
            asked.set(true);
            None
        });
        assert_eq!(none, None);
        assert!(!asked.get(), "no row, so no owner lookup");
    }

    #[test]
    fn tcp6_addresses_parse() {
        let row = "hdr\n   0: 00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 31337 1 0000000000000000 100 0 0 10 0\n";
        assert_eq!(listen_inodes(row, 8080), vec![31337]);
    }
}
