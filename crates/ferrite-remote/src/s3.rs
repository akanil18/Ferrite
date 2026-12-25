//! S3 buckets (AWS, and servers that speak its protocol).
//!
//! Buckets have no folders, only keys with slashes; folders are what keys
//! have in common, plus empty objects named `folder/` for empty ones.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ferrite_core::cloud::Cloud;
use ferrite_core::entry::{Entry, EntryKind};
use ferrite_core::jobs::CancelToken;
use ferrite_core::remote::{Backend, Location, OnBytes, Question, Stat};
use rusty_s3::actions::{
    AbortMultipartUpload, CompleteMultipartUpload, CreateMultipartUpload, ListObjectsV2,
    ListObjectsV2Response, UploadPart,
};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use ureq::http::Response;
use ureq::tls::{TlsConfig, TlsProvider};
use ureq::{Agent, Body, SendBody};

use crate::Context;

/// How long a signed request stays valid.
const SIGNED_FOR: Duration = Duration::from_secs(3600);
/// Bigger files go up in parts of at least this size.
const PART: u64 = 32 << 20;
const MAX_PARTS: u64 = 9_000;

static AGENT: LazyLock<Agent> = LazyLock::new(|| {
    // Deprecated for its lack of post-quantum key exchange; the replacement
    // needs a C toolchain with CMake.
    #[expect(deprecated)]
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(crypto)
        .build();
    Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .build()
        .new_agent()
});

fn http_error(err: ureq::Error) -> io::Error {
    match err {
        ureq::Error::Io(err) => err,
        ureq::Error::Timeout(_) => io::Error::new(io::ErrorKind::TimedOut, "S3 did not answer"),
        err => io::Error::other(format!("S3: {err}")),
    }
}

/// What S3 said went wrong.
#[derive(Debug)]
struct Refusal {
    status: u16,
    code: String,
    message: String,
    region: Option<String>,
}

impl From<Refusal> for io::Error {
    fn from(refusal: Refusal) -> Self {
        let kind = match refusal.status {
            404 => io::ErrorKind::NotFound,
            401 | 403 => io::ErrorKind::PermissionDenied,
            409 | 412 => io::ErrorKind::AlreadyExists,
            _ => io::ErrorKind::Other,
        };
        let text = match (refusal.message.is_empty(), kind) {
            (false, _) => refusal.message,
            (true, io::ErrorKind::NotFound) => "not found in the bucket".to_owned(),
            (true, io::ErrorKind::PermissionDenied) => "S3 denied access".to_owned(),
            (true, _) => format!("S3 answered with status {}", refusal.status),
        };
        io::Error::new(kind, text)
    }
}

/// The text of an XML element that has no children.
fn element(xml: &str, name: &str) -> Option<String> {
    let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
    let len = xml[start..].find('<')?;
    Some(xml[start..start + len].to_owned())
}

fn checked(mut response: Response<Body>) -> Result<Response<Body>, Refusal> {
    let status = response.status().as_u16();
    if response.status().is_success() {
        return Ok(response);
    }
    let header = response
        .headers()
        .get("x-amz-bucket-region")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = response.body_mut().read_to_string().unwrap_or_default();
    Err(Refusal {
        status,
        code: element(&body, "Code").unwrap_or_default(),
        message: element(&body, "Message").unwrap_or_default(),
        region: header.or_else(|| element(&body, "Region")),
    })
}

/// Counts what is read, and stops reading when told to.
struct Counted<'a, 'b> {
    data: &'a mut (dyn Read + Send),
    on_bytes: &'a mut OnBytes<'b>,
}

impl Read for Counted<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(buf)?;
        (self.on_bytes)(n as u64)?;
        Ok(n)
    }
}

pub struct S3 {
    bucket: Bucket,
    credentials: Credentials,
}

/// `ID secret`, as the user types it.
fn parse_keys(text: &str) -> Option<Credentials> {
    let mut words = text.split_whitespace();
    let (id, secret) = (words.next()?, words.next()?);
    words.next().is_none().then(|| Credentials::new(id, secret))
}

/// A value of the user's AWS profile from `credentials` or `config`.
fn from_profile(text: &str, profile: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = name.trim();
            inside = name.strip_prefix("profile ").unwrap_or(name).trim() == profile;
        } else if inside
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim().to_owned());
        }
    }
    None
}

fn aws_setting(dir: &Path, file: &str, key: &str) -> Option<String> {
    let profile = std::env::var("AWS_PROFILE").unwrap_or_else(|_| "default".to_owned());
    from_profile(
        &std::fs::read_to_string(dir.join(file)).ok()?,
        &profile,
        key,
    )
}

fn aws_credentials(dir: &Path) -> Option<Credentials> {
    if let Some(found) = Credentials::from_env() {
        return Some(found);
    }
    let get = |key| aws_setting(dir, "credentials", key);
    let (id, secret) = (get("aws_access_key_id")?, get("aws_secret_access_key")?);
    Some(match get("aws_session_token") {
        Some(token) => Credentials::new_with_token(id, secret, token),
        None => Credentials::new(id, secret),
    })
}

fn bucket(name: &str, endpoint: Option<&str>, region: &str) -> io::Result<Bucket> {
    let aws = format!("https://s3.{region}.amazonaws.com");
    // Names with dots don't match Amazon's certificates as host names, and
    // other servers often have no host name per bucket.
    let style = if endpoint.is_some() || name.contains('.') {
        UrlStyle::Path
    } else {
        UrlStyle::VirtualHost
    };
    let invalid = |e: String| io::Error::new(io::ErrorKind::InvalidInput, e);
    let url = endpoint
        .unwrap_or(&aws)
        .parse()
        .map_err(|e| invalid(format!("s3_endpoint: {e}")))?;
    Bucket::new(url, style, name.to_owned(), region.to_owned()).map_err(|e| invalid(e.to_string()))
}

impl S3 {
    pub fn connect(at: &Location, context: &Context) -> io::Result<Self> {
        let server = at.root();
        let settings = context.state().settings.clone();
        let aws = context.env.aws_files.as_deref();
        let secret = context.secret(&server);
        let credentials = secret
            .as_ref()
            .and_then(|(text, _)| parse_keys(text))
            .or_else(|| aws.and_then(aws_credentials));
        let ask = |rejected| {
            context.reject(&server);
            context.ask(
                Question::AccessKeys {
                    server: server.clone(),
                    rejected,
                },
                "waiting for the access keys",
            )
        };
        let Some(credentials) = credentials else {
            return Err(ask(secret.is_some()));
        };
        let endpoint = Some(settings.s3_endpoint.trim()).filter(|e| !e.is_empty());
        let region = Some(settings.s3_region.trim().to_owned())
            .filter(|r| !r.is_empty())
            .or_else(|| std::env::var("AWS_REGION").ok())
            .or_else(|| aws.and_then(|dir| aws_setting(dir, "config", "region")))
            .unwrap_or_else(|| "us-east-1".to_owned());

        let mut s3 = Self {
            bucket: bucket(&at.authority, endpoint, &region)?,
            credentials,
        };
        // See if it works, and learn which region the bucket is in.
        let mut probe = s3.page("", Some("/"), None, 1);
        if let Err(Refusal {
            region: Some(actual),
            ..
        }) = &probe
            && *actual != region
        {
            s3.bucket = bucket(&at.authority, endpoint, actual)?;
            probe = s3.page("", Some("/"), None, 1);
        }
        match probe {
            Ok(_) => {
                context.accept(&server);
                Ok(s3)
            }
            Err(r) if ["InvalidAccessKeyId", "SignatureDoesNotMatch"].contains(&&*r.code) => {
                Err(ask(true))
            }
            Err(refusal) => Err(refusal.into()),
        }
    }

    /// One page of the keys starting with `prefix`.
    fn page(
        &self,
        prefix: &str,
        delimiter: Option<&str>,
        token: Option<&str>,
        max: usize,
    ) -> Result<ListObjectsV2Response, Refusal> {
        let mut action = ListObjectsV2::new(&self.bucket, Some(&self.credentials));
        action.with_prefix(prefix.to_owned());
        if let Some(delimiter) = delimiter {
            action.with_delimiter(delimiter.to_owned());
        }
        if let Some(token) = token {
            action.with_continuation_token(token.to_owned());
        }
        action.with_max_keys(max);
        let url = action.sign(SIGNED_FOR);
        let mut response = sent(AGENT.get(url.as_str()).call())?;
        let unreadable = |e: String| Refusal {
            status: 0,
            code: String::new(),
            message: format!("unreadable answer from S3: {e}"),
            region: None,
        };
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|e| unreadable(e.to_string()))?;
        ListObjectsV2::parse_response(&body).map_err(|e| unreadable(e.to_string()))
    }

    /// Every key starting with `prefix`, with its size.
    fn keys(&self, prefix: &str) -> io::Result<Vec<(String, u64)>> {
        let mut keys = Vec::new();
        let mut token = None;
        loop {
            let page = self.page(prefix, None, token.as_deref(), 1000)?;
            keys.extend(
                page.contents
                    .into_iter()
                    .map(|c| (c.key, c.size.unwrap_or(0))),
            );
            token = page.next_continuation_token;
            if token.is_none() {
                return Ok(keys);
            }
        }
    }

    /// Creates one object. S3 itself refuses if the key is taken.
    fn put(&self, key: &str, len: u64, data: &mut dyn Read) -> io::Result<()> {
        let action = self.bucket.put_object(Some(&self.credentials), key);
        let url = action.sign(SIGNED_FOR);
        let mut data = data.take(len);
        let response = AGENT
            .put(url.as_str())
            .header("if-none-match", "*")
            .header("content-length", len.to_string())
            .send(SendBody::from_reader(&mut data));
        checked(response.map_err(http_error)?)?;
        Ok(())
    }

    fn put_in_parts(&self, key: &str, len: u64, data: &mut dyn Read) -> io::Result<()> {
        let credentials = Some(&self.credentials);
        let url = CreateMultipartUpload::new(&self.bucket, credentials, key).sign(SIGNED_FOR);
        let mut response = checked(AGENT.post(url.as_str()).send_empty().map_err(http_error)?)?;
        let body = response.body_mut().read_to_string().map_err(http_error)?;
        let created = CreateMultipartUpload::parse_response(&body)
            .map_err(|e| io::Error::other(format!("unreadable answer from S3: {e}")))?;
        let id = created.upload_id();
        let uploaded = self
            .parts(key, id, len, data)
            .and_then(|etags| self.complete(key, id, &etags));
        if uploaded.is_err() {
            // Parts left behind would cost money without being visible.
            let url =
                AbortMultipartUpload::new(&self.bucket, credentials, key, id).sign(SIGNED_FOR);
            if let Err(err) = AGENT.delete(url.as_str()).call() {
                log::warn!("could not give up the upload of {key}: {err}");
            }
        }
        uploaded
    }

    fn parts(&self, key: &str, id: &str, len: u64, data: &mut dyn Read) -> io::Result<Vec<String>> {
        let size = PART.max(len.div_ceil(MAX_PARTS));
        let mut etags = Vec::new();
        let mut left = len;
        while left > 0 {
            let part = size.min(left);
            let number = etags.len() as u16 + 1;
            let url = UploadPart::new(&self.bucket, Some(&self.credentials), key, number, id)
                .sign(SIGNED_FOR);
            let mut data = (&mut *data).take(part);
            let response = AGENT
                .put(url.as_str())
                .header("content-length", part.to_string())
                .send(SendBody::from_reader(&mut data));
            let response = checked(response.map_err(http_error)?)?;
            let etag = response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| io::Error::other("S3 sent no ETag for a part"))?;
            etags.push(etag.to_owned());
            left -= part;
        }
        Ok(etags)
    }

    fn complete(&self, key: &str, id: &str, etags: &[String]) -> io::Result<()> {
        let action = CompleteMultipartUpload::new(
            &self.bucket,
            Some(&self.credentials),
            key,
            id,
            etags.iter().map(String::as_str),
        );
        let url = action.sign(SIGNED_FOR);
        let response = AGENT
            .post(url.as_str())
            .header("if-none-match", "*")
            .send(action.body());
        no_hidden_error(checked(response.map_err(http_error)?)?)
    }

    /// Copies an object within the bucket, without downloading it.
    fn copy_object(&self, from: &str, to: &str) -> io::Result<()> {
        let source = self.bucket.object_url(from);
        let source = match self.bucket.object_url("").path() {
            // The bucket is in the host name: add it.
            "/" => format!("/{}{}", self.bucket.name(), source.path()),
            _ => source.path().to_owned(),
        };
        let mut action = self.bucket.put_object(Some(&self.credentials), to);
        action
            .headers_mut()
            .insert("x-amz-copy-source", source.clone());
        let url = action.sign(SIGNED_FOR);
        let response = AGENT
            .put(url.as_str())
            .header("x-amz-copy-source", source)
            .send_empty();
        no_hidden_error(checked(response.map_err(http_error)?)?)
    }

    fn delete(&self, key: &str) -> io::Result<()> {
        let url = self
            .bucket
            .delete_object(Some(&self.credentials), key)
            .sign(SIGNED_FOR);
        checked(AGENT.delete(url.as_str()).call().map_err(http_error)?)?;
        Ok(())
    }
}

fn sent(result: Result<Response<Body>, ureq::Error>) -> Result<Response<Body>, Refusal> {
    checked(result.map_err(|e| Refusal {
        status: 0,
        code: String::new(),
        message: http_error(e).to_string(),
        region: None,
    })?)
}

/// Long-running requests report errors in the body of a successful answer.
fn no_hidden_error(mut response: Response<Body>) -> io::Result<()> {
    let body = response.body_mut().read_to_string().map_err(http_error)?;
    if body.contains("<Error>") {
        let message = element(&body, "Message").unwrap_or_else(|| "S3 failed".to_owned());
        return Err(io::Error::other(message));
    }
    Ok(())
}

fn modified(text: Option<&str>) -> Option<std::time::SystemTime> {
    let time = chrono::DateTime::parse_from_rfc3339(text?).ok()?;
    Some(time.into())
}

/// `/a/b` is the key `a/b`.
fn key(path: &str) -> &str {
    path.trim_start_matches('/')
}

/// What the keys in the folder `path` start with.
fn prefix(path: &str) -> String {
    match key(path) {
        "" => String::new(),
        key => format!("{key}/"),
    }
}

fn new_entry(name: &str, kind: EntryKind) -> Entry {
    Entry {
        name: name.to_owned(),
        kind,
        size: 0,
        modified: None,
        hidden: name.starts_with('.'),
        system: false,
        is_symlink: false,
        cloud: Cloud::default(),
    }
}

impl Backend for S3 {
    fn list(&self, dir: &str, cancel: &CancelToken) -> io::Result<Vec<Entry>> {
        let prefix = prefix(dir);
        let mut entries = Vec::new();
        let mut token = None;
        let mut found = prefix.is_empty();
        loop {
            if cancel.is_cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let page = self.page(&prefix, Some("/"), token.as_deref(), 1000)?;
            found |= !page.contents.is_empty() || !page.common_prefixes.is_empty();
            for folder in &page.common_prefixes {
                let name = folder.prefix.strip_prefix(&prefix).unwrap_or_default();
                let name = name.trim_end_matches('/');
                if !name.is_empty() {
                    entries.push(new_entry(name, EntryKind::Dir));
                }
            }
            for object in &page.contents {
                // The folder's own marker has nothing after the prefix.
                let name = object.key.strip_prefix(&prefix).unwrap_or_default();
                if !name.is_empty() {
                    entries.push(Entry {
                        size: object.size.unwrap_or(0),
                        modified: modified(object.last_modified.as_deref()),
                        ..new_entry(name, EntryKind::File)
                    });
                }
            }
            token = page.next_continuation_token;
            if token.is_none() {
                break;
            }
        }
        if !found {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "not found in the bucket",
            ));
        }
        // An object and a folder can share a name; a path can only mean one.
        let folders: std::collections::HashSet<String> = entries
            .iter()
            .filter(|e| e.is_dir())
            .map(|e| e.name.clone())
            .collect();
        entries.retain(|e| e.is_dir() || !folders.contains(&e.name));
        Ok(entries)
    }

    fn stat(&self, path: &str) -> io::Result<Option<Stat>> {
        let dir = Stat {
            is_dir: true,
            len: 0,
            modified: None,
        };
        if key(path).is_empty() {
            return Ok(Some(dir));
        }
        let inside = self.page(&prefix(path), None, None, 1)?;
        if !inside.contents.is_empty() {
            return Ok(Some(dir));
        }
        // Keys are listed in order, so an exact match comes first.
        let same = self.page(key(path), None, None, 1)?;
        let object = same.contents.first().filter(|o| o.key == key(path));
        Ok(object.map(|o| Stat {
            is_dir: false,
            len: o.size.unwrap_or(0),
            modified: modified(o.last_modified.as_deref()),
        }))
    }

    fn download(
        &self,
        path: &str,
        max: Option<u64>,
        out: &mut (dyn Write + Send),
        on_bytes: OnBytes,
    ) -> io::Result<()> {
        if max == Some(0) {
            return Ok(());
        }
        let url = self
            .bucket
            .get_object(Some(&self.credentials), key(path))
            .sign(SIGNED_FOR);
        let mut request = AGENT.get(url.as_str());
        if let Some(max) = max {
            request = request.header("range", format!("bytes=0-{}", max - 1));
        }
        let response = match sent(request.call()) {
            Ok(response) => response,
            // An empty object has no first byte.
            Err(r) if r.status == 416 => return Ok(()),
            Err(refusal) => return Err(refusal.into()),
        };
        let mut body = response.into_body().into_reader();
        let mut left = max.unwrap_or(u64::MAX);
        let mut buf = vec![0; 256 * 1024];
        while left > 0 {
            let want = usize::try_from(left).unwrap_or(buf.len()).min(buf.len());
            let n = body.read(&mut buf[..want])?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            on_bytes(n as u64)?;
            left -= n as u64;
        }
        Ok(())
    }

    fn upload(
        &self,
        path: &str,
        len: u64,
        data: &mut (dyn Read + Send),
        mut on_bytes: OnBytes,
    ) -> io::Result<()> {
        // Servers other than Amazon's may ignore `if-none-match`.
        if self.stat(path)?.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let mut data = Counted {
            data,
            on_bytes: &mut on_bytes,
        };
        if len <= PART {
            self.put(key(path), len, &mut data)
        } else {
            self.put_in_parts(key(path), len, &mut data)
        }
    }

    fn create_dir(&self, path: &str) -> io::Result<()> {
        if self.stat(path)?.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        self.put(&prefix(path), 0, &mut io::empty())
    }

    /// S3 can't rename: every object is copied, then the old ones deleted.
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        if self.stat(to)?.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let Some(stat) = self.stat(from)? else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let (from, to, keys) = if stat.is_dir {
            let keys = self.keys(&prefix(from))?.into_iter().map(|k| k.0).collect();
            (prefix(from), prefix(to), keys)
        } else {
            let key = key(from).to_owned();
            (key.clone(), key_of(to), vec![key])
        };
        let target = |key: &str| format!("{to}{}", &key[from.len()..]);
        for (i, key) in keys.iter().enumerate() {
            if let Err(err) = self.copy_object(key, &target(key)) {
                for key in &keys[..i] {
                    if let Err(err) = self.delete(&target(key)) {
                        log::warn!("could not clean up {}: {err}", target(key));
                    }
                }
                return Err(err);
            }
        }
        // Everything is at its new place; only now do the old ones go.
        keys.iter().try_for_each(|key| self.delete(key))
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        self.delete(key(path))
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        let marker = prefix(path);
        if self.keys(&marker)?.iter().any(|(key, _)| *key != marker) {
            return Err(io::ErrorKind::DirectoryNotEmpty.into());
        }
        self.delete(&marker)
    }

    fn trash_parent(&self) -> io::Result<String> {
        Ok(String::new())
    }
}

fn key_of(path: &str) -> String {
    key(path).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_aws_profiles_and_typed_keys() {
        let text = "[other]\naws_access_key_id = no\n[default]\n aws_access_key_id=ID\nregion = eu-west-1\n";
        let get = |profile, key| from_profile(text, profile, key);
        assert_eq!(get("default", "aws_access_key_id").as_deref(), Some("ID"));
        assert_eq!(get("other", "aws_access_key_id").as_deref(), Some("no"));
        assert_eq!(get("other", "region"), None);
        assert_eq!(
            from_profile("[profile work]\nregion = x", "work", "region").as_deref(),
            Some("x")
        );
        assert_eq!(parse_keys(" ID  secret\n").unwrap().key(), "ID");
        assert!(parse_keys("ID").is_none() && parse_keys("a b c").is_none());
    }

    #[test]
    fn copy_sources_name_the_bucket_in_both_url_styles() {
        for endpoint in [None, Some("http://localhost:9000")] {
            let b = bucket("photos", endpoint, "us-east-1").unwrap();
            let source = b.object_url("a b/c.txt");
            let host_style = b.object_url("").path() == "/";
            assert_eq!(host_style, endpoint.is_none());
            assert!(source.path().ends_with("/a%20b/c.txt"));
        }
    }
}
