# Extension runtime

- Run placed contributions from a verified bundle on the bound host, locally or over SSH.
  Never fall back to executing them on the client. A runtime may answer only for workers
  assigned to it. Check `ownership` in [placement](../ops/placement.rs).
- Treat all workers on one host as sharing credentials. Authenticate the credential against
  the issuing runtime and active generation in [extension_workers](../ops/extension_workers.rs).
  Preserve the session and host restrictions when changing what a worker can request.
- Derive `ROZI_EXTENSION_STATE_DIR` privately on the host from the extension ID. Override any
  client-supplied path. Require the `extension-state-dir` capability. Never transfer or snapshot
  this state. Only `extensions remove --purge` deletes it.
- In [log.rs](log.rs), preserve per-host, per-unit rotation across clients. Open the lock by path
  on every operation. Bound waits by `LOCK_WAIT`. On timeout, reads return `WouldBlock` and
  writes may only append. Measure through the open handle. Removal leaves the directory and
  lock files intact so concurrent writers still share one lock. Log failure must never block launch.

Use `cargo test --lib extension_runtime::log` for log changes and
`cargo test --test extension_runtime_e2e` for process behavior. Remote placement also has
`cargo test --test extension_runtime_remote_e2e`.
