use super::*;

impl SessionServer {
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
            let pane_ref = protocol::PaneRef {
                session_instance: self.instance_id.clone(),
                pane_id: *id,
                generation: pane.generation,
            };
            let runtimes =
                protocol::effective_agent_runtimes(&pane.runtime, &pane.agent.records(pane_ref));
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
                    changed_at: pane.agent.summary_changed_at,
                    handle: runtime.handle,
                    numbered: false,
                });
            }
        }
        let requests = self.agent_requests.summaries();
        let handles = protocol::SessionHandles::new(
            summaries
                .iter()
                .filter_map(|summary| summary.handle.as_deref())
                .chain(requests.iter().flat_map(|request| {
                    [request.from_handle.as_deref(), request.to_handle.as_deref()]
                        .into_iter()
                        .flatten()
                })),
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
