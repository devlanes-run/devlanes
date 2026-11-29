//! Parser for `lsof -F ptn` output; compiled on every platform for unit tests.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::{Error, ListeningSocket};

/// The listeners of an lsof run that exited with `status`. lsof exits 1 for
/// nothing matched and also for any PID of `-p` it could not find: a process
/// of the list that exited between the process scan and lsof, which on a busy
/// machine is common, still leaves the others' sockets in the output. Only
/// another status, or none (a signal), is a failure.
pub(crate) fn listeners(
    status: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Result<Vec<ListeningSocket>, Error> {
    match status {
        Some(0 | 1) => Ok(parse(stdout)),
        _ => Err(Error::Tool {
            tool: "lsof",
            detail: stderr.to_owned(),
        }),
    }
}

/// Parses field-mode output: `p<pid>` starts a process, `f` a file, `t` the address
/// family and `n` the name, which comes last within each file.
pub(crate) fn parse(output: &str) -> Vec<ListeningSocket> {
    let mut sockets = Vec::new();
    let mut pid = None;
    let mut ipv6 = false;
    for line in output.lines() {
        let (Some(tag), Some(value)) = (line.get(..1), line.get(1..)) else {
            continue;
        };
        match tag {
            "p" => pid = value.parse().ok(),
            "f" => ipv6 = false,
            "t" => ipv6 = value == "IPv6",
            "n" => {
                if let (Some(pid), Some(addr)) = (pid, parse_name(value, ipv6)) {
                    sockets.push(ListeningSocket { pid, addr });
                }
            }
            _ => {}
        }
    }
    sockets
}

/// Parses `127.0.0.1:80`, `[::1]:80` or `*:80`; a wildcard host binds every address.
fn parse_name(name: &str, ipv6: bool) -> Option<SocketAddr> {
    let (host, port) = name.rsplit_once(':')?;
    let port = port.parse().ok()?;
    let ip = match host {
        "*" if ipv6 => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        "*" => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        _ => host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host)
            .parse()
            .ok()?,
    };
    Some(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every address form lsof prints for listeners is attributed to its process.
    #[test]
    fn listeners() {
        let output = "p10\nf5\ntIPv4\nn127.0.0.1:4999\nf6\ntIPv6\nn[::1]:4999\np11\nf3\ntIPv6\nn*:80\nf4\ntIPv4\nn*:81\n";
        let addrs: Vec<(u32, String)> = parse(output)
            .into_iter()
            .map(|s| (s.pid, s.addr.to_string()))
            .collect();
        assert_eq!(
            addrs,
            [
                (10, "127.0.0.1:4999".into()),
                (10, "[::1]:4999".into()),
                (11, "[::]:80".into()),
                (11, "0.0.0.0:81".into()),
            ]
        );
    }

    /// A PID of the list that is gone makes lsof exit 1 with the other
    /// processes' sockets still printed; they count. Another status fails.
    #[test]
    fn a_vanished_pid_keeps_the_others_listeners() {
        let output = "p10\nf5\ntIPv4\nn127.0.0.1:26002\n";
        // `listeners` here is the test above.
        let run = super::listeners;
        let found = run(Some(1), output, "lsof: no process ID 4242\n").expect("listeners");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pid, 10);
        assert!(run(Some(1), "", "").expect("nothing").is_empty());
        assert!(run(Some(2), output, "lsof: bad option").is_err());
        assert!(run(None, output, "").is_err());
    }
}
