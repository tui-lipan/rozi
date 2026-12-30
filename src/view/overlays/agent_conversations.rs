use std::collections::HashMap;
use std::rc::Rc;

use super::*;
use tui_lipan::{
    DecorationGlyph, Edge, EdgeDecoration, MarkdownSpacing, SearchEntry, SourceSpacing,
};

use crate::control::{AgentRequestState, AgentRequestSummary};
use crate::session::protocol::AgentRef;
use crate::state::{RequestText, TranscriptMessage};
use crate::view::agent_requests::{
    Conversation, agent_name, conversation_requests, conversations, has_left, is_follow_up,
    not_a_reply, pane_of, short_duration, state_word, transcript,
};
use crate::view::vocabulary::{AGENT_CLOSED, ASKING, SEPARATOR, fields};
use crate::view::widget_keys::{agent_conversations_key, agent_conversations_transcript_key};

const WIDTH: u16 = 110;
/// The most agents a transcript's title names; past it, the title counts them.
const TITLE_NAMES: usize = 3;
/// The widest a transcript grows on a wide screen; past it, prose lines get too long to follow.
const TRANSCRIPT_MAX_WIDTH: u16 = 140;

/// A transcript takes the screen's width, less a margin, between the list's width and
/// [`TRANSCRIPT_MAX_WIDTH`].
fn transcript_width(ctx: &Context<AppRoot>) -> u16 {
    let screen = ctx.viewport().w;
    screen
        .saturating_sub(10)
        .clamp(WIDTH.min(screen), TRANSCRIPT_MAX_WIDTH)
}
/// Modal border and the hint footer around a transcript.
const TRANSCRIPT_CHROME_ROWS: u16 = 4;
/// Lets a selection run from one message into the next.
const TRANSCRIPT_SELECTION: &str = "rozi-agent-transcript";

/// The conversations between the session's agents, and one of them read as a transcript. The
/// agents it shows stay lit behind it.
pub(crate) fn agent_conversations_overlay(ctx: &Context<AppRoot>) -> Element {
    let Some(view) = ctx.state.agent_conversations.as_ref() else {
        return Text::new("").into();
    };
    match view.open.as_deref() {
        Some(conversation) => transcript_overlay(ctx, conversation),
        None => list_overlay(ctx, view.selected.as_deref(), view.input.text()),
    }
}

/// Who a conversation's agents are, in the order they first spoke, with what each is called.
struct Speakers {
    agents: Vec<(Option<AgentRef>, String)>,
    /// The names of those that have left the session; see [`has_left`].
    closed: Vec<String>,
}

impl Speakers {
    fn new(state: &crate::state::State, conversation: &Conversation<'_>) -> Self {
        let mut speakers = Self {
            agents: Vec::new(),
            closed: Vec::new(),
        };
        for request in &conversation.requests {
            speakers.add(request.from.as_ref(), from_name(state, request));
            speakers.add(Some(&request.to), to_name(state, request));
        }
        speakers.closed = speakers
            .agents
            .iter()
            .filter(|(agent, _)| agent.as_ref().is_some_and(|agent| has_left(state, agent)))
            .map(|(_, name)| name.clone())
            .collect();
        speakers
    }

    /// `name`, with a muted mark after it when its agent has left the session.
    fn name_spans(&self, name: &str, style: Style, muted: Style) -> Vec<Span> {
        let mut spans = vec![Span::new(name.to_string()).style(style)];
        if self.closed.iter().any(|closed| closed == name) {
            spans.push(Span::new(format!(" ({AGENT_CLOSED})")).style(muted.italic()));
        }
        spans
    }

    fn add(&mut self, agent: Option<&AgentRef>, name: String) {
        if !self.agents.iter().any(|(_, known)| *known == name) {
            self.agents.push((agent.cloned(), name));
        }
    }

    /// The color `name` speaks in: the first agent info, the second success, and so on. The
    /// accent comes last, since Markdown headings and list markers already wear it.
    fn style(&self, theme: &Theme, name: &str) -> Style {
        let index = self
            .agents
            .iter()
            .position(|(_, known)| known == name)
            .unwrap_or(0);
        match index % 4 {
            0 => Style::new().fg(theme.status.info),
            1 => Style::new().fg(theme.status.success),
            2 => Style::new().fg(theme.status.warning),
            _ => fg_only(&theme.accent),
        }
    }

    /// The panes on screen running the agents named, to keep lit behind the dialog.
    fn panes(&self, state: &crate::state::State, names: &[&str]) -> Vec<Key> {
        self.agents
            .iter()
            .filter(|(_, name)| names.contains(&name.as_str()))
            .filter_map(|(agent, _)| pane_of(state, agent.as_ref()?))
            .filter_map(|pane| pane_key(state, pane))
            .collect()
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        self.agents.iter().map(|(_, name)| name.as_str())
    }
}

fn from_name(state: &crate::state::State, request: &AgentRequestSummary) -> String {
    agent_name(
        state,
        request.from.as_ref(),
        request.from_label.as_deref(),
        request.from_handle.as_deref(),
    )
}

fn to_name(state: &crate::state::State, request: &AgentRequestSummary) -> String {
    if let Some(destination) = &request.to_session {
        let session =
            crate::view::vocabulary::session_at(&destination.session, destination.host.as_deref());
        let label = request.to_label.as_deref().unwrap_or("Agent");
        return format!("{label} ({} · {session})", request.to.pane.pane_id);
    }
    agent_name(
        state,
        Some(&request.to),
        request.to_label.as_deref(),
        request.to_handle.as_deref(),
    )
}

/// The key of `pane`'s body, which a spotlight keeps lit.
fn pane_key(state: &crate::state::State, pane: crate::pane::id::PaneId) -> Option<Key> {
    state
        .attachment
        .workspaces
        .iter()
        .flat_map(|workspace| workspace.panes.iter())
        .find(|candidate| candidate.id == pane)
        .map(|pane| pane.keys.body.clone())
}

/// The first line of what a request said, for a list row.
fn excerpt(texts: &std::collections::HashMap<String, RequestText>, id: &str) -> Option<String> {
    let Some(RequestText::Loaded(info)) = texts.get(id) else {
        return None;
    };
    let line = info
        .prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let line = line
        .trim_start_matches(['#', '>', '-', '*', ' '])
        .replace("**", "")
        .replace('`', "");
    Some(line.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn list_overlay(ctx: &Context<AppRoot>, selected: Option<&str>, query: &str) -> Element {
    let theme = &ctx.state.theme;
    let texts = ctx
        .state
        .agent_conversations
        .as_ref()
        .map(|view| &view.texts);
    let now = crate::view::agent_requests::server_now_ms(&ctx.state).unwrap_or(0);
    let listed = conversations(conversation_requests(&ctx.state));
    let rows: Arc<Vec<Row>> = Arc::new(
        listed
            .iter()
            .map(|conversation| {
                let excerpt = texts.and_then(|texts| excerpt(texts, &conversation.first().id));
                Row::new(&ctx.state, conversation, excerpt, now, theme)
            })
            .collect(),
    );
    let mut groups: Vec<(&'static str, Vec<SearchEntry<String>>)> = Vec::new();
    let history = if listed
        .iter()
        .any(|conversation| !conversation.waiting() && !conversation.status().state.is_resolved())
    {
        "History"
    } else {
        "Settled"
    };
    for row in rows.iter() {
        let title = if row.waiting { "Waiting" } else { history };
        let entry = SearchEntry::Item(
            SearchItem::new(row.search.clone(), row.id.clone()).aliases(row.aliases.clone()),
        );
        match groups.iter_mut().find(|(group, _)| *group == title) {
            Some((_, items)) => items.push(entry),
            None => groups.push((title, vec![entry])),
        }
    }
    // Waiting first, whatever order the conversations came in.
    groups.sort_by_key(|(title, _)| *title != "Waiting");
    let entries = crate::view::search_entries_with_groups(groups);
    let ordered: Vec<&Row> = {
        let mut ordered: Vec<&Row> = rows.iter().filter(|row| row.waiting).collect();
        ordered.extend(rows.iter().filter(|row| !row.waiting));
        ordered
    };
    let selected_row = selected.and_then(|id| ordered.iter().position(|row| row.id == id));
    let current = selected_row.map(|index| ordered[index]);
    let spotlight = current.map_or_else(Vec::new, |row| row.panes.clone());
    let go_to = current.and_then(|row| row.go_to);
    let actions = vec![
        OverlayAction::new(
            "enter",
            "read",
            current
                .map(|row| Msg::AgentConversationsOpen(row.id.clone()))
                .unwrap_or(Msg::CloseAgentConversations),
            current.is_some(),
        )
        .hint_only(),
        OverlayAction::new(
            "ctrl-g",
            "go to",
            go_to
                .map(Msg::AgentConversationsGoTo)
                .unwrap_or(Msg::CloseAgentConversations),
            go_to.is_some(),
        ),
    ];
    let empty_text = if query.trim().is_empty() {
        "No agent conversations yet".to_string()
    } else {
        format!("No conversations match `{}`", query.trim())
    };
    let fallback = ctx
        .link()
        .key_handler(|key| key.is(KeyCode::Esc).then_some(Msg::CloseAgentConversations));
    let items = Arc::clone(&rows);
    let gutters = Arc::clone(&rows);
    OverlayPalette::new(
        "Agent conversations",
        agent_conversations_key(),
        Msg::CloseAgentConversations,
        WIDTH,
    )
    .entries(entries)
    .preserve_groups(true)
    .preserve_item_order(true)
    .item_key(|item| Arc::from(item.value.as_str()))
    .render_item(Arc::new(move |item, _highlight| {
        let row = items.iter().find(|row| row.id == item.value)?;
        Some(
            ListItem::from_spans(row.label.clone())
                .description_spans(row.description.clone())
                .primary_description_gap(2),
        )
    }))
    .item_gutter(Arc::new(move |item: &SearchItem<String>, _hl| {
        let row = gutters.iter().find(|row| row.id == item.value)?;
        let style = row.style;
        Some(if row.delivered {
            crate::view::vocabulary::picker_circle_spinner_gutter(style)
        } else {
            crate::view::vocabulary::picker_marker_gutter(row.glyph, style)
        })
    }))
    .actions(actions)
    .placeholder("Search conversations…")
    .initial_query(query.to_string())
    .selected(selected_row)
    .empty_text(empty_text)
    .fallback_interceptor(fallback)
    .spotlight(spotlight)
    .on_query_change(
        ctx.link()
            .callback(|query: Arc<str>| Msg::AgentConversationsQueryChanged(query.to_string())),
    )
    .on_select(ctx.link().callback(|event: SearchEvent<String>| {
        Msg::AgentConversationsSelect(event.item.value.clone())
    }))
    .on_activate(ctx.link().callback(|event: SearchEvent<String>| {
        Msg::AgentConversationsOpen(event.item.value.clone())
    }))
    .render(ctx)
}

/// What one conversation's row draws.
struct Row {
    id: String,
    search: String,
    aliases: Vec<String>,
    label: Vec<Span>,
    description: Vec<Span>,
    glyph: &'static str,
    style: Style,
    waiting: bool,
    delivered: bool,
    /// The panes of its agents, kept lit while it is highlighted.
    panes: Vec<Key>,
    /// `Ctrl+G` focuses the first recipient’s pane, falling back to the sender’s pane.
    go_to: Option<crate::pane::id::PaneId>,
}

impl Row {
    fn new(
        state: &crate::state::State,
        conversation: &Conversation<'_>,
        excerpt: Option<String>,
        now: u64,
        theme: &Theme,
    ) -> Self {
        let first = conversation.first();
        let latest = conversation.latest();
        let status = conversation.status();
        let speakers = Speakers::new(state, conversation);
        let from = from_name(state, first);
        let to = to_name(state, first);
        let others = speakers.agents.len().saturating_sub(2);
        let mut label = vec![
            Span::new(from.clone()).style(speakers.style(theme, &from)),
            Span::new(format!(" {ASKING} ")).style(fg_only(&theme.muted)),
            Span::new(to.clone()).style(speakers.style(theme, &to)),
        ];
        if others > 0 {
            label.push(Span::new(format!(" +{others}")).style(fg_only(&theme.muted)));
        }
        if let Some(excerpt) = excerpt.as_ref() {
            label.push(Span::new(format!("  {excerpt}")).style(fg_only(&theme.primary)));
        }
        let waiting = conversation.waiting();
        let age = if waiting {
            short_duration(now.saturating_sub(latest.created_at_unix_ms))
        } else {
            short_duration(now.saturating_sub(latest.updated_at_unix_ms))
        };
        let (glyph, style) = if status.sent_only() {
            ("→", fg_only(&theme.muted))
        } else {
            state_mark(theme, status.state)
        };
        let asks = conversation.requests.len();
        let text = fields([
            state_word(status).to_string(),
            if asks > 1 {
                crate::view::vocabulary::count(asks, "request")
            } else {
                String::new()
            },
            age,
        ]);
        let names: Vec<&str> = speakers.names().collect();
        let mut search = names.join(" ");
        if let Some(excerpt) = excerpt {
            search.push(' ');
            search.push_str(&excerpt);
        }
        let mut aliases: Vec<String> = Vec::new();
        for request in &conversation.requests {
            search.push(' ');
            search.push_str(&request.id);
            for handle in [request.from_handle.as_deref(), request.to_handle.as_deref()]
                .into_iter()
                .flatten()
            {
                if !aliases.iter().any(|known| known == handle) {
                    aliases.push(handle.to_string());
                }
            }
        }
        Self {
            id: conversation.id.to_string(),
            search,
            aliases,
            label,
            description: vec![Span::new(text).style(style)],
            glyph,
            style,
            waiting,
            delivered: waiting && status.state == AgentRequestState::Active,
            panes: speakers.panes(state, &names),
            go_to: pane_of(state, &first.to)
                .or_else(|| first.from.as_ref().and_then(|from| pane_of(state, from))),
        }
    }
}

fn state_mark(theme: &Theme, state: AgentRequestState) -> (&'static str, Style) {
    match state {
        AgentRequestState::Queued => ("◌", fg_only(&theme.muted)),
        AgentRequestState::Active => ("●", fg_only(&theme.accent)),
        AgentRequestState::Answered | AgentRequestState::Delivered => {
            ("✓", Style::new().fg(theme.status.success))
        }
        AgentRequestState::Failed => ("✗", Style::new().fg(theme.status.error)),
        AgentRequestState::Cancelled | AgentRequestState::Unknown => ("○", fg_only(&theme.muted)),
    }
}

/// One conversation as a chat: each request as its agent asked it and each answer as it came back,
/// in the order they were sent. The agent who sent the highlighted message stays lit behind the
/// dialog; `↑` and `↓` move between messages.
fn transcript_overlay(ctx: &Context<AppRoot>, id: &str) -> Element {
    let theme = &ctx.state.theme;
    let view = ctx
        .state
        .agent_conversations
        .as_ref()
        .expect("drawn while open");
    let all = conversation_requests(&ctx.state);
    let listed = conversations(all);
    let Some(conversation) = listed.iter().find(|conversation| conversation.id == id) else {
        if view.history.is_none() && view.history_in_flight {
            return loading_overlay(ctx);
        }
        return gone_overlay(ctx);
    };
    let rows = Rc::new(TranscriptRows::new(ctx, conversation, view));
    let speakers = &rows.speakers;
    let selected = rows.index.map(|i| &rows.messages[i]);
    let selected_request = selected.map(|message| (&rows.requests[&message.request], message));
    let width = transcript_width(ctx);
    let speaker_of_selected = selected_request.map(|(request, message)| request.parties(message).0);
    let fold_of_selected = selected_request.map_or(Fold::Short, |(request, message)| {
        let body = message_body(theme, message, &request.summary, request.text.as_ref());
        Fold::of(
            &body.content,
            width,
            request.depth,
            view.expanded.contains(message),
        )
    });
    let spotlight =
        speaker_of_selected.map_or_else(Vec::new, |name| speakers.panes(&ctx.state, &[name]));
    let go_to = speaker_of_selected.and_then(|name| {
        speakers
            .agents
            .iter()
            .find(|(_, known)| known == name)
            .and_then(|(agent, _)| pane_of(&ctx.state, agent.as_ref()?))
    });
    let mut actions = vec![
        OverlayAction::new(
            "ctrl-g",
            match speaker_of_selected {
                Some(name) if go_to.is_some() => format!("go to {name}"),
                _ => "go to".to_string(),
            },
            go_to
                .map(Msg::AgentConversationsGoTo)
                .unwrap_or(Msg::AgentConversationsBack),
            go_to.is_some(),
        ),
        OverlayAction::new("esc", "back", Msg::AgentConversationsBack, true),
    ];
    if let (Some(label), Some(message)) = (fold_of_selected.action(), selected.cloned()) {
        actions.insert(
            0,
            OverlayAction::new("enter", label, Msg::AgentConversationsToggle(message), true),
        );
    }
    let body = rows.clone().scroll_view(ctx, fold_of_selected);
    let navigation = rows.clone();
    let actions_keys = overlay_interceptor(ctx, &actions);
    let moves = ctx.link().key_handler(move |key| match key.code {
        KeyCode::Up | KeyCode::Char('k') => navigation.step(-1),
        KeyCode::Down | KeyCode::Char('j') => navigation.step(1),
        KeyCode::Home => navigation.step(isize::MIN),
        KeyCode::End => navigation.step(isize::MAX),
        KeyCode::Esc => Some(Msg::AgentConversationsBack),
        _ => None,
    });
    let keys = KeyHandler::new(move |key| actions_keys.handle(key) || moves.handle(key));
    let max_height = (ctx.viewport().h * ACTION_PALETTE_MAX_HEIGHT_PERCENT / 100)
        .saturating_sub(TRANSCRIPT_CHROME_ROWS)
        .max(5);
    let content = VStack::new()
        .height(Length::Auto)
        .child(
            KeyCapture::new()
                .tab_stop(false)
                .on_key(keys)
                .key(agent_conversations_transcript_key()),
        )
        .child(body.max_height(Length::Px(max_height)))
        .child(overlay_hints(ctx, &actions));
    let names: Vec<&str> = speakers.names().collect();
    let waiting = conversation
        .requests
        .iter()
        .filter(|request| request.waiting())
        .count();
    let count = fields([
        crate::view::vocabulary::count(rows.messages.len(), "message"),
        if waiting > 0 {
            format!("{waiting} waiting")
        } else {
            String::new()
        },
        if rows.earlier_evicted {
            "older evicted".to_string()
        } else {
            String::new()
        },
    ]);
    wrap_palette_spotlit(
        ctx,
        std::borrow::Cow::Owned(if names.len() > TITLE_NAMES {
            crate::view::vocabulary::count(names.len(), "agent")
        } else {
            names.join(SEPARATOR)
        }),
        Some(std::borrow::Cow::Owned(count)),
        "rozi-agent-conversation-transcript",
        Msg::AgentConversationsBack,
        content,
        Length::Px(width),
        0,
        Some(spotlight),
    )
}

/// A transcript waiting for its retained history to arrive from the session server.
fn loading_overlay(ctx: &Context<AppRoot>) -> Element {
    status_transcript_overlay(ctx, "Loading conversation…")
}

/// The transcript of a conversation that is no longer in the session's list.
fn gone_overlay(ctx: &Context<AppRoot>) -> Element {
    status_transcript_overlay(ctx, "This conversation is no longer in the session")
}

fn status_transcript_overlay(ctx: &Context<AppRoot>, message: &str) -> Element {
    let actions = vec![OverlayAction::new(
        "esc",
        "back",
        Msg::AgentConversationsBack,
        true,
    )];
    let content = VStack::new()
        .height(Length::Auto)
        .child(
            KeyCapture::new()
                .tab_stop(false)
                .on_key(overlay_interceptor(ctx, &actions))
                .key(agent_conversations_transcript_key()),
        )
        .child(indented(message.into(), fg_only(&ctx.state.theme.muted)))
        .child(overlay_hints(ctx, &actions));
    wrap_palette_spotlit(
        ctx,
        std::borrow::Cow::Borrowed("Conversation"),
        None,
        "rozi-agent-conversation-transcript",
        Msg::AgentConversationsBack,
        content,
        Length::Px(transcript_width(ctx)),
        0,
        Some(Vec::new()),
    )
}

/// How many of `request`'s ancestors in its conversation it was asked on behalf of.
fn nesting(requests: &HashMap<&str, &AgentRequestSummary>, request: &AgentRequestSummary) -> u16 {
    let mut depth = 0;
    let mut parent = request.parent.as_deref();
    while let Some(id) = parent
        && depth < 3
    {
        let Some(above) = requests.get(id) else {
            break;
        };
        depth += 1;
        parent = above.parent.as_deref();
    }
    depth
}

fn message_key(message: &TranscriptMessage) -> String {
    format!(
        "rozi-agent-message-{}-{}",
        message.request,
        if message.reply { "reply" } else { "ask" }
    )
}

/// A scroll can build another row after the view returns. Keep its metadata
/// together and share the loaded prompts and replies with the picker.
struct TranscriptRows {
    speakers: Speakers,
    messages: Vec<TranscriptMessage>,
    requests: HashMap<String, TranscriptRequest>,
    expanded: std::collections::HashSet<TranscriptMessage>,
    earlier_evicted: bool,
    index: Option<usize>,
}

impl TranscriptRows {
    fn new(
        ctx: &Context<AppRoot>,
        conversation: &Conversation<'_>,
        view: &crate::state::AgentConversationsState,
    ) -> Self {
        let earlier_evicted = conversation.earlier_evicted(view.history.is_some());
        let speakers = Speakers::new(&ctx.state, conversation);
        let messages = transcript(conversation_requests(&ctx.state), conversation.id);
        let index = view
            .message
            .as_ref()
            .and_then(|current| messages.iter().position(|message| message == current))
            .or_else(|| messages.len().checked_sub(1));
        let by_id: HashMap<_, _> = conversation
            .requests
            .iter()
            .map(|&request| (request.id.as_str(), request))
            .collect();
        let requests: HashMap<_, _> = conversation
            .requests
            .iter()
            .map(|&request| {
                (
                    request.id.clone(),
                    TranscriptRequest {
                        summary: request.clone(),
                        from: from_name(&ctx.state, request),
                        to: to_name(&ctx.state, request),
                        depth: nesting(&by_id, request),
                        text: view.texts.get(&request.id).cloned(),
                    },
                )
            })
            .collect();
        Self {
            speakers,
            messages,
            requests,
            expanded: view.expanded.clone(),
            earlier_evicted,
            index,
        }
    }

    fn step(&self, delta: isize) -> Option<Msg> {
        let last = self.messages.len().checked_sub(1)?;
        let next = match (self.index, delta) {
            (_, isize::MIN) => 0,
            (_, isize::MAX) => last,
            (Some(index), delta) => index.saturating_add_signed(delta).min(last),
            (None, _) => last,
        };
        Some(Msg::AgentConversationsMessage(self.messages[next].clone()))
    }

    fn scroll_view(self: Rc<Self>, ctx: &Context<AppRoot>, fold_of_selected: Fold) -> ScrollView {
        let theme = &ctx.state.theme;
        let now = crate::view::agent_requests::server_now_ms(&ctx.state).unwrap_or(0);
        let mut body = ScrollView::new()
            .gap(1)
            .padding((1, 1, 0, 1))
            .ambient_page_scroll(true)
            .scrollbar(true)
            .scrollbar_config(modal_scrollbar_config(theme))
            .height(Length::Auto);
        let width = transcript_width(ctx);
        // The eviction notice participates in the same keyed source. Appending it
        // with child() would turn lazy construction off.
        let first = usize::from(self.earlier_evicted);
        let keys: Vec<Key> = self
            .earlier_evicted
            .then(|| Key::from("rozi-agent-evicted"))
            .into_iter()
            .chain(self.messages.iter().map(|m| Key::from(message_key(m))))
            .collect();
        let positions: HashMap<_, _> = keys
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, k)| (k, i))
            .collect();
        if let Some(i) = self.index {
            body = body.reveal_key(keys[first + i].clone());
        }
        let link = ctx.link().clone();
        let palette = theme.clone();
        body.estimated_child_height(4).lazy_children_indexed(
            keys.len(),
            move |i| keys[i].clone(),
            move |key| positions.get(key).copied(),
            move |i| {
                let Some(i) = i.checked_sub(first) else {
                    return Text::new("Older messages were evicted from this session")
                        .style(fg_only(&palette.muted).italic())
                        .into();
                };
                let message = &self.messages[i];
                let request = &self.requests[&message.request];
                let (speaker, addressee) = request.parties(message);
                let text = message_body(&palette, message, &request.summary, request.text.as_ref());
                let selected = Some(i) == self.index;
                let fold = if selected {
                    fold_of_selected
                } else {
                    Fold::of(
                        &text.content,
                        width,
                        request.depth,
                        self.expanded.contains(message),
                    )
                };
                message_element(
                    &palette,
                    &link,
                    MessageParts {
                        message,
                        request: &request.summary,
                        speaker,
                        addressee,
                        selected,
                        body: text,
                        fold,
                        now,
                        depth: request.depth,
                    },
                    &self.speakers,
                )
            },
        )
    }
}

struct TranscriptRequest {
    summary: AgentRequestSummary,
    from: String,
    to: String,
    depth: u16,
    text: Option<RequestText>,
}

impl TranscriptRequest {
    fn parties(&self, message: &TranscriptMessage) -> (&str, &str) {
        if message.reply {
            (&self.to, &self.from)
        } else {
            (&self.from, &self.to)
        }
    }
}

struct MessageParts<'a> {
    message: &'a TranscriptMessage,
    request: &'a AgentRequestSummary,
    speaker: &'a str,
    addressee: &'a str,
    selected: bool,
    body: MessageBody<'a>,
    fold: Fold,
    now: u64,
    /// How many requests up the chain this one was asked on behalf of.
    depth: u16,
}

/// One message: who sent it to whom and when, then what it said, rendered as Markdown.
fn message_element(
    theme: &Theme,
    link: &Link<Msg>,
    parts: MessageParts<'_>,
    speakers: &Speakers,
) -> Element {
    let MessageParts {
        message,
        request,
        speaker,
        addressee,
        selected,
        body,
        fold,
        now,
        depth,
    } = parts;
    let muted = fg_only(&theme.muted);
    let voice = speakers.style(theme, speaker);
    let when = if message.reply {
        format!(
            "after {}",
            short_duration(
                request
                    .updated_at_unix_ms
                    .saturating_sub(request.created_at_unix_ms)
            )
        )
    } else {
        format!(
            "{} ago",
            short_duration(now.saturating_sub(request.created_at_unix_ms))
        )
    };
    let tag = if message.reply {
        not_a_reply(request).unwrap_or_default()
    } else if request.no_reply {
        crate::view::vocabulary::REQUEST_MESSAGE
    } else if is_follow_up(request) {
        crate::view::vocabulary::REQUEST_FOLLOW_UP
    } else {
        ""
    };
    let header = HStack::new()
        .height(Length::Px(1))
        .child(Text::from_spans({
            let mut spans = speakers.name_spans(speaker, voice.bold(), muted);
            spans.push(Span::new(format!(" {ASKING} ")).style(muted));
            spans.extend(speakers.name_spans(addressee, muted, muted));
            spans
        }))
        .child(Spacer::new())
        .child(
            Text::new(if tag.is_empty() {
                when
            } else {
                format!("{tag}{SEPARATOR}{when}")
            })
            .style(muted),
        );
    // The highlighted message folds wherever it is clicked; another is highlighted, and folds only
    // by its label.
    let folds_on_click = selected && fold != Fold::Short;
    let toggle = Msg::AgentConversationsToggle(message.clone());
    let click = if folds_on_click {
        toggle.clone()
    } else {
        Msg::AgentConversationsMessage(message.clone())
    };
    let header = {
        let click = click.clone();
        MouseRegion::new()
            .on_click(link.callback(move |_| click.clone()))
            .child(header)
    };
    let mut content = VStack::new().height(Length::Auto).child(header);
    content = match body.content {
        Body::Markdown(text) => content.child(message_document(
            theme,
            link,
            text,
            true,
            fold,
            click.clone(),
        )),
        Body::Plain(text) => content.child(message_document(
            theme,
            link,
            text,
            false,
            fold,
            click.clone(),
        )),
        Body::Note(note, style) => content.child(Text::new(note).style(style)),
    };
    if body.truncated {
        content = content.child(Text::new("(cut short)").style(muted.italic()));
    }
    if let Some(label) = fold.label() {
        let mut label = MouseRegion::new()
            .on_click(link.callback(move |_| toggle.clone()))
            .child(Text::new(label).style(muted));
        if !folds_on_click {
            label = label.hover_effect(VisualEffect::transform_fg(crate::view::hover_lift()));
        }
        content = content.child(label);
    }
    if !message.reply
        && let Some(status) = pending_status(request, addressee, now)
    {
        content = content.child(Text::new(status).style(muted.italic()));
    }
    // The speaker's colour runs down the whole message, so where one message ends and the next
    // begins never rests on blank lines, which the text itself has too.
    let rule = EdgeDecoration::new(Edge::Left)
        .glyph(if selected {
            DecorationGlyph::HalfBlockLeft
        } else {
            DecorationGlyph::VerticalThin
        })
        // A decoration with no background inherits the panes behind the dialog, which
        // prevents the desktop renderer from giving the transcript its own surface.
        .style(voice.bg(theme.surface.element));
    let mut frame = Frame::new()
        .border(false)
        .decoration(rule)
        .padding((0, 1, 0, 1))
        .height(Length::Auto)
        .child(content);
    if selected {
        let lifted = theme.surface.element.elevate_by(crate::view::HOVER_LIFT);
        frame = frame.style(Style::new().bg(lifted));
        if folds_on_click {
            // Barely there: enough to say the message answers a click, not to compete with
            // the highlight itself.
            frame = frame.hover_style(
                Style::new()
                    .bg(lifted)
                    .transform_bg(ColorTransform::elevate(MESSAGE_HOVER_LIFT)),
            );
        }
    }
    // A request asked on behalf of another sits under it, as a side conversation.
    VStack::new()
        .height(Length::Auto)
        .padding((0, 0, 0, NEST_INDENT * depth))
        .child(frame)
        .into()
}

/// A message's text, read-only and selectable with the rest of the transcript, cut to its first
/// rows while `fold` keeps it collapsed. A click sends `click`.
fn message_document(
    theme: &Theme,
    link: &Link<Msg>,
    text: &str,
    markdown: bool,
    fold: Fold,
    click: Msg,
) -> DocumentView {
    let mut document = DocumentView::new(text);
    if markdown {
        document = document.markdown_spacing(MarkdownSpacing {
            heading_after: SourceSpacing::Never,
            ..MarkdownSpacing::BALANCED
        });
    }
    let document = document
        .wrap(true)
        .line_numbers(false)
        .border(false)
        .scrollbar(false)
        .focusable(false)
        .style(fg_only(&theme.primary))
        .shared_selection_id(TRANSCRIPT_SELECTION)
        .on_click(link.callback(move |_| click.clone()));
    if fold == Fold::Collapsed {
        document
            .height(Length::Px(PREVIEW_ROWS))
            .scroll_wheel(false)
    } else {
        document
    }
}

/// How much the highlighted message lifts under the pointer when a click folds it.
const MESSAGE_HOVER_LIFT: f32 = 0.03;
/// How far each level of asking on another's behalf is set in.
const NEST_INDENT: u16 = 3;
/// A message longer than this many rows shows only its first [`PREVIEW_ROWS`] until expanded.
const COLLAPSE_OVER: usize = 12;
const PREVIEW_ROWS: u16 = 6;
/// Columns a message's text loses to the dialog, the scrollbar, the rule, and padding.
const MESSAGE_CHROME_COLS: u16 = 8;

/// Whether a message shows all of its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fold {
    /// Short enough to show whole.
    Short,
    Collapsed,
    Expanded,
}

impl Fold {
    fn of(body: &Body, width: u16, depth: u16, expanded: bool) -> Self {
        let (Body::Markdown(markdown) | Body::Plain(markdown)) = body else {
            return Self::Short;
        };
        let width = width.saturating_sub(MESSAGE_CHROME_COLS + NEST_INDENT * depth);
        match (estimated_rows(markdown, width) > COLLAPSE_OVER, expanded) {
            (false, _) => Self::Short,
            (true, false) => Self::Collapsed,
            (true, true) => Self::Expanded,
        }
    }

    fn label(self) -> Option<&'static str> {
        match self {
            Self::Short => None,
            Self::Collapsed => Some("▸ Click to expand"),
            Self::Expanded => Some("▴ Click to collapse"),
        }
    }

    /// The footer's name for what `Enter` does to the highlighted message.
    fn action(self) -> Option<&'static str> {
        match self {
            Self::Short => None,
            Self::Collapsed => Some("expand"),
            Self::Expanded => Some("collapse"),
        }
    }
}

/// Estimate wrapped rows, stopping after enough source lines to trigger folding.
fn estimated_rows(markdown: &str, width: u16) -> usize {
    let width = usize::from(width.max(1));
    markdown
        .lines()
        .take(COLLAPSE_OVER + 1)
        .map(|line| {
            unicode_width::UnicodeWidthStr::width(line)
                .div_ceil(width)
                .max(1)
        })
        .sum()
}

/// A line set in under a header.
fn indented(text: String, style: Style) -> VStack {
    VStack::new()
        .height(Length::Auto)
        .padding((0, 0, 0, 2))
        .child(Text::new(text).style(style))
}

struct MessageBody<'a> {
    content: Body<'a>,
    truncated: bool,
}

impl MessageBody<'_> {
    fn note(text: String, style: Style) -> Self {
        Self {
            content: Body::Note(text, style),
            truncated: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Body<'a> {
    Markdown(&'a str),
    /// Text read off an agent's screen rather than given as its answer, shown as it was drawn.
    Plain(&'a str),
    /// A line about the message rather than its text.
    Note(String, Style),
}

fn message_body<'a>(
    theme: &Theme,
    message: &TranscriptMessage,
    request: &AgentRequestSummary,
    text: Option<&'a RequestText>,
) -> MessageBody<'a> {
    let muted = fg_only(&theme.muted).italic();
    if message.reply {
        match request.state {
            AgentRequestState::Failed => {
                return MessageBody::note(
                    format!(
                        "Failed{}",
                        request
                            .reason
                            .as_deref()
                            .map(|reason| format!(": {reason}"))
                            .unwrap_or_default()
                    ),
                    Style::new().fg(theme.status.error),
                );
            }
            AgentRequestState::Cancelled => {
                return MessageBody::note(
                    format!(
                        "Cancelled{}",
                        request
                            .reason
                            .as_deref()
                            .map(|reason| format!(": {reason}"))
                            .unwrap_or_default()
                    ),
                    muted,
                );
            }
            _ => {}
        }
    }
    match text {
        Some(RequestText::Loaded(info)) if message.reply => match info.response.as_ref() {
            Some(response) => MessageBody {
                content: if response.content.source.is_screen() {
                    Body::Plain(&response.content.text)
                } else {
                    Body::Markdown(&response.content.text)
                },
                truncated: response.content.truncated,
            },
            None => MessageBody::note("Answered with nothing to show".into(), muted),
        },
        Some(RequestText::Loaded(info)) => MessageBody {
            content: Body::Markdown(&info.prompt),
            truncated: false,
        },
        Some(RequestText::Unavailable(reason)) => MessageBody::note(reason.clone(), muted),
        Some(RequestText::Loading) | None => MessageBody::note("…".into(), muted),
    }
}

/// What an unanswered request is waiting on, under the message that asked it.
fn pending_status(request: &AgentRequestSummary, addressee: &str, now: u64) -> Option<String> {
    let waited = short_duration(now.saturating_sub(request.created_at_unix_ms));
    match request.state {
        _ if request.sent_only() => Some("Sent · no live updates".into()),
        AgentRequestState::Queued => Some(match request.reason.as_deref() {
            Some(reason) => format!("Waiting for {addressee}: {reason}"),
            None => format!("Waiting for {addressee}"),
        }),
        AgentRequestState::Active if request.no_reply => {
            Some(format!("{}{SEPARATOR}{waited}", state_word(request)))
        }
        AgentRequestState::Active if request.answering_later() => {
            Some(format!("{addressee} will answer later{SEPARATOR}{waited}"))
        }
        AgentRequestState::Active => Some(format!("{addressee} is answering{SEPARATOR}{waited}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use tui_lipan::TestBackend;

    use super::*;
    use crate::control::{
        AgentRequestInfo, AgentResponse, AgentResponseFidelity, AgentResponsePayload,
        AgentResponseSource,
    };
    use crate::state::AgentConversationsState;

    fn answered_info(
        id: &str,
        source: AgentResponseSource,
        text: &str,
        truncated: bool,
    ) -> AgentRequestInfo {
        AgentRequestInfo {
            id: id.into(),
            root: id.into(),
            parent: None,
            conversation: Some(id.into()),
            from: Some(AgentRef::for_test(1, 1, None)),
            from_native_session: None,
            to: AgentRef::for_test(2, 1, None),
            to_native_session: None,
            from_label: None,
            to_label: None,
            from_handle: Some("claude-1".into()),
            to_handle: Some("codex-1".into()),
            from_address: None,
            prompt: "Check the logs".into(),
            no_reply: false,
            state: AgentRequestState::Answered,
            reason: None,
            response: Some(AgentResponse {
                response_id: 1,
                content: AgentResponsePayload {
                    read_requests: Vec::new(),
                    text: text.into(),
                    turn_id: None,
                    source,
                    fidelity: if source.is_screen() {
                        AgentResponseFidelity::Rendered
                    } else {
                        AgentResponseFidelity::Semantic
                    },
                    complete: !truncated,
                    truncated,
                },
            }),
            created_at_unix_ms: 10,
            updated_at_unix_ms: 20,
            delivery: None,
            delivered_at_unix_ms: Some(12),
        }
    }

    #[test]
    fn transcript_navigation_reaches_both_ends_past_the_lazy_window() {
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 24,
            });
            let mut view = AgentConversationsState::new(Some("thread".into()));
            let mut history = Vec::new();
            for i in 0..180 {
                let id = format!("request-{i}");
                let mut info = answered_info(
                    &id,
                    AgentResponseSource::AgentCli,
                    &format!("answer number {i}"),
                    false,
                );
                info.prompt = format!("question number {i}");
                info.conversation = Some("thread".into());
                info.created_at_unix_ms = 2 * i;
                info.updated_at_unix_ms = 2 * i + 1;
                history.push(AgentRequestSummary::from(&info));
                view.texts.insert(id, RequestText::Loaded(info.into()));
            }
            // The retained history begins after the original request, so row zero
            // is an eviction notice and the first selectable message is row one.
            view.history = Some(history);
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.current_mut().session_attached = true;
            state.current_mut().session_name = Some("dev".into());
            state.agent_conversations = Some(view);
            backend
                .dispatch(Msg::AgentConversationsOpen("thread".into()))
                .unwrap();
            for (key, expected) in [
                (None, "answer number 179"),
                (Some(KeyCode::Home), "question number 0"),
                (Some(KeyCode::End), "answer number 179"),
            ] {
                if let Some(code) = key {
                    backend
                        .send_key(KeyEvent::new(code, KeyMods::NONE))
                        .unwrap();
                }
                backend.render();
                backend.advance(std::time::Duration::from_secs(1));
                backend.render();
                let screen = backend.capture_frame().to_fixed_grid_lines().join("\n");
                assert!(screen.contains(expected), "missing {expected}\n{screen}");
            }
        });
    }

    #[test]
    fn screen_responses_stay_plain_and_show_truncation_in_any_format() {
        let theme = Theme::default();
        let reply = TranscriptMessage {
            request: "r1".into(),
            reply: true,
        };
        for source in [
            AgentResponseSource::Terminal,
            AgentResponseSource::AlternateScreenHistory,
        ] {
            let info = answered_info("r1", source, "# not markdown", true);
            let summary = AgentRequestSummary::from(&info);
            let text = RequestText::Loaded(info.into());
            let body = message_body(&theme, &reply, &summary, Some(&text));
            assert_eq!(body.content, Body::Plain("# not markdown"), "{source:?}");
            assert!(body.truncated, "{source:?}");
        }
        let semantic = answered_info("r1", AgentResponseSource::AgentCli, "# heading", true);
        let summary = AgentRequestSummary::from(&semantic);
        let text = RequestText::Loaded(semantic.into());
        let body = message_body(&theme, &reply, &summary, Some(&text));
        assert_eq!(body.content, Body::Markdown("# heading"));
        assert!(body.truncated);

        // Rendering an alternate-screen response keeps literal Markdown syntax and shows the
        // truncation note.
        crate::test_support::on_large_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(tui_lipan::Rect {
                x: 0,
                y: 0,
                w: 140,
                h: 40,
            });
            let info = answered_info(
                "r1",
                AgentResponseSource::AlternateScreenHistory,
                "# literal screen line",
                true,
            );
            let summary = AgentRequestSummary::from(&info);
            {
                let state = backend.state_mut();
                state.current_mut().session_attached = true;
                state.current_mut().session_name = Some("dev".into());
                state.current_mut().agent_requests = vec![summary];
                let mut view = AgentConversationsState::new(Some("r1".into()));
                view.open = Some("r1".into());
                view.texts
                    .insert("r1".into(), RequestText::Loaded(info.into()));
                state.agent_conversations = Some(view);
            }
            backend.render();
            backend.advance(std::time::Duration::from_secs(1));
            backend.render();
            let frame = backend.capture_frame().to_fixed_grid_lines().join("\n");
            assert!(frame.contains("# literal screen line"), "{frame}");
            assert!(frame.contains("(cut short)"), "{frame}");
        });
    }

    #[test]
    fn waiting_conversation_derives_status_from_unresolved_requests() {
        let theme = Theme::default();
        let state = crate::state::State::new(crate::config::Config::default(), theme.clone());
        let summary = |id: &str,
                       parent: Option<&str>,
                       state: AgentRequestState,
                       created: u64,
                       updated: u64| AgentRequestSummary {
            id: id.into(),
            root: "a".into(),
            parent: parent.map(str::to_string),
            conversation: Some("a".into()),
            from: Some(AgentRef::for_test(1, 1, None)),
            to: AgentRef::for_test(2, 1, None),
            from_label: None,
            to_label: None,
            from_handle: Some("claude-1".into()),
            to_handle: Some("codex-1".into()),
            from_address: None,
            no_reply: false,
            state,
            reason: None,
            response_source: None,
            response_complete: None,
            response_truncated: None,
            created_at_unix_ms: created,
            updated_at_unix_ms: updated,
            delivery: None,
            delivered_at_unix_ms: None,
            to_session: None,
            earlier_evicted: false,
        };

        // Claude asks Codex (`a`, active); Codex delegates (`b`), which answers while `a` is still
        // working. The row must still show as active/answering, not answered.
        let requests = [
            summary("a", None, AgentRequestState::Active, 10_000, 10_000),
            summary("b", Some("a"), AgentRequestState::Answered, 12_000, 20_000),
        ];
        let listed = conversations(&requests);
        let row = Row::new(&state, &listed[0], None, 25_000, &theme);
        assert!(row.waiting);
        assert!(row.delivered);
        assert_eq!(row.style, state_mark(&theme, AgentRequestState::Active).1);
        let desc: String = row.description.iter().map(|s| s.content.as_ref()).collect();
        assert!(desc.contains("Asked"), "{desc}");
        assert!(!desc.contains("Answered"), "{desc}");
        assert_eq!(listed[0].latest().id, "b");

        // An active request takes precedence over a queued follow-up in the same conversation.
        let active_and_queued = [
            summary("a", None, AgentRequestState::Active, 10_000, 10_000),
            summary("f", None, AgentRequestState::Queued, 22_000, 22_000),
        ];
        let listed = conversations(&active_and_queued);
        let row = Row::new(&state, &listed[0], None, 25_000, &theme);
        assert!(row.waiting);
        assert!(row.delivered);
        let desc: String = row.description.iter().map(|s| s.content.as_ref()).collect();
        assert!(desc.contains("Asked"), "{desc}");

        // A queued request alongside an earlier answered one shows as queued, not answered.
        let queued_only = [
            summary("a", None, AgentRequestState::Answered, 10_000, 20_000),
            summary("f", None, AgentRequestState::Queued, 15_000, 15_000),
        ];
        let listed = conversations(&queued_only);
        let row = Row::new(&state, &listed[0], None, 25_000, &theme);
        assert!(row.waiting);
        assert!(!row.delivered);
        assert_eq!(row.glyph, "◌");
        let desc: String = row.description.iter().map(|s| s.content.as_ref()).collect();
        assert!(desc.contains("Queued"), "{desc}");
    }
}
