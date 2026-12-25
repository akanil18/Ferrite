//! The S3 backend against a small S3 server in this process.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

use ferrite_core::jobs::CancelToken;
use ferrite_core::remote::{Backend, Connector, Location, Question};
use ferrite_core::settings::RemoteSettings;
use ferrite_remote::{Env, MemorySecrets, Remotes};

type Objects = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

struct Request {
    method: String,
    key: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn decode(text: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next().unwrap(), bytes.next().unwrap()];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).unwrap(), 16).unwrap());
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).unwrap()
}

fn read_request(stream: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    if stream.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut words = line.split(' ');
    let (method, target) = (words.next()?.to_owned(), words.next()?.to_owned());
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).ok()?;
        let Some((name, value)) = line.trim_end().split_once(": ") else {
            break;
        };
        headers.insert(name.to_lowercase(), value.to_owned());
    }
    let len = headers
        .get("content-length")
        .map_or(0, |l| l.parse().unwrap());
    assert!(
        !headers.contains_key("transfer-encoding"),
        "S3 needs a length"
    );
    let mut body = vec![0; len];
    stream.read_exact(&mut body).ok()?;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let query = query
        .split('&')
        .filter(|q| !q.is_empty())
        .map(|q| q.split_once('=').unwrap_or((q, "")))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect();
    let key = path.strip_prefix("/photos").expect("path style");
    Some(Request {
        method,
        key: decode(key.trim_start_matches('/')),
        query,
        headers,
        body,
    })
}

const NS: &str = r#"xmlns="http://s3.amazonaws.com/doc/2006-03-01/""#;

fn list(objects: &BTreeMap<String, Vec<u8>>, query: &HashMap<String, String>) -> String {
    let get = |k: &str| query.get(k).map_or("", String::as_str);
    let (prefix, delimiter, after) = (get("prefix"), get("delimiter"), get("continuation-token"));
    // Tiny pages, so paging is always exercised.
    let max = get("max-keys").parse::<usize>().unwrap().min(2);
    let mut rows = Vec::new();
    for (key, data) in objects.iter().filter(|(k, _)| k.starts_with(prefix)) {
        let rest = &key[prefix.len()..];
        let row = match rest.find('/').filter(|_| !delimiter.is_empty()) {
            Some(end) => {
                let common = format!("{prefix}{}", &rest[..=end]);
                let xml = format!("<CommonPrefixes><Prefix>{common}</Prefix></CommonPrefixes>");
                (common, xml)
            }
            None => (
                key.clone(),
                format!(
                    "<Contents><Key>{}</Key><Size>{}</Size>\
                     <LastModified>2026-12-01T10:00:00.000Z</LastModified></Contents>",
                    key.replace(' ', "%20"),
                    data.len()
                ),
            ),
        };
        if row.0.as_str() > after && !rows.contains(&row) {
            rows.push(row);
        }
    }
    let more = rows.len() > max;
    rows.truncate(max);
    let next = match rows.last().filter(|_| more) {
        Some((last, _)) => format!("<NextContinuationToken>{last}</NextContinuationToken>"),
        None => String::new(),
    };
    let rows: String = rows.into_iter().map(|r| r.1).collect();
    format!(
        "<ListBucketResult {NS}><EncodingType>url</EncodingType>{rows}<IsTruncated>{more}</IsTruncated>{next}</ListBucketResult>"
    )
}

fn answer(request: &Request, objects: &Objects) -> (u16, Vec<u8>) {
    let mut objects = objects.lock().unwrap();
    let error = |code: &str| {
        let xml = format!("<Error><Code>{code}</Code><Message>{code}!</Message></Error>");
        xml.into_bytes()
    };
    if !request.query["X-Amz-Credential"].starts_with("GOODID/") {
        return (403, error("InvalidAccessKeyId"));
    }
    let key = request.key.clone();
    let part = request.query.get("partNumber").cloned();
    match request.method.as_str() {
        "GET" if key.is_empty() => (200, list(&objects, &request.query).into_bytes()),
        "GET" => match objects.get(&key) {
            None => (404, error("NoSuchKey")),
            Some(data) => match request.headers.get("range") {
                Some(_) if data.is_empty() => (416, error("InvalidRange")),
                Some(range) => {
                    let end: usize = range.strip_prefix("bytes=0-").unwrap().parse().unwrap();
                    (206, data[..data.len().min(end + 1)].to_vec())
                }
                None => (200, data.clone()),
            },
        },
        "PUT" => {
            if let Some(source) = request.headers.get("x-amz-copy-source") {
                let signed = &request.query["X-Amz-SignedHeaders"];
                assert!(signed.contains("x-amz-copy-source"), "{signed}");
                let source = decode(source.strip_prefix("/photos/").unwrap());
                let data = objects[&source].clone();
                objects.insert(key, data);
                return (200, format!("<CopyObjectResult {NS}/>").into_bytes());
            }
            if let Some(number) = part {
                objects.insert(format!("\u{1}part{number:0>5}"), request.body.clone());
                return (200, Vec::new());
            }
            if objects.contains_key(&key) {
                assert_eq!(request.headers["if-none-match"], "*");
                return (412, error("PreconditionFailed"));
            }
            objects.insert(key, request.body.clone());
            (200, Vec::new())
        }
        "POST" if request.query.contains_key("uploads") => {
            let xml = format!(
                "<InitiateMultipartUploadResult {NS}><UploadId>up1</UploadId>\
                 </InitiateMultipartUploadResult>"
            );
            (200, xml.into_bytes())
        }
        "POST" => {
            let parts: Vec<String> = objects
                .keys()
                .filter(|k| k.starts_with('\u{1}'))
                .cloned()
                .collect();
            let whole = parts.iter().flat_map(|p| objects.remove(p).unwrap());
            let whole: Vec<u8> = whole.collect();
            objects.insert(key, whole);
            (
                200,
                format!("<CompleteMultipartUploadResult {NS}/>").into_bytes(),
            )
        }
        "DELETE" => {
            objects.remove(&key);
            (204, Vec::new())
        }
        other => panic!("unexpected {other}"),
    }
}

fn serve() -> (String, Objects) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let objects = Objects::default();
    let shared = Arc::clone(&objects);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let objects = Arc::clone(&shared);
            std::thread::spawn(move || {
                let mut stream = BufReader::new(stream.unwrap());
                while let Some(request) = read_request(&mut stream) {
                    let (status, body) = answer(&request, &objects);
                    let head = format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\netag: \"e\"\r\n\r\n",
                        body.len()
                    );
                    let out = stream.get_mut();
                    // 204 has no body, and no length either.
                    let head = if status == 204 {
                        "HTTP/1.1 204 X\r\n\r\n"
                    } else {
                        &head
                    };
                    out.write_all(head.as_bytes()).unwrap();
                    out.write_all(&body).unwrap();
                }
            });
        }
    });
    (endpoint, objects)
}

fn connect() -> (Arc<dyn Backend>, Objects) {
    let (endpoint, objects) = serve();
    let remotes = Remotes::new(Env {
        known_hosts: Path::new("unused").to_path_buf(),
        key_files: Vec::new(),
        agent: false,
        aws_files: None,
        secrets: Box::new(MemorySecrets::default()),
    });
    remotes.configure(&RemoteSettings {
        s3_endpoint: endpoint,
        s3_region: "us-east-1".into(),
    });
    let at = Location::parse(Path::new("s3://photos/2026")).unwrap();
    assert!(remotes.connect(&at).is_err());
    let question = remotes.question().unwrap();
    let ask = |rejected| Question::AccessKeys {
        server: "s3://photos".into(),
        rejected,
    };
    assert_eq!(question, ask(false));
    remotes.answer(&question, "BADID secret");
    assert!(remotes.connect(&at).is_err());
    assert_eq!(remotes.question().unwrap(), ask(true));
    remotes.answer(&question, "GOODID secret");
    (remotes.connect(&at).unwrap(), objects)
}

fn upload(s3: &dyn Backend, path: &str, data: &[u8]) -> std::io::Result<()> {
    s3.upload(path, data.len() as u64, &mut &*data, &mut |_| Ok(()))
}

#[test]
fn browses_reads_and_writes_a_bucket() {
    let (s3, objects) = connect();
    let cancel = CancelToken::new();
    for key in [
        "2026/a b.txt",
        "2026/b.txt",
        "2026/trip/1.jpg",
        "2026/trip/2.jpg",
        "x",
    ] {
        let data = format!("data of {key}").into_bytes();
        objects.lock().unwrap().insert(key.into(), data);
    }
    let names = |dir: &str| {
        let mut names: Vec<_> = s3
            .list(dir, &cancel)
            .unwrap()
            .into_iter()
            .map(|e| (e.name.clone(), e.is_dir()))
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(""), [("2026".into(), true), ("x".into(), false)]);
    let year = [("a b.txt", false), ("b.txt", false), ("trip", true)];
    assert_eq!(names("/2026"), year.map(|(n, d)| (n.to_owned(), d)));
    assert_eq!(
        s3.list("/nope", &cancel).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(s3.stat("/2026").unwrap().unwrap().is_dir);
    let file = s3.stat("/2026/a b.txt").unwrap().unwrap();
    assert!(!file.is_dir && file.len == 20 && file.modified.is_some());
    assert!(
        s3.stat("/2026/a").unwrap().is_none(),
        "only a prefix of a name"
    );

    let read = |path: &str, max| {
        let mut out = Vec::new();
        s3.download(path, max, &mut out, &mut |_| Ok(()))
            .map(|()| out)
    };
    assert_eq!(
        read("/2026/a b.txt", None).unwrap(),
        b"data of 2026/a b.txt"
    );
    assert_eq!(read("/x", Some(4)).unwrap(), b"data");
    assert!(read("/gone", None).is_err());

    // Writing never replaces, and an empty folder exists.
    upload(&*s3, "/new.txt", b"new").unwrap();
    let again = upload(&*s3, "/new.txt", b"other").unwrap_err();
    assert_eq!(again.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(objects.lock().unwrap()["new.txt"], b"new");
    upload(&*s3, "/empty.txt", b"").unwrap();
    assert_eq!(read("/empty.txt", Some(10)).unwrap(), b"");
    s3.create_dir("/box").unwrap();
    assert_eq!(names("/box"), []);

    // A folder moves with everything in it; folders with contents stay.
    assert!(s3.remove_dir("/2026/trip").is_err());
    s3.rename("/2026/trip", "/box/trip").unwrap();
    assert!(s3.rename("/x", "/new.txt").is_err());
    let keys: Vec<String> = objects.lock().unwrap().keys().cloned().collect();
    let expected = [
        "2026/a b.txt",
        "2026/b.txt",
        "box/",
        "box/trip/1.jpg",
        "box/trip/2.jpg",
        "empty.txt",
        "new.txt",
        "x",
    ];
    assert_eq!(keys, expected);
    s3.rename("/2026/a b.txt", "/c d.txt").unwrap();
    assert_eq!(read("/c d.txt", None).unwrap(), b"data of 2026/a b.txt");
}

#[test]
fn big_files_go_up_in_parts() {
    let (s3, objects) = connect();
    let data: Vec<u8> = (0..70u32 << 20).map(|i| (i % 253) as u8).collect();
    let mut sent = 0;
    s3.upload("/big", data.len() as u64, &mut &*data, &mut |n| {
        sent += n;
        Ok(())
    })
    .unwrap();
    assert_eq!(sent, data.len() as u64);
    assert!(objects.lock().unwrap()["big"] == data, "parts in order");
}
