//! What a phone needs to find this host and to know it again.

use std::net::{IpAddr, UdpSocket};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

use crate::platform::command::run_bounded_argv_command;

const LINK: &str = "rozi://pair?";
const ANSWER: Duration = Duration::from_secs(4);
const MOST: usize = 256 * 1024;
/// The app on macOS does not put it on `PATH`.
const TAILSCALE: [&str; 2] = [
    "tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
];

/// Such as `ed25519`, and the first half of the key's SHA-256 fingerprint. Another key with the
/// same half cannot be found, and the whole of it would make the code larger.
type HostKey = (&'static str, [u8; 16]);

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
    /// for its key.
    pub(crate) fn find(given: Vec<String>, port: u16) -> Result<Self, String> {
        if !crate::platform::command::program_exists("ssh-keyscan") {
            return Err("`ssh-keyscan` was not found. Install OpenSSH.".into());
        }
        let user = crate::platform::user::account_of(crate::platform::user::current_user_id())
            .ok_or("could not find out the name of your account")?
            .name;
        let candidates = if given.is_empty() { addresses() } else { given };
        let asked: Vec<_> = candidates
            .into_iter()
            .map(|address| {
                std::thread::spawn(move || {
                    let key = host_key(&address, port);
                    (address, key)
                })
            })
            .collect();
        let mut addresses = Vec::new();
        let mut host_key = None;
        for (address, key) in asked.into_iter().filter_map(|asked| asked.join().ok()) {
            let Some(key) = key else { continue };
            // Another key is another server, such as Tailscale's own.
            if *host_key.get_or_insert(key) == key {
                addresses.push(address);
            }
        }
        let Some(host_key) = host_key else {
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

    /// As few characters as possible, for a code with large squares.
    pub(crate) fn link(&self, secret: &[u8; 16]) -> String {
        let mut query = url::form_urlencoded::Serializer::for_suffix(LINK.to_string(), LINK.len());
        query.append_pair("v", "1");
        query.append_pair("u", &self.user);
        if self.port != 22 {
            query.append_pair("p", &self.port.to_string());
        }
        for address in &self.addresses {
            query.append_pair("h", address);
        }
        let (kind, fingerprint) = self.host_key;
        query.append_pair(
            "k",
            &format!("{kind}.{}", URL_SAFE_NO_PAD.encode(fingerprint)),
        );
        query.append_pair("s", &URL_SAFE_NO_PAD.encode(secret));
        if !self.name.is_empty() {
            query.append_pair("n", &self.name);
        }
        query.finish()
    }
}

#[cfg(target_os = "macos")]
const START: &str = "Turn on Remote Login in System Settings, General, Sharing.";
#[cfg(target_os = "linux")]
const START: &str =
    "Start it, such as with `sudo systemctl enable --now sshd`, or name its port with --port.";
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const START: &str = "Start it, or name its port with --port.";

/// Tailscale's name and address first, for they work away from home too.
fn addresses() -> Vec<String> {
    let mut found = tailscale();
    if let Some(local) = local_address() {
        found.push(local.to_string());
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|address| seen.insert(address.clone()));
    found
}

fn tailscale() -> Vec<String> {
    let arguments = ["status", "--json", "--peers=false"];
    TAILSCALE
        .iter()
        .find_map(|program| run_bounded_argv_command(program, &arguments, ANSWER, MOST).ok())
        .map(|output| tailscale_addresses(&output.stdout))
        .unwrap_or_default()
}

fn tailscale_addresses(status: &[u8]) -> Vec<String> {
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
    let Ok(status) = serde_json::from_slice::<Status>(status) else {
        return Vec::new();
    };
    if status.backend_state != "Running" {
        return Vec::new();
    }
    let name = status.this.name.trim_end_matches('.').to_string();
    let address = status
        .this
        .addresses
        .iter()
        .find(|address| address.is_ipv4());
    [name]
        .into_iter()
        .filter(|name| !name.is_empty())
        .chain(address.map(ToString::to_string))
        .collect()
}

/// The address of the interface that leads to the network. Nothing is sent.
fn local_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

fn host_key(address: &str, port: u16) -> Option<HostKey> {
    if address.starts_with('-') {
        return None;
    }
    let port = port.to_string();
    let arguments = ["-T", "3", "-p", &port, "-t", "ed25519,ecdsa,rsa", address];
    let output = run_bounded_argv_command("ssh-keyscan", &arguments, ANSWER, MOST).ok()?;
    best_key(&String::from_utf8_lossy(&output.stdout))
}

/// The kind of key that phones ask for first, of those the host has.
fn best_key(scanned: &str) -> Option<HostKey> {
    [
        ("ssh-ed25519", "ed25519"),
        ("ecdsa-sha2-nistp256", "ecdsa"),
        ("ssh-rsa", "rsa"),
    ]
    .into_iter()
    .find_map(|(kind, short)| {
        let encoded = scanned
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| line.split_whitespace().skip(1).collect::<Vec<_>>())
            .find_map(|parts| match parts[..] {
                [found, key, ..] if found == kind => Some(key),
                _ => None,
            })?;
        Some((
            short,
            *Sha256::digest(STANDARD.decode(encoded).ok()?).first_chunk()?,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_holds_what_the_phone_needs() {
        let offer = Offer {
            name: "work box".into(),
            user: "ada".into(),
            port: 2222,
            addresses: vec!["workbox.tail.ts.net".into(), "fd7a::1".into()],
            host_key: ("ed25519", [0xff; 16]),
        };
        assert_eq!(
            offer.link(&[0; 16]),
            "rozi://pair?v=1&u=ada&p=2222&h=workbox.tail.ts.net&h=fd7a%3A%3A1\
             &k=ed25519._____________________w\
             &s=AAAAAAAAAAAAAAAAAAAAAA&n=work+box"
        );
    }

    #[test]
    fn the_fingerprint_is_the_one_ssh_keygen_prints() {
        let scanned = "# box:22 SSH-2.0-OpenSSH_10.0\n\
            box ssh-rsa AAAA\n\
            box ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGPKSUEcM0ZbAY7Wu/DzRt7yBnuqiFDl4gGjjgXjxWm0\n";
        let (kind, fingerprint) = best_key(scanned).unwrap();
        assert_eq!(kind, "ed25519");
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
        assert_eq!(
            tailscale_addresses(status("Running").as_bytes()),
            ["box.tail.ts.net", "100.64.0.7"]
        );
        assert!(tailscale_addresses(status("Stopped").as_bytes()).is_empty());
        assert!(tailscale_addresses(b"not running").is_empty());
    }
}
