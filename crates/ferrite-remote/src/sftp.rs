//! SFTP over SSH.

use std::borrow::Cow;
use std::future::Future;
use std::io::{self, Read, Write};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use ferrite_core::cloud::Cloud;
use ferrite_core::entry::{Entry, EntryKind};
use ferrite_core::jobs::CancelToken;
use ferrite_core::remote::{Backend, Location, OnBytes, Question, Stat};
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{
    Algorithm, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate, known_hosts,
    load_secret_key,
};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::Metadata;
use russh_sftp::protocol::{OpenFlags, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::Runtime;

use crate::Context;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CHUNK: usize = 256 * 1024;
/// Keys tried from an agent: servers hang up after a few failures.
const MAX_AGENT_KEYS: usize = 4;

/// Runs the connections; callers block on it from worker threads.
static RUNTIME: LazyLock<io::Result<Runtime>> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("ferrite-ssh")
        .enable_all()
        .build()
});

fn block_on<T>(work: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    match &*RUNTIME {
        Ok(runtime) => runtime.block_on(work),
        Err(err) => Err(io::Error::new(err.kind(), err.to_string())),
    }
}

/// Gives up waiting for `work` soon after `cancel` is set.
async fn or_cancelled<T>(
    cancel: &CancelToken,
    work: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    let mut work = std::pin::pin!(work);
    loop {
        match tokio::time::timeout(Duration::from_millis(50), &mut work).await {
            Ok(done) => return done,
            Err(_) if cancel.is_cancelled() => return Err(io::ErrorKind::Interrupted.into()),
            Err(_) => {}
        }
    }
}

fn sftp_error(err: SftpError) -> io::Error {
    let kind = match &err {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => io::ErrorKind::NotFound,
            StatusCode::PermissionDenied => io::ErrorKind::PermissionDenied,
            StatusCode::ConnectionLost | StatusCode::NoConnection => {
                io::ErrorKind::ConnectionAborted
            }
            StatusCode::OpUnsupported => io::ErrorKind::Unsupported,
            _ => io::ErrorKind::Other,
        },
        SftpError::Timeout => io::ErrorKind::TimedOut,
        _ => io::ErrorKind::Other,
    };
    match err {
        // The code says it all; servers' texts vary.
        SftpError::Status(_) if kind == io::ErrorKind::NotFound => {
            io::Error::new(kind, "not found on the server")
        }
        SftpError::Status(_) if kind == io::ErrorKind::PermissionDenied => {
            io::Error::new(kind, "the server denied access")
        }
        SftpError::Status(status) => io::Error::new(kind, status.error_message),
        err => io::Error::new(kind, err.to_string()),
    }
}

fn ssh_error(err: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("SSH: {err}"))
}

/// What the check of the server's key found, if it was not accepted.
enum Refused {
    Unknown(String),
    Changed(usize),
    Other(String),
}

struct Verifier {
    host: String,
    port: u16,
    server: String,
    known_hosts: std::path::PathBuf,
    trusted: Vec<String>,
    refused: Arc<Mutex<Option<Refused>>>,
}

impl Verifier {
    fn check(&self, key: &PublicKey) -> Result<(), Refused> {
        let path = &self.known_hosts;
        match known_hosts::check_known_hosts_path(&self.host, self.port, key, path) {
            Ok(true) => Ok(()),
            Ok(false) => {
                let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
                if !self.trusted.contains(&fingerprint) {
                    return Err(Refused::Unknown(fingerprint));
                }
                let learned = known_hosts::learn_known_hosts_path(&self.host, self.port, key, path);
                if let Err(err) = learned {
                    log::warn!("could not add {} to known_hosts: {err}", self.server);
                }
                Ok(())
            }
            Err(russh::keys::Error::KeyChanged { line }) => Err(Refused::Changed(line)),
            Err(err) => Err(Refused::Other(err.to_string())),
        }
    }
}

impl client::Handler for Verifier {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        match self.check(&key.public_key()) {
            Ok(()) => Ok(true),
            Err(why) => {
                *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
                Ok(false)
            }
        }
    }
}

/// `user@host:port` in parts; the port may be missing, the host may be an
/// IPv6 address in brackets.
fn split_authority(authority: &str) -> io::Result<(String, String, u16)> {
    let (user, host) = match authority.rsplit_once('@') {
        Some((user, host)) => (user.to_owned(), host),
        None => {
            let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME"));
            (user.unwrap_or_else(|_| "root".to_owned()), authority)
        }
    };
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "not a valid server address");
    let (host, port) = match host.strip_prefix('[') {
        Some(rest) => {
            let (host, rest) = rest.split_once(']').ok_or_else(bad)?;
            (host, rest.strip_prefix(':'))
        }
        None => match host.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host, None),
        },
    };
    let port = port.map_or(Ok(22), str::parse).map_err(|_| bad())?;
    if host.is_empty() || user.is_empty() {
        return Err(bad());
    }
    Ok((user, host.to_owned(), port))
}

pub struct Sftp {
    /// Dropping it ends the connection.
    ssh: Handle<Verifier>,
    session: SftpSession,
    home: String,
}

impl Sftp {
    pub fn connect(at: &Location, context: &Context) -> io::Result<Self> {
        let (user, host, port) = split_authority(&at.authority)?;
        block_on(async {
            let mut ssh = open(&at.root(), &host, port, context).await?;
            login(&mut ssh, &user, &at.root(), context).await?;
            let channel = ssh.channel_open_session().await.map_err(ssh_error)?;
            channel
                .request_subsystem(true, "sftp")
                .await
                .map_err(ssh_error)?;
            let session = SftpSession::new(channel.into_stream())
                .await
                .map_err(sftp_error)?;
            session.set_timeout(30);
            let home = session.canonicalize(".").await.map_err(sftp_error)?;
            Ok(Self {
                ssh,
                session,
                home: home.to_string().trim_end_matches('/').to_owned(),
            })
        })
    }

    pub fn is_closed(&self) -> bool {
        self.ssh.is_closed()
    }

    /// The path on the server: `/~` is the home folder.
    fn at(&self, path: &str) -> String {
        match path.strip_prefix("/~") {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                let full = format!("{}{rest}", self.home);
                if full.is_empty() {
                    "/".to_owned()
                } else {
                    full
                }
            }
            _ if path.is_empty() => "/".to_owned(),
            _ => path.to_owned(),
        }
    }

    /// Metadata of `path`, following links; a broken link is itself.
    async fn meta(&self, path: &str) -> io::Result<Option<Metadata>> {
        let found = match self.session.symlink_metadata(path).await {
            Ok(meta) if meta.file_type().is_symlink() => {
                self.session.metadata(path).await.or(Ok(meta))
            }
            result => result,
        };
        match found.map_err(sftp_error) {
            Ok(meta) => Ok(Some(meta)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

async fn open(
    server: &str,
    host: &str,
    port: u16,
    context: &Context,
) -> io::Result<Handle<Verifier>> {
    let mut config = client::Config::default();
    config.keepalive_interval = Some(Duration::from_secs(30));
    // Prefer the kinds of key already known for this host, as ssh does:
    // else a known server could look like a new one.
    let known =
        known_hosts::known_host_keys_path(host, port, &context.env.known_hosts).unwrap_or_default();
    let is_known = |a: &Algorithm| {
        known.iter().any(|(_, k)| {
            k.algorithm() == *a
                || matches!(
                    (k.algorithm(), a),
                    (Algorithm::Rsa { .. }, Algorithm::Rsa { .. })
                )
        })
    };
    let (mut kinds, others): (Vec<_>, Vec<_>) =
        config.preferred.key.iter().cloned().partition(is_known);
    kinds.extend(others);
    config.preferred.key = Cow::Owned(kinds);

    let refused = Arc::new(Mutex::new(None));
    let trusted = context.state().trusted.clone();
    let verifier = Verifier {
        host: host.to_owned(),
        port,
        server: server.to_owned(),
        known_hosts: context.env.known_hosts.clone(),
        trusted: trusted
            .into_iter()
            .filter_map(|(s, fingerprint)| (s == server).then_some(fingerprint))
            .collect(),
        refused: Arc::clone(&refused),
    };
    let connecting = client::connect(Arc::new(config), (host, port), verifier);
    let connected = tokio::time::timeout(CONNECT_TIMEOUT, connecting)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("{host} did not answer")))?;
    let refused = refused
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    match refused {
        Some(Refused::Unknown(fingerprint)) => Err(context.ask(
            Question::TrustHost {
                server: server.to_owned(),
                fingerprint,
            },
            "waiting for you to confirm the server's key",
        )),
        Some(Refused::Changed(line)) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the key of {host} is not the one it had before. Someone may be \
                 pretending to be it. If you know why the key changed, remove line {line} \
                 of known_hosts and try again"
            ),
        )),
        Some(Refused::Other(err)) => Err(ssh_error(err)),
        None => connected.map_err(ssh_error),
    }
}

async fn login(
    ssh: &mut Handle<Verifier>,
    user: &str,
    server: &str,
    context: &Context,
) -> io::Result<()> {
    // A password typed just now is what the user wants to use.
    let secret = context.secret(server);
    let typed = secret.as_ref().is_some_and(|(_, typed)| *typed);
    if !typed && (with_agent(ssh, user, context).await || with_key_files(ssh, user, context).await)
    {
        return Ok(());
    }
    if let Some((password, _)) = &secret
        && with_password(ssh, user, password).await?
    {
        context.accept(server);
        return Ok(());
    }
    context.reject(server);
    Err(context.ask(
        Question::Password {
            server: server.to_owned(),
            rejected: secret.is_some(),
        },
        "waiting for the password",
    ))
}

type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

#[cfg(windows)]
async fn agent() -> Option<Agent> {
    if let Ok(agent) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        return Some(agent.dynamic());
    }
    Some(AgentClient::connect_pageant().await.ok()?.dynamic())
}

#[cfg(unix)]
async fn agent() -> Option<Agent> {
    Some(AgentClient::connect_env().await.ok()?.dynamic())
}

async fn rsa_hash(ssh: &Handle<Verifier>, key: &Algorithm) -> Option<HashAlg> {
    if !matches!(key, Algorithm::Rsa { .. }) {
        return None;
    }
    ssh.best_supported_rsa_hash().await.ok().flatten().flatten()
}

async fn with_agent(ssh: &mut Handle<Verifier>, user: &str, context: &Context) -> bool {
    if !context.env.agent {
        return false;
    }
    let Some(mut agent) = agent().await else {
        return false;
    };
    let identities = agent.request_identities().await.unwrap_or_default();
    let keys = identities
        .into_iter()
        .filter_map(|identity| match identity {
            AgentIdentity::PublicKey { key, .. } => Some(key),
            AgentIdentity::Certificate { .. } => None,
        });
    for key in keys.take(MAX_AGENT_KEYS) {
        let hash = rsa_hash(ssh, &key.algorithm()).await;
        let result = ssh
            .authenticate_publickey_with(user, key, hash, &mut agent)
            .await;
        match result {
            Ok(result) if result.success() => return true,
            Ok(_) => {}
            Err(err) => {
                log::info!("ssh-agent: {err}");
                return false;
            }
        }
    }
    false
}

async fn with_key_files(ssh: &mut Handle<Verifier>, user: &str, context: &Context) -> bool {
    for path in &context.env.key_files {
        let key = match load_secret_key(path, None) {
            Ok(key) => Arc::new(key),
            Err(russh::keys::Error::KeyIsEncrypted) => {
                log::info!("{} needs a passphrase: add it to ssh-agent", path.display());
                continue;
            }
            Err(_) => continue, // mostly: no such file
        };
        let hash = rsa_hash(ssh, &key.algorithm()).await;
        let key = PrivateKeyWithHashAlg::new(key, hash);
        match ssh.authenticate_publickey(user, key).await {
            Ok(result) if result.success() => return true,
            Ok(_) => {}
            Err(err) => {
                log::info!("logging in with {}: {err}", path.display());
                return false;
            }
        }
    }
    false
}

/// By password, or by answering the server's one hidden prompt with it
/// (some servers only offer that).
async fn with_password(ssh: &mut Handle<Verifier>, user: &str, password: &str) -> io::Result<bool> {
    let result = ssh
        .authenticate_password(user, password)
        .await
        .map_err(ssh_error)?;
    let AuthResult::Failure {
        remaining_methods, ..
    } = result
    else {
        return Ok(true);
    };
    if !remaining_methods.contains(&russh::MethodKind::KeyboardInteractive) {
        return Ok(false);
    }
    let mut reply = ssh
        .authenticate_keyboard_interactive_start(user, None)
        .await
        .map_err(ssh_error)?;
    let mut answered = false;
    loop {
        let answers = match reply {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                match prompts.as_slice() {
                    [] => Vec::new(),
                    [one] if !one.echo && !answered => {
                        answered = true;
                        vec![password.to_owned()]
                    }
                    _ => {
                        return Err(ssh_error(
                            "this server asks for more than a password, which Ferrite can't do yet",
                        ));
                    }
                }
            }
        };
        reply = ssh
            .authenticate_keyboard_interactive_respond(answers)
            .await
            .map_err(ssh_error)?;
    }
}

fn entry(name: String, own: &Metadata, target: Option<&Metadata>) -> Entry {
    let is_symlink = own.file_type().is_symlink();
    let shown = if is_symlink { target } else { Some(own) };
    let kind = match shown {
        Some(meta) if meta.file_type().is_dir() => EntryKind::Dir,
        Some(_) => EntryKind::File,
        None => EntryKind::BrokenLink,
    };
    Entry {
        hidden: name.starts_with('.'),
        system: false,
        name,
        kind,
        size: shown
            .filter(|_| kind == EntryKind::File)
            .map_or(0, |m| m.len()),
        modified: shown.and_then(|m| m.modified().ok()),
        is_symlink,
        cloud: Cloud::default(),
    }
}

impl Backend for Sftp {
    fn list(&self, dir: &str, cancel: &CancelToken) -> io::Result<Vec<Entry>> {
        let dir = self.at(dir);
        block_on(or_cancelled(cancel, async {
            let read = self
                .session
                .read_dir(dir.as_str())
                .await
                .map_err(sftp_error)?;
            let mut entries = Vec::new();
            for item in read {
                let own = item.metadata();
                // A name that isn't UTF-8 could not be opened again.
                let Ok(name) = item.file_name().into_string() else {
                    log::warn!("left out a file in {dir} whose name isn't UTF-8");
                    continue;
                };
                let target = if own.file_type().is_symlink() {
                    self.session.metadata(item.path()).await.ok()
                } else {
                    None
                };
                entries.push(entry(name, &own, target.as_ref()));
            }
            Ok(entries)
        }))
    }

    fn stat(&self, path: &str) -> io::Result<Option<Stat>> {
        let path = self.at(path);
        let meta = block_on(self.meta(&path))?;
        Ok(meta.map(|m| Stat {
            is_dir: m.file_type().is_dir(),
            len: m.len(),
            modified: m.modified().ok(),
        }))
    }

    fn download(
        &self,
        path: &str,
        max: Option<u64>,
        out: &mut (dyn Write + Send),
        on_bytes: OnBytes,
    ) -> io::Result<()> {
        let path = self.at(path);
        block_on(async {
            let mut file = self.session.open(path.as_str()).await.map_err(sftp_error)?;
            let mut buf = vec![0; CHUNK];
            let mut left = max.unwrap_or(u64::MAX);
            while left > 0 {
                let want = usize::try_from(left).unwrap_or(CHUNK).min(CHUNK);
                let n = file.read(&mut buf[..want]).await?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                on_bytes(n as u64)?;
                left -= n as u64;
            }
            file.close().await
        })
    }

    fn upload(
        &self,
        path: &str,
        len: u64,
        data: &mut (dyn Read + Send),
        on_bytes: OnBytes,
    ) -> io::Result<()> {
        let path = self.at(path);
        block_on(async {
            if self.meta(&path).await?.is_some() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            // EXCLUDE: the server refuses if one has appeared since.
            let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
            let mut file = self
                .session
                .open_with_flags(path.as_str(), flags)
                .await
                .map_err(sftp_error)?;
            let mut send = async || {
                let mut buf = vec![0; CHUNK];
                let mut sent = 0;
                loop {
                    let n = data.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    file.write_all(&buf[..n]).await?;
                    sent += n as u64;
                    on_bytes(n as u64)?;
                }
                file.shutdown().await?;
                if sent != len {
                    return Err(io::Error::other("the file changed while it was read"));
                }
                Ok(())
            };
            let sent = send().await;
            if sent.is_err()
                && let Err(err) = self.session.remove_file(path.as_str()).await
            {
                log::warn!("could not remove the unfinished {path}: {err}");
            }
            sent
        })
    }

    fn create_dir(&self, path: &str) -> io::Result<()> {
        let path = self.at(path);
        block_on(async { self.session.create_dir(path).await.map_err(sftp_error) })
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let (from, to) = (self.at(from), self.at(to));
        block_on(async {
            // Servers differ in whether a rename replaces what is there.
            if self.meta(&to).await?.is_some() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            self.session.rename(from, to).await.map_err(sftp_error)
        })
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        let path = self.at(path);
        block_on(async { self.session.remove_file(path).await.map_err(sftp_error) })
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        let path = self.at(path);
        block_on(async { self.session.remove_dir(path).await.map_err(sftp_error) })
    }

    fn trash_parent(&self) -> io::Result<String> {
        Ok(self.home.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_server_addresses() {
        let split = |s: &str| split_authority(s).unwrap();
        assert_eq!(split("me@host"), ("me".into(), "host".into(), 22));
        assert_eq!(split("me@host:2222"), ("me".into(), "host".into(), 2222));
        assert_eq!(split("a@b@[::1]:23"), ("a@b".into(), "::1".into(), 23));
        assert_eq!(split("host").1, "host");
        for bad in ["me@", "me@host:x", "me@[::1", "@host"] {
            assert!(split_authority(bad).is_err(), "{bad}");
        }
    }
}
