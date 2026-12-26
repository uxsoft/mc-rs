use anyhow::Result;
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
};
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "mc-rs — dual-panel file manager\nUsage: mc-rs [LEFT_DIRECTORY] [RIGHT_DIRECTORY]\nF1 help · F3 viewer · F4 editor · F5 copy · F6 move · F7 mkdir · F8 delete · F9 menu · F10 quit\nRemote URLs: ftp://, sftp://, ssh:// (SSH helper requires Python 3).\nArchives: ZIP, RAR, tar, 7z, gzip (read-only). Links inside archives are listed but not extracted."
        );
        return Ok(());
    }
    if args.iter().any(|a| a == "--version") {
        println!("mc-rs {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    anyhow::ensure!(
        args.len() <= 2,
        "Usage: mc-rs [LEFT_DIRECTORY] [RIGHT_DIRECTORY]"
    );
    anyhow::ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "mc-rs requires an interactive terminal (try --help)"
    );
    let cwd = std::env::current_dir()?;
    let path = |i| -> Result<PathBuf> {
        let p = args
            .get(i)
            .map(PathBuf::from)
            .unwrap_or_else(|| cwd.clone());
        if p.to_str().is_some_and(mc::vfs::remote::is_url) {
            return Ok(cwd.clone());
        }
        let p = std::fs::canonicalize(p)?;
        anyhow::ensure!(p.is_dir(), "Expected directory: {}", p.display());
        Ok(p)
    };
    ctrlc::set_handler(|| {})?; // Let foreground children handle Ctrl+C without killing the TUI owner.
    let mut app = mc::app::App::new(path(0)?, path(1)?);
    for (panel, arg) in args.iter().enumerate() {
        if let Some(value) = arg.to_str().filter(|s| mc::vfs::remote::is_url(s)) {
            app.connect_url(value.into(), panel);
        }
    }
    mc::terminal::install_panic_hook();
    let mut terminal = mc::terminal::enter()?;
    let result = (|| {
        (app.image_picker, app.startup_keys) = mc::viewer::detect_terminal();
        let result = app.run(&mut terminal);
        mc::viewer::clear_graphics(&app.image_picker)?;
        result
    })();
    mc::terminal::leave();
    result
}
