# Terminal replay

The session server and each client parse pane output with tui-lipan's Native
`TerminalScreen`. All builds report `terminal_engines=native` in `rozi --version`.
An older peer can report a different engine. Output, attach replays, resurrection seeds
and upgrade handoffs use VT bytes so these peers can still connect.

## Binary history snapshots

The optional `native-engine` feature in both manifests enables binary history snapshots.
When both peers negotiate `native-pane-snapshot-1`, the server sends the viewport as VT
followed by chunks of binary scrollback history (`TLNH` v1). The client decodes history
off the UI thread. Images, a width mismatch or an error trigger full VT replay for that pane.

## Checks

Run `cargo test` for standard VT replay and `cargo test --features native-engine --lib`
to exercise binary history snapshots. Use [pane replay](../tools/pane-replay/README.md)
to compare server and client state across builds or reproduce a drawing problem in a
terminal and the desktop client.
