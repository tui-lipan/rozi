# Rust application layers

- Keep `state/` free of rendering and I/O. Route `Msg` and synchronize in `update/`, perform
  operations in `ops/`, build elements in `view/`, and parse and persist settings in `config/`.
  Use an existing layer or domain unless the change introduces a distinct domain. Explain a new
  top-level module in the change.
- When reworking a subsystem with a family of messages, nest them under one `Msg` variant
  and dispatch in its update module. Group state fields when methods can enforce an invariant.
- Keep shared vocabulary in domain modules and conversions to application types on the layer
  side. [The domain guard](../tests/suites/contracts/domain_floor.rs) checks direct imports
  only. Extend its list as modules become independent. Never remove an entry to allow an import.
  Run `cargo test --test contracts_suite domain_floor` for boundary changes.
- Keep reusable widget behavior and framework fixes in tui-lipan. Follow the
  [dependency rules](../.agents/instructions/framework.md) before introducing an override.
