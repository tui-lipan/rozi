# Remote sessions

`--remote` runs your sessions on another machine over SSH while the rozi window stays on your own
computer. The shells and programs in the panes run on the remote host; the theme, keybindings,
overlays, and clipboard stay local. This page covers connecting, managing hosts, SSH setup,
installing rozi on the host, and what happens when a connection drops.

Inside a remote pane, `rozi context` and `rozi --here` target that pane's session on the remote
host. A split or other layout change from there reaches your local window, which makes it as if
you had asked (see [Control CLI](control.md#layout-changes-while-a-client-holds-control)). Input
locks do not cross SSH: unlock input, or `--here` returns `unsupported` for a send or prompt. See
[caller context](control.md#verify-caller-context).

## Connect

```bash
rozi --remote workbox
rozi --remote workbox dev
rozi --remote ssh://user@host:2222
rozi --remote workbox sessions attach dev
rozi --remote workbox sessions new review
rozi sessions new scratch --detach --remote workbox
rozi sessions list --remote workbox
rozi sessions restart dev --remote workbox
rozi sessions upgrade dev --remote workbox
rozi sessions kill dev --remote workbox
```

Session commands behave as they do locally: a named target attaches to its running session or
launches the profile of the same name. See
[Sessions](sessions.md#open-a-session-from-the-command-line). The `rozi worktrees` commands also
accept `--remote`; see [Worktrees on a remote host](worktrees.md#worktrees-on-a-remote-host).

A bare `rozi --remote workbox` names no session, so `[session] startup` decides what happens, applied
on `workbox`. Under the default, `picker`, rozi connects, lists the host's sessions, and creates
nothing. See [Choose startup behavior](sessions.md#choose-startup-behavior) for the other values.

rozi supports Linux, macOS, and Windows as both client and remote host. The local machine needs
`ssh` on `PATH`; installing rozi automatically onto a Windows host also needs `scp`. rozi downloads
and verifies release files itself, so installing does not need `curl`, `tar`, or `unzip`.

rozi remembers each host it reaches, so you type an address once. Use
[`[remote.hosts.*]`](#configure-aliases-and-defaults) for a host that needs more settings, such as an
identity file, extra `ssh` arguments, or a fixed binary path.

## Connect from inside rozi

Open **Sessions** (`Ctrl+B`, then `s`), type a host, and press `Enter`:

```text
╭Sessions───────────────────────────────────────────────╮
│ work                                              4/4 │
├───────────────────────────────────────────────────────┤
│ Local   workbox   All   Hosts                         │
│                                                       │
│ ○ workspace-notes                              1 pane │
│ ● workbox                                  2 sessions │
│ ○ worklab                                  SSH config │
│ ○ Connect to `work`                                   │
```

A search lists matching sessions first, then hosts you have used, hosts named in `~/.ssh/config`, and
the address you typed. An address can be an alias, `user@host`, `host:2222`, `ssh://user@host:2222`,
or a pasted `ssh -p 2222 user@host`. Other `ssh` options are refused by name: put them in
`~/.ssh/config`, which rozi's connections use.

`Enter` opens the host's own tab and connects it. The tab shows how far the connection is
(`Connecting…`, `Looking for rozi…`, `Listing sessions…`), then lists the host's sessions with the
one you last used there selected. Press `Enter` again to attach to it, or to start a temporary shell
when the host has no sessions. Opening a host never attaches to a session or starts one by itself.

`Esc` while a host is connecting stops the attempt and goes back to your search. Hosts connect
independently: you can open another one, or work in a session, while the first is still connecting.

A host you typed is saved when rozi first reaches it. Until then it is listed only until rozi exits,
so you can retry or correct it.

`rozi --remote <host>` opens Sessions on the host's tab in the same way.

## Manage hosts

The **Hosts** tab in Sessions lists every host rozi knows: configured hosts, hosts you added or
recently used, hosts remembered for reconnecting, and hosts with a live attachment. Press `Ctrl+R` in
Sessions to go there. Opening it does not contact any machine.

| Key | Hosts |
| --- | --- |
| `Enter` | Open the selected host's tab, connecting it first if needed |
| `Ctrl+N` | Add a host |
| `Ctrl+E` | Edit the selected host |
| `Ctrl+R` | Reconnect a connected host and refresh its sessions |
| `Ctrl+K` twice | Forget the selected host |
| `Ctrl+X` | Disconnect the selected host, or stop connecting to it |

`Ctrl+E`, `Ctrl+K`, and `Ctrl+X` also work on a host found by a search, and on a host's own tab while
it lists no sessions. The [Sessions picker](sessions.md#use-the-session-picker) covers creating,
switching, restarting, and killing sessions.

### Add a host

Typing the host in a search is usually enough. To save one with its login and port spelled out,
press `Ctrl+N` on the **Hosts** tab. The form has the same three fields as the host editor:

```text
› Host       adam@10.0.0.5
  Username   adam
  Port       22
```

Typing a login in the host field, as in `adam@10.0.0.5` or `ssh://adam@workbox:2222`, fills in
**Username** and makes it read-only. Delete the `user@` part to edit **Username** again. Leave
**Username** empty to use the login from `~/.ssh/config`.

Click a field or use `Tab` and `Shift+Tab` to move between fields. Press `Enter` to save or `Esc` to cancel.

rozi saves a host added here before it tries to connect, and keeps it whether or not the connection
succeeds. rozi never stores passwords; OpenSSH asks for one when needed.

Added hosts are saved to `saved-hosts` in the state directory, which only you can read. If saving
fails, the host is still usable until rozi exits, and a warning explains why.

### When a connection fails

The host stays listed with a short reason, on its own tab and in **Hosts**:

```text
!  workbox                                       SSH login rejected
```

If you have moved on to something else, a toast reports the failure. The reason stays until the host
connects or you retry, edit, or forget it. `Enter` retries, `Ctrl+E` edits the host, and `Ctrl+K`
twice forgets it. See
[Troubleshooting](#troubleshooting) for what each message means.

### Edit or forget a host

`Ctrl+E` opens the host editor with the saved host, username, and port. Saving updates the entry in
place. From the host's own tab it then connects the corrected host; from a list it does not. For aliases, keys, SSH agents, `ProxyJump`, and
other advanced options, use `~/.ssh/config`.

`Ctrl+K` twice forgets a host you added or one rozi remembers from a past connection. Forgetting
also removes the host's cached session list. Some hosts cannot be forgotten here:

- A configured host stays as long as it is in the configuration.
- A host known only through a live attachment disappears when that attachment ends.
- A host with a live or connecting attachment must be disconnected first.

## Work on a host without a session

Opening a host scopes the launcher to that machine. Opening it never creates or attaches a session,
and `[session] startup` does not run again. A client can stay scoped to a host while holding no
session there:

```text
╭─REMOTE · workbox──────────────────────────╮
│ Enter / Ctrl+B Enter  shell on workbox    │
│ Ctrl+B s              pick a session      │
│ Ctrl+B q / Ctrl+B d   leave               │
╰───────────────────────────────────────────╯
```

This is a normal state, not an error, and it does not mean an SSH connection is open. `Enter`
starts a temporary shell on `workbox`. You land here after `rozi --remote workbox` under
`startup = "picker"` once you dismiss the picker, and when you close **Sessions** on the **workbox**
tab with nothing attached.

Closing Sessions keeps the scope. To leave the host, press `Ctrl+X` on its Sessions tab;
it is available whenever this client is tied to that host, including by scope alone.

**Sessions** opened from this state starts on the host's tab, so its `Ctrl+N` and `Ctrl+T` create
sessions on that host; switch to **Local** for this machine. See
[Scope](sessions.md#scope-where-an-action-happens) and
[The sessionless launcher](sessions.md#the-sessionless-launcher).

## Set up SSH authentication

rozi uses your OpenSSH configuration, keys, agent, `known_hosts`, jump hosts, and other SSH policy.
It never stores passwords, and adds a key to a host only when you [ask it to](#log-in-with-a-key-instead-of-a-password).

By default, rozi asks for host-key approval, passwords, and key passphrases when needed. For regular
use, load a key into your SSH agent or set an identity file:

```toml
[remote.hosts.workbox]
host = "workbox.example.com"
user = "dev"
identity_file = "~/.ssh/id_ed25519"
```

Set `[remote] batch_mode = true` to refuse SSH prompts. Unattended command-line runs always use
batch mode, so their authentication must complete without a prompt.

Test authentication directly when setup fails:

```bash
ssh workbox
```

### Log in with a key instead of a password

rozi cannot reconnect to a password host by itself, because nobody is there to type the password.
When you connect to one from Sessions or the sidebar, or with a `rozi --remote <host>` that opens
Sessions, rozi offers to use an SSH key next time:

```text
╭Use an SSH key next time?─────────────────────────────────╮
│ Host      dev@workbox.example.com                        │
│ Key       ~/.ssh/id_ed25519                              │
│ Added to  ~/.ssh/authorized_keys on the host             │
│                                                          │
│                       Never      Not now      Use key    │
╰──────────────────────────────────────────────────────────╯
```

`Use key` adds your public key to the host, as `ssh-copy-id` does, then logs in once with it to check
that it works. It cannot check a key whose passphrase it would have to ask for. The dialog shows each
step and closes by itself once the login works; if a step fails, it stays and says why. `Run in
background` or `Esc` puts it away without stopping the work, and a notification reports the result.

Nothing changes until you choose `Use key`. `Not now` asks again the next time rozi starts, and `Never` stops asking about
that host until you forget it. To undo `Never` for a host in your rozi configuration, remove its line
from `key-login-declined` in the state directory.

rozi picks a key that `ssh` already uses for the host, preferring one that needs no passphrase or is
loaded in your SSH agent. If you have none, it offers to create `~/.ssh/id_ed25519` without a
passphrase, and the dialog says so. Anyone who can read that file can log in to the host, so create a
key with a passphrase yourself if you need one.

rozi makes no offer when the host also asks for a one-time code, when your SSH configuration turns
key login off, or for Windows hosts.

### Prompts inside the UI

A running rozi client shows SSH prompts in a dialog by default:

- A password or key passphrase is masked and never shown.
- A host-key question shows OpenSSH's wording as is and has a text field, because OpenSSH accepts
  the fingerprint itself as an answer as well as `yes` and `no`. What you type is not masked. The
  full fingerprint is repeated on its own line below the question so you can compare it without a
  line break in the middle.
- Any other yes-or-no question from SSH offers `Yes` and `No`. `←` and `→` move between them, and
  `Enter` or a click chooses one.
- A rejected password is reported on the prompt when SSH asks again.
- `Esc` cancels the connection attempt.
- A prompt left unanswered for five minutes fails its connection and closes.

The dialog needs OpenSSH 8.4 or newer on your machine, and it replaces a desktop `SSH_ASKPASS`
program for rozi's own connections. With an older OpenSSH, rozi cannot show prompts, so load a key
into your agent, or connect once with `ssh <HOST>` to accept its host key.

Interactive command-line runs keep SSH's ordinary terminal prompt: `rozi sessions list --remote`,
`rozi sessions new --detach --remote`, `rozi sessions kill --remote`, and any launch that goes
straight to a session on the host, which connects before the UI opens. So does every
`rozi --remote` launch with an OpenSSH older than 8.4.

The dialog shows only the question itself. If the host prints instructions first, such as a numbered
list of second factors, run `rozi sessions list --remote <HOST>` in a terminal to see them. Except on
a Windows client, the connection it opens is then shared with the UI.

## Configure aliases and defaults

`--remote` accepts an SSH config alias, a bare hostname, or an `ssh://[user@]host[:port]` URL.

```toml
[remote]
default_host = "workbox"
install = "prompt"

[remote.hosts.workbox]
host = "workbox.example.com"
user = "dev"
port = 2222
identity_file = "~/.ssh/id_ed25519"
ssh_args = ["-J", "bastion"]

[remote.hosts.staging]
host = "staging.example.com"
```

With `default_host` set, `rozi --remote` with no host uses that target. The default host's entry
also supplies `user`, `port`, `identity_file`, `ssh_args`, and `binary_path` to other aliases that
do not set them. A value set on the alias wins, and a non-empty `ssh_args` list on the alias
replaces the inherited list.

For an `ssh://` URL, the user and port in the URL win. Other settings come from a host entry with
the same hostname, then from the default host's entry.

Use `binary_path` when rozi is already installed at a fixed path on the host:

```toml
[remote.hosts.workbox]
binary_path = "/opt/rozi/bin/rozi"
```

## Shared SSH connections

Opening a host runs several SSH commands in a row. On Linux and macOS, they share one connection,
so you authenticate once per host: a password host asks for the password a single time, and later
commands skip the handshake.

rozi manages this connection itself, so its own `ControlMaster` and `ControlPath` settings take
the place of yours for rozi's commands. The connection is shared by every rozi window on your
machine, and closes about a minute after the last command using it finishes.

Port forwards and a `RemoteCommand` in your SSH configuration belong to your own logins, so rozi's
commands leave them out. To open a forward over rozi's connection, add it to the host's `ssh_args`.

Windows clients do not share SSH connections and authenticate for each command.

For a day after finding rozi on a host, rozi uses it without searching again. If it moved, or the day
is over, the next connection searches once more. `Ctrl+R` on a connected
host in the **Hosts** tab searches at once.

## Choose an install policy

Before connecting, rozi checks the host for a compatible rozi binary, whether you open the host
inside rozi or start with `rozi --remote <host>`. When rozi needs to install one, a dialog shows
the host, the install location as the host resolves it (your home directory shown as `~`), and the
version, with `Install` and `Cancel`; `Esc` also cancels.

The dialog then shows each step and how much is copied, and closes itself once rozi runs on the
host. If the install fails, it stays open with the reason. `Run in background` or `Esc` closes it and
the install goes on: the host's row shows a spinner and `Installing…`, and a toast tells you if it
fails. The connection continues after installation.

| `[remote] install` | TUI connection or interactive terminal | Non-interactive run |
| --- | --- | --- |
| `prompt` | Ask before installing. This is the default. | Fail without changing the host. |
| `always` | Install when needed without asking. | Fail without changing the host. |
| `never` | Fail when no compatible binary is found. | Fail without changing the host. |

Background discovery and monitoring never install anything; installation happens only when you
connect to a host or session. Set `install = "never"` or pin `binary_path` if installing on the
host is not acceptable.

### Where rozi looks for an existing binary

On POSIX hosts, rozi checks `PATH` and common install locations: `~/.local/bin`, `~/.cargo/bin`,
`~/bin`, `~/.nix-profile/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, and `/usr/bin`. On Windows
hosts, it checks `PATH`, `%USERPROFILE%\.local\bin`, and `%USERPROFILE%\.cargo\bin`. After these,
it checks its own managed install directory. Listing, attaching, monitoring, and killing sessions
all use the path found, so the host's non-interactive SSH `PATH` does not need these directories.
Use `binary_path` for an installation anywhere else.

### Where rozi installs

When the host has more than one compatible rozi, a new session uses the one matching the client's
exact version, then the newest release. Automatic installation never replaces a rozi you installed
yourself. It installs a copy matching the client's exact version, so several client versions can
coexist:

| Host | Install path |
| --- | --- |
| POSIX, `XDG_DATA_HOME` set to an absolute path | `$XDG_DATA_HOME/rozi/remote/<version>/rozi` |
| POSIX, otherwise | `$HOME/.local/share/rozi/remote/<version>/rozi` |
| Windows | `%LOCALAPPDATA%\rozi\remote\versions\<version>\rozi.exe` |
| Windows, `LOCALAPPDATA` unavailable | `%USERPROFILE%\.local\share\rozi\remote\versions\<version>\rozi.exe` |

When the client and host run the same platform, rozi can copy its own executable. Otherwise, it
downloads the signed release manifest and the matching archive for the client's version and the
host's platform. The manifest is verified against a signing key built into rozi and checked for
expiry, and it is used to verify the archive and binary. A release server or
`ROZI_RELEASE_BASE_URL` mirror is only a download location; it cannot sign releases.

rozi checks that the new binary runs before it moves it into place. A failed install leaves any
existing one untouched.

For development or CI:

- `ROZI_REMOTE_BINARY` uploads a specific local binary. It overrides `[remote] install`, including
  `install = "never"`, and uploads without asking.
- `ROZI_RELEASE_BASE_URL` points to an HTTPS directory containing the version's
  `rozi-release.json`, `rozi-release.signatures.json`, and release archives.

### Version compatibility

Your rozi and the rozi on the host do not have to be the same release. Releases that share a
session protocol generation work with each other in both directions: an updated client attaches to
a session the host started on an older release, and a host updated first still serves an older
client. A feature the other end does not have yet is shown but disabled, with the release it
needs, and everything else keeps working. Updating the client alone never restarts remote
sessions.

A release that starts a new generation says so in its release notes, and its update notice tells
you which running sessions it affects. A session on an older generation keeps running on the old
release but refuses an attach from the new one. Restart it on the host's current rozi with
`rozi sessions upgrade <NAME> --remote <HOST>`, which reopens it from its snapshot.

To move a session from an older release to the host's current one at any time, run
`rozi sessions upgrade <NAME> --remote <HOST>`. The programs running in its panes end; its layout
and terminal history come back as [resurrection](sessions.md#resurrection) restores them.

## Understand the client and server boundary

| Local client | Remote server |
| --- | --- |
| Theme, keybindings, overlays, and sidebar UI | Terminals and pane processes |
| Copy, search, and hint interfaces | Shared layout authority |
| Local control socket | Session discovery and resurrection |
| Hooks and desktop notifications | Pane working directories |
| Local clipboard access | Agent definitions and agent detection |
| File-tree rendering | Remote directory and Git data |

The remote host chooses the shell. Your local `[shell]` settings and shell integration files are not
sent to it. A remote shell that emits OSC 7 still reports its current directory; without it,
directory tracking may stay at the pane's starting directory.

A session or extension that rozi starts on the host gets your login environment there, such as the
`PATH` your shell files set up, rather than the shorter one SSH gives a command. rozi reads it by
running your login shell once, with `ROZI_RESOLVING_ENVIRONMENT=1` set so your files can skip slow
or interactive steps. If they take longer than five seconds, the session keeps the SSH environment.

While attached remotely, the Files and Git sidebar tabs read the remote filesystem. Git change
markers need `git` on the remote host's `PATH`. File search covers only directories already
expanded in the tree.

Hooks run locally and receive `ROZI_REMOTE_HOST`. The control socket also stays local.

Extension commands, services, and sidebar tabs run on your client by default, and a command that
runs there starts in `rozi`'s own directory rather than the remote pane's. An extension can
[place](writing-extensions.md#run-on-the-session-host) a contribution on the session's host instead: rozi
then runs it on the remote machine, over a separate SSH connection, from a copy of the extension's
files, and relays its requests back to your client. `rozi extensions status` shows what runs where.
`rozi sessions list --remote`, `rozi sessions restart --remote`, `rozi sessions upgrade --remote`,
`rozi sessions kill --remote`, and `rozi worktrees --remote` each run
as a separate SSH command. Quote `~` in their paths so your local shell does not expand it.

A new remote pane has `SSH_CONNECTION` set to your current connection. On a Linux host with a systemd user session, it also gets
the desktop variables, such as `DISPLAY` and `WAYLAND_DISPLAY`, of the desktop running on that host,
so a window it opens appears on the host's screen rather than yours. With no running desktop, it has
none.

Clipboard reads and writes happen on the machine running the rozi window, so OSC 52 from a remote
pane can update your local clipboard when enabled. Paste images or copied files
with `Ctrl+V` or the paste command to upload them and insert remote paths. A
program that accesses a clipboard API directly still uses the remote host's
clipboard. See [Select, copy, and paste](terminal.md#select-copy-and-paste) for
file limits, retention, and the distinction from running plain `ssh` in a pane.

## Predictive local echo

If typing feels slow in a `rozi --remote` session, open **Settings › Input › Predictive echo**
and choose **Auto**. Once rozi sees the program echo what you type, it can show the next
characters immediately. The underline disappears as the host catches up. If the program
prints something else, its output replaces the prediction.

**Always** also predicts on fast connections. Both modes wait for fresh evidence after
`Enter` or a control key and skip pasted text. This applies only to your window and won't
affect a plain `ssh` command in a local pane.

Leave [`predictive_echo`](configuration.md#remote) on **Never** (the default) for sensitive
input. If a program suddenly starts hiding what you type, a prediction could briefly show it.

## Reconnection and switching

Switching to another local or remote session keeps the current one connected in the background.
Returning to it reuses its live screens.

If an SSH connection drops — including a connection that silently stopped working after sleep, a
lost network, or missed heartbeats from the session — rozi shows a reconnecting overlay and retries
in place for up to two minutes. It reuses the rozi binary it already found on the host.

- `Esc` stops waiting and opens Sessions. rozi then leaves the session offline until you reconnect
  it, with `Enter` on its row.
- These automatic retries never prompt. If the host now needs a password, passphrase, or host-key
  approval, they fail until the session goes **Offline**; a retry you start with `Enter` can then
  show the SSH dialog.
- A reconnect you start, with `Enter` on an offline session or by switching back to a session that
  lost its connection, shows any SSH prompt over the overlay. `Esc` cancels that prompt, and the
  reconnecting overlay returns.
- If the remote session no longer exists, the overlay shows **Session lost**. rozi never starts a
  replacement on its own: press `Enter` to recreate the session from the panes still on screen, or
  `Esc` to open Sessions without recreating it.
- If the host is still unreachable after two minutes, the session stays on screen as **Offline**.
  On a connected host it reconnects on its own once the host answers again. `Enter` retries right
  away and `Esc` opens Sessions.
- If the host still answers but the session's connection is down, the overlay shows **Disconnected**.

Background sessions on a connected host also reconnect once it answers again, and stay in the
background. rozi tries each session once every time the host comes back, never showing an SSH prompt.
One it could not reconnect stays marked `×` in Sessions until you open it.

A background session that ends on its host is marked `Session lost` in Sessions. Open it to recreate
it, or press `Ctrl+K` twice to remove it.

Dismissing Sessions with `Esc` while the current session is offline shows the launcher. The offline
session remains available in Sessions with its retained panes.

Named remote sessions keep running when the SSH connection drops. Temporary ones close after 45
seconds with no client attached; see
[Recover a temporary session](sessions.md#recover-a-temporary-session).

## Connected-host monitoring

Connecting a host also opens a separate channel that watches the host's sessions. It stays open
when you close the Sessions sidebar or switch to another machine. Opening a picker does not start
a connection. rozi never automatically contacts a host you haven't connected.

By default, hosts you deliberately connected reconnect when rozi starts. Their tabs and last-seen sessions appear immediately while the connections happen in the
background. rozi displays no SSH prompts and installs nothing during automatic reconnects.
Configuring a host or launching with `--remote` alone does not add it to future launches. Adding
and successfully connecting a host, opening it from Sessions, or connecting it from the
sidebar does. A failed attempt is remembered only after that host connects successfully.

Disconnect a host with `Ctrl+X` in Sessions or its sidebar close button to stop reconnecting it on
future launches. Other windows keep their own connections until you disconnect them. Set
`reconnect_on_launch = false` to leave remembered hosts disconnected at startup.

The channel keeps the host's session list current. It does not attach to sessions, receive terminal
output, or take layout control. If the host becomes unreachable, rozi keeps trying in the
background, and its last session list stays visible with rows marked `Last seen`. `Ctrl+K` twice on a `Last seen` row forgets
it without contacting the host; if the host still reports the session later, it is listed again.

Background reconnects never prompt. SSH login and host-key failures wait for you to reconnect.
If a host needs a password or host-key approval, select it in the
**Hosts** tab and reconnect with `Enter`, or `Ctrl+R` if it still shows connected; unless
`[remote] batch_mode = true`, the SSH dialog then handles the prompt.

If the host's rozi is too old to be monitored, the host shows an error until you update rozi there
and reconnect. Updating rozi on the host does not restart its running sessions.

### Agents on a machine you are not in

Monitoring also reports what the agents in each session are doing. Session rows then read:

```text
WORKBOX                                     ● Connected
  dev              2 panes · Codex working
  backend          4 panes · 2 blocked
```

Each row shows the most urgent state in the session — blocked, then working, then done — and names
the agent when only one is in that state. Idle agents are not shown. A session you are attached to
shows no summary, because the Agents tab already shows its live state.

When an agent becomes blocked or finishes, you get the same desktop notification and sound as in an
attached session, under the same `[notifications]` and `[sounds]` settings, and Do not disturb
silences them the same way. The first update after connecting only sets a baseline, so connecting
to a host whose agent has been waiting since yesterday does not notify.

Summaries contain the session, pane, and agent, its state and the reason it gave, the task a
listed session names or else its terminal title, how many runs the agent has finished, and when its
state last changed.
Terminal contents, scrollback, working directories, and layout need an attached session.

The [Agents view](sessions.md#go-to-an-agent) (`Ctrl+B`, then `a`) lists these alongside local
agents, most urgent first, placed in the project and branch the host's
[project summaries](#projects-on-a-machine-you-are-not-in) report. The sidebar's
[Agents tab](sidebar.md#agents) lists them under the checkouts they work in. `Enter` on a remote row attaches to that session and focuses the agent's
pane in one step.

### Projects on a machine you are not in

When both ends support the `project-summaries` feature, monitoring also reports which checkouts
each session works in: each checkout's root, the repository it belongs to, its branch, and which
panes and published agents work there. The sidebar's [Projects tab](sidebar.md#projects) arranges
every host's sessions by these. Working directories below a checkout's root still need an attached
session.

## Pair a phone

`rozi pair` lets the rozi app on a phone sign in to this machine without copying a key by hand:

1. Run `rozi pair` on the machine the phone should reach. Or pick **Pair a phone…** from the command
   palette, which pairs the machine that the session on screen runs on.
2. In the app, open **Hosts**, then **Add host**, and scan the code.

The phone's own public key is added to `~/.ssh/authorized_keys`, with a pairing marker and
the phone's name. You can [remove its key](#manage-paired-devices) later. A code works once and for five minutes, and stops working when you
close the dialog or `rozi pair`. Until then, whoever scans it can sign in as you, so do not share a picture of it.

An SSH server must run on the machine. rozi puts its Tailscale address in the code when it has one,
which also works away from home, and then its address in the local network. Use `--host` to name
other addresses, once for each, and `--port` for an SSH server on another port:

```bash
rozi pair --host box.example.com --port 2222
```

rozi leaves out an address where this machine's SSH server does not answer.

The code needs 35 by 18 cells, or a few more for long names. `rozi pair --link` prints the link
behind it instead.

On Windows, add **OpenSSH Server** in Settings, System, Optional features, and start its service
`sshd`. Its firewall rule may allow private networks only. The keys of an administrator go to
`%ProgramData%\ssh\administrators_authorized_keys`, as Windows' own `sshd_config` says, so Windows
asks for your permission before rozi adds one.

### When the phone rings

With notifications on, the app rings at once while no rozi window on that machine has focus. While
one has, you may see to the agent yourself, so the phone waits:

| You, after the agent stopped | It finished | It needs you, or failed |
| --- | --- | --- |
| Do nothing in rozi | Rings after 45 seconds | Rings after 30 seconds |
| Type, click, scroll or move the mouse in another pane | Rings once you have done nothing for 2 minutes | Rings after a minute |
| Focus, type into, click or scroll the agent's pane | Never rings | Never rings |

The phone is told which agents to keep quiet about, never whether or when you type. In a terminal
that does not report focus, you count as there for 2 minutes after you last did something. This
needs a rozi and an app that both support it, and a session started with that rozi.

### Manage paired devices

Choose **Paired devices…** in Commands on the host the phone signs in to. Search by name
or ID and press `Ctrl+K` twice to remove that device's key. Existing SSH connections stay open.

```sh
rozi pair list
rozi pair revoke <ID>
rozi --remote workbox pair list --format json
```

Both commands accept `--remote <HOST>` before `pair`. With `--format json` they print
the current `devices`, each with an `id` and `name`. On Windows, run the commands as
administrator for the shared administrators file. The separate `pair --list` command
lists hosts you can pair with.

Only keys added with a `rozi-device-` marker appear here. For an older pairing or a key
already present before pairing, check the host's authorized keys file and remove the phone's
line there. Any other keys that allow the same phone to sign in still work.

### Pair with another machine

`rozi --remote <HOST> pair` shows the code of another machine, so you do not have to sign in there
first. Both machines need a rozi that can pair. The phone still has to reach the other machine, or
goes through this one: in the app, open **Add host** and pick it under **Through another computer**.
The phone then connects to this machine's SSH server and from there to the other's, like `ssh -J`.
This machine passes on encrypted data and cannot read it. Its SSH server has to allow TCP forwarding,
as OpenSSH does unless `AllowTcpForwarding` is off.

`rozi pair --list` names the machines the app offers: those in rozi's configuration, those you
added in the Sessions view or connected to lately, and those in `~/.ssh/config`. rozi signs in to them without asking, so one that
needs a password or a passphrase does not work.

Scripts can use `rozi --remote <HOST> pair --link --attended`, which ends when its standard input
closes.

## Port forwarding

When you open an `http` or `https` link to `localhost`, `127.0.0.1`, `0.0.0.0`, or `::` from a
remote session pane on your client, rozi opens an SSH local port forward (`127.0.0.1`) to that
host's loopback port, keeps the same port number when free or picks an available local port
otherwise, and opens the rewritten local URL. Link handlers placed on the session host keep the
original URL without forwarding.

Forwards belong to your client for that SSH host rather than to one session, so switching sessions
keeps them running and later opens to the same host and port reuse the existing tunnel. Quitting
rozi, disconnecting from the host (`Ctrl+X`), or forgetting the host closes its forwards.

Run **Ports…** from the command palette (shown while attached to a remote session or while any
forward exists) to inspect forwards, add a forward (`Remote host`, `Remote port`, and optional
`Local port`), retry a failed forward, open a ready HTTP(S) forward in your browser, or close
forwards; see [Ports](keybindings.md#ports). You can also manage forwards from scripts or another
terminal with `rozi ports list`, `rozi ports forward <PORT>`, and `rozi ports close <PORT>`, or
configure automatic link forwarding and port selection under
[`[remote.ports]`](configuration.md#remoteports).

If rozi picks a different local port, the **Ports…** row shows the mapping. A toast gives you the
new address when the row is out of view.

## Cross-machine agent peers

Configure a peer identity and trusted peers under `[remote]` when agents on different machines need
to write back to each other with [`rozi agents ask`](agents.md#ask-another-agent):

```toml
[remote]
identity = "laptop"

[remote.peers.workstation]
remote = "workstation"
```

- **Direct SSH:** `rozi --peer workstation --session backend agents ask ...` resolves `workstation`
  through `[remote.peers.workstation].remote` and uses the normal `--remote` SSH path. Peer
  identities are resolved only from local configuration — rozi never connects to an SSH destination
  supplied by a remote sender.
- **Reverse peer bridge (behind NAT):** When `[remote] identity` is set and your rozi UI connects
  to a host listed under `[remote.peers.*]` with `bridge = true` (the default), rozi opens a
  reverse channel over that SSH connection. On the remote host it binds a private per-user endpoint
  that stays open only while your UI stays connected. Agents on the remote host can then run
  `rozi --peer laptop --session dev agents ask ...` without inbound SSH to your laptop and without
  peer config on the remote host.
- **Bridge scope:** A reverse peer bridge permits only agent discovery and `agents ask` lifecycle
  commands (`agents list`, `ask`, `await`, `request`, `cancel`, and file attachments) against your
  own bare sessions. Terminal reads, raw input, layout edits, and actions are refused, and incoming
  asks are stamped with the SSH connection's configured peer identity. Set `bridge = false` on a
  `[remote.peers.<id>]` entry to use direct SSH only.

Run **Agent peers…** from the command palette (`agent-peers`) to manage this machine's peer
identity, add or edit trusted peers, toggle reverse bridges, remove peers, and inspect live
bridge status (including incoming reverse bridges connected from other machines); see
[Agent peers](keybindings.md#agent-peers). Changes save directly to `config.toml` and reconcile
live bridges immediately.

## Disconnect from a host

`Ctrl+W` disconnects one session attachment. `Ctrl+X` disconnects this client from the whole host:

- Monitoring and its reconnect attempts stop, including on future launches.
- Every attachment to that host closes, both current and background.
- Every port forward to that host closes.
- Named sessions on the host keep running, whichever client started them.
- A temporary session this client created there and never used is closed, since nothing could
  reattach to it by name.
- A launcher scoped to that host is no longer scoped to it.

Disconnecting never kills a session, even a named session this client created. Only `Ctrl+K` kills
a session. To reconnect, use the session picker or the Sessions sidebar.

Disconnecting does not close the [shared SSH connection](#shared-ssh-connections), which another
rozi client may be using. It closes on its own about a minute after the last command using it
finishes.

## Troubleshooting

| Message | Check |
| --- | --- |
| `ssh not installed here` | Install OpenSSH on the client and check `PATH`. |
| `Unknown host name` | Check DNS, SSH config, and the host alias. |
| `Host not responding` | Check power, network, VPN, routing, and firewalls. |
| `SSH port closed` | Check `sshd`, the configured port, and port forwarding. |
| `Host unreachable` | Check the network, VPN, and routing to the host. |
| `SSH login rejected` | Check the user, key, agent, and server authorization. |
| `Host key not trusted` | Connect with `ssh` and inspect `known_hosts`. |
| `Host key changed` | The host's identity does not match the recorded key, and OpenSSH refuses to connect. Verify the new key out of band before removing the old entry. |
| `No rozi on host` | Allow installation or set `binary_path`. |
| `Install cancelled` | You declined the install prompt. Connect again and choose `Install`, or set `binary_path`. |
| `Rozi update needed` | The host's rozi does not speak this client's session protocol. Install the matching version on the host. |
| Incompatible version | The session runs on an older protocol generation. Run `rozi sessions upgrade <NAME> --remote <HOST>`. |
| `Install failed` | rozi could not be installed on the host. The install dialog gave the reason. To see it again, connect once more, or run `rozi --remote <host> sessions new <NAME>` from a shell. |
| `Connection failed` | Any other SSH failure. Run `rozi sessions list --remote <host>` from a shell to see the error. |
| Git markers missing | Install `git` on the remote host and check its `PATH`. |
| Command not found in a remote pane | Check that your login shell on the host sets `PATH` within five seconds, then restart the session. |

When a sidebar message is not enough, run `rozi sessions list --remote <host>` from a shell to see
the underlying SSH error.

See also [Troubleshooting](troubleshooting.md).

## Security

- SSH provides authentication and encryption. rozi opens no network port for sessions.
- On the remote host, sessions are reachable only by the same user, through private local
  connections.
- rozi does not forward your local environment into remote panes, so local display connections and
  configured credentials are not copied to the host.
- `ssh_args` and `binary_path` are trusted configuration. Keep `binary_path` a single token without
  shell-special characters.
- When enabled, OSC 52 lets a remote pane write to your local clipboard. Set
  `[clipboard] enable_osc52 = false` if remote programs should not have that access.
- A writable remote client has the same authority over a session as a local one; see
  [Shared sessions](shared-sessions.md#security-and-caveats).
- An extension process placed on a remote host acts on your client only through rozi, which checks
  each request against the host and session it was placed for and never lets it start a process on
  your client; see [Run on the session host](writing-extensions.md#run-on-the-session-host).
- Reverse peer bridges are opened only to hosts explicitly listed in `[remote.peers.*]` when
  `[remote] identity` is set, accept only agent-messaging commands against your own bare sessions,
  and close automatically when you disconnect the host or quit rozi.
