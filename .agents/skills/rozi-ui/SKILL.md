---
name: rozi-ui
description: >-
  Build rozi components and wire state, messages, callbacks and focus. Use when changing
  tui-lipan views, dialogs, overlays, prompts, palettes, feedback, toasts or animation in rozi, and
  before designing any new screen: it shows the shared dialogs to reuse.
---

# Build a rozi view

Use the [application layers](../../../src/AGENTS.md). Check the version and features in
`Cargo.lock` and `Cargo.toml` before using framework APIs. Look up a widget's builders, defaults
and callbacks with `lipan describe <Widget>` from the [matching CLI](../../instructions/development.md#lipan-commands).
For generic components, see `.agents/skills/tui-lipan-app-builder/SKILL.md` in the sibling
tui-lipan checkout. Without that repository, use the pinned crate source and a nearby production view.

## Component and focus wiring

- Keep shared state in `AppRoot`. Extract a view helper returning `Element` for repeated chrome.
  Introduce a child `Component` when it owns state, lifecycle or messages. Pass immutable props
  and callbacks. Keep blocking work out of `view` and `update`. Use a keyed command with
  `TaskPolicy::LatestOnly` when a newer query supersedes an older one.
- Give dynamic children stable keys. Use `ctx.request_focus` and `ctx.has_focus_within_key` for
  focus routing. Preserve keyboard and mouse activation. Let unhandled input bubble to the
  parent. Editable widgets have first chance at paste.
- Key a dialog or a lone field with `view::scripted(element, key)`, so scenarios can address it as
  `#rozi-…`. The shared helpers already do. Never call `automation_id` directly: tui-lipan ends the
  client on a frame with two equal IDs, and `scripted` leaves them out of release builds. Skip
  anything that can be on screen twice, such as a pane during a session transition.
- Check sizing before changing the framework. Stacks and frames usually fill available space.
  Reserve fixed space for bars, use a frame only for chrome or clipping and avoid wrapping a
  scrolling widget in another scroller. Set foreground colors where needed.
- Sketch unsettled views with [rozi-ui-snapshot](../rozi-ui-snapshot/SKILL.md). Once a view is
  wired up, [check its flow on save](../rozi-ui-snapshot/SKILL.md#check-a-flow) and sweep the widths. For behavior
  tests render the real callbacks and focus targets per [testing](../../instructions/testing.md).

## Reuse the shared dialogs

Every overlay is one of the shapes below. Before you build a screen, read the matching `.txt`
in [the gallery](references/dialogs/) (open the `.png` for color, the selection pill and armed
states), then build on the same helper. Never hand-roll a modal, a button row or a hint footer.
Change a helper when every dialog of that kind should change.

| Shape | Helper | Gallery example |
| --- | --- | --- |
| Searchable list, grouped, key hints on the right | `shared_search_palette` in an `action_palette_modal` | `search-picker` (Commands) |
| List with tabs under the search | `OverlayPalette::tabs`, `tabbed_picker_panel` | `tabbed-picker` (Sessions) |
| Destructive row action, second press confirms | `OverlayAction::destructive` | `armed-row` (`Ctrl+K` on a session) |
| Settings rows with values | the Settings view and its choice editors | `settings-list` |
| Multiple fields with aligned labels and a focus marker | `CompactForm` in `view/overlays/form.rs` | `compact-form` (New launcher) |
| One text field | `prompt_overlay` with `PromptChrome` | `text-prompt` (Rename pane) |
| A question answered by choosing | `dialog_overlay` with `DialogChrome` and `DialogButton` | `choice-dialog` (Reset all keybindings) |
| An answer that takes a while to carry out | `TaskCard` in `ops::task_card` | `progress-dialog` (installing rozi on a host) |
| A card of prose with key actions | `styled_modal`, `overlay_hints`, `overlay_interceptor` | `card` (Words and keys, behind Welcome) |
| A result or problem the user cannot see [in place](#feedback-and-copy) | `notify_error`, `notify_warning`, `notify_info` in `pane::pty_events` | `toast` |

A modal opened over another overlay is layered: build it with `nested_action_palette_modal`,
`view::stack_modal`, or a prompt or dialog given `parent_reserve_percent`. Each pins the card
below the one beneath and dims everything behind it. Only an editor that previews its value on
the panes behind it uses `view::stack_preview_modal`, which places the card without the dim.
Never set `reserve_height` or a backdrop on a layered modal by hand.

Each example is a production view opened by the messages a user's keys send. After changing one
of these helpers, regenerate the gallery and commit its changes:
`cargo run --features ui-snapshot --example ui_sketches -- dialogs`. CI fails when the tool no
longer builds and warns when a `.txt` is out of date. Add a row and a scenario only for a new shape, not for another use of an old one.

## Keep the dialog while its answer is carried out

When a user agrees to something that takes more than a moment, such as an install, a key setup or
a copy, prefer the dialog changing into its own progress over closing it and leaving a toast. The
user is already looking there. Use [TaskCard](../../../src/state/task_card.rs): build the steps,
call `ops::task_card::start` before sending the answer, and report by the question's name with
`TaskAdvanced`, `TaskProgressed` and `task_card::end`. Copy
[remote_install.rs](../../../src/ops/remote_install.rs).

- Give both dialogs the card's key, title row and label column, so one card changes in place.
  Reserve the outcome's line from the start. Only the content moves on, never the card.
- Name real steps and show bytes when the work can count them. Never add a delay to show a step.
- On success the frame fades to the success color, light runs out once from the last step, and the
  card closes itself. Warnings and failures stay, with the reason in full, until closed.
- `Run in background` and `Esc` put the card away without stopping the work. Apply the
  [feedback rules](#feedback-and-copy) when it finishes.
- Prompts that ssh needs answered go over the card. Offers that can wait use `task_card::hold`.
- Skip progress for instant actions. A row spinner can show work continuing in the background.

## Add a picker

1. Store open state and selection in `src/state/`. Route select and activate messages from
   [msg.rs](../../../src/msg.rs) through [update](../../../src/update/mod.rs).
2. Handle activation in [overlays.rs](../../../src/update/overlays.rs). Disabled rows do
   nothing. After a settings change reopen the overlay, restore selection and reclaim focus.
   Use [overlay_return](../../../src/ops/overlay_return.rs) for nested overlays.
3. Register the [opening action](../../instructions/config-actions.md#bindings-and-settings).
4. Use [shared_search_palette](../../../src/view/mod.rs) with `action_palette_modal` for
   filtering, matching, scrolling, hover and navigation. Use `search_entries_with_groups`
   for grouped rows and `ItemDescription` for right-aligned status.
5. Use [OverlayPalette::tabs](../../../src/view/overlays/palette.rs) below the search divider
   and above results. Keep overflow arrows and scroll the active tab into view.
6. Build kill, remove, delete, forget and kick actions with `OverlayAction::destructive`. Keep
   the shared `ctrl-k` binding and error-colored second-press cue. Preserve Esc behavior without
   a footer hint. Call `hide_hint()` on an explicit Esc interceptor.

For a text prompt wrap [prompt_overlay](../../../src/view/overlays/prompts.rs). Use
`view::styled_modal` for a plain dialog.

## Feedback and copy

- Let a changed row, selection or badge confirm success. In **Ports…**, the first `Ctrl+K`
  arms the row and the second removes it. No toast is needed for either press.
- Confirm destructive actions before they run. Use a confirmation toast only when there is
  no inline cue or dialog. Keep lossless config normalization silent.
- Show failures, rejections and warnings in the relevant field, row or task card when it can
  explain the problem. Otherwise use a toast. If a warning also reports success, skip the
  separate success toast.
- Toast useful results the user cannot see, such as a clipboard write or a saved file's path.
  For async work, check visibility when the result arrives. The user may have filtered out
  the row, closed the picker or switched sessions.
- Check the same action with motion off. If a flash is the only confirmation, provide a
  fallback when the indicator is hidden or animations are disabled.
- Use rows, badges, terse labels and footer hints. Show `Enabled` or `Disabled` for booleans,
  grey unavailable rows with `disabled_reason`, and avoid checkbox glyphs.
- Add shared words, markers and separators to [vocabulary.rs](../../../src/view/vocabulary.rs).
  Preserve the same meaning on every surface, hiding detail if space is tight. Capitalize
  built-in statuses (`Running`, `Stale lock`). Use lowercase for actions, counts and provenance.
  Preserve custom spelling. Join fields with ` · `, status first. Show remote sessions as
  `session@host`. Short forms such as `ctrl`, `follow` and `ro` fit compact status rows.
- Wrap typeable names in backticks. Use `ToastBody::new(message).hint(...)` for the next
  action and `ToastBody::verbatim` for paths.

## Motion

Use motion to answer the user: to show that work started, how far it is, and that it worked. Play
a celebration once, for a result the user waited for, and never delay input or the next step for it.
With `animations.enabled` off, show the same states without the movement.

Animate position and opacity while snapping terminal dimensions. Use paint-only effects for
color, tint, opacity and cell masks. Reserve view transitions for layout changes. Prepare
constant work once per frame and stop ticking at rest. Verify timing, curves, layering, images
and terminal allocation with [live captures](../rozi-visual/SKILL.md) before lowering cadence.
