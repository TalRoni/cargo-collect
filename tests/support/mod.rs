//! A fake crates.io for the end-to-end tests: a git index in a temporary folder and an HTTP
//! server on 127.0.0.1 that serves the crate files. No test uses the real network.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::thread;

/// Status, body and the announced `Content-Length` by path.
type Routes = Arc<Mutex<HashMap<String, (u16, Vec<u8>, usize)>>>;

/// Serves fixed responses by path and records every request.
struct Server {
    port: u16,
    routes: Routes,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind to loopback");
        let port = listener.local_addr().unwrap().port();
        let routes = Routes::default();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (thread_routes, thread_requests) = (routes.clone(), requests.clone());
        // The thread ends together with the test process.
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (routes, requests) = (thread_routes.clone(), thread_requests.clone());
                thread::spawn(move || respond(stream, &routes, &requests));
            }
        });
        Self {
            port,
            routes,
            requests,
        }
    }
}

fn respond(mut stream: TcpStream, routes: &Routes, requests: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    // Read the headers to the end, so that closing the socket does not reset the connection.
    let mut header = String::new();
    while reader.read_line(&mut header).unwrap_or(0) > 0 && header.trim() != "" {
        header.clear();
    }
    let path = request_line.split(' ').nth(1).unwrap_or("").to_owned();
    let (status, body, content_length) =
        routes
            .lock()
            .unwrap()
            .get(&path)
            .cloned()
            .unwrap_or((404, Vec::new(), 0));
    requests.lock().unwrap().push(path);
    let location = if (300..400).contains(&status) {
        format!("Location: {}\r\n", String::from_utf8_lossy(&body))
    } else {
        String::new()
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Test\r\n{location}Content-Length: {content_length}\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.write_all(&body);
}

/// One published version. Create it with [`FakeRegistry::publish`].
struct Release {
    name: String,
    version: String,
    deps: Vec<(String, String)>,
    checksum: String,
    yanked: bool,
}

impl Release {
    fn index_line(&self) -> String {
        let deps: Vec<String> = self
            .deps
            .iter()
            .map(|(name, req)| {
                format!(
                    r#"{{"name":"{name}","req":"{req}","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}}"#
                )
            })
            .collect();
        format!(
            r#"{{"name":"{}","vers":"{}","deps":[{}],"cksum":"{}","features":{{}},"yanked":{}}}"#,
            self.name,
            self.version,
            deps.join(","),
            self.checksum,
            self.yanked
        )
    }
}

/// The bytes the server sends for a crate file.
pub fn crate_bytes(name: &str, version: &str) -> Vec<u8> {
    format!("content of {name} {version}").into_bytes()
}

pub struct FakeRegistry {
    root: PathBuf,
    server: Server,
    releases: Vec<Release>,
}

impl FakeRegistry {
    /// `test_name` must be unique, because it names the temporary folder.
    pub fn new(test_name: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test_name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self {
            root,
            server: Server::start(),
            releases: Vec::new(),
        }
    }

    /// Publishes a version whose dependencies are `(name, requirement)` pairs.
    pub fn publish(&mut self, name: &str, version: &str, deps: &[(&str, &str)]) {
        let body = crate_bytes(name, version);
        self.releases.push(Release {
            name: name.to_owned(),
            version: version.to_owned(),
            deps: deps
                .iter()
                .map(|(name, req)| (name.to_string(), req.to_string()))
                .collect(),
            checksum: format!("{:x}", Sha256::digest(&body)),
            yanked: false,
        });
        self.respond_with(name, version, 200, &body);
    }

    pub fn publish_yanked(&mut self, name: &str, version: &str) {
        self.publish(name, version, &[]);
        self.releases.last_mut().unwrap().yanked = true;
    }

    /// Overrides what the server answers for a crate file. The index stays as it is.
    /// For a 3xx status, `body` is also the target of the redirect.
    pub fn respond_with(&self, name: &str, version: &str, status: u16, body: &[u8]) {
        self.server.routes.lock().unwrap().insert(
            download_path(name, version),
            (status, body.to_vec(), body.len()),
        );
    }

    /// Lets the server close the connection after half of the crate file.
    pub fn interrupt_download(&self, name: &str, version: &str) {
        let body = crate_bytes(name, version);
        let half = body[..body.len() / 2].to_vec();
        self.server
            .routes
            .lock()
            .unwrap()
            .insert(download_path(name, version), (200, half, body.len()));
    }

    /// How many times a crate file was requested.
    pub fn download_count(&self, name: &str, version: &str) -> usize {
        let path = download_path(name, version);
        let requests = self.server.requests.lock().unwrap();
        requests.iter().filter(|p| **p == path).count()
    }

    pub fn output_dir(&self) -> PathBuf {
        self.root.join("out")
    }

    /// Names of the finished `.crate` files, sorted.
    pub fn collected(&self) -> Vec<String> {
        self.output_files(".crate")
    }

    /// Names of the files in the output folder that end with `suffix`, sorted.
    pub fn output_files(&self, suffix: &str) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.output_dir()) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(suffix))
            .collect();
        names.sort();
        names
    }

    /// Writes the index, then runs the real binary with `args` plus `--output`.
    pub fn run(&self, args: &[&str]) -> Output {
        self.write_index();
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-collect"));
        command
            .args(args)
            .arg("--output")
            .arg(self.output_dir())
            .current_dir(&self.root)
            // An empty Cargo home, so that neither the user's config nor a cached index is used.
            .env("CARGO_HOME", self.root.join("cargo-home"));
        for proxy in ["http_proxy", "https_proxy", "all_proxy"] {
            command.env_remove(proxy).env_remove(proxy.to_uppercase());
        }
        command.output().expect("run cargo-collect")
    }

    /// Creates the git index and a Cargo config that replaces crates.io with it.
    fn write_index(&self) {
        let index = self.root.join("index");
        fs::create_dir_all(&index).unwrap();
        fs::write(
            index.join("config.json"),
            format!(
                r#"{{"dl":"http://127.0.0.1:{}/{{crate}}/{{version}}"}}"#,
                self.server.port
            ),
        )
        .unwrap();
        let mut files: HashMap<PathBuf, String> = HashMap::new();
        for release in &self.releases {
            let file = files.entry(index_path(&release.name)).or_default();
            file.push_str(&release.index_line());
            file.push('\n');
        }
        for (path, content) in files {
            let path = index.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        git(&index, &["init", "--quiet"]);
        // crates-index fetches the branch "master", whatever git's default branch is.
        git(&index, &["symbolic-ref", "HEAD", "refs/heads/master"]);
        git(&index, &["add", "--all"]);
        // A second run in the same test may have no changes to commit.
        git(
            &index,
            &["commit", "--quiet", "--allow-empty", "--message", "index"],
        );

        let config_dir = self.root.join(".cargo");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(
            config_dir.join("config.toml"),
            format!(
                "[source.crates-io]\nreplace-with = \"fake\"\n\n[source.fake]\nregistry = \"file://{}\"\n",
                index.display()
            ),
        )
        .unwrap();
    }
}

fn download_path(name: &str, version: &str) -> String {
    format!("/{name}/{version}")
}

/// The place of a crate in the index, see
/// <https://doc.rust-lang.org/cargo/reference/registry-index.html#index-files>.
fn index_path(name: &str) -> PathBuf {
    match name.len() {
        1 => ["1", name].iter().collect(),
        2 => ["2", name].iter().collect(),
        3 => ["3", &name[..1], name].iter().collect(),
        _ => [&name[..2], &name[2..4], name].iter().collect(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
