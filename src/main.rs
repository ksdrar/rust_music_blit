use blit_desktop::{
    DesktopContext, wgpu,
    winit::{dpi::LogicalSize, window::WindowAttributes},
};
use blit_gui::text::FontId;
use blit_text_parley::parley::{FontFamilyName, GenericFamily, fontique::Blob};

use crate::{app::App, domain::settings::Settings};

mod app;
mod context;
mod domain;
mod material_symbols;
mod ui;
mod utils;

pub use context::Context;

fn main() {
    configure_pipewire_name();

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

/// set the name PipeWire's ALSA plugin exposes for this app's stream.
/// must run before any audio sink is opened; an explicit user value
/// in PIPEWIRE_ALSA is left untouched
fn configure_pipewire_name() {
    #[cfg(target_os = "linux")]
    if std::env::var_os("PIPEWIRE_ALSA").is_none() {
        // SAFETY: called first in main before any audio or worker threads
        // are created, so no other thread observes the environment change
        unsafe {
            std::env::set_var(
                "PIPEWIRE_ALSA",
                r#"{ application.name="Rust Music" node.name="rust_music" node.description="Rust Music" media.name="Rust Music" }"#,
            );
        }
    }
}

fn text_backend() -> blit_text_parley::Backend {
    let mut backend = blit_text_parley::Backend::default();
    backend.fonts.collection.register_fonts(
        Blob::new(std::sync::Arc::new(
            material_symbols::MaterialSymbolsFontBytes,
        )),
        None,
    );
    backend
        .font(
            FontId(0),
            [
                FontFamilyName::named("Roboto"),
                FontFamilyName::Generic(GenericFamily::SansSerif),
            ],
        )
        .font(
            FontId(1),
            [FontFamilyName::named("Material Symbols Outlined")],
        )
}
