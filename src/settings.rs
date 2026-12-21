use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use glob::Pattern;
use log::info;
use mlua::{Lua, LuaSerdeExt};
use serde::Deserialize;

use crate::error::Error;
use crate::tmux::TmuxOptions;

pub struct SettingsRegister<'a> {
    pub lua: Lua,
    pub source_path: &'a Path,
    pub target_path: &'a Path,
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

impl Settings {
    pub(crate) fn resolve_target_path(&self, source_path: &Path, target_path: &Path) -> PathBuf {
        source_path
            .join(self.worktrees_directory.as_deref().unwrap_or(Path::new("")))
            .join(target_path)
    }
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

impl<'a> SettingsRegister<'a> {
    pub fn new(source_path: &'a Path, target_path: &'a Path, cli_args: Vec<String>) -> Self {
        Self {
            lua: Lua::new(),
            cli_args,
            source_path,
            target_path,
            settings: Arc::new(Mutex::new(Settings::default())),
        }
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
            "source",
            self.lua.create_string(
                self.source_path
                    .file_name()
                    .expect("No source")
                    .to_str()
                    .expect("No source"),
            )?,
        )?;
        let worktree_path = self
            .settings
            .lock()
            .unwrap()
            .resolve_target_path(self.source_path, self.target_path);
        wt.set(
            "worktree",
            self.lua
                .create_string(worktree_path.as_os_str().as_encoded_bytes())?,
        )?;

        let s = Arc::clone(&self.settings);
        let source_path = self.source_path.to_path_buf();
        let target_path = self.target_path.to_path_buf();
        wt.set(
            "worktrees_directory",
            self.lua.create_function(move |lua, op: mlua::Value| {
                let directory = shellexpand::full(&op.to_string()?)
                    .ok()
                    .map(|s| PathBuf::from(s.into_owned()));
                let worktree_path = {
                    let mut settings = s.lock().unwrap();
                    settings.worktrees_directory = directory;
                    settings.resolve_target_path(&source_path, &target_path)
                };
                let wt: mlua::Table = lua.globals().get("wt")?;
                wt.set(
                    "worktree",
                    lua.create_string(worktree_path.as_os_str().as_encoded_bytes())?,
                )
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
            TmuxOptions::create_lua_table(&self.lua, &self.settings)?,
        )?;

        globals.set("wt", wt)?;

        Ok(())
    }

    fn config_sources(&self) -> Result<Vec<PathBuf>, Error> {
        let mut sources = Vec::new();

        if !cfg!(debug_assertions)
            && let Some(home) = std::env::home_dir()
        {
            let global = home.join(".config/wt/config.lua");
            if global.exists() {
                sources.push(global);
            }
        }

        let local = self.source_path.join(".wt.lua");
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

    pub fn load(self) -> Result<Settings, Error> {
        self.register_api()
            .map_err(|e| Error::LuaError { source: e })?;

        for source in self.config_sources()? {
            let script = std::fs::read_to_string(&source).map_err(|e| Error::IoError {
                path: source.clone(),
                source: e,
            })?;
            self.lua
                .load(&script)
                .set_name(source.display().to_string())
                .exec()
                .map_err(|e| Error::LuaError { source: e })?;
        }
        let SettingsRegister { lua, settings, .. } = self;
        drop(lua);

        let settings = Arc::try_unwrap(settings)
            .expect("Reference error")
            .into_inner()
            .expect("Poison error");
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lua_uses_the_configured_worktree_target() -> Result<(), Box<dyn std::error::Error>> {
        let source = std::env::current_dir()?.join("repo");
        let register = SettingsRegister::new(&source, Path::new("nested/topic"), vec![]);
        register.register_api()?;

        let wt: mlua::Table = register.lua.globals().get("wt")?;
        let default_path: String = wt.get("worktree")?;
        assert_eq!(Path::new(&default_path), source.join("nested/topic"));

        let configured_path: String = register
            .lua
            .load(
                r#"
                wt.worktrees_directory(".worktrees")
                return wt.worktree
                "#,
            )
            .eval()?;
        assert_eq!(
            Path::new(&configured_path),
            source.join(".worktrees/nested/topic")
        );
        Ok(())
    }
}
