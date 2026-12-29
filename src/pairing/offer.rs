//! What a phone needs to find this host and to know it again.

use std::io::Read;
use std::net::{IpAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

use super::link::Link;
use crate::platform::command::run_bounded_argv_command;

const ANSWER: Duration = Duration::from_secs(4);
const MOST: usize = 256 * 1024;
/// The app on macOS does not put it on `PATH`, and on Windows only new programs see that it did.
const TAILSCALE: [&str; 3] = [
    "tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    r"C:\Program Files\Tailscale\tailscale.exe",
];

/// Its kind as in [`Link::key_kind`], and the first half of the key's SHA-256 fingerprint. Another key with the
/// same half cannot be found, and the whole of it would make the code larger.
type HostKey = (u8, [u8; 16]);

/// Everything but the one-time key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    pub(crate) name: String,
    pub(crate) user: String,
    pub(crate) port: u16,
    /// The ones an SSH server answered on. The first works from the most places.
    pub(crate) addresses: Vec<String>,
    host_key: HostKey,
}

impl Offer {
    /// Looks for the addresses of this host, unless some are `given`, and asks the SSH server there
    /// for its key. `also` is an address that works from elsewhere, and maybe not from here.
    pub(crate) fn find(
        given: Vec<String>,
        port: Option<u16>,
        also: Option<String>,
    ) -> Result<Self, String> {
        // Whoever is here over SSH came through the right server.
        let door = std::env::var("SSH_CONNECTION")
            .ok()
            .and_then(|connection| door_of(&connection));
        let port = port.or(door.map(|(_, port)| port)).unwrap_or(22);
        if !crate::platform::command::program_exists("ssh-keyscan") {
            return Err("`ssh-keyscan` was not found. Install OpenSSH.".into());
        }
        let user = crate::platform::user::sign_in_name()
            .ok_or("could not find out the name of your account")?;
        let door = door.map(|(address, _)| address);
        // An address of IPv6 is often written as in a URL.
        let given: Vec<_> = given
            .iter()
            .map(|address| {
                address
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_owned()
            })
            .collect();
        let named = !given.is_empty();
        let candidates = if named { given.clone() } else { addresses() };
        // The key of that server counts, so it comes first.
        let asked: Vec<_> = door
            .map(|door| door.to_string())
            .into_iter()
            .chain(candidates)
            .map(|address| {
                std::thread::spawn(move || {
                    let key = host_key(&address, port);
                    (address, key)
                })
            })
            .collect();
        let mut addresses = Vec::new();
        let mut host_key = None;
        for (at, asked) in asked.into_iter().enumerate() {
            let Ok((address, Some(key))) = asked.join() else {
                continue;
            };
            // Another key is another server, such as Tailscale's own.
            let ours = *host_key.get_or_insert(key) == key;
            if ours && !(at == 0 && door.is_some()) && !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        // It is known to lead here, unless the person said which ones to use.
        let door = door.filter(|door| !named && !door.is_loopback() && host_key.is_some());
        let more = door.map(|door| door.to_string()).into_iter().chain(also);
        for address in more {
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        if named && addresses.is_empty() {
            return Err(format!(
                "no SSH server of this machine answers at {} on port {port}",
                given.join(" or ")
            ));
        }
        let Some(host_key) = host_key.filter(|_| !addresses.is_empty()) else {
            return Err(format!("no SSH server answers on port {port}. {START}"));
        };
        let name = crate::platform::user::hostname().unwrap_or_default();
        Ok(Self {
            name: name.split('.').next().unwrap_or_default().into(),
            user,
            port,
            addresses,
            host_key,
        })
    }

    /// What the code stands for.
    pub(crate) fn link(&self, secret: &[u8; 16]) -> Result<String, String> {
        Link {
            key_kind: self.host_key.0,
            fingerprint: &self.host_key.1,
            secret,
            port: self.port,
            user: &self.user,
            name: &self.name,
            addresses: &self.addresses,
        }
        .write()
    }
}

#[cfg(target_os = "macos")]
const START: &str = "Turn on Remote Login in System Settings, General, Sharing.";
#[cfg(target_os = "linux")]
const START: &str = "Start it, such as with `sudo systemctl enable --now sshd`, or name its port with `rozi pair --port`.";
#[cfg(windows)]
const START: &str = "Add OpenSSH Server in Settings, System, Optional features. Then run `Start-Service sshd` as an administrator, or name its port with `rozi pair --port`.";
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
const START: &str = "Start it, or name its port with `rozi pair --port`.";

/// Tailscale's first, for it works away from home too.
fn addresses() -> Vec<String> {
    let mut found = Vec::from_iter(tailscale());
    found.extend(local_address().map(|address| address.to_string()));
    found.dedup();
    found
}

/// The server's end of `SSH_CONNECTION`.
fn door_of(connection: &str) -> Option<(IpAddr, u16)> {
    let mut parts = connection.split_whitespace().skip(2);
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn tailscale() -> Option<String> {
    let arguments = ["status", "--json", "--peers=false"];
    TAILSCALE
        .iter()
        .find_map(|program| run_bounded_argv_command(program, &arguments, ANSWER, MOST).ok())
        .and_then(|output| tailscale_address(&output.stdout))
}

/// Its IPv4 address never changes, and takes the least room in a code.
fn tailscale_address(status: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Status {
        backend_state: String,
        #[serde(rename = "Self")]
        this: This,
    }
    #[derive(serde::Deserialize)]
    struct This {
        #[serde(rename = "DNSName", default)]
        name: String,
        #[serde(rename = "TailscaleIPs", default)]
        addresses: Vec<IpAddr>,
    }
    let status = serde_json::from_slice::<Status>(status).ok()?;
    if status.backend_state != "Running" {
        return None;
    }
    let mut addresses = status.this.addresses.iter();
    let name = status.this.name.trim_end_matches('.');
    addresses
        .find(|address| address.is_ipv4())
        .map(ToString::to_string)
        .or_else(|| (!name.is_empty()).then(|| name.to_string()))
}

/// The address of the interface that leads to the network. Nothing is sent.
fn local_address() -> Option<IpAddr> {
    [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")]
        .into_iter()
        .find_map(|(from, to)| {
            let socket = UdpSocket::bind(from).ok()?;
            socket.connect(to).ok()?;
            let address = socket.local_addr().ok()?.ip();
            (!address.is_loopback() && !address.is_unspecified()).then_some(address)
        })
}

fn host_key(address: &str, port: u16) -> Option<HostKey> {
    if address.starts_with('-') {
        return None;
    }
    let port = port.to_string();
    let arguments = ["-T", "3", "-p", &port, "-t", "ed25519,ecdsa,rsa", address];
    let output = run_bounded_argv_command("ssh-keyscan", &arguments, ANSWER, MOST);
    output
        .ok()
        .and_then(|output| best_key(&String::from_utf8_lossy(&output.stdout)))
        .or_else(|| own_key(address, arguments[3].parse().ok()?))
}

/// For the `ssh-keyscan` that comes with Windows, which cannot talk to every server: what this
/// machine's own server has in its files, if one answers.
fn own_key(address: &str, port: u16) -> Option<HostKey> {
    let keys = crate::platform::ssh_server::public_host_keys();
    let keys: String = keys.lines().map(|line| format!("own {line}\n")).collect();
    let key = best_key(&keys)?;
    let greets = |target| {
        let mut stream = TcpStream::connect_timeout(&target, ANSWER).ok()?;
        stream.set_read_timeout(Some(ANSWER)).ok()?;
        let mut greeting = [0; 4];
        stream.read_exact(&mut greeting).ok()?;
        (&greeting == b"SSH-").then_some(key)
    };
    (address, port).to_socket_addrs().ok()?.find_map(greets)
}

/// The kind of key that phones ask for first, of those the host has.
fn best_key(scanned: &str) -> Option<HostKey> {
    [
        ("ssh-ed25519", 0),
        ("ecdsa-sha2-nistp256", 1),
        ("ssh-rsa", 2),
    ]
    .into_iter()
    .find_map(|(kind, number)| {
        let encoded = scanned
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| line.split_whitespace().skip(1).collect::<Vec<_>>())
            .find_map(|parts| match parts[..] {
                [found, key, ..] if found == kind => Some(key),
                _ => None,
            })?;
        Some((
            number,
            *Sha256::digest(STANDARD.decode(encoded).ok()?).first_chunk()?,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_names_its_server() {
        let door = door_of("192.0.2.9 51234 10.0.0.7 2222");
        assert_eq!(door, Some(("10.0.0.7".parse().unwrap(), 2222)));
        assert_eq!(door_of("192.0.2.9 51234"), None);
    }

    #[test]
    fn the_fingerprint_is_the_one_ssh_keygen_prints() {
        let scanned = "# box:22 SSH-2.0-OpenSSH_10.0\n\
            box ssh-rsa AAAA\n\
            box ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGPKSUEcM0ZbAY7Wu/DzRt7yBnuqiFDl4gGjjgXjxWm0\n";
        let (kind, fingerprint) = best_key(scanned).unwrap();
        assert_eq!(kind, 0);
        assert_eq!(STANDARD.encode(fingerprint), "/GMpPSLSATpn+OyrZA6xAQ==");
        assert_eq!(best_key("# nothing answered\n"), None);
    }

    #[test]
    fn tailscale_counts_only_while_it_runs() {
        let status = |state: &str| {
            format!(
                r#"{{"BackendState":"{state}","Self":{{"DNSName":"box.tail.ts.net.","TailscaleIPs":["100.64.0.7","fd7a::7"]}}}}"#
            )
        };
        let address = |status: &str| tailscale_address(status.as_bytes());
        assert_eq!(address(&status("Running")).as_deref(), Some("100.64.0.7"));
        assert_eq!(address(&status("Stopped")), None);
        assert_eq!(address("not running"), None);
        let new = status("Running").replace(r#""100.64.0.7","#, "");
        assert_eq!(address(&new).as_deref(), Some("box.tail.ts.net"));
    }
}
