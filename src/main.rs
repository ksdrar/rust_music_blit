use blit_desktop::{
    DesktopContext, wgpu,
    winit::{dpi::LogicalSize, window::WindowAttributes},
};
use blit_gui::text::FontId;
use blit_text_parley::parley::{FontFamilyName, GenericFamily};

use crate::{app::App, domain::settings::Settings};

mod app;
mod context;
mod domain;
mod ui;
mod utils;

pub use context::Context;

fn main() {
    // no-op unless launched by dx serve --hotpatch, which sets the
    // devserver endpoint env var this connects to
    dioxus_devtools::connect_subsecond();

    let settings = Settings::parse();

    blit_desktop::run(
        WindowAttributes::default()
            .with_title("rust_music")
            .with_inner_size(LogicalSize::new(1120, 760)),
        |proxy, _scope, window| {
            let graphics =
                wgpu::Backend::new(window.clone(), text_backend(), wgpu::Config::default())?;
            let context = Context::new(DesktopContext::new(window, graphics));
            Ok((App::new(proxy, &settings), context))
        },
    )
    .unwrap();
}

fn text_backend() -> blit_text_parley::Backend {
    blit_text_parley::Backend::default()
        .font(
            FontId(0),
            [
                FontFamilyName::named("Roboto"),
                FontFamilyName::Generic(GenericFamily::SansSerif),
            ],
        )
        .font(
            FontId(1),
            [
                FontFamilyName::named("RobotoMono Nerd Font Propo"),
                FontFamilyName::Generic(GenericFamily::UiMonospace),
            ],
        )
}
