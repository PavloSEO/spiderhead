//! `cargo xtask package <macos|linux|windows>`: installers built from `target/dist/<version>/`.
use crate::dist::{self, dist_root, run_cmd, version, Opts, BINS, PACKAGE};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Entry point: `package <platform> [--target T]`.
pub fn run(args: &[String]) -> Result<(), String> {
    let platform = args.first().map(String::as_str).unwrap_or("");
    let o = dist::parse_opts(&args[1.min(args.len())..])?;
    match platform {
        "macos" if cfg!(target_os = "macos") => macos(&o),
        "linux" if cfg!(target_os = "linux") => linux(&o),
        "windows" if cfg!(windows) => windows(),
        "macos" | "linux" | "windows" => Err(format!(
            "`package {platform}` builds only on {platform} (see docs/COMPONENTS.md)"
        )),
        _ => Err("usage: cargo xtask package <macos|linux|windows>".into()),
    }
}

/// The package folder, built when missing, and the empty folder for installers.
fn folders(o: &Opts) -> Result<(PathBuf, PathBuf), String> {
    let package = dist_root().join(PACKAGE);
    if !package.join("MANIFEST.json").exists() {
        let target = o.target.iter().flat_map(|t| ["--target".into(), t.clone()]);
        dist::run(&target.collect::<Vec<String>>())?;
    }
    let out = dist_root().join("installers");
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    Ok((package, out))
}

fn sh(cmd: &str, args: &[&str]) -> Result<(), String> {
    run_cmd(Command::new(cmd).env("COPYFILE_DISABLE", "1").args(args))
}

fn write_exec(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Copy every file of `from` into `to`, creating it.
fn copy_files(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name();
        fs::copy(entry.path(), to.join(&name))
            .map_err(|e| format!("{}: {e}", name.to_string_lossy()))?;
    }
    Ok(())
}

/// macOS: a `.pkg` with the commands in `/usr/local/bin` and the docs.
fn macos(o: &Opts) -> Result<(), String> {
    let (package, out) = folders(o)?;
    let stage = dist_root().join("_stage-macos");
    let _ = fs::remove_dir_all(&stage);
    let root = stage.join("root/usr/local");
    copy_files(&package.join("bin"), &root.join("lib/spiderhead/bin"))?;
    copy_files(&package.join("docs"), &root.join("share/doc/spiderhead"))?;
    let scripts = stage.join("scripts");
    fs::create_dir_all(&scripts).map_err(|e| e.to_string())?;
    let mut links = String::from("#!/bin/sh\nmkdir -p /usr/local/bin\n");
    for (bin, _) in BINS {
        links.push_str(&format!(
            "ln -sf /usr/local/lib/spiderhead/bin/{bin} /usr/local/bin/{bin}\n"
        ));
    }
    write_exec(&scripts.join("postinstall"), &(links + "exit 0\n"))?;
    let arch = if is_arm(o) { "arm64" } else { "x86_64" };
    let pkg = out.join(format!("SpiderHead-{}-macos-{arch}.pkg", version()));
    let _ = fs::remove_file(&pkg);
    sh(
        "pkgbuild",
        &[
            "--root",
            &stage.join("root").to_string_lossy(),
            "--scripts",
            &scripts.to_string_lossy(),
            "--identifier",
            "com.spiderhead.cli",
            "--version",
            version(),
            "--install-location",
            "/",
            &pkg.to_string_lossy(),
        ],
    )?;
    let _ = fs::remove_dir_all(&stage);
    println!("==> package macos OK:\n    {}", pkg.display());
    Ok(())
}

/// Whether the build targets arm64: the `--target` triple when given, else the host.
fn is_arm(o: &Opts) -> bool {
    match &o.target {
        Some(t) => t.starts_with("aarch64"),
        None => cfg!(target_arch = "aarch64"),
    }
}

/// Linux: a `.tar.gz` (binaries, `profile.toml`, `install.sh`, checksums) and a `.deb`.
fn linux(o: &Opts) -> Result<(), String> {
    let (package, out) = folders(o)?;
    let arch = if is_arm(o) { "aarch64" } else { "x86_64" };
    let name = format!("spiderhead-{}-{PACKAGE}-linux-{arch}.tar.gz", version());
    let tar = out.join(name);
    sh(
        "tar",
        &[
            "-czf",
            &tar.to_string_lossy(),
            "-C",
            &dist_root().to_string_lossy(),
            PACKAGE,
        ],
    )?;
    println!("    {}", tar.display());
    deb(&package, &out, arch)?;
    println!("==> package linux OK (rpm: not planned)");
    Ok(())
}

/// `.deb`: real files in /usr/lib/spiderhead/bin, symlinks in /usr/bin.
fn deb(package: &Path, out: &Path, arch: &str) -> Result<(), String> {
    let v = version();
    let root = dist_root().join("_stage-linux/deb");
    let _ = fs::remove_dir_all(&root);
    copy_files(&package.join("bin"), &root.join("usr/lib/spiderhead/bin"))?;
    copy_files(
        &package.join("docs"),
        &root.join("usr/share/doc/spiderhead"),
    )?;
    let usr_bin = root.join("usr/bin");
    fs::create_dir_all(&usr_bin).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    for (bin, _) in BINS {
        let target = format!("/usr/lib/spiderhead/bin/{bin}");
        std::os::unix::fs::symlink(target, usr_bin.join(bin)).map_err(|e| e.to_string())?;
    }
    let deb_arch = if arch == "aarch64" { "arm64" } else { "amd64" };
    fs::create_dir_all(root.join("DEBIAN")).map_err(|e| e.to_string())?;
    fs::write(
        root.join("DEBIAN/control"),
        format!(
            "Package: spiderhead\nVersion: {v}\nSection: web\nPriority: optional\n\
             Architecture: {deb_arch}\nMaintainer: Pavel Barushka <noreply@spiderhead.dev>\n\
             Homepage: https://spiderhead.dev\n\
             Description: SEO toolkit: site crawler, log analyzer, project workspace\n\
             \x20SpiderHead command line and MCP server.\n"
        ),
    )
    .map_err(|e| e.to_string())?;
    let file = out.join(format!("spiderhead_{v}_{deb_arch}.deb"));
    sh(
        "dpkg-deb",
        &[
            "--build",
            "--root-owner-group",
            &root.to_string_lossy(),
            &file.to_string_lossy(),
        ],
    )?;
    println!("    {}", file.display());
    Ok(())
}

/// Windows: build the WiX source into an `.msi` (needs the `wix` tool).
fn windows() -> Result<(), String> {
    let (package, out) = folders(&Opts::default())?;
    sh(
        "wix",
        &[
            "build",
            "packaging/windows/spiderhead.wxs",
            "-d",
            &format!("BinDir={}", package.join("bin").display()),
            "-d",
            &format!("Version={}", version()),
            "-o",
            &out.join(format!("SpiderHead-{}.msi", version()))
                .to_string_lossy(),
        ],
    )
}
