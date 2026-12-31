use super::*;

impl SessionServer {
    /// What a client says about the person at it. A guest is someone else.
    pub(super) fn note_presence(
        &mut self,
        client_id: ClientId,
        focused: Option<bool>,
        idle_ms: u64,
        looked_at: Vec<protocol::AgentRef>,
    ) {
        let Some(client) = self
            .client_mut(client_id)
            .filter(|client| client.guest.is_none())
        else {
            return;
        };
        client.presence = Some(ClientPresence {
            focused,
            idle: Duration::from_millis(idle_ms),
            at: Instant::now(),
        });
        for reference in looked_at {
            if let Some(pane) = self.panes.get(&reference.pane.pane_id)
                && pane.generation == reference.pane.generation
            {
                self.looked_at
                    .insert(reference, pane.agent.summary_changed_at);
            }
        }
        self.looked_at
            .retain(|reference, _| self.panes.contains_key(&reference.pane.pane_id));
    }

    /// The agents that did nothing since someone looked at them.
    pub(super) fn looked_at(&self) -> Vec<protocol::AgentRef> {
        let same = |(reference, changed_at): &(&protocol::AgentRef, &u64)| {
            self.panes
                .get(&reference.pane.pane_id)
                .is_some_and(|pane| pane.agent.summary_changed_at == **changed_at)
        };
        let looked_at = self.looked_at.iter().filter(same);
        looked_at.map(|(reference, _)| reference.clone()).collect()
    }

    /// How long ago the person last did something in a client that has focus, `None` when they are
    /// at none. A parked client shows another session.
    pub(super) fn person_idle_ms(&self) -> Option<u64> {
        self.clients
            .iter()
            .filter(|client| client.attached && !client.parked)
            .filter_map(|client| {
                let presence = client.presence.as_ref()?;
                let idle = presence.idle.saturating_add(presence.at.elapsed());
                crate::session::presence::is_at_client(presence.focused, idle).then_some(idle)
            })
            .min()
            .map(|idle| u64::try_from(idle.as_millis()).unwrap_or(u64::MAX))
    }

    /// What this session's agents are doing, for a client that will never attach.
    ///
    /// This is the host monitor's whole view of a session, so it is deliberately the *semantic*
    /// layer and nothing more: who the agent is, what state it is in, what it works on, and when
    /// that state last changed. Screen contents, scrollback, cwd, layout, and the pane runtime at
    /// large stay behind a real attachment. A monitor that grew those fields would be a second session
    /// protocol wearing a smaller name.
    ///
    /// One entry per *agent*, not per pane: a pane publishing several rows contributes one summary
    /// each, because an alert has to say which of a program's runs wants attention. Each carries
    /// the task its row names, or for a pane's own agent what its terminal title names, which is
    /// what tells one run of a program from another; the label stays the program's own name. Panes are visited in id order, and a pane's own rows keep
    /// their publish order, so a client comparing consecutive snapshots sees a state change rather
    /// than a reshuffle.
    pub(super) fn agent_summaries(&self) -> Vec<protocol::AgentSummary> {
        let mut summaries = Vec::new();
        for (id, pane) in &self.panes {
            // An exited pane is not an agent that went quiet — it is a pane that is gone, and
            // leaving it here would park its last state beside the session forever.
            if pane.exited.is_some() {
                continue;
            }
            let runtimes = self.agent_runtimes_for(*id, pane);
            let title = pane.effective_title();
            for runtime in
                crate::control::AgentListing::Conversations.runtimes(runtimes, &pane.runtime.rows)
            {
                // The terminal title is the pane's own agent's; a published row's title is its
                // task.
                let screen_title = title
                    .as_deref()
                    .filter(|_| runtime.reference.slot.is_none())
                    .and_then(|title| {
                        protocol::agent_title::screen_title(
                            title,
                            &runtime.label,
                            pane.runtime.cwd.as_deref(),
                        )
                    });
                summaries.push(protocol::AgentSummary {
                    session: self.session_name.clone(),
                    background: runtime.reference.slot.as_ref().is_some_and(|slot| {
                        pane.runtime
                            .rows
                            .iter()
                            .any(|row| row.has_key(slot) && !row.active)
                    }),
                    reference: runtime.reference,
                    agent: runtime.identity.id,
                    label: runtime.label,
                    state: runtime.state,
                    reason: runtime.reason,
                    blocker: runtime.blocker,
                    task: runtime.task,
                    screen_title,
                    completions: runtime.completions,
                    answered: runtime.answered,
                    seen: runtime.seen,
                    held: runtime.held,
                    awaiting: runtime.awaiting,
                    helper: runtime.helper,
                    follow_ups: runtime.follow_ups,
                    changed_at: pane.agent.summary_changed_at,
                    handle: runtime.handle,
                    numbered: false,
                });
            }
        }
        // Numbered among the live agents, as an attached client's agent lists are: an agent that
        // has left only keeps others numbered in the conversations that name it.
        let handles = protocol::SessionHandles::new(
            summaries
                .iter()
                .filter_map(|summary| summary.handle.as_deref()),
        );
        for summary in &mut summaries {
            summary.numbered = summary
                .handle
                .as_deref()
                .is_some_and(|handle| handles.is_numbered(handle));
        }
        // `panes` is a hash map, so without this the wire order would vary between polls and a
        // client diffing two snapshots would see churn that never happened. Stable, so a pane's
        // rows keep the order their publisher sent them in.
        summaries.sort_by_key(protocol::AgentSummary::pane);
        summaries
    }
}
