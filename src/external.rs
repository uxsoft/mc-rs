//! Direct launching of the external editor.
use crate::terminal;
use anyhow::{Result, bail};
use std::{path::Path, process::Command};

pub fn edit(path: &Path, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
    anyhow::ensure!(
        std::fs::metadata(path)?.is_file(),
        "Only regular files can be edited"
    );
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| if cfg!(windows) { "notepad" } else { "vi" }.into());
    let args = shell_words::split(&editor)?;
    let Some((program, args)) = args.split_first() else {
        bail!("Empty editor command");
    };
    terminal::leave();
    let status = Command::new(program).args(args).arg(path).status();
    *terminal = terminal::enter()?;
    terminal.clear()?;
    let status = status?;
    anyhow::ensure!(status.success(), "External program exited with {status}");
    Ok(())
}
