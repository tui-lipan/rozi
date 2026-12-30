//! Lending one client a shared pane's grid, and giving it back.
//!
//! A shared pane's grid normally follows whoever arranges its workspace. A phone needs the same
//! program at a width it can read, so it may borrow the grid of the one pane it shows: the
//! program is told the phone's size, while the pane keeps its place in the layout for everyone.
//! `dev/pane-fit.md` holds the contract.
//!
//! [`ServerPane::cols`], `rows` and `cell` are always the grid in force. During a fit the size to
//! return to waits in [`PaneFit::base`], where resizes from the layout's writer keep landing.
//! Requests and every ending only record what should happen; [`SessionServer::settle_pane_fits`]
//! makes it so once per pump, so a fit cannot outlive its holder through an overlooked path.

use super::connection::PaneGrid;
use super::*;
use crate::session::protocol::PaneFitReason;

/// Why a [`ClientMessage::FitPane`] was refused, as the `code` of the error that answers it.
const REFUSED_ERROR_CODE: &str = "pane-fit-refused";
const COLS: std::ops::RangeInclusive<u16> = 20..=500;
const ROWS: std::ops::RangeInclusive<u16> = 5..=200;

pub(super) struct PaneFit {
    holder: ClientId,
    /// What the holder asked for.
    grid: PaneGrid,
    /// The pane's own grid, which it returns to and a snapshot saves.
    base: PaneGrid,
    /// Clients have been told about `holder` and `grid`.
    announced: bool,
    ending: Option<PaneFitReason>,
}

impl ServerPane {
    /// The grid this pane has of its own, whoever borrows it right now.
    pub(super) fn base_grid(&self) -> PaneGrid {
        self.fit.as_ref().map_or(
            PaneGrid {
                cols: self.cols,
                rows: self.rows,
                cell: self.cell,
            },
            |fit| fit.base,
        )
    }

    /// The fit in force, as clients are told of it. One that waits to be settled is left out: the
    /// pane does not have its grid yet.
    pub(super) fn wire_fit(&self) -> Option<protocol::PaneFit> {
        self.fit
            .as_ref()
            .filter(|fit| fit.announced)
            .map(|fit| protocol::PaneFit {
                client: fit.holder,
                cols: fit.grid.cols,
                rows: fit.grid.rows,
            })
    }
}

impl SessionServer {
    pub(super) fn handle_fit_pane(
        &mut self,
        client: ClientId,
        pane_id: PaneId,
        generation: u64,
        grid: PaneGrid<Option<tui_lipan::TerminalCellSize>>,
    ) -> Vec<(Target, ServerMessage)> {
        let refusal = if !self.client_may_fit(client) {
            Some("this client may not size panes")
        } else if !COLS.contains(&grid.cols) || !ROWS.contains(&grid.rows) {
            Some("that size is out of range")
        } else if self.live_pane_mut(None, pane_id, generation).is_none() {
            Some("no such pane")
        } else {
            None
        };
        if let Some(refusal) = refusal {
            return vec![(
                Target::Sender,
                ServerMessage::Error {
                    code: REFUSED_ERROR_CODE.to_owned(),
                    message: refusal.to_owned(),
                    peer: None,
                },
            )];
        }
        // A linked workspace can show several panes from this server at
        // once. Older clients rely on fitting one to give the last one back.
        let multiple = self.client(client).is_some_and(|connection| {
            connection
                .capabilities
                .supports(protocol::Capability::LinkedWorkspaces)
        });
        if !multiple {
            for (id, pane) in &mut self.panes {
                if *id != pane_id
                    && let Some(fit) = pane.fit.as_mut().filter(|fit| fit.holder == client)
                {
                    fit.ending = Some(PaneFitReason::Released);
                }
            }
        }
        if let Some(pane) = self.live_pane_mut(None, pane_id, generation) {
            let base = pane.base_grid();
            let grid = PaneGrid {
                cols: grid.cols,
                rows: grid.rows,
                cell: grid.cell.unwrap_or(base.cell),
            };
            let announced = pane
                .fit
                .as_ref()
                .is_some_and(|fit| fit.announced && fit.holder == client && fit.grid == grid);
            pane.fit = Some(PaneFit {
                holder: client,
                grid,
                base,
                announced,
                ending: None,
            });
        }
        Vec::new()
    }

    pub(super) fn handle_release_pane_fit(
        &mut self,
        client: ClientId,
        pane_id: PaneId,
        generation: u64,
    ) {
        let may_arrange = self.client_allows(client, protocol::Permission::Layout);
        if let Some(pane) = self.live_pane_mut(None, pane_id, generation)
            && let Some(fit) = &mut pane.fit
        {
            if fit.holder == client {
                fit.ending = Some(PaneFitReason::Released);
            } else if may_arrange {
                fit.ending = Some(PaneFitReason::Restored);
            }
        }
    }

    /// Someone typing at another client takes the pane back: they are the one looking at it now.
    /// Input meant for an earlier program in the pane reaches nobody, so it takes nothing back.
    pub(super) fn end_fit_on_input(
        &mut self,
        client: ClientId,
        pane_id: PaneId,
        generation: u64,
        bytes: &[u8],
    ) {
        if let Some(fit) = self
            .live_pane_mut(None, pane_id, generation)
            .and_then(|pane| pane.fit.as_mut())
            && fit.holder != client
            && !only_presence_reports(bytes)
        {
            fit.ending = Some(PaneFitReason::Input);
        }
    }

    /// Record a grid reported for a borrowed pane as the one it returns to. False when nobody
    /// borrows the pane and the report should be applied.
    ///
    /// A client that takes layout control publishes the grid each of its panes has now, which for
    /// this pane is the borrowed one and says nothing about its place. That is ignored, except for
    /// the cell size.
    pub(super) fn note_base_grid(
        &mut self,
        pane_id: PaneId,
        generation: u64,
        reported: PaneGrid<Option<tui_lipan::TerminalCellSize>>,
    ) -> bool {
        let Some(fit) = self
            .live_pane_mut(None, pane_id, generation)
            .and_then(|pane| pane.fit.as_mut())
        else {
            return false;
        };
        if (reported.cols, reported.rows) != (fit.grid.cols, fit.grid.rows) {
            fit.base.cols = reported.cols;
            fit.base.rows = reported.rows;
        }
        if let Some(cell) = reported.cell {
            fit.base.cell = cell;
        }
        true
    }

    /// Sizing a pane changes it for everyone, so it takes both the right to type into it now and
    /// the standing to arrange the session. Holding layout control is not needed, and a client
    /// that keeps the session in the background may do it: that is how a phone attaches.
    fn client_may_fit(&self, client: ClientId) -> bool {
        self.client_may_input(client) && self.client_allows(client, protocol::Permission::Layout)
    }

    /// Bring every borrowed pane to the grid it should have, ending the fits that are over.
    pub(super) fn settle_pane_fits(&mut self) -> bool {
        let borrowed: Vec<PaneId> = self
            .panes
            .iter()
            .filter(|(_, pane)| pane.fit.is_some())
            .map(|(id, _)| *id)
            .collect();
        let mut changed = false;
        for pane_id in borrowed {
            changed |= self.settle_pane_fit(pane_id);
        }
        changed
    }

    fn settle_pane_fit(&mut self, pane_id: PaneId) -> bool {
        let Some(pane) = self.panes.get(&pane_id) else {
            return false;
        };
        let Some(fit) = &pane.fit else { return false };
        let generation = pane.generation;
        let ending = fit
            .ending
            .or_else(|| pane.exited.map(|_| PaneFitReason::Exited))
            .or_else(|| (!self.client_attached(fit.holder)).then_some(PaneFitReason::HolderLeft))
            .or_else(|| (!self.client_may_fit(fit.holder)).then_some(PaneFitReason::Permission));
        if ending.is_none() && fit.announced {
            return false;
        }
        // The pane is showing an agent's history page by page, and its size must hold still until
        // the screen is back where it was. A later pump finishes this.
        if let Some(read) = self.agent_history.get_mut(&pane_id) {
            read.cancel();
            return false;
        }
        let Some(pane) = self.panes.get_mut(&pane_id) else {
            return false;
        };
        let grid = if ending.is_some() {
            let base = pane.base_grid();
            pane.fit = None;
            base
        } else if let Some(fit) = &mut pane.fit {
            fit.announced = true;
            fit.grid
        } else {
            return false;
        };
        let message = ServerMessage::PaneFitChanged {
            pane_id,
            generation,
            fit: pane.wire_fit(),
            reason: ending.unwrap_or(PaneFitReason::Fitted),
        };
        self.broadcast_control(&message);
        let resized = self.apply_pane_grid(
            None,
            pane_id,
            generation,
            PaneGrid {
                cols: grid.cols,
                rows: grid.rows,
                cell: Some(grid.cell),
            },
            |pane| {
                pane.pty.as_ref().map_or(Ok(()), |pty| {
                    pty.resize_with_cell_size(pane.cols, pane.rows, pane.cell)
                })
            },
        );
        for (_, message) in resized {
            self.broadcast_control(&message);
        }
        true
    }
}

/// Whether `bytes` only tell the program that a window gained or lost focus, or that the pointer
/// passed over it. A client sends those without anyone meaning to use the pane.
pub(super) fn only_presence_reports(mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        if let Some(rest) = bytes
            .strip_prefix(b"\x1b[I")
            .or_else(|| bytes.strip_prefix(b"\x1b[O"))
        {
            bytes = rest;
            continue;
        }
        let Some(rest) = bytes.strip_prefix(b"\x1b[<").and_then(after_hover_report) else {
            return false;
        };
        bytes = rest;
    }
    true
}

/// What follows an SGR mouse report, `CSI < button ; x ; y M` with its introducer already taken,
/// if it is one of the pointer moving with no button held.
fn after_hover_report(report: &[u8]) -> Option<&[u8]> {
    // The low two bits are 3 for no button and bit 5 marks motion. Shift, Alt and Ctrl may be held;
    // the bits above are for the wheel and extra buttons.
    const MODIFIERS: u16 = 0b1_1100;
    const HOVER: u16 = 0b10_0011;

    let end = report
        .iter()
        .position(|byte| !byte.is_ascii_digit() && *byte != b';')?;
    let (fields, rest) = report.split_at(end);
    let mut fields = std::str::from_utf8(fields).ok()?.split(';');
    let button: u16 = fields.next()?.parse().ok()?;
    let is_position = |field: Option<&str>| field.is_some_and(|field| !field.is_empty());
    let well_formed =
        is_position(fields.next()) && is_position(fields.next()) && fields.next().is_none();
    if !well_formed || button & !MODIFIERS != HOVER {
        return None;
    }
    rest.strip_prefix(b"M")
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::tests::{
        DecodedOutboxFrame, attach_client, clear_outboxes, decode_outbox_frames, test_pane,
    };
    use super::*;

    const PANE: PaneId = 1;
    const GENERATION: u64 = 2;

    struct Rig {
        server: SessionServer,
        desk: ClientId,
        phone: ClientId,
        streams: Vec<std::os::unix::net::UnixStream>,
    }

    /// A desk that holds layout control and a phone that keeps the session in the background, with
    /// one 120x40 pane between them.
    fn rig() -> Rig {
        let mut server = SessionServer::new_named("dev");
        server.panes.insert(PANE, test_pane(GENERATION));
        let (desk, desk_stream) = attach_client(&mut server);
        let (phone, phone_stream) = attach_client(&mut server);
        let mut rig = Rig {
            server,
            desk,
            phone,
            streams: vec![desk_stream, phone_stream],
        };
        rig.send(phone, ClientMessage::SetParked { parked: true });
        rig.resize(desk, 120, 40);
        rig.clear();
        rig
    }

    impl Rig {
        fn send(&mut self, client: ClientId, message: ClientMessage) {
            self.server.process_client_control_now(client, message);
            self.server.settle_pane_fits();
        }

        fn resize(&mut self, client: ClientId, cols: u16, rows: u16) {
            self.send(
                client,
                ClientMessage::Resize {
                    pane_id: PANE,
                    local: false,
                    generation: GENERATION,
                    cols,
                    rows,
                    cell_width: 9,
                    cell_height: 18,
                },
            );
        }

        fn fit(&mut self, client: ClientId, pane_id: PaneId, cols: u16, rows: u16) {
            self.send(
                client,
                ClientMessage::FitPane {
                    pane_id,
                    generation: GENERATION,
                    cols,
                    rows,
                    cell_width: 20,
                    cell_height: 40,
                },
            );
        }

        fn release(&mut self, client: ClientId) {
            self.send(
                client,
                ClientMessage::ReleasePaneFit {
                    pane_id: PANE,
                    generation: GENERATION,
                },
            );
        }

        fn type_at(&mut self, client: ClientId, bytes: &[u8]) {
            self.server
                .accept_pane_input(client, PANE, false, GENERATION, bytes, true);
            self.server.settle_pane_fits();
        }

        fn clear(&mut self) {
            clear_outboxes(&mut self.server, &[self.desk, self.phone]);
        }

        fn grid(&self, pane: PaneId) -> (u16, u16) {
            let pane = &self.server.panes[&pane];
            (pane.cols, pane.rows)
        }

        /// The fit changes and sizes `client` was sent, in order.
        fn heard(&self, client: ClientId) -> Vec<(PaneId, String)> {
            decode_outbox_frames(self.server.client(client).unwrap())
                .into_iter()
                .filter_map(|frame| match frame {
                    DecodedOutboxFrame::Control(message) => Some(*message),
                    _ => None,
                })
                .filter_map(|message| match message {
                    ServerMessage::PaneFitChanged {
                        pane_id, reason, ..
                    } => Some((pane_id, format!("{reason:?}"))),
                    ServerMessage::Resized {
                        pane_id,
                        cols,
                        rows,
                        ..
                    } => Some((pane_id, format!("{cols}x{rows}"))),
                    ServerMessage::Error { code, .. } => Some((0, code)),
                    _ => None,
                })
                .collect()
        }
    }

    fn said(items: &[&str]) -> Vec<(PaneId, String)> {
        items
            .iter()
            .map(|item| (PANE, (*item).to_owned()))
            .collect()
    }

    #[test]
    fn a_background_client_borrows_a_pane_and_gives_back_the_size_set_meanwhile() {
        let mut rig = rig();
        let layout = rig.server.layout_rev;
        rig.fit(rig.phone, PANE, 52, 38);
        assert_eq!(rig.grid(PANE), (52, 38));
        assert_eq!(rig.heard(rig.desk), said(&["Fitted", "52x38"]));
        let meta = rig.server.pane_metadata(None, PANE).unwrap();
        assert_eq!((meta.cols, meta.rows), (52, 38));
        assert_eq!(meta.fit.map(|fit| fit.client), Some(rig.phone));

        // The desk rearranges its tiles: nothing moves on the phone, and the pane returns to the
        // new size rather than the one it was borrowed at.
        rig.clear();
        rig.resize(rig.desk, 90, 30);
        assert_eq!(rig.grid(PANE), (52, 38));
        assert_eq!(rig.heard(rig.phone), []);
        rig.release(rig.phone);
        assert_eq!(rig.grid(PANE), (90, 30));
        assert_eq!(rig.heard(rig.desk), said(&["Released", "90x30"]));
        let cell = rig.server.panes[&PANE].cell;
        assert_eq!((cell.width, cell.height), (9, 18));
        assert_eq!(rig.server.controller, Some(rig.desk));
        assert_eq!(rig.server.layout_rev, layout);
        drop(rig.streams);
    }

    #[test]
    fn a_new_controller_publishing_the_borrowed_grid_does_not_make_it_the_panes_own() {
        let mut rig = rig();
        rig.fit(rig.phone, PANE, 52, 38);
        rig.resize(rig.desk, 52, 38);
        rig.release(rig.phone);
        assert_eq!(rig.grid(PANE), (120, 40));
    }

    #[test]
    fn typing_elsewhere_takes_the_pane_back_and_passing_over_it_does_not() {
        let mut rig = rig();
        rig.fit(rig.phone, PANE, 52, 38);
        rig.type_at(rig.phone, b"ls\r");
        rig.type_at(rig.desk, b"\x1b[I");
        rig.type_at(rig.desk, b"\x1b[<35;10;4M\x1b[<51;11;4M\x1b[O");
        // Typed at the program this pane ran before.
        rig.server
            .accept_pane_input(rig.desk, PANE, false, GENERATION - 1, b"ls\r", true);
        rig.server.settle_pane_fits();
        assert_eq!(rig.grid(PANE), (52, 38));
        rig.clear();
        rig.type_at(rig.desk, b"\x1b[<0;10;4M");
        assert_eq!(rig.grid(PANE), (120, 40));
        assert_eq!(rig.heard(rig.phone), said(&["Input", "120x40"]));
    }

    #[test]
    fn a_hover_report_does_not_hide_the_input_around_it() {
        for used in [
            &b"\x1b[<35;10;4Mls\r"[..],
            b"\x1b[<35;10\x1b[<0;10;4M",
            b"\x1b[<35;10M",
            b"\x1b[<35;10;4;1M",
            b"\x1b[<32;10;4M",
            b"\x1b[<65;10;4M",
            b"\x1b[<99;10;4M",
        ] {
            assert!(!only_presence_reports(used), "{}", used.escape_ascii());
        }
    }

    #[test]
    fn a_client_that_may_only_watch_is_told_its_fit_was_refused() {
        let mut rig = rig();
        for sharing in [true, false] {
            let phone = rig.server.client_mut(rig.phone).unwrap();
            phone.access = protocol::ClientAccess::owner(true);
            if !sharing {
                phone.capabilities = Default::default();
            }
            rig.clear();
            rig.fit(rig.phone, PANE, 52, 38);
            assert_eq!(rig.heard(rig.phone), [(0, REFUSED_ERROR_CODE.to_owned())]);
            assert_eq!(rig.grid(PANE), (120, 40));
        }
    }

    #[test]
    fn a_client_attaching_before_a_fit_is_settled_sees_the_size_in_force() {
        let mut rig = rig();
        rig.server.process_client_control_now(
            rig.phone,
            ClientMessage::FitPane {
                pane_id: PANE,
                generation: GENERATION,
                cols: 52,
                rows: 38,
                cell_width: 0,
                cell_height: 0,
            },
        );
        let meta = rig.server.pane_metadata(None, PANE).unwrap();
        assert_eq!((meta.cols, meta.rows, meta.fit), (120, 40, None));
    }

    #[test]
    fn a_fit_ends_when_its_holder_leaves_or_may_no_longer_type() {
        let mut rig = rig();
        rig.fit(rig.phone, PANE, 52, 38);
        rig.send(rig.desk, ClientMessage::SetInputLock { locked: true });
        assert_eq!(rig.grid(PANE), (120, 40));
        rig.clear();
        rig.fit(rig.phone, PANE, 52, 38);
        assert_eq!(rig.heard(rig.phone), [(0, REFUSED_ERROR_CODE.to_owned())]);

        rig.send(rig.desk, ClientMessage::SetInputLock { locked: false });
        rig.fit(rig.phone, PANE, 52, 38);
        assert_eq!(rig.grid(PANE), (52, 38));
        rig.server.remove_client(rig.phone);
        rig.server.settle_pane_fits();
        assert_eq!(rig.grid(PANE), (120, 40));
    }

    #[test]
    fn a_linked_workspace_borrows_and_releases_each_pane_independently() {
        let mut rig = rig();
        rig.server.panes.insert(2, test_pane(GENERATION));
        rig.fit(rig.phone, PANE, 52, 38);
        rig.fit(rig.phone, 2, 61, 24);
        assert_eq!(rig.grid(PANE), (52, 38));
        rig.fit(rig.phone, PANE, 100, 50);
        assert_eq!(rig.grid(PANE), (100, 50));
        assert_eq!(rig.grid(2), (61, 24));
        rig.release(rig.phone);
        assert_eq!(rig.grid(PANE), (120, 40));
        assert_eq!(rig.grid(2), (61, 24));
        rig.server.remove_client(rig.phone);
        rig.server.settle_pane_fits();
        assert!(rig.server.panes[&2].fit.is_none());
    }

    #[test]
    fn a_legacy_client_borrows_one_pane_and_anyone_arranging_may_restore_it() {
        let mut rig = rig();
        rig.server.client_mut(rig.phone).unwrap().capabilities =
            protocol::Capabilities::for_panes().without(protocol::Capability::LinkedWorkspaces);
        rig.server.panes.insert(2, test_pane(GENERATION));
        rig.fit(rig.phone, PANE, 52, 38);
        rig.fit(rig.phone, 2, 52, 38);
        assert_eq!(rig.grid(PANE), (120, 40));
        assert_eq!(rig.grid(2), (52, 38));

        rig.fit(rig.phone, PANE, 60, 30);
        rig.release(rig.desk);
        assert_eq!(rig.grid(PANE), (120, 40));
        // A second borrower takes over, and the pane still knows its own size.
        rig.fit(rig.phone, PANE, 60, 30);
        rig.fit(rig.desk, PANE, 70, 20);
        rig.release(rig.desk);
        assert_eq!(rig.grid(PANE), (120, 40));
    }

    #[test]
    fn an_exited_pane_is_shown_at_its_own_size() {
        let mut rig = rig();
        rig.fit(rig.phone, PANE, 52, 38);
        rig.server.panes.get_mut(&PANE).unwrap().exited = Some(0);
        rig.server.settle_pane_fits();
        assert_eq!(rig.grid(PANE), (120, 40));
        assert!(rig.server.panes[&PANE].fit.is_none());
    }
}
