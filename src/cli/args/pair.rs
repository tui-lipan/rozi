use std::path::PathBuf;

use super::{ParsedCli, require_value};
use crate::session::remote::{RemoteTarget, parse_remote_target};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PairCli {
    /// Pairs the phone with this host instead, from here.
    pub(crate) remote: Option<RemoteTarget>,
    /// Where the phone reaches this host. Looked for when empty.
    pub(crate) hosts: Vec<String>,
    /// An address to name as well, which this host may not be able to check.
    pub(crate) also: Option<String>,
    pub(crate) port: Option<u16>,
    /// Print the link instead of showing its code.
    pub(crate) link: bool,
    /// End when standard input closes.
    pub(crate) attended: bool,
    pub(crate) authorized_keys: Option<PathBuf>,
}

pub(super) fn parse(
    iter: &mut impl Iterator<Item = String>,
    remote: Option<&str>,
) -> Result<ParsedCli, String> {
    let mut pair = PairCli {
        remote: remote.map(parse_remote_target).transpose()?,
        ..PairCli::default()
    };
    let mut list = false;
    let mut json = false;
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
            "--format" => {
                json = match require_value(iter, "--format requires text or json")?.as_str() {
                    "text" => false,
                    "json" => true,
                    _ => return Err("--format requires text or json".into()),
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
        return if pair == PairCli::default() {
            Ok(ParsedCli::PairList { json })
        } else {
            Err("pair --list takes only --format".into())
        };
    }
    if json {
        return Err("--format goes with pair --list".into());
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
            &["pair", "--port", "0"],
            &["pair", "--host"],
            &["--remote", "box", "pair", "--port", "2222"],
            &["--remote", "box", "pair", "--list"],
            &["--session", "dev", "pair"],
            &["pair", "--format", "json"],
        ] {
            assert!(parsed(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn pair_reaches_other_hosts_and_lists_them() {
        assert!(matches!(
            parsed(&["--remote", "box", "pair", "--link", "--attended"]),
            Ok(ParsedCli::Pair(PairCli { remote: Some(RemoteTarget::Alias(name)), attended: true, .. }))
                if name == "box"
        ));
        assert!(matches!(
            parsed(&["pair", "--list", "--format", "json"]),
            Ok(ParsedCli::PairList { json: true })
        ));
        assert!(matches!(
            parsed(&["--pair-serve", "box.example.com"]),
            Ok(ParsedCli::PairServe { also: Some(address) }) if address == "box.example.com"
        ));
    }

    #[test]
    fn the_one_time_key_names_its_ticket() {
        assert!(matches!(
            parsed(&["--pair-accept", "/state/ab.json"]),
            Ok(ParsedCli::PairAccept(ticket)) if ticket.to_str() == Some("/state/ab.json")
        ));
        assert!(parsed(&["--pair-accept", "/state/ab.json", "more"]).is_err());
        assert!(matches!(
            parsed(&["--pair-hold", "/state/ab.json", "07"]),
            Ok(ParsedCli::PairHold { public, .. }) if public == "07"
        ));
    }
}
