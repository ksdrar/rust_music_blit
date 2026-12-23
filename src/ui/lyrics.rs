use std::time::{Duration, Instant};

use blit::{Sides, Ui};
use blit_gui::{
    rectangle::Rectangle,
    style::{Border, BorderRadius, Fill, GradientStop, LinearGradient},
    text::{HorizontalAlign, Text, TextOptions, TextStyle, TextWrap, VerticalAlign},
};
use blit_widget::{
    interact,
    layout::{
        Align, Justify, absolute,
        absolute::{Anchor, Sizing as PlaceSizing},
        flex,
    },
};

use crate::domain::{
    lyrics::{LyricLine, Lyrics},
    models::SongId,
    state::State,
};
use crate::ui::{ColorExt, panel_background};

pub const LYRICS_HEIGHT: f32 = 200.0;
/// lyric paragraphs use the page header's size and weight
const LINE_SIZE: f32 = 24.0;
const LINE_GAP: f32 = 14.0;
/// height of the fade strips at the panel's top and bottom edges
const LYRICS_FADE: f32 = 16.0;
/// distance from the viewport center within which a manually scrolled
/// current paragraph counts as centered enough to resume auto-follow
const RESUME_TOLERANCE: f32 = 36.0;
/// exponential smoothing rate for automatic paragraph centering
const FOLLOW_RATE: f32 = 10.0;

/// what the lyrics panel asks the app to do after this build
pub enum LyricsAction {
    Seek(Duration),
}

struct Layout {
    heights: Vec<f32>,
    tops: Vec<f32>,
    centers: Vec<f32>,
    total: f32,
}

/// persistent scroll state for the lyrics viewport
pub struct LyricsView {
    layout: Option<Layout>,
    /// (song id, width bucket) the layout was built for
    key: Option<(u32, i32)>,
    /// content coordinate shown at the viewport center
    center: f32,
    target: f32,
    /// user scrolled: stop following the playback position
    manual: bool,
    last_line: Option<usize>,
    last_update: Option<Instant>,
}

impl LyricsView {
    pub fn new() -> Self {
        Self {
            layout: None,
            key: None,
            center: 0.0,
            target: 0.0,
            manual: false,
            last_line: None,
            last_update: None,
        }
    }
}

impl Default for LyricsView {
    fn default() -> Self {
        Self::new()
    }
}

fn line_options() -> TextOptions {
    TextOptions::new().wrap(TextWrap::Word)
}

fn build_layout(ui: &mut Ui<'_, crate::Context>, lines: &[LyricLine], width: f32) -> Layout {
    let style = TextStyle::new().size(LINE_SIZE).weight(500);
    let options = line_options();
    let mut heights = Vec::with_capacity(lines.len());
    let mut tops = Vec::with_capacity(lines.len());
    let mut centers = Vec::with_capacity(lines.len());
    let mut y = 0.0;
    for line in lines {
        let text = <crate::Context as blit_gui::Context>::text(ui.context_mut());
        let run = text.text_run(&line.text, style);
        let height = text
            .measure(run, Some(width), options)
            .natural
            .height
            .max(LINE_SIZE);
        tops.push(y);
        centers.push(y + height / 2.0);
        heights.push(height);
        y += height + LINE_GAP;
    }
    let total = if lines.is_empty() { 0.0 } else { y - LINE_GAP };
    Layout {
        heights,
        tops,
        centers,
        total,
    }
}

/// index of the last timestamped paragraph at or before `position`
fn current_line(lines: &[LyricLine], position: Duration) -> Option<usize> {
    let mut current = None;
    for (i, line) in lines.iter().enumerate() {
        match line.time {
            Some(time) if time <= position => current = Some(i),
            Some(_) => break,
            None => {}
        }
    }
    current
}

fn paragraph_at(layout: &Layout, content_y: f32) -> Option<usize> {
    layout
        .tops
        .iter()
        .zip(&layout.heights)
        .position(|(&top, &height)| content_y >= top && content_y < top + height)
}

fn clamp_center(layout: &Layout, center: f32, viewport_h: f32) -> f32 {
    let (Some(&first), Some(&last)) = (layout.centers.first(), layout.centers.last()) else {
        return 0.0;
    };
    let lo = first.min(viewport_h / 2.0);
    let hi = last
        .max(layout.total - viewport_h / 2.0)
        .max(viewport_h / 2.0);
    center.clamp(lo, hi)
}

/// the panel outline, painted last so it stays crisp above the fades
fn panel_border(ui: Ui<'_, crate::Context>, panel_id: blit::Id, theme: crate::ui::theme::Theme) {
    let mut outline = ui.place(
        panel_id,
        absolute::place()
            .width(PlaceSizing::full())
            .height(PlaceSizing::full()),
    );
    outline.insert(
        Rectangle::new()
            .border(Border::new(1.0, theme.fg.with_alpha(0.16)))
            .radius(BorderRadius::all(8.0)),
    );
}

/// the lyrics panel: same width as the player bar, revealed below it.
/// synced lyrics keep the current paragraph centered, move smoothly on
/// change, seek on click, and pause auto-follow while the user scrolls
/// (resuming when a paragraph is clicked or the current one is back
/// near the center)
#[allow(clippy::too_many_arguments)]
pub fn build_lyrics(
    ui: Ui<'_, crate::Context>,
    state: &State,
    view: &mut LyricsView,
    lyrics: Option<&Lyrics>,
    song: Option<SongId>,
    loading: bool,
    position: Duration,
) -> Option<LyricsAction> {
    let theme = ui.context().theme;
    let screen_w = ui.screen().size().width;

    let mut outer = ui.layout(flex::column().align(Align::Stretch).justify(Justify::End));
    outer.clip();

    let mut panel = outer
        .child()
        .item(flex::item().height(LYRICS_HEIGHT))
        .layout(flex::column().align(Align::Stretch))
        .pad(Sides::x(16.0));

    // the fill only: the border is repainted over the fade strips below
    panel.insert(
        Rectangle::new()
            .background(Fill::Solid(panel_background(theme)))
            .radius(BorderRadius::all(8.0)),
    );

    let Some(lyrics) = lyrics else {
        view.layout = None;
        view.key = None;
        let message = if loading {
            "Loading lyrics…"
        } else if state.player_state.id().is_some() {
            "No lyrics for this song"
        } else {
            "Nothing playing"
        };
        {
            let mut body = panel.child().item(flex::item().grow()).layout(
                flex::column()
                    .align(Align::Stretch)
                    .justify(Justify::Center),
            );
            body.child().insert(
                Text::new(message)
                    .style(
                        TextStyle::new()
                            .size(16.0)
                            .weight(400)
                            .color(theme.fg.with_alpha(0.38)),
                    )
                    .options(
                        TextOptions::new()
                            .max_lines(1)
                            .horizontal_align(HorizontalAlign::Center)
                            .vertical_align(VerticalAlign::Center),
                    ),
            );
        }
        let panel_id = panel.id();
        panel_border(panel.child().ui(), panel_id, theme);
        return None;
    };

    let lines = &lyrics.lines;
    let content_w = (screen_w - 64.0).max(1.0);
    let viewport_h = LYRICS_HEIGHT;
    let key = (song.map_or(u32::MAX, |s| s.0), (content_w * 2.0) as i32);

    if view.key != Some(key) || view.layout.is_none() {
        let layout = build_layout(&mut panel, lines, content_w);
        let current = if lyrics.synced {
            current_line(lines, position)
        } else {
            None
        };
        // synced: the active paragraph (or the first upcoming one);
        // plain lyrics have no active paragraph and also start with the
        // first paragraph centered
        let center = current.map_or_else(
            || layout.centers.first().copied().unwrap_or(viewport_h / 2.0),
            |i| layout.centers[i],
        );
        view.center = clamp_center(&layout, center, viewport_h);
        view.target = view.center;
        view.layout = Some(layout);
        view.key = Some(key);
        view.manual = false;
        view.last_line = (lyrics.synced && !lines.is_empty()).then(|| current.unwrap_or(0));
        view.last_update = None;
    }

    let mut action = None;
    {
        let mut viewport = panel
            .child()
            .item(flex::item().grow())
            .layout(flex::column());
        viewport.clip();
        let press = viewport.interact(interact::press());
        let scroll = viewport.interact(interact::scroll());
        let viewport_id = viewport.id();
        let scope = viewport.scope();

        let current = if lyrics.synced {
            current_line(lines, position)
        } else {
            None
        };

        let mut center = view.center;
        {
            let layout = view.layout.as_ref().expect("layout built above");
            let mut target = view.target;
            let mut manual = view.manual;
            let mut last_line = view.last_line;

            // the user scrolling takes over from auto-follow
            if scroll.delta.y != 0.0 {
                manual = true;
                center = clamp_center(layout, center + scroll.delta.y, viewport_h);
                target = center;
                view.last_update = None;
            }

            // clicking a timed paragraph seeks there and resumes auto-follow
            let mut seeked = false;
            if press.clicked
                && let Some(contact) = press.contact
                && let Some(contact) = viewport.contact(contact)
                && let Some(area) = viewport.area()
                && let pos = contact.position
            {
                let content_y = center - viewport_h / 2.0 + (pos.y - area.y);
                if let Some(i) = paragraph_at(layout, content_y)
                    && lyrics.synced
                    && let Some(time) = lines[i].time
                {
                    action = Some(LyricsAction::Seek(time));
                    manual = false;
                    target = layout.centers[i];
                    seeked = true;
                }
            }

            // hand control back once the current paragraph is centered again
            if manual
                && lyrics.synced
                && let Some(cur) = current
                && (center - layout.centers[cur]).abs() <= RESUME_TOLERANCE
            {
                manual = false;
                target = layout.centers[cur];
            }

            // auto-follow moves the target when the active paragraph
            // changes; before the first timestamp the first paragraph is
            // the target, so replaying a song scrolls back to its start.
            // skipped on a click frame: the seek's new position lands next
            // frame, and following the old line would yank the scroll away
            // from the clicked paragraph first
            let follow = (lyrics.synced && !lines.is_empty()).then(|| current.unwrap_or(0));
            if !seeked
                && !manual
                && let Some(follow) = follow
                && last_line != Some(follow)
            {
                target = layout.centers[follow];
            }
            last_line = if seeked { None } else { follow };

            let now = Instant::now();
            let dt = view
                .last_update
                .map_or(1.0 / 60.0, |t| (now - t).as_secs_f32().clamp(0.0, 0.1));
            view.last_update = Some(now);
            if manual {
                target = center;
            } else if (target - center).abs() > 0.25 {
                let k = 1.0 - (-dt * FOLLOW_RATE).exp();
                center += (target - center) * k;
                viewport.request_frame();
            } else {
                center = target;
            }
            center = clamp_center(layout, center, viewport_h);

            view.center = center;
            view.target = target;
            view.manual = manual;
            view.last_line = last_line;
        }

        let layout = view.layout.as_ref().expect("layout built above");
        let active_color = theme.fg;
        let inactive_color = theme.fg.with_alpha(0.38);
        for (i, line) in lines.iter().enumerate() {
            let height = layout.heights[i];
            let screen_top = viewport_h / 2.0 + layout.tops[i] - center;
            if screen_top + height < 0.0 || screen_top > viewport_h {
                continue;
            }
            // plain lyrics have no active line; keep them readable
            let color = if lyrics.synced && current != Some(i) {
                inactive_color
            } else {
                active_color
            };
            let mut node = viewport.child().key(scope, i as u64).place(
                viewport_id,
                absolute::place()
                    .target_anchor(Anchor::TopLeft)
                    .child_anchor(Anchor::TopLeft)
                    .x(0.0)
                    .y(screen_top)
                    .width(PlaceSizing::Fixed(content_w))
                    .height(PlaceSizing::Fixed(height)),
            );
            node.insert(
                Text::new(&line.text)
                    .style(TextStyle::new().size(LINE_SIZE).weight(500).color(color))
                    .options(line_options()),
            );
        }

        // fade the lyrics into the panel background over the top and bottom
        // 16 units, like the list fades into the backdrop; the text has no
        // vertical padding so these strips cover the panel's top/bottom edges
        let fade_color = panel_background(theme);
        let faded = fade_color.with_alpha(0.0);
        let top_stops = [
            GradientStop::new(0.0, fade_color),
            GradientStop::new(1.0, faded),
        ];
        let bottom_stops = [
            GradientStop::new(0.0, faded),
            GradientStop::new(1.0, fade_color),
        ];
        {
            let mut top_fade = viewport.child().place(
                viewport_id,
                absolute::place()
                    .target_anchor(Anchor::TopLeft)
                    .child_anchor(Anchor::TopLeft)
                    .x(0.0)
                    .y(0.0)
                    .width(PlaceSizing::Fixed(content_w))
                    .height(PlaceSizing::Fixed(LYRICS_FADE)),
            );
            top_fade
                .insert(Rectangle::new().background(LinearGradient::new(&top_stops).angle(90.0)));
        }
        {
            let mut bottom_fade = viewport.child().place(
                viewport_id,
                absolute::place()
                    .target_anchor(Anchor::TopLeft)
                    .child_anchor(Anchor::TopLeft)
                    .x(0.0)
                    .y(viewport_h - LYRICS_FADE)
                    .width(PlaceSizing::Fixed(content_w))
                    .height(PlaceSizing::Fixed(LYRICS_FADE)),
            );
            bottom_fade.insert(
                Rectangle::new().background(LinearGradient::new(&bottom_stops).angle(90.0)),
            );
        }
    }

    // repaint the panel border above the fades so it stays crisp
    let panel_id = panel.id();
    panel_border(panel.child().ui(), panel_id, theme);

    // lyrics kind label at the panel's top-right corner (16 from top/right)
    let kind = if lyrics.synced { "Synced" } else { "Simple" };
    {
        let mut tag = panel.child().place(
            panel_id,
            absolute::place()
                .target_anchor(Anchor::TopRight)
                .child_anchor(Anchor::TopRight)
                .x(-16.0)
                .y(16.0)
                .width(PlaceSizing::fit())
                .height(PlaceSizing::fit()),
        );
        tag.insert(
            Text::new(kind)
                .style(
                    TextStyle::new()
                        .size(14.0)
                        .weight(500)
                        .color(theme.fg.with_alpha(0.38)),
                )
                .options(TextOptions::new().max_lines(1)),
        );
    }

    action
}
