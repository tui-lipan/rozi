# Extensions

An extension adds features to `rozi` without changing `rozi` itself: commands, background services,
link handlers, context menu rows, sidebar tabs, coding-agent definitions, and suggested keybindings. This page covers
finding, installing, and managing extensions. Browse public ones in the
[Extension gallery](extension-gallery.md); to make your own, see
[Write an extension](writing-extensions.md).

An extension is a directory containing an `extension.toml` manifest and, usually, the programs that
manifest launches. Those programs talk to `rozi` through the same
[`rozi` control commands](control.md) that scripts use.

**Extensions are trusted programs, not sandboxed ones.** An extension's programs run as you, with
your user account's permissions: they can read and change your files, use your credentials, reach
the network, and start other programs. Installing an extension is equivalent to installing any
other software from that source.

`rozi` does limit which `rozi` requests an extension may make. A
[placed](writing-extensions.md#run-on-the-session-host) process can only act on panes in its own
session or host, and it cannot run other actions or read the whole client. Those limits apply only
to what it asks `rozi` to do. It still runs as you on its host, with your account's access there.

The catalog installation report, the install prompt, and `rozi extensions install` all repeat
this.

## Review an extension before installing

Before installing an extension:

1. Get the source into a temporary or project directory.
2. Review `extension.toml` and every executable it references.
3. Check its direct dependencies and any network access.
4. Validate the unpacked directory:

   ```sh
   rozi extensions check ./rozi-git-tools
   ```

Validation checks the manifest, API version, IDs, launch declarations, environment, and executable
paths. It does not make untrusted code safe.

`rozi` never loads extensions from a project-local directory such as `.rozi/extensions`, so opening
a checkout does not run its code.

## Open links through an extension

An extension may supply link handlers that take effect when it loads. The
[terminal-browser extension](https://github.com/tui-lipan/rozi-terminal-browser) opens HTTP and HTTPS
links in a browser pane and can reuse browsers in the current session. Install it through the CLI
or the extension install prompt; no link-handler configuration is required.

`Ctrl`-clicks and uppercase hint labels use the same handlers. Your explicit
[`[[links.handlers]]`](configuration.md#links-handlers) take precedence. Disabling or removing an
extension removes its handlers along with its commands. The extension report lists its schemes
and command IDs so you can review which links it handles before installation.

## Discover public extensions

Open **Extensions…** from the command palette and switch to **Available** to browse the public
catalog. **All** opens by default and includes both available and installed extensions.
When there’s room, each tab shows the highlighted extension’s description below the list.

The [public index](https://github.com/tui-lipan/rozi-extension-index) lists GitHub repositories with
the `rozi-extension` topic at an exact commit. A shield beside the name (✓ with Nerd Fonts off)
marks extensions maintained by the rozi author. The report spells out who maintains the extension.

1. Press `Enter` on a row to open its installation report. Check the description and compatibility,
   then review **Trust** for the maintainer status and the warning about running without a sandbox.
   **Source** shows the repository and commit. **Contributions** lists what the extension adds.
2. Optionally press `Ctrl+L` to open the repository in your browser at that exact commit. This is
   the source `rozi` installs, even if the default branch has moved since the index was built.
3. Press `Enter` again to install that commit.

`rozi` validates the complete extension before moving it into its private data directory. While it
installs, a small progress card with a spinner, the extension, and the commit sits over the report,
which stays open beneath it. When installation finishes, closing the report takes you to the
extension in **Installed**. You can close the report while installation is in progress, and
`rozi` still loads the extension and reports the result.

`rozi` fetches the index in the background when **Extensions…** opens, so the manager stays
responsive while the request runs or when you are offline. It keeps the last fetched index in its
cache directory and lists it immediately. A cached index up to ten minutes old is used as is; an
older one is refreshed in the background, and a spinner above the hints shows the fetch. If a fetch
fails, the listed entries stay and a row reports the failure. `Ctrl+R` on this tab always refetches.

To list your own extension, see [Publish to Discover](writing-extensions.md#publish-to-discover).

## Install an extension

Install a reviewed local directory, HTTPS Git remote, or SSH Git remote:

```sh
rozi extensions install ./rozi-git-tools
rozi extensions install https://github.com/user/rozi-git-tools.git
rozi extensions install git@github.com:user/rozi-git-tools.git
```

Running clients reload automatically when an extension is installed.

`rozi` validates the extension before installing it. It copies a local directory and clones a Git
repository into its own storage. In both cases it:

- uses the manifest ID as the installation name;
- refuses to overwrite an existing installation or a conflicting ID;
- removes the ID from the disabled list.

A Git installation remembers its remote and installed commit, which
[`rozi extensions update`](#update-an-extension) uses later. Installing never enables background
updates. When installation completes, the report summarizes the extension's
[navigation targets](writing-extensions.md#navigation-targets) and whether each
[suggested keybinding](writing-extensions.md#suggested-keybindings) is active, conflicting, or suppressed.

The installation directory is private `rozi` data; you never need to create or edit it. `rozi` also
never installs editor plugins or other external integrations on an extension's behalf.

To develop an extension, link your checkout instead of copying it:

```sh
rozi extensions install --link ./rozi-git-tools
```

`rozi` stores only a symlink to a linked extension, and the checkout stays yours. Changes in the
checkout take effect after an extension reload.

## Manage installed extensions

The **Installed** tab groups your extensions by status. `Tab`, `Shift+Tab`, `←`, and `→` switch
tabs, and typing filters the active tab.

On the **Installed** tab:

| Key | Action |
| --- | --- |
| `Enter` | Enable or disable the selected extension |
| `Ctrl+D` | Open the full report |
| `Ctrl+I` | Open the install prompt |
| `Ctrl+U` | Apply the selected extension's update, or check every Git-managed extension for one |
| `Ctrl+Y` | Update every extension with a known update (shown when there is more than one) |
| `Ctrl+R` | Rescan extension manifests |
| `Ctrl+O` | Open `extension.toml` |
| `Ctrl+K` | Remove the installation (press twice) |

The report starts with the extension's description when available, followed by its status, version
and update information. Scroll down for technical details, environment variables and launch commands.

Press `Ctrl+Y` to copy the full diagnostics, `Ctrl+O` to open `extension.toml`, or `Ctrl+L` to open
the homepage if the manifest declares one. `Ctrl+U` updates a Git-managed installation. Pressing
`Ctrl+K` twice removes the installation and returns to the list. The report is read-only and wraps
long command, path, and diagnostic lines.

Rows show where an extension came from: a linked checkout shows `linked`, and a Git installation
with an update shows both versions, such as `0.2.1 → 0.2.2 · git`.

The install prompt accepts the same local paths and Git HTTPS or SSH URLs as
`rozi extensions install <SOURCE>`, and shows the same progress card over the prompt. A finished
installation opens **Installed** on the new row. Use the CLI's `--link` option when the checkout
must stay yours.

Scripts and other tools can read the same information from the CLI:

```sh
rozi extensions list
rozi extensions list --verbose
rozi extensions list --json
rozi extensions check ./git-tools --json
```

The list includes loaded, disabled, invalid, incompatible, and duplicate extensions. `--verbose`
adds installation paths; public command, service, agent, and sidebar tab IDs; navigation targets;
resolved executables; and validation errors.

## Deploy to a session

A session server keeps its own copy of an extension when you deploy one to it. The copy belongs to
the session: it stays after the last UI detaches, survives the session restarting or being
resurrected, and is deleted only when the session itself is deleted. Restarting a session, and
`rozi sessions new <NAME>` over a stopped one, start fresh panes and keep its deployments.
`rozi sessions kill <NAME>` deletes them.

```sh
rozi extensions deploy git-tools --session work
rozi extensions status --session work
rozi extensions undeploy git-tools --session work
```

`deploy` reads the installed extension this `rozi` validated, so the session receives the files you
have, not whatever another `rozi` has loaded. It refuses an invalid or incompatible extension, and
an ID that more than one installation declares. A copy that does not match the bundle it was sent
as, or whose manifest names a different extension, is refused. `status --session` lists each
deployment with its digest, generation, file count, and the state and process ID of each session
service. It compares each deployment with the local installed copy and reports `matches`, `differs`,
`not-installed`, or `unavailable`, which means the local files could not be read or more than one
installation declares the ID. A deployment whose files fail verification stays unavailable until you
redeploy it. `undeploy` removes the record and the files unless another deployment uses the same
files.

Deployments belong to one named session, so `--session` is required; there is no default session to
deploy to. Temporary sessions and read-only clients cannot change deployments. Attaching a UI
does not update deployed files. Add `--remote <TARGET>` to deploy to a session on another machine
over SSH, using the same targets as [`rozi --remote`](remote.md). Without `--session`,
`rozi extensions status` reports where this client runs
[placed extension processes](writing-extensions.md#run-on-the-session-host).

Deployed files are trusted executable code on the session's host. The deployment store is private
to that host's user. Every file in the extension directory is transferred, including manifest
settings, so keep credentials outside the extension directory. Configure secrets on the host and
read them from the host's credential provider or private files.

## Disable or remove an extension

Press `Enter` on a loaded extension in **Extensions…** to disable it, and again to enable it. `rozi`
writes the ID to `config.toml`, reloads extension contributions, and keeps the overlay open. You can
also edit the list yourself:

```toml
[extensions]
disabled = ["git-tools"]
```

When the config is saved, `rozi` removes the extension's commands, agents, sidebar tabs, and
navigation targets, stops its services, and closes any pickers, activity rows, and event
subscriptions it opened. Its sidebar tab placement is remembered, so re-enabling it puts the tab
back where you had it.

To remove an installation, press `Ctrl+K` twice in **Extensions…**, or use the CLI with the
manifest ID:

```sh
rozi extensions remove git-tools
```

Removal deletes a copied extension or a `rozi`-owned Git clone. For a linked extension, it deletes
only the symlink, never the checkout it points to. Running clients reload automatically.

Removal also deletes the extension's output logs. It keeps the files the extension saved in its
[state directory](writing-extensions.md#keep-state), so reinstalling it picks up where it left
off. To delete them too:

```sh
rozi extensions remove git-tools --purge
```

`--purge` deletes the state on the machine where you run it. An extension that ran placed
contributions on a remote host keeps its state there; run the command on that host to delete it.
`--purge` also deletes the state of an extension that is no longer installed.

## See why an extension failed

When an extension's command or service fails, the notification ends with the command to run. It
prints what the extension's processes wrote on this machine:

```sh
rozi extensions logs git-tools
rozi extensions logs git-tools --unit service.watch --lines 200
```

Without `--unit`, it prints the last 50 lines of each of the extension's logs; `--lines` changes
how many. A process placed on a remote host logs there, so run the command on that host. The
[extension author guide](writing-extensions.md#read-an-extensions-logs) lists what each log holds.

## Bind a key to an extension command

An extension command's public ID is `<extension-id>.<command-id>`. Bind it in `[keys]` like any
other action:

```toml
[keys]
"git-tools.branches" = "ctrl-a b"
```

A binding may name an extension that is not loaded. It becomes active when that extension loads and
inactive while it is disabled or absent, and `rozi` warns that the binding is preserved but
inactive. See [Keybindings](keybindings.md) for key notation.

## Update an extension

`rozi` never updates extensions automatically. Update one Git-managed installation, or all of them,
explicitly:

```sh
rozi extensions update git-tools
rozi extensions update --all
rozi extensions list --verbose
```

`--all` updates each Git-managed installation in turn, including one whose manifest is missing or
invalid. One that fails does not stop the rest, and the command exits with an error after
reporting every failure. An installation whose source metadata cannot be read is reported the
same way.

Running clients reload automatically after an update and restart the extension's services, so they run the new files.

The update clones the recorded remote into a staging area, validates it, and replaces the old
checkout only if the new version is valid. It refuses to replace a checkout with local changes.
Copied local extensions and linked checkouts cannot be updated this way.

**Extensions…** checks Git remotes in the background when it opens and when `Ctrl+R` reloads the
**Installed** tab. Enabling, configuring, or installing an extension keeps the results already
found and checks only installations that have none yet. A muted spinner beside a row's version
shows its check running. On the **Installed** tab, `↑2` means two extensions have updates available.
An outdated row shows `installed → latest`, using the version from the remote `extension.toml`, or a
short commit hash when the remote changed without changing its version. The report shows the
update result beside the installed version, or an error below it if the check failed.

On a row with a known update, `Ctrl+U` runs the same update as the CLI. On any other row,
`Ctrl+U` checks every Git-managed installation's remote again. When more than one update is known,
`Ctrl+Y` updates them all in turn and reloads once at the end. You can also run
`rozi extensions update --all`. Closing **Extensions** does not stop an update. Opening it again
shows the rows that are still updating, and another update or a removal waits until that run
finishes. Changes to linked checkouts still take an explicit `reload-extensions`, because `rozi`
does not watch individual files inside checkouts.
