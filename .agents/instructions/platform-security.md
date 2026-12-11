# Platform and security

Start at [platform/mod.rs](../../src/platform/mod.rs) for paths, process inspection, IPC,
lifecycle, notifications and identity. Move touched OS behavior behind that boundary when
focused. Use explicit OS branches. A non-Linux Unix target may be NetBSD.

## Preserve boundaries

- Validate scoped endpoint names and private directories. Preserve Unix owner, mode and symlink
  checks and Windows current-user SID DACL and reparse-point checks.
- Keep `PIPE_REJECT_REMOTE_CLIENTS` and `FILE_FLAG_FIRST_PIPE_INSTANCE` on Windows named pipes.
  Derive the pipe name independently of discovery file contents and authenticate the handshake.
- Shell integration emits the executable basename only. Never edit user dotfiles, PowerShell
  profiles or the Windows `AutoRun` registry key. Enforce `[clipboard].enable_osc52`.
- Style plain stdout through `platform::ansi` so color settings and dumb terminals are respected.

## Review untrusted input

For pane output, links, remote names and paths, test the bypasses as well as the intended case.
Consider how each client and host OS pair interprets the value. Windows may drop trailing spaces
or periods. Unix execution depends on permissions and contents. Resolve a path or file URL only
on the machine it names.

When relaxing a gate or enabling a default, list what the gate prevented, including filesystem
or network probes on the UI thread. Review the diff separately for security. Record unverified
assumptions in PR Verification.

## Verification

Run native checks where possible. From a non-Windows host, type-check Windows changes before
pushing and leave runtime verification to Windows CI.

```sh
cargo check --target x86_64-pc-windows-gnu --all-targets
cargo clippy --target x86_64-pc-windows-gnu --all-targets
```

For NetBSD use the `netbsd-cross` job in [ci.yml](../../.github/workflows/ci.yml) with Docker
and `cross`. [The VM workflow](../../.github/workflows/netbsd.yml) exercises actual PTYs and IPC.
Keep [platform support](../../docs/platform-support.md) aligned with what works.
