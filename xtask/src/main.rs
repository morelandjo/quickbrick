//! Repo automation: `cargo xtask layers`, `cargo xtask ci`, and `cargo xtask fetch-library`.

use anyhow::{Context, Result, bail};
use quickbrick_ldraw::{DownloadProgress, LDRAW_COMPLETE_ZIP_URL, download_zip_resumable, use_existing_library};
use std::path::PathBuf;
use std::process::Command;

/// Default local destination (inside the gitignored `/ldraw/` directory).
const DEFAULT_LIBRARY_DEST: &str = "ldraw/complete.zip";
/// Print a progress line every this many bytes.
const PROGRESS_STEP_BYTES: u64 = 10 * 1024 * 1024;

/// Layer of each workspace crate (low to high). Dependencies must go to a strictly lower layer.
const LAYERS: &[(&str, u8)] = &[
    ("quickbrick-core", 0),
    ("quickbrick-ldraw", 1),
    ("quickbrick-connect", 1),
    ("quickbrick-render", 2),
    ("quickbrick-mcp", 2),
    ("quickbrick", 3),
    ("quickbrick-cli", 3),
];

fn layer_of(name: &str) -> Option<u8> {
    LAYERS.iter().find(|(n, _)| *n == name).map(|(_, l)| *l)
}

/// Return a message for every dependency edge that is not strictly downward.
fn violations(metadata: &serde_json::Value) -> Result<Vec<String>> {
    let packages = metadata["packages"]
        .as_array()
        .context("metadata has no `packages` array")?;
    let mut out = Vec::new();
    for pkg in packages {
        let name = pkg["name"].as_str().context("package without name")?;
        if name == "xtask" {
            continue;
        }
        let Some(from) = layer_of(name) else {
            out.push(format!("{name}: not assigned to a layer in xtask/src/main.rs"));
            continue;
        };
        for dep in pkg["dependencies"].as_array().into_iter().flatten() {
            let dep_name = dep["name"].as_str().unwrap_or_default();
            if let Some(to) = layer_of(dep_name)
                && to >= from
            {
                out.push(format!(
                    "{name} (layer {from}) depends on {dep_name} (layer {to}); dependencies must point to a lower layer"
                ));
            }
        }
    }
    Ok(out)
}

fn layers() -> Result<()> {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .context("failed to run cargo metadata")?;
    if !output.status.success() {
        bail!("cargo metadata failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).context("invalid cargo metadata JSON")?;
    let bad = violations(&metadata)?;
    if bad.is_empty() {
        println!("layers: ok");
        return Ok(());
    }
    eprintln!("layers: architecture violation(s):");
    for v in &bad {
        eprintln!("  - {v}");
    }
    bail!("{} layer violation(s)", bad.len())
}

fn run_step(args: &[&str]) -> Result<()> {
    println!("==> cargo {}", args.join(" "));
    let status = Command::new("cargo")
        .args(args)
        .status()
        .context("failed to spawn cargo")?;
    if !status.success() {
        bail!("`cargo {}` failed", args.join(" "));
    }
    Ok(())
}

fn ci() -> Result<()> {
    run_step(&["fmt", "--all", "--check"])?;
    run_step(&["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])?;
    run_step(&["test", "--workspace"])?;
    layers()
}

#[derive(Debug, PartialEq, Eq)]
struct FetchOptions {
    dest: PathBuf,
    force: bool,
}

fn parse_fetch_args(args: &[String]) -> Result<FetchOptions> {
    let mut dest = PathBuf::from(DEFAULT_LIBRARY_DEST);
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--force" => {
                force = true;
                i += 1;
            }
            "--dest" => {
                let value = args.get(i + 1).context("missing path argument after `--dest`")?;
                dest = PathBuf::from(value);
                i += 2;
            }
            other => bail!("unknown argument for `fetch-library`: {other}"),
        }
    }
    Ok(FetchOptions { dest, force })
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Fetch the LDraw library through the shared resumable, verified downloader in
/// `quickbrick-ldraw` (timeouts, `.part` resume, full ZIP CRC verification).
fn fetch_library(args: &[String]) -> Result<()> {
    let opts = parse_fetch_args(args)?;
    if opts.dest.exists() && !opts.force {
        match use_existing_library(&opts.dest) {
            Ok(_) => {
                println!(
                    "fetch-library: {} already exists (use --force to re-download)",
                    opts.dest.display()
                );
                return Ok(());
            }
            Err(err) => eprintln!(
                "fetch-library: existing {} is not a valid library zip ({err}); re-downloading",
                opts.dest.display()
            ),
        }
    }

    println!(
        "fetch-library: downloading {LDRAW_COMPLETE_ZIP_URL} -> {}",
        opts.dest.display()
    );
    let mut next_report = PROGRESS_STEP_BYTES;
    let result = download_zip_resumable(LDRAW_COMPLETE_ZIP_URL, &opts.dest, |p: DownloadProgress| {
        if p.downloaded_bytes >= next_report {
            next_report = p.downloaded_bytes.saturating_add(PROGRESS_STEP_BYTES);
            match p.total_bytes {
                Some(total) => println!("fetch-library: {:.1} / {:.1} MiB", mib(p.downloaded_bytes), mib(total)),
                None => println!("fetch-library: {:.1} MiB", mib(p.downloaded_bytes)),
            }
        }
    })
    .with_context(|| format!("downloading {LDRAW_COMPLETE_ZIP_URL} failed (rerun to resume)"))?;

    println!(
        "fetch-library: saved {} ({:.1} MiB{})",
        result.path.display(),
        mib(result.bytes),
        if result.resumed { ", resumed" } else { "" }
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("layers") => layers(),
        Some("ci") => ci(),
        Some("fetch-library") => fetch_library(&args[2..]),
        _ => bail!("usage: cargo xtask <layers|ci|fetch-library [--dest PATH] [--force]>"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_upward_and_same_layer_deps() {
        let md = serde_json::json!({"packages": [
            {"name": "quickbrick-core", "dependencies": [{"name": "quickbrick-connect"}]},
            {"name": "quickbrick-ldraw", "dependencies": [{"name": "quickbrick-connect"}, {"name": "serde"}]},
            {"name": "quickbrick-mcp", "dependencies": [{"name": "quickbrick-core"}]},
        ]});
        assert_eq!(violations(&md).unwrap().len(), 2);
    }

    #[test]
    fn parses_fetch_library_args() {
        assert_eq!(
            parse_fetch_args(&[]).unwrap(),
            FetchOptions {
                dest: PathBuf::from(DEFAULT_LIBRARY_DEST),
                force: false,
            }
        );
        assert_eq!(
            parse_fetch_args(&[
                "--dest".to_string(),
                "/tmp/ldraw.zip".to_string(),
                "--force".to_string(),
            ])
            .unwrap(),
            FetchOptions {
                dest: PathBuf::from("/tmp/ldraw.zip"),
                force: true,
            }
        );
        assert!(parse_fetch_args(&["--dest".to_string()]).is_err());
        assert!(parse_fetch_args(&["--unknown".to_string()]).is_err());
    }
}
