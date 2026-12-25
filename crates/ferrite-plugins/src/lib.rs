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
//!
//! Plugins get Lua's `string`, `table`, `math` and `utf8` libraries, not
//! `io` or `os`: files go through `ferrite.fs` (bounded reads) and programs
//! through `ferrite.run` (no console window, killed at the time limit). If
//! a call still hangs (a read from a dead network share), a watchdog gives
//! up on that interpreter, starts a fresh one without the plugin that hung
//! and reports [`HostEvent::Hung`].

mod sandbox;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use mlua::{Function, HookTriggers, Lua, LuaOptions, RegistryKey, StdLib, Table, Value, VmState};

/// Longest a plugin call may run.
pub const TIME_LIMIT: Duration = Duration::from_secs(2);
/// A call still running this long is stuck outside Lua: the host is
/// replaced.
pub const HANG_LIMIT: Duration = Duration::from_secs(5);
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
    /// A plugin call hung: the plugin is turned off until its file changes,
    /// and the others were loaded again in a fresh interpreter.
    Hung {
        plugin: String,
        what: String,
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

/// What the plugin thread is running, and since when.
#[derive(Clone, Debug)]
struct Busy {
    since: Instant,
    plugin: String,
    what: String,
}

type BusySlot = Arc<Mutex<Option<Busy>>>;

/// One plugin thread: where to send it requests, and what it is doing.
struct Worker {
    tx: Sender<Request>,
    busy: BusySlot,
}

/// State the host, its previewers and the watchdog share.
struct Shared {
    dir: PathBuf,
    events: Sender<HostEvent>,
    extensions: Arc<RwLock<HashSet<String>>>,
    waker: Arc<dyn Fn() + Send + Sync>,
    /// Plugins that hung, left out until their files change.
    disabled: Arc<Mutex<HashSet<String>>>,
    worker: Mutex<Worker>,
    stopped: AtomicBool,
}

impl Shared {
    fn send(&self, request: Request) {
        if let Ok(worker) = self.worker.lock() {
            let _ = worker.tx.send(request);
        }
    }

    /// Replaces a stuck plugin thread with a fresh one, if it is stuck.
    fn check_hung(&self, limit: Duration) {
        let Ok(mut worker) = self.worker.lock() else {
            return;
        };
        let busy = worker.busy.lock().ok().and_then(|b| b.clone());
        let Some(busy) = busy.filter(|b| b.since.elapsed() >= limit) else {
            return;
        };
        log::warn!("plugin {} hung in {}", busy.plugin, busy.what);
        if let Ok(mut disabled) = self.disabled.lock() {
            disabled.insert(busy.plugin.clone());
        }
        // The stuck thread is left behind; it ends when its call returns.
        *worker = spawn_worker(self);
        let _ = worker.tx.send(Request::Load);
        drop(worker);
        if self
            .events
            .send(HostEvent::Hung {
                plugin: busy.plugin,
                what: busy.what,
            })
            .is_ok()
        {
            (self.waker)();
        }
    }
}

fn spawn_worker(shared: &Shared) -> Worker {
    let (tx, requests) = crossbeam_channel::unbounded();
    let busy = BusySlot::default();
    let thread = Thread {
        dir: shared.dir.clone(),
        events: shared.events.clone(),
        extensions: Arc::clone(&shared.extensions),
        waker: Arc::clone(&shared.waker),
        disabled: Arc::clone(&shared.disabled),
        busy: Arc::clone(&busy),
    };
    let spawned = std::thread::Builder::new()
        .name("ferrite-plugins".into())
        .spawn(move || thread.run(&requests));
    if let Err(err) = spawned {
        log::warn!("could not start plugins: {err}");
    }
    Worker { tx, busy }
}

/// The UI's handle on the plugin thread.
pub struct PluginHost {
    shared: Arc<Shared>,
    rx: Receiver<HostEvent>,
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
    }
}

impl PluginHost {
    /// Starts the plugin thread and loads `dir/*.lua`. `waker` runs when an
    /// event is ready.
    pub fn start(dir: PathBuf, waker: impl Fn() + Send + Sync + 'static) -> Self {
        Self::start_with(dir, waker, HANG_LIMIT)
    }

    fn start_with(dir: PathBuf, waker: impl Fn() + Send + Sync + 'static, hang: Duration) -> Self {
        let (events, rx) = crossbeam_channel::unbounded();
        let (placeholder, _) = crossbeam_channel::unbounded();
        let shared = Arc::new(Shared {
            dir,
            events,
            extensions: Arc::default(),
            waker: Arc::new(waker),
            disabled: Arc::default(),
            worker: Mutex::new(Worker {
                tx: placeholder,
                busy: BusySlot::default(),
            }),
            stopped: AtomicBool::new(false),
        });
        let worker = spawn_worker(&shared);
        let _ = worker.tx.send(Request::Load);
        if let Ok(mut slot) = shared.worker.lock() {
            *slot = worker;
        }
        let watched = Arc::downgrade(&shared);
        let spawned = std::thread::Builder::new()
            .name("ferrite-plugins-watch".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                    let Some(shared) = watched.upgrade() else {
                        return;
                    };
                    if shared.stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    shared.check_hung(hang);
                }
            });
        if let Err(err) = spawned {
            log::warn!("could not start the plugin watchdog: {err}");
        }
        Self { shared, rx }
    }

    /// Loads every plugin again (after a plugin file changed), including
    /// any that hung before.
    pub fn reload(&self) {
        if let Ok(mut disabled) = self.shared.disabled.lock() {
            disabled.clear();
        }
        self.shared.send(Request::Load);
    }

    /// Runs a plugin command; the result arrives as [`HostEvent::Ran`].
    pub fn run(&self, id: &str, ctx: CommandContext) {
        self.shared.send(Request::Run {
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
            shared: Arc::clone(&self.shared),
        }
    }
}

/// Preview access for worker threads (blocking, with a time limit).
#[derive(Clone)]
pub struct Previewer {
    shared: Arc<Shared>,
}

impl Previewer {
    /// Whether some plugin previews files like `path`.
    pub fn handles(&self, path: &Path) -> bool {
        let Some(ext) = extension(path) else {
            return false;
        };
        self.shared
            .extensions
            .read()
            .map(|set| set.contains(&ext))
            .unwrap_or(false)
    }

    /// Reads the start of `path` and asks the plugin for a preview. Call on
    /// a worker thread. `None` means the plugin declined or is gone.
    pub fn preview(&self, path: &Path) -> Option<Result<PluginPreview, String>> {
        let text = read_start(path, PREVIEW_BYTES).ok()?;
        let (reply, answer) = crossbeam_channel::bounded(1);
        self.shared.send(Request::Preview {
            path: path.to_path_buf(),
            text,
            reply,
        });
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
    /// Commands with the file that defined them.
    commands: Vec<(PluginCommand, String, RegistryKey)>,
    /// Previewers: name, extensions, file, function.
    previewers: Vec<(String, Vec<String>, String, RegistryKey)>,
    errors: Vec<String>,
}

struct Loaded {
    lua: Lua,
    registry: Rc<RefCell<Registry>>,
    deadline: Rc<Cell<Instant>>,
}

/// What one plugin thread needs.
struct Thread {
    dir: PathBuf,
    events: Sender<HostEvent>,
    extensions: Arc<RwLock<HashSet<String>>>,
    waker: Arc<dyn Fn() + Send + Sync>,
    disabled: Arc<Mutex<HashSet<String>>>,
    busy: BusySlot,
}

impl Thread {
    fn run(self, requests: &Receiver<Request>) {
        run_thread(&self, requests);
    }

    fn send(&self, event: HostEvent) {
        if self.events.send(event).is_ok() {
            (self.waker)();
        }
    }
}

/// Marks the plugin thread busy with `what` in `plugin` until dropped.
struct BusyGuard<'a>(&'a BusySlot);

impl<'a> BusyGuard<'a> {
    fn new(slot: &'a BusySlot, plugin: &str, what: String) -> Self {
        if let Ok(mut busy) = slot.lock() {
            *busy = Some(Busy {
                since: Instant::now(),
                plugin: plugin.to_owned(),
                what,
            });
        }
        Self(slot)
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut busy) = self.0.lock() {
            *busy = None;
        }
    }
}

fn run_thread(thread: &Thread, requests: &Receiver<Request>) {
    let mut state: Option<Loaded> = None;
    for request in requests {
        match request {
            Request::Load => {
                let disabled = thread
                    .disabled
                    .lock()
                    .map(|d| d.clone())
                    .unwrap_or_default();
                let (loaded, catalog) = load(&thread.dir, &disabled, &thread.busy);
                if let Ok(mut set) = thread.extensions.write() {
                    *set = catalog.extensions.iter().cloned().collect();
                }
                state = Some(loaded);
                thread.send(HostEvent::Loaded(catalog));
            }
            Request::Run { id, ctx } => {
                let result = match &state {
                    Some(s) => guarded(|| run_command(s, &id, &ctx, &thread.busy)),
                    None => Err("plugins are not loaded".to_owned()),
                };
                if result.as_ref().is_err_and(|e| e.starts_with(CRASHED)) {
                    // The interpreter may be half-way through something:
                    // start a fresh one on the next reload.
                    state = None;
                }
                thread.send(HostEvent::Ran { id, result });
            }
            Request::Preview { path, text, reply } => {
                let result = match &state {
                    Some(s) => guarded(|| preview(s, &path, &text, &thread.busy)),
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

/// Lua's libraries plugins get (`base` is always there).
fn plugin_libs() -> StdLib {
    StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE
}

/// A fresh interpreter with the `ferrite` API, then every plugin in `dir`
/// but the `disabled` ones.
fn load(dir: &Path, disabled: &HashSet<String>, busy: &BusySlot) -> (Loaded, Catalog) {
    let lua = Lua::new_with(plugin_libs(), LuaOptions::default()).unwrap_or_else(|err| {
        log::warn!("could not create a restricted Lua state: {err}");
        Lua::new_with(StdLib::NONE, LuaOptions::default()).expect("a bare Lua state")
    });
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
        if disabled.contains(&name) {
            catalog.errors.push(format!(
                "{name} was turned off because it hung; save it to try again"
            ));
            continue;
        }
        registry.borrow_mut().current = name.clone();
        let _busy = BusyGuard::new(busy, &name, "loading".to_owned());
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
    catalog.commands = reg.commands.iter().map(|(c, _, _)| c.clone()).collect();
    let mut exts: Vec<String> = reg
        .previewers
        .iter()
        .flat_map(|(_, exts, _, _)| exts.iter().cloned())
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
            if reg.commands.iter().any(|(c, _, _)| c.id == id) {
                let msg = format!("{}: command `{id}` is already defined", reg.current);
                reg.errors.push(msg);
                return Ok(());
            }
            let key = lua.create_registry_value(run)?;
            let file = reg.current.clone();
            reg.commands.push((PluginCommand { id, title }, file, key));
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
            let file = reg.current.clone();
            reg.previewers.push((name, exts, file, key));
            Ok(())
        })?,
    )?;
    install_sandbox(lua, &api, deadline)?;
    lua.globals().set("ferrite", api)?;
    // They read files with no size limit; `ferrite.fs.read` replaces them.
    lua.globals().set("dofile", Value::Nil)?;
    lua.globals().set("loadfile", Value::Nil)?;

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

/// `ferrite.fs`, `ferrite.run`, `ferrite.env` and `ferrite.home`.
fn install_sandbox(lua: &Lua, api: &Table, deadline: &Rc<Cell<Instant>>) -> mlua::Result<()> {
    let fs = lua.create_table()?;
    fs.set(
        "read",
        lua.create_function(|_, (path, max): (String, Option<usize>)| {
            Ok(match sandbox::read(Path::new(&path), max) {
                Ok(text) => (Some(text), None),
                Err(err) => (None, Some(err.to_string())),
            })
        })?,
    )?;
    fs.set(
        "list",
        lua.create_function(|lua, path: String| {
            let entries = match sandbox::list(Path::new(&path)) {
                Ok(entries) => entries,
                Err(err) => return Ok((None, Some(err.to_string()))),
            };
            let out = lua.create_table()?;
            for (i, e) in entries.into_iter().enumerate() {
                let t = lua.create_table()?;
                t.set("name", e.name)?;
                t.set("dir", e.dir)?;
                t.set("size", e.size)?;
                out.set(i + 1, t)?;
            }
            Ok((Some(out), None))
        })?,
    )?;
    fs.set(
        "exists",
        lua.create_function(|_, path: String| Ok(Path::new(&path).exists()))?,
    )?;
    api.set("fs", fs)?;

    api.set(
        "env",
        lua.create_function(|_, name: String| Ok(std::env::var(name).ok()))?,
    )?;
    if let Some(home) = std::env::home_dir() {
        api.set("home", home.to_string_lossy().into_owned())?;
    }

    let deadline = Rc::clone(deadline);
    api.set(
        "run",
        lua.create_function(move |lua, spec: Table| {
            let cmd: String = spec
                .get::<Option<String>>("cmd")?
                .map_or_else(|| spec.get(1), Ok)?;
            let args: Vec<String> = spec.get::<Option<Vec<String>>>("args")?.unwrap_or_default();
            let cwd: Option<String> = spec.get("cwd")?;
            // Never past the call's own time limit.
            let left = deadline.get().saturating_duration_since(Instant::now());
            let limit = spec
                .get::<Option<f64>>("timeout")?
                .map_or(left, |s| Duration::from_secs_f64(s.max(0.0)).min(left));
            let out = sandbox::run(&cmd, &args, cwd.as_deref().map(Path::new), limit)
                .map_err(|e| mlua::Error::runtime(format!("could not run {cmd}: {e}")))?;
            let t = lua.create_table()?;
            t.set("code", out.code)?;
            t.set("stdout", out.stdout)?;
            t.set("stderr", out.stderr)?;
            t.set("timed_out", out.timed_out)?;
            Ok(t)
        })?,
    )
}

fn run_command(
    state: &Loaded,
    id: &str,
    ctx: &CommandContext,
    busy: &BusySlot,
) -> Result<Reply, String> {
    let reg = state.registry.borrow();
    let (_, file, key) = reg
        .commands
        .iter()
        .find(|(c, _, _)| c.id == id)
        .ok_or_else(|| format!("no plugin command `{id}`"))?;
    let _busy = BusyGuard::new(busy, file, format!("command `{id}`"));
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

fn preview(
    state: &Loaded,
    path: &Path,
    text: &str,
    busy: &BusySlot,
) -> Result<Option<PluginPreview>, String> {
    let Some(ext) = extension(path) else {
        return Ok(None);
    };
    let reg = state.registry.borrow();
    let Some((name, _, file, key)) = reg
        .previewers
        .iter()
        .find(|(_, exts, _, _)| exts.contains(&ext))
    else {
        return Ok(None);
    };
    let _busy = BusyGuard::new(busy, file, format!("previewer {name}"));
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

    fn ran(host: &PluginHost, id: &str) -> Result<Reply, String> {
        host.run(id, CommandContext::default());
        loop {
            match host.recv_timeout(Duration::from_secs(10)) {
                Some(HostEvent::Ran { result, .. }) => return result,
                Some(_) => {}
                None => panic!("no answer from {id}"),
            }
        }
    }

    #[test]
    fn plugins_get_no_io_or_os_but_the_ferrite_api() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("data.txt");
        std::fs::write(&file, "hello world").unwrap();
        let path = file.to_string_lossy().replace('\\', "\\\\");
        let dir = tmp.path().to_string_lossy().replace('\\', "\\\\");
        let source = format!(
            r#"
            ferrite.command {{ id = "libs", title = "Libs", run = function()
              return tostring(io) .. " " .. tostring(os) .. " " .. tostring(dofile)
            end }}
            ferrite.command {{ id = "read", title = "Read", run = function()
              local whole = ferrite.fs.read("{path}")
              local part = ferrite.fs.read("{path}", 5)
              local missing, err = ferrite.fs.read("{path}.nope")
              local list = ferrite.fs.list("{dir}")
              return whole .. "|" .. part .. "|" .. tostring(missing) .. "|"
                .. tostring(err ~= nil) .. "|" .. list[1].name .. "|"
                .. tostring(ferrite.fs.exists("{path}"))
            end }}
            ferrite.command {{ id = "run", title = "Run", run = function()
              local out
              if ferrite.env("OS") == "Windows_NT" then
                out = ferrite.run {{ cmd = "cmd", args = {{ "/C", "echo hi" }} }}
              else
                out = ferrite.run {{ cmd = "sh", args = {{ "-c", "echo hi" }} }}
              end
              return out.stdout:gsub("%s+$", "") .. " " .. tostring(out.code)
            end }}
            "#
        );
        let (_plugins, host, catalog) = host_with(&[("api.lua", &source)]);
        assert!(catalog.errors.is_empty(), "{:?}", catalog.errors);
        assert_eq!(ran(&host, "libs"), Ok(Reply::Toast("nil nil nil".into())));
        assert_eq!(
            ran(&host, "read"),
            Ok(Reply::Toast(
                "hello world|hello|nil|true|data.txt|true".into()
            ))
        );
        assert_eq!(ran(&host, "run"), Ok(Reply::Toast("hi 0".into())));
    }

    #[test]
    fn a_hung_plugin_is_turned_off_and_the_others_keep_working() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("stuck.lua"),
            "ferrite.command { id = 'stuck', title = 'Stuck', run = function() while true do end end }",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("fine.lua"),
            "ferrite.command { id = 'fine', title = 'Fine', run = function() return 'ok' end }",
        )
        .unwrap();
        // A hang limit below the 2 s Lua limit stands in for a call stuck
        // outside Lua.
        let host =
            PluginHost::start_with(tmp.path().to_path_buf(), || {}, Duration::from_millis(300));
        let Some(HostEvent::Loaded(_)) = host.recv_timeout(Duration::from_secs(10)) else {
            panic!("plugins did not load");
        };
        host.run("stuck", CommandContext::default());
        let Some(HostEvent::Hung { plugin, .. }) = host.recv_timeout(Duration::from_secs(10))
        else {
            panic!("no hang reported");
        };
        assert_eq!(plugin, "stuck.lua");
        let catalog = loop {
            match host.recv_timeout(Duration::from_secs(10)) {
                Some(HostEvent::Loaded(catalog)) => break catalog,
                Some(_) => {}
                None => panic!("no reload"),
            }
        };
        assert_eq!(catalog.plugins, ["fine.lua"]);
        assert!(
            catalog.errors[0].contains("stuck.lua"),
            "{:?}",
            catalog.errors
        );
        assert_eq!(ran(&host, "fine"), Ok(Reply::Toast("ok".into())));

        // Saving the plugin again (a reload) turns it back on.
        host.reload();
        let catalog = loop {
            match host.recv_timeout(Duration::from_secs(10)) {
                Some(HostEvent::Loaded(catalog)) => break catalog,
                Some(_) => {}
                None => panic!("no reload"),
            }
        };
        assert_eq!(catalog.plugins, ["fine.lua", "stuck.lua"]);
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
