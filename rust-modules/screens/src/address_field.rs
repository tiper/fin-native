use plx_machine::machine::{Delivery, Edge, Effects, Fx, InputKind, InstanceId, Key, MachineId, TextEdit};
use plx_ui::text_buffer::TextBuffer;

use super::family::InnerHost;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Typing {
    Pass,
    Held,
    Edited,
    Closed,
    Submitted,
}

pub(crate) struct AddressField {
    draft: TextBuffer,
    open: bool,
}

impl AddressField {
    pub(crate) fn new(text: &str) -> Self {
        Self { draft: TextBuffer::new(text.to_owned(), text.len()), open: false }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn text(&self) -> &str {
        self.draft.text()
    }

    pub(crate) fn draft(&self) -> Option<&TextBuffer> {
        self.open.then_some(&self.draft)
    }

    fn keyboard(up: bool, fx: &mut Effects<'_, InnerHost>) {
        fx.push(Fx::Deliver(MachineId::Instance(InstanceId(0)), Delivery::Keyboard { up }));
    }

    pub(crate) fn open(&mut self, fx: &mut Effects<'_, InnerHost>) {
        *self = Self { open: true, ..Self::new(self.text()) };
        Self::keyboard(true, fx);
    }

    pub(crate) fn close(&mut self, fx: &mut Effects<'_, InnerHost>) -> bool {
        let was_open = std::mem::take(&mut self.open);
        if was_open {
            Self::keyboard(false, fx);
        }
        was_open
    }

    pub(crate) fn typing(&mut self, kind: &InputKind<u32>, fx: &mut Effects<'_, InnerHost>) -> Typing {
        match kind {
            InputKind::SystemKeyboard(false) if self.open => {
                self.open = false;
                Typing::Closed
            }
            InputKind::SystemKeyboard(_) => Typing::Held,
            InputKind::Text(edit) if self.open => {
                self.draft.edit(edit);
                Typing::Edited
            }
            InputKind::Key { edge: Edge::Up, .. } if self.open => Typing::Held,
            InputKind::Key { key, sym, .. } if self.open => {
                let edit = match (*key, *sym) {
                    (Key::Left, _) => Some(TextEdit::Left),
                    (Key::Right, _) => Some(TextEdit::Right),
                    (_, plx_ui::consts::SDLK_BACKSPACE) => Some(TextEdit::Backspace),
                    (_, plx_ui::consts::SDLK_CLEAR) => Some(TextEdit::Clear),
                    _ => None,
                };
                match (edit, *key) {
                    (Some(edit), _) => {
                        self.draft.edit(&edit);
                        Typing::Edited
                    }
                    (None, Key::Back) => {
                        self.close(fx);
                        Typing::Closed
                    }
                    (None, Key::Ok) => Typing::Submitted,
                    _ => Typing::Held,
                }
            }
            _ => Typing::Pass,
        }
    }
}
