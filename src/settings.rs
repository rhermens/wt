use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use glob::Pattern;
use log::info;
use mlua::{Lua, LuaSerdeExt};
use serde::Deserialize;

use crate::error::Error;
use crate::tmux::TmuxOptions;

pub struct SettingsRegister {
    pub lua: Lua,
    pub target_path: PathBuf,
    pub cli_args: Vec<String>,
    pub settings: Arc<Mutex<Settings>>,
}

#[derive(Debug, Default)]
pub struct Settings {
    pub copy: Vec<IoOperation>,
    pub link: Vec<IoOperation>,
    pub commands: Vec<String>,
    pub tmux: TmuxOptions,
    pub worktrees_directory: Option<PathBuf>,
}

pub trait Register {
    fn add<T>(settings: &Settings);
}

#[derive(Debug, Default, Deserialize)]
pub struct IoOperation {
    pub src: Option<PathBuf>,
    pub glob: Option<String>,
    pub glob_ignore: Option<String>,
}

impl IoOperation {
    fn src_into_pathbufs(&self) -> impl Iterator<Item = PathBuf> {
        self.src
            .as_ref()
            .map(|src| match src.is_absolute() {
                true => panic!("Src cannot be absolute"),
                false => src.into(),
            })
            .into_iter()
    }

    fn glob_into_pathbufs(&self, relative_to: &Path) -> impl Iterator<Item = PathBuf> {
        self.glob.as_ref().into_iter().flat_map(move |g| {
            let ignore_pattern = self
                .glob_ignore
                .as_ref()
                .map(|g| Pattern::new(&relative_to.join(g).display().to_string()).unwrap());

            glob::glob(&relative_to.join(g).display().to_string())
                .expect("Glob error")
                .filter_map(|g| g.ok())
                .filter(move |path| {
                    !ignore_pattern.iter().any(|p| {
                        let matched = p.matches_path(path);
                        if matched {
                            info!("Ignored path {}: pattern {}", path.display(), p,);
                        }

                        matched
                    })
                })
                .map(move |path| {
                    path.strip_prefix(relative_to)
                        .expect("Invalid glob path")
                        .into()
                })
        })
    }

    pub fn into_pathbufs(&self, relative_to: &Path) -> Vec<PathBuf> {
        self.src_into_pathbufs()
            .chain(self.glob_into_pathbufs(relative_to))
            .collect()
    }
}

impl SettingsRegister {
    pub fn new(target_path: PathBuf, cli_args: Vec<String>) -> Self {
        Self {
            lua: Lua::new(),
            cli_args,
            target_path,
            settings: Arc::new(Mutex::new(Settings::default())),
        }
    }

    pub fn settings(self) -> Settings {
        Arc::try_unwrap(self.settings)
            .expect("Reference error")
            .into_inner()
            .expect("Poison error")
    }

    fn register_api(&self) -> Result<(), mlua::Error> {
        let globals = self.lua.globals();

        let wt = self.lua.create_table()?;
        wt.set(
            "args",
            self.lua
                .create_table_from(self.cli_args.iter().map(|s| s.as_str()).enumerate())?,
        )?;
        wt.set(
            "worktree",
            self.lua
                .create_string(self.target_path.to_str().expect("No target"))?,
        )?;

        let s = Arc::clone(&self.settings);
        wt.set(
            "worktrees_directory",
            self.lua.create_function(move |_, op: mlua::Value| {
                s.lock().unwrap().worktrees_directory = shellexpand::full(&op.to_string()?)
                    .ok()
                    .map(|s| PathBuf::from(s.into_owned()));
                Ok(())
            })?,
        )?;

        let s = Arc::clone(&self.settings);
        wt.set(
            "copy",
            self.lua.create_function(move |lua, op: mlua::Value| {
                s.lock().unwrap().copy.push(lua.from_value(op)?);
                Ok(())
            })?,
        )?;

        let s = Arc::clone(&self.settings);
        wt.set(
            "link",
            self.lua.create_function(move |lua, op: mlua::Value| {
                s.lock().unwrap().link.push(lua.from_value(op)?);
                Ok(())
            })?,
        )?;

        let s = Arc::clone(&self.settings);
        wt.set(
            "command",
            self.lua.create_function(move |_, cmd: String| {
                s.lock().unwrap().commands.push(cmd);
                Ok(())
            })?,
        )?;

        wt.set(
            "tmux",
            TmuxOptions::create_lua_table(self.lua, self.settings)?,
        )?;

        globals.set("wt", wt)?;

        Ok(())
    }
}

impl Settings {
    pub fn new(main_path: &Path, target: &Path, args: &[String]) -> Result<Settings, Error> {
        let settings = Arc::new(Mutex::new(Self::default()));
        let lua = Lua::new();
        Self::register_api(&target.to_string_lossy(), &lua, &settings, args)
            .map_err(|e| Error::LuaError { source: e })?;

        for source in Self::config_sources(main_path)? {
            let script = std::fs::read_to_string(&source).map_err(|e| Error::IoError {
                path: source.clone(),
                source: e,
            })?;
            lua.load(&script)
                .set_name(source.display().to_string())
                .exec()
                .map_err(|e| Error::LuaError { source: e })?;
        }

        drop(lua);

        let settings = Arc::try_unwrap(settings)
            .expect("Reference error")
            .into_inner()
            .expect("Poison error");

        Ok(settings)
    }

    fn register_api(
        target: &str,
        lua: &Lua,
        settings: &Arc<Mutex<Settings>>,
        cli_args: &[String],
    ) -> Result<(), mlua::Error> {
        let globals = lua.globals();

        let wt = lua.create_table()?;
        wt.set(
            "args",
            lua.create_table_from(cli_args.iter().map(|s| s.as_str()).enumerate())?,
        )?;
        wt.set("worktree", lua.create_string(&target)?)?;

        let s = Arc::clone(settings);
        wt.set(
            "worktrees_directory",
            lua.create_function(move |_, op: mlua::Value| {
                s.lock().unwrap().worktrees_directory = shellexpand::full(&op.to_string()?)
                    .ok()
                    .map(|s| PathBuf::from(s.into_owned()));
                Ok(())
            })?,
        )?;

        let s = Arc::clone(settings);
        wt.set(
            "copy",
            lua.create_function(move |lua, op: mlua::Value| {
                s.lock().unwrap().copy.push(lua.from_value(op)?);
                Ok(())
            })?,
        )?;

        let s = Arc::clone(settings);
        wt.set(
            "link",
            lua.create_function(move |lua, op: mlua::Value| {
                s.lock().unwrap().link.push(lua.from_value(op)?);
                Ok(())
            })?,
        )?;

        let s = Arc::clone(settings);
        wt.set(
            "command",
            lua.create_function(move |_, cmd: String| {
                s.lock().unwrap().commands.push(cmd);
                Ok(())
            })?,
        )?;

        wt.set("tmux", TmuxOptions::create_lua_table(lua, settings)?)?;

        globals.set("wt", wt)?;

        Ok(())
    }

    fn config_sources(main_path: &Path) -> Result<Vec<PathBuf>, Error> {
        let mut sources = Vec::new();

        if !cfg!(debug_assertions)
            && let Some(home) = std::env::home_dir()
        {
            let global = home.join(".config/wt/config.lua");
            if global.exists() {
                sources.push(global);
            }
        }

        let local = main_path.join(".wt.lua");
        if local.exists() {
            sources.push(local);
        }

        if cfg!(debug_assertions) {
            let debug = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/config.lua");
            if debug.exists() {
                info!("Adding config from {}", env!("CARGO_MANIFEST_DIR"));
                sources.push(debug);
            }
        }

        Ok(sources)
    }
}
