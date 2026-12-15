use blit_desktop::{DesktopContext, wgpu};
use blit_gui::text::TextSystem;

use crate::ui::theme::Theme;

/// per-frame context shared by every widget: the desktop/wgpu context
/// plus the current accent theme (published by the app each frame in
/// build_frame, read anywhere via ui.context().theme)
pub struct Context {
    pub desktop: DesktopContext<wgpu::Backend>,
    pub theme: Theme,
}

impl Context {
    pub(crate) fn new(desktop: DesktopContext<wgpu::Backend>) -> Self {
        Self {
            desktop,
            theme: Theme::default(),
        }
    }
}

impl blit::Context for Context {
    type Scalar = f32;
}

impl blit::HasFrameStore for Context {
    fn store(&self) -> &blit::FrameStore {
        <DesktopContext<wgpu::Backend> as blit::HasFrameStore>::store(&self.desktop)
    }

    fn store_mut(&mut self) -> blit::FrameStoreMut<'_> {
        <DesktopContext<wgpu::Backend> as blit::HasFrameStore>::store_mut(&mut self.desktop)
    }
}

impl blit_widget::Context for Context {
    const SLOP: f32 = 6.0;
    const MOUSE_SLOP: f32 = 2.0;
}

impl blit_widget::Clipboard for Context {
    fn copy(&mut self, text: &str) {
        <DesktopContext<wgpu::Backend> as blit_widget::Clipboard>::copy(&mut self.desktop, text);
    }

    fn request_paste(&mut self) {
        <DesktopContext<wgpu::Backend> as blit_widget::Clipboard>::request_paste(&mut self.desktop);
    }

    fn paste(&self) -> Option<&str> {
        <DesktopContext<wgpu::Backend> as blit_widget::Clipboard>::paste(&self.desktop)
    }
}

impl blit_gui::Context for Context {
    fn text(&mut self) -> &mut dyn TextSystem {
        <DesktopContext<wgpu::Backend> as blit_gui::Context>::text(&mut self.desktop)
    }
}

impl<T> blit::Paint<T> for Context
where
    wgpu::Backend: blit_desktop::GraphicsBackend + blit::Paint<T>,
{
    fn paint(&mut self, bounds: blit::LogicalRect, command: &T) {
        <DesktopContext<wgpu::Backend> as blit::Paint<T>>::paint(
            &mut self.desktop,
            bounds,
            command,
        );
    }
}

impl AsMut<DesktopContext<wgpu::Backend>> for Context {
    fn as_mut(&mut self) -> &mut DesktopContext<wgpu::Backend> {
        &mut self.desktop
    }
}

impl std::ops::Deref for Context {
    type Target = DesktopContext<wgpu::Backend>;

    fn deref(&self) -> &Self::Target {
        &self.desktop
    }
}

impl std::ops::DerefMut for Context {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.desktop
    }
}
