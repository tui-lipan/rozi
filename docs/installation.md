# Installation

This page covers installing `rozi`, putting it on your `PATH`, keeping it up to date, and checking
what you downloaded. Most people need only the first three sections.

## Install a release

Linux and macOS:

```bash
curl -fsSL https://rozi.tui-lipan.dev/install | bash
```

Windows PowerShell:

```powershell
irm https://rozi.tui-lipan.dev/install.ps1 | iex
```

NetBSD, from pkgsrc:

```sh
pkgin install rozi
```

The Linux and macOS script supports x86-64 and ARM64. The Windows script supports x86-64 only.
There are no prebuilt NetBSD archives, so the install scripts and `rozi update` do not cover it;
pkgsrc owns that install. See [Platform support](platform-support.md#netbsd).

The install scripts download the release archive for your platform, check it against its published
checksum, and hand it to rozi's managed installer, which verifies the signed release before
activating it. They do not edit shell startup files. To install with Cargo or mise instead, see
[Install with Cargo](#install-with-cargo) and [Install with mise](#install-with-mise).

### Install a specific version

Download the script and pass a version. The Unix script takes `--version`:

```bash
curl -fsSLO https://rozi.tui-lipan.dev/install
bash install --version 0.1.0
```

The Windows script takes `-Version`:

```powershell
irm https://rozi.tui-lipan.dev/install.ps1 -OutFile install.ps1
.\install.ps1 -Version 0.1.0
```

## Verify the install

Each install script ends with one of these results:

- `Run rozi` — the command is already on your `PATH`.
- `Not on PATH` — the script prints the full path to the command and an `Add` snippet to paste.
  See [Add rozi to PATH](#add-rozi-to-path).
- `Not this terminal` (Windows only) — your user `PATH` already has the directory, but this terminal
  started before it was added. Open a new terminal, or paste the printed snippet.

Then confirm the installed version and that the updater can reach the release:

```bash
rozi --version
rozi update --check
```

## Add rozi to PATH

The managed command lives here:

| Platform | Command |
| --- | --- |
| Linux and macOS | `$HOME/.local/bin/rozi` |
| Windows | `%LOCALAPPDATA%\rozi\bin\rozi.exe` |

Neither install script adds that directory to `PATH` unless you ask.

On Linux and macOS, add it in your shell profile:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

On Windows, pass `-AddToPath` to add the directory to your user `PATH` during the install:

```powershell
.\install.ps1 -AddToPath
```

The piped `irm … | iex` form cannot take arguments, because `iex` receives only the script's text.
To pass one without saving the file, turn that text into a script block and call it:

```powershell
& ([scriptblock]::Create((irm https://rozi.tui-lipan.dev/install.ps1))) -AddToPath
```

If rozi is already installed and only `PATH` is wrong, paste the snippet the installer printed
rather than running it again. A second run downloads and verifies the whole release again before it
reaches the `PATH` step, and on a machine whose application-control policy blocks the downloaded
binary it fails before that step. The printed snippet checks before it writes, so it is safe to run
more than once.

## Install with Cargo

```bash
cargo install rozi --locked
```

This needs Rust 1.96 or newer. Cargo owns this install: update it by running the same command
again. `rozi update` does not manage it; see [Installs rozi does not manage](#installs-rozi-does-not-manage).

## Install with mise

[mise](https://mise.jdx.dev) installs rozi straight from the GitHub releases, with no plugin and no
registry entry:

```bash
mise use -g github:tui-lipan/rozi
```

mise picks the archive for your platform, checks the published checksum and, for releases that
carry them, verifies the GitHub artifact attestations described in
[Download checks](#download-checks) before extracting.

mise owns this install and its versions, so `rozi update` declines and points you to
`mise upgrade rozi`. Update with whichever tool installed rozi, not both.

## Build from source

rozi uses Rust edition 2024 and requires Rust 1.96 or newer.

```bash
git clone https://github.com/tui-lipan/rozi.git
cd rozi
cargo build --release
```

The binary is `target/release/rozi`, or `target\release\rozi.exe` on Windows.

Cargo fetches the pinned tui-lipan revision automatically. You do not need a separate checkout.

## Install the native window

<DesktopDownload />

Every package is also on [GitHub Releases](https://github.com/tui-lipan/rozi/releases/latest).
The macOS and Windows installers include the matching `rozi` command.

### Linux

```bash
curl -fsSL https://rozi.tui-lipan.dev/install | bash -s -- --desktop
```

Open **Rozi** from your application launcher or run `rozi-desktop`. The installer verifies and
installs `rozi-desktop` into `${XDG_DATA_HOME:-~/.local/share}/rozi-desktop` with a symlink at
`~/.local/bin/rozi-desktop`, and installs the matching `rozi` CLI into `~/.local/bin/rozi` when no
other command occupies that path. The Linux desktop builds require x86-64 or ARM64 and glibc 2.39
or later. Run **Update rozi** inside the app or `rozi update` in a terminal to update, then use
**Restart rozi** to switch onto the new build without dropping your sessions. Run the installer
outside an isolated rozi runtime.

To install from an archive, extract the `rozi-desktop` build and put a compatible `rozi` CLI on
`PATH` or beside it. To remove the script installation, close its windows, stop its sessions, and
remove `rozi-desktop/`, `icons/hicolor/scalable/apps/dev.tui_lipan.rozi.svg`, and
`applications/dev.tui_lipan.rozi.desktop` from your user data directory
(`${XDG_DATA_HOME:-~/.local/share}`), plus `~/.local/bin/rozi-desktop`.

### macOS

On macOS 13 or later, choose the Apple Silicon (`aarch64`) or Intel (`x86_64`) DMG, or install from
a terminal with:

```bash
curl -fsSL https://rozi.tui-lipan.dev/install | bash -s -- --desktop
```

With the DMG, open it, drag `rozi.app` to Applications, and launch it from Finder. For an
`-unsigned` download, verify provenance first. If Gatekeeper blocks launch, open System Settings,
go to Privacy & Security, and choose **Open Anyway** for rozi. Drop a folder or file onto the rozi
app icon to start a session there. A file opens its parent directory.

To update, run **Update rozi** inside the app (which atomically swaps `rozi.app` after Ed25519
signature verification) and then **Restart rozi**; or run `rozi update` when your terminal has App
Management access, or replace `rozi.app` from a new DMG. To uninstall, quit rozi and move
`rozi.app` to the Trash (and remove `~/.local/share/rozi-desktop` if present).

### Windows

Run the x64 MSI and open **rozi** from Start, or install from PowerShell with:

```powershell
& ([scriptblock]::Create((irm https://rozi.tui-lipan.dev/install.ps1))) -Desktop
```

The installer uses your Windows account and needs no administrator access. For an `-unsigned`
download, verify provenance first. If SmartScreen shows a warning and your device allows overrides,
choose **More info**, then **Run anyway**.

To update, run **Update rozi** inside the app (or `rozi update` in a terminal) and then
**Restart rozi**. The MSI owns the stable launcher (`%LOCALAPPDATA%\rozi-desktop\bin\rozi-desktop.exe`),
the offline seed payload, and the Start shortcut, while managed updates install into
`%LOCALAPPDATA%\rozi-desktop\versions\` without conflicting with running sessions or MSI repairs.
`rozi update --rollback` cannot take the app below the release the MSI installed, because the
launcher starts the MSI's copy whenever it is newer; install the older MSI instead.
To uninstall, open **Settings → Apps → Installed apps**, find **rozi**, and choose **Uninstall**
(and remove `%LOCALAPPDATA%\rozi-desktop` if managed versions remain).

### Verify a desktop installer

With the GitHub CLI, run `gh attestation verify <installer> --repo tui-lipan/rozi`.
You can also verify the attestation on `rozi-desktop-installers.sha256` and compare the hash
it lists for your download.

## Build the native window

`rozi-desktop` uses the same config, session servers, and control commands as `rozi`.
The separate Arch package recipe installs the app launcher, icon and
AppStream metadata alongside the matching `rozi` or `rozi-bin` package.
For a source build, build both binaries into the same directory. `tui-lipan-desktop` comes from
crates.io.

```sh
cargo build --bin rozi
cargo build --manifest-path desktop/Cargo.toml --target-dir target
target/debug/rozi-desktop
```

The desktop package is built separately. `rozi-desktop` prefers any protocol-compatible `rozi`
binary on `PATH` (including managed, Homebrew, cargo, or mise installs) and falls back to the
bundled `rozi` copy beside itself.

Use `rozi-desktop sessions attach NAME` to attach, or `rozi-desktop sessions new NAME` to
start a named session. Closing the window detaches. Reattach to a named session from either
binary. Disposable sessions still expire after their usual no-client grace period.

An unqualified launch focuses the primary window by default. On Wayland, a launcher token
allows the compositor to grant focus. Otherwise Rozi asks for attention. Pass
`--new-window` or set `[desktop] second_instance = "new-window"` to open a separate window.
A launch with a session target also opens a separate window. For a file manager, use
`rozi-desktop --open %f`. It starts a new session in a selected directory or in the parent
directory of a selected file.

A shell-less launch reads your Unix login environment and uses your home directory if the
launcher started in the filesystem root. Explicit session directories take precedence.

- `theme.name = "system"` follows `theme.dark` and `theme.light` as the OS switches appearance.
  Symbolic ANSI colors use the active theme. Terminal palette probes and UTF-8 capability checks
  are unnecessary in the native window.
- `rozi-desktop doctor` identifies the native window host. Use `rozi doctor` to inspect a
  terminal.
- `$EDITOR` for config and scrollback still opens inside a pane. Use the window manager to
  move, resize, or close the client. To restart the native client in place, run **Restart rozi**
  (close extra windows first when more than one window is open).
- Pane graphics and mouse input use the desktop frontend. Clipboard writes, URLs, and
  notifications from remote panes follow the same Rozi permissions as local panes.

## Update or roll back

These commands work on installs made by the install scripts:

```bash
rozi update --check
rozi update
rozi update --rollback
```

- `rozi update --check` reports whether a newer release exists without installing it.
- `rozi update` downloads and activates the current release.
- `rozi update --rollback` activates the previously installed version without downloading
  anything.

After a successful update or rollback, rozi also refreshes unchanged agent skills installed by
`rozi skill install` to match the activated binary. Modified or untracked copies are left alone with
a warning; see [Agent skill](agent-skill.md#check-refresh-or-remove).

If an install or activation fails, the previously active version stays available. The installer
refuses to replace a command it does not own. During an update, old versions beyond the active
version, the previous version (kept for rollback), and any version still used by a running local
session server are removed automatically.

### What an update restarts

An update installs the new build for the next launch; it restarts nothing that is running:

- The client you updated from keeps the old build until you
  [restart it](#restart-rozi-on-the-new-build).
- Each session server keeps its old build until you [upgrade the session](sessions.md#upgrade-a-session)
  with the **Upgrade session** command or `rozi sessions upgrade <NAME>`. The session reopens from
  its snapshot on the new build, with its layout and terminal history; the programs running in its
  panes end.
- A new client attaches to an old server normally while both share a session protocol generation,
  and a feature the old server lacks is shown as disabled with the release it needs. The update
  notice says when a release starts a new generation. An old server on an older generation refuses
  the new client; upgrade it the same way. To finish work in it first, run
  `rozi update --rollback`, attach and finish, then update again and upgrade it. See
  [`runs an incompatible rozi version`](troubleshooting.md#runs-an-incompatible-rozi-version).
- Updating a local client does not change sessions on a remote host.

On Windows, run the install script again when an update needs to replace the stable launcher
itself.

### Restart rozi on the new build

**Restart rozi** (`restart-rozi` in the command palette) replaces the running client with the rozi
installed now and brings it back as it was:

- It returns to every session it was attached to, background sessions included, with the same
  session, workspace, and pane in front. A read-only attachment stays read-only.
- It keeps layout control of the sessions it controlled, even while other clients share them.
- The sessions themselves keep running. The programs in them are not interrupted, and a temporary
  session stays.

The command opens a dialog first. It shows the release you are on and the one that will run, then
lists your sessions under what happens to them, starting with anything the restart costs:

| Row | Meaning |
| --- | --- |
| `Keeps running` | The new build attaches to the session as it is. |
| `Reconnects` | The session is offline now; the new build reconnects to it. |
| `Upgraded · programs end` | The session runs an older rozi that the new build cannot attach to, so the new build [upgrades the session](sessions.md#upgrade-a-session). |
| `Blocked` | The session cannot be carried over, for the reason shown, and the restart waits until you deal with it. |

A session is blocked when it runs a newer rozi than the one installed, when rozi cannot tell which
release it runs, when you only view it read-only, when it is a temporary session that needs an
upgrade (name it with **Rename session** first; a temporary session has no snapshot), or when it
lives on a remote host whose rozi would have to be replaced while `[remote] install` is `"never"`.

Scratchpad shells and an open popup run in the client itself, so they end with it; the dialog lists
them under `Ends`. When a restart ends programs, **Restart anyway** asks for a second press.

The restart goes ahead only when every session it carries over has agreed to keep this client's
place for as long as the new rozi may take to reach it, including the time to type a password for
each host it reconnects to before that one. If one does not answer, refuses, or cannot keep the
place that long, rozi stays as it was and the dialog says which session;
**Restart now** tries again. If your sessions change while the dialog is open, it shows what the restart
would do now before anything happens.

The new rozi brings back every session that keeps running first, then upgrades the ones that need
it, showing which session it is upgrading. Upgrading a remote session asks before it installs rozi
on the host, unless `[remote] install` is `"always"`. A session that cannot be brought back is
listed in a warning once the rest are back.

After **Update rozi** succeeds, the dialog opens on its own. Choose **Later** to keep working on the
old build and run **Restart rozi** when you are ready. If the new build cannot start, every session
keeps running; start rozi again and attach to them.

### Update notifications

The TUI checks for a new release shortly after a client starts, then every six hours while it stays
open. The check never installs anything, and it stays silent when rozi is current or the network is
unavailable.

When a newer release exists, rozi shows a toast titled `rozi vX.Y.Z available`, with the version
step and the update command for your install channel, and a row saying what the update means for
running sessions: they keep working, or sessions on the current protocol generation need
[Upgrade session](sessions.md#upgrade-a-session). If the release raises the extension API or
starts a new generation, the toast uses warning colors. Each
release is announced once, not again in every window. Until you update, **Update rozi to vX.Y.Z** stays in
Commands, which runs the update in a dialog that shows its progress (see
[Update notices](configuration.md#update-notices)).

The same check also adds the install to the anonymous weekly [usage count](usage-count.md).

After you update, the first rozi you start shows the release notes once, including those of
recent releases you skipped. See [Release notes](configuration.md#release-notes).

Use [`[updates]`](configuration.md#updates) to turn these checks, the usage count, or the release
notes off, or to change the interval.

### Progress output

While the archive downloads, `rozi update` shows its progress on stderr. The progress row is left
out when stderr is not a terminal or `NO_COLOR` is set, so scripted updates stay quiet.

### Managed install locations

| Platform | Version data | Command |
| --- | --- | --- |
| Linux and macOS | `${XDG_DATA_HOME:-$HOME/.local/share}/rozi` | `$HOME/.local/bin/rozi` |
| Windows | `%LOCALAPPDATA%\rozi` | `%LOCALAPPDATA%\rozi\bin\rozi.exe` |

On Windows the managed root also holds rozi's state, cache, runtime, and extension directories, and
only your user account can read it.

## Installs rozi does not manage

`rozi update` only acts on an install the managed installer created. For any other install, it
names the tool that owns it and prints the command that updates it:

```console
$ rozi update
rozi: this rozi was installed with cargo, which owns its updates - run: cargo install rozi --locked
```

rozi recognises the channel from where the binary sits: `cargo`, `mise`, Homebrew, Scoop, WinGet,
or a system package manager. For a layout it does not recognise, it points you to this page instead
of guessing a command. `rozi update --check` names the channel too, and shows the command as an
`Update` row when a newer version exists:

```console
$ rozi update --check
Current  v0.0.2 (cargo)
Latest   v0.1.0
Status   update available
Update   cargo install rozi --locked
```

rozi never runs a package manager for you. Update a distribution package through your
distribution.

## Nightly builds

A nightly is a disposable build of the newest `master` commit that passed CI. Use one to try a fix
before it is released, or to catch a regression in daily use.

Nightlies are published to one rolling prerelease that is replaced every night:

<https://github.com/tui-lipan/rozi/releases/tag/nightly>

Asset names carry the platform rather than a version, so the same link keeps working:

```text
rozi-nightly-x86_64-unknown-linux-gnu.tar.gz
rozi-nightly-aarch64-unknown-linux-gnu.tar.gz
rozi-nightly-x86_64-apple-darwin.tar.gz
rozi-nightly-aarch64-apple-darwin.tar.gz
rozi-nightly-x86_64-pc-windows-msvc.zip
```

Unpack one and run the binary from where you unpacked it:

```bash
curl -fsSLO https://github.com/tui-lipan/rozi/releases/download/nightly/rozi-nightly-x86_64-unknown-linux-gnu.tar.gz
tar -xzf rozi-nightly-x86_64-unknown-linux-gnu.tar.gz
./rozi-nightly-*/rozi --version
```

The directory inside the archive is named for the build date and commit, a `NIGHTLY` file inside it
records the same detail, and the binary reports it too:

```console
$ rozi --version
rozi 0.0.23
nightly_commit=a257206
nightly_built=2026-09-10T03:17:00Z
extension_api=1
protocol_min=14
protocol_max=14
```

Include those lines in a bug report from a nightly. The first line is whatever version the last
release left in `Cargo.toml`, so on its own it does not distinguish a nightly from the release.

Unpack a nightly in its own directory, beside any release install rather than over it. That leaves a
managed install untouched, and going back means deleting the directory.

Keep these limits in mind:

- **Not a release channel.** `rozi update` and the install scripts only select signed, `v`-tagged
  releases. Nothing moves a stable install onto a nightly, and a nightly installed by hand is not a
  managed install.
- **Not signed.** Nightlies have no signed release manifest. The `.sha256` files beside the archives
  come from the same place as the archives, so they detect corruption only. Each nightly does carry
  a build provenance attestation, signed by GitHub rather than by rozi's release key. It confirms
  the file came from this repository's nightly workflow, but not that the commit was reviewed:

  ```bash
  gh attestation verify rozi-nightly-x86_64-unknown-linux-gnu.tar.gz --repo tui-lipan/rozi
  ```

- **Not kept.** Each night's build replaces the previous one, and the tag moves with it. Keep a copy
  if you need to return to a particular nightly.

## Download checks

Three separate mechanisms check a rozi download, and each answers a different question.

**Install scripts** require HTTPS, validate archive paths and sizes, and compare the archive with its
published checksum. That checksum comes from the same release location as the archive, so it
detects corruption only: anyone who could replace the archive could replace the checksum too.

**The managed updater** verifies signed release metadata before it activates a downloaded version.
Each release manifest is signed with Ed25519, and the public key is compiled into every rozi binary,
so `rozi update` accepts only archives whose hashes appear in a manifest signed by that key.

This signature is checked when rozi installs or updates, not when it runs. A binary that was never
signed, such as one you built, a distribution package, or a nightly, runs normally without
warnings. The signature only decides whether the managed updater replaces your install with a
download.

**Build provenance attestations** answer whether a file came from this repository's workflow. Every
release and nightly publishes a GitHub artifact attestation: a Sigstore signature over the archive's digest, tied to the workflow that built it and
recorded in a public transparency log. GitHub signs it, not rozi's release key, and you can check it
before running anything:

```bash
gh attestation verify rozi-0.1.0-x86_64-unknown-linux-gnu.tar.gz --repo tui-lipan/rozi
```

This matters most for a first install, because the install scripts run the downloaded binary before
any signed manifest is checked. Verifying the archive yourself first closes that gap. Later updates
are already covered by the signed manifest.

To check a signed release the way the updater does, use the `relswap` release tool at the version
pinned by `Cargo.lock` (see [Release process](../dev/release-process.md#prerequisites) for the install
command):

```bash
gh release download v0.1.0 --dir rozi-check
relswap verify \
  --name rozi \
  --manifest rozi-check/rozi-release.json \
  --signatures rozi-check/rozi-release.signatures.json \
  --keys release-keys.json \
  --artifacts-dir rozi-check
```

A signed manifest also has an expiry date, and clients refuse one that has lapsed. A scheduled
workflow watches the published release's remaining validity and fails well before that happens; see
[Release process](../dev/release-process.md#release-health).
