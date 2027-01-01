# rozi.tui-lipan.dev

The `docs/` folder is both the repository's documentation and the source for
<https://rozi.tui-lipan.dev>. Every `.md` file beside this one is a page on the
site; there is no separate copy to keep in sync.

The site is a sibling of [docs.tui-lipan.dev](https://docs.tui-lipan.dev) and
shares its VitePress theme structure. Only the palette differs — see the header
comment in `theme/style.css`.

## Develop

```bash
cd docs
npm install
npm run docs:dev
```

Requires Node.js 22+.

## Build

```bash
npm run docs:build     # output: docs/.vitepress/dist
npm run docs:preview
```

The build fails on dead links. That check is worth keeping: it is what catches a
page renamed out from under a cross-reference.

## Layout

| Path | What it is |
|------|------------|
| `config.ts` | Site metadata, sidebar, search |
| `repoLinks.ts` | Rewrites links that leave `docs/` into GitHub URLs (see below) |
| `theme/style.css` | Doc-page theme; palette derived from the app icon |
| `theme/landing.css` | Landing page chrome |
| `theme/Layout.vue` | Sends `/` to the landing and `/extension-gallery` to the gallery page, everything else to the default doc layout plus `.doc-bg` |
| `theme/Landing.vue` | The landing page |
| `theme/ExtensionsPage.vue` | The extension gallery in the landing's chrome; its text comes from `extension-gallery.md` |
| `theme/SiteTop.vue`, `theme/SiteFooter.vue` | The topbar and footer those two pages share |
| `theme/InstallTabs.vue` | The hero's tabbed install box — see below |
| `theme/ConfigTabs.vue` | The landing's tabbed `config.toml` samples — see below |
| `theme/SnipTabs.vue` | The tabbed code panel `ConfigTabs` and the scripting samples share |
| `theme/PaneLab.vue` | "First five minutes": the starter keys beside a small rozi that answers them. Focus it and press `Ctrl+B` then a key, or the key with `Alt`, or click a row; until the visitor touches it, it plays the keys itself. It models only what the list names, the way Dwindle, workspaces, and detach behave |
| `theme/AgentTalk.vue` | "Agents ask agents": two agents in two panes, one asking the other for a review, played while on screen. Its command, request text, states, and title marks are rozi's real ones |
| `theme/HostsCompare.vue` | "Bring your own terminal, or don't": `rozi` in a terminal beside `rozi-desktop`, as a two-column band with a code panel and the key-table style. Its measured numbers and how they were taken are in the comment above `FACTS` and in the footnote; it also holds the page's easter eggs. Its cards set the page's front end, and each column ends on a button that scrolls to the hero's install box (`installMode.ts`) |
| `theme/installMode.ts` | Which front end the page shows, `cli` or `app`. The hero's toggle, the galleries' switches, and the `HostsCompare` cards all read and set it — see below |
| `theme/FrontSwitch.vue` | The small Terminal / Desktop switch in a gallery's title bar, where the badge would be |
| `theme/HeroInstall.vue` | The hero's install box: a Terminal / Desktop app toggle over `InstallTabs` and `DesktopDownload`, stacked in one `.rz-swap` cell |
| `theme/DesktopDownload.vue` | The rozi-desktop download box, in the hero and on the installation page: a tab per build, preselected for the visitor's system. Direct links come from the release's file list at runtime, so they follow the `-unsigned` suffix; without it they open the release page |
| `theme/DriftMarks.vue` | Small marks drifting in the landing's side margins on wide screens; they shy away from the pointer, and a click sends one spinning off. Any that would touch the hero recording or a large background mark is hidden |
| `theme/logoEgg.ts` | The hero logo's easter egg: clicks charge it, the eighth blows the page away, and a narrator talks the visitor through carrying the logo back. Esc restores the page at once |
| `theme/toml.ts`, `theme/shell.ts` | Colour the landing's TOML and shell samples, which Shiki never sees |
| `../public/` | Favicons, `og-image.png`, `CNAME`, web manifest, plus the two generated installer copies |

### The hero

The landing hero plays `assets/captures/hero.mp4`, the `hero` clip of `tools/docs-captures/`, with
the window's title bar stacked on top. The video is the window
alone — title bar and terminal — and `ClipGallery`'s `bare` mode gives it the rounded corners,
border, shadow, and glow in CSS, so the glow can spread past the video's edges. The repository README's `assets/demo.gif` is the same recording as a GIF.

### Terminal and desktop twins

Every clip and screenshot on the landing page has a twin: the same scene in the `rozi-desktop`
window, saved as `desktop-NAME`. Picking **Desktop app** anywhere on the page swaps them all.
`ClipGallery` takes the twin as a clip's `desktop`, and `CaptureGallery` as `data-desktop`. A
twin is downloaded once the pointer or focus reaches a switch, and a clip carries on at the second it
had reached. A switch answers within a quarter of a second: a twin still loading shows its poster. A landing picture without a twin stays on the terminal, so record both.

"Full effects, or plain rozi" compares the desktop window's own looks and ignores the choice.

### Links that leave `docs/`

Pages link to repository files that are not part of the site — `../AGENTS.md`,
`../examples/config.toml`, `../integrations/…`. Those work on GitHub and in an
editor but would be dead links once only `docs/` is published, so
`repoLinks.ts` rewrites them to `github.com/tui-lipan/rozi` URLs before
VitePress parses the markdown. Links to a directory with no index page, such as
`assets/captures/`, get the same treatment — that is a request for a file
listing, which only GitHub can answer.

Write links the way GitHub wants them. The site adapts.

### The landing page and `index.md`

`docs/index.md` is the documentation table of contents GitHub renders when
browsing the folder, and only that. **The landing page does not render it.**

The landing's closing section is a four-column index of grouped links built
from `themeConfig.sidebar` — the same list a new page has to be added to
anyway, per AGENTS.md, so the section cannot fall behind the docs and there is
no second list to maintain.

It used to render `index.md` through `<Content />` and reflow its table into
cards, which kept the two in step at the cost of twenty-four cards of
page-and-sentence — a wall on a landing page, while being exactly right on
GitHub. The sidebar is the better single source, and the summaries were the
reference doc's job rather than the landing's.

## Deploy (Cloudflare Workers Builds)

| Setting | Value |
|---------|-------|
| Production branch | `website` |
| Builds for non-production branches | Off |
| Root directory | `docs` |
| Build command | `npm run docs:build` |
| Deploy command | `npx wrangler deploy` |
| Version command | `npx wrangler versions upload` |
| Node version | 22 |
| Custom domain | `rozi.tui-lipan.dev` |

**Keep the production branch `website`.** With any other branch there,
Cloudflare publishes every push to that branch, so `master` would put
unreleased documentation and install scripts on the live site. Non-production
builds stay off: they would only upload preview versions, and the **Docs
site** workflow already checks that every change builds.

The site follows releases, not `master`. After each successful release,
`.github/workflows/website.yml` moves the `website` branch to the release tag,
and Cloudflare deploys from it. A page on `master` may therefore describe a
feature that has not shipped yet; it goes live with the release that ships it.
The install scripts the site serves come from the same commit, so they always
match the published binaries.

To publish documentation before the next release, run the **Website** workflow
by hand with `commits`: the commits from `master` to apply on top of the latest
release, oldest first, or a range ending at the last of them, such as
`v0.0.34..79b66bc0`. It publishes the release plus those commits. Each may
touch only `docs/`, `README.md`, `assets/`, or `tools/docs-captures/`; a range
that reaches any other commit is refused as a whole, because the site also
serves `install.sh` and `install.ps1` and counts features out of `src/`, and
those must stay the release's. Commits already in the release are skipped. Never point `website` at `master`.

**Leave the root directory as `docs`.** It is where both commands run and where
`wrangler.jsonc` lives, which is what Cloudflare recommends for this layout.

`docs/wrangler.jsonc` is committed deliberately. Without it, `wrangler deploy`
runs its framework auto-detection, which writes an `assets.directory` of
`docs/.vitepress/dist` — a path relative to the *repository* root. With the root
directory already set to `docs`, that resolves to `docs/docs/.vitepress/dist`
and the deploy fails on a path that never existed. Auto-detection also ran the
VitePress build a second time. Every path in that file is relative to `docs/`.

Wrangler is a devDependency so the deploy uses a pinned version rather than
whatever `npx` fetches that day; Workers Builds prefers the declared one.

`public/CNAME` carries the same domain for GitHub Pages, if the site ever moves
there.

## The version chip

Nothing to update. `config.ts` reads the version out of `../../Cargo.toml` at
build time and passes it through `themeConfig.roziVersion`; the chips in
`theme/NavTitleMeta.vue` and `theme/Landing.vue` render that. Bumping the crate
is the only step.

## The background

`.lp-bg` is one decorative layer spanning the whole landing page, behind
everything: three wide colour blooms, a faint dot grid behind the hero, and
four pieces of the mark at 3–4% opacity bleeding off the sides. It is `aria-hidden`, `pointer-events: none`, and
positioned in page percentages — at that opacity these are atmosphere, and
atmosphere does not need to line up with a heading.

The blooms do most of the work. Cards are opaque, so a crisp shape behind one
is simply gone, while a field that soft still reads in the gutters and in every
gap between plates.

Doc pages get a quieter version of the same idea: `.doc-bg` in `style.css`,
rendered by `Layout.vue`, holding eleven much smaller marks at 3%. The two
bands are not the same shape: the right one is wide — gap, outline, and gutter
— so it takes seven, anchored to three columns (where the prose ends, the
middle of the band, the viewport edge) rather than only its two edges, which
left a channel of nothing straight down it. The left one is a gutter and
nothing else, and four is already enough there. It is fixed, so
it costs no layout, and **masked to everything outside the reading column** —
no paragraph, heading, or table ever has a shape behind it. The outline column
does: it has no background of its own, and a mark that faint behind a link is
texture rather than interference, which is what buys the right side its width.

The mask is where the layout measurements live — a `268px` sidebar, a `1172px`
container, and an `288px` aside band (a 64px gap plus 224px of outline) that
holds at every width the outline is shown at. The clear zone is asserted
against the real content box at 1280 / 1366 / 1440 / 1600 / 1920 / 2560; a
wrong constant shows up as a mark creeping under the text rather than as
silence. Below 1280px VitePress drops the outline, there is no free space
either side, and the layer turns off.

The two data URIs are the paths out of `public/logo.svg` with its gradient
inlined. Regenerate them from that file rather than editing path data by hand.

`.lp-main` and `.lp-footer` carry `position: relative; z-index: 1` so the layer
stays under them. A negative `z-index` on the layer would not work — it would
fall behind `.lp`'s own background and disappear.

## The page margin

Each side of the site keeps its horizontal padding in one variable — `--lp-edge`
on `.lp` for the landing, `--doc-edge` in `:root` for the doc pages — and every
box that touches the page edge reads it: the topbar, the content column, the
footer, and on a doc page the mobile local nav as well. Both narrow at their
mobile breakpoint. VitePress ships a different number for each of those slots,
which is what left the navbar 24px from the left and 16px from the right while
the prose sat at 20px. **Do not write a horizontal page padding as a literal.**

## The mobile topbar

**The landing topbar keeps every link at every width.** Four links is not a
menu, and a hamburger on a bar this short hides more than it saves — the same
call [tui-lipan.dev](https://tui-lipan.dev)'s topbar makes, which this follows.
They are squeezed until they fit instead, in three steps:

| Width | What gives |
|-------|------------|
| ≤720px | Smaller type and tighter padding on the brand, the chip, and the links; the sponsor link becomes its heart alone |
| ≤480px | The version chip |
| ≤360px | One more turn of type and padding |

The chip goes at 480px rather than later because the four links fill a 390px
screen exactly with it on, leaving nothing for a two-digit minor version to grow
into — and an item that overflows this bar is clipped by `.lp`'s `overflow-x`,
not wrapped onto a second line. That clipping is also why every bar item carries
`flex: none` and `white-space: nowrap`: without them `tui-lipan ↗` broke across
two lines inside a 48px row and the second line landed on the hero.

Doc pages cannot do the same — VitePress's navbar already carries a title, a
search field, and the drawer button, and its links do not fit beside them at any
phone width. What they do give up below 720px is the search field's placeholder,
keeping the magnifier alone, which is VitePress's own default; the theme had
forced the full 250px field at every size. `.NavTitleLabel` is dropped at 380px
— rozi's title has no label, but docs.tui-lipan.dev's carries `docs` after the
name and runs out of room there, and the two stylesheets are mirrors.

## Cards and rules

One convention holds the landing page together: **a filled box with a border
and a radius is a card, and a card is a thing you click.** Feature cards, the
worked-extension links, and the contents cards are all links. Static data —
the facts strip, the extension author loop, the index section — is laid out
with hairline rules instead. The two strips started out as rows of small
filled boxes and read as keycaps nobody could press, which is unsurprising:
that is the exact recipe `.lp kbd` uses.

## The counted facts

`config.ts` counts rebindable commands, hook events, and recognized coding
agents from `src/` at build time. The landing page reads these counts from
`themeConfig.roziFacts`.

The build fails if it cannot find `BUILTIN_COMMANDS`, `EventKind::ALL`, or
the `[[agents]]` tables in `agent_detection/builtin.toml`.

Two counts stay literals in `Landing.vue`: seven layouts and nine workspaces
are fixed by the design rather than by a list to count.

## The config box

`theme/ConfigTabs.vue` is the config panel under "Make it yours": one tab per customization
surface, each holding a real `config.toml` fragment. The fragments come from
`examples/config.toml` and `examples/sidebar.toml` rather than being composed
for the page, because a reader's next move is to paste one.

**Every snippet is exactly thirteen lines.** The tabs sit above the panel, so a
tab that resized the box would drag the row the reader just clicked out from
under the pointer — but the fix is equal snippets, not a reserved height. An
earlier version padded the panel out to the tallest sample and bought the
stable height with a hundred empty pixels under every shorter one, which is the
same bargain the install box refuses. Trim a new snippet to thirteen lines.

## Syntax highlighting

Doc pages get Shiki through markdown. The landing page's samples live inside
Vue components, where the markdown pipeline never reaches them, so `theme/toml.ts`
and `theme/shell.ts` colour them instead — small scanners emitting `tk-*` spans that
`landing.css` styles in night-owl's colours, the same theme `config.ts` gives
the fenced blocks. Shipping Shiki to the client to highlight a handful of constant
strings would cost more than the strings weigh.

Their output is inserted with `v-html`, which is safe **because every input is a
constant written in this repository**. Do not point it at anything else without
reading the escaping in those files first.

## The install box

`theme/InstallTabs.vue` holds every channel the landing page advertises, one
entry per tab. `command` is exactly what reaches the clipboard, so nothing a
shell must not receive belongs in it; `note` is the line under it.

**Keep both to one line.** On a phone they wrap anyway, so every command and
every note is rendered into one `.rz-swap` cell and the box keeps the height of
the longest at every width; a tab never changes its height. A channel whose
command or note runs past one line on a desktop needs a different design, not a
taller box.

The whole command strip is the copy button, so the click target is the command
itself rather than the small label at its end. That label is a `span`; a
`button` there would be a nested button inside the strip's own `button`.

A Windows visitor lands on the `powershell` tab instead of the default one.
That is the only preselection there is: `curl` already covers Linux and macOS,
so no other platform has a tab to move to. It runs in `onMounted` because the
page is prerendered — deciding during render would bake one platform's tab into
the static HTML, or disagree with it on hydration — so the first paint is always
`curl` and the switch arrives with hydration. A click always wins afterwards.

## The hosted installers

`curl -fsSL https://rozi.tui-lipan.dev/install | bash` is advertised on the
landing page and in the README, so the site has to serve the script. `config.ts`
copies the repository's `install.sh` to `public/install` and `install.ps1` to
`public/install.ps1` when it loads, which covers `docs:dev` as well as
`docs:build`. Both copies are gitignored — the root scripts are the source, and
nothing needs syncing by hand. The Unix one loses its extension so the
advertised URL stays short.

Cloudflare's build checks out the whole repository and only sets its root
directory to `docs`, so `../install.sh` resolves there the same as it does
locally.
