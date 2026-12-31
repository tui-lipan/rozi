use super::*;
use tui_lipan::{ItemDescription, ListItemGutter, SearchEntry, SearchHighlight};

use std::borrow::Cow;

pub(crate) type OverlayItemRenderer<T> =
    Arc<dyn Fn(&SearchItem<T>, &SearchHighlight) -> Option<ListItem>>;
pub(crate) type OverlayGutterRenderer<T> =
    Arc<dyn Fn(&SearchItem<T>, &SearchHighlight) -> Option<ListItemGutter>>;
pub(crate) type OverlayItemKey<T> = fn(&SearchItem<T>) -> Arc<str>;

/// Blank columns between a picker row's label and its right-aligned description.
pub(crate) const PICKER_DESCRIPTION_GAP: u16 = 2;

pub(super) fn picker_description(description: impl AsRef<str>) -> ItemDescription {
    ItemDescription::new().right(description.as_ref().to_string())
}

/// Leave eight list rows before making room for the selection's description. Reserve the
/// gap and both lines even for a short or missing description so navigation keeps the list still.
pub(super) fn picker_list_layout(
    ctx: &Context<AppRoot>,
    modal_width: u16,
    chrome_rows: u16,
    rows: usize,
    description: Option<&str>,
) -> (u16, Option<Element>) {
    const ROOMY_LIST: u16 = 8;
    const DESCRIPTION_ROWS: u16 = 1 + 2;
    let viewport = ctx.viewport();
    let mut cap =
        (viewport.h * ACTION_PALETTE_MAX_HEIGHT_PERCENT / 100).saturating_sub(chrome_rows);
    let summary = if viewport.w >= modal_width && cap >= ROOMY_LIST + DESCRIPTION_ROWS {
        cap -= DESCRIPTION_ROWS;
        let mut block = HStack::new()
            .height(Length::Px(DESCRIPTION_ROWS))
            .padding((1, 1, 0, 1));
        if let Some(text) = description {
            block = block.child(picker_description_text(&ctx.state.theme, text));
        }
        Some(block.into())
    } else {
        None
    };
    let list_rows = u16::try_from(rows).unwrap_or(u16::MAX).clamp(1, cap.max(3));
    (list_rows, summary)
}

pub(super) fn picker_description_text(theme: &Theme, text: &str) -> Text {
    Text::new(text)
        .overflow(Overflow::Wrap)
        .width(Length::Flex(1))
        .style(fg_only(&theme.muted).italic())
}

pub(super) fn picker_row(
    label: impl IntoIterator<Item = Span>,
    description: impl Into<Arc<str>>,
    description_style: Style,
) -> ListItem {
    let item = ListItem::from_spans(label);
    let description = description.into();
    if description.is_empty() {
        item
    } else {
        item.description(description)
            .description_style(description_style)
            .primary_truncate_description_first(true)
            .primary_description_gap(PICKER_DESCRIPTION_GAP)
    }
}

/// Armed second-press row shared by destructive and cautionary picker actions.
pub(super) fn render_pending_confirm_item(
    label: &str,
    accent: Color,
    cue: &str,
    strike: bool,
) -> ListItem {
    let fg = readable_text_color(None, accent);
    let label_style = if strike {
        Style::new().fg(fg).strikethrough()
    } else {
        Style::new().fg(fg).bold()
    };
    picker_row(
        [Span::new(label).style(label_style)],
        cue,
        Style::new().fg(fg).italic(),
    )
    .style(Style::new().bg(accent).fg(fg))
}

#[derive(Clone)]
pub(crate) struct ConfirmCue {
    pub cue: String,
    pub accent: Color,
    pub strike: bool,
}

/// The key every picker uses for its destructive row action. See [`OverlayAction::destructive`].
const DESTRUCTIVE_KEY: &str = "ctrl-k";

#[derive(Clone)]
pub(crate) struct OverlayAction {
    pub key: KeyBinding,
    pub label: String,
    pub msg: Msg,
    pub enabled: bool,
    pub intercept: bool,
    pub hint: bool,
    pub confirm: Option<ConfirmCue>,
}

impl OverlayAction {
    pub(crate) fn new(key: &str, label: impl Into<String>, msg: Msg, enabled: bool) -> Self {
        Self {
            key: KeyBinding::from_str(key).expect("built-in overlay key parses"),
            label: label.into(),
            msg,
            enabled,
            intercept: true,
            hint: true,
            confirm: None,
        }
    }

    pub(crate) fn try_new(
        key: &str,
        label: impl Into<String>,
        msg: Msg,
        enabled: bool,
    ) -> Option<Self> {
        Some(Self {
            key: KeyBinding::from_str(key).ok()?,
            label: label.into(),
            msg,
            enabled,
            intercept: true,
            hint: true,
            confirm: None,
        })
    }

    /// A kill, remove, delete, or forget action on the selected row. Every picker binds these to
    /// [`DESTRUCTIVE_KEY`]: the first press arms the action and shows `again to <label>`, the second
    /// runs it.
    pub(crate) fn destructive(
        ctx: &Context<AppRoot>,
        label: impl Into<String>,
        msg: Msg,
        enabled: bool,
        armed: bool,
    ) -> Self {
        let label = label.into();
        let cue = format!("again to {label}");
        Self::new(DESTRUCTIVE_KEY, label, msg, enabled).confirm_if(
            armed,
            cue,
            ctx.state.theme.status.error,
            true,
        )
    }

    /// Replace the armed cue when the default `again to <label>` hides a consequence.
    pub(crate) fn with_confirm_cue(mut self, cue: impl Into<String>) -> Self {
        if let Some(confirm) = self.confirm.as_mut() {
            confirm.cue = cue.into();
        }
        self
    }

    /// Let the footer hint carry the armed cue, for a surface such as a report that has no selected
    /// row to show it.
    pub(crate) fn cue_in_hint(mut self) -> Self {
        if let Some(confirm) = self.confirm.as_ref() {
            self.label = confirm.cue.clone();
        }
        self
    }

    /// Show the action in the footer but let SearchPalette activate the visible row.
    pub(crate) fn hint_only(mut self) -> Self {
        self.intercept = false;
        self
    }

    /// Keep the key interceptor without advertising it in the footer.
    pub(crate) fn hide_hint(mut self) -> Self {
        self.hint = false;
        self
    }

    pub(super) fn shows_hint(&self) -> bool {
        self.enabled && self.hint
    }

    pub(crate) fn confirm(mut self, cue: impl Into<String>, accent: Color, strike: bool) -> Self {
        self.confirm = Some(ConfirmCue {
            cue: cue.into(),
            accent,
            strike,
        });
        self
    }

    pub(crate) fn confirm_if(
        self,
        armed: bool,
        cue: impl Into<String>,
        accent: Color,
        strike: bool,
    ) -> Self {
        if armed {
            self.confirm(cue, accent, strike)
        } else {
            self
        }
    }
}

/// The footer for `actions`. Each pill is clickable and sends the same message its key does, so a
/// `confirm` action still arms on the first click and fires on the second.
pub(crate) fn overlay_hints(ctx: &Context<AppRoot>, actions: &[OverlayAction]) -> Element {
    let mut row = hint_row();
    let mut any = false;
    for action in actions.iter().filter(|action| action.shows_hint()) {
        any = true;
        row = row.child(hint_button(
            ctx,
            &action.label,
            &action.key.label(),
            action.msg.clone(),
        ));
    }
    if any {
        row.into()
    } else {
        Text::new("").into()
    }
}

pub(crate) fn overlay_interceptor(ctx: &Context<AppRoot>, actions: &[OverlayAction]) -> KeyHandler {
    let actions = overlay_action_keys(actions);
    ctx.link()
        .key_handler(move |key| matching_action(&actions, key))
}

/// The keys `actions` listen for, for a widget whose own handler has more to do than run them.
pub(super) fn overlay_action_keys(actions: &[OverlayAction]) -> Vec<(KeyBinding, Msg)> {
    actions
        .iter()
        .filter(|action| action.enabled && action.intercept)
        .map(|action| (action.key.clone(), action.msg.clone()))
        .collect()
}

pub(super) fn matching_action(actions: &[(KeyBinding, Msg)], key: KeyEvent) -> Option<Msg> {
    actions
        .iter()
        .find(|(binding, _)| binding.matches_sequence(&[key]))
        .map(|(_, msg)| msg.clone())
}

/// Pages of an [`OverlayPalette`], drawn below the query, above the results.
///
/// The palette starts over on each page, from the caller's query and highlight.
pub(crate) struct OverlayTabs {
    labels: Vec<String>,
    active: usize,
    select: fn(usize) -> Msg,
    has_all: bool,
    pin_last: bool,
}

impl OverlayTabs {
    pub(crate) fn new(labels: Vec<String>, active: usize, select: fn(usize) -> Msg) -> Self {
        Self {
            labels,
            active,
            select,
            has_all: false,
            pin_last: false,
        }
    }

    /// One page contains exactly the union of all other pages. Hide redundant navigation until two
    /// category pages exist, without relying on their labels.
    pub(crate) fn with_all(mut self) -> Self {
        self.has_all = true;
        self
    }

    /// Keep the last page at the right edge, apart from the others and in view while they scroll:
    /// it lists something else than they do. Stepping through the pages still reaches it last.
    pub(crate) fn with_last_pinned(mut self) -> Self {
        self.pin_last = true;
        self
    }

    /// Tab and Shift+Tab, or Left and Right, step through the pages, wrapping, as they do on every
    /// tabbed picker.
    pub(super) fn interceptor(&self, ctx: &Context<AppRoot>) -> KeyHandler {
        let count = self.labels.len();
        let active = self.active;
        let select = self.select;
        ctx.link().key_handler(move |key| {
            let direction = key.left_alt_arrow();
            let plain =
                direction.is_some() || (!key.mods.ctrl && !key.mods.alt && !key.mods.super_key);
            if count < 2 || !plain {
                return None;
            }
            match direction.unwrap_or(key.code) {
                KeyCode::Tab if !key.mods.shift => Some(select((active + 1) % count)),
                KeyCode::BackTab | KeyCode::Tab => Some(select((active + count - 1) % count)),
                KeyCode::Right if !key.mods.shift => Some(select((active + 1) % count)),
                KeyCode::Left if !key.mods.shift => Some(select((active + count - 1) % count)),
                _ => None,
            }
        })
    }

    /// The tab row and the blank row under it.
    pub(super) fn strip(&self, ctx: &Context<AppRoot>) -> VStack {
        let select = self.select;
        let labels = self.labels.iter().map(String::as_str).collect::<Vec<_>>();
        let last = labels.len().saturating_sub(1);
        let (pages, pinned) = labels.split_at(if self.pin_last { last } else { labels.len() });
        // Each bar counts its own tabs from zero, and highlights none when the page is in the other.
        let bar = |labels: &[&str], first: usize| {
            picker_tab_bar(
                ctx,
                labels,
                self.active
                    .checked_sub(first)
                    .filter(|tab| *tab < labels.len()),
                ctx.link()
                    .callback(move |event: TabsEvent| select(first + event.index)),
            )
        };
        let mut row = HStack::new().height(Length::Px(1)).child(bar(pages, 0));
        if !pinned.is_empty() {
            row = row.child(bar(pinned, last).width(Length::Auto));
        }
        VStack::new()
            .height(Length::Auto)
            .child(row)
            .child(Spacer::new().height(Length::Px(1)))
    }
}

pub(crate) struct OverlayPalette<'a, T> {
    title: Cow<'a, str>,
    header_right: Option<Cow<'a, str>>,
    key: &'static str,
    close: Msg,
    width: u16,
    placeholder: Cow<'a, str>,
    entries: Vec<SearchEntry<T>>,
    actions: Vec<OverlayAction>,
    armed_row: Option<T>,
    selected: Option<usize>,
    initial_query: Cow<'a, str>,
    empty_text: Option<Cow<'a, str>>,
    preserve_groups: Option<bool>,
    preserve_item_order: bool,
    on_query_change: Option<Callback<Arc<str>>>,
    on_highlight: Option<Callback<Option<SearchEvent<T>>>>,
    on_select: Option<Callback<SearchEvent<T>>>,
    on_activate: Option<Callback<SearchEvent<T>>>,
    on_context_menu: Option<Callback<(SearchEvent<T>, MouseEvent)>>,
    render_item: Option<OverlayItemRenderer<T>>,
    item_gutter: Option<OverlayGutterRenderer<T>>,
    fallback_interceptor: Option<KeyHandler>,
    tabs: Option<OverlayTabs>,
    reset_key: Option<String>,
    item_key: Option<OverlayItemKey<T>>,
    description_wins: Option<Length>,
    detail: Option<Element>,
    depth: u16,
    spotlight: Option<Vec<Key>>,
}

impl<'a, T: Clone + PartialEq + 'static> OverlayPalette<'a, T> {
    pub(crate) fn new(
        title: impl Into<Cow<'a, str>>,
        key: &'static str,
        close: Msg,
        width: u16,
    ) -> Self {
        Self {
            title: title.into(),
            header_right: None,
            key,
            close,
            width,
            placeholder: Cow::Borrowed("Search…"),
            entries: Vec::new(),
            actions: Vec::new(),
            armed_row: None,
            selected: None,
            initial_query: Cow::Borrowed(""),
            empty_text: None,
            preserve_groups: None,
            preserve_item_order: false,
            on_query_change: None,
            on_highlight: None,
            on_select: None,
            on_activate: None,
            on_context_menu: None,
            render_item: None,
            item_gutter: None,
            fallback_interceptor: None,
            tabs: None,
            reset_key: None,
            item_key: None,
            description_wins: None,
            detail: None,
            depth: 0,
            spotlight: None,
        }
    }

    /// Dim what is beneath with the picker's own backdrop, keeping the widgets `keys` names lit.
    /// See [`wrap_palette_spotlit`].
    pub(crate) fn spotlight(mut self, keys: Vec<Key>) -> Self {
        self.spotlight = Some(keys);
        self
    }

    /// Let row descriptions win the row over labels, down to `min_label` of it.
    ///
    /// For pickers whose description carries the state worth reading (a session's agents, a
    /// host's failure) beside a label that can run long (`name@host`). A description that fits is
    /// never cut, so a long one starts right after a short label; past that the label keeps
    /// `min_label` of the row. Rows from a custom renderer set this themselves.
    pub(crate) fn description_wins(mut self, min_label: Length) -> Self {
        self.description_wins = Some(min_label);
        self
    }

    /// Identify rows across refreshes by something other than label and aliases. The shared key
    /// needs those to be unique; a picker whose rows can share both, but whose values are stable
    /// identities, keys by value instead so the cursor stays on the row it was on.
    /// A line about the highlighted row, between the results and the hints. See
    /// [`detail_line`](super::common::detail_line).
    pub(crate) fn detail(mut self, detail: Option<Element>) -> Self {
        self.detail = detail;
        self
    }

    /// Stack this picker `depth` layers above the one it was opened from, which stays on screen
    /// beneath it. See [`nest_modal`].
    pub(crate) fn nested(mut self, depth: u16) -> Self {
        self.depth = depth;
        self
    }

    pub(crate) fn item_key(mut self, key: OverlayItemKey<T>) -> Self {
        self.item_key = Some(key);
        self
    }

    pub(crate) fn reset_key(mut self, key: impl Into<String>) -> Self {
        self.reset_key = Some(key.into());
        self
    }

    /// Show `tabs` below the query. `entries`, `selected`, and `initial_query` then describe the
    /// active page only.
    pub(crate) fn tabs(mut self, tabs: OverlayTabs) -> Self {
        self.tabs = (!tabs.has_all || tabs.labels.len() > 2).then_some(tabs);
        self
    }

    pub(crate) fn placeholder(mut self, placeholder: impl Into<Cow<'a, str>>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub(crate) fn header_right(mut self, header: impl Into<Cow<'a, str>>) -> Self {
        self.header_right = Some(header.into());
        self
    }

    pub(crate) fn entries(mut self, entries: Vec<SearchEntry<T>>) -> Self {
        self.entries = entries;
        self
    }

    pub(crate) fn actions(mut self, actions: Vec<OverlayAction>) -> Self {
        self.actions = actions;
        self
    }

    pub(crate) fn armed_row(mut self, armed_row: Option<T>) -> Self {
        self.armed_row = armed_row;
        self
    }

    pub(crate) fn selected(mut self, selected: Option<usize>) -> Self {
        self.selected = selected;
        self
    }

    pub(crate) fn initial_query(mut self, query: impl Into<Cow<'a, str>>) -> Self {
        self.initial_query = query.into();
        self
    }

    pub(crate) fn empty_text(mut self, text: impl Into<Cow<'a, str>>) -> Self {
        self.empty_text = Some(text.into());
        self
    }

    pub(crate) fn preserve_groups(mut self, preserve: bool) -> Self {
        self.preserve_groups = Some(preserve);
        self
    }

    /// Keep matching rows in the order given instead of ranking them, for a list whose source
    /// has already ranked it.
    pub(crate) fn preserve_item_order(mut self, preserve: bool) -> Self {
        self.preserve_item_order = preserve;
        self
    }

    pub(crate) fn on_query_change(mut self, callback: Callback<Arc<str>>) -> Self {
        self.on_query_change = Some(callback);
        self
    }

    pub(crate) fn on_highlight(mut self, callback: Callback<Option<SearchEvent<T>>>) -> Self {
        self.on_highlight = Some(callback);
        self
    }

    pub(crate) fn on_select(mut self, callback: Callback<SearchEvent<T>>) -> Self {
        self.on_select = Some(callback);
        self
    }

    /// A right click on a row, which leaves the highlight where it is. Only set while
    /// `[mouse] context_menus` is on.
    pub(crate) fn on_context_menu(
        mut self,
        ctx: &Context<AppRoot>,
        callback: Callback<(SearchEvent<T>, MouseEvent)>,
    ) -> Self {
        if ctx.state.config.mouse.context_menus {
            self.on_context_menu = Some(callback);
        }
        self
    }

    pub(crate) fn on_activate(mut self, callback: Callback<SearchEvent<T>>) -> Self {
        self.on_activate = Some(callback);
        self
    }

    pub(crate) fn render_item(mut self, renderer: OverlayItemRenderer<T>) -> Self {
        self.render_item = Some(renderer);
        self
    }

    pub(crate) fn item_gutter(mut self, renderer: OverlayGutterRenderer<T>) -> Self {
        self.item_gutter = Some(renderer);
        self
    }

    pub(crate) fn fallback_interceptor(mut self, interceptor: KeyHandler) -> Self {
        self.fallback_interceptor = Some(interceptor);
        self
    }

    pub(crate) fn render(self, ctx: &Context<AppRoot>) -> Element {
        self.render_with_preview(ctx, None)
    }

    pub(crate) fn render_with_preview(
        self,
        ctx: &Context<AppRoot>,
        preview: Option<(u16, Element)>,
    ) -> Element {
        let Self {
            title,
            header_right,
            key,
            close,
            width,
            placeholder,
            entries,
            actions,
            armed_row,
            selected,
            initial_query,
            empty_text,
            preserve_groups,
            preserve_item_order,
            on_query_change,
            on_highlight,
            on_select,
            on_activate,
            on_context_menu,
            render_item,
            item_gutter,
            fallback_interceptor,
            tabs,
            reset_key,
            item_key,
            description_wins,
            detail,
            depth,
            spotlight,
        } = self;

        let confirm = armed_row.as_ref().and_then(|_| {
            actions
                .iter()
                .filter(|action| action.enabled)
                .find_map(|action| action.confirm.clone())
        });
        let has_gutter = item_gutter.is_some();
        let (cap_left, _) = crate::view::picker_selection_cap_glyphs(&ctx.state.config);
        let mut palette = shared_search_palette::<T>(ctx, Length::Auto, false)
            .entries(entries)
            .placeholder(placeholder.into_owned())
            .initial_query(initial_query.into_owned())
            .initial_selected_item_index(selected)
            .preserve_item_order(preserve_item_order);
        if let Some(callback) = on_highlight {
            palette = palette.on_highlight(callback);
        }
        if let Some(key) = item_key {
            palette = palette.item_key(key);
        }
        if let Some(callback) = on_context_menu {
            palette = palette.on_context_menu(callback);
        }
        if let Some(min_label) = description_wins {
            palette = palette
                .primary_truncate_description_first(false)
                .primary_min_label_width(min_label);
        }
        palette = apply_palette_options(
            palette,
            empty_text,
            preserve_groups,
            on_query_change,
            on_select,
            on_activate,
            item_gutter,
        );
        if has_gutter {
            palette = palette
                .list_item_horizontal_padding((0, 1, 0, 0))
                .empty_text_padding((0, 0, 0, 1))
                .list_unselected_symbol(" ");
            if cap_left.is_empty() {
                let pad_symbol_style = picker_selection(&ctx.state.theme, None).row;
                palette = palette
                    .list_selection_symbol(" ")
                    .list_selection_symbol_style(pad_symbol_style)
                    .list_unfocused_selection_symbol_style(pad_symbol_style);
            }
        }
        palette = apply_item_rendering(
            palette,
            &ctx.state.theme,
            armed_row,
            confirm,
            render_item,
            cap_left.is_empty(),
        );

        // Caller actions come first, so a producer may claim Tab for itself.
        let mut interceptors = vec![overlay_interceptor(ctx, &actions)];
        interceptors.extend(tabs.as_ref().map(|tabs| tabs.interceptor(ctx)));
        interceptors.extend(fallback_interceptor);
        let interceptor = if interceptors.len() == 1 {
            interceptors.remove(0)
        } else {
            KeyHandler::new(move |key| interceptors.iter().any(|handler| handler.handle(key)))
        };
        palette = palette.input_key_interceptor(interceptor);

        let mut body = VStack::new().height(Length::Auto);
        if let Some(tabs) = tabs {
            // Reset rather than remount: each page brings its own query and highlight, but the tab
            // strip above them has to keep its scroll position.
            palette = palette
                .reset_key(reset_key.unwrap_or_else(|| tabs.active.to_string()))
                .results_header(tabs.strip(ctx));
        } else if let Some(reset_key) = reset_key {
            palette = palette.reset_key(reset_key);
        }
        let mut width = width;
        // Keep the search field mounted across resizes, even when the side panel disappears.
        if let Some((extra, panel)) = preview {
            let row = if extra == 0 {
                HStack::new().height(Length::Auto).child(palette)
            } else {
                let list = palette
                    .width(Length::Px(width.saturating_sub(2)))
                    .height(Length::Flex(1));
                width += extra;
                let height =
                    (ctx.viewport().h * ACTION_PALETTE_MAX_HEIGHT_PERCENT / 100).saturating_sub(2);
                body = body.height(Length::Px(height));
                HStack::new()
                    .child(list)
                    .child(Divider::vertical().style(fg_only(&ctx.state.theme.border)))
                    .child(panel)
            };
            body = body.child(row);
        } else {
            body = body.child(palette);
        }
        if let Some(detail) = detail {
            body = body.child(detail);
        }
        if actions.iter().any(OverlayAction::shows_hint) {
            body = body.child(overlay_hints(ctx, &actions));
        }

        wrap_palette_spotlit(
            ctx,
            title,
            header_right,
            key,
            close,
            body,
            Length::Px(width),
            depth,
            spotlight,
        )
    }
}

pub(super) fn apply_palette_options<T: Clone + PartialEq + 'static>(
    mut palette: SearchPalette<T>,
    empty_text: Option<Cow<'_, str>>,
    preserve_groups: Option<bool>,
    on_query_change: Option<Callback<Arc<str>>>,
    on_select: Option<Callback<SearchEvent<T>>>,
    on_activate: Option<Callback<SearchEvent<T>>>,
    item_gutter: Option<OverlayGutterRenderer<T>>,
) -> SearchPalette<T> {
    if let Some(text) = empty_text {
        palette = palette.empty_text(text.into_owned());
    }
    if let Some(preserve) = preserve_groups {
        palette = palette.preserve_groups(preserve);
    }
    if let Some(callback) = on_query_change {
        palette = palette.on_query_change(callback);
    }
    if let Some(callback) = on_select {
        palette = palette.sync_selection(true).on_select(callback);
    }
    if let Some(callback) = on_activate {
        palette = palette.on_activate(callback);
    }
    if let Some(gutter) = item_gutter {
        palette = palette.item_gutter(gutter);
    }
    palette
}

pub(super) fn apply_item_rendering<T: Clone + PartialEq + 'static>(
    mut palette: SearchPalette<T>,
    theme: &Theme,
    armed_row: Option<T>,
    confirm: Option<ConfirmCue>,
    render_item: Option<OverlayItemRenderer<T>>,
    padded_selection: bool,
) -> SearchPalette<T> {
    if let Some(confirm) = confirm.as_ref() {
        let selection = picker_selection(theme, Some(confirm.accent));
        palette = palette
            .list_selection_style(selection.row)
            .list_unfocused_selection_style(selection.row);
        palette = if padded_selection {
            palette
                .list_selection_symbol_style(selection.row)
                .list_unfocused_selection_symbol_style(selection.row)
        } else {
            palette.list_selection_symbol_style(selection.cap)
        };
    }
    if armed_row.is_none() && render_item.is_none() {
        return palette;
    }
    palette.render_item(Arc::new(move |item, highlight| {
        if armed_row.as_ref() == Some(&item.value)
            && let Some(confirm) = confirm.as_ref()
        {
            return Some(render_pending_confirm_item(
                item.label.as_ref(),
                confirm.accent,
                &confirm.cue,
                confirm.strike,
            ));
        }
        render_item
            .as_ref()
            .and_then(|renderer| renderer(item, highlight))
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wrap_palette(
    ctx: &Context<AppRoot>,
    title: Cow<'_, str>,
    header_right: Option<Cow<'_, str>>,
    key: &'static str,
    close: Msg,
    body: VStack,
    width: Length,
    depth: u16,
) -> Element {
    wrap_palette_spotlit(
        ctx,
        title,
        header_right,
        key,
        close,
        body,
        width,
        depth,
        None,
    )
}

/// [`wrap_palette`], optionally pointing at something behind the dialog. With `spotlight`, the
/// dialog dims the screen with its own backdrop rather than leaving that to the session layer
/// (see [`crate::state::State::dialog_owns_backdrop`]), so the widgets it names stay lit.
#[allow(clippy::too_many_arguments)]
pub(super) fn wrap_palette_spotlit(
    ctx: &Context<AppRoot>,
    title: Cow<'_, str>,
    header_right: Option<Cow<'_, str>>,
    key: &'static str,
    close: Msg,
    body: VStack,
    width: Length,
    depth: u16,
    spotlight: Option<Vec<Key>>,
) -> Element {
    let name = title.to_string();
    let modal = match header_right {
        None => action_palette_modal_with_width(ctx, &title, 0)
            .width(width)
            .child(body),
        Some(header_right) => {
            let panel: Element = Frame::new()
                .title(title.into_owned())
                .title_right(header_right.into_owned())
                .title_style(modal_title_style(rozi_chrome(&ctx.state.theme)))
                .border_style(overlay_border_style(ctx))
                .padding(0)
                .style(Style::new().bg(ctx.state.theme.surface.element))
                .height(Length::Auto)
                .child(body)
                .into();
            Modal::new()
                .animation(crate::view::animation::picker_animation_for_ctx(ctx))
                .width(width)
                .height(Length::Auto)
                .max_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
                .reserve_height(Length::Percent(ACTION_PALETTE_MAX_HEIGHT_PERCENT))
                .border(false)
                .padding(0)
                .frame_style(Style::new().bg(ctx.state.theme.surface.element))
                .child(panel)
        }
    };
    let modal = match spotlight {
        Some(keys) => modal.backdrop_style(owned_backdrop(ctx)).spotlight(keys),
        None => with_desktop_modal_backdrop(ctx, modal),
    };
    let modal = nest_modal(ctx, modal, depth).on_close(ctx.link().callback(move |_| close.clone()));
    crate::view::scripted(modal, key).semantic_name(name)
}

/// The backdrop of a dialog that dims the screen itself.
///
/// On a host that composites modal dimming, this is the same `dim_by` every other dialog uses, so
/// replacing Settings keeps that GPU dim. Otherwise it is the session layer's scrim fade, which
/// this dialog has just taken over. A sentinel backdrop still resolves through the scrim, so the
/// fade has a concrete color to blend toward.
fn owned_backdrop(ctx: &Context<AppRoot>) -> Style {
    if crate::view::animation::host_can_composite_modal_dim(ctx) {
        crate::view::desktop_modal_backdrop()
    } else {
        receding_tint(&ctx.state.theme)
    }
}

/// Stack a picker `depth` layers above the picker it was opened from, like a Settings choice:
/// each layer drops its top border one row below the one beneath and dims everything under it
/// once more. Depth 0 is a picker of its own.
fn nest_modal(ctx: &Context<AppRoot>, modal: Modal, depth: u16) -> Modal {
    if depth == 0 {
        return modal;
    }
    crate::view::stack_modal(ctx, modal, ACTION_PALETTE_MAX_HEIGHT_PERCENT, depth)
}

/// Shared category navigation. Query inputs retain keyboard focus while tabs accept clicks.
pub(super) fn picker_tabs(
    ctx: &Context<AppRoot>,
    labels: &[&str],
    active: usize,
    on_change: Callback<TabsEvent>,
) -> Element {
    picker_tab_bar(ctx, labels, Some(active), on_change).into()
}

fn picker_tab_bar(
    ctx: &Context<AppRoot>,
    labels: &[&str],
    active: Option<usize>,
    on_change: Callback<TabsEvent>,
) -> DraggableTabBar {
    let theme = &ctx.state.theme;
    let host = theme.surface.element;
    let strip = if ctx.state.config.pane.picker_tab_background {
        crate::view::strip_background(theme, false, host)
    } else {
        host
    };
    let caps = ctx
        .state
        .config
        .effective_cap_style(ctx.state.config.pane.picker_tab_style)
        .chars();
    crate::view::scrolling_tab_bar(theme, strip)
        .tabs(labels.iter().map(|label| DraggableTab::new(*label)))
        .selected(active)
        .draggable(false)
        .focusable(false)
        .tab_stop(false)
        .show_close_buttons(false)
        .height(Length::Px(1))
        .divider(' ')
        .caps(caps)
        .style(
            Style::new()
                .fg(crate::ops::theme::tab_strip_fg(theme, strip))
                .bg(strip),
        )
        .active_style(crate::view::active_tab_style(theme, false))
        .tab_hover_style(Style::new().transform_bg(crate::view::hover_lift()))
        .on_select(on_change)
}

pub(super) fn picker_divider(theme: &Theme) -> Element {
    Divider::horizontal()
        .join_frame(false)
        .style(fg_only(&theme.border))
        .into()
}

/// Frame shared by the tabbed Keybindings and Settings pickers.
pub(super) fn tabbed_picker_panel(
    ctx: &Context<AppRoot>,
    title: &str,
    height: Length,
    body: Element,
) -> Element {
    Frame::new()
        .title(title)
        .title_style(modal_title_style(rozi_chrome(&ctx.state.theme)))
        .border(true)
        .border_style(overlay_border_style(ctx))
        .style(Style::new().bg(ctx.state.theme.surface.element))
        .padding(0)
        .height(height)
        .child(body)
        .into()
}

/// Next selectable row after moving `delta` steps. Up/Down wrap like SearchPalette; Page/Home/End
/// still stop at the ends so a long grouped list does not jump a whole viewport on PageUp.
pub(super) fn stepped_selectable_row<T>(
    targets: &[Option<T>],
    current: Option<usize>,
    delta: isize,
    wrap: bool,
) -> Option<usize> {
    let matches: Vec<bool> = targets.iter().map(|target| target.is_some()).collect();
    List::step_matching(&matches, current.unwrap_or(0), delta, wrap)
}

#[cfg(test)]
mod tests {
    #[test]
    fn selectable_rows_wrap_on_arrows_and_clamp_on_paging() {
        let targets = [None, Some("a"), None, Some("b"), Some("c")];
        assert_eq!(
            super::stepped_selectable_row(&targets, Some(1), -1, true),
            Some(4)
        );
        assert_eq!(
            super::stepped_selectable_row(&targets, Some(4), 1, true),
            Some(1)
        );
        assert_eq!(
            super::stepped_selectable_row(&targets, Some(1), -1, false),
            Some(1)
        );
        assert_eq!(
            super::stepped_selectable_row(&targets, Some(4), 1, false),
            Some(4)
        );
        assert_eq!(
            super::stepped_selectable_row(&targets, Some(3), isize::MIN, false),
            Some(1)
        );
        assert_eq!(
            super::stepped_selectable_row(&targets, Some(1), isize::MAX, false),
            Some(4)
        );
    }
}
