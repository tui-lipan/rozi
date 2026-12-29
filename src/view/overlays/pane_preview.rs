use super::*;
use tui_lipan::KeyCapture;

pub(crate) const PANE_PREVIEW_KEYS: &str = "rozi-pane-preview-keys";

pub(crate) fn pane_preview_overlay(
    ctx: &Context<AppRoot>,
    preview: &crate::state::PanePreview,
) -> Element {
    let theme = &ctx.state.theme;
    let depth = u16::from(ctx.state.agent_picker.is_some());
    let actions = [
        OverlayAction::new("esc", "back", Msg::ClosePanePreview, true),
        OverlayAction::new("ctrl-space", "back", Msg::ClosePanePreview, true).hide_hint(),
    ];
    let (screen, title, session, width) = match preview.screen(&ctx.state) {
        Ok((attachment, pane)) => {
            let session = attachment.session_name.as_ref().map(|name| {
                crate::state::AgentPickerTab::Session {
                    session: name.clone(),
                    target: attachment.remote_target.clone(),
                }
                .label(&ctx.state)
            });
            let title = format!(
                "Pane preview · {}",
                pane.titlebar_title(attachment.remote_target.is_some())
            );
            // The frame and footer each use two rows. On a desktop the whole terminal
            // scales into this box, on a cell grid the cursor's neighborhood is shown.
            let max_rows = (ctx.viewport().h * ACTION_PALETTE_MAX_HEIGHT_PERCENT / 100)
                .saturating_sub(4 + depth * 2)
                .max(1);
            let width = pane
                .terminal
                .cols
                .clamp(40, 160)
                .min(ctx.viewport().w.saturating_sub(4))
                .max(1);
            let rows = pane.terminal.rows.max(1).min(max_rows);
            let screen: Element = crate::view::workspace::terminal_preview(
                pane,
                f32::from(width),
                f32::from(rows),
                theme.primary.patch(Style::new().bg(theme.surface.backdrop)),
            )
            .height(Length::Px(rows))
            .into();
            (screen, title, session, width)
        }
        Err(reason) => (
            Text::new(reason)
                .overflow(Overflow::Wrap)
                .style(fg_only(&theme.muted))
                .into(),
            "Pane preview".to_string(),
            None,
            56,
        ),
    };
    let body = VStack::new()
        .height(Length::Auto)
        .child(screen)
        .child(
            KeyCapture::new()
                .tab_stop(false)
                .on_key(overlay_interceptor(ctx, &actions))
                .key(PANE_PREVIEW_KEYS),
        )
        .child(overlay_hints(ctx, &actions));
    wrap_palette(
        ctx,
        title.into(),
        session.map(Into::into),
        "rozi-pane-preview",
        Msg::ClosePanePreview,
        body,
        Length::Px(width + 2),
        depth,
    )
}
