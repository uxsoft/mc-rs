//! Fixed application menus. Keys, function buttons, menus, and the mouse all produce
//! the same actions.
use crate::panel::Sort;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Help,
    Rename,
    View,
    Edit,
    Copy,
    Move,
    Mkdir,
    Delete,
    Menu,
    Quit,
    /// Enter a directory or archive, or view a file.
    Open,
    Parent,
    SwitchPanel,
    SwapPanels,
    /// Show this panel's directory in the other panel.
    MirrorPanel,
    /// Open the highlighted directory in the other panel.
    OpenInOther,
    Step(isize),
    Page(isize),
    Top,
    Bottom,
    /// Move within the visible rows: 0 top, 1 middle, 2 bottom.
    Screen(usize),
    Toggle,
    Select,
    Unselect,
    Invert,
    Sort(Sort),
    Hidden,
    Refresh,
    Goto,
    Connect(&'static str),
    Local,
    Find,
    Jobs,
}
impl Action {
    pub fn function(key: u8) -> Option<Self> {
        Some(match key {
            1 => Self::Help,
            2 => Self::Rename,
            3 => Self::View,
            4 => Self::Edit,
            5 => Self::Copy,
            6 => Self::Move,
            7 => Self::Mkdir,
            8 => Self::Delete,
            9 => Self::Menu,
            10 => Self::Quit,
            _ => return None,
        })
    }
}
/// Labels of the function-key bar, F1 to F10.
pub const FUNCTIONS: [&str; 10] = [
    "Help", "Rename", "View", "Edit", "Copy", "Move", "Mkdir", "Delete", "Menu", "Quit",
];
pub struct Item {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub action: Action,
}
const fn item(label: &'static str, shortcut: &'static str, action: Action) -> Item {
    Item {
        label,
        shortcut,
        action,
    }
}
pub struct Menu {
    pub label: &'static str,
    pub items: &'static [Item],
}
#[derive(Default)]
pub struct State {
    pub category: usize,
    pub cursor: usize,
    pub offset: usize,
}
impl State {
    pub fn open(category: usize) -> Self {
        Self {
            category,
            ..Default::default()
        }
    }
}
pub const MENUS: &[Menu] = &[
    Menu {
        label: "File",
        items: &[
            item("Copy…", "F5", Action::Copy),
            item("Move…", "F6", Action::Move),
            item("Create directory…", "F7", Action::Mkdir),
            item("Delete…", "F8", Action::Delete),
            item("Background jobs", "", Action::Jobs),
            item("Rename in place…", "F2", Action::Rename),
            item("Quit", "F10", Action::Quit),
        ],
    },
    Menu {
        label: "View",
        items: &[
            item("View file", "F3", Action::View),
            item("Edit file", "F4", Action::Edit),
            item("Sort by name", "", Action::Sort(Sort::Name)),
            item("Sort by size", "", Action::Sort(Sort::Size)),
            item("Sort by modified", "", Action::Sort(Sort::Modified)),
            item("Show hidden files", "Alt+.", Action::Hidden),
            item("Refresh", "Ctrl+R", Action::Refresh),
        ],
    },
    Menu {
        label: "Go",
        items: &[
            item("Go to directory…", "Alt+C", Action::Goto),
            item("Find filename…", "Alt+?", Action::Find),
            item("FTP connection…", "", Action::Connect("ftp://")),
            item("SFTP connection…", "", Action::Connect("sftp://")),
            item("SSH connection…", "", Action::Connect("ssh://")),
            item("Local directory", "", Action::Local),
        ],
    },
    Menu {
        label: "Help",
        items: &[item("Keyboard shortcuts", "F1", Action::Help)],
    },
];
