use std::path::PathBuf;

use super::{ParsedCli, require_value};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PairCli {
    /// Where the phone reaches this host. Looked for when empty.
    pub(crate) hosts: Vec<String>,
    pub(crate) port: u16,
    /// Print the link instead of showing its code.
    pub(crate) link: bool,
    pub(crate) authorized_keys: Option<PathBuf>,
}

pub(super) fn parse(iter: &mut impl Iterator<Item = String>) -> Result<ParsedCli, String> {
    let mut pair = PairCli {
        hosts: Vec::new(),
        port: 22,
        link: false,
        authorized_keys: None,
    };
    while let Some(option) = iter.next() {
        match option.as_str() {
            "--host" => pair
                .hosts
                .push(require_value(iter, "--host requires an address")?),
            "--port" => {
                pair.port = require_value(iter, "--port requires a number")?
                    .parse()
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or("--port requires a number from 1 to 65535")?;
            }
            "--link" => pair.link = true,
            "--authorized-keys" => {
                pair.authorized_keys =
                    Some(require_value(iter, "--authorized-keys requires a file")?.into());
            }
            other => return Err(format!("unexpected argument `{other}` after pair")),
        }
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
        assert_eq!((pair.port, pair.link), (2222, true));
        for wrong in [
            &["pair", "box"][..],
            &["pair", "--port", "0"],
            &["pair", "--host"],
            &["--remote", "box", "pair"],
        ] {
            assert!(parsed(wrong).is_err(), "{wrong:?}");
        }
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
