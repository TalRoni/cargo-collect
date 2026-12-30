use anyhow::{anyhow, Context, Result};
use clap::Parser;
use crates_index::{Index, IndexConfig};
use futures::StreamExt;
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressFinish, ProgressStyle};
use itertools::Itertools;
use reqwest::header::{HeaderValue, USER_AGENT};
use reqwest::Client;
use semver::{Version as SemVersion, VersionReq};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use tokio::fs::create_dir_all;
use tracing::subscriber::set_global_default as set_global_subscriber;
use tracing::{info, warn};
use tracing_subscriber::fmt::time::SystemTime;
use tracing_subscriber::FmtSubscriber;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Cli {
    /// The crate name.
    #[arg(short = 'n', long)]
    crate_name: String,
    /// The version requirement of the crate can be =1.0.0 or ^1.0 (see semver.org).
    #[arg(short = 'v', long)]
    crate_version_req: Option<String>,
    /// The output folder to put all crate files.
    #[arg(short = 'o', long, default_value = "deps")]
    output: PathBuf,
}

#[derive(Debug, Hash, PartialEq, Eq)]
struct Package {
    path: PathBuf,
    url: String,
    checksum: Vec<u8>,
}

impl Package {
    pub fn new(path: PathBuf, url: String, checksum: Vec<u8>) -> Self {
        Self {
            path,
            url,
            checksum,
        }
    }
}

/// Removes the `.part`, `.notfound` or `.badsha256` file of a crate, if there is one.
fn remove_leftover(crate_path: &Path, extension: &str) {
    // Earlier versions wrote two dots before the extension.
    for extension in [extension.to_owned(), format!(".{extension}")] {
        let path = crate_path.with_extension(extension);
        if let Err(err) = std::fs::remove_file(&path) {
            if err.kind() != ErrorKind::NotFound {
                warn!("Can't remove {}: {err}", path.display());
            }
        }
    }
}

pub fn move_if_exists(from: &Path, to: &Path) -> Result<()> {
    if from.exists() {
        std::fs::rename(from, to)?;
    }
    Ok(())
}

/// Downloads a crate file and removes the files that no longer apply: after a failure the `.part`
/// file, after a success also the `.notfound` and `.badsha256` files of earlier runs.
async fn download_crate(
    client: &Client,
    url: &str,
    path: &Path,
    hash: &[u8],
    user_agent: &HeaderValue,
    pb: &ProgressBar,
) -> Result<()> {
    let result = download_to_path(client, url, path, hash, user_agent, pb).await;
    remove_leftover(path, "part");
    if result.is_ok() {
        remove_leftover(path, "notfound");
        remove_leftover(path, "badsha256");
    }
    result
}

async fn download_to_path(
    client: &Client,
    url: &str,
    path: &Path,
    hash: &[u8],
    user_agent: &HeaderValue,
    pb: &ProgressBar,
) -> Result<()> {
    pb.set_message(format!(
        "Downloading {}",
        path.file_name().unwrap().to_str().unwrap()
    ));
    let mut http_res = client
        .get(url)
        .header(USER_AGENT, user_agent)
        .send()
        .await?;
    create_dir_all(path.parent().unwrap()).await?;
    let part_path = path.with_extension("part");

    let mut hasher = Sha256::new();
    {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&part_path)?;
        let status = http_res.status();
        if status == 403 || status == 404 {
            let forbidden_path = path.with_extension("notfound");
            let text = http_res.text().await?;
            std::fs::write(
                forbidden_path,
                format!("Server returned {}: {}", status, text),
            )?;
            return Err(anyhow!(
                "Crate not found: {}, {}, {}",
                status.as_u16(),
                url.to_string(),
                text
            ));
        }
        if status != 200 {
            return Err(anyhow!("Server returned HTTP status {status}: {url}"));
        }

        while let Some(chunk) = http_res.chunk().await? {
            hasher.update(&chunk);
            f.write_all(&chunk)?;
        }
    }

    let f_hash = hasher.finalize();

    if f_hash.as_slice() == hash {
        move_if_exists(&part_path, path)?;
        Ok(())
    } else {
        let badsha_path = path.with_extension("badsha256");
        std::fs::write(badsha_path, f_hash)?;
        Err(anyhow!(
            "Mismatched Hash: expected: {:x?} actual: {:x}",
            hash,
            f_hash
        ))
    }
}

async fn find_highest_requirement_version(
    index: &Index,
    index_config: &IndexConfig,
    packages: &mut HashSet<Package>,
    folder_path: &Path,
    crate_name: &str,
    crate_version_req: &str,
    pb: &ProgressBar,
) -> Result<Vec<(String, String)>> {
    pb.set_message(crate_name.to_owned());
    let krate = index
        .crate_(crate_name)
        .ok_or_else(|| anyhow!("Crate not found"))?;
    let version_req = VersionReq::parse(crate_version_req)?;
    let versions = krate
        .versions()
        .iter()
        .filter_map(|version| {
            let semversion = SemVersion::parse(version.version()).unwrap_or_else(|e| {
                warn!(
                    "Skipped, Can't parse the crate version: {}-{}, {e}",
                    crate_name,
                    version.version()
                );
                SemVersion::new(0, 0, 0)
            });
            if version_req.matches(&semversion) {
                Some((version, semversion))
            } else {
                None
            }
        })
        .sorted_unstable_by_key(|(_, semversion)| semversion.clone())
        .rev()
        .collect_vec();

    // Take the highest matched version that not yanked if it's exists. otherwise take the highest yanked version.
    let version = versions
        .iter()
        .find(|(v, _)| !v.is_yanked())
        .or(versions.first());

    if let Some((version, _)) = version {
        let url = version
            .download_url(index_config)
            .ok_or_else(|| anyhow!("Can't generate download url for crate: {}", crate_name))?;
        let pkg = Package::new(
            folder_path.join(format!("{}-{}.crate", crate_name, version.version())),
            url,
            version.checksum().to_vec(),
        );

        // If the package already processed skip thier dependencies.
        if packages.insert(pkg) {
            pb.inc(1);
            Ok(version
                .dependencies()
                .iter()
                .map(|dep| (dep.crate_name().to_owned(), dep.requirement().to_owned()))
                .collect_vec())
        } else {
            Ok(vec![])
        }
    } else {
        Err(anyhow!(
            "Relevant version for crate {} was not found. version_req: {}, versions: {:?}",
            crate_name,
            version_req,
            krate
                .versions()
                .iter()
                .filter(|v| !v.is_yanked())
                .map(|v| {
                    let semv = SemVersion::parse(v.version()).unwrap();
                    format!("{}: {}", v.version(), version_req.matches(&semv))
                })
                .collect_vec()
        ))
    }
}

fn progress_spinner() -> Result<ProgressBar> {
    Ok(
        ProgressBar::with_draw_target(None, ProgressDrawTarget::stderr()).with_style(
            ProgressStyle::with_template("{spinner:.green} {pos} - {msg}")?,
        ),
    )
}

fn progress_bar(size: usize) -> ProgressBar {
    ProgressBar::new(size as u64)
        .with_style(
            ProgressStyle::with_template(
                "{spinner:.green} {msg} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {pos}/{len} ({eta})",
                )
                .expect("template is correct")
                .progress_chars("#>-"),
        )
        .with_finish(ProgressFinish::AndLeave)
}

/// Downloads all packages. If some fail, the others still finish, and the error names each failed one.
async fn download_packages(packages: HashSet<Package>) -> Result<()> {
    info!("Downloading {} crates", packages.len());
    let client = Client::new();
    let user_agent = HeaderValue::from_str(&format!("CargoCollect/{}", env!("CARGO_PKG_VERSION")))?;
    let pb = progress_bar(packages.len());

    let tasks = futures::stream::iter(packages)
        .map(|pkg| {
            let pb = pb.clone();
            let client = client.clone();
            let user_agent = user_agent.clone();
            tokio::spawn(async move {
                download_crate(
                    &client,
                    &pkg.url,
                    &pkg.path,
                    &pkg.checksum,
                    &user_agent,
                    &pb,
                )
                .await
                .map_err(|err| {
                    // The file name without ".crate" is the crate name and version.
                    let crate_id = pkg.path.file_stem().unwrap().to_string_lossy();
                    format!("{crate_id}: {err}")
                })?;
                pb.inc(1);
                Ok::<_, String>(())
            })
        })
        .buffer_unordered(16)
        .collect::<Vec<_>>()
        .await;

    let total = tasks.len();
    let failures = tasks
        .into_iter()
        .filter_map(|t| t.unwrap().err())
        .sorted()
        .collect_vec();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "Can't download {} of {} crates:\n  {}",
            failures.len(),
            total,
            failures.join("\n  ")
        ))
    }
}

async fn collect_packages(
    index: &Index,
    crate_name: String,
    crate_version_req: String,
    output: &Path,
) -> Result<HashSet<Package>> {
    // Collect all dependencies recursively.
    let mut worklist = vec![(crate_name, crate_version_req)];
    let mut packages = HashSet::new();
    let index_config = index.index_config()?;
    let pb = progress_spinner()?;
    info!("Collect dependencies recursively...");
    while let Some((crate_name, crate_version_req)) = worklist.pop() {
        let deps = find_highest_requirement_version(
            index,
            &index_config,
            &mut packages,
            output,
            &crate_name,
            &crate_version_req,
            &pb,
        )
        .await?;
        worklist.extend(deps);
    }
    Ok(packages)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var("RUST_LOG", "info")
    }
    env_logger::init();
    let subscriber = FmtSubscriber::builder().with_timer(SystemTime).finish();
    set_global_subscriber(subscriber).context("failed to set tracing subscriber")?;

    // Skip collect subcommand keyword for using with cargo.
    let args = std::env::args().collect_vec();
    let args = if args.get(1).map(|a| a == "collect").unwrap_or(false) {
        Cli::parse_from(&args[1..])
    } else {
        Cli::parse()
    };

    let index = Index::new_cargo_default()?;

    // Take the version requirement from args if exists,
    // otherwise define the highest normal version as the version req.
    let version_req = if let Some(version_req) = args.crate_version_req {
        version_req
    } else {
        let krate = index
            .crate_(&args.crate_name)
            .ok_or_else(|| anyhow!("Crate not found"))?;
        krate
            .highest_normal_version()
            .unwrap_or(krate.highest_version())
            .version()
            .to_owned()
    };

    // Collect the dependencies recursively.
    let packages = collect_packages(
        &index,
        args.crate_name.to_owned(),
        version_req,
        &args.output,
    )
    .await?;

    // Download all crates in parallel.
    download_packages(packages).await?;
    Ok(())
}
