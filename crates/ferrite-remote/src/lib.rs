//! Remote folders for Ferrite: SFTP servers and S3 buckets, implementing
//! [`ferrite_core::remote::Backend`].
//!
//! Secrets come from the ssh-agent, key files, the AWS environment and
//! credentials file, or the user; what the user types is kept in the
//! system's password store and never written to a file by Ferrite.

mod s3;
mod secrets;
mod sftp;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ferrite_core::remote::{Backend, Connector, Location, Question};
use ferrite_core::settings::RemoteSettings;

pub use secrets::{MemorySecrets, Secrets, SystemSecrets};

/// Where to look for keys and what to trust.
pub struct Env {
    /// `~/.ssh/known_hosts`.
    pub known_hosts: PathBuf,
    /// Private keys to try, e.g. `~/.ssh/id_ed25519`.
    pub key_files: Vec<PathBuf>,
    /// Ask a running ssh-agent.
    pub agent: bool,
    /// `~/.aws/credentials` and the `AWS_*` variables.
    pub aws_files: Option<PathBuf>,
    pub secrets: Box<dyn Secrets>,
}

impl Env {
    /// The user's own keys and settings.
    pub fn of_user() -> Option<Self> {
        let home = std::env::home_dir()?;
        let ssh = home.join(".ssh");
        Some(Self {
            known_hosts: ssh.join("known_hosts"),
            key_files: ["id_ed25519", "id_ecdsa", "id_rsa"]
                .map(|n| ssh.join(n))
                .to_vec(),
            agent: true,
            aws_files: Some(home.join(".aws")),
            secrets: Box::new(SystemSecrets),
        })
    }
}

#[derive(Default)]
struct State {
    questions: VecDeque<Question>,
    /// Typed by the user and not yet known to work, by server.
    offered: HashMap<String, String>,
    /// `(server, fingerprint)` pairs the user confirmed.
    trusted: HashSet<(String, String)>,
    settings: RemoteSettings,
}

/// What a connection attempt may use.
struct Context {
    env: Env,
    state: Mutex<State>,
}

impl Context {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts `question` to the user and returns the error to fail with.
    fn ask(&self, question: Question, why: &str) -> io::Error {
        let mut state = self.state();
        if !state.questions.contains(&question) {
            state.questions.push_back(question);
        }
        io::Error::new(io::ErrorKind::PermissionDenied, why.to_owned())
    }

    /// The secret for `server`, and whether the user just typed it.
    fn secret(&self, server: &str) -> Option<(String, bool)> {
        if let Some(typed) = self.state().offered.get(server) {
            return Some((typed.clone(), true));
        }
        self.env.secrets.get(server).map(|s| (s, false))
    }

    /// The typed secret works: remember it.
    fn accept(&self, server: &str) {
        let typed = self.state().offered.remove(server);
        if let Some(typed) = typed
            && let Err(err) = self.env.secrets.set(server, &typed)
        {
            log::warn!("could not save the password for {server}: {err}");
            // Good for this run at least.
            self.state().offered.insert(server.to_owned(), typed);
        }
    }

    fn reject(&self, server: &str) {
        self.state().offered.remove(server);
    }
}

type Slot = Arc<Mutex<Option<Connection>>>;

enum Connection {
    Sftp(Arc<sftp::Sftp>),
    S3(Arc<s3::S3>),
}

/// Opens connections and keeps one per server.
pub struct Remotes {
    context: Context,
    /// One slot per server, so connecting to a slow one blocks no other,
    /// and two folders of one server don't both ask for its password.
    open: Mutex<HashMap<String, Slot>>,
}

impl Remotes {
    pub fn new(env: Env) -> Self {
        Self {
            context: Context {
                env,
                state: Mutex::default(),
            },
            open: Mutex::default(),
        }
    }
}

impl Connector for Remotes {
    fn connect(&self, at: &Location) -> io::Result<Arc<dyn Backend>> {
        let slot = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(open.entry(at.root()).or_default())
        };
        let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        match &*slot {
            Some(Connection::Sftp(sftp)) if !sftp.is_closed() => return Ok(Arc::clone(sftp) as _),
            Some(Connection::S3(s3)) => return Ok(Arc::clone(s3) as _),
            _ => {}
        }
        if at.scheme == "s3" {
            let s3 = Arc::new(s3::S3::connect(at, &self.context)?);
            *slot = Some(Connection::S3(Arc::clone(&s3)));
            return Ok(s3);
        }
        let sftp = Arc::new(sftp::Sftp::connect(at, &self.context)?);
        *slot = Some(Connection::Sftp(Arc::clone(&sftp)));
        Ok(sftp)
    }

    fn question(&self) -> Option<Question> {
        self.context.state().questions.pop_front()
    }

    fn forget(&self, question: &Question) {
        let mut state = self.context.state();
        state.questions.retain(|q| q.server() != question.server());
    }

    fn answer(&self, question: &Question, text: &str) {
        self.forget(question);
        let mut state = self.context.state();
        match question {
            Question::Password { server, .. } | Question::AccessKeys { server, .. } => {
                state.offered.insert(server.clone(), text.to_owned());
            }
            Question::TrustHost {
                server,
                fingerprint,
            } => {
                state.trusted.insert((server.clone(), fingerprint.clone()));
            }
        }
    }

    fn configure(&self, settings: &RemoteSettings) {
        let mut state = self.context.state();
        if state.settings != *settings {
            state.settings = settings.clone();
            drop(state);
            // Buckets connect again, with the new endpoint.
            self.open
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|server, _| !server.starts_with("s3:"));
        }
    }
}
