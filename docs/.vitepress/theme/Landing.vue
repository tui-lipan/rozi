<script setup lang="ts">
import { useData, withBase } from "vitepress";
import { computed, ref } from "vue";
import ClipGallery from "./ClipGallery.vue";
import AgentTalk from "./AgentTalk.vue";
import ConfigTabs from "./ConfigTabs.vue";
import SnipTabs from "./SnipTabs.vue";
import HostsCompare from "./HostsCompare.vue";
import PaneLab from "./PaneLab.vue";
import HeroInstall from "./HeroInstall.vue";
import { installMode, showInstall } from "./installMode";
import DriftMarks from "./DriftMarks.vue";
import { chargeLogo } from "./logoEgg";
import SiteFooter from "./SiteFooter.vue";
import SiteTop from "./SiteTop.vue";
import { highlightShell } from "./shell";
import { highlightToml } from "./toml";
import heroClip from "../../assets/captures/hero.mp4";
import heroPoster from "../../assets/captures/hero-poster.webp";
import clipAgents from "../../assets/captures/agents.mp4";
import posterAgents from "../../assets/captures/agents-poster.webp";
import clipSessions from "../../assets/captures/sessions.mp4";
import posterSessions from "../../assets/captures/sessions-poster.webp";
import clipTogether from "../../assets/captures/together.mp4";
import posterTogether from "../../assets/captures/together-poster.webp";
import clipGraphics from "../../assets/captures/graphics.mp4";
import posterGraphics from "../../assets/captures/graphics-poster.webp";
import captureClip from "../../assets/captures/record-demo.mp4";
import capturePoster from "../../assets/captures/record-demo-poster.webp";
import shotWorkspace from "../../assets/captures/workspace.webp";
import shotTokyoNight from "../../assets/captures/theme-tokyo-night.webp";
import shotRosePineDawn from "../../assets/captures/theme-rose-pine-dawn.webp";
import shotMerged from "../../assets/captures/style-merged.webp";
import shotTmux from "../../assets/captures/style-tmux.webp";
import shotPersonalized from "../../assets/captures/personalized.webp";
import clipParticles from "../../assets/captures/pane-particles.mp4";
import posterParticles from "../../assets/captures/pane-particles-poster.webp";
import clipPortal from "../../assets/captures/pane-portal.mp4";
import posterPortal from "../../assets/captures/pane-portal-poster.webp";
import clipScan from "../../assets/captures/pane-scan.mp4";
import posterScan from "../../assets/captures/pane-scan-poster.webp";
import clipSlide from "../../assets/captures/pane-slide.mp4";
import posterSlide from "../../assets/captures/pane-slide-poster.webp";
import clipScale from "../../assets/captures/pane-scale.mp4";
import posterScale from "../../assets/captures/pane-scale-poster.webp";
import clipWorkspaces from "../../assets/captures/workspace-switch.mp4";
import posterWorkspaces from "../../assets/captures/workspace-switch-poster.webp";
import clipImages from "../../assets/captures/image-effects.mp4";
import posterImages from "../../assets/captures/image-effects-poster.webp";
import desktopHeroClip from "../../assets/captures/desktop-hero.mp4";
import desktopHeroClipPoster from "../../assets/captures/desktop-hero-poster.webp";
import desktopClipAgents from "../../assets/captures/desktop-agents.mp4";
import desktopClipAgentsPoster from "../../assets/captures/desktop-agents-poster.webp";
import desktopClipSessions from "../../assets/captures/desktop-sessions.mp4";
import desktopClipSessionsPoster from "../../assets/captures/desktop-sessions-poster.webp";
import desktopClipTogether from "../../assets/captures/desktop-together.mp4";
import desktopClipTogetherPoster from "../../assets/captures/desktop-together-poster.webp";
import desktopClipGraphics from "../../assets/captures/desktop-graphics.mp4";
import desktopClipGraphicsPoster from "../../assets/captures/desktop-graphics-poster.webp";
import desktopCaptureClip from "../../assets/captures/desktop-record-demo.mp4";
import desktopCaptureClipPoster from "../../assets/captures/desktop-record-demo-poster.webp";
import desktopClipParticles from "../../assets/captures/desktop-pane-particles.mp4";
import desktopClipParticlesPoster from "../../assets/captures/desktop-pane-particles-poster.webp";
import desktopClipPortal from "../../assets/captures/desktop-pane-portal.mp4";
import desktopClipPortalPoster from "../../assets/captures/desktop-pane-portal-poster.webp";
import desktopClipScan from "../../assets/captures/desktop-pane-scan.mp4";
import desktopClipScanPoster from "../../assets/captures/desktop-pane-scan-poster.webp";
import desktopClipSlide from "../../assets/captures/desktop-pane-slide.mp4";
import desktopClipSlidePoster from "../../assets/captures/desktop-pane-slide-poster.webp";
import desktopClipScale from "../../assets/captures/desktop-pane-scale.mp4";
import desktopClipScalePoster from "../../assets/captures/desktop-pane-scale-poster.webp";
import desktopClipWorkspaces from "../../assets/captures/desktop-workspace-switch.mp4";
import desktopClipWorkspacesPoster from "../../assets/captures/desktop-workspace-switch-poster.webp";
import desktopClipImages from "../../assets/captures/desktop-image-effects.mp4";
import desktopClipImagesPoster from "../../assets/captures/desktop-image-effects-poster.webp";
import desktopShotWorkspace from "../../assets/captures/desktop-workspace.webp";
import desktopShotTokyoNight from "../../assets/captures/desktop-theme-tokyo-night.webp";
import desktopShotRosePineDawn from "../../assets/captures/desktop-theme-rose-pine-dawn.webp";
import desktopShotMerged from "../../assets/captures/desktop-style-merged.webp";
import desktopShotTmux from "../../assets/captures/desktop-style-tmux.webp";
import desktopShotPersonalized from "../../assets/captures/desktop-personalized.webp";
import lookFull from "../../assets/captures/desktop-look-full.webp";
import lookFloating from "../../assets/captures/desktop-look-floating.webp";
import lookPlain from "../../assets/captures/desktop-look-plain.webp";

// From Cargo.toml via config.ts - see NavTitleMeta.vue.
const { theme } = useData();

const GITHUB = "https://github.com/tui-lipan/rozi";
const EXAMPLES = `${GITHUB}/tree/master/examples/extensions`;

/* Counted out of the source at build time by config.ts, not typed here. The
   layout count is fixed by the design rather than by a list, so it stays a
   literal. */
const stats = theme.value.roziFacts;

/* The four things only rozi does, each recorded working. They share one wide
   stage, so the terminal text in each clip stays readable: the cards above it
   are its tabs, and the clips play through in turn. Each says one thing once. */
const showcase = [
  {
    label: "Agents",
    title: "Know which agent needs you",
    blurb: "Working, blocked, or done, on every pane at a glance.",
    lead: `rozi reads what coding-agent CLIs draw and marks each pane working, blocked, or done. ${stats.agents} agents are built in.`,
    points: [
      ["The Agents view", "lists the one waiting on you first, and Enter takes you there."],
      ["Every connected host", "reports its agents too, with a notification when one is blocked."],
      ["Agents can use rozi:", "one can ask another a question and wait for its answer."],
    ],
    link: "/agents",
    linkText: "Agent detection",
    window: "~/src — agents",
    clip: {
      src: clipAgents,
      poster: posterAgents,
      desktop: { src: desktopClipAgents, poster: desktopClipAgentsPoster },
      label: "Agents",
      alt: "Claude Code working in two checkouts of one repository, with opencode beside them. One Claude Code stops to ask before creating a file and turns blocked. The Agents view jumps to it and the file is allowed. It then asks the other Claude Code to check its work, and Agent conversations shows the question and the answer. Waits are sped up.",
    },
  },
  {
    label: "Remote",
    title: "Other machines, in the same window",
    blurb: "SSH sessions beside local ones, with your theme, keys, and clipboard.",
    lead: "Over plain SSH, rozi runs your sessions on another machine and installs itself there when it is missing. Local and remote sessions share one picker, and a dropped connection reconnects in place.",
    points: [
      ["Paste a screenshot", "into an agent on the host: rozi uploads it and pastes its path."],
      ["Open the dev server on the host", "from its localhost link: rozi forwards the port over SSH, and Ports… lists every tunnel."],
      ["Click a file path", "the host prints and it opens on your machine."],
    ],
    link: "/remote",
    linkText: "Remote sessions",
    window: "~/src/rozi — live",
    clip: {
      src: clipSessions,
      poster: posterSessions,
      desktop: { src: desktopClipSessions, poster: desktopClipSessionsPoster },
      label: "Remote",
      alt: "A live session with a server log, btop, and test watchers. Typing workbox in Sessions finds the host in the SSH config, Enter connects and lists its sessions, and Enter again attaches to backend, with lazygit and a git log running on that host. Sessions then restores a local notes session: yazi, the README in an editor, and a guide.",
    },
  },
  {
    label: "Together",
    title: "Work on it together",
    blurb: "Two windows or two people on one session, each with their own view.",
    lead: "Attach a second window, or a teammate, to the same session. Everyone sees the same panes, and each keeps their own focus, theme, and scrollback.",
    points: [
      ["One arranges, the others follow:", "the workbar shows CTRL or FOLLOW, and Ctrl+B then g takes control."],
      ["Share with another account", "on Linux and macOS as a viewer, editor, or controller; over SSH they log in as themselves."],
      ["Watch without touching:", "--read-only joins without typing or changing the layout."],
    ],
    link: "/shared-sessions",
    linkText: "Shared sessions",
    window: "two windows, one session",
    clip: {
      src: clipTogether,
      poster: posterTogether,
      desktop: { src: desktopClipTogether, poster: desktopClipTogetherPoster },
      label: "Together",
      frameless: true,
      alt: "Two rozi windows attached to one session named dev: alice in the rozi theme, controlling the layout, and bob in the Ayu Dark theme, following. alice opens a pane and runs git log, and the pane appears in both windows. bob moves his own focus to it and types git status, which alice sees. bob then takes layout control, the CTRL and FOLLOW labels swap, and his switch to the master layout rearranges alice's window too.",
    },
  },
  {
    label: "Graphics",
    title: "Real pictures, even a browser",
    blurb: "Images from any program that speaks the Kitty graphics protocol.",
    lead: "Programs that draw with the Kitty graphics protocol show real images in a pane: plots, previews, even terminal-browser.",
    points: [
      ["Pictures stay put", "under overlays and follow the pane when it moves or fills the screen."],
      ["On Ghostty and similar terminals,", "rozi hands pictures straight through, so a live web page keeps up."],
      ["Other terminals", "get iTerm2, sixel, or text-cell images."],
    ],
    link: "/terminal",
    linkText: "Terminal features",
    window: "~/src/rozi — media",
    clip: {
      src: clipGraphics,
      poster: posterGraphics,
      desktop: { src: desktopClipGraphics, poster: desktopClipGraphicsPoster },
      label: "Graphics",
      alt: "The rozi logo as an image beside the rozi website in terminal-browser. The page scrolls, both pictures dim behind the command palette, and the browser fills the screen and renders again at the larger size.",
    },
  },
];

/* Two sentences each. The card is a claim and a link, not a paragraph - the
   page under it is where the detail belongs. Only what no other section of
   the page shows: agents, remote hosts, images, theming, and keys each have a
   recording or a band of their own. */
const features = [
  {
    title: "Panes arrange themselves",
    body: "Each new pane splits the focused one along its longer side, so the screen stays balanced without dragging borders. Switch between seven layouts, float a pane, or fill the screen with one key.",
    link: "/layouts-and-panes",
    linkText: "Layouts and panes",
  },
  {
    title: "Sessions keep running",
    body: "Detach and your shells, editors, and servers carry on; after a reboot, rozi restores the layout, the commands, and their history. Save a layout as a profile and rozi dev brings it back.",
    link: "/sessions",
    linkText: "Sessions",
  },
  {
    title: "A session for every branch",
    body: "Open a Git worktree from the Worktrees tab and rozi gives it a session of its own, with its own shells and processes. Each row shows the branch's pull request and CI status.",
    link: "/worktrees",
    linkText: "Worktrees",
  },
  {
    title: "A complete terminal in every pane",
    body: "True color, mouse support, drag and drop, scrollback search, and a vi-style copy mode. With shell integration, new panes open in the directory you are working in.",
    link: "/terminal",
    linkText: "Terminal features",
  },
];

/**
 * Both paths to the same action, side by side. Every built-in default is
 * mirrored onto `<modifier>-<key>` as well as `<prefix> <key>`, and the held
 * modifier is the one that changes how the thing feels to use - so the table
 * shows it as a column of its own rather than mentioning it in a sentence
 * above and then listing prefix chords.
 */
/* The first five minutes as docs/getting-started.md walks them. */
const firstSteps: [string[], string][] = [
  [["rozi"], "The session picker opens"],
  [["dev", "Ctrl+N"], "A named session starts, with a shell"],
  [["Ctrl+B", "d"], "Leave; its panes keep running"],
  [["rozi sessions attach dev"], "Come back to them as you left them"],
];

/**
 * The inventory, as names only. It used to carry a line of description under
 * every entry, which turned the section into six columns of small print; the
 * group's own doc link is a better place to send anybody who does not
 * recognize a name than a five-word gloss beside it.
 */
const catalog: {
  title: string;
  link: string;
  linkText: string;
  names: string[];
}[] = [
  {
    title: "Window management",
    link: "/layouts-and-panes",
    linkText: "Layouts and panes",
    names: [
      "Seven layouts",
      "shape-aware splits",
      "floating",
      "fullscreen",
      "move, swap, and promote",
      "resize mode",
      "nine workspaces",
      "merged borders",
      "gaps and padding",
      "scratchpad",
      "animations",
    ],
  },
  {
    title: "Remote hosts",
    link: "/remote",
    linkText: "Remote sessions",
    names: [
      "Installs itself on the host",
      "local and remote sessions in one picker",
      "reconnect in place",
      "hosts watched in the background",
      "agents on hosts you are not in",
      "open remote files locally",
      "upload on paste and drop",
      "localhost links forwarded",
      "Files and Git sidebar on the host",
      "extensions on the remote host",
      "worktrees on remote hosts",
    ],
  },
  {
    title: "Sharing",
    link: "/shared-sessions",
    linkText: "Shared sessions",
    names: [
      "Several windows per session",
      "own focus, theme, and scrollback",
      "layout control and follow",
      "read-only attach",
      "share with other accounts",
      "viewer, editor, and controller roles",
      "Collaborators list",
    ],
  },
  {
    title: "Sessions",
    link: "/sessions",
    linkText: "Sessions",
    names: [
      "Named sessions",
      "temporary sessions",
      "worktree sessions",
      "restore after reboot",
      "autosave",
      "profiles",
      "session picker",
    ],
  },
  {
    title: "Coding agents",
    link: "/agents",
    linkText: "Agent definitions",
    names: [
      `${stats.agents} agents detected`,
      "working, blocked, and done",
      "every connected host",
      "Agents view",
      "Projects tab",
      "agent-to-agent requests",
      "files with requests",
      "resume after restore",
      "keep the system awake",
      "agent skill",
    ],
  },
  {
    title: "The terminal itself",
    link: "/terminal",
    linkText: "Terminal features",
    names: [
      "True color",
      "inline images",
      "mouse reporting",
      "scrollback search",
      "vi copy mode",
      "clipboard and OSC 52",
      "drag and drop",
      "clickable file paths",
      "hints",
      "edit scrollback",
      "shell integration",
      "pane logging",
      "synchronized typing",
    ],
  },
  {
    title: "Look and feel",
    link: "/customize",
    linkText: "Customize rozi",
    names: [
      "built-in themes",
      "native desktop app",
      "desktop effects, or plain",
      "system theme",
      "live reload",
      "host terminal colors",
      "workbar segments",
      "powerline caps",
      "titlebar styles",
      "sidebar tabs",
      "Settings with live preview",
      "keybinding editor",
      "attention alerts",
      "notifications and sounds",
    ],
  },
  {
    title: "Automation",
    link: "/control",
    linkText: "Control socket",
    names: [
      "Control socket",
      "pick",
      "publish",
      "subscribe",
      "notify",
      "run-action",
      "capture-pane",
      "capture-ui",
      "PNG and ANSI screenshots",
      "pane and UI recording",
      "GIF, video, and cast export",
      `${stats.hookEvents} hook events`,
      "services",
      "user commands",
      "extensions",
      "extension gallery",
      "Vim and Neovim navigation",
    ],
  },
  {
    title: "How it ships",
    link: "/installation",
    linkText: "Installation",
    names: [
      "Linux, macOS, and Windows",
      "native executables with no separate runtime",
      "signed releases",
      "managed updates",
      "rollback",
      "published benchmarks",
      "private control sockets",
      "MPL-2.0",
    ],
  },
];

/* The public surfaces an extension is written against. These are the CLI
   spellings on purpose - `rozi pick` is the whole API for a picker. */
const extensionSurfaces = [
  ["rozi pick", "Opens a searchable picker and returns the selected value"],
  ["rozi publish", "Publishes actionable rows in the Activity sidebar"],
  ["rozi subscribe", "Streams events to a long-running process"],
  ["rozi notify", "Shows a toast for a result produced off screen"],
  ["rozi run-action", "Runs a built-in, user-defined, or extension command"],
];

const authorLoop = [
  ["rozi extensions new", "scaffold"],
  ["rozi extensions check", "validate"],
  ["rozi run-action reload-extensions", "install"],
  ["rozi extensions list", "confirm"],
];

const exampleExtensions = [
  ["git-tools", "Branch and worktree pickers with groups"],
  ["pr-dashboard", "Monitors pull requests with gh and publishes rows"],
  ["docker", "Controls Docker through a supervised process"],
  ["ssh-tools", "Reads SSH config and opens panes"],
  ["agent-activity", "Notifies on pane status changes"],
];

/**
 * The documentation index, read out of the sidebar rather than written here.
 * The sidebar is already where a new page has to be registered - see
 * AGENTS.md - so deriving from it means the landing page cannot fall behind
 * the docs, and there is no second list to remember. "Home" is the landing
 * itself and carries no items, which is also what filters it out.
 */
type DocPage = { text: string; link: string };
type DocGroup = { text: string; items?: DocPage[] };

const docGroups = (theme.value.sidebar as DocGroup[])
  .map((group) => ({ ...group, items: group.items ?? [] }))
  .filter((group) => group.items.length > 0);

const docPages = docGroups.reduce((total, group) => total + group.items.length, 0);

/* "Make it yours": one workspace, and the config lines that turn it into each
   tab. On a wide screen the lines sit in the copy column, which has room to
   spare beside the picture; stacked, the gallery keeps them under its own
   frame, next to the tabs that change them. */
const THEME_SHOTS = [
  {
    src: shotWorkspace,
    desktop: desktopShotWorkspace,
    alt: "A rozi workspace with Neovim, a Git log, lazygit, and btop in the default theme",
    label: "rozi",
    code: `[theme]
name = "rozi"`,
  },
  {
    src: shotTokyoNight,
    desktop: desktopShotTokyoNight,
    alt: "The same workspace in the Tokyo Night theme",
    label: "Tokyo Night",
    code: `[theme]
name = "tokyo-night"`,
  },
  {
    src: shotRosePineDawn,
    desktop: desktopShotRosePineDawn,
    alt: "The same workspace in the light Rose Pine Dawn theme",
    label: "Rose Pine Dawn",
    code: `[theme]
name = "rose-pine-dawn"`,
  },
  {
    src: shotMerged,
    desktop: desktopShotMerged,
    alt: "Panes whose frames join into one grid, with rounded titles in the border",
    label: "Merged",
    code: `[pane]
border_mode = "merged"
titlebar = "integrated"
title_style = "round"`,
  },
  {
    src: shotTmux,
    desktop: desktopShotTmux,
    alt: "Panes separated by thin dividers with no titles, and the workbar along the bottom edge",
    label: "tmux",
    code: `[pane]
focus_on_hover = false
border_mode = "dividers"
show_titles = false
workbar_gap = false
show_workbar = true
workbar_at_bottom = true`,
  },
  {
    src: shotPersonalized,
    desktop: desktopShotPersonalized,
    alt: "Gruvbox Dark, a master layout, merged thick frames, a bottom workbar, and the sidebar on the right",
    label: "All together",
    code: `theme = { name = "gruvbox-dark" }

[pane]
border_mode = "merged"
border_style = "thick"
workbar_at_bottom = true

[sidebar.layout.right]
panels = [{ tabs = ["activity", "files"] }]`,
  },
];
const themeShot = ref(0);

/* "Full effects, or plain rozi": one desktop window in each look, with the lines that pick it. */
const LOOK_SHOTS = [
  {
    src: lookFull,
    alt: "rozi-desktop with every effect: rounded title bars, and code showing faintly through a floating pane without focus",
    label: "Full",
    code: `[desktop]
effects = "full"         # the default
pane_effects = "all"`,
  },
  {
    src: lookFloating,
    alt: "The same window with effects on the floating panes only; the tiled panes have square title bars",
    label: "Floating only",
    code: `[desktop]
effects = "full"
pane_effects = "floating"`,
  },
  {
    src: lookPlain,
    alt: "The same window in the plain look, drawn like rozi in a terminal: square title bars and solid floating panes",
    label: "Plain",
    code: `[desktop]
effects = "plain"        # like rozi in a terminal`,
  },
];
const lookShot = ref(0);

/* "Motion": one clip per pane style, each opening an editor and closing it again, then images
   caught in an effect and the workspace slide. The config beside the frame follows the selected tab. */
const paneStyle = (style: string) => `[animations]
pane_open_style = "${style}"
pane_close_style = "${style}"`;
const MOTION_CLIPS = [
  {
    src: clipParticles,
    poster: posterParticles,
    desktop: { src: desktopClipParticles, poster: desktopClipParticlesPoster },
    label: "Particles",
    alt: "An editor pane gathers out of drifting motes, then bursts into fragments that fall away",
    code: paneStyle("particles"),
  },
  {
    src: clipPortal,
    poster: posterPortal,
    desktop: { src: desktopClipPortal, poster: desktopClipPortalPoster },
    label: "Portal",
    alt: "An editor pane opens radially from its center inside a ring of punctuation, then closes the same way",
    code: paneStyle("portal"),
  },
  {
    src: clipScan,
    poster: posterScan,
    desktop: { src: desktopClipScan, poster: desktopClipScanPoster },
    label: "Scan",
    alt: "An editor pane is drawn in along a diagonal sweep, then erased by one",
    code: paneStyle("scan"),
  },
  {
    src: clipSlide,
    poster: posterSlide,
    desktop: { src: desktopClipSlide, poster: desktopClipSlidePoster },
    label: "Slide",
    alt: "An editor pane slides in from its split edge while its neighbours make room, then slides out",
    code: paneStyle("slide"),
  },
  {
    src: clipScale,
    poster: posterScale,
    desktop: { src: desktopClipScale, poster: desktopClipScalePoster },
    label: "Scale",
    alt: "An editor pane grows from its center with a soft fade, then shrinks away",
    code: paneStyle("scale"),
  },
  {
    src: clipImages,
    poster: posterImages,
    desktop: { src: desktopClipImages, poster: desktopClipImagesPoster },
    label: "Images",
    alt: "The rozi logo as an image beside the rozi website in terminal-browser. The command palette dims both pictures, then the browser pane bursts into particles.",
    code: paneStyle("particles"),
  },
  {
    src: clipWorkspaces,
    poster: posterWorkspaces,
    desktop: { src: desktopClipWorkspaces, poster: desktopClipWorkspacesPoster },
    label: "Workspaces",
    alt: "Three workspaces slide past one another as the view moves from the first to the third and back",
    code: `[animations]
workspace = true
workspace_ms = 220`,
  },
];
const motionClip = ref(0);

const showClip = ref(0);
const showProgress = ref(0);
const showItem = computed(() => showcase[showClip.value]);
const SHOW_CLIPS = showcase.map((item) => item.clip);

const HERO_CLIP = [
  {
    src: heroClip,
    poster: heroPoster,
    desktop: { src: desktopHeroClip, poster: desktopHeroClipPoster },
    label: "rozi",
    alt: "Neovim alone in rozi. Yazi, lazygit, and a git log tile beside it as each one opens. The layout changes from Master to Grid to Scrollable and back to Dwindle, a pane floats and is dragged, and the view moves through two more workspaces and back.",
  },
];

const CAPTURE_CLIP = [
  {
    src: captureClip,
    poster: capturePoster,
    desktop: { src: desktopCaptureClip, poster: desktopCaptureClipPoster },
    label: "Recording",
    alt: "A rozi window with an editor and a shell. The command palette saves a screenshot of the editor pane. The shell shows the rozi logo as an image, then starts recording its own pane, marks the moment, and stops.",
  },
];

/* "Script it": what a shell script does with the CLI, one task per tab. Each
   sample is taken from docs/scripting.md and docs/control.md as released, so
   it runs when pasted. **Every sample is nine lines**, so no tab leaves a gap
   under its code (SnipTabs stacks them); trim a new one to fit. */
/* Under "Screenshots and recordings": capturing under the copy, recording
   under the clip, one box each, so the two rows end level. */
const CAPTURE_CODE = highlightShell(`# The whole window, as rozi drew it
rozi capture-ui --render png --output ui.png

# One pane, as text with its colors
rozi capture-pane --target 3 --render ansi

# A detached session works too
rozi --session dev capture-pane --target 3 --format text`);
const RECORD_CODE = highlightShell(`# Record this pane, label a moment, stop
rozi record start --output ~/demo.rozirec
rozi record mark "tests started"
rozi record stop

# Watch it back, or turn it into frames
rozi record play ~/demo.rozirec --speed 2
rozi record export ~/demo.rozirec --to png-frames frames`);

const SCRIPT_SNIPS = [
  {
    id: "panes",
    note: "Open a pane, type into it, and read what it printed.",
    doc: "/scripting#open-a-pane-that-runs-a-program",
    code: `# Open a pane that runs a program; the reply names it
pane=$(rozi split --title Tests --argv bash | jq -r .data.id)

# Type into it: text and named keys alike
rozi send-keys --target "$pane" 'cargo test' Enter

# Read what it printed, as text or as a picture
rozi capture-pane --target "$pane" --scrollback full --format text
rozi capture-pane --target "$pane" --render png --output pane.png`,
  },
  {
    id: "wait",
    note: "Wait for the answer, not for a guessed number of seconds.",
    doc: "/scripting#wait-for-a-command-s-output",
    code: `# Send, then wait for the answer instead of sleeping
rozi send-keys --target 3 'cargo test' Enter \\
  --wait-for 'test result:' --timeout 10m --capture text

# Or until the screen has stopped changing for half a second
rozi capture-pane --target 3 --settle 500ms --timeout 30s

# Out of time, it prints what the screen showed and exits 1
rozi capture-pane --target 3 --wait-for deployed --timeout 2m`,
  },
  {
    id: "ask",
    note: "Ask the user to choose, and show how the job is going.",
    doc: "/scripting#ask-the-user-to-pick-something",
    code: `# A picker over any list; Esc exits 1
branch=$(git branch --format='%(refname:short)' | rozi pick)
[ -n "$branch" ] && git switch -- "$branch"

# Progress on the pane and in the sidebar
rozi status working --reason "running tests"
if cargo test; then rozi status done --reason "tests passed"
else rozi status blocked --reason "tests failed"
     rozi notify "tests failed" --title Tests --level error; fi`,
  },
  {
    id: "events",
    note: "Follow events, run any action, and read the layout.",
    doc: "/scripting#react-to-events",
    code: `# One JSON object per event, for as long as rozi runs
rozi subscribe pane-exited agent-state-changed |
  jq -r 'select(.event == "pane-exited") | .data.pane'

# Any palette action, configured command, or extension command
rozi run-action toggle-sidebar

# Where every pane sits, to read or to rearrange
rozi layout get --format json`,
  },
  {
    id: "headless",
    note: "Drive a session with no window, here or over SSH.",
    doc: "/scripting#drive-a-session-with-no-window",
    code: `# No window needed: --session talks to the session itself
rozi --session dev list-panes
rozi --session dev send-keys --target 3 'cargo test' Enter \\
  --wait-for 'test result:' --timeout 10m
rozi --session dev capture-pane --target 3 --format text

# Add --remote for a session on another machine, over SSH
rozi --remote workbox --session dev list-panes
rozi --remote workbox --session dev capture-pane --target 3`,
  },
].map(({ code, ...snip }) => ({ ...snip, html: highlightShell(code) }));

const EXTENSION_SAMPLE = highlightToml(`[extension]
id = "git-tools"
title = "Git tools"
version = "0.1.0"
api = 1

[[commands]]
id = "branches"                 # invoked as git-tools.branches
label = "Switch branch"
exec = ["python", "{extension_dir}/bin/branches.py"]

[[services]]
name = "watch"
exec = ["./bin/watch", "--json"]
restart = "on-failure"`);

</script>

<template>
  <div class="lp">
    <!-- Decoration only: the mark at a size where it reads as texture rather
         than as a logo, plus the bloom the hero lockup already sits in. Behind
         everything, out of the accessibility tree, and untouchable. -->
    <div class="lp-bg" aria-hidden="true">
      <span class="lp-bg-bloom b1"></span>
      <span class="lp-bg-grid"></span>
      <span class="lp-bg-mark m1"></span>
      <span class="lp-bg-bloom b2"></span>
      <span class="lp-bg-mark m2"></span>
      <span class="lp-bg-glyph"></span>
      <span class="lp-bg-bloom b3"></span>
      <span class="lp-bg-mark m3"></span>
    </div>

    <SiteTop />

    <main class="lp-main">
      <section class="lp-hero">
        <div class="lp-hero-copy">
          <div class="lp-lockup">
            <img
              class="lp-mark"
              draggable="false"
              @click="chargeLogo"
              @dragstart.prevent
              :src="withBase('/logo.svg')"
              alt=""
              width="120"
              height="120"
            />
            <h1 class="lp-wordmark">rozi</h1>
          </div>
          <p class="lp-tagline">
            Your terminals, tiled like a window manager.
          </p>
          <p class="lp-sub">
            A terminal multiplexer, in your terminal or as its own app, that
            arranges panes as you open them, runs
            sessions on other machines as if they were here, lets others join
            them, and shows which coding agent needs you.
          </p>

          <HeroInstall />

          <!-- The step after the box, not a second way in: the page below is
               what rozi does, so the hero asks for nothing else. -->
          <p class="lp-next">
            Installed? <a :href="withBase('/getting-started')">Get started →</a>
          </p>
        </div>
      </section>

      <!-- Breaks out past --lp-max, so the recording's terminal text stays
           readable. The clip is recorded in its own window. -->
      <div class="lp-hero-stage">
        <ClipGallery :clips="HERO_CLIP" bare />
      </div>

      <!-- The hero clip's caption, one per front end, stacked so neither moves the page. Both are
           true by construction: tools/docs-captures records the terminal clips with `rozi record`
           and plays the same steps in a real rozi-desktop window for their twins. -->
      <div class="lp-proof rz-swap">
        <p :class="{ active: installMode === 'cli' }" :inert="installMode !== 'cli' || undefined">
          <i aria-hidden="true"></i>Recorded by rozi itself.
          <a :href="withBase('/recording')">See how →</a><br />
          Pick <b>Desktop app</b> above and every clip and screenshot on this
          page switches to it.
        </p>
        <p :class="{ active: installMode === 'app' }" :inert="installMode !== 'app' || undefined">
          <i aria-hidden="true"></i>This is rozi-desktop, here and in every clip
          and screenshot below.<br />
          Too fancy? <a href="#desktop-look">One setting turns the effects off →</a>
        </p>
      </div>

      <section class="lp-section lp-showcase">
        <header class="lp-head">
          <h2>See it work</h2>
          <p class="lp-head-note">In your terminal or in the app</p>
        </header>
        <!-- The cards are the stage's tabs. The playing one fills its rule as
             the clip runs, then hands over to the next. -->
        <div class="lp-spot-tabs" role="tablist" aria-label="See it work">
          <button
            v-for="(item, index) in showcase"
            :key="item.title"
            type="button"
            role="tab"
            class="lp-spot-tab"
            :class="{ active: index === showClip }"
            :aria-selected="index === showClip"
            @click="showClip = index"
          >
            <span class="lp-spot-label">{{ item.label }}</span>
            <b>{{ item.title }}</b>
            <span class="lp-spot-blurb">{{ item.blurb }}</span>
            <span class="lp-spot-rule" aria-hidden="true">
              <i
                :style="{
                  transform: `scaleX(${index === showClip ? showProgress : 0})`,
                }"
              />
            </span>
          </button>
        </div>
        <ClipGallery
          v-model:active="showClip"
          :clips="SHOW_CLIPS"
          :title="showItem.window"
          :tabs="false"
          advance
          @progress="showProgress = $event"
        />
        <!-- Every caption is rendered into one grid cell, so the tallest sets
             the height and the autoplaying stage never moves the page below. -->
        <div class="lp-spot-captions">
          <div
            v-for="(item, index) in showcase"
            :key="item.title"
            class="lp-spot-caption"
            :class="{ active: index === showClip }"
            :aria-hidden="index !== showClip"
          >
            <div class="lp-spot-copy">
              <h3 class="lp-spot-title">{{ item.title }}</h3>
              <p>{{ item.lead }}</p>
              <a class="lp-more" :href="withBase(item.link)">{{ item.linkText }} →</a>
            </div>
            <ul class="lp-points">
              <li v-for="[head, rest] in item.points" :key="head">
                <b>{{ head }}</b> {{ rest }}
              </li>
            </ul>
          </div>
        </div>
      </section>

      <HostsCompare />

      <section id="desktop-look" class="lp-section">
        <header class="lp-head">
          <h2>Full effects, or plain rozi</h2>
          <p class="lp-head-note">One setting · applies at once</p>
        </header>
        <div class="lp-two lp-capture lp-themes">
          <div>
            <p class="lp-lead">
              The desktop app rounds off title bars, puts a shadow under dialogs
              and floating panes, and lets a floating pane you are not using show
              a little of what is behind it.
            </p>
            <p class="lp-lead">
              Like the terminal look better? Set <b>Effects</b> to
              <b>Plain</b> in <b>Settings › Desktop</b>. That turns all of it off
              in one go, and the app looks like rozi in a terminal again.
            </p>
            <p class="lp-lead">
              The app brings the normal <code>rozi</code> command with it, so
              installing it gives you both.
            </p>
            <p class="lp-links">
              <button type="button" class="lp-more" @click="showInstall('app')">
                Get rozi-desktop ↑
              </button>
              <a class="lp-more lp-more-next" :href="withBase('/desktop#choose-how-it-looks')"
                >Desktop looks →</a
              >
            </p>
            <div class="rz-swap lp-theme-code">
              <div
                v-for="(shot, index) in LOOK_SHOTS"
                :key="shot.label"
                class="lp-code"
                :class="{ active: index === lookShot }"
                :aria-hidden="index !== lookShot"
              >
                <pre><code v-html="highlightToml(shot.code)"></code></pre>
              </div>
            </div>
          </div>
          <CaptureGallery v-model:active="lookShot" title="rozi" badge="rozi-desktop">
            <img
              v-for="shot in LOOK_SHOTS"
              :key="shot.src"
              :src="shot.src"
              :alt="shot.alt"
              :data-label="shot.label"
              :data-code="shot.code"
            />
          </CaptureGallery>
        </div>
      </section>

      <section class="lp-section">
        <header class="lp-head">
          <h2>Also built in</h2>
          <p class="lp-head-note">All of it works out of the box</p>
        </header>
        <div class="lp-features">
          <article v-for="f in features" :key="f.title" class="lp-feature">
            <h3>{{ f.title }}</h3>
            <p>{{ f.body }}</p>
            <a :href="withBase(f.link)">{{ f.linkText }} →</a>
          </article>
        </div>
      </section>

      <section class="lp-section">
        <header class="lp-head">
          <h2>Make it yours</h2>
          <p class="lp-head-note">Previewed live · saved to config.toml · no restart</p>
        </header>
        <div class="lp-two lp-capture lp-themes">
          <div>
            <p class="lp-lead">
              Open <b>Settings</b> and move through a list: the theme, the pane
              frames, or the layout change behind the picker as you go.
              <kbd>Enter</kbd> keeps a value and writes it to
              <code>config.toml</code>; <kbd>Esc</kbd> puts the old one back.
              Every tab here is the same workspace with different lines of
              config.
            </p>
            <p class="lp-links">
              <a class="lp-more" :href="withBase('/customize')">Customize rozi →</a>
              <a class="lp-more lp-more-next" :href="withBase('/themes')"
                >Browse themes →</a
              >
            </p>
            <!-- Every tab's lines, stacked in one cell so the tallest sets
                 its height and a switch never moves the page. -->
            <div class="rz-swap lp-theme-code">
              <div
                v-for="(shot, index) in THEME_SHOTS"
                :key="shot.label"
                class="lp-code"
                :class="{ active: index === themeShot }"
                :aria-hidden="index !== themeShot"
              >
                <pre><code v-html="highlightToml(shot.code)"></code></pre>
              </div>
            </div>
          </div>
          <CaptureGallery v-model:active="themeShot" title="~/src/rozi — dev">
            <img
              v-for="shot in THEME_SHOTS"
              :key="shot.src"
              :src="shot.src"
              :data-desktop="shot.desktop"
              :alt="shot.alt"
              :data-label="shot.label"
              :data-code="shot.code"
            />
          </CaptureGallery>
        </div>
        <div class="lp-two lp-config">
          <div>
            <h3 class="lp-h3">One file</h3>
            <p class="lp-lead">
              Everything Settings changes lives in
              <code>~/.config/rozi/config.toml</code>. rozi applies it when you
              save, and a bad value falls back to its default with a warning.
            </p>
            <h3 class="lp-h3">Your keys</h3>
            <p class="lp-lead">
              <kbd>Ctrl+B</kbd> then <kbd>?</kbd> lists every key in effect.
              Pick a command and press a new chord to rebind it; rozi shows
              any command that already uses it before saving. Or hold
              <kbd>Super</kbd> instead of <kbd>Alt</kbd>.
            </p>
            <h3 class="lp-h3">Your colors</h3>
            <p class="lp-lead">
              A theme of your own is a short file in
              <code>~/.config/rozi/themes/</code> that lists only the colors it
              changes. While it is active, rozi reloads it each time you save.
            </p>
            <p class="lp-links">
              <a class="lp-more" :href="withBase('/configuration')">Configuration →</a>
              <a class="lp-more lp-more-next" :href="withBase('/keybindings#edit-keybindings-in-rozi')"
                >Edit keybindings →</a
              >
            </p>
          </div>
          <ConfigTabs />
        </div>
      </section>

      <section class="lp-section">
        <header class="lp-head">
          <h2>Motion</h2>
          <p class="lp-head-note">Five pane styles · one switch turns it all off</p>
        </header>
        <div class="lp-two lp-capture">
          <div>
            <p class="lp-lead">
              Panes arrive and leave with one of five effects, chosen separately
              for opening and closing, and workspaces slide past one another as
              you switch between them. Pictures in panes take part too: a
              portal clips them and particles scatter them.
            </p>
            <p class="lp-lead">
              Prefer a still screen? <code>[animations] enabled = false</code>
              turns every animation off at once, and
              <b>Settings › General › Animations</b> has a switch for each one.
            </p>
            <a
              class="lp-more"
              :href="withBase('/layouts-and-panes#pane-open-and-close-animation-styles')"
              >Animation styles →</a
            >
            <div class="rz-swap lp-motion-code">
              <div
                v-for="(clip, index) in MOTION_CLIPS"
                :key="clip.label"
                class="lp-code"
                :class="{ active: index === motionClip }"
                :aria-hidden="index !== motionClip"
              >
                <pre><code v-html="highlightToml(clip.code)"></code></pre>
              </div>
            </div>
          </div>
          <ClipGallery
            v-model:active="motionClip"
            :clips="MOTION_CLIPS"
            title="~/src/rozi — api"
          />
          <!-- Stacked, the lines follow the clip and its tabs, as the themes
               gallery's caption does, rather than sitting above them. -->
          <div class="rz-swap lp-motion-code-under">
            <div
              v-for="(clip, index) in MOTION_CLIPS"
              :key="clip.label"
              class="lp-code"
              :class="{ active: index === motionClip }"
            >
              <pre><code v-html="highlightToml(clip.code)"></code></pre>
            </div>
          </div>
        </div>
      </section>

      <section class="lp-section">
        <header class="lp-head">
          <h2>First five minutes</h2>
          <p class="lp-head-note">
            Two ways to every key · {{ stats.commands }} rebindable commands
          </p>
        </header>
        <ol class="lp-flow lp-first">
          <li v-for="[keys, step] in firstSteps" :key="step">
            <span class="lp-first-keys"><code v-for="key in keys" :key="key">{{ key }}</code></span
            ><span>{{ step }}</span>
          </li>
        </ol>
        <PaneLab />
      </section>

      <section class="lp-section">
        <header class="lp-head">
          <h2>Extensions are ordinary programs</h2>
          <p class="lp-head-note">Any language · public protocol · api = 1</p>
        </header>

        <ol class="lp-flow">
          <li v-for="[cmd, step] in authorLoop" :key="cmd">
            <code>{{ cmd }}</code><span>{{ step }}</span>
          </li>
        </ol>

        <div class="lp-ext">
          <div class="lp-code">
            <pre><code v-html="EXTENSION_SAMPLE"></code></pre>
          </div>
          <div class="lp-ext-api">
            <h3 class="lp-h3">Public commands</h3>
            <dl class="lp-defs">
              <template v-for="[name, desc] in extensionSurfaces" :key="name">
                <dt><code>{{ name }}</code></dt>
                <dd>{{ desc }}</dd>
              </template>
            </dl>
          </div>
        </div>

        <h3 class="lp-h3">Worked examples</h3>
        <div class="lp-examples">
          <a
            v-for="[name, desc] in exampleExtensions"
            :key="name"
            class="lp-example"
            :href="`${EXAMPLES}/${name}`"
            target="_blank"
            rel="noopener noreferrer"
          >
            <b>{{ name }} ↗</b>
            <span>{{ desc }}</span>
          </a>
        </div>
        <a class="lp-more" :href="withBase('/recipes')"
          >Write an extension →</a
        >
      </section>

      <section id="script-it" class="lp-section">
        <header class="lp-head">
          <h2>Script it, or let your agents talk</h2>
          <p class="lp-head-note">One CLI · JSON when piped · no window needed</p>
        </header>
        <div class="lp-two lp-script">
          <div>
            <h3 class="lp-h3">Every pane is scriptable</h3>
            <p class="lp-lead">
              What you do with keys, a script does with the <code>rozi</code>
              command: open panes, type into them, wait for what they print,
              and read it back as text or a picture. Piped, it answers in JSON.
              <code>--session</code> drives a session with no window open, and
              <code>--remote</code> one on another machine.
            </p>
            <SnipTabs label="Scripting tasks" :snips="SCRIPT_SNIPS" more="Scripting" />
            <p class="lp-links">
              <a class="lp-more" :href="withBase('/control')">Control CLI →</a>
              <a class="lp-more lp-more-next" :href="withBase('/recipes')">Recipes →</a>
            </p>
          </div>
          <div>
            <h3 class="lp-h3">Agents ask agents</h3>
            <p class="lp-lead">
              Coding agents use the same command to work together. One asks
              another for a review and carries on; rozi types the request in
              once the other agent is free, and brings the answer back.
              <code>rozi skill install</code> teaches an agent how.
            </p>
            <AgentTalk />
            <p class="lp-links">
              <a class="lp-more" :href="withBase('/agents#ask-another-agent')"
                >Ask another agent →</a
              >
              <a class="lp-more lp-more-next" :href="withBase('/agent-skill')"
                >Agent skill →</a
              >
            </p>
          </div>
        </div>
      </section>

      <section class="lp-section">
        <header class="lp-head">
          <h2>Screenshots and recordings</h2>
          <p class="lp-head-note">For agents, scripts, demos, and bug reports</p>
        </header>
        <div class="lp-two lp-capture lp-shots">
          <div class="lp-shots-copy">
            <p class="lp-lead">
              <code>rozi capture-ui</code> returns the screen as rozi drew it:
              every pane, border, and overlay, and the images programs displayed.
              <code>rozi capture-pane</code> does the same for one pane, and works
              on a detached session too. Ask for plain text, ANSI, or a PNG, so a
              coding agent can look at what it is working in.
            </p>
            <p class="lp-lead">
              <code>rozi record</code> keeps a pane's screen over time, change by
              change. The session records it, so it carries on after you detach:
              review in the morning what an agent did overnight. Record the whole
              window instead for a demo, then replay it in a terminal or export a
              GIF, a video, or an asciinema cast.
            </p>
            <p class="lp-links">
              <a class="lp-more" :href="withBase('/control#capturing-the-whole-ui')"
                >Capturing the screen →</a
              >
              <a class="lp-more lp-more-next" :href="withBase('/recording')"
                >Recording →</a
              >
            </p>
          </div>
          <ClipGallery :clips="CAPTURE_CLIP" title="~/src/rozi — api" />
          <div class="lp-code">
            <pre><code v-html="CAPTURE_CODE"></code></pre>
          </div>
          <div class="lp-code">
            <pre><code v-html="RECORD_CODE"></code></pre>
          </div>
        </div>
      </section>

      <section class="lp-section">
        <header class="lp-head">
          <h2>Feature index</h2>
          <p class="lp-head-note">Everything in v{{ theme.roziVersion }}</p>
        </header>
        <div class="lp-index">
          <article v-for="group in catalog" :key="group.title" class="lp-area">
            <div class="lp-area-head">
              <h3>{{ group.title }}</h3>
              <a :href="withBase(group.link)">{{ group.linkText }} →</a>
            </div>
            <p class="lp-area-names">
              <span class="lp-names">
                <span v-for="name in group.names" :key="name" class="lp-name"
                  ><span class="lp-dot" aria-hidden="true">·</span>{{ name }}</span
                >
              </span>
            </p>
          </article>
        </div>
      </section>

      <!-- Read out of the sidebar, so this list cannot fall behind the docs -
           see the script block. -->
      <section class="lp-section lp-docs">
        <header class="lp-head">
          <h2>Documentation</h2>
          <p class="lp-head-note">
            {{ docPages }} pages, all in the repository
          </p>
        </header>
        <div class="lp-doc-index">
          <div v-for="group in docGroups" :key="group.text" class="lp-doc-group">
            <h3>{{ group.text }}</h3>
            <ul>
              <li v-for="page in group.items" :key="page.link">
                <a :href="withBase(page.link)">{{ page.text }}</a>
              </li>
            </ul>
          </div>
        </div>
      </section>
    </main>

    <!-- Small marks drifting in the side margins: they shy away from the
         pointer, and a click sends one spinning off. -->
    <DriftMarks />

    <SiteFooter />
  </div>
</template>
