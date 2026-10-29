//! `cargo xtask dist`: a release build laid out for the installers, with a checksum manifest.
//!
//! Output: `target/dist/<version>/cli/{bin/,docs/,profile.toml,MANIFEST.json,SHA256SUMS,install.sh}`.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Name of the package; the updater looks for it in `profile.toml`.
pub const PACKAGE: &str = "cli";

/// Programs of the package, each built by its own crate.
pub const BINS: [(&str, &str); 2] = [
    ("spiderhead", "spiderhead-cli"),
    ("spiderhead-mcp", "spiderhead-mcp"),
];

/// Workspace version (xtask inherits it).
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Command-line options shared by `dist` and `package`.
#[derive(Default)]
pub struct Opts {
    /// Cross-compilation target triple.
    pub target: Option<String>,
}

/// Parse `--target T`.
pub fn parse_opts(args: &[String]) -> Result<Opts, String> {
    match args {
        [] => Ok(Opts::default()),
        [flag, target] if flag == "--target" => Ok(Opts {
            target: Some(target.clone()),
        }),
        _ => Err(format!("usage: [--target T], got {}", args.join(" "))),
    }
}

/// Run an external command, failing with its name on a non-zero exit.
pub fn run_cmd(cmd: &mut Command) -> Result<(), String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{name} failed: {s}")),
        Err(e) => Err(format!("{name}: {e}")),
    }
}

/// `target/dist/<version>` of the current checkout.
pub fn dist_root() -> PathBuf {
    PathBuf::from("target/dist").join(version())
}

fn exe(bin: &str, target: &Option<String>) -> String {
    let win = target
        .as_deref()
        .map_or(cfg!(windows), |t| t.contains("windows"));
    if win {
        format!("{bin}.exe")
    } else {
        bin.to_string()
    }
}

/// Lowercase hex SHA-256 of a file.
pub fn sha256_file(p: &Path) -> Result<String, String> {
    let bytes = fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Build the release binaries and assemble the package folder.
pub fn run(args: &[String]) -> Result<(), String> {
    let o = parse_opts(args)?;
    let mut build = Command::new("cargo");
    build.args(["build", "--release", "--locked"]);
    for (_, package) in BINS {
        build.args(["-p", package]);
    }
    if let Some(t) = &o.target {
        build.args(["--target", t]);
    }
    println!("==> cargo build --release");
    run_cmd(&mut build)?;
    let rel = match &o.target {
        Some(t) => PathBuf::from("target").join(t).join("release"),
        None => PathBuf::from("target/release"),
    };
    assemble(&rel, &o.target)?;
    println!("==> dist OK: {}", dist_root().display());
    Ok(())
}

/// Copy binaries and docs, write `profile.toml`, checksums and the manifest.
fn assemble(rel: &Path, target: &Option<String>) -> Result<(), String> {
    let dir = dist_root().join(PACKAGE);
    let _ = fs::remove_dir_all(&dir);
    let bin_dir = dir.join("bin");
    let docs = dir.join("docs");
    for folder in [&bin_dir, &docs] {
        fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    for (bin, _) in BINS {
        let name = exe(bin, target);
        fs::copy(rel.join(&name), bin_dir.join(&name))
            .map_err(|e| format!("{}: {e}", rel.join(&name).display()))?;
    }
    for (from, name) in [
        ("README.md", "README.md"),
        ("docs/COMPONENTS.md", "COMPONENTS.md"),
    ] {
        fs::copy(from, docs.join(name)).map_err(|e| format!("{from}: {e}"))?;
    }
    fs::copy("packaging/install.sh", dir.join("install.sh")).map_err(|e| e.to_string())?;
    let toml = format!(
        "# Written by `cargo xtask dist`; `spiderhead update` reads it.\n\
         profile = \"{PACKAGE}\"\nversion = \"{}\"\n",
        version()
    );
    fs::write(dir.join("profile.toml"), toml).map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    collect(&dir, &dir, &mut files)?;
    files.sort();
    let (mut sums, mut entries) = (String::new(), Vec::new());
    for rel_path in &files {
        let full = dir.join(rel_path);
        let sum = sha256_file(&full)?;
        let size = fs::metadata(&full).map_err(|e| e.to_string())?.len();
        sums.push_str(&format!("{sum}  {rel_path}\n"));
        entries.push(json!({"path": rel_path, "sha256": sum, "size": size}));
    }
    fs::write(dir.join("SHA256SUMS"), sums).map_err(|e| e.to_string())?;
    let manifest = json!({
        "version": version(),
        "profile": PACKAGE,
        "target": target.clone().unwrap_or_else(|| "host".into()),
        "files": entries,
    });
    let text = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    fs::write(dir.join("MANIFEST.json"), text + "\n").map_err(|e| e.to_string())?;
    println!("    {} ({} files)", dir.display(), files.len());
    Ok(())
}

/// Relative paths of all files under `dir` (excluding the generated checksum files).
fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    for e in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = e.map_err(|e| e.to_string())?.path();
        if path.is_dir() {
            collect(root, &path, out)?;
        } else if let Ok(r) = path.strip_prefix(root) {
            let s = r.to_string_lossy().replace('\\', "/");
            if s != "SHA256SUMS" && s != "MANIFEST.json" {
                out.push(s);
            }
        }
    }
    Ok(())
}
