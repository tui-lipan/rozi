use std::path::PathBuf;

use super::{ParsedCli, require_value};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PairCli {
    pub(crate) config_path: Option<String>,
    /// Pairs the phone with this host instead, from here. Empty for the default one.
    pub(crate) remote: Option<String>,
    /// Where the phone reaches this host. Looked for when empty.
    pub(crate) hosts: Vec<String>,
    /// An address to name as well, which this host may not be able to check.
    pub(crate) also: Option<String>,
    pub(crate) port: Option<u16>,
    /// Print the link instead of showing its code.
    pub(crate) link: bool,
    /// End when standard input closes.
    pub(crate) attended: bool,
    pub(crate) manage: bool,
    pub(crate) revoke: Option<String>,
    pub(crate) json: bool,
    pub(crate) authorized_keys: Option<PathBuf>,
}

pub(super) fn parse(
    iter: &mut impl Iterator<Item = String>,
    remote: Option<String>,
    config_path: Option<String>,
) -> Result<ParsedCli, String> {
    let mut pair = PairCli {
        remote,
        config_path,
        ..PairCli::default()
    };
    let mut list = false;
    let mut json = None;
    while let Some(option) = iter.next() {
        match option.as_str() {
            "--host" => pair
                .hosts
                .push(require_value(iter, "--host requires an address")?),
            "--port" => {
                let port = require_value(iter, "--port requires a number")?.parse();
                let port = port.ok().filter(|port| *port != 0);
                pair.port = Some(port.ok_or("--port requires a number from 1 to 65535")?);
            }
            "--link" => pair.link = true,
            "--attended" => pair.attended = true,
            "--list" => list = true,
            "list" | "revoke" if !pair.manage => {
                pair.manage = true;
                if option == "revoke" {
                    pair.revoke = Some(require_value(iter, "pair revoke requires a device ID")?);
                }
            }
            "--format" => {
                json = match require_value(iter, "--format requires text or json")?.as_str() {
                    "text" => Some(false),
                    "json" => Some(true),
                    _ => return Err("--format requires text or json".into()),
                }
            }
            "--config" => {
                let path = require_value(iter, "--config requires a path")?;
                if pair.config_path.replace(path).is_some() {
                    return Err("--config specified more than once".into());
                }
            }
            "--authorized-keys" => {
                pair.authorized_keys =
                    Some(require_value(iter, "--authorized-keys requires a file")?.into());
            }
            other => return Err(format!("unexpected argument `{other}` after pair")),
        }
    }
    if list {
        let config_path = pair.config_path.take();
        return if pair == PairCli::default() {
            Ok(ParsedCli::PairList {
                json: json.unwrap_or_default(),
                config_path,
            })
        } else {
            Err("pair --list takes only --format and --config".into())
        };
    }
    if pair.manage {
        if !pair.hosts.is_empty() || pair.port.is_some() || pair.link || pair.attended {
            return Err("device management does not accept pairing options".into());
        }
        pair.json = json.unwrap_or_default();
    } else if json.is_some() {
        return Err("--format goes with pair list, pair revoke or pair --list".into());
    }
    let here = !pair.hosts.is_empty() || pair.port.is_some() || pair.authorized_keys.is_some();
    if pair.remote.is_some() && here {
        return Err("--host, --port and --authorized-keys do not go with --remote".into());
    }
    Ok(ParsedCli::Pair(pair))
}

#[cfg(test)]
mod tests {
    use super::super::parse_cli_args;
    use super::*;

    fn parsed(args: &[&str]) -> Result<ParsedCli, String> {
        parse_cli_args(args.iter().map(ToString::to_string).collect())
    }

    #[test]
    fn pair_takes_addresses_and_a_port() {
        let Ok(ParsedCli::Pair(pair)) = parsed(&[
            "pair", "--host", "box", "--host", "10.0.0.7", "--port", "2222", "--link",
        ]) else {
            panic!("pair parses");
        };
        assert_eq!(pair.hosts, ["box", "10.0.0.7"]);
        assert_eq!((pair.port, pair.link), (Some(2222), true));
        for wrong in [
            &["pair", "box"][..],
            &["pair", "revoke"],
            &["pair", "list", "--link"],
            &["pair", "list", "revoke", "abc"],
            &[
                "--remote",
                "box",
                "pair",
                "list",
                "--authorized-keys",
                "keys",
            ],
            &["pair", "--port", "0"],
            &["pair", "--host"],
            &["--remote", "box", "pair", "--port", "2222"],
            &["--remote", "box", "pair", "--list"],
            &["--session", "dev", "pair"],
            &["pair", "--format", "json"],
            &["pair", "--format", "text"],
            &["--config", "a", "pair", "--config", "b"],
        ] {
            assert!(parsed(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn pair_reaches_other_hosts_and_lists_them() {
        assert!(matches!(
            parsed(&["--remote", "box", "pair", "--link", "--attended"]),
            Ok(ParsedCli::Pair(PairCli { remote: Some(name), attended: true, .. }))
                if name == "box"
        ));
        assert!(matches!(
            parsed(&["--remote", "box", "pair", "revoke", "0123456789abcdef", "--format", "json"]),
            Ok(ParsedCli::Pair(PairCli { manage: true, revoke: Some(id), json: true, .. })) if id == "0123456789abcdef"
        ));
        // The default host.
        assert!(matches!(
            parsed(&["--config", "mine.toml", "--remote", "pair"]),
            Ok(ParsedCli::Pair(PairCli { remote: Some(name), config_path: Some(config), .. }))
                if name.is_empty() && config == "mine.toml"
        ));
        assert!(matches!(
            parsed(&["--config", "mine.toml", "pair", "--list", "--format", "json"]),
            Ok(ParsedCli::PairList { json: true, config_path: Some(config) }) if config == "mine.toml"
        ));
        assert!(matches!(
            parsed(&["--pair-serve", "box.example.com"]),
            Ok(ParsedCli::PairServe { also: Some(address) }) if address == "box.example.com"
        ));
    }

    #[test]
    fn the_one_time_key_names_its_ticket_and_file() {
        assert!(matches!(
            parsed(&["--pair-accept", "/state/ab.json", "/keys"]),
            Ok(ParsedCli::PairAccept { ticket, keys })
                if ticket.to_str() == Some("/state/ab.json") && keys.to_str() == Some("/keys")
        ));
        assert!(parsed(&["--pair-accept", "/state/ab.json"]).is_err());
        assert!(parsed(&["--pair-accept", "/state/ab.json", "/keys", "more"]).is_err());
        assert!(matches!(
            parsed(&["--pair-hold", "/state/ab.json", "07"]),
            Ok(ParsedCli::PairHold { public, .. }) if public == "07"
        ));
    }
}
