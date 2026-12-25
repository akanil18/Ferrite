//! The SFTP backend against a real SSH server running in this process.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ferrite_core::copy::Control;
use ferrite_core::jobs::CancelToken;
use ferrite_core::ops::{FolderTrash, Op, Runner};
use ferrite_core::remote::{self, Connector, Location, Question};
use ferrite_remote::{Env, MemorySecrets, Remotes};
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status,
    StatusCode, Version,
};

const PASSWORD: &str = "open sesame";

#[derive(Clone)]
struct Server {
    root: PathBuf,
    logins: Arc<AtomicUsize>,
}

struct Client {
    server: Server,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl russh::server::Server for Server {
    type Handler = Client;
    fn new_client(&mut self, _: Option<SocketAddr>) -> Client {
        Client {
            server: self.clone(),
            channels: HashMap::new(),
        }
    }
}

impl russh::server::Handler for Client {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == "me" && password == PASSWORD {
            self.server.logins.fetch_add(1, Ordering::SeqCst);
            return Ok(Auth::Accept);
        }
        Ok(Auth::reject())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        assert_eq!(name, "sftp");
        let channel = self.channels.remove(&id).unwrap();
        session.channel_success(id)?;
        let files = Files {
            root: self.server.root.clone(),
            listed: HashMap::new(),
        };
        russh_sftp::server::run(channel.into_stream(), files).await;
        Ok(())
    }
}

/// Serves a folder; handles are the paths.
struct Files {
    root: PathBuf,
    listed: HashMap<Vec<u8>, bool>,
}

fn code(err: std::io::Error) -> StatusCode {
    match err.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en".into(),
    }
}

impl Files {
    fn at(&self, path: &[u8]) -> PathBuf {
        std::str::from_utf8(path)
            .unwrap()
            .split('/')
            .filter(|n| !n.is_empty() && *n != ".")
            .fold(self.root.clone(), |p, n| p.join(n))
    }
    fn attrs(&self, id: u32, path: &[u8]) -> Result<Attrs, StatusCode> {
        let meta = std::fs::metadata(self.at(path)).map_err(code)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&meta),
        })
    }
}

impl russh_sftp::server::Handler for Files {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }
    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, StatusCode> {
        Ok(Version::new())
    }
    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, StatusCode> {
        // The home folder is /home.
        assert_eq!(path.as_bytes(), b".");
        Ok(Name {
            id,
            files: vec![File::dummy("/home")],
        })
    }
    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusCode> {
        self.attrs(id, &path)
    }
    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusCode> {
        self.attrs(id, &path)
    }
    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, StatusCode> {
        std::fs::read_dir(self.at(&path)).map_err(code)?;
        self.listed.insert(path.as_bytes().to_vec(), false);
        Ok(Handle {
            id,
            handle: path.into(),
        })
    }
    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, StatusCode> {
        let path = handle.as_ref().to_vec();
        if self.listed.insert(path.clone(), true) == Some(true) {
            return Err(StatusCode::Eof);
        }
        let files = std::fs::read_dir(self.at(&path))
            .map_err(code)?
            .map(|e| {
                let e = e.unwrap();
                let name = e.file_name().into_string().unwrap();
                File::new(name, FileAttributes::from(&e.metadata().unwrap()))
            })
            .collect();
        Ok(Name { id, files })
    }
    async fn open(
        &mut self,
        id: u32,
        path: SftpString,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        let at = self.at(&path);
        if flags.contains(OpenFlags::CREATE) {
            assert!(flags.contains(OpenFlags::EXCLUDE), "must never replace");
            std::fs::File::create_new(at).map_err(code)?;
        } else {
            std::fs::File::open(at).map_err(code)?;
        }
        Ok(Handle {
            id,
            handle: path.into(),
        })
    }
    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, StatusCode> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(self.at(handle.as_ref())).map_err(code)?;
        file.seek(SeekFrom::Start(offset)).map_err(code)?;
        let mut data = Vec::new();
        file.take(len.into()).read_to_end(&mut data).map_err(code)?;
        if data.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Data { id, data })
    }
    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(self.at(handle.as_ref()))
            .map_err(code)?;
        file.seek(SeekFrom::Start(offset)).map_err(code)?;
        file.write_all(&data).map_err(code)?;
        Ok(ok(id))
    }
    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, StatusCode> {
        Ok(ok(id))
    }
    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _: FileAttributes,
    ) -> Result<Status, StatusCode> {
        std::fs::create_dir(self.at(&path)).map_err(code)?;
        Ok(ok(id))
    }
    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, StatusCode> {
        std::fs::remove_dir(self.at(&path)).map_err(code)?;
        Ok(ok(id))
    }
    async fn remove(&mut self, id: u32, path: SftpString) -> Result<Status, StatusCode> {
        std::fs::remove_file(self.at(&path)).map_err(code)?;
        Ok(ok(id))
    }
    async fn rename(
        &mut self,
        id: u32,
        from: SftpString,
        to: SftpString,
    ) -> Result<Status, StatusCode> {
        std::fs::rename(self.at(&from), self.at(&to)).map_err(code)?;
        Ok(ok(id))
    }
}

/// Starts a server for `root` on a free port and returns the port. `seed`
/// makes its key, so the same server can come back with another one.
fn serve(root: &Path, port: u16) -> (u16, Arc<AtomicUsize>) {
    let logins = Arc::new(AtomicUsize::new(0));
    let mut server = Server {
        root: root.to_path_buf(),
        logins: Arc::clone(&logins),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut config = russh::server::Config::default();
            config.auth_rejection_time = std::time::Duration::ZERO;
            config.keys = vec![
                PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).unwrap(),
            ];
            let socket = tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .unwrap();
            tx.send(socket.local_addr().unwrap().port()).unwrap();
            server
                .run_on_socket(Arc::new(config), &socket)
                .await
                .unwrap();
        });
    });
    (rx.recv().unwrap(), logins)
}

fn env(dir: &Path) -> Env {
    Env {
        known_hosts: dir.join("known_hosts"),
        key_files: Vec::new(),
        agent: false,
        aws_files: None,
        secrets: Box::new(MemorySecrets::default()),
    }
}

fn at(text: &str) -> Location {
    Location::parse(Path::new(text)).unwrap()
}

#[test]
fn asks_about_the_key_and_password_then_does_everything() {
    let tmp = tempfile::tempdir().unwrap();
    let served = tmp.path().join("served");
    std::fs::create_dir_all(served.join("home")).unwrap();
    std::fs::create_dir_all(served.join("srv/docs")).unwrap();
    std::fs::write(served.join("srv/hello.txt"), "hello there").unwrap();
    let (port, logins) = serve(&served, 0);
    let server = format!("sftp://me@127.0.0.1:{port}");
    let remotes = Arc::new(Remotes::new(env(tmp.path())));

    // A server never seen before: nothing is sent until its key is trusted.
    assert!(remotes.connect(&at(&server)).is_err());
    let question = remotes.question().unwrap();
    let Question::TrustHost { fingerprint, .. } = &question else {
        panic!("{question:?}")
    };
    assert!(fingerprint.starts_with("SHA256:"));
    remotes.answer(&question, "yes");

    // Then the password, also when the first one is wrong.
    assert!(remotes.connect(&at(&server)).is_err());
    let question = remotes.question().unwrap();
    let ask = |rejected| Question::Password {
        server: server.clone(),
        rejected,
    };
    assert_eq!(question, ask(false));
    remotes.answer(&question, "wrong");
    assert!(remotes.connect(&at(&server)).is_err());
    assert_eq!(remotes.question().unwrap(), ask(true));
    remotes.answer(&question, PASSWORD);
    let backend = remotes.connect(&at(&server)).unwrap();
    assert!(remotes.question().is_none());

    // One connection serves all folders.
    remotes.connect(&at(&format!("{server}/srv"))).unwrap();
    assert_eq!(logins.load(Ordering::SeqCst), 1);

    let cancel = CancelToken::new();
    let mut entries = backend.list("/srv", &cancel).unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<_> = entries
        .iter()
        .map(|e| (&*e.name, e.is_dir(), e.size))
        .collect();
    assert_eq!(names, [("docs", true, 0), ("hello.txt", false, 11)]);
    assert!(entries[1].modified.is_some());
    let missing = backend.list("/nope", &cancel).unwrap_err();
    assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    let mut head = Vec::new();
    backend
        .download("/srv/hello.txt", Some(5), &mut head, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(head, b"hello");

    // File operations with undo, through the same code the app runs.
    remote::install(remotes.clone());
    let trash = FolderTrash {
        dir: tmp.path().join("trash"),
    };
    let control = Control::default();
    let runner = Runner::new(&trash, &control);
    let local = tmp.path().join("project");
    std::fs::create_dir_all(local.join("empty")).unwrap();
    let big: Vec<u8> = (0..1_500_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(local.join("big.bin"), &big).unwrap();
    let copy = Op::Copy {
        from: local.clone(),
        to: PathBuf::from(format!("{server}/srv/project")),
    };
    runner.run(std::slice::from_ref(&copy)).unwrap();
    assert_eq!(
        std::fs::read(served.join("srv/project/big.bin")).unwrap(),
        big
    );
    assert!(served.join("srv/project/empty").is_dir());
    assert!(runner.run(std::slice::from_ref(&copy)).is_err());
    assert_eq!(control.progress().bytes, big.len() as u64);
    let back = Op::Copy {
        from: PathBuf::from(format!("{server}/srv/project")),
        to: tmp.path().join("back"),
    };
    runner.run(&[back]).unwrap();
    assert_eq!(std::fs::read(tmp.path().join("back/big.bin")).unwrap(), big);
    let undo = copy.inverse();
    runner.run(std::slice::from_ref(&undo)).unwrap();
    assert!(!served.join("srv/project").exists());
    assert!(served.join("home/.ferrite-trash").is_dir(), "kept there");
    runner.run(&[undo.inverse()]).unwrap();
    assert!(served.join("srv/project/big.bin").exists());
    // `~` is the home folder.
    assert!(remote::exists(Path::new(&format!(
        "{server}/~/.ferrite-trash"
    ))));
}

#[test]
fn a_changed_server_key_is_refused_without_a_way_around() {
    let tmp = tempfile::tempdir().unwrap();
    let (port, _) = serve(tmp.path(), 0);
    // known_hosts has another key of the same kind for this server.
    let other = PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).unwrap();
    russh::keys::known_hosts::learn_known_hosts_path(
        "127.0.0.1",
        port,
        other.public_key(),
        tmp.path().join("known_hosts"),
    )
    .unwrap();
    let remotes = Remotes::new(env(tmp.path()));
    let server = format!("sftp://me@127.0.0.1:{port}");
    let err = remotes.connect(&at(&server)).err().unwrap();
    assert!(
        err.to_string().contains("not the one it had before"),
        "{err}"
    );
    assert!(remotes.question().is_none(), "no way to click it away");
}

#[test]
fn a_server_that_is_not_there_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let remotes = Remotes::new(env(tmp.path()));
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let failed = Mutex::new(remotes.connect(&at(&format!("sftp://me@127.0.0.1:{port}"))));
    assert!(failed.into_inner().unwrap().is_err());
    assert!(remotes.question().is_none());
}
