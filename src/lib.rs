//! Layering, from the bottom: `util` → `vfs` → `task` → `jobs`/`panel`/`viewer` → `app` ↔ `ui`.
pub mod app;
pub mod external;
pub mod jobs;
pub mod menu;
pub mod panel;
pub mod task;
pub mod terminal;
pub mod ui;
pub mod util;
pub mod vfs;
pub mod viewer;
pub use vfs::archive as archives;
