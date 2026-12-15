use blit::{Constraints, Id, Size, Ui};
use blit_gui::{
    color::Color,
    rectangle::Rectangle,
    style::{BorderRadius, Fill},
    text::{Text, TextOptions, TextStyle, VerticalAlign},
};
use blit_widget::{
    interact,
    layout::{
        Align, Justify,
        absolute::{self, Sizing as PlaceSizing},
        flex,
    },
};

pub mod cover;
pub mod fade;
pub mod lyrics;
pub mod player;
pub mod song_list;
pub mod theme;

/// panel background shared by the player bar and the lyrics panel
pub fn panel_background(theme: theme::Theme) -> Color {
    mix_color(Color::rgb(0x0F, 0x0F, 0x0F), theme.backdrop, 0.40)
}

/// extension for alpha-scaling a color; `Color` lives in `blit_gui`, so
/// an inherent impl isn't possible here
pub trait ColorExt {
    /// returns this color with its alpha set to `alpha` (0.0 - 1.0)
    fn with_alpha(&self, alpha: f32) -> Color;
}

impl ColorExt for Color {
    fn with_alpha(&self, alpha: f32) -> Color {
        Color::rgba(self.red, self.green, self.blue, (alpha * 255.) as u8)
    }
}

/// linear per-channel color blend (rounded), the one place accent
/// colors are interpolated (theme animation, player tint, row hover)
pub fn mix_color(a: Color, b: Color, t: f32) -> Color {
    let channel = |x: u8, y: u8| {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color::rgb(
        channel(a.red, b.red),
        channel(a.green, b.green),
        channel(a.blue, b.blue),
    )
}

/// hover wash over `anchor`'s content: a placed sibling painted after
/// the children (a background on the node itself paints behind them).
/// `ui` must be a fresh child of the node whose id is `anchor`.
pub fn hover_wash<L: blit::Layout<crate::Context>>(
    container: &mut blit::Container<'_, crate::Context, L>,
    anchor: Id,
    hovered: bool,
    active: bool,
    radius: f32,
) {
    if !hovered {
        return;
    }
    let alpha = if active { 0.1 } else { 0.05 };
    let mut overlay = container.child().place(
        anchor,
        absolute::place()
            .width(PlaceSizing::full())
            .height(PlaceSizing::full()),
    );
    overlay.insert(
        Rectangle::new()
            .background(Fill::Solid(Color::WHITE.with_alpha(alpha)))
            .radius(BorderRadius::all(radius)),
    );
}

/// a text button used by the header tabs; returns true on the frame it
/// is clicked
pub fn text_button(mut ui: Ui<'_, crate::Context>, label: &str, selected: bool) -> bool {
    let press = ui.interact(interact::press());

    let fg = ui.context().theme.fg;
    let color = if selected { fg } else { fg.with_alpha(0.38) };

    // pin the tab width to its active (weight-500) measured width
    let run = <crate::Context as blit_gui::Context>::text(ui.context_mut())
        .text_run(label, TextStyle::new().size(24.0).weight(500));
    let active_width = <crate::Context as blit_gui::Context>::text(ui.context_mut())
        .measure(run, None, TextOptions::new().max_lines(1))
        .natural
        .width;
    ui.constrain(Constraints {
        min: Size::new(active_width, 32.),
        max: Size::new(active_width, f32::INFINITY),
    });

    let mut button = ui.layout(flex::row().align(Align::Center).justify(Justify::Center));

    button.child().insert(
        Text::new(label)
            .style(
                TextStyle::new()
                    .size(24.0)
                    .weight(if selected { 500 } else { 400 })
                    .color(color),
            )
            .options(
                TextOptions::new()
                    .max_lines(1)
                    .vertical_align(VerticalAlign::Center),
            ),
    );

    press.clicked
}
