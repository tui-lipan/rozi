use tui_lipan::PresentedTerminal;
use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::pane::id::PaneId;
use crate::session::protocol::{PanePresentationInterest, PresentationAck};
use crate::state::{Attachment, AttachmentId};
use std::collections::{HashMap, HashSet};

fn acknowledgements(
    attachment: &mut Attachment,
    reports: &[PresentedTerminal],
) -> Vec<PresentationAck> {
    let mut acks = Vec::with_capacity(reports.len());
    for report in reports {
        if let Some(binding) = attachment
            .presentation_bindings
            .get_mut(&report.stable_terminal_id)
            && report.token > binding.acknowledged
            && report.token <= binding.output.sequence
        {
            binding.acknowledged = report.token;
            acks.push(PresentationAck {
                sequence: report.token,
                ..binding.output
            });
        }
    }
    acks
}

pub(crate) fn presented(ctx: &mut Context<AppRoot>, reports: Vec<PresentedTerminal>) -> Update {
    for attachment in ctx.state.background.values_mut() {
        if !attachment.presentation_interest.is_empty() {
            let acks = acknowledgements(attachment, &reports);
            if let Some(client) = &attachment.session_client {
                client.acknowledge_presentations(acks);
            }
        }
    }
    let acks = acknowledgements(ctx.state.current_mut(), &reports);
    let (scratch, session): (Vec<_>, Vec<_>) = acks.into_iter().partition(|ack| {
        ack.local
            && ctx
                .state
                .scratch
                .panes
                .iter()
                .any(|pane| pane.id == ack.pane_id)
    });
    if let Some(client) = &ctx.state.current().session_client {
        client.acknowledge_presentations(session);
    }
    if let Some(client) = ctx.state.scratch_client() {
        client.acknowledge_presentations(scratch);
    }
    Update::none()
}

type Interest = HashMap<(PaneId, bool), PanePresentationInterest>;

fn changed_interest(
    attachment: &mut Attachment,
    current: Interest,
    terminals: HashSet<u64>,
) -> Vec<PanePresentationInterest> {
    let Some(client) = attachment.session_client.as_ref() else {
        return Vec::new();
    };
    if !attachment
        .presentation_connection
        .as_ref()
        .is_some_and(|token| token.is(client))
    {
        attachment.presentation_connection = Some(client.connection_token());
        attachment.presentation_interest.clear();
        attachment.reported_focus = None;
        for progress in attachment.presentation_bindings.values_mut() {
            progress.acknowledged = 0;
        }
    }
    let mut changed = Vec::new();
    for (id, interest) in &current {
        if attachment.presentation_interest.get(id) != Some(interest) {
            changed.push(*interest);
        }
    }
    for (id, old) in &attachment.presentation_interest {
        if !current.contains_key(id) && old.visible {
            changed.push(PanePresentationInterest {
                visible: false,
                focused: false,
                ..*old
            });
        }
    }
    attachment
        .presentation_bindings
        .retain(|id, _| terminals.contains(id));
    attachment.presentation_interest = current;
    changed.sort_by_key(|pane| pane.pane_id);
    changed
}

// A linked tile presents its source terminal, never the placeholder id.
// Resolve against the live launch before borrowing attachments mutably.
type LinkedInterest = HashMap<(AttachmentId, PaneId), bool>;

fn sync_background(ctx: &mut Context<AppRoot>, visible: &LinkedInterest) {
    let rate = ctx.state.runtime_frame_rate();
    let state = &mut ctx.state;
    for (&epoch, source) in &mut state.background {
        let preview = state
            .pane_preview
            .as_ref()
            .filter(|preview| preview.epoch == epoch);
        if visible.is_empty() && preview.is_none() && source.presentation_interest.is_empty() {
            continue;
        }
        let mut current = HashMap::new();
        let mut terminals = HashSet::new();
        for pane in source.workspaces.iter().flat_map(|w| &w.panes) {
            let id = pane.id;
            let generation = pane.pty_generation;
            let linked = visible.get(&(epoch, id));
            if linked.is_some() || preview.is_some_and(|p| p.matches(epoch, id, generation)) {
                terminals.insert(pane.terminal.stable_terminal_id());
                current.insert(
                    (id, false),
                    PanePresentationInterest {
                        local: false,
                        pane_id: id,
                        generation,
                        visible: true,
                        focused: linked == Some(&true),
                        frames_per_second: rate,
                    },
                );
            }
        }
        // An outgoing popup never survives a switch. Scratch still belongs to the foreground.
        source.presentation_interest.retain(|(_, local), _| !local);
        let changes = changed_interest(source, current, terminals);
        if let Some(client) = &source.session_client {
            client.set_presentation_interest(changes);
        }
    }
}

pub(crate) fn sync_interest(ctx: &mut Context<AppRoot>) {
    let focused = ctx.state.focused_pane();
    let mut visible = LinkedInterest::new();
    for (id, link) in ctx.state.visible_links() {
        if let Ok((epoch, _, pane)) = ctx.state.linked_screen(&link) {
            *visible.entry((epoch, pane.id)).or_default() |= focused == Some(id);
        }
    }
    sync_background(ctx, &visible);
    if ctx.state.current().session_client.is_none() {
        return;
    }
    let rate = ctx.state.runtime_frame_rate();
    let mut current = HashMap::new();
    let mut terminals = HashSet::new();
    for (pane, local) in ctx
        .state
        .current()
        .workspaces
        .iter()
        .flat_map(|workspace| &workspace.panes)
        .filter(|pane| pane.linked.is_none())
        .map(|pane| (pane, false))
        .chain(ctx.state.popup.iter().map(|pane| (pane, true)))
        .chain(ctx.state.scratch.panes.iter().map(|pane| (pane, true)))
    {
        let linked = if local {
            None
        } else {
            visible.get(&(ctx.state.runtime_epoch, pane.id))
        };
        terminals.insert(pane.terminal.stable_terminal_id());
        current.insert(
            (pane.id, local),
            PanePresentationInterest {
                local,
                pane_id: pane.id,
                generation: pane.pty_generation,
                visible: if local && crate::scratchpad::contains(&ctx.state, pane.id) {
                    ctx.state.scratch_visible
                } else {
                    linked.is_some() || ctx.state.pane_is_rendered(pane.id)
                },
                focused: focused == Some(pane.id) || linked == Some(&true),
                frames_per_second: rate,
            },
        );
    }
    let changed = changed_interest(ctx.state.current_mut(), current, terminals);
    crate::ops::presence::sync(&mut ctx.state);
    let (scratch, session): (Vec<_>, Vec<_>) = changed.into_iter().partition(|interest| {
        interest.local
            && ctx
                .state
                .scratch
                .panes
                .iter()
                .any(|pane| pane.id == interest.pane_id)
    });
    if let Some(client) = &ctx.state.current().session_client {
        client.set_presentation_interest(session);
    }
    if let Some(client) = ctx.state.scratch_client() {
        client.set_presentation_interest(scratch);
    }
}
