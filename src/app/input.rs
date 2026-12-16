use blit::{
    KeyboardEvent, Ui,
    input::{Key, KeyInput, Modifiers},
};
use blit_gui_widget::text_input::{Edit, default_keymap};

use super::App;
use crate::{
    Context,
    domain::state::Section,
    ui::song_list::{MenuAction, ScrollRequest, SongMenu},
};

impl App {
    pub(crate) fn apply_key(&mut self, ui: &mut Ui<'_, Context>, key: KeyInput) {
        if key
            .modifiers
            .intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER)
        {
            return;
        }
        // Escape dismisses the row context menu instead of switching
        // sections (in Search the text input claims Escape to blur
        // first, so this applies once it is unfocused)
        if self.menu.is_some() && key.key == Key::Escape {
            self.menu = None;
            return;
        }
        let entry_before = self.state.entry();
        let section_before = self.state.section;

        // movement keys reveal the selected-row border (a mouse click
        // hides it); tested here so search-mode navigation counts too
        let movement_key = matches!(
            key.key,
            Key::ArrowUp
                | Key::ArrowDown
                | Key::PageUp
                | Key::PageDown
                | Key::Home
                | Key::End
                | Key::Character('j' | 'k' | 'K' | 'J' | 'g' | 'G' | 'c')
        );

        match key.key {
            Key::Escape => match self.state.section {
                Section::Library => {}
                Section::Queue | Section::Search => self.show_section(Section::Library),
            },
            Key::ArrowUp => self.state.move_cursor(-1),
            Key::ArrowDown => self.state.move_cursor(1),
            Key::Home => *self.state.entry_mut() = 0,
            Key::End => {
                let len = self.state.list_len();
                if len > 0 {
                    *self.state.entry_mut() = len - 1;
                }
            }
            Key::PageUp => self.state.page_cursor(self.viewport_rows, true),
            Key::PageDown => self.state.page_cursor(self.viewport_rows, false),
            Key::Enter => {
                let fx = self.state.play_selected();
                self.apply(fx);
            }
            Key::Character(c) => self.apply_char(ui, c),
            _ => {}
        }

        if movement_key {
            self.selection_border_visible = true;
        }
        if self.state.entry() != entry_before
            && self.state.section == section_before
            && matches!(self.scroll_request, ScrollRequest::None)
        {
            self.scroll_request = ScrollRequest::EnsureVisible;
        }
    }

    /// apply a context-menu pick for the song `menu` was opened over;
    /// indices are re-validated against the live view so a library
    /// change underneath an open menu can never hit the wrong song
    pub(crate) fn apply_menu_action(&mut self, action: MenuAction, menu: &SongMenu) {
        // ClearQueue is queue-wide, not row-bound: it applies even
        // if the menu's song left its row
        if action != MenuAction::ClearQueue
            && self.state.song_at(menu.index).map(|(id, _)| id) != Some(menu.id)
        {
            return;
        }
        self.selection_border_visible = false;
        match action {
            MenuAction::PlayOnly => {
                *self.state.entry_mut() = menu.index;
                let fx = self.state.play_only(menu.id);
                self.apply(Some(fx));
            }
            MenuAction::ShuffleFromHere => {
                *self.state.entry_mut() = menu.index;
                let fx = self.state.shuffle_selected(false);
                self.apply(fx);
            }
            MenuAction::ShuffleWithLibrary => {
                *self.state.entry_mut() = menu.index;
                let fx = self.state.shuffle_selected(true);
                self.apply(fx);
            }
            MenuAction::AddToQueue => self.state.queue.push(menu.id),
            MenuAction::PlayNext => self.state.queue.insert_next(menu.id),
            MenuAction::KeepOnly => {
                let fx = self.state.keep_only(menu.index);
                self.apply(fx);
            }
            MenuAction::RemoveFromQueue => {
                let fx = self.state.remove_from_queue(menu.index);
                self.apply(fx);
            }
            MenuAction::ClearQueue => {
                let fx = self.state.clear_queue();
                self.apply(Some(fx));
            }
        }
    }
    pub(crate) fn apply_char(&mut self, ui: &mut Ui<'_, Context>, c: char) {
        let section = self.state.section;
        match c {
            '-' | '_' => {
                let fx = self.state.adjust_volume(true);
                self.apply(Some(fx));
            }
            '+' | '=' => {
                let fx = self.state.adjust_volume(false);
                self.apply(Some(fx));
            }
            ' ' => {
                let fx = self.state.toggle_pause();
                self.apply(fx);
            }
            'Q' => ui.context_mut().quit = true,
            'p' => self.show_section(match section {
                Section::Library | Section::Search => Section::Queue,
                Section::Queue => Section::Library,
            }),
            '/' => self.show_section(Section::Search),
            'L' => self.lyrics_open = !self.lyrics_open,
            'a' => {
                if let Some(id) = self.state.selected_song() {
                    self.state.queue.push(id);
                }
            }
            'A' => {
                if let Some(id) = self.state.selected_song() {
                    self.state.queue.insert_next(id);
                }
            }
            // remove/keep/clear are total: they no-op on an empty queue
            'd' if matches!(section, Section::Queue) => {
                let entry = self.state.queue.entry;
                let fx = self.state.remove_from_queue(entry);
                self.apply(fx);
            }
            'D' if matches!(section, Section::Queue) => {
                let entry = self.state.queue.entry;
                let fx = self.state.keep_only(entry);
                self.apply(fx);
            }
            'C' if matches!(section, Section::Queue) => {
                let fx = self.state.clear_queue();
                self.apply(Some(fx));
            }
            's' => {
                let fx = self.state.shuffle_selected(false);
                self.apply(fx);
            }
            'S' => {
                let fx = self.state.shuffle_selected(true);
                self.apply(fx);
            }
            'g' => {
                if self.state.list_len() > 0 {
                    *self.state.entry_mut() = 0;
                }
            }
            'G' => {
                let len = self.state.list_len();
                if len > 0 {
                    *self.state.entry_mut() = len - 1;
                }
            }
            'c' => self.state.center_on_current(),
            'k' => self.state.move_cursor(-1),
            'j' => self.state.move_cursor(1),
            'K' => self.state.page_cursor(self.viewport_rows, true),
            'J' => self.state.page_cursor(self.viewport_rows, false),
            'h' => {
                let pos = self.player.position();
                let fx = self.state.seek_backward(pos);
                self.apply(fx);
            }
            // 'l' skips to the next track
            'l' => {
                let fx = self.state.play_next();
                self.apply(fx);
            }
            _ => {}
        }
    }
}

pub(crate) fn handle_key(event: KeyboardEvent<'_>) -> Option<KeyInput> {
    let KeyboardEvent::Key(key) = event else {
        return None;
    };
    if !key.pressed {
        return None;
    }
    // discrete commands fire once; held movement keys keep repeating
    if key.repeat
        && matches!(
            key.key,
            Key::Enter
                | Key::Character(
                    ' ' | 'Q'
                        | 'p'
                        | '/'
                        | 'a'
                        | 'A'
                        | 'd'
                        | 'D'
                        | 'C'
                        | 's'
                        | 'S'
                        | 'h'
                        | 'l'
                        | 'L'
                )
        )
    {
        return None;
    }
    // while the search TextInput is focused its keymap claims every
    // key (unmatched keys become Ignore), so events reaching this
    // global handler are global-shortcut input
    Some(key)
}

pub(crate) fn search_keymap(event: KeyboardEvent<'_>, multiline: bool) -> Option<Edit> {
    match event {
        // Esc blurs the input; Enter submits (the caller blurs and
        // reveals the selection border on `submitted`); every other
        // key goes to the default text-editing keymap, with unmatched
        // keys claimed as Ignore while the input is focused
        KeyboardEvent::Key(key) if key.key == Key::Enter && !key.repeat => Some(Edit::Submit),
        KeyboardEvent::Key(key) if key.key == Key::Escape => Some(Edit::Blur),
        _ => default_keymap(event, multiline).or(Some(Edit::Ignore)),
    }
}
