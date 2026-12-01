use std::process::ExitCode;

use clap::Parser;
use log::error;
use wt::{cli::Args, git::WorktreeContext, settings::SettingsRegister, tmux::SpawnsSessions};

fn main() -> ExitCode {
    env_logger::Builder::from_default_env()
        .filter(None, log::LevelFilter::Info)
        .init();
    let args = Args::parse();

    let cwd = args
        .cwd
        .or_else(|| std::env::current_dir().ok())
        .expect("Unable to read cwd");

    let settings = match SettingsRegister::new(&cwd, &args.path, args.args).load() {
        Ok(settings) => settings,
        Err(e) => {
            error!("{}", e);
            return ExitCode::FAILURE;
        }
    };
    let worktree = match WorktreeContext::try_new(&cwd, &args.path, settings) {
        Ok(wt) => wt,
        Err(wt::error::Error::LuaError { source }) => {
            error!("{}", source);
            return ExitCode::FAILURE;
        }
        Err(e) => {
            error!("Failed to open worktree: {:?}", e);
            return ExitCode::FAILURE;
        }
    };

    for e in worktree
        .copy_sources()
        .into_iter()
        .chain(worktree.link_sources())
        .chain(worktree.spawn_commands())
        .chain(worktree.spawn_tmux_session())
    {
        error!("{}", e);
    }

    ExitCode::SUCCESS
}
