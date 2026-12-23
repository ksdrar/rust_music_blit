use blit::Ui;
use blit_gui::{
    color::Color,
    rectangle::Rectangle,
    style::{Border, BorderRadius, Fill},
    text::{FontId, HorizontalAlign, Text, TextOptions, TextOverflow, TextStyle, VerticalAlign},
};
use blit_widget::layout::{
    Align, Justify, Sizing, absolute, absolute::Anchor, absolute::Sizing as PlaceSizing, flex,
};

use crate::{
    domain::models::SongId,
    domain::state::State,
    material_symbols::MaterialSymbols,
    ui::{ColorExt, cover::CoverCache, hover_wash, song_list::format_artists},
    utils::DurationDisplay,
};

const PLAYER_COVER_SIZE: f32 = 64.0;
pub const BAR_HEIGHT: f32 = 96.0;

#[derive(Clone, Copy, PartialEq)]
pub enum PlayerAction {
    SetVolume(f32),
    SetProgress { fraction: f32, held: bool },
    ToggleMute,
    SeekBackward,
    TogglePause,
    PlayNext,
    ToggleLyrics,
}

pub fn build_player(
    ui: Ui<'_, crate::Context>,
    state: &State,
    cover: &mut CoverCache,
    slide: f32,
    position: std::time::Duration,
    lyrics_open: bool,
    progress_scrub: Option<f32>,
) -> Option<PlayerAction> {
    if slide <= 0.0 {
        return None;
    }

    let theme = ui.context().theme;

    // bottom-anchored inside a clipped container so the bar slides up
    // as its allocated height grows during the entrance animation
    let mut outer = ui.layout(flex::column().align(Align::Stretch).justify(Justify::End));
    outer.clip();

    let mut bar = outer
        .child()
        .item(flex::item().height(BAR_HEIGHT))
        .layout(flex::column().align(Align::Stretch))
        .pad(blit::Sides::all(16.0));

    let foreground = theme.fg;

    bar.insert(
        Rectangle::new()
            .background(Fill::Solid(crate::ui::panel_background(theme)))
            .border(Border::new(1.0, foreground.with_alpha(0.16)))
            .radius(BorderRadius::all(8.0)),
    );

    let current = state.player_state.id();

    let mut content = bar
        .child()
        .item(flex::item().grow())
        .layout(flex::row().align(Align::Center).gap(12.0));

    let mut action = None;
    match current {
        None => {
            let mut placeholder = content
                .child()
                .item(flex::item().grow())
                .layout(flex::column().align(Align::Start).justify(Justify::Center))
                .pad(blit::Sides::x(8.0));

            placeholder.child().insert(
                Text::new("Nothing playing")
                    .style(TextStyle::new().size(15.0).weight(600).color(foreground))
                    .options(TextOptions::new().max_lines(1)),
            );
            placeholder.child().insert(
                Text::new("Select a song and press Enter, or click a row twice")
                    .style(TextStyle::new().size(13.0).color(foreground))
                    .options(
                        TextOptions::new()
                            .max_lines(1)
                            .overflow(TextOverflow::Ellipsis),
                    ),
            );
        }
        Some(id) => {
            build_cover(
                content
                    .child()
                    .item(
                        flex::item()
                            .width(PLAYER_COVER_SIZE)
                            .height(PLAYER_COVER_SIZE),
                    )
                    .ui(),
                state,
                cover,
                id,
            );
            action = build_track(
                content.child().item(flex::item().grow()).ui(),
                state,
                id,
                position,
                lyrics_open,
                progress_scrub,
            );
        }
    }

    action
}

fn build_cover(ui: Ui<'_, crate::Context>, state: &State, cover: &mut CoverCache, id: SongId) {
    let song = state.library.song(id);
    let initial = song.and_then(|s| s.title.chars().next()).unwrap_or('?');
    crate::ui::cover::build_cover_thumbnail(
        ui,
        song.map(|s| s.album),
        cover,
        true,
        initial,
        28.0,
        false,
    );
}
/// round icon button (transport controls, speaker): 40px press target
/// with the glyph centered and a hover wash
fn icon_button(
    ui: Ui<'_, crate::Context>,
    symbol: MaterialSymbols,
    color: Color,
    size: f32,
) -> bool {
    let mut container = ui.layout(flex::row().align(Align::Center).justify(Justify::Center));

    let press = container.interact(blit_widget::interact::press());

    container.child().insert(
        Text::new(symbol.get_symbol())
            .style(TextStyle::new().font(FontId(1)).size(size).color(color))
            .options(
                TextOptions::new()
                    .horizontal_align(HorizontalAlign::Center)
                    .vertical_align(VerticalAlign::Center),
            ),
    );

    let id = container.id();
    hover_wash(&mut container, id, press.hovered, press.active, 20.0);

    press.clicked
}

fn build_track(
    ui: Ui<'_, crate::Context>,
    state: &State,
    id: SongId,
    position: std::time::Duration,
    lyrics_open: bool,
    progress_scrub: Option<f32>,
) -> Option<PlayerAction> {
    let song = state.library.song(id)?;
    let theme = ui.context().theme;
    let foreground = theme.fg;
    let percentage = if song.duration.is_zero() {
        0.0
    } else {
        (position.as_secs_f32() * 100.0 / song.duration.as_secs_f32()).min(100.0)
    };
    let display_fraction = progress_scrub.unwrap_or(percentage / 100.0).clamp(0.0, 1.0);
    let display_position = progress_scrub
        .map(|fraction| song.duration.mul_f32(fraction.clamp(0.0, 1.0)))
        .unwrap_or(position);

    // the transport+progress column is 2/5 of the player container
    // width and centered in the window: the text column is sized so
    // its right edge plus half the controls lands on the box center
    // (player box is inset 16px on both sides, so box center is the
    // window center), and a grow spacer after it absorbs the slack
    // before the volume control; widths derive from last frame's
    // laid-out track area
    let box_w = ui
        .area()
        .map(|area| area.size().width + PLAYER_COVER_SIZE + 12.0 + 32.0)
        .unwrap_or_else(|| (ui.screen().size().width - 32.0).max(0.0));
    let text_w = (0.3 * box_w - 120.0).max(0.0);
    let controls_w = 0.4 * box_w;

    let mut columns = ui.layout(flex::row().align(Align::Center).gap(12.0));

    {
        let mut text_col = columns.child().item(flex::item().width(text_w)).layout(
            flex::column()
                .align(Align::Stretch)
                .justify(Justify::Center)
                .gap(4.0),
        );

        text_col.child().insert(
            Text::new(&song.title)
                .style(TextStyle::new().size(16.0).weight(700).color(foreground))
                .options(
                    TextOptions::new()
                        .max_lines(1)
                        .overflow(TextOverflow::Ellipsis),
                ),
        );

        // same subtitle rules as the song list rows
        {
            let style = TextStyle::new()
                .size(12.0)
                .weight(500)
                .color(foreground.with_alpha(0.76));
            let subtitle_wrap = text_col.child().ui();
            let half = subtitle_wrap
                .area()
                .map(|area| (area.size().width - 24.0).max(0.0) / 2.0)
                .unwrap_or(f32::INFINITY);
            let mut subtitle = subtitle_wrap.layout(flex::row().align(Align::Center).gap(8.0));
            subtitle
                .child()
                .item(flex::item().width(Sizing::Fit {
                    min: 0.0,
                    max: half,
                }))
                .insert(
                    Text::new(&format_artists(&song.artist))
                        .style(style)
                        .options(
                            TextOptions::new()
                                .max_lines(1)
                                .overflow(TextOverflow::Ellipsis),
                        ),
                );
            subtitle.child().insert(
                Text::new("\u{2022}").style(style).options(
                    TextOptions::new()
                        .max_lines(1)
                        .overflow(TextOverflow::Ellipsis),
                ),
            );
            subtitle
                .child()
                .item(flex::item().width(Sizing::Fit {
                    min: 0.0,
                    max: half,
                }))
                .insert(
                    Text::new(&state.library.album_of(song).title)
                        .style(style)
                        .options(
                            TextOptions::new()
                                .max_lines(1)
                                .overflow(TextOverflow::Ellipsis),
                        ),
                );
        }
    }

    let transport;
    let progress_action;
    {
        let mut controls = columns.child().item(flex::item().width(controls_w)).layout(
            flex::column()
                .align(Align::Stretch)
                .justify(Justify::Center),
        );

        {
            let mut buttons = controls.child().layout(
                flex::row()
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .gap(4.0),
            );

            let backward = icon_button(
                buttons
                    .child()
                    .item(flex::item().width(40.0).height(40.0))
                    .ui(),
                MaterialSymbols::SkipPrevious,
                foreground,
                20.0,
            );
            let play_pause_glyph = if state.player_state.is_paused() {
                MaterialSymbols::PlayArrow
            } else {
                MaterialSymbols::Pause
            };
            let toggle = icon_button(
                buttons
                    .child()
                    .item(flex::item().width(40.0).height(40.0))
                    .ui(),
                play_pause_glyph,
                foreground,
                20.0,
            );
            let forward = icon_button(
                buttons
                    .child()
                    .item(flex::item().width(40.0).height(40.0))
                    .ui(),
                MaterialSymbols::SkipNext,
                foreground,
                20.0,
            );
            transport = if backward {
                Some(PlayerAction::SeekBackward)
            } else if toggle {
                Some(PlayerAction::TogglePause)
            } else if forward {
                Some(PlayerAction::PlayNext)
            } else {
                None
            };
        }

        let mut progress_row = controls
            .child()
            .layout(flex::row().align(Align::Center).gap(16.0));

        let elapsed = progress_row
            .scratch()
            .fmt(format_args!("{}", DurationDisplay(display_position)));
        progress_row.child().insert(
            Text::new(&elapsed)
                .style(TextStyle::new().size(12.0).weight(500).color(foreground))
                .options(TextOptions::new().max_lines(1)),
        );

        {
            let fraction = progress_bar(
                progress_row
                    .child()
                    .item(flex::item().grow().height(12.0))
                    .ui(),
                display_fraction,
            );
            progress_action =
                fraction.map(|(fraction, held)| PlayerAction::SetProgress { fraction, held });
        }

        let total = progress_row
            .scratch()
            .fmt(format_args!("{}", DurationDisplay(song.duration)));
        progress_row.child().insert(
            Text::new(&total)
                .style(TextStyle::new().size(12.0).weight(500).color(foreground))
                .options(TextOptions::new().max_lines(1)),
        );
    }

    columns.child().item(flex::item().grow()).insert(());
    let volume_action = build_volume(columns.child().ui(), state, lyrics_open);

    transport.or(progress_action).or(volume_action)
}

fn volume_icon(volume: f32) -> MaterialSymbols {
    let percent = (volume * 100.0).round() as u32;

    if percent == 0 {
        MaterialSymbols::VolumeOff
    } else if percent < 33 {
        MaterialSymbols::VolumeMute
    } else if percent < 66 {
        MaterialSymbols::VolumeDown
    } else {
        MaterialSymbols::VolumeUp
    }
}

fn build_volume(
    ui: Ui<'_, crate::Context>,
    state: &State,
    lyrics_open: bool,
) -> Option<PlayerAction> {
    let foreground = ui.context().theme.fg;
    // domain guarantees 0..=1
    let volume = state.volume;
    let muted = volume <= 0.0;

    let mut row = ui.layout(flex::row().align(Align::Center).gap(8.0));

    // lyrics toggle sits left of the volume control
    let lyrics_clicked = {
        let mut button = row
            .child()
            .item(flex::item().height(40.))
            .ui()
            .layout(flex::row().align(Align::Center).gap(8.0))
            .pad(blit::Sides::x(16.0));
        let press = button.interact(blit_widget::interact::press());
        let lyrics_icon = if lyrics_open {
            MaterialSymbols::Close
        } else {
            MaterialSymbols::Lyrics
        };
        button.child().insert(
            Text::new(lyrics_icon.get_symbol())
                .style(
                    TextStyle::new()
                        .font(FontId(1))
                        .size(18.0)
                        .color(foreground),
                )
                .options(TextOptions::new().max_lines(1)),
        );
        button.child().insert(
            Text::new("Lyrics")
                .style(TextStyle::new().size(14.0).weight(500).color(foreground))
                .options(TextOptions::new().max_lines(1)),
        );
        let id = button.id();
        // full pill: radius is half the button's width (blit clamps it
        // to half the height, giving fully rounded corners)
        let radius = button.area().map_or(20.0, |area| area.size().width * 0.5);
        hover_wash(&mut button, id, press.hovered, press.active, radius);
        press.clicked
    };

    // volume icon and bar sit together with no gap between them; the
    // only gap in the outer row is the 8-unit space after the button
    let mut volume_controls = row.child().ui().layout(flex::row().align(Align::Center));
    let icon_clicked = icon_button(
        volume_controls
            .child()
            .item(flex::item().width(40.0).height(40.0))
            .ui(),
        volume_icon(volume),
        if muted {
            foreground.with_alpha(0.38)
        } else {
            foreground
        },
        18.0,
    );

    let fraction = volume_bar(
        volume_controls.child().item(flex::item().width(64.0)).ui(),
        volume,
        muted,
    );

    // every control must be built on every frame: returning early on a
    // click would drop the siblings for one frame and shift the row
    if lyrics_clicked {
        Some(PlayerAction::ToggleLyrics)
    } else if icon_clicked {
        Some(PlayerAction::ToggleMute)
    } else {
        fraction.map(PlayerAction::SetVolume)
    }
}

// progress bar: click or drag seeks; the active and inactive track
// segments touch, and a circular thumb overlays the split while
// hovered or dragged; returns the pointer fraction while it is down
fn progress_bar(ui: Ui<'_, crate::Context>, progress: f32) -> Option<(f32, bool)> {
    const THUMB: f32 = 10.0;

    let mut container = ui.layout(flex::row().align(Align::Center));

    let press = container.interact(blit_widget::interact::press());
    let area = container.area();
    if press.clicked {
        // repaint once with the elapsed label updated from the seek
        container.request_frame();
    }

    let pointer_fraction = press
        .contact
        .and_then(|contact| container.contact(contact))
        .zip(area)
        .map(|(contact, area)| {
            ((contact.position.x - area.x) / area.width.max(1.0)).clamp(0.0, 1.0)
        });

    let percent = pointer_fraction.unwrap_or(progress).clamp(0.0, 1.0);

    let accent = container.context().theme.fg;
    let track = accent.with_alpha(0.1);

    container
        .child()
        .item(flex::item().grow().weight(percent.max(0.001)).height(4.0))
        .insert(
            Rectangle::new()
                .background(Fill::Solid(accent))
                .radius(BorderRadius::all(2.0)),
        );
    container
        .child()
        .item(
            flex::item()
                .grow()
                .weight((1.0 - percent).max(0.001))
                .height(4.0),
        )
        .insert(
            Rectangle::new()
                .background(Fill::Solid(track))
                .radius(BorderRadius::all(2.0)),
        );

    if (press.hovered || press.contact.is_some())
        && let Some(area) = area
    {
        let id = container.id();
        let mut thumb = container.child().place(
            id,
            absolute::place()
                .target_anchor(Anchor::TopLeft)
                .child_anchor(Anchor::TopLeft)
                .x(percent * area.width - THUMB / 2.0)
                .y((area.height - THUMB) / 2.0)
                .width(PlaceSizing::Fixed(THUMB))
                .height(PlaceSizing::Fixed(THUMB)),
        );
        thumb.insert(
            Rectangle::new()
                .background(Fill::Solid(accent))
                .radius(BorderRadius::all(THUMB / 2.0)),
        );
    }

    pointer_fraction.map(|fraction| (fraction, press.active))
}

// volume bar: click or drag sets the volume, the
// thumb travels between the bar ends inset by the spacers plus half the
// thumb width; returns the pointer fraction while it is down
fn volume_bar(ui: Ui<'_, crate::Context>, volume: f32, muted: bool) -> Option<f32> {
    let mut container = ui.layout(flex::row().align(Align::Center).justify(Justify::Center));

    let press = container.interact(blit_widget::interact::press());
    let area = container.area();

    let pointer_fraction = press
        .contact
        .and_then(|contact| container.contact(contact))
        .zip(area)
        .map(|(contact, area)| {
            ((contact.position.x - area.x - 7.0) / (area.width - 14.0).max(1.0)).clamp(0.0, 1.0)
        });

    let percent = pointer_fraction.unwrap_or(volume).clamp(0.0, 1.0);

    let accent = if muted {
        container.context().theme.fg.with_alpha(0.38)
    } else {
        container.context().theme.fg
    };
    let track = container.context().theme.fg.with_alpha(0.1);

    // accent and track segments split at the thumb, weighted by the volume;
    // segments are omitted at 0%/100% (flex rejects zero weights)
    if percent > 0.0 {
        container
            .child()
            .item(flex::item().grow().weight(percent.max(0.001)).height(4.0))
            .insert(
                Rectangle::new()
                    .background(Fill::Solid(accent))
                    .radius(BorderRadius::all(2.0)),
            );
    }

    container.child().item(flex::item().width(6.0)).ui();

    container
        .child()
        .item(flex::item().width(2.0).height(16.0))
        .insert(
            Rectangle::new()
                .background(Fill::Solid(accent))
                .radius(BorderRadius::all(4.0)),
        );

    container.child().item(flex::item().width(6.0)).ui();

    if percent < 1.0 {
        container
            .child()
            .item(
                flex::item()
                    .grow()
                    .weight((1.0 - percent).max(0.001))
                    .height(4.0),
            )
            .insert(
                Rectangle::new()
                    .background(Fill::Solid(track))
                    .radius(BorderRadius::all(2.0)),
            );
    }

    pointer_fraction
}
