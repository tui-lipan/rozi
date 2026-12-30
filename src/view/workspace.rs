use tui_lipan::FloatRect;
use tui_lipan::prelude::*;
use tui_lipan::style::BorderGlyphs;

use crate::AppRoot;
use crate::layout::geometry::{
    clamp_float_rect, clamp_floating_rect, close_rect, close_rect_scaled,
};
use crate::layout::tiling::PanePlacement;
use crate::layout::{
    ordered_panes, placement_for, workspace_target_rects_excluding_with_visible_and_float_bounds,
};
use crate::pane::id::PaneId;
use crate::state::{ChromeSlot, PaneBorderStyle};

use super::animation;
use super::canvas_rect_to_root;
use super::pane::pane_title_bg;
use super::pane::{
    PaneContent, PaneFrameChrome, PaneKind, PaneMerge, divider_title_element, pane_border_alert,
    pane_element, pane_frame_chrome, pane_has_tile_above, seam_title_element, tiled_resize_strips,
};

/// A preview never accepts input or sends resizing events, even when the screen fits at 1:1.
pub(super) fn terminal_preview(
    pane: &crate::state::Pane,
    width: f32,
    height: f32,
    style: Style,
) -> Terminal {
    let scale = (width / f32::from(pane.terminal.cols.max(1)))
        .min(height / f32::from(pane.terminal.rows.max(1)));
    Terminal::new()
        .screen(pane.terminal.screen_handle())
        .scale(scale.min(0.9999))
        .style(style)
        .focusable(false)
        .width(Length::Flex(1))
        .height(Length::Flex(1))
}

/// A preview has no terminal input, selection, scroll or resize callbacks. The title
/// and status stay legible in host cells, even when the screen fits in a thumbnail.
fn spatial_preview(
    ctx: &Context<AppRoot>,
    pane: &crate::state::Pane,
    rect: FloatRect,
    focused: bool,
) -> Element {
    let theme = &ctx.state.theme;
    let id = pane.id;
    let source = PaneContent::resolve(&ctx.state, pane);
    let pane = source.pane;
    let bg = crate::ops::theme::pane_frame_background(theme, focused, true);
    let fg = if pane.awaits_input_on_screen() {
        theme.status.warning
    } else {
        crate::ops::theme::pane_frame_foreground(theme, focused, true)
    };
    let agents = pane.agents_on_screen();
    let state = if pane.awaits_input_on_screen() {
        "Waiting"
    } else if matches!(pane.terminal.status, ManagedTerminalStatus::Exited(_)) {
        "Exited"
    } else {
        agents
            .first()
            .map_or("Running", |agent| agent.state.as_str())
    };
    let title = if let Some(reason) = source.unavailable {
        format!("{reason} · {}", pane.titlebar_title(false))
    } else {
        let label = source.linked_badge(&ctx.state);
        let title = pane.titlebar_title(source.session.remote_target.is_some());
        format!("{} · {title}", label.as_deref().unwrap_or(state))
    };
    let style = Style::new().fg(fg).bg(bg);
    let content: Element = if source.unavailable.is_some() || rect.h < 3. || rect.w < 5. {
        Text::new(title).style(style).into()
    } else {
        Frame::new()
            .border(true)
            .style(style)
            .title(title)
            .child(terminal_preview(
                pane,
                rect.w - 2.,
                rect.h - 2.,
                theme.primary.patch(Style::new().bg(bg)),
            ))
            .into()
    };
    MouseRegion::new()
        .capture_click(true)
        .on_mouse_down(ctx.link().callback(move |_| crate::Msg::FocusPane(id)))
        .child(content)
        .into()
}

/// Everything that differs between the two pane-tree layers rozi draws: the attachment's active
/// workspace and the client-local scratch overlay.
///
/// Both go through [`render_workspace_panes`] so tiling, dividers, merged seams, drag previews,
/// and split-resize strips behave identically in the dropdown; only the box they lay out in, the
/// transition key namespace, and the slide offset change.
pub(crate) struct WorkspaceLayer<'a> {
    pub workspace: &'a crate::state::Workspace,
    /// Canvas-space rect the workspace tiles inside.
    pub bounds: FloatRect,
    /// Canvas-space rect floating panes move inside. This is the whole client canvas for the
    /// scratch overlay and the same as `bounds` for an ordinary workspace.
    pub floating_bounds: FloatRect,
    /// Local canvas clamp for Scrollable, so follower letterbox overhang can still reveal clipped
    /// columns. `None` when the layer already lays out in local space.
    pub visible_bounds: Option<FloatRect>,
    pub top_gap: f32,
    /// Root-space rect a fullscreen pane in this layer expands to.
    pub fullscreen_bounds: FloatRect,
    /// Canvas origin the layer's stored floating rects are relative to.
    ///
    /// The workspace layer stores floats against the *canonical* canvas, so a follower's
    /// letterbox origin has to be added back to land them inside the centered canvas. The
    /// scratchpad is never letterboxed and stores its floats in plain canvas coordinates, so its
    /// origin is zero - translating those by the dropdown's own `y` would push a closing pane a
    /// dropdown's height down the screen and turn its shrink into a slide off the bottom.
    pub float_origin: (f32, f32),
    /// Distinguishes the two layers' transition keys and pane index badges.
    pub scratch: bool,
    /// Sub-cell vertical slide remainder for the docked scratchpad dropdown on desktop hosts.
    pub scratch_sub_y: f32,
    /// Rows the docked scratchpad dropdown still has to rise before it is deployed.
    pub scratch_rest_dy: i16,
    pub viewport_changed: bool,
    /// Which of the workspace's panes this layer draws.
    pub panes: LayerPanes,
}

/// Which panes a [`WorkspaceLayer`] draws. Pinned panes get a layer of their own above the
/// workspace pages, so a workspace slide moves everything except them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayerPanes {
    All,
    Unpinned,
    Pinned,
}

impl LayerPanes {
    /// Whether the pane belongs to this layer. A minimized one still does: it is drawn while it
    /// moves into the tray, and skipped once it rests there as a pill.
    fn includes(self, pane: &crate::state::Pane) -> bool {
        match self {
            Self::All => true,
            Self::Unpinned => !pane.pinned,
            Self::Pinned => pane.pinned,
        }
    }
}

impl WorkspaceLayer<'_> {
    fn pane_rect_key(&self, id: PaneId) -> String {
        if self.scratch {
            format!("rozi-scratch-pane-rect-{id}")
        } else {
            format!("rozi-pane-rect-{id}")
        }
    }

    /// Slide progress for a pane arriving in or leaving this layer.
    fn pane_slide_key(&self, id: PaneId) -> String {
        if self.scratch {
            format!("rozi-scratch-pane-slide-{id}")
        } else {
            format!("rozi-pane-slide-{id}")
        }
    }

    /// The clip window for a sliding or centre-scaled pane. Keyed so the wrapper - and therefore
    /// the terminal subtree under it - survives every frame of the transition.
    fn pane_clip_key(&self, id: PaneId) -> String {
        if self.scratch {
            format!("rozi-scratch-pane-clip-{id}")
        } else {
            format!("rozi-pane-clip-{id}")
        }
    }

    fn pane_scale_key(&self, id: PaneId) -> String {
        if self.scratch {
            format!("rozi-scratch-pane-scale-{id}")
        } else {
            format!("rozi-pane-scale-{id}")
        }
    }

    fn badge(&self) -> Option<&'static str> {
        self.scratch.then_some("S")
    }
}

/// A pane currently being carried, by this client or by the one holding the control lease.
///
/// Both are drawn the same way - lifted out of the tiling, above the settled tiles, with no merged
/// seams or dividers touching it - so the pane a colleague is moving looks like a pane being moved
/// rather than like a rendering fault.
#[derive(Clone, Copy)]
struct PaneDrag {
    pane_id: PaneId,
    /// Canvas-space rectangle to draw the pane at.
    rect: FloatRect,
    /// Floating panes are carried without leaving their layer, so they never vacate a tile.
    floating: bool,
}

/// Resolve which pane this layer is carrying.
///
/// Local first: if this client is dragging, that gesture is the truth for its own screen, and a
/// relayed copy of it would only be its own position one round trip stale. A remote drag applies to
/// the workspace layer alone - the scratchpad is client-local, so no other client can be dragging
/// inside it - and only while the pane is really in this workspace, because the follower chooses
/// its own active workspace and may not be watching the one the controller is rearranging.
/// The picture of pane `id`, which a drag is carrying out of the window, on its way from where the
/// lifted pane was into the picture beside the pointer: its root rect and element. `None` once it
/// has got there, or when there is no picture.
fn leaving_picture(
    ctx: &Context<AppRoot>,
    id: PaneId,
    bounds: FloatRect,
    floating_bounds: FloatRect,
    top_offset: u16,
) -> Option<(FloatRect, Element)> {
    let to = ctx.state.drag_and_drop.leave_to(id)?;
    let leaving = ctx
        .state
        .drag_and_drop
        .leaving
        .as_ref()
        .filter(|leaving| leaving.pane_id == id)?;
    let progress = ctx.transition(
        crate::ops::window_drag::leave_key(id),
        1.0_f32,
        crate::ops::window_drag::LEAVE,
    );
    if progress >= 1.0 {
        return None;
    }
    let lifted = canvas_rect_to_root(
        clamp_floating_rect(
            leaving.drag_rect,
            if leaving.floating {
                floating_bounds
            } else {
                bounds
            },
        ),
        top_offset,
    );
    // The picture's shape, centred in the lifted pane, so it fills its box all the way.
    let aspect = to.w / to.h.max(f32::EPSILON);
    let from = if lifted.w / lifted.h.max(f32::EPSILON) > aspect {
        let w = lifted.h * aspect;
        FloatRect {
            x: lifted.x + (lifted.w - w) / 2.0,
            w,
            ..lifted
        }
    } else {
        let h = lifted.w / aspect;
        FloatRect {
            y: lifted.y + (lifted.h - h) / 2.0,
            h,
            ..lifted
        }
    };
    let lerp = |a: f32, b: f32| a + (b - a) * progress;
    let rect = FloatRect {
        x: lerp(from.x, to.x),
        y: lerp(from.y, to.y),
        w: lerp(from.w, to.w).max(1.0),
        h: lerp(from.h, to.h).max(1.0),
    };
    let cell = FloatRect {
        x: rect.x.floor(),
        y: rect.y.floor(),
        w: rect.w.round().max(1.0),
        h: rect.h.round().max(1.0),
    };
    let picture = Image::from_bytes(std::sync::Arc::clone(&leaving.png))
        .fit(ImageFit::Scale)
        .width(Length::Percent(100))
        .height(Length::Percent(100));
    let element = Animated::new(picture)
        .promote_surface(true)
        .surface_offset(rect.x - cell.x, rect.y - cell.y)
        .surface_chrome(Some(animation::lifted_pane_chrome()))
        .opacity(ctx.state.config.desktop_floating_inactive_opacity)
        .key(format!("rozi-pane-leaving-{id}"));
    Some((cell, element))
}

/// Where a pane `progress` of the way from `from` into its tray slot is drawn. A pane whose slot
/// does not fit heads for the tray's corner.
fn toward_tray_slot(
    ctx: &Context<AppRoot>,
    layer: &WorkspaceLayer<'_>,
    id: PaneId,
    from: FloatRect,
    progress: f32,
) -> FloatRect {
    let top_offset = ctx.state.content_top_offset();
    let area = canvas_rect_to_root(layer.visible_bounds.unwrap_or(layer.bounds), top_offset);
    let slot = super::minimized_tray::slot_rect(ctx, area.to_rect(), id)
        .map(|slot| FloatRect {
            x: f32::from(slot.x),
            y: f32::from(slot.y),
            w: f32::from(slot.w),
            h: f32::from(slot.h),
        })
        .unwrap_or(FloatRect {
            x: area.x + area.w - 1.0,
            y: area.y + area.h - 1.0,
            w: 1.0,
            h: 1.0,
        });
    let lerp = |a: f32, b: f32| a + (b - a) * progress;
    FloatRect {
        x: lerp(from.x, slot.x),
        y: lerp(from.y, slot.y),
        w: lerp(from.w, slot.w).max(1.0),
        h: lerp(from.h, slot.h).max(1.0),
    }
}

fn layer_drag(
    ctx: &Context<AppRoot>,
    layer: &WorkspaceLayer<'_>,
    here: &impl Fn(PaneId) -> bool,
) -> Option<PaneDrag> {
    if let Some(session) = ctx.state.moving_pane.filter(|session| here(session.id)) {
        return Some(PaneDrag {
            pane_id: session.id,
            rect: session.drag_rect,
            floating: session.was_floating,
        });
    }
    let drag = ctx
        .state
        .current()
        .remote_drag
        .filter(|drag| !layer.scratch && here(drag.pane_id))?;
    // Sent in canonical-canvas fractions, exactly like a floating pane's rect, so a follower whose
    // viewport differs from the controller's lands it inside the same letterboxed canvas.
    let (cols, rows) = ctx
        .state
        .current()
        .shared
        .as_ref()
        .and_then(|shared| shared.canonical_canvas)?;
    let rect = crate::layout::shared::frac_rect_to_float(drag.rect, cols, rows);
    Some(PaneDrag {
        pane_id: drag.pane_id,
        rect: FloatRect {
            x: rect.x + layer.float_origin.0,
            y: rect.y + layer.float_origin.1,
            ..rect
        },
        floating: false,
    })
}

/// Dashed edges with the corners of the user's tiled `border_style`: a guide where a pane will go,
/// not a pane. Heavy styles keep heavy dashes, since a light dash does not join a heavy corner.
fn drop_outline_glyphs(style: PaneBorderStyle) -> BorderGlyphs {
    let ([top_left, top_right, bottom_left, bottom_right], [horizontal, vertical]) = match style {
        PaneBorderStyle::Rounded => (["╭", "╮", "╰", "╯"], ["╌", "╎"]),
        PaneBorderStyle::Double => (["╔", "╗", "╚", "╝"], ["╌", "╎"]),
        PaneBorderStyle::Thick
        | PaneBorderStyle::HeavyDoubleDashed
        | PaneBorderStyle::HeavyTripleDashed
        | PaneBorderStyle::HeavyQuadrupleDashed => (["┏", "┓", "┗", "┛"], ["╍", "╏"]),
        PaneBorderStyle::Plain
        | PaneBorderStyle::LightDoubleDashed
        | PaneBorderStyle::LightTripleDashed
        | PaneBorderStyle::LightQuadrupleDashed => (["┌", "┐", "└", "┘"], ["╌", "╎"]),
    };
    BorderGlyphs {
        top_left,
        top: horizontal,
        top_right,
        left: vertical,
        right: vertical,
        bottom_left,
        bottom: horizontal,
        bottom_right,
    }
}

/// The see-through frame marking where this client's tiled drag would land (`[pane].drop_preview`).
///
/// It fades in when the drag lifts the pane and glides from slot to slot as the target changes;
/// the release then lands the pane exactly on it. The colour key is read on every frame, so a
/// fresh drag always departs from the backdrop; the rect key is read only during a drag, so a
/// fresh drag starts where its first outline is instead of where the last one ended.
fn drop_outline(
    ctx: &Context<AppRoot>,
    layer: &WorkspaceLayer<'_>,
    here: &impl Fn(PaneId) -> bool,
    top_offset: u16,
) -> Option<(Rect, Element)> {
    // The pinned layer holds only floating panes and shares the workspace layer's keys.
    if layer.panes == LayerPanes::Pinned {
        return None;
    }
    let theme = &ctx.state.theme;
    let animations = ctx.state.config.animations;
    let session = ctx
        .state
        .moving_pane
        .filter(|session| !session.was_floating && here(session.id));
    // A pane from another desktop window lands in the workspace this window shows.
    let incoming = ctx
        .state
        .drag_and_drop
        .pane_in
        .as_ref()
        .and_then(|pane_in| pane_in.drop_rect)
        .filter(|_| {
            !layer.scratch && std::ptr::eq(layer.workspace, ctx.state.active_workspace_ref())
        });
    let drop = session.and_then(|session| session.drop_rect).or(incoming);
    let (fade, glide) = if animations.enabled {
        // The ordinary geometry glide, trimmed for long jumps: 30% shorter by 60 cells, so
        // sweeping a pane across the screen does not leave the outline trailing the pointer.
        let jump = session.map_or(0.0, |session| session.drop_jump);
        let geometry = animations.geometry_duration;
        (
            crate::layout::anim::geometry_transition(geometry),
            crate::layout::anim::geometry_transition(
                geometry.mul_f32(1.0 - (jump / 60.0).min(1.0) * 0.3),
            ),
        )
    } else {
        let instant = crate::layout::anim::instant_transition();
        (instant, instant)
    };
    let prefix = if layer.scratch {
        "rozi-scratch-drop-outline"
    } else {
        "rozi-drop-outline"
    };
    let fg = ctx.animated_color(
        format!("{prefix}-fg"),
        if drop.is_some() {
            // The focused pane's own frame colour: this slot is where that pane will go.
            crate::ops::theme::pane_frame_foreground(
                theme,
                true,
                ctx.state.config.pane.highlight_focused_border,
            )
        } else {
            theme.surface.backdrop
        },
        fade,
    );
    let mut drop = drop?;
    let pane_config = if layer.scratch {
        ctx.state.config.pane
    } else {
        ctx.state.workspace_pane_config()
    };
    // A bar title is a row of its own above the frame; the outline marks the frame, not the bar.
    if pane_config.show_titles && pane_config.titlebar.takes_outer_row() && drop.h > 3.0 {
        drop.y += 1.0;
        drop.h -= 1.0;
    }
    let target = canvas_rect_to_root(drop, top_offset);
    let rect = ctx.transition(format!("{prefix}-rect"), target, glide);
    let element = Frame::new()
        .border(true)
        .border_style(BorderStyle::Custom {
            glyphs: drop_outline_glyphs(ctx.state.config.pane.border_style),
        })
        // Over the tiles' own borders, never fused into junctions with them.
        .border_merge_mode(BorderMergeMode::Replace)
        .style(Style::new().fg(fg))
        .into();
    Some((rect.to_rect(), element))
}

fn tiled_resize_strips_enabled(ctx: &Context<AppRoot>, layer: &WorkspaceLayer<'_>) -> bool {
    // The pinned layer holds no tiles; its page below carries their strips.
    if layer.panes == LayerPanes::Pinned {
        return false;
    }
    if layer.scratch || ctx.state.current().shared.is_none() {
        return true;
    }
    ctx.state.is_controller()
}

/// Draw one workspace - panes, dividers, seam titles, and split-resize strips - into `canvas`.
///
/// Shared by the workspace and scratch layers so scratch content can reuse tiling machinery
/// without inheriting workspace presentation geometry.
pub(crate) fn render_workspace_panes(
    ctx: &Context<AppRoot>,
    mut canvas: Canvas,
    layer: &WorkspaceLayer<'_>,
) -> Canvas {
    let theme = &ctx.state.theme;
    let workspace = layer.workspace;
    let bounds = layer.bounds;
    let top_offset = ctx.state.content_top_offset();
    let top_gap = layer.top_gap;
    let tile_gap = ctx.state.tile_gap_for(layer.scratch);
    let pane_config = if layer.scratch {
        ctx.state.config.pane
    } else {
        ctx.state.workspace_pane_config()
    };
    // A drag belongs to the current attachment. Match it against this layer's panes so the
    // dropdown does not exclude a workspace pane, nor the workspace a scratch pane.
    let moving_here = |id: PaneId| workspace.panes.iter().any(|pane| pane.id == id);
    let dragged = layer_drag(ctx, layer, &moving_here);
    // A tile away in a drag to another window has left: the others close the gap.
    let away_tiled = ctx.state.drag_and_drop.away().filter(|id| {
        !layer.scratch
            && workspace
                .panes
                .iter()
                .any(|pane| pane.id == *id && !pane.floating)
    });
    let moving_tiled = dragged
        .filter(|drag| !drag.floating)
        .map(|drag| drag.pane_id)
        .or(away_tiled);
    let mut placements = workspace_target_rects_excluding_with_visible_and_float_bounds(
        workspace,
        bounds,
        layer.floating_bounds,
        layer.visible_bounds,
        moving_tiled,
        top_gap,
        tile_gap,
    );
    let focused_pane = workspace.focused_pane.or_else(|| {
        (!layer.scratch)
            .then(|| ctx.state.current().focused_pane)
            .flatten()
    });
    // Tiles whose rects are still animating (and the dragged tile) are lifted above merged seams
    // or stable Divider widgets. They therefore occlude chrome they sweep across instead of
    // merging with it or having a divider painted over their terminal content. Each vec keeps
    // `ordered_panes` relative order while the focused pane stays last; divider title ids are kept
    // separately because a reveal must keep its title inside the effected pane frame.
    let spatial = workspace.layout_kind == crate::layout::model::LayoutKind::Spatial;
    let merge_layering = pane_config.border_mode.merges_frames();
    let pane_surfaces = animation::desktop_effects(ctx);
    // On the desktop, Spatial tiles look and move like floating panes: no seams between them.
    let divider_mode = pane_config.border_mode.draws_dividers() && !(spatial && pane_surfaces);
    let mut divider_panes = Vec::new();
    let mut divider_title_panes = Vec::new();
    let mut divider_alerts = Vec::new();
    let mut seam_titles: Vec<(FloatRect, Element)> = Vec::new();
    let resize_strips_enabled = tiled_resize_strips_enabled(ctx, layer);
    let mut animating_tiles: Vec<(FloatRect, Element)> = Vec::new();
    let mut dragged_tiles: Vec<(FloatRect, Element)> = Vec::new();
    let mut closing_tiles: Vec<(FloatRect, Element)> = Vec::new();
    canvas = canvas.passthrough(true);
    let mut floating_panes: Vec<(FloatRect, Element, bool)> = Vec::new();
    // Floats moving into the tray or back out travel above the others, whatever their stacking.
    let mut tray_bound: Vec<(FloatRect, Element, bool)> = Vec::new();
    let mut fullscreen_panes: Vec<(FloatRect, Element, bool)> = Vec::new();
    let rounded_tiles =
        !spatial && animation::rounds_tiles(ctx, pane_config.border_mode, workspace.panes.len());
    // Tiles off screen need no surface of their own. The margin leaves room for a shadow.
    let screen = layer.visible_bounds.unwrap_or(bounds);
    let on_screen = |rect: FloatRect| {
        const MARGIN: f32 = 4.0;
        rect.x < screen.x + screen.w + MARGIN
            && screen.x < rect.x + rect.w + MARGIN
            && rect.y < screen.y + screen.h + MARGIN
            && screen.y < rect.y + rect.h + MARGIN
    };
    // How far the whole canvas is drawn from where its view rests. Whole cells move the tiles
    // here; only a floating tile can show the fraction.
    let mut pan = (0.0, 0.0);
    if spatial {
        let offset = animation::spatial_pan(ctx, workspace);
        let cells = (offset.x.trunc(), offset.y.trunc());
        pan = (offset.x - cells.0, offset.y - cells.1);
        for placement in &mut placements {
            if crate::layout::TileSource::place(workspace, placement.id).is_some() {
                placement.rect.x += cells.0;
                placement.rect.y += cells.1;
            }
        }
    }
    let floating_tiles = spatial
        && animation::floats_spatial_tiles(
            ctx,
            placements
                .iter()
                .filter(|placement| on_screen(placement.rect))
                .count(),
        );
    for pane in ordered_panes(workspace, focused_pane, |pane| {
        pane_border_alert(
            pane,
            focused_pane == Some(pane.id),
            &ctx.state.config.pane,
            &ctx.state.agent_attention,
        )
        .is_some()
    }) {
        if !layer.panes.includes(pane) {
            continue;
        }
        // On its way into the corner tray, or back out: 0.0 on screen, 1.0 resting as a pill.
        let minimize = if layer.scratch {
            0.0
        } else {
            animation::minimize_progress(ctx, pane)
        };
        if pane.minimized && minimize >= 1.0 {
            continue;
        }
        // A pane away in a drag to another window shows only beside the pointer, once it has
        // shrunk into the picture of it there.
        if !layer.scratch && ctx.state.drag_and_drop.is_away(pane.id) {
            if pane_surfaces
                && let Some((rect, element)) =
                    leaving_picture(ctx, pane.id, bounds, layer.floating_bounds, top_offset)
            {
                floating_panes.push((rect, element, false));
            }
            continue;
        }
        // Floating geometry is stored in canvas-origin coordinates; translate it by the (possibly
        // negative) letterbox origin so a follower's floats sit inside the centered canvas. This is
        // a no-op for the controller and local sessions, where `bounds` starts at the origin.
        let floating_rect = FloatRect {
            x: pane.floating_rect.x + layer.float_origin.0,
            y: pane.floating_rect.y + layer.float_origin.1,
            ..pane.floating_rect
        };
        let base_rect = placement_for(&placements, pane.id).unwrap_or_else(|| {
            if pane.closing {
                floating_rect
            } else if pane.floating {
                clamp_floating_rect(floating_rect, layer.floating_bounds)
            } else {
                clamp_float_rect(floating_rect, bounds)
            }
        });
        let moving = dragged.filter(|drag| drag.pane_id == pane.id);
        // Sliding and paint-effect panes use their real destination for the whole animation. Slide
        // carries the pane in below; Portal and Scan repaint its cells in place.
        let slides = crate::layout::anim::pane_slides(ctx.state.config.animations, pane);
        // Read unconditionally - see the note on `scale_progress` below. Keeping the key evaluated
        // while the pane is settled is what gives a later transition a value to depart from.
        let slide_progress = animation::slide_progress(ctx, pane, layer.pane_slide_key(pane.id));
        let pane_opening = crate::layout::anim::pane_opening_transition(pane);
        let sliding_now = slides && (pane_opening || pane.closing);
        let reveal_effect =
            crate::layout::anim::pane_reveal_effects_for_pane(ctx.state.config.animations, pane);
        let revealing_now = reveal_effect && (pane_opening || pane.closing);
        // Unconditional for the same reason as the two reads around it.
        let reveal_progress = animation::pane_reveal_progress(ctx, pane);
        let animation_spec =
            crate::layout::anim::pane_animation_for_pane(ctx.state.config.animations, pane);
        // Evaluate the key even while settled. A keyed transition starts at its first target,
        // so reading it only on close would initialize it at 0 and skip the shrink. Keeping it
        // at 1 while settled gives the close a value to depart from.
        let scale_progress = animation::scale_progress(ctx, pane, layer.pane_scale_key(pane.id));
        // Whether the clip supplies the visible shrink. Only a lifecycle snapshot gets the
        // fixed-allocation path; bare flags still use the legacy geometry transition.
        let scale_transition = pane
            .opening_animation
            .is_some_and(|snapshot| snapshot.active)
            || pane
                .closing_animation
                .is_some_and(|snapshot| snapshot.active);
        let scales = animation_spec.kind == crate::layout::anim::PaneAnimationStyle::Scale
            && scale_transition;
        // Slide carries the pane inside a clip, the paint effects repaint its cells, and Scale
        // clips the settled subtree - so all three keep the terminal grid and titlebar on their
        // final allocation rather than re-laying it out every frame.
        let canvas_target_rect = if sliding_now || revealing_now || scales {
            base_rect
        } else if pane.closing
            && animation_spec.kind != crate::layout::anim::PaneAnimationStyle::Off
        {
            // Preserve the legacy bare-flag close path for un-snapshotted panes. Off has no
            // geometry effect: a retained closing pane (the last scratch pane, held while the
            // dropdown retracts) stays at its full rect and disappears through opacity instead.
            close_rect(floating_rect)
        } else if pane.opening
            && crate::layout::anim::geometry_animation_enabled(
                &ctx.state,
                pane,
                layer.viewport_changed,
            )
        {
            close_rect(base_rect)
        } else if let Some(drag) = moving
            && !pane.fullscreen
        {
            if !drag.floating && workspace.layout_kind == crate::layout::model::LayoutKind::Spatial
            {
                drag.rect
            } else {
                clamp_floating_rect(
                    drag.rect,
                    if drag.floating {
                        layer.floating_bounds
                    } else {
                        bounds
                    },
                )
            }
        } else {
            base_rect
        };
        let target_rect = if pane.fullscreen && !pane.closing {
            layer.fullscreen_bounds
        } else {
            canvas_rect_to_root(canvas_target_rect, top_offset)
        };
        let config =
            animation::transition_config_for(ctx, pane, layer.viewport_changed, target_rect);
        // Between its rect and its pill, the pane follows the minimize progress straight, with no
        // rect transition of its own trailing behind.
        let (target_rect, config) = if minimize > 0.0 && !pane.fullscreen {
            (
                toward_tray_slot(ctx, layer, pane.id, target_rect, minimize),
                crate::layout::anim::instant_transition(),
            )
        } else {
            (target_rect, config)
        };
        let animated_rect = if pane_surfaces {
            target_rect
        } else {
            ctx.transition(layer.pane_rect_key(pane.id), target_rect, config)
        };

        // Scale owns the visible motion in its clip viewport; its pane subtree always receives the
        // settled destination rather than an intermediate geometry transition value.
        let render_rect = if scales { target_rect } else { animated_rect };
        // With merged borders, a bar title must keep its left edge off a neighbor's right border,
        // or its background would cover the seam. Compact titlebars live in the frame border and
        // do not need this spacer.
        let left_seam = pane_config.show_titles
            && pane_config.titlebar == crate::pane::chrome::PaneTitlebarMode::Bar
            && tile_gap.horizontal < 0.0
            && !pane.floating
            && !pane.fullscreen
            && placements.iter().any(|other| {
                other.id != pane.id
                    && (other.rect.x + other.rect.w - 1.0 - base_rect.x).abs() < 0.5
                    && other.rect.y <= base_rect.y + 0.5
                    && base_rect.y < other.rect.y + other.rect.h - 0.5
            });
        // A tile only joins the merged border layer once its rect and paint effect have settled:
        // while either animates it sweeps across settled panes, and Exact-merging every transient
        // overlap would smear junction glyphs along the way.
        // A sliding pane's rectangle never moves, so `rect_settled` calls it settled from the first
        // frame while it is in fact still travelling into place behind its clip. Merged seams and
        // seam titles have to wait for it to arrive, or a pane still off-screen would contribute
        // junction glyphs and park a title over its empty tile.
        let settled = rect_settled(animated_rect, target_rect)
            && slide_progress >= 1.0
            && reveal_progress >= 1.0
            && scale_progress >= 1.0;
        // Dividers always use target layout placements, including panes mid-open or mid-reflow.
        // Animating tiles still paint above the seams, so glyphs only show in emerging gaps
        // instead of vanishing for the whole spawn/close geometry animation. Reveal titles remain
        // in their effected pane until the paint transition settles.
        if divider_mode && !pane.floating && !pane.fullscreen && !pane.closing && moving.is_none() {
            divider_panes.push(pane.id);
            if let Some((_, color)) = pane_border_alert(
                pane,
                focused_pane == Some(pane.id),
                &ctx.state.config.pane,
                &ctx.state.agent_attention,
            ) {
                divider_alerts.push((pane.id, color));
            }
        }
        // Capped titles paint their seam cap in the neighbor's title color so a shared cell reads
        // as a split junction; only same-row neighbors (their titlebar on this pane's top row)
        // qualify, so a taller pane above the seam leaves the cap on the plain backdrop.
        let (seam_left_bg, seam_right_bg) = if merge_layering
            && !pane.floating
            && !pane.fullscreen
            && pane_config.show_titles
            && pane_config.titlebar == crate::pane::chrome::PaneTitlebarMode::Bar
            && ctx
                .state
                .config
                .effective_cap_style(ctx.state.config.pane.title_style)
                .chars()
                .is_some()
        {
            seam_neighbor_title_bgs(ctx, &placements, pane.id, base_rect, focused_pane)
        } else {
            (None, None)
        };
        let merge_enabled =
            merge_layering && !pane.floating && !pane.fullscreen && moving.is_none() && settled;
        // A border/integrated title lives on the pane's top row, and the tile above owns that row
        // in both gapped modes: it is the divider row in dividers mode, and the overlapped seam row
        // in merged mode. Either way the Frame cannot keep the title - it has to be drawn into the
        // row separately, after the neighbor that shares it.
        // A spatial tile owns its title row wherever it moves. Sharing that
        // row would change its terminal grid as neighbours come and go.
        let title_row_shared_with_tile_above = !spatial
            && !pane.floating
            && !pane.fullscreen
            && pane_config.show_titles
            && matches!(
                pane_config.titlebar,
                crate::pane::chrome::PaneTitlebarMode::Border
                    | crate::pane::chrome::PaneTitlebarMode::Integrated
            )
            && pane_has_tile_above(&placements, pane.id, tile_gap.vertical);
        // Ordinary geometry animations keep their established divider-title timing. Paint effects
        // are different: their title may leave the effect scope only with the fully settled pane.
        let title_on_divider =
            divider_mode && title_row_shared_with_tile_above && (!reveal_effect || settled);
        if title_on_divider && divider_panes.contains(&pane.id) {
            divider_title_panes.push(pane.id);
        }
        // Whichever pane draws later owns the shared seam row, and `ordered_panes` draws the
        // focused pane last - so a title below the focused pane would be painted over by its bottom
        // border. It moves to a strip drawn above every tile instead. Unsettled tiles keep their
        // in-frame header: they already draw above the settled layer, so nothing buries them.
        let title_on_seam = merge_enabled && title_row_shared_with_tile_above;
        let merge = PaneMerge {
            enabled: merge_enabled,
            left_seam,
            seam_left_bg,
            seam_right_bg,
            title_on_divider,
            title_on_seam,
        };
        let kind = if layer.scratch {
            PaneKind::Scratch
        } else if pane.fullscreen {
            PaneKind::Fullscreen
        } else if pane.floating {
            PaneKind::Floating
        } else if spatial {
            PaneKind::Spatial
        } else {
            PaneKind::Tiled
        };
        let fade = animation::pane_fade(ctx, pane);
        let (layout_rect, surface_style, surface_motion) = if pane_surfaces && !scales {
            let local_moving = ctx
                .state
                .moving_pane
                .filter(|session| session.id == pane.id);
            let resizing_this = ctx
                .state
                .resizing_pane
                .as_ref()
                .is_some_and(|session| session.id == pane.id);
            let split_dragging = !pane.floating && ctx.state.split_drag.is_some();
            let floating = pane.floating && !pane.fullscreen && !pane.opening && !pane.closing;
            let floating_style = || animation::PaneSurfaceStyle {
                promote: true,
                opacity: if focused_pane == Some(pane.id) {
                    ctx.state.config.desktop_floating_active_opacity
                } else {
                    ctx.state.config.desktop_floating_inactive_opacity
                },
                fade: true,
                chrome: Some(animation::floating_pane_chrome()),
                ..Default::default()
            };
            if let Some(session) = local_moving {
                let cell = render_rect.to_rect();
                let sub_dx = render_rect.x - f32::from(cell.x);
                let sub_dy = render_rect.y - f32::from(cell.y);
                let tear_off = session.outside_window
                    && !layer.scratch
                    && ctx.host().supports_windows()
                    && crate::ops::window::can_tear_off_pane(&ctx.state, pane.id);
                (
                    FloatRect {
                        x: f32::from(cell.x),
                        y: f32::from(cell.y),
                        w: f32::from(cell.w),
                        h: f32::from(cell.h),
                    },
                    animation::PaneSurfaceStyle {
                        promote: true,
                        offset: (sub_dx, sub_dy),
                        size_delta: (0.0, 0.0),
                        // A carried pane looks like one without focus; leaving the window, fainter.
                        opacity: ctx.state.config.desktop_floating_inactive_opacity
                            * if tear_off { 0.75 } else { 1.0 },
                        fade: false,
                        motion_from: None,
                        chrome: Some(animation::lifted_pane_chrome()),
                    },
                    false,
                )
            } else if floating_tiles
                && kind == PaneKind::Spatial
                && !revealing_now
                && on_screen(base_rect)
            {
                let settle = ctx.transition(
                    animation::spatial_settle_key(pane.id),
                    FloatRect::default(),
                    crate::layout::anim::instant_transition(),
                );
                let rest = ctx
                    .state
                    .resizing_pane
                    .as_ref()
                    .filter(|session| session.id == pane.id)
                    .map(|session| session.place_rest)
                    .unwrap_or_default();
                let shown = FloatRect {
                    x: render_rect.x + pan.0 + settle.x + rest.x,
                    y: render_rect.y + pan.1 + settle.y + rest.y,
                    w: (render_rect.w + settle.w + rest.w).max(1.0),
                    h: (render_rect.h + settle.h + rest.h).max(1.0),
                };
                let cell = FloatRect {
                    x: shown.x.round(),
                    y: shown.y.round(),
                    w: shown.w.ceil(),
                    h: shown.h.ceil(),
                };
                let still = shown == render_rect;
                (
                    if still { render_rect } else { cell },
                    animation::PaneSurfaceStyle {
                        offset: (shown.x - cell.x, shown.y - cell.y),
                        size_delta: (shown.w - cell.w, shown.h - cell.h),
                        ..floating_style()
                    },
                    still,
                )
            } else if resizing_this || split_dragging {
                let bx = render_rect.x.floor();
                let by = render_rect.y.floor();
                let bw = render_rect.w.ceil().max(1.0);
                let bh = render_rect.h.ceil().max(1.0);
                let sub_dx = render_rect.x - bx;
                let sub_dy = render_rect.y - by;
                let sub_dw = render_rect.w - bw;
                let sub_dh = render_rect.h - bh;
                let has_subcell = sub_dx.abs() > 1e-4
                    || sub_dy.abs() > 1e-4
                    || sub_dw.abs() > 1e-4
                    || sub_dh.abs() > 1e-4;
                // Floats need their own surface for opacity and shadows even on cell boundaries.
                if has_subcell || floating {
                    let style = if floating {
                        floating_style()
                    } else {
                        animation::PaneSurfaceStyle::default()
                    };
                    (
                        FloatRect {
                            x: bx,
                            y: by,
                            w: bw,
                            h: bh,
                        },
                        animation::PaneSurfaceStyle {
                            promote: true,
                            offset: (sub_dx, sub_dy),
                            size_delta: (sub_dw, sub_dh),
                            ..style
                        },
                        false,
                    )
                } else {
                    (render_rect, animation::PaneSurfaceStyle::default(), !scales)
                }
            } else if !pane.floating
                && workspace.layout_kind == crate::layout::model::LayoutKind::Scrollable
                && workspace.scrollable_pan_offset.is_some()
            {
                let cell = render_rect.to_rect();
                let sub_dx = render_rect.x - f32::from(cell.x);
                if sub_dx.abs() > 1e-4 {
                    (
                        FloatRect {
                            x: f32::from(cell.x),
                            y: f32::from(cell.y),
                            w: f32::from(cell.w),
                            h: f32::from(cell.h),
                        },
                        animation::PaneSurfaceStyle {
                            promote: true,
                            offset: (sub_dx, 0.0),
                            size_delta: (0.0, 0.0),
                            opacity: 1.0,
                            fade: false,
                            motion_from: None,
                            chrome: None,
                        },
                        false,
                    )
                } else {
                    (render_rect, animation::PaneSurfaceStyle::default(), !scales)
                }
            } else if floating {
                // A dropped pane glides the last fraction of a cell into place; the session
                // already holds the snapped rect, so other clients see it there at once.
                let settled = ctx.transition(
                    animation::float_settle_key(pane.id),
                    pane.floating_rect,
                    crate::layout::anim::instant_transition(),
                );
                let shown = FloatRect {
                    x: render_rect.x + settled.x - pane.floating_rect.x,
                    y: render_rect.y + settled.y - pane.floating_rect.y,
                    ..render_rect
                };
                let cell = shown.to_rect();
                let offset = (shown.x - f32::from(cell.x), shown.y - f32::from(cell.y));
                let settling = settled != pane.floating_rect;
                (
                    if settling {
                        FloatRect {
                            x: f32::from(cell.x),
                            y: f32::from(cell.y),
                            w: f32::from(cell.w),
                            h: f32::from(cell.h),
                        }
                    } else {
                        render_rect
                    },
                    animation::PaneSurfaceStyle {
                        offset,
                        ..floating_style()
                    },
                    !settling,
                )
            } else {
                (render_rect, animation::PaneSurfaceStyle::default(), !scales)
            }
        } else {
            (render_rect, animation::PaneSurfaceStyle::default(), !scales)
        };
        // Keep the tile's shadow at rest and through motion. Paint effects and Scale draw the
        // pane themselves until it settles.
        let mut surface_style = if rounded_tiles
            && !pane.floating
            && !pane.fullscreen
            && !scales
            && !revealing_now
            && surface_style.chrome.is_none()
        {
            animation::PaneSurfaceStyle {
                promote: true,
                chrome: Some(animation::tile_chrome()),
                ..surface_style
            }
        } else {
            surface_style
        };
        let preview = kind == PaneKind::Spatial && workspace.spatial.preview();
        let element = if preview {
            spatial_preview(ctx, pane, layout_rect, focused_pane == Some(pane.id))
        } else {
            pane_element(
                ctx,
                pane,
                layout_rect,
                focused_pane,
                layer.badge(),
                kind,
                merge,
                scales,
                fade,
            )
        };
        // A fixed EffectScope -> Canvas -> clip hierarchy hosts every style. Only offsets,
        // clip dimensions and the effect change, so mixed open/close styles cannot remount
        // the terminal when the lifecycle switches recipes.
        let offset = if slides {
            crate::layout::anim::slide_offset(layout_rect, pane.slide_edge, slide_progress)
        } else {
            (0.0, 0.0)
        };
        let mut chrome = pane_frame_chrome(
            ctx,
            PaneContent::resolve(&ctx.state, pane),
            focused_pane,
            kind,
        );
        // The surface clips the whole pane, including the frame. Let square strokes reach
        // the corners without losing the tile, floating or drag shadow. Spatial previews
        // draw their own thumbnail instead of the configured pane frame.
        if !preview
            && chrome.show_border
            && chrome.border_style != BorderStyle::Rounded
            && let Some(surface) = &mut surface_style.chrome
        {
            surface.corner_radius = 0.0;
        }
        chrome.show_border &= scales;
        let element = clipped_pane_element(
            element,
            layout_rect,
            animation_spec.scale_from,
            if scales { scale_progress } else { 1.0 },
            offset,
            layer.pane_clip_key(pane.id),
            ScaleOverlay { chrome, fade },
            pane_surfaces && !scales,
        );
        let element_rect = if scales {
            scale_clip_rect(layout_rect, animation_spec.scale_from, scale_progress)
        } else {
            layout_rect
        };
        let motion = if animation_spec.kind == crate::layout::anim::PaneAnimationStyle::Particles {
            animation::pane_paint_motion(ctx, pane)
        } else {
            crate::layout::anim::PanePaintMotion::Fixed(1.0)
        };
        let (element_rect, element) = super::pane_particles::particle_pane(
            element,
            element_rect,
            motion,
            pane.closing,
            u64::from(pane.id),
            format!("{}-presentation", layer.pane_clip_key(pane.id)).into(),
            theme,
            pane_surfaces,
            // A request just reached this pane's agent, or its answer came back.
            ctx.state
                .agent_handoff
                .ripple(crate::state::HandoffTarget {
                    attachment: ctx.state.runtime_epoch,
                    pane: pane.id,
                    pty_generation: pane.pty_generation,
                })
                .map(
                    |(start_tick, direction)| super::pane_particles::PaneHandoff {
                        start_tick,
                        direction,
                        title_row: pane_config.show_titles
                            && pane_config.titlebar.takes_outer_row(),
                    },
                ),
        );
        let element = if pane_surfaces {
            // Pinning moves the pane to another layer, where its wrapper mounts afresh and would
            // appear in place: start it from where the pane was last drawn.
            let motion_from = if layer.scratch {
                None
            } else {
                let pinned = ctx
                    .state
                    .pinned_when_drawn
                    .borrow_mut()
                    .insert(pane.id, (pane.pinned, layout_rect))
                    .filter(|(was_pinned, _)| *was_pinned != pane.pinned)
                    .map(|(_, rect)| rect.to_rect());
                // A pane dropped from another window starts where its picture was.
                let arrival = &ctx.state.drag_and_drop.arrival;
                let arrived = arrival.get().filter(|(id, _)| *id == pane.id);
                if arrived.is_some() {
                    arrival.set(None);
                }
                arrived.map(|(_, rect)| rect.to_rect()).or(pinned)
            };
            animation::pane_surface(
                element,
                layer.pane_rect_key(pane.id),
                config,
                surface_motion,
                animation::PaneSurfaceStyle {
                    motion_from,
                    ..surface_style
                },
            )
        } else {
            element
        };
        if title_on_seam && let Some(seam) = seam_title_element(ctx, pane, focused_pane) {
            let title_rect = FloatRect {
                x: render_rect.x + seam.inset,
                y: render_rect.y,
                w: (render_rect.w - seam.inset * 2.0).max(0.0),
                h: 1.0,
            };
            seam_titles.push((title_rect, seam.element));
        }
        // Closing tiles finish above the live tiled layout. Backdrop-aware reveal effects let
        // the expanding neighbor show through wherever the closing effect has erased content.
        let above_settled_tiles = merge_layering || divider_mode;
        if pane.fullscreen {
            fullscreen_panes.push((element_rect, element, pane.closing));
        } else if pane.floating {
            if minimize > 0.0 {
                tray_bound.push((element_rect, element, pane.closing));
            } else {
                floating_panes.push((element_rect, element, pane.closing));
            }
        } else if pane.closing {
            closing_tiles.push((element_rect, element));
        } else if moving.is_some() {
            // Above every settled tile and the drop outline, in every border mode.
            dragged_tiles.push((element_rect, element));
        } else if above_settled_tiles
            && (!settled || (divider_mode && (pane.opening || pane.closing)))
        {
            animating_tiles.push((element_rect, element));
        } else {
            canvas = canvas.child_at(element_rect.to_rect(), element);
        }
    }
    ctx.state.current().remote_drag_snap.set(None);

    if divider_mode {
        let highlight_focused = ctx.state.config.pane.highlight_focused_border;
        let normal_style = Style::new().fg(crate::ops::theme::pane_frame_foreground(
            theme, false, false,
        ));
        let mode_color = focused_pane
            .filter(|id| ctx.state.focused_pane_target() == Some((*id, layer.scratch)))
            .and_then(|_| animation::mode_border_color(ctx));
        let target = mode_color.unwrap_or_else(|| {
            crate::ops::theme::pane_frame_foreground(theme, true, highlight_focused)
        });
        let fg = focused_pane
            .and_then(|id| {
                crate::pane::lifecycle::find_pane_in_namespace(&ctx.state, id, layer.scratch)
            })
            .map_or(Paint::Solid(target), |pane| {
                animation::chrome_color(ctx, pane, ChromeSlot::DividerFg, target)
            });
        let mut focused_style = Style::new().fg(fg);
        if mode_color.is_some() {
            focused_style = focused_style.transform_fg(animation::mode_border_pulse(ctx));
        }
        let highlight_focused = highlight_focused || mode_color.is_some();
        let title_on_dividers = pane_config.show_titles
            && matches!(
                pane_config.titlebar,
                crate::pane::chrome::PaneTitlebarMode::Border
                    | crate::pane::chrome::PaneTitlebarMode::Integrated
            );
        // Quiet seams first, alerting seams next, focused contacts last so junctions inherit the
        // highest-priority visible state. Divider alerts are deliberately static.
        let mut dividers = internal_dividers_for(&placements, &divider_panes);
        dividers.sort_by_key(|divider| {
            (
                divider_alerts
                    .iter()
                    .any(|(id, _)| divider.touches_pane(*id)),
                focused_pane.is_some_and(|id| divider.touches_pane(id)) && highlight_focused,
            )
        });
        for divider in dividers {
            let divider_rect = canvas_rect_to_root(divider.rect, top_offset).to_rect();
            let touches_focus = focused_pane.is_some_and(|id| divider.touches_pane(id));
            let alert = divider_alerts
                .iter()
                .find(|(id, _)| divider.touches_pane(*id))
                .map(|(_, color)| *color);
            let divider_style = if touches_focus && (highlight_focused || alert.is_none()) {
                focused_style
            } else if let Some(color) = alert {
                Style::new().fg(crate::ops::theme::pane_frame_alert_foreground(theme, color))
            } else {
                normal_style
            };
            let element: Element = match divider.orientation {
                Orientation::Vertical => Divider::vertical().style(divider_style).into(),
                Orientation::Horizontal => {
                    let mut line = Divider::horizontal().style(divider_style);
                    if title_on_dividers
                        && let Some(below) = divider.below
                        && divider_title_panes.contains(&below)
                        && let Some(pane) = workspace.panes.iter().find(|pane| pane.id == below)
                    {
                        let border_pad_left = if pane_config.titlebar
                            == crate::pane::chrome::PaneTitlebarMode::Border
                        {
                            let pane_left = placements
                                .iter()
                                .find(|placement| placement.id == below)
                                .map(|placement| placement.rect.x);
                            if pane_left.is_some_and(|x| divider.rect.x < x - 0.5) {
                                2
                            } else {
                                1
                            }
                        } else {
                            0
                        };
                        if let Some(title) = divider_title_element(ctx, pane, focused_pane) {
                            line = match pane_config.titlebar {
                                // Embed the title in the line, like a Frame border header: one leading
                                // `─` after any `├` junction, and no trailing gap before the line
                                // continues. Horizontal dividers extend one cell into a vertical for
                                // that junction, so inset past the junction cell when present.
                                crate::pane::chrome::PaneTitlebarMode::Border => line
                                    .label(title)
                                    .label_alignment(Align::Start)
                                    .label_padding_axes(border_pad_left, 0),
                                // Fill the whole gap row with the titlebar strip, replacing the line.
                                crate::pane::chrome::PaneTitlebarMode::Integrated => line
                                    .label(title)
                                    .label_alignment(Align::Stretch)
                                    .label_padding(0),
                                crate::pane::chrome::PaneTitlebarMode::Bar
                                | crate::pane::chrome::PaneTitlebarMode::Inset => line,
                            };
                        }
                    }
                    line.into()
                }
            };
            canvas = canvas.child_at(divider_rect, element);
        }
    }

    // Above every settled tile, so the neighbor sharing their row can never paint its bottom border
    // over them - but below the moving tiles, which sweep over the settled layer as one piece and
    // must not be crossed by a stray row of someone else's chrome.
    for (rect, element) in seam_titles {
        canvas = canvas.child_at(rect.to_rect(), element);
    }
    if let Some((rect, element)) = drop_outline(ctx, layer, &moving_here, top_offset) {
        canvas = canvas.child_at(rect, element);
    }
    for (rect, element) in animating_tiles.into_iter().chain(dragged_tiles) {
        canvas = canvas.child_at(rect.to_rect(), element);
    }
    // Inert follower hitboxes can erase partially clipped frame rows with their empty widgets.
    if resize_strips_enabled {
        // Draggable strips sit above every tiled pane but below floating/fullscreen panes, so a
        // floating pane occludes split handles underneath it instead of passing drag events through.
        for (rect, element) in tiled_resize_strips(ctx, &placements, workspace) {
            canvas = canvas.child_at(rect, element);
        }
    }
    let canvas = paint_only_pane_layer(canvas, closing_tiles);
    let canvas = if layer.scratch {
        crate::scratchpad::clip_docked_panes(
            ctx,
            canvas,
            layer.scratch_sub_y,
            layer.scratch_rest_dy,
        )
    } else {
        canvas
    };
    floating_panes.extend(tray_bound);
    let canvas = raised_pane_layer(canvas, floating_panes);
    raised_pane_layer(canvas, fullscreen_panes)
}

/// Live panes occlude lower pointer targets and scrollbar zones. Retained closing panes
/// paint above their own layer but pass input through to that live canvas.
fn raised_pane_layer(mut canvas: Canvas, panes: Vec<(FloatRect, Element, bool)>) -> Canvas {
    let mut closing = Vec::new();
    for (rect, element, retained) in panes {
        if retained {
            closing.push((rect, element));
        } else {
            canvas = canvas.child_at(rect.to_rect(), element);
        }
    }
    paint_only_pane_layer(canvas, closing)
}

fn paint_only_pane_layer(mut canvas: Canvas, panes: Vec<(FloatRect, Element)>) -> Canvas {
    // Reorder siblings to paint retained panes above live tiles; never relocate them to a
    // different parent. Their permanent passthrough presentation canvas and disabled input
    // callbacks keep retained terminals inert without a separate closing subtree.
    for (rect, element) in panes {
        canvas = canvas.child_at(rect.to_rect(), element);
    }
    canvas
}

#[derive(Clone, Debug, PartialEq)]
struct InternalDivider {
    orientation: Orientation,
    rect: FloatRect,
    /// Pane above a horizontal divider. Vertical dividers leave it `None`.
    above: Option<PaneId>,
    /// Pane below a horizontal divider. Border/integrated titles in dividers mode are drawn into
    /// this segment; vertical dividers leave it `None`.
    below: Option<PaneId>,
    /// Pane left of a vertical divider. Horizontal dividers leave it `None`.
    left: Option<PaneId>,
    /// Pane right of a vertical divider. Horizontal dividers leave it `None`.
    right: Option<PaneId>,
}

impl InternalDivider {
    fn touches_pane(&self, pane: PaneId) -> bool {
        self.above == Some(pane)
            || self.below == Some(pane)
            || self.left == Some(pane)
            || self.right == Some(pane)
    }
}

/// Derive visible split separators from final pane adjacency. Extending each segment by one cell
/// along its span makes nested split endpoints overlap, allowing tui-lipan to compose junctions.
fn internal_dividers(placements: &[PanePlacement]) -> Vec<InternalDivider> {
    if placements.len() < 2 {
        return Vec::new();
    }

    let min_x = placements
        .iter()
        .map(|placement| placement.rect.x)
        .fold(f32::INFINITY, f32::min);
    let min_y = placements
        .iter()
        .map(|placement| placement.rect.y)
        .fold(f32::INFINITY, f32::min);
    let max_x = placements
        .iter()
        .map(|placement| placement.rect.x + placement.rect.w)
        .fold(f32::NEG_INFINITY, f32::max);
    let max_y = placements
        .iter()
        .map(|placement| placement.rect.y + placement.rect.h)
        .fold(f32::NEG_INFINITY, f32::max);
    let mut dividers = Vec::new();

    for (index, first) in placements.iter().enumerate() {
        for second in &placements[index + 1..] {
            let (left_placement, right_placement) = if first.rect.x <= second.rect.x {
                (first, second)
            } else {
                (second, first)
            };
            let left = left_placement.rect;
            let right = right_placement.rect;
            let overlap_top = left.y.max(right.y);
            let overlap_bottom = (left.y + left.h).min(right.y + right.h);
            if (left.x + left.w + 1.0 - right.x).abs() < 0.5 && overlap_bottom > overlap_top {
                let y = (overlap_top - 1.0).max(min_y);
                let bottom = (overlap_bottom + 1.0).min(max_y);
                let divider = InternalDivider {
                    orientation: Orientation::Vertical,
                    rect: FloatRect {
                        x: left.x + left.w,
                        y,
                        w: 1.0,
                        h: bottom - y,
                    },
                    above: None,
                    below: None,
                    left: Some(left_placement.id),
                    right: Some(right_placement.id),
                };
                push_internal_divider(&mut dividers, divider);
            }

            let (top_placement, bottom_placement) = if first.rect.y <= second.rect.y {
                (first, second)
            } else {
                (second, first)
            };
            let top = top_placement.rect;
            let bottom_rect = bottom_placement.rect;
            let overlap_left = top.x.max(bottom_rect.x);
            let overlap_right = (top.x + top.w).min(bottom_rect.x + bottom_rect.w);
            if (top.y + top.h + 1.0 - bottom_rect.y).abs() < 0.5 && overlap_right > overlap_left {
                let x = (overlap_left - 1.0).max(min_x);
                let right = (overlap_right + 1.0).min(max_x);
                let divider = InternalDivider {
                    orientation: Orientation::Horizontal,
                    rect: FloatRect {
                        x,
                        y: top.y + top.h,
                        w: right - x,
                        h: 1.0,
                    },
                    above: Some(top_placement.id),
                    below: Some(bottom_placement.id),
                    left: None,
                    right: None,
                };
                push_internal_divider(&mut dividers, divider);
            }
        }
    }

    dividers
}

fn internal_dividers_for(
    placements: &[PanePlacement],
    eligible_panes: &[PaneId],
) -> Vec<InternalDivider> {
    let settled: Vec<_> = placements
        .iter()
        .copied()
        .filter(|placement| eligible_panes.contains(&placement.id))
        .collect();
    internal_dividers(&settled)
}

fn push_internal_divider(dividers: &mut Vec<InternalDivider>, mut divider: InternalDivider) {
    loop {
        let merge_index = dividers
            .iter()
            .position(|existing| match divider.orientation {
                Orientation::Vertical => {
                    // Keep per left|right pair so a focused seam can accent only the contact that
                    // touches the focused pane instead of the whole column.
                    existing.orientation == Orientation::Vertical
                        && existing.left == divider.left
                        && existing.right == divider.right
                        && (existing.rect.x - divider.rect.x).abs() < 0.5
                        && existing.rect.y <= divider.rect.y + divider.rect.h
                        && divider.rect.y <= existing.rect.y + existing.rect.h
                }
                Orientation::Horizontal => {
                    // Keep per-lower-pane segments so a border/integrated title can ride the
                    // divider above its own pane without being merged into a neighbor's span.
                    existing.orientation == Orientation::Horizontal
                        && existing.above == divider.above
                        && existing.below == divider.below
                        && (existing.rect.y - divider.rect.y).abs() < 0.5
                        && existing.rect.x <= divider.rect.x + divider.rect.w
                        && divider.rect.x <= existing.rect.x + existing.rect.w
                }
            });
        let Some(index) = merge_index else {
            dividers.push(divider);
            return;
        };
        let existing = dividers.swap_remove(index);
        match divider.orientation {
            Orientation::Vertical => {
                let start = existing.rect.y.min(divider.rect.y);
                let end = (existing.rect.y + existing.rect.h).max(divider.rect.y + divider.rect.h);
                divider.rect.y = start;
                divider.rect.h = end - start;
            }
            Orientation::Horizontal => {
                let start = existing.rect.x.min(divider.rect.x);
                let end = (existing.rect.x + existing.rect.w).max(divider.rect.x + divider.rect.w);
                divider.rect.x = start;
                divider.rect.w = end - start;
            }
        }
    }
}

/// Title backgrounds of the tiled neighbors sharing this pane's left and right seam columns, but
/// only when the neighbor's titlebar sits on this pane's top row (so its cap meets ours in the
/// shared cell). A taller pane above the seam shows a border there instead and yields `None`, so
/// the cap falls back to the backdrop. Returns `(left, right)`.
fn seam_neighbor_title_bgs(
    ctx: &Context<AppRoot>,
    placements: &[PanePlacement],
    pane_id: PaneId,
    base_rect: FloatRect,
    focused_pane: Option<PaneId>,
) -> (Option<Paint>, Option<Paint>) {
    let same_top_row = |other: &PanePlacement| (other.rect.y - base_rect.y).abs() < 0.5;
    let color_of = |id: PaneId| {
        crate::pane::lifecycle::find_pane(&ctx.state, id)
            .map(|pane| pane_title_bg(ctx, pane, focused_pane == Some(id)))
    };

    // A neighbor across the left seam has its right border column on our left column; across the
    // right seam, its left column is on our right border column.
    let left = placements
        .iter()
        .find(|other| {
            other.id != pane_id
                && same_top_row(other)
                && (other.rect.x + other.rect.w - 1.0 - base_rect.x).abs() < 0.5
        })
        .and_then(|other| color_of(other.id));
    let right = placements
        .iter()
        .find(|other| {
            other.id != pane_id
                && same_top_row(other)
                && (other.rect.x - (base_rect.x + base_rect.w - 1.0)).abs() < 0.5
        })
        .and_then(|other| color_of(other.id));
    (left, right)
}

/// Clip a pane that is already laid out at `rect` to a centred, animated outer rectangle. PanView's
/// fixed-size child keeps the pane's final allocation while its viewport supplies the moving clip
/// window, so terminal resize callbacks see only the settled geometry.
struct ScaleOverlay {
    chrome: PaneFrameChrome,
    /// Where the pane's own opacity is heading, and how it gets there. The overlay border is a
    /// sibling of the clipped pane rather than a child, so without this it stays fully opaque while
    /// everything inside it fades - a hard bright rectangle around a pane that is otherwise gone.
    fade: animation::Fade,
}

#[allow(clippy::too_many_arguments)]
fn clipped_pane_element(
    pane: Element,
    rect: FloatRect,
    scale_from: f32,
    progress: f32,
    slide_offset: (f32, f32),
    key: String,
    overlay: ScaleOverlay,
    fill_viewport: bool,
) -> Element {
    let visible = scale_clip_rect(rect, scale_from, progress);
    let full = rect.to_rect();
    let viewport = visible.to_rect();
    let length = |cells| {
        if fill_viewport {
            Length::Flex(1)
        } else {
            Length::Px(cells)
        }
    };
    let (width, height) = (length(viewport.w), length(viewport.h));
    let pane = Frame::new()
        .border(false)
        .width(length(full.w))
        .height(length(full.h))
        .child(pane);
    let clipped = PanView::new()
        .width(width)
        .height(height)
        .fit_content(fill_viewport)
        .offset((
            (visible.x - rect.x - slide_offset.0).round() as i32,
            (visible.y - rect.y - slide_offset.1).round() as i32,
        ))
        .clamp(false)
        .drag_to_pan(false)
        .wheel_to_pan(false)
        .child(pane);
    let overlay_style = Style {
        bg: None,
        bg_transform: None,
        ..overlay.chrome.frame_style
    };
    // The clipping frame draws the visible border. Exact merging drops its gradient.
    let border_gradient = overlay
        .chrome
        .border_gradient
        .filter(|_| overlay.chrome.show_border);
    let mut border = Frame::new()
        .width(width)
        .height(height)
        .border(overlay.chrome.show_border)
        .border_style(overlay.chrome.border_style)
        .border_gradient(border_gradient)
        .style(overlay_style)
        .child(Text::new(""));
    if border_gradient.is_some() {
        border = border.border_merge_mode(BorderMergeMode::Replace);
    }
    let border = border.key(format!("{key}-border"));
    let constrain = |element: Element| {
        if fill_viewport {
            element
        } else {
            element
                .min_width(width)
                .max_width(width)
                .min_height(height)
                .max_height(height)
        }
    };
    let border: Element =
        animation::crossfade(overlay.fade, Animated::new(constrain(border))).into();
    constrain(
        ZStack::new()
            .passthrough(true)
            .child(clipped)
            .child(border)
            .key(key),
    )
}

fn scale_clip_rect(rect: FloatRect, scale_from: f32, progress: f32) -> FloatRect {
    let scale = scale_from + (1.0 - scale_from) * progress.clamp(0.0, 1.0);
    close_rect_scaled(rect, scale)
}

/// Whether a pane's animated rect has reached its target. Transitions end by clamping to the
/// target value, so a tight epsilon only has to absorb float noise, not easing asymptotes.
fn rect_settled(animated: FloatRect, target: FloatRect) -> bool {
    let eps = 0.01;
    (animated.x - target.x).abs() < eps
        && (animated.y - target.y).abs() < eps
        && (animated.w - target.w).abs() < eps
        && (animated.h - target.h).abs() < eps
}

/// The boxes an attachment's workspace pages lay out in, for one terminal viewport.
pub(crate) struct WorkspacePageBoxes {
    /// Canvas-space rect panes tile and float inside. A follower's is the controller's canonical
    /// canvas centered in its own viewport.
    pub bounds: FloatRect,
    /// This client's own canvas, which Scrollable clamps its scrolling to.
    pub local_bounds: FloatRect,
    /// Root-space rect a fullscreen pane expands to.
    pub fullscreen_bounds: FloatRect,
}

pub(crate) fn workspace_page_boxes(
    state: &crate::state::State,
    viewport: Rect,
) -> WorkspacePageBoxes {
    WorkspacePageBoxes {
        bounds: super::follower_letterbox_bounds(state, viewport),
        local_bounds: state.canvas_bounds_from_terminal_viewport(viewport),
        fullscreen_bounds: super::follower_fullscreen_bounds(state, viewport),
    }
}

/// Where each pane of the active workspace comes to rest on this client's terminal, in terminal
/// cells: the rects [`workspace_pages`] draws once every animation and drag has settled.
///
/// Measured from the same boxes and the same placement call the renderer uses, so an automation
/// client asking where a pane is on screen gets the answer the screen gives.
pub(crate) fn settled_active_pane_rects(
    state: &crate::state::State,
    viewport: Rect,
) -> Vec<(PaneId, FloatRect)> {
    let boxes = workspace_page_boxes(state, viewport);
    let workspace = state.current().active_workspace_ref();
    let placements = workspace_target_rects_excluding_with_visible_and_float_bounds(
        workspace,
        boxes.bounds,
        boxes.bounds,
        Some(boxes.local_bounds),
        None,
        state.workspace_top_gap(),
        state.tile_gap_for(false),
    );
    let top_offset = state.content_top_offset();
    let left_offset = f32::from(state.terminal_content_left_offset(viewport));
    workspace
        .panes
        .iter()
        .filter(|pane| !pane.closing)
        .filter_map(|pane| {
            let root = if pane.fullscreen {
                boxes.fullscreen_bounds
            } else {
                canvas_rect_to_root(placement_for(&placements, pane.id)?, top_offset)
            };
            Some((
                pane.id,
                FloatRect {
                    x: root.x + left_offset,
                    ..root
                },
            ))
        })
        .collect()
}

/// Translate complete workspace canvases so pane sizes and internal seams stay fixed.
pub(crate) fn workspace_pages(
    ctx: &Context<AppRoot>,
    canvas: Canvas,
    viewport_changed: bool,
) -> Element {
    let viewport = ctx.viewport();
    let content_viewport = ctx.state.content_viewport(viewport);
    let WorkspacePageBoxes {
        bounds,
        local_bounds,
        fullscreen_bounds: root_bounds,
    } = workspace_page_boxes(&ctx.state, viewport);
    let top_offset = ctx.state.content_top_offset();
    // A relaunched client bringing its background sessions back keeps them covered, so each does
    // not flash by on its way into the background. A remote session still connecting has no
    // screens to show yet.
    if super::workspace_is_covered(&ctx.state) {
        return canvas
            .child_at(
                canvas_rect_to_root(super::empty_workspace_rect(bounds), top_offset).to_rect(),
                super::workspace_empty_panel(ctx),
            )
            .into();
    }
    let mut pages = canvas;
    for (index, offset) in super::animation::workspace_offsets(ctx, viewport_changed) {
        let workspace = if index == ctx.state.current().active_workspace
            && let Some(preview) = ctx.state.tutorial_preview.as_ref()
        {
            preview
        } else {
            &ctx.state.current().workspaces[index]
        };
        let mut page = Canvas::new()
            .width(Length::Px(content_viewport.w))
            .height(Length::Px(content_viewport.h));
        let empty = workspace
            .panes
            .iter()
            .all(|pane| pane.closing || pane.pinned);
        let spatial = workspace.layout_kind == crate::layout::model::LayoutKind::Spatial;
        if empty || spatial {
            // Everything the panes leave uncovered.
            let mut background = MouseRegion::new();
            if index == ctx.state.current().active_workspace && ctx.state.config.mouse.context_menus
            {
                let id = workspace.id;
                background = background.on_context_menu(ctx.link().callback(
                    move |event: MouseRegionEvent| {
                        crate::Msg::ContextMenu(
                            crate::ops::context_menu::ContextMenuMsg::WorkspaceBackground(
                                id,
                                (event.x, event.y),
                            ),
                        )
                    },
                ));
            }
            if spatial && !workspace.spatial.overview {
                background = background
                    .drag_threshold(1, 1)
                    .on_drag(ctx.link().callback(|event: MouseDragEvent| {
                        crate::Msg::PanSpatial(event.exact_delta_x(), event.exact_delta_y())
                    }))
                    .on_drag_end(ctx.link().callback(|_| crate::Msg::EndPanSpatial));
            }
            page = page.child_at(
                canvas_rect_to_root(local_bounds, top_offset).to_rect(),
                background.child(Spacer::new()),
            );
        }
        if empty {
            page = page.child_at(
                canvas_rect_to_root(super::empty_workspace_rect(bounds), top_offset).to_rect(),
                super::workspace_empty_panel(ctx),
            );
        }
        page = render_workspace_panes(
            ctx,
            page,
            &WorkspaceLayer {
                workspace,
                bounds,
                floating_bounds: bounds,
                visible_bounds: Some(local_bounds),
                top_gap: ctx.state.workspace_top_gap(),
                fullscreen_bounds: root_bounds,
                float_origin: (bounds.x, bounds.y),
                scratch: false,
                scratch_sub_y: 0.0,
                scratch_rest_dy: 0,
                viewport_changed,
                panes: LayerPanes::Unpinned,
            },
        );
        if spatial
            && index == ctx.state.current().active_workspace
            && let Some((rect, map)) =
                super::minimap::draw(ctx, workspace, local_bounds, top_offset)
        {
            page = page.child_at(rect, map);
        }
        let mut page = ZStack::new().passthrough(true).child(page);
        if index != ctx.state.current().active_workspace
            || offset != 0.0
            || ctx.state.tutorial_preview.is_some()
        {
            // Keep pointer gestures off moving geometry. Keyboard focus already belongs to the
            // destination; terminal clicks and resize handles become available once it settles.
            page = page.child(MouseRegion::new().capture_click(true).child(Spacer::new()));
        }
        let exact_shift = offset * f32::from(content_viewport.w);
        let multi_surface = animation::desktop_effects(ctx);
        let smooth_slide = multi_surface && offset.abs() > 1e-4;
        let shift = if smooth_slide {
            exact_shift.trunc() as i32
        } else {
            exact_shift.round() as i32
        };
        let sub_dx = if smooth_slide {
            exact_shift - shift as f32
        } else {
            0.0
        };
        let left = shift.max(0) as u16;
        let width = content_viewport
            .w
            .saturating_sub(shift.unsigned_abs() as u16);
        let fullscreen = workspace
            .panes
            .iter()
            .any(|pane| pane.fullscreen && !pane.closing);
        let (top, height) = if fullscreen {
            (0, content_viewport.h)
        } else {
            (top_offset, local_bounds.h as u16)
        };
        let page = PanView::new()
            .offset(((-shift).max(0), i32::from(top)))
            .clamp(false)
            .drag_to_pan(false)
            .wheel_to_pan(false)
            .focusable(false)
            .child(
                page.min_width(Length::Px(content_viewport.w))
                    .max_width(Length::Px(content_viewport.w))
                    .min_height(Length::Px(content_viewport.h))
                    .max_height(Length::Px(content_viewport.h)),
            )
            .key(format!(
                "rozi-workspace-canvas-{}-{index}-{}",
                ctx.state.runtime_epoch, ctx.state.pane_canvas_epoch
            ));
        let page = if index == ctx.state.current().active_workspace {
            page.semantic_name(super::sidebar::workspace_heading(&ctx.state, index))
        } else {
            page.semantic_hidden()
        };
        let page: Element = if multi_surface {
            Animated::new(page)
                .height(Length::Px(height))
                .transition(crate::layout::anim::instant_transition())
                .promote_surface(smooth_slide && sub_dx.abs() > 1e-4)
                .surface_offset(sub_dx, 0.0)
                .key(format!(
                    "rozi-workspace-surface-{}-{index}-{}",
                    ctx.state.runtime_epoch, ctx.state.pane_canvas_epoch
                ))
        } else {
            page
        };
        pages = pages.child_at(
            Rect {
                x: left as i16,
                y: top as i16,
                w: width,
                h: height,
            },
            page,
        );
    }
    let active = &ctx.state.current().workspaces[ctx.state.current().active_workspace];
    if active.panes.iter().any(|pane| pane.pinned) {
        // Drawn in root space over the pages, so it stays put while they slide underneath.
        let pinned = render_workspace_panes(
            ctx,
            Canvas::new()
                .width(Length::Px(content_viewport.w))
                .height(Length::Px(content_viewport.h)),
            &WorkspaceLayer {
                workspace: active,
                bounds,
                floating_bounds: bounds,
                visible_bounds: Some(local_bounds),
                top_gap: ctx.state.workspace_top_gap(),
                fullscreen_bounds: root_bounds,
                float_origin: (bounds.x, bounds.y),
                scratch: false,
                scratch_sub_y: 0.0,
                scratch_rest_dy: 0,
                viewport_changed,
                panes: LayerPanes::Pinned,
            },
        );
        // Passthrough on the parent lets clicks beside the pinned panes reach the page below.
        pages = pages.passthrough(true).child_at(
            Rect {
                x: 0,
                y: 0,
                w: content_viewport.w,
                h: content_viewport.h,
            },
            pinned,
        );
    }
    // Over everything on the workspace, and still while the pages slide underneath it.
    let area = canvas_rect_to_root(local_bounds, top_offset).to_rect();
    if let Some((rect, tray)) = super::minimized_tray::tray(ctx, area) {
        pages = pages.passthrough(true).child_at(rect, tray);
    }
    pages.into()
}

#[cfg(test)]
mod divider_tests {
    use super::*;

    #[test]
    fn spatial_grid_matches_the_terminal_inside_every_title_and_border() {
        use crate::layout::model::LayoutKind;
        use crate::layout::shared::SharedPaneGeometry;
        use crate::layout::spatial::Place;
        use crate::pane::chrome::{PaneBorderMode, PaneTitlebarMode};
        use crate::state::Pane;
        use tui_lipan::TestBackend;

        crate::test_support::on_deeper_stack(|| {
            crate::test_support::isolate_user_dirs();
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 40,
            });
            let state = backend.state_mut();
            state.config.animations.enabled = false;
            state.config.pane.padding = (1, 2, 1, 3);
            let workspace = &mut state.current_mut().workspaces[0];
            workspace.layout_kind = LayoutKind::Spatial;
            workspace.panes.clear();
            // A one-row gap would put the lower title on a tiled divider.
            for (id, y) in [(1, 0), (2, 13)] {
                let mut pane = Pane::new(id, 100, FloatRect::default());
                pane.opening = false;
                pane.terminal_active = true;
                if id == 2 {
                    pane.terminal.apply_server_resize(48, 12);
                    pane.terminal
                        .process_server_output(&b"history\r\n".repeat(16));
                    pane.terminal.process_server_output(b"\x1b[H");
                    pane.terminal.process_server_output(&[b'x'; 48]);
                    assert!(pane.terminal.total_scrollback_rows() > 0);
                }
                pane.place = Some(Place {
                    x: 0,
                    y,
                    cols: 48,
                    rows: 12,
                });
                workspace.panes.push(pane);
            }
            workspace.focused_pane = Some(1);
            state.current_mut().focused_pane = Some(1);
            for &border_mode in PaneBorderMode::all() {
                for &titlebar in PaneTitlebarMode::all() {
                    for show_titles in [true, false] {
                        let config = &mut backend.state_mut().config.pane;
                        config.border_mode = border_mode;
                        config.titlebar = titlebar;
                        config.show_titles = show_titles;
                        let geometry = SharedPaneGeometry::from_config(*config);
                        backend.render();
                        // Measure the widget itself before pane_resize substitutes the
                        // shared grid. Scrollback must leave its last column visible.
                        for pane in &backend.state().current().workspaces[0].panes {
                            let rect = backend.rect_of_key(&pane.keys.terminal).unwrap();
                            let place = pane.place.unwrap();
                            assert_eq!(
                                geometry.spatial_grid(place),
                                (rect.w, rect.h),
                                "{border_mode:?} {titlebar:?} titles={show_titles} at {place:?}"
                            );
                            assert_eq!(
                                geometry.tile_size((rect.w, rect.h)),
                                (place.cols, place.rows)
                            );
                            if pane.id == 2 {
                                let frame = backend.capture_frame();
                                let last = frame.cell(rect.x as u16 + rect.w - 1, rect.y as u16);
                                assert_eq!(last.symbol, "x", "{border_mode:?} {titlebar:?}");
                            }
                        }
                    }
                }
            }
        });
    }

    fn placement(id: PaneId, x: f32, y: f32, w: f32, h: f32) -> PanePlacement {
        PanePlacement {
            id,
            rect: FloatRect { x, y, w, h },
        }
    }

    #[test]
    fn nested_split_dividers_overlap_at_their_junction() {
        let dividers = internal_dividers(&[
            placement(1, 0.0, 0.0, 9.0, 21.0),
            placement(2, 10.0, 0.0, 10.0, 9.0),
            placement(3, 10.0, 10.0, 10.0, 11.0),
        ]);
        let horizontal = dividers
            .iter()
            .find(|divider| divider.orientation == Orientation::Horizontal)
            .expect("nested split should have a horizontal divider");
        assert_eq!(horizontal.rect.y, 9.0);
        assert_eq!(horizontal.rect.x, 9.0);
        assert!(dividers.iter().any(|divider| {
            divider.orientation == Orientation::Vertical
                && divider.rect.x == 9.0
                && divider.rect.y <= horizontal.rect.y
                && divider.rect.y + divider.rect.h > horizontal.rect.y
        }));
    }

    #[test]
    fn horizontal_dividers_remember_the_panes_above_and_below() {
        let dividers = internal_dividers(&[
            placement(1, 0.0, 0.0, 20.0, 9.0),
            placement(2, 0.0, 10.0, 9.0, 10.0),
            placement(3, 10.0, 10.0, 10.0, 10.0),
        ]);
        let horizontal: Vec<_> = dividers
            .iter()
            .filter(|divider| divider.orientation == Orientation::Horizontal)
            .collect();
        assert_eq!(
            horizontal.len(),
            2,
            "each lower pane keeps its own titled segment"
        );
        assert!(
            horizontal
                .iter()
                .any(|d| d.above == Some(1) && d.below == Some(2))
        );
        assert!(
            horizontal
                .iter()
                .any(|d| d.above == Some(1) && d.below == Some(3))
        );
    }

    #[test]
    fn vertical_dividers_remember_left_and_right_panes() {
        let dividers = internal_dividers(&[
            placement(1, 0.0, 0.0, 9.0, 20.0),
            placement(2, 10.0, 0.0, 10.0, 9.0),
            placement(3, 10.0, 10.0, 10.0, 10.0),
        ]);
        let vertical: Vec<_> = dividers
            .iter()
            .filter(|divider| divider.orientation == Orientation::Vertical)
            .collect();
        assert!(
            vertical
                .iter()
                .any(|d| d.left == Some(1) && d.right == Some(2)),
            "top-right contact keeps its own vertical segment: {vertical:?}"
        );
        assert!(
            vertical
                .iter()
                .any(|d| d.left == Some(1) && d.right == Some(3)),
            "bottom-right contact keeps its own vertical segment: {vertical:?}"
        );
        assert_eq!(
            vertical.len(),
            2,
            "different neighbor pairs must not merge into one column"
        );
    }

    #[test]
    fn divider_touches_only_its_adjacent_panes() {
        let dividers = internal_dividers(&[
            placement(1, 0.0, 0.0, 9.0, 9.0),
            placement(2, 10.0, 0.0, 10.0, 9.0),
            placement(3, 0.0, 10.0, 9.0, 10.0),
            placement(4, 10.0, 10.0, 10.0, 10.0),
        ]);
        let focus_2 = dividers
            .iter()
            .filter(|divider| divider.touches_pane(2))
            .collect::<Vec<_>>();
        assert!(
            focus_2
                .iter()
                .any(|d| d.orientation == Orientation::Vertical
                    && d.left == Some(1)
                    && d.right == Some(2))
        );
        assert!(
            focus_2
                .iter()
                .any(|d| d.orientation == Orientation::Horizontal
                    && d.above == Some(2)
                    && d.below == Some(4))
        );
        assert!(focus_2.iter().all(|d| !d.touches_pane(3)));
    }

    #[test]
    fn monocle_placements_have_no_internal_dividers() {
        assert!(
            internal_dividers(&[
                placement(1, 0.0, 0.0, 20.0, 10.0),
                placement(2, 0.0, 0.0, 20.0, 10.0),
            ])
            .is_empty()
        );
    }

    #[test]
    fn excluded_pane_does_not_remove_unrelated_dividers() {
        // Closing/dragged panes stay out of the eligible set; their absence must not wipe seams
        // among the remaining tiles.
        let placements = [
            placement(1, 0.0, 0.0, 9.0, 9.0),
            placement(2, 0.0, 10.0, 9.0, 10.0),
            placement(3, 10.0, 0.0, 10.0, 9.0),
            placement(4, 10.0, 10.0, 10.0, 10.0),
        ];
        let dividers = internal_dividers_for(&placements, &[1, 2, 3]);

        assert!(
            dividers
                .iter()
                .any(|divider| divider.orientation == Orientation::Horizontal),
            "the stable left column keeps its row divider"
        );
        assert!(
            dividers
                .iter()
                .any(|divider| divider.orientation == Orientation::Vertical),
            "the stable top row keeps its column divider"
        );
        assert!(dividers.iter().all(|divider| {
            divider.rect.y + divider.rect.h <= 10.0 || divider.rect.x + divider.rect.w <= 10.0
        }));
    }

    #[test]
    fn scale_clip_grows_from_the_center_without_changing_the_allocated_rect() {
        let settled = FloatRect {
            x: 10.0,
            y: 4.0,
            w: 20.0,
            h: 10.0,
        };
        let start = scale_clip_rect(settled, 0.6, 0.0);
        let middle = scale_clip_rect(settled, 0.6, 0.5);
        let end = scale_clip_rect(settled, 0.6, 1.0);

        assert_eq!(start, close_rect_scaled(settled, 0.6));
        assert_eq!(end, settled);
        assert!(middle.x < start.x && middle.x > end.x);
        assert!(middle.y < start.y && middle.y > end.y);
        assert!(middle.w > start.w && middle.w < end.w);
        assert!(middle.h > start.h && middle.h < end.h);
        assert_eq!(start.x + start.w / 2.0, settled.x + settled.w / 2.0);
        assert_eq!(start.y + start.h / 2.0, settled.y + settled.h / 2.0);
    }
}

#[cfg(test)]
mod pinned_layer_tests {
    use tui_lipan::FloatRect;
    use tui_lipan::TestBackend;
    use tui_lipan::core::event::{MouseButton, MouseEvent, MouseKind};
    use tui_lipan::prelude::*;

    use crate::input::Action;
    use crate::layout::tiling::append_tiled_window;
    use crate::state::Pane;
    use crate::{AppRoot, Msg};

    fn pinned_badge_position(backend: &mut TestBackend<AppRoot>) -> Option<(usize, usize)> {
        backend.render();
        backend
            .capture_frame()
            .to_fixed_grid_lines()
            .iter()
            .enumerate()
            .find_map(|(row, line)| line.find("pinned").map(|column| (row, column)))
    }

    #[test]
    fn a_pinned_pane_holds_still_while_the_workspace_slides() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                let mut pinned = Pane::new(
                    2,
                    100,
                    FloatRect {
                        x: 20.0,
                        y: 6.0,
                        w: 40.0,
                        h: 12.0,
                    },
                );
                pinned.opening = false;
                pinned.floating = true;
                pinned.floating_rect_initialized = true;
                pinned.pinned = true;
                state.current_mut().workspaces[0].panes.push(pinned);
                let mut other = Pane::new(3, 100, FloatRect::default());
                other.opening = false;
                let workspace = &mut state.current_mut().workspaces[1];
                workspace.panes.push(other);
                append_tiled_window(workspace, 3);
            }
            let settled = pinned_badge_position(&mut backend).expect("pinned pane drawn");

            backend
                .dispatch(Msg::RunAction(Action::SwitchWorkspace(1)))
                .expect("switch workspace");
            assert!(
                backend.state().current().workspaces[1]
                    .panes
                    .iter()
                    .any(|p| p.id == 2)
            );
            assert_eq!(pinned_badge_position(&mut backend), Some(settled));
        });
    }

    #[test]
    fn clicks_beside_a_pinned_pane_reach_the_tiles_beneath() {
        crate::test_support::on_large_stack(|| {
            let mut backend = TestBackend::new(AppRoot::default());
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 30,
            });
            {
                let state = backend.state_mut();
                state.window_focused = true;
                let workspace = &mut state.current_mut().workspaces[0];
                workspace.panes[0].opening = false;
                let mut tiled = Pane::new(3, 100, FloatRect::default());
                tiled.opening = false;
                workspace.panes.push(tiled);
                append_tiled_window(workspace, 3);
                let mut pinned = Pane::new(
                    2,
                    100,
                    FloatRect {
                        x: 30.0,
                        y: 6.0,
                        w: 30.0,
                        h: 10.0,
                    },
                );
                pinned.opening = false;
                pinned.floating = true;
                pinned.floating_rect_initialized = true;
                pinned.pinned = true;
                workspace.panes.push(pinned);
                workspace.focused_pane = Some(2);
                state.current_mut().focused_pane = Some(2);
            }
            backend.render();
            for kind in [
                MouseKind::Down(MouseButton::Left),
                MouseKind::Up(MouseButton::Left),
            ] {
                backend
                    .send_mouse(MouseEvent {
                        x: 90,
                        y: 25,
                        kind,
                        mods: KeyMods::NONE,
                    })
                    .expect("click a tile");
            }
            backend.render();
            assert_eq!(backend.state().focused_pane(), Some(3));
        });
    }
}

#[cfg(test)]
mod scale_border_tests {
    use tui_lipan::FloatRect;
    use tui_lipan::TestBackend;
    use tui_lipan::prelude::*;

    use super::super::animation::Fade;
    use super::super::pane::PaneFrameChrome;
    use super::{ScaleOverlay, clipped_pane_element};

    struct GradientBorder;

    impl Component for GradientBorder {
        type State = ();
        type Properties = ();
        type Message = ();

        fn create_state(&self, _: &()) {}

        fn update(&mut self, _: (), _: &mut Context<Self>) -> Update {
            Update::none()
        }

        fn view(&self, _: &Context<Self>) -> Element {
            let gradient = ColorGradient::new(Color::Rgb(255, 0, 0), Color::Rgb(0, 0, 255));
            let chrome = PaneFrameChrome {
                show_border: true,
                border_style: BorderStyle::Plain,
                frame_fg_style: Style::new().fg(Color::Rgb(1, 2, 3)),
                frame_bg: Paint::Solid(Color::Black),
                frame_style: Style::new().fg(Color::Rgb(1, 2, 3)).bg(Color::Black),
                border_gradient: Some(gradient),
            };
            // Halfway from half size to the settled 20×8 rectangle: the overlay border, not the
            // hidden pane frame, is what this frame paints. The canvas slot is that clip, which
            // is where the workspace places the element while it scales.
            let element = clipped_pane_element(
                Text::new("pane").into(),
                FloatRect {
                    x: 0.0,
                    y: 0.0,
                    w: 20.0,
                    h: 8.0,
                },
                0.5,
                0.5,
                (0.0, 0.0),
                "scale".into(),
                ScaleOverlay {
                    chrome,
                    fade: Fade::settled(),
                },
                false,
            );
            Canvas::new()
                .child_at(
                    Rect {
                        x: 2,
                        y: 1,
                        w: 15,
                        h: 6,
                    },
                    element,
                )
                .into()
        }
    }

    #[test]
    fn a_scaling_pane_keeps_its_border_gradient() {
        crate::test_support::on_deeper_stack(|| {
            let mut backend = TestBackend::new(GradientBorder);
            backend.set_viewport(Rect {
                x: 0,
                y: 0,
                w: 40,
                h: 16,
            });
            backend.render();

            let frame = backend.capture_frame();
            let lines = frame.to_fixed_grid_lines();
            let (row, line) = lines
                .iter()
                .enumerate()
                .find(|(_, line)| line.contains('┌'))
                .expect("scaled border");
            let left = line.chars().position(|ch| ch == '┌').expect("top-left");
            let right = line.chars().position(|ch| ch == '┐').expect("top-right");
            assert_eq!(
                right - left,
                14,
                "the border is the mid-scale clip, not the settled pane"
            );
            let left_fg = frame.cell(left as u16, row as u16).fg;
            let right_fg = frame.cell(right as u16, row as u16).fg;
            let middle_fg = frame.cell(((left + right) / 2) as u16, row as u16).fg;
            assert_eq!(left_fg, Color::Rgb(255, 0, 0));
            assert_eq!(right_fg, Color::Rgb(0, 0, 255));
            assert_ne!(middle_fg, left_fg);
            assert_ne!(middle_fg, Color::Rgb(1, 2, 3));
        });
    }
}
