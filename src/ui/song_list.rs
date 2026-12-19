use blit::{
    Animation, Constraints, ContactSource, Easing, Id, InteractCx, Phase, Size, Tween, Ui,
    input::MouseButton,
};
use blit_gui::{
    color::Color,
    rectangle::Rectangle,
    style::{Border, BorderRadius, Fill},
    text::{FontId, HorizontalAlign, Text, TextOptions, TextOverflow, TextStyle, VerticalAlign},
};
use blit_widget::{
    interact,
    layout::{
        Align, Justify, Sizing, absolute,
        absolute::{Anchor, Sizing as PlaceSizing},
        flex,
    },
    scroll::{ScrollList, ScrollListState},
};

use crate::{
    domain::models::{Song, SongId},
    domain::state::{Section, State},
    material_symbols::MaterialSymbols,
    ui::{ColorExt, cover::CoverCache, hover_wash, mix_color},
    utils::DurationDisplay,
};

pub const ROW_HEIGHT: f32 = 64.0;
/// space kept below the selected row when revealing it from below, so
/// it rests above the list's bottom fade strip
const REVEAL_GAP: f32 = 16.0;

/// pending scroll adjustment for the list
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScrollRequest {
    None,
    EnsureVisible,
}

/// where the list should scroll to keep `selected` visible above the
/// bottom fade strip. The incoming scroll offset is clamped to the new
/// content's maximum because `ScrollList` clamps automatically when the
/// row count shrinks (e.g. removing the last queued song): using the old
/// out-of-range offset would scroll an extra row and hide the new last
/// selected row.
fn ensure_visible_target(
    scroll_px: f32,
    viewport_height: f32,
    count: usize,
    selected: usize,
    trailing_space: bool,
) -> (f32, f32) {
    let content_px = count as f32 * ROW_HEIGHT
        + if trailing_space && count > 0 {
            REVEAL_GAP
        } else {
            0.0
        };
    let max_scroll = (content_px - viewport_height).max(0.0);
    let scroll_px = scroll_px.clamp(0.0, max_scroll);
    let top = selected as f32 * ROW_HEIGHT;
    let bottom = top + ROW_HEIGHT;
    let want = if top < scroll_px {
        top
    } else if bottom + REVEAL_GAP > scroll_px + viewport_height {
        bottom + REVEAL_GAP - viewport_height
    } else {
        scroll_px
    };
    (scroll_px, want.clamp(0.0, max_scroll))
}

/// a right-click context menu opened over a row: list index + song
/// at open time, and the cursor position to anchor the panel to
#[derive(Clone, Copy)]
pub struct SongMenu {
    pub index: usize,
    pub id: SongId,
    pub x: f32,
    pub y: f32,
}

/// actions a row's context menu can offer (section-dependent set is
/// built in `build_context_menu`)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuAction {
    PlayOnly,
    AddToQueue,
    PlayNext,
    ShuffleFromHere,
    ShuffleWithLibrary,
    KeepOnly,
    RemoveFromQueue,
    ClearQueue,
}

/// what one list build produced for the App to act on
#[derive(Default)]
pub struct ListOutcome {
    /// left-clicked row index (selection / double-click play)
    pub clicked: Option<usize>,
    /// right-clicked row to open the context menu over
    pub opened: Option<SongMenu>,
}

/// result of building the context menu for one frame
pub enum MenuOutcome {
    /// stay open, nothing chosen
    Keep,
    /// dismiss without acting (backdrop click)
    Close,
    /// an item was clicked
    Action(MenuAction),
}

/// claims a secondary (right) mouse press starting on this widget;
/// blit's `press` only handles the primary button, so the row's
/// left-click behavior is unaffected
#[derive(Clone, Copy)]
struct RightClick;

impl blit::Interact<crate::Context> for RightClick {
    type State = ();
    type Response = Option<blit::Point<f32>>;

    fn update(&self, _: &mut (), cx: &mut InteractCx<'_, f32>) -> Self::Response {
        let mut found = None;
        for mut contact in cx.contacts() {
            if contact.free
                && contact.phase == Phase::Started
                && matches!(contact.source, ContactSource::Mouse(MouseButton::Secondary))
                && contact.claim()
            {
                found = Some(contact.position);
            }
        }
        found
    }
}

/// swallow wheel/trackpad scroll over the widget so the list cannot
/// scroll under the open context menu. Pointer contacts are left
/// alone: capturing them here would steal presses from the menu
/// items built after this widget (verified live: item clicks never
/// completed while contacts were captured); the backdrop's own
/// `press` already claims outside clicks ahead of the rows below.
#[derive(Clone, Copy)]
struct BlockScroll;

impl blit::Interact<crate::Context> for BlockScroll {
    type State = ();
    type Response = bool;

    fn update(&self, _: &mut (), cx: &mut InteractCx<'_, f32>) -> bool {
        cx.capture_scroll();
        cx.hovered()
    }
}

/// width of the widest song number, measured at 14px/500 (the
/// widest row-number style) from the whole library, so the # column
/// has the same width in Library, Queue, and Search; the # header
/// is centered in it, over the centered row numbers
pub fn widest_number_width(ctx: &mut crate::Context, library_len: usize) -> f32 {
    let widest = library_len.to_string();
    let run = <crate::Context as blit_gui::Context>::text(ctx)
        .text_run(&widest, TextStyle::new().size(14.0).weight(500));
    <crate::Context as blit_gui::Context>::text(ctx)
        .measure(run, None, TextOptions::new().max_lines(1))
        .natural
        .width
}
const COVER_SIZE: f32 = 40.0;
const DURATION_WIDTH: f32 = 52.0;
const GAP: f32 = 16.0;

/// whether this row is the playing/paused song
fn row_is_playing(state: &State, index: usize, id: SongId) -> bool {
    match state.section {
        // the queue view is keyed by position (duplicates safe)
        Section::Queue => state.queue.current == Some(index),
        _ => state.player_state.id() == Some(id),
    }
}

fn cell_text<'a>(text: &'a str, style: TextStyle<'a>, align: HorizontalAlign) -> Text<'a> {
    Text::new(text).style(style).options(
        TextOptions::new()
            .max_lines(1)
            .overflow(TextOverflow::Ellipsis)
            .horizontal_align(align)
            .vertical_align(VerticalAlign::Center),
    )
}

pub fn build_header(
    ui: Ui<'_, crate::Context>,
    index_w: f32,
    has_songs: bool,
    count: usize,
    count_label: &str,
) {
    let theme = ui.context().theme;

    // left/right 32px inset = panel pad (16) + row content pad (16),
    // so the header columns line up with the row cells below them
    let mut header = ui
        .layout(flex::row().align(Align::Center).gap(GAP))
        .pad(blit::Sides {
            top: 0.0,
            right: 32.0,
            bottom: 8.0,
            left: 32.0,
        });

    if !has_songs {
        header.child().item(flex::item().grow()).insert(());
        return;
    }

    let label = TextStyle::new()
        .size(12.0)
        .weight(500)
        .color(theme.fg.with_alpha(0.38));

    header
        .child()
        .item(flex::item().width(index_w))
        .insert(cell_text("#", label, HorizontalAlign::Center));

    // the count sits in the grow cell right after #, so its text
    // starts exactly at the row-cover column's left edge below
    let count_text = header.scratch().fmt(format_args!("{count} {count_label}"));
    header.child().item(flex::item().grow()).insert(cell_text(
        &count_text,
        label,
        HorizontalAlign::Left,
    ));

    header
        .child()
        .item(flex::item().width(DURATION_WIDTH))
        .insert(cell_text("Duration", label, HorizontalAlign::Right));
}

/// builds the virtualized song list for the current section and
/// reports left-clicks and right-click (menu) openings
#[allow(clippy::too_many_arguments)]
pub fn build_song_list(
    mut ui: Ui<'_, crate::Context>,
    state: &State,
    scroll: &mut ScrollListState<f32>,
    viewport_rows: &mut usize,
    last_viewport_height: &mut f32,
    cover: &mut CoverCache,
    scroll_request: &mut ScrollRequest,
    index_width: f32,
    show_selection_border: bool,
    search_focused: bool,
    trailing_space: bool,
) -> ListOutcome {
    let count = state.list_len();
    let selected_entry = state.clamped_entry();
    let selected = match state.section {
        Section::Search if search_focused => None,
        _ if count == 0 => None,
        _ => Some(selected_entry),
    };

    let screen_height = ui.screen().size().height;
    let viewport_height = ui
        .area()
        .map(|area| area.size().height)
        .unwrap_or((screen_height - 260.0).max(ROW_HEIGHT));
    *viewport_rows = ((viewport_height / ROW_HEIGHT) as usize).max(1);
    let area_changed =
        *last_viewport_height > 0.0 && (viewport_height - *last_viewport_height).abs() > 0.5;
    *last_viewport_height = viewport_height;
    // layout changes (the player/lyrics sliding in or out, a resize)
    // move rows under the bottom overlay: follow the selected row on
    // every frame of the transition so the list scrolls smoothly with
    // the slide instead of jumping once it settles
    if area_changed {
        *scroll_request = ScrollRequest::EnsureVisible;
    }

    match *scroll_request {
        ScrollRequest::EnsureVisible => {
            if let Some(selected) = selected {
                let (first, within) = scroll.position();
                let (scroll_px, new_px) = ensure_visible_target(
                    first as f32 * ROW_HEIGHT + within,
                    viewport_height,
                    count,
                    selected,
                    trailing_space,
                );
                if (new_px - scroll_px).abs() > 0.01 {
                    let row = (new_px / ROW_HEIGHT).floor();
                    let within = new_px - row * ROW_HEIGHT;
                    if area_changed {
                        // during a layout transition (player/lyrics sliding,
                        // resize) move the exact pixels needed on every frame:
                        // scroll_to would reset the list's animator each frame
                        // and only play once the transition ends
                        scroll.jump_to(row as usize, within);
                    } else {
                        scroll.stop();
                        scroll.scroll_by(new_px - scroll_px);
                    }
                }
            }
            if area_changed {
                ui.request_frame();
            } else {
                *scroll_request = ScrollRequest::None;
            }
        }
        ScrollRequest::None => {}
    }

    // while the list is still moving (animated seek or inertia), rows
    // passing through the viewport defer their cover decodes.
    // Computed before begin() advances the animation, so also request
    // a retry frame: on the settle frame this is still true here, and
    // the scheduled frame re-requests covers then.
    let defer_covers = scroll.is_moving();
    if defer_covers {
        ui.request_frame();
    }

    let mut clicked = None;
    let mut opened = None;
    let mut first_index: Option<usize> = None;
    let mut last_index: usize = 0;
    // while the player is shown the list gets a 16px trailing
    // spacer inside its scroll content, so at max scroll the last
    // row rests above the fade strip instead of at its very edge
    let scroll_count = count + usize::from(trailing_space && count > 0);
    let mut list = ScrollList::new(scroll)
        .count(scroll_count)
        .animation(Animation::Tween(Tween::new(0.2, Easing::EASE_OUT_EXPO)))
        .scroll_speed(1.5)
        .inertia_friction(2.0)
        .begin(ui);

    while let Some((index, row_ui)) = list.next() {
        if index == count && scroll_count > count {
            // trailing spacer row (empty, 16 units tall)
            let mut spacer = row_ui;
            spacer.constrain(Constraints {
                min: Size::new(0.0, 16.0),
                max: Size::new(f32::INFINITY, 16.0),
            });
            spacer.insert(());
            continue;
        }
        let Some((id, song)) = state.song_at(index) else {
            continue;
        };

        if first_index.is_none() {
            first_index = Some(index);
        }
        last_index = index;

        let is_selected = selected == Some(index);
        let (row_clicked, right_target) = build_row(
            row_ui,
            state,
            song,
            id,
            index,
            cover,
            show_selection_border && is_selected,
            defer_covers,
            index_width,
        );
        if row_clicked {
            clicked = Some(index);
        }
        if let Some((x, y)) = right_target {
            opened = Some(SongMenu { index, id, x, y });
        }
    }

    // prune queued decodes to a window around the rendered rows (plus
    // the playing song); see CoverCache::retain
    const RETAIN_ROWS: usize = 48;
    let playing_album = state
        .player_state
        .id()
        .and_then(|id| state.library.song(id))
        .map(|s| s.album);
    let retain_key = (
        state.section,
        state.search.generation,
        first_index.unwrap_or(0),
        last_index,
        playing_album,
        count,
    );
    if !cover.retain_is_current(retain_key) {
        let mut retained: std::collections::HashSet<crate::domain::models::AlbumId> =
            std::collections::HashSet::new();
        if let Some(first) = first_index {
            let start = first.saturating_sub(RETAIN_ROWS);
            let end = (last_index + RETAIN_ROWS).min(count.saturating_sub(1));
            for idx in start..=end {
                if let Some((_, song)) = state.song_at(idx) {
                    retained.insert(song.album);
                }
            }
        }
        if let Some(album) = playing_album {
            retained.insert(album);
        }
        cover.retain(retain_key, &retained);
    }

    ListOutcome { clicked, opened }
}

/// one press handler for the whole menu, on the backdrop: records
/// the primary press/release positions so clicks can be hit-tested
/// against the panel geometrically. Per-item `press` widgets cannot
/// be used: the full-screen backdrop's press claims the contact
/// first (verified live), so items would never complete a click.
#[derive(Clone, Copy)]
struct MenuPress;

#[derive(Clone, Copy)]
struct MenuPressResponse {
    down: Option<blit::Point<f32>>,
    up: Option<blit::Point<f32>>,
}

impl blit::Interact<crate::Context> for MenuPress {
    type State = Option<blit::Point<f32>>;
    type Response = MenuPressResponse;

    fn update(
        &self,
        down_at: &mut Option<blit::Point<f32>>,
        cx: &mut InteractCx<'_, f32>,
    ) -> MenuPressResponse {
        let mut response = MenuPressResponse {
            down: None,
            up: None,
        };
        for mut contact in cx.contacts() {
            let primary = matches!(
                contact.source,
                ContactSource::Mouse(MouseButton::Primary) | ContactSource::Touch(_)
            );
            if !primary || !contact.free {
                continue;
            }
            match contact.phase {
                Phase::Started => {
                    if contact.claim() {
                        *down_at = Some(contact.position);
                        response.down = Some(contact.position);
                    }
                }
                Phase::Ended => {
                    if contact.claim() && contact.over {
                        response.up = down_at.map(|_| contact.position);
                    }
                    *down_at = None;
                }
                Phase::Cancelled => *down_at = None,
                _ => {}
            }
        }
        response
    }
}

/// panel geometry for a menu anchored at `menu.x/y`: fixed width,
/// height from the item count, flipped/clamped like the absolute
/// placement below (right/bottom overflow mirrors to the cursor)
fn panel_rect(
    screen: Size<f32>,
    menu: &SongMenu,
    item_count: usize,
    player_top: Option<f32>,
) -> (f32, f32, f32, f32) {
    let width = MENU_WIDTH;
    let height = MENU_PAD * 2.0
        + item_count as f32 * MENU_ITEM_HEIGHT
        + (item_count.saturating_sub(1) as f32) * MENU_ITEM_GAP;
    let x = if menu.x + width > screen.width {
        menu.x - width
    } else {
        menu.x
    }
    .clamp(0.0, (screen.width - width).max(0.0));
    // flip above the cursor when the menu would cross the
    // player's top edge (or the window bottom when it is hidden)
    let y_limit = player_top.unwrap_or(screen.height);
    let y = if menu.y + height > y_limit {
        menu.y - height
    } else {
        menu.y
    }
    .clamp(0.0, (screen.height - height).max(0.0));
    (x, y, width, height)
}

/// the item under `pos` within `rect`, if any
fn item_at(pos: blit::Point<f32>, rect: (f32, f32, f32, f32), item_count: usize) -> Option<usize> {
    let (x, y, w, h) = rect;
    if pos.x < x || pos.x >= x + w || pos.y < y || pos.y >= y + h {
        return None;
    }
    let rel = pos.y - y - MENU_PAD;
    if rel < 0.0 {
        return None;
    }
    let index = (rel / (MENU_ITEM_HEIGHT + MENU_ITEM_GAP)) as usize;
    let within = rel - index as f32 * (MENU_ITEM_HEIGHT + MENU_ITEM_GAP);
    (index < item_count && within < MENU_ITEM_HEIGHT).then_some(index)
}

/// context-menu entries, referenced by the per-section item lists
/// below so labels, icons, and actions are written once
type MenuItem = (MaterialSymbols, &'static str, MenuAction);

const PLAY_ONLY: MenuItem = (
    MaterialSymbols::PlayArrow,
    "Play this only",
    MenuAction::PlayOnly,
);
const PLAY_NEXT: MenuItem = (
    MaterialSymbols::QueuePlayNext,
    "Play next",
    MenuAction::PlayNext,
);
const ADD_TO_QUEUE: MenuItem = (
    MaterialSymbols::PlaylistAdd,
    "Add to queue",
    MenuAction::AddToQueue,
);
const SHUFFLE: MenuItem = (
    MaterialSymbols::Shuffle,
    "Shuffle from here",
    MenuAction::ShuffleFromHere,
);
const SHUFFLE_WITH_LIBRARY: MenuItem = (
    MaterialSymbols::QueueMusic,
    "Shuffle with library",
    MenuAction::ShuffleWithLibrary,
);
const KEEP_ONLY: MenuItem = (
    MaterialSymbols::Keep,
    "Keep this only",
    MenuAction::KeepOnly,
);
const REMOVE_FROM_QUEUE: MenuItem = (
    MaterialSymbols::PlaylistRemove,
    "Remove from queue",
    MenuAction::RemoveFromQueue,
);
const CLEAR_QUEUE: MenuItem = (
    MaterialSymbols::ClearAll,
    "Clear queue",
    MenuAction::ClearQueue,
);

const LIBRARY_ITEMS: &[MenuItem] = &[
    PLAY_ONLY,
    PLAY_NEXT,
    ADD_TO_QUEUE,
    SHUFFLE,
    SHUFFLE_WITH_LIBRARY,
];
/// a lone queued song: Play Next / Shuffle / Keep Only / Remove are
/// no-ops or duplicates of Clear Queue, but Shuffle with library
/// replaces the queue with the shuffled library
const SINGLE_QUEUE_ITEMS: &[MenuItem] =
    &[PLAY_ONLY, ADD_TO_QUEUE, SHUFFLE_WITH_LIBRARY, CLEAR_QUEUE];
const QUEUE_ITEMS: &[MenuItem] = &[
    PLAY_ONLY,
    PLAY_NEXT,
    ADD_TO_QUEUE,
    SHUFFLE,
    SHUFFLE_WITH_LIBRARY,
    KEEP_ONLY,
    REMOVE_FROM_QUEUE,
    CLEAR_QUEUE,
];
const MENU_WIDTH: f32 = 208.0;
const MENU_PAD: f32 = 6.0;
const MENU_ITEM_HEIGHT: f32 = 36.0;
const MENU_ITEM_GAP: f32 = 2.0;

/// the context menu for a song row right-clicked in `section`:
/// a panel anchored at the cursor (flipped/clamped at screen
/// edges) listing the actions available for that song in this
/// section, over a full-screen backdrop that dismisses on clicks
/// outside the panel. Clicks are hit-tested geometrically against
/// the panel (see `MenuPress`).
pub fn build_context_menu(
    ui: Ui<'_, crate::Context>,
    section: Section,
    queue_len: usize,
    player_top: Option<f32>,
    menu: &SongMenu,
) -> MenuOutcome {
    let theme = ui.context().theme;
    let screen = ui.screen().size();
    let mouse = ui.mouse_position();
    let mut root = ui.layout(flex::column().align(Align::Start));

    let items: &[MenuItem] = match section {
        Section::Library | Section::Search => LIBRARY_ITEMS,
        Section::Queue if queue_len <= 1 => SINGLE_QUEUE_ITEMS,
        Section::Queue => QUEUE_ITEMS,
    };
    let rect = panel_rect(screen, menu, items.len(), player_top);
    let hovered = mouse.and_then(|pos| item_at(pos, rect, items.len()));

    // panel first, in a scope so its borrow of `root` ends before
    // the backdrop is built
    {
        let mut panel_node = root.child().place(
            Id::ROOT,
            absolute::place()
                .target_anchor(Anchor::TopLeft)
                .child_anchor(Anchor::TopLeft)
                .x(rect.0)
                .y(rect.1)
                .width(PlaceSizing::fit())
                .height(PlaceSizing::fit())
                .flip(false)
                .clamp(true),
        );
        panel_node.parent(Id::ROOT).z_index(2);
        let mut panel = panel_node;
        panel.constrain(Constraints {
            min: Size::new(MENU_WIDTH, 0.0),
            max: Size::new(MENU_WIDTH, f32::INFINITY),
        });
        let mut col = panel
            .layout(flex::column().align(Align::Stretch).gap(MENU_ITEM_GAP))
            .pad(blit::Sides::all(MENU_PAD));
        // panel background, painted under the items (row pattern)
        col.insert(
            Rectangle::new()
                .background(Fill::Solid(mix_color(
                    Color::rgb(0x0f, 0x0f, 0x0f),
                    theme.row_bg,
                    0.16,
                )))
                .border(Border::new(1.0, theme.fg.with_alpha(0.16)))
                .radius(BorderRadius::all(MENU_PAD + 2.0)),
        );
        for (i, &(icon, label, _)) in items.iter().enumerate() {
            menu_item(col.child().ui(), icon, label, hovered == Some(i));
        }
    }

    // backdrop below the panel (z_index): claims primary presses so
    // the rows underneath stay inert, and reports their positions
    let press = {
        let mut backdrop = root.child().place(
            Id::ROOT,
            absolute::place()
                .width(PlaceSizing::full())
                .height(PlaceSizing::full()),
        );
        backdrop.parent(Id::ROOT).z_index(1);
        let press = backdrop.interact(MenuPress);
        backdrop.interact(BlockScroll);
        press
    };

    match press.up {
        None => MenuOutcome::Keep,
        Some(up) => match item_at(up, rect, items.len()) {
            // pressed and released on the same item: activate it;
            // released outside the panel: dismiss
            Some(index)
                if press.down == Some(up)
                    || item_at(press.down.unwrap_or(up), rect, items.len()) == Some(index) =>
            {
                MenuOutcome::Action(items[index].2)
            }
            Some(_) => MenuOutcome::Keep,
            None => MenuOutcome::Close,
        },
    }
}

fn menu_item(ui: Ui<'_, crate::Context>, icon: MaterialSymbols, label: &str, hovered: bool) {
    let theme = ui.context().theme;

    let mut item = ui
        .layout(flex::row().align(Align::Center).gap(8.0))
        .pad(blit::Sides::xy(8.0, 9.0));
    item.child().insert(cell_text(
        icon.get_symbol(),
        TextStyle::new().font(FontId(1)).size(14.0).color(theme.fg),
        HorizontalAlign::Left,
    ));
    item.child().insert(cell_text(
        label,
        TextStyle::new().size(14.0).weight(500).color(theme.fg),
        HorizontalAlign::Left,
    ));
    let item_id = item.id();
    hover_wash(&mut item, item_id, hovered, false, 6.0);
}
/// split the artist credit on ';' and join with ", ", using "&"
/// before the last entry ("A;B;C" -> "A, B & C"); empty parts drop
pub(crate) fn format_artists(artist: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !artist.contains(';') {
        return Cow::Borrowed(artist);
    }
    let parts: Vec<&str> = artist
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    Cow::Owned(match parts.len() {
        0 => String::new(),
        1 => parts[0].to_string(),
        2 => format!("{} & {}", parts[0], parts[1]),
        _ => {
            let (last, rest) = parts.split_last().unwrap();
            format!("{} & {}", rest.join(", "), last)
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn build_row(
    mut ui: Ui<'_, crate::Context>,
    state: &State,
    song: &Song,
    id: SongId,
    index: usize,
    cover: &mut CoverCache,
    show_border: bool,
    defer_covers: bool,
    index_width: f32,
) -> (bool, Option<(f32, f32)>) {
    ui.constrain(Constraints {
        min: Size::new(0.0, ROW_HEIGHT),
        max: Size::new(f32::INFINITY, ROW_HEIGHT),
    });

    let press = ui.interact(interact::press());
    let right_target = ui.interact(RightClick).map(|p| (p.x, p.y));
    let is_playing = row_is_playing(state, index, id);
    // every text cell (number, title, album/artist, duration) shares
    // one color: the playing row uses theme.fg (90% lightness, so it
    // is unchanged even when selected); other rows use
    // theme.fg_variant (80% lightness)
    let theme = ui.context().theme;
    let fg = if is_playing {
        theme.fg
    } else {
        theme.fg_variant
    };
    let mut row = ui.layout(flex::row().align(Align::Center));

    let mut content = row
        .child()
        .item(flex::item().grow())
        .layout(flex::row().align(Align::Center).gap(GAP))
        .pad(blit::Sides::xy(16.0, 10.0));

    // background fill and selected border share one rectangle so the
    // border paints over the playing row's fill
    if is_playing || show_border {
        let mut rect = Rectangle::new().radius(BorderRadius::all(8.0));
        if is_playing {
            rect = rect.background(Fill::Solid(theme.row_bg));
        }
        if show_border {
            rect = rect.border(Border::new(1.0, theme.fg));
        }
        content.insert(rect);
    }

    let index_label = content.scratch().fmt(format_args!("{}", index + 1));

    content
        .child()
        .item(flex::item().width(index_width))
        .insert(cell_text(
            &index_label,
            TextStyle::new()
                .size(14.0)
                .weight(if is_playing { 500 } else { 400 })
                .color(fg),
            HorizontalAlign::Center,
        ));

    build_row_cover(
        content
            .child()
            .item(flex::item().width(COVER_SIZE).height(COVER_SIZE))
            .ui(),
        song,
        cover,
        defer_covers,
    );

    {
        let mut texts = content.child().item(flex::item().grow()).layout(
            flex::column()
                .align(Align::Stretch)
                .justify(Justify::Center)
                .gap(4.0),
        );

        texts.child().insert(cell_text(
            &song.title,
            TextStyle::new()
                .size(16.0)
                .weight(if is_playing { 500 } else { 400 })
                .color(fg),
            HorizontalAlign::Left,
        ));

        {
            // artist and album sit together (fit-sized, left-aligned
            // after the separator) but each is clamped to half the
            // subtitle width and ellipsizes beyond it
            let style = TextStyle::new()
                .size(12.0)
                .weight(if is_playing { 500 } else { 400 })
                .color(fg.with_alpha(0.76));
            let half = texts
                .area()
                .map(|area| (area.size().width - 24.0).max(0.0) / 2.0)
                .unwrap_or(f32::INFINITY);
            let mut subtitle = texts
                .child()
                .layout(flex::row().align(Align::Center).gap(8.0));
            subtitle
                .child()
                .item(flex::item().width(Sizing::Fit {
                    min: 0.0,
                    max: half,
                }))
                .insert(cell_text(
                    &format_artists(&song.artist),
                    style,
                    HorizontalAlign::Left,
                ));
            subtitle
                .child()
                .insert(cell_text("\u{2022}", style, HorizontalAlign::Center));
            subtitle
                .child()
                .item(flex::item().width(Sizing::Fit {
                    min: 0.0,
                    max: half,
                }))
                .insert(cell_text(
                    &state.library.album_of(song).title,
                    style,
                    HorizontalAlign::Left,
                ));
        }
    }

    // duration is its own cell so the row's center alignment puts it
    // midway between the title and subtitle lines
    let duration = content
        .scratch()
        .fmt(format_args!("{}", DurationDisplay(song.duration)));

    content
        .child()
        .item(flex::item().width(DURATION_WIDTH))
        .insert(cell_text(
            &duration,
            TextStyle::new()
                .size(14.0)
                .weight(if is_playing { 500 } else { 400 })
                .color(fg),
            HorizontalAlign::Right,
        ));

    // hover wash over the whole row, text and cover alike
    let content_id = content.id();
    hover_wash(&mut content, content_id, press.hovered, press.active, 8.0);

    (press.clicked, right_target)
}

fn build_row_cover(
    ui: Ui<'_, crate::Context>,
    song: &Song,
    cover: &mut CoverCache,
    defer_covers: bool,
) {
    let initial = song.title.chars().next().unwrap_or('?');
    crate::ui::cover::build_cover_thumbnail(
        ui,
        song.has_cover.then_some(song.album),
        cover,
        false,
        initial,
        18.0,
        defer_covers,
    );
}

#[cfg(test)]
mod tests {
    use super::{REVEAL_GAP, ROW_HEIGHT, ensure_visible_target, format_artists};

    #[test]
    fn artists_split_on_semicolons_join_with_comma_and_ampersand() {
        assert_eq!(&*format_artists("Solo"), "Solo");
        assert_eq!(&*format_artists("A;B"), "A & B");
        assert_eq!(&*format_artists("A;B;C"), "A, B & C");
        assert_eq!(&*format_artists("A;B;C;D"), "A, B, C & D");
        assert_eq!(&*format_artists("A; B ;  C"), "A, B & C");
        assert_eq!(&*format_artists("A;"), "A");
        assert_eq!(&*format_artists(""), "");
        assert_eq!(&*format_artists("A & B"), "A & B");
    }

    #[test]
    fn removing_last_row_of_full_queue_does_not_over_scroll() {
        let viewport = 800.0;
        let old_count = 50;
        let new_count = old_count - 1;
        let old_max = old_count as f32 * ROW_HEIGHT + REVEAL_GAP - viewport;
        let new_max = new_count as f32 * ROW_HEIGHT + REVEAL_GAP - viewport;
        // old scroll offset is past the new maximum: ScrollList clamps
        // it automatically, and ensure-visible must not add another shift
        let (current, target) =
            ensure_visible_target(old_max, viewport, new_count, new_count - 1, true);
        assert_eq!(current, new_max);
        assert_eq!(target, new_max);
    }

    #[test]
    fn ensure_visible_reveals_row_with_reveal_gap() {
        let viewport = 500.0;
        // selected row top 576 / bottom 640 below viewport bottom 600
        let (current, target) = ensure_visible_target(100.0, viewport, 20, 9, true);
        assert_eq!(current, 100.0);
        assert_eq!(target, 640.0 + REVEAL_GAP - viewport);
        // selected row top 128 above viewport top 300
        let (current, target) = ensure_visible_target(300.0, viewport, 20, 2, true);
        assert_eq!(current, 300.0);
        assert_eq!(target, 128.0);
    }
}
