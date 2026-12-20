//! Lua plugins (via mlua): `*.lua` files in the config dir's `plugins`
//! folder can add palette commands and previewers for file extensions.
//!
//! ```lua
//! ferrite.command { id = "hello", title = "Say hello",
//!   run = function(ctx) return "Hello from " .. ctx.dir end }
//! ferrite.previewer { name = "Table", extensions = { "csv" },
//!   preview = function(path, text) return { "line 1", "line 2" } end }
//! ```
//!
//! Lua runs on one dedicated thread that owns the interpreter. The UI and
//! the preview workers send it requests over channels and never wait on it
//! from the UI thread. A script that runs longer than [`TIME_LIMIT`] is
//! stopped.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use mlua::{Function, HookTriggers, Lua, RegistryKey, Table, Value, VmState};

/// Longest a plugin call may run.
pub const TIME_LIMIT: Duration = Duration::from_secs(2);
/// How much of a file a previewer gets as `text`.
pub const PREVIEW_BYTES: usize = 256 * 1024;

/// A palette command added by a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCommand {
    pub id: String,
    pub title: String,
}

/// What a command asks the app to do when it finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Nothing,
    Toast(String),
    Navigate(PathBuf),
}

/// What a command gets as `ctx`.
#[derive(Clone, Debug, Default)]
pub struct CommandContext {
    pub dir: PathBuf,
    pub selected: Vec<PathBuf>,
}

/// A plugin preview: plain lines, shown in the preview pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginPreview {
    /// The previewer's name, shown as the file kind.
    pub name: String,
    pub lines: Vec<String>,
}

/// What the plugins loaded: their commands, previewed extensions and any
/// errors (a broken plugin does not stop the others).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    pub plugins: Vec<String>,
    pub commands: Vec<PluginCommand>,
    pub extensions: Vec<String>,
    pub errors: Vec<String>,
}

/// Messages from the plugin thread to the UI.
#[derive(Debug)]
pub enum HostEvent {
    Loaded(Catalog),
    Ran {
        id: String,
        result: Result<Reply, String>,
    },
}

enum Request {
    Load,
    Run {
        id: String,
        ctx: CommandContext,
    },
    Preview {
        path: PathBuf,
        text: String,
        reply: Sender<Result<Option<PluginPreview>, String>>,
    },
}

/// The UI's handle on the plugin thread.
pub struct PluginHost {
    tx: Sender<Request>,
    rx: Receiver<HostEvent>,
    extensions: Arc<RwLock<HashSet<String>>>,
}

impl PluginHost {
    /// Starts the plugin thread and loads `dir/*.lua`. `waker` runs when an
    /// event is ready.
    pub fn start(dir: PathBuf, waker: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, requests) = crossbeam_channel::unbounded();
        let (events, rx) = crossbeam_channel::unbounded();
        let extensions = Arc::new(RwLock::new(HashSet::new()));
        let shared = Arc::clone(&extensions);
        let spawned = std::thread::Builder::new()
            .name("ferrite-plugins".into())
            .spawn(move || run_thread(&dir, &requests, &events, &shared, &waker));
        if let Err(err) = spawned {
            log::warn!("could not start plugins: {err}");
        }
        let _ = tx.send(Request::Load);
        Self { tx, rx, extensions }
    }

    /// Loads every plugin again (after a plugin file changed).
    pub fn reload(&self) {
        let _ = self.tx.send(Request::Load);
    }

    /// Runs a plugin command; the result arrives as [`HostEvent::Ran`].
    pub fn run(&self, id: &str, ctx: CommandContext) {
        let _ = self.tx.send(Request::Run {
            id: id.to_owned(),
            ctx,
        });
    }

    pub fn try_recv(&self) -> Option<HostEvent> {
        self.rx.try_recv().ok()
    }

    /// For tests and tools, never the UI.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<HostEvent> {
        self.rx.recv_timeout(timeout).ok()
    }

    /// A handle preview workers use to ask plugins for previews.
    pub fn previewer(&self) -> Previewer {
        Previewer {
            tx: self.tx.clone(),
            extensions: Arc::clone(&self.extensions),
        }
    }
}

/// Preview access for worker threads (blocking, with a time limit).
#[derive(Clone)]
pub struct Previewer {
    tx: Sender<Request>,
    extensions: Arc<RwLock<HashSet<String>>>,
}

impl Previewer {
    /// Whether some plugin previews files like `path`.
    pub fn handles(&self, path: &Path) -> bool {
        let Some(ext) = extension(path) else {
            return false;
        };
        self.extensions
            .read()
            .map(|set| set.contains(&ext))
            .unwrap_or(false)
    }

    /// Reads the start of `path` and asks the plugin for a preview. Call on
    /// a worker thread. `None` means the plugin declined or is gone.
    pub fn preview(&self, path: &Path) -> Option<Result<PluginPreview, String>> {
        let text = read_start(path, PREVIEW_BYTES).ok()?;
        let (reply, answer) = crossbeam_channel::bounded(1);
        self.tx
            .send(Request::Preview {
                path: path.to_path_buf(),
                text,
                reply,
            })
            .ok()?;
        match answer.recv_timeout(TIME_LIMIT + Duration::from_secs(1)) {
            Ok(Ok(Some(preview))) => Some(Ok(preview)),
            Ok(Ok(None)) => None,
            Ok(Err(err)) => Some(Err(err)),
            Err(_) => Some(Err("the plugin did not answer in time".to_owned())),
        }
    }
}

fn extension(path: &Path) -> Option<String> {
    path.extension().map(|e| e.to_string_lossy().to_lowercase())
}

fn read_start(path: &Path, max: usize) -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max as u64)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

// ---------------------------------------------------------------------------
// The plugin thread
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Registry {
    /// The file being loaded (for error messages and default names).
    current: String,
    commands: Vec<(PluginCommand, RegistryKey)>,
    previewers: Vec<(String, Vec<String>, RegistryKey)>,
    errors: Vec<String>,
}

struct Loaded {
    lua: Lua,
    registry: Rc<RefCell<Registry>>,
    deadline: Rc<Cell<Instant>>,
}

fn run_thread(
    dir: &Path,
    requests: &Receiver<Request>,
    events: &Sender<HostEvent>,
    extensions: &RwLock<HashSet<String>>,
    waker: &(dyn Fn() + Send + Sync),
) {
    let mut state: Option<Loaded> = None;
    let send = |event: HostEvent| {
        if events.send(event).is_ok() {
            waker();
        }
    };
    for request in requests {
        match request {
            Request::Load => {
                let (loaded, catalog) = load(dir);
                if let Ok(mut set) = extensions.write() {
                    *set = catalog.extensions.iter().cloned().collect();
                }
                state = Some(loaded);
                send(HostEvent::Loaded(catalog));
            }
            Request::Run { id, ctx } => {
                let result = match &state {
                    Some(s) => guarded(|| run_command(s, &id, &ctx)),
                    None => Err("plugins are not loaded".to_owned()),
                };
                if result.as_ref().is_err_and(|e| e.starts_with(CRASHED)) {
                    // The interpreter may be half-way through something:
                    // start a fresh one on the next reload.
                    state = None;
                }
                send(HostEvent::Ran { id, result });
            }
            Request::Preview { path, text, reply } => {
                let result = match &state {
                    Some(s) => guarded(|| preview(s, &path, &text)),
                    None => Ok(None),
                };
                if result.as_ref().is_err_and(|e| e.starts_with(CRASHED)) {
                    state = None;
                }
                let _ = reply.send(result);
            }
        }
    }
}

/// Start of the error a call gets when the host panicked while running it.
const CRASHED: &str = "the plugin host crashed";

/// Runs `f`, turning a panic (a bug in the host or in mlua) into an error
/// for this one call instead of ending the plugin thread.
fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|payload| {
        let message = ferrite_core::logging::panic_message(&*payload);
        log::error!("{CRASHED}: {message}");
        Err(format!(
            "{CRASHED} ({message}); reload plugins to try again"
        ))
    })
}

/// A fresh interpreter with the `ferrite` API, then every plugin in `dir`.
fn load(dir: &Path) -> (Loaded, Catalog) {
    let lua = Lua::new();
    let registry = Rc::new(RefCell::new(Registry::default()));
    let deadline = Rc::new(Cell::new(Instant::now() + TIME_LIMIT));
    let mut catalog = Catalog::default();
    if let Err(err) = install_api(&lua, &registry, &deadline) {
        catalog.errors.push(format!("plugin API: {err}"));
    }

    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|read| {
            read.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "lua"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    for file in files {
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        registry.borrow_mut().current = name.clone();
        let result = std::fs::read_to_string(&file)
            .map_err(|e| e.to_string())
            .and_then(|source| {
                deadline.set(Instant::now() + TIME_LIMIT);
                lua.load(source.as_str())
                    .set_name(format!("@{name}"))
                    .exec()
                    .map_err(|e| e.to_string())
            });
        match result {
            Ok(()) => catalog.plugins.push(name),
            Err(err) => catalog.errors.push(format!("{name}: {err}")),
        }
    }

    let reg = registry.borrow();
    catalog.errors.extend(reg.errors.iter().cloned());
    catalog.commands = reg.commands.iter().map(|(c, _)| c.clone()).collect();
    let mut exts: Vec<String> = reg
        .previewers
        .iter()
        .flat_map(|(_, exts, _)| exts.iter().cloned())
        .collect();
    exts.sort();
    exts.dedup();
    catalog.extensions = exts;
    drop(reg);
    (
        Loaded {
            lua,
            registry,
            deadline,
        },
        catalog,
    )
}

fn install_api(
    lua: &Lua,
    registry: &Rc<RefCell<Registry>>,
    deadline: &Rc<Cell<Instant>>,
) -> mlua::Result<()> {
    let api = lua.create_table()?;
    api.set("version", env!("CARGO_PKG_VERSION"))?;

    let reg = Rc::clone(registry);
    api.set(
        "command",
        lua.create_function(move |lua, spec: Table| {
            let id: String = spec.get("id")?;
            let title: String = spec.get("title")?;
            let run: Function = spec.get("run")?;
            let mut reg = reg.borrow_mut();
            if reg.commands.iter().any(|(c, _)| c.id == id) {
                let msg = format!("{}: command `{id}` is already defined", reg.current);
                reg.errors.push(msg);
                return Ok(());
            }
            let key = lua.create_registry_value(run)?;
            reg.commands.push((PluginCommand { id, title }, key));
            Ok(())
        })?,
    )?;

    let reg = Rc::clone(registry);
    api.set(
        "previewer",
        lua.create_function(move |lua, spec: Table| {
            let extensions: Vec<String> = spec.get("extensions")?;
            let preview: Function = spec.get("preview")?;
            let mut reg = reg.borrow_mut();
            let name: String = spec
                .get::<Option<String>>("name")?
                .unwrap_or_else(|| reg.current.trim_end_matches(".lua").to_owned());
            let exts = extensions
                .iter()
                .map(|e| e.trim_start_matches('.').to_lowercase())
                .collect();
            let key = lua.create_registry_value(preview)?;
            reg.previewers.push((name, exts, key));
            Ok(())
        })?,
    )?;
    lua.globals().set("ferrite", api)?;

    // Stop scripts that run too long (an endless loop must not hang
    // previews or commands forever).
    let deadline = Rc::clone(deadline);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(10_000),
        move |_, _| {
            if Instant::now() > deadline.get() {
                Err(mlua::Error::runtime(format!(
                    "stopped after {} s",
                    TIME_LIMIT.as_secs()
                )))
            } else {
                Ok(VmState::Continue)
            }
        },
    )
}

fn run_command(state: &Loaded, id: &str, ctx: &CommandContext) -> Result<Reply, String> {
    let reg = state.registry.borrow();
    let (_, key) = reg
        .commands
        .iter()
        .find(|(c, _)| c.id == id)
        .ok_or_else(|| format!("no plugin command `{id}`"))?;
    let lua = &state.lua;
    let call = || -> mlua::Result<Value> {
        let func: Function = lua.registry_value(key)?;
        let table = lua.create_table()?;
        table.set("dir", ctx.dir.to_string_lossy().into_owned())?;
        let selected = lua.create_table()?;
        for (i, path) in ctx.selected.iter().enumerate() {
            selected.set(i + 1, path.to_string_lossy().into_owned())?;
        }
        table.set("selected", selected)?;
        state.deadline.set(Instant::now() + TIME_LIMIT);
        func.call::<Value>(table)
    };
    let value = call().map_err(|e| e.to_string())?;
    Ok(match value {
        Value::String(s) => Reply::Toast(s.to_string_lossy()),
        Value::Table(t) => {
            if let Ok(Some(dir)) = t.get::<Option<String>>("navigate") {
                Reply::Navigate(PathBuf::from(dir))
            } else if let Ok(Some(text)) = t.get::<Option<String>>("toast") {
                Reply::Toast(text)
            } else {
                Reply::Nothing
            }
        }
        _ => Reply::Nothing,
    })
}

fn preview(state: &Loaded, path: &Path, text: &str) -> Result<Option<PluginPreview>, String> {
    let Some(ext) = extension(path) else {
        return Ok(None);
    };
    let reg = state.registry.borrow();
    let Some((name, _, key)) = reg
        .previewers
        .iter()
        .find(|(_, exts, _)| exts.contains(&ext))
    else {
        return Ok(None);
    };
    let lua = &state.lua;
    let call = || -> mlua::Result<Value> {
        let func: Function = lua.registry_value(key)?;
        state.deadline.set(Instant::now() + TIME_LIMIT);
        func.call::<Value>((path.to_string_lossy().into_owned(), text))
    };
    let lines = match call().map_err(|e| e.to_string())? {
        Value::Table(t) => t
            .sequence_values::<String>()
            .collect::<mlua::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?,
        Value::String(s) => s.to_string_lossy().lines().map(str::to_owned).collect(),
        _ => return Ok(None),
    };
    Ok(Some(PluginPreview {
        name: name.clone(),
        lines,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_in_a_call_becomes_that_call_s_error() {
        let result: Result<(), String> = guarded(|| panic!("mlua bug"));
        let err = result.unwrap_err();
        assert!(
            err.starts_with(CRASHED) && err.contains("mlua bug"),
            "{err}"
        );
        assert_eq!(guarded(|| Ok::<_, String>(5)), Ok(5));
    }

    fn host_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PluginHost, Catalog) {
        let tmp = tempfile::tempdir().unwrap();
        for (name, source) in files {
            std::fs::write(tmp.path().join(name), source).unwrap();
        }
        let host = PluginHost::start(tmp.path().to_path_buf(), || {});
        let Some(HostEvent::Loaded(catalog)) = host.recv_timeout(Duration::from_secs(10)) else {
            panic!("plugins did not load");
        };
        (tmp, host, catalog)
    }

    const EXAMPLE: &str = r#"
        ferrite.command { id = "greet", title = "Greet",
          run = function(ctx) return "hi " .. #ctx.selected .. " in " .. ctx.dir end }
        ferrite.command { id = "jump", title = "Jump",
          run = function(ctx) return { navigate = ctx.dir .. "/sub" } end }
        ferrite.previewer { name = "Upper", extensions = { ".TXT2" },
          preview = function(path, text) return { text:upper(), "end" } end }
    "#;

    #[test]
    fn loads_commands_and_previewers_and_reports_errors() {
        let (tmp, host, catalog) = host_with(&[
            ("a.lua", EXAMPLE),
            ("b.lua", "this is not lua"),
            (
                "c.lua",
                "ferrite.command { id = 'greet', title = 'Again', run = print }",
            ),
        ]);
        assert_eq!(catalog.plugins, ["a.lua", "c.lua"]);
        let ids: Vec<_> = catalog.commands.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["greet", "jump"]);
        assert_eq!(catalog.extensions, ["txt2"]);
        assert_eq!(catalog.errors.len(), 2, "{:?}", catalog.errors);

        host.run(
            "greet",
            CommandContext {
                dir: PathBuf::from("/x"),
                selected: vec![PathBuf::from("/x/a"), PathBuf::from("/x/b")],
            },
        );
        let Some(HostEvent::Ran { result, .. }) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!()
        };
        assert_eq!(result.unwrap(), Reply::Toast("hi 2 in /x".into()));
        host.run(
            "jump",
            CommandContext {
                dir: PathBuf::from("/x"),
                selected: vec![],
            },
        );
        let Some(HostEvent::Ran { result, .. }) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!()
        };
        assert_eq!(result.unwrap(), Reply::Navigate(PathBuf::from("/x/sub")));

        let file = tmp.path().join("note.TXT2");
        std::fs::write(&file, "abc").unwrap();
        let previewer = host.previewer();
        assert!(previewer.handles(&file));
        assert!(!previewer.handles(&tmp.path().join("x.txt")));
        let preview = previewer.preview(&file).unwrap().unwrap();
        assert_eq!(preview.name, "Upper");
        assert_eq!(preview.lines, ["ABC", "end"]);
    }

    #[test]
    fn endless_loops_are_stopped() {
        let (_tmp, host, catalog) = host_with(&[(
            "slow.lua",
            "ferrite.command { id = 'spin', title = 'Spin', run = function() while true do end end }",
        )]);
        assert!(catalog.errors.is_empty());
        let start = Instant::now();
        host.run("spin", CommandContext::default());
        let Some(HostEvent::Ran { result, .. }) = host.recv_timeout(Duration::from_secs(10)) else {
            panic!()
        };
        assert!(result.unwrap_err().contains("stopped"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_bundled_example_plugin_works() {
        let source = include_str!("../../../assets/plugins/example.lua");
        let (tmp, host, catalog) = host_with(&[("example.lua", source)]);
        assert!(catalog.errors.is_empty(), "{:?}", catalog.errors);
        assert!(catalog.extensions.contains(&"csv".to_owned()));
        let csv = tmp.path().join("t.csv");
        std::fs::write(&csv, "name,size\nalpha,1\nbeta,22\n").unwrap();
        let preview = host.previewer().preview(&csv).unwrap().unwrap();
        assert_eq!(preview.lines.len(), 4, "{:?}", preview.lines);
        assert!(preview.lines[0].starts_with("name "));

        std::fs::write(tmp.path().join("two.txt"), "a\nb\n").unwrap();
        host.run(
            "count_lines",
            CommandContext {
                dir: tmp.path().to_path_buf(),
                selected: vec![tmp.path().join("two.txt"), csv],
            },
        );
        let Some(HostEvent::Ran { result, .. }) = host.recv_timeout(Duration::from_secs(5)) else {
            panic!()
        };
        assert_eq!(result.unwrap(), Reply::Toast("5 lines in 2 files".into()));
    }
}
