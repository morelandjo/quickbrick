//! Repo automation: `cargo xtask layers`, `cargo xtask ci`, and `cargo xtask fetch-library`.

use anyhow::{Context, Result, bail};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Official LDraw parts library archive URL.
const LDRAW_COMPLETE_ZIP_URL: &str = "https://library.ldraw.org/library/updates/complete.zip";
/// Default local destination (inside the gitignored `/ldraw/` directory).
const DEFAULT_LIBRARY_DEST: &str = "ldraw/complete.zip";
/// ZIP local file header magic bytes (`PK\x03\x04`).
const ZIP_MAGIC: &[u8; 4] = b"PK\x03\x04";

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

fn has_zip_magic(path: &Path) -> Result<bool> {
    let mut file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut header = [0u8; 4];
    let n = file.read(&mut header)?;
    Ok(n == 4 && &header == ZIP_MAGIC)
}

fn fetch_library(args: &[String]) -> Result<()> {
    let opts = parse_fetch_args(args)?;
    if opts.dest.exists() && !opts.force {
        if has_zip_magic(&opts.dest)? {
            println!(
                "fetch-library: {} already exists (use --force to re-download)",
                opts.dest.display()
            );
            return Ok(());
        }
        eprintln!(
            "fetch-library: existing {} is not a valid zip; re-downloading",
            opts.dest.display()
        );
    }

    if let Some(parent) = opts.dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| format!("failed to create directory {}", parent.display()))?;
    }

    let part_path = opts.dest.with_extension("zip.part");
    println!(
        "fetch-library: downloading {LDRAW_COMPLETE_ZIP_URL} -> {}",
        opts.dest.display()
    );

    let response = ureq::get(LDRAW_COMPLETE_ZIP_URL)
        .call()
        .with_context(|| format!("GET {LDRAW_COMPLETE_ZIP_URL} failed"))?;
    let mut reader = response.into_body().into_reader();
    let mut out = File::create(&part_path).with_context(|| format!("failed to create {}", part_path.display()))?;
    let bytes = io::copy(&mut reader, &mut out).with_context(|| format!("failed to write {}", part_path.display()))?;
    out.flush()?;
    drop(out);

    if bytes == 0 || !has_zip_magic(&part_path)? {
        let _ = fs::remove_file(&part_path);
        bail!("downloaded file is empty or not a valid ZIP archive");
    }

    fs::rename(&part_path, &opts.dest)
        .with_context(|| format!("failed to move {} to {}", part_path.display(), opts.dest.display()))?;

    println!(
        "fetch-library: saved {} ({:.1} MiB)",
        opts.dest.display(),
        bytes as f64 / (1024.0 * 1024.0)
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
