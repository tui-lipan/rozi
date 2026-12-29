//! The link that the code of `rozi pair` stands for.
//!
//! `ROZI://PAIR/` and packed bytes in Base32. A QR code has a denser alphabet of capitals and
//! digits, so this takes about half the squares of the same as a URL's query. rozi-mobile reads it
//! in `crates/ssh/src/pairing.rs`.
//!
//! ```text
//! 1   version (high half) and kind of host key (low half)
//! 16  first half of the host key's SHA-256 fingerprint
//! 16  secret of the one-time key
//! 2   port, big endian
//! n   user, then name, each after its length in one byte
//! n   addresses until the end: 0 and 4 bytes of IPv4, 1 and 16 bytes of IPv6, or length and name
//! ```

use std::net::IpAddr;

use data_encoding::BASE32_NOPAD;

const PREFIX: &str = "ROZI://PAIR/";
const VERSION: u8 = 1;
/// Of the host's name, which is only shown.
const LONGEST_NAME: usize = 24;

pub(super) struct Link<'a> {
    /// 0 is ed25519, 1 ECDSA with P-256, and 2 RSA.
    pub(super) key_kind: u8,
    pub(super) fingerprint: &'a [u8; 16],
    pub(super) secret: &'a [u8; 16],
    pub(super) port: u16,
    pub(super) user: &'a str,
    pub(super) name: &'a str,
    pub(super) addresses: &'a [String],
}

impl Link<'_> {
    pub(super) fn write(&self) -> Result<String, String> {
        let mut bytes = vec![VERSION << 4 | self.key_kind];
        bytes.extend(self.fingerprint);
        bytes.extend(self.secret);
        bytes.extend(self.port.to_be_bytes());
        let name: String = self
            .name
            .char_indices()
            .take_while(|(at, letter)| at + letter.len_utf8() <= LONGEST_NAME)
            .map(|(_, letter)| letter)
            .collect();
        for text in [self.user, &name] {
            bytes.push(u8::try_from(text.len()).map_err(|_| too_long(text))?);
            bytes.extend(text.as_bytes());
        }
        for address in self.addresses {
            match address.parse() {
                Ok(IpAddr::V4(address)) => {
                    bytes.push(0);
                    bytes.extend(address.octets());
                }
                Ok(IpAddr::V6(address)) => {
                    bytes.push(1);
                    bytes.extend(address.octets());
                }
                Err(_) => {
                    let length = u8::try_from(address.len()).map_err(|_| too_long(address))?;
                    if length < 2 {
                        return Err(format!("`{address}` is too short for an address"));
                    }
                    bytes.push(length);
                    bytes.extend(address.as_bytes());
                }
            }
        }
        Ok(format!("{PREFIX}{}", BASE32_NOPAD.encode(&bytes)))
    }
}

fn too_long(text: &str) -> String {
    format!("`{text}` is too long for a code")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_holds_what_the_phone_needs() {
        let addresses = ["100.64.0.7", "fd7a::1", "box.example.com"].map(String::from);
        let link = Link {
            key_kind: 0,
            fingerprint: &[0xff; 16],
            secret: &[7; 16],
            port: 2222,
            user: "ada",
            name: "work box",
            addresses: &addresses,
        };
        let written = link.write().unwrap();
        // rozi-mobile has the same link in its tests.
        let bytes = BASE32_NOPAD
            .decode(written.strip_prefix("ROZI://PAIR/").unwrap().as_bytes())
            .unwrap();
        let expected = [
            &[0x10][..],
            &[0xff; 16],
            &[7; 16],
            &[0x08, 0xae],
            b"\x03ada\x08work box",
            &[0, 100, 64, 0, 7],
            &[1, 0xfd, 0x7a, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
            b"\x0fbox.example.com",
        ]
        .concat();
        assert_eq!(bytes, expected);
        let long = ["x".repeat(300)];
        let refused = Link {
            addresses: &long,
            ..link
        };
        assert!(refused.write().is_err());
    }
}
