//! The tool a new overlay capture or a new editor starts with.

use std::cell::Cell;
use std::rc::Rc;

use snip_draw::{ShapeKind, Tool};
use snip_settings::{StartTool, ToolName};

use crate::text_actions::RedactOptions;

/// The tool last chosen on the overlay or in any editor, and the `start_tool` setting that
/// can fix the start instead. Clones share one memory: Core gives the same one to the
/// overlay and to every editor. A choice only sets a cell; Core writes the file later.
/// It also keeps Quick redact's options for the session ([`RedactOptions`]), which are
/// never written.
#[derive(Debug, Clone, Default)]
pub struct ToolMemory(Rc<Memory>);

#[derive(Debug)]
struct Memory {
    setting: Cell<StartTool>,
    last: Cell<Tool>,
    redact: Cell<RedactOptions>,
}

impl Default for Memory {
    fn default() -> Memory {
        Memory {
            setting: Cell::new(StartTool::Last),
            last: Cell::new(Tool::Select),
            redact: Cell::new(RedactOptions::default()),
        }
    }
}

impl ToolMemory {
    /// A memory that starts as settings.toml has it: `setting` (`start_tool`) and `last`
    /// (`last_tool`).
    pub fn new(setting: StartTool, last: ToolName) -> ToolMemory {
        let m = ToolMemory::default();
        m.0.setting.set(setting);
        m.0.last.set(tool_of(last));
        m
    }

    /// The `start_tool` setting changed.
    pub fn set_setting(&self, setting: StartTool) {
        self.0.setting.set(setting);
    }

    /// The tool a new capture or editor starts with.
    pub fn start(&self) -> Tool {
        match self.0.setting.get().fixed() {
            Some(name) => tool_of(name),
            None => self.0.last.get(),
        }
    }

    /// The user chose tool `t`: remembered, the eraser as Select (a fresh capture has
    /// nothing to erase); text entry, crop and the colour picker are temporary modes.
    pub fn chose(&self, t: Tool) {
        let kept = match t {
            Tool::Eraser => Tool::Select,
            Tool::Text | Tool::Crop | Tool::ColorPicker => return,
            t => t,
        };
        self.0.last.set(kept);
    }

    /// The settings file has another `last_tool` than before.
    pub fn set_last(&self, last: ToolName) {
        // The shape chosen stays when it only says Shapes again.
        if self.last_name() != last {
            self.0.last.set(tool_of(last));
        }
    }

    /// What Quick redact covers, as last set in this session.
    pub fn redact(&self) -> RedactOptions {
        self.0.redact.get()
    }

    /// Quick redact's options were switched in its flyout: kept for the session.
    pub fn set_redact(&self, opts: RedactOptions) {
        self.0.redact.set(opts);
    }

    /// The tool last chosen, as settings.toml names it (`last_tool`).
    pub fn last_name(&self) -> ToolName {
        match self.0.last.get() {
            Tool::Pen => ToolName::Pen,
            Tool::Highlighter => ToolName::Highlighter,
            Tool::Shape(_) => ToolName::Shapes,
            Tool::Blur => ToolName::Blur,
            Tool::Select | Tool::Eraser | Tool::Text | Tool::Crop | Tool::ColorPicker => {
                ToolName::Select
            }
        }
    }
}

/// The tool settings.toml's `name` stands for; Shapes with the default shape (the shape
/// last chosen is kept only while snip runs).
fn tool_of(name: ToolName) -> Tool {
    match name {
        ToolName::Select => Tool::Select,
        ToolName::Pen => Tool::Pen,
        ToolName::Highlighter => Tool::Highlighter,
        ToolName::Shapes => Tool::Shape(ShapeKind::default()),
        ToolName::Blur => Tool::Blur,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_eraser_is_remembered_as_select_and_modes_not_at_all() {
        let m = ToolMemory::new(StartTool::Last, ToolName::Select);
        m.chose(Tool::Eraser);
        assert_eq!(m.start(), Tool::Select);
        m.chose(Tool::Shape(ShapeKind::Arrow));
        m.chose(Tool::Crop);
        m.chose(Tool::ColorPicker);
        assert_eq!(m.start(), Tool::Shape(ShapeKind::Arrow));
        assert_eq!(m.last_name(), ToolName::Shapes);
    }

    #[test]
    fn redact_options_start_on_and_are_shared_by_clones() {
        let m = ToolMemory::new(StartTool::Last, ToolName::Select);
        assert_eq!(m.redact(), RedactOptions::default());
        assert_eq!(
            RedactOptions::default(),
            RedactOptions {
                emails: true,
                phones: true
            }
        );
        let off = RedactOptions {
            emails: false,
            phones: true,
        };
        m.clone().set_redact(off);
        assert_eq!(m.redact(), off);
    }

    #[test]
    fn a_fixed_start_tool_wins_over_the_memory() {
        let m = ToolMemory::new(StartTool::Pen, ToolName::Blur);
        assert_eq!(m.start(), Tool::Pen);
        m.chose(Tool::Highlighter);
        assert_eq!(m.start(), Tool::Pen);
        // Still remembered, for `last`.
        assert_eq!(m.last_name(), ToolName::Highlighter);
        m.set_setting(StartTool::Last);
        assert_eq!(m.start(), Tool::Highlighter);
    }
}
