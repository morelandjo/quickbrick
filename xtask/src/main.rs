//! Repo automation: `cargo xtask layers` and `cargo xtask ci`.

use anyhow::{Context, Result, bail};
use std::process::Command;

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

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("layers") => layers(),
        Some("ci") => ci(),
        _ => bail!("usage: cargo xtask <layers|ci>"),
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
}
