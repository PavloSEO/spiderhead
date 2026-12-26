//! `test-site` serves sites with known defects; `load` crawls many of them at once.

use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use spiderhead_testsite::{Options, Site};

/// `--name N`, or `default`.
fn number(args: &[String], name: &str, default: usize) -> Result<usize, String> {
    match args.iter().position(|arg| arg == name) {
        None => Ok(default),
        Some(at) => args
            .get(at + 1)
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| format!("{name} needs a number")),
    }
}

fn start(args: &[String]) -> Result<Vec<Site>, String> {
    const KNOWN: [&str; 10] = [
        "--sites",
        "--pages",
        "--port",
        "--js",
        "--latency",
        "--limit",
        "--render",
        "--rate",
        "--binary",
        "--keep",
    ];
    if let Some(unknown) = args
        .iter()
        .find(|arg| arg.starts_with("--") && !KNOWN.contains(&arg.as_str()))
    {
        return Err(format!(
            "unknown option {unknown}; known: {}",
            KNOWN.join(" ")
        ));
    }
    let options = Options {
        pages: number(args, "--pages", 100)?,
        js_percent: number(args, "--js", 10)?,
        latency: Duration::from_millis(number(args, "--latency", 0)? as u64),
        max_per_second: number(args, "--limit", 0)? as u32,
        ..Options::default()
    };
    let port = number(args, "--port", 0)?;
    (0..number(args, "--sites", 1)?)
        .map(|n| {
            let port = if port == 0 { 0 } else { port + n };
            Site::start(port as u16, options.clone()).map_err(|e| format!("port {port}: {e}"))
        })
        .collect()
}

/// `cargo xtask test-site [--sites N] [--pages N] [--port P] [--js PERCENT] [--latency MS] [--limit N]`
pub fn serve(args: &[String]) -> Result<(), String> {
    let sites = start(args)?;
    for site in &sites {
        println!("{}", site.url());
    }
    println!("serving until Ctrl+C");
    loop {
        std::thread::park();
    }
}

struct Run {
    child: Child,
    scan: PathBuf,
    finished: Option<(Duration, bool)>,
}

/// `cargo xtask load [the options of test-site] [--rate N] [--render 1] [--binary PATH]`:
/// one crawl per site, all at once, with the memory and disk they take.
pub fn load(args: &[String]) -> Result<(), String> {
    let mut args = args.to_vec();
    if !args.iter().any(|arg| arg == "--sites") {
        args.extend(["--sites".to_owned(), "20".to_owned()]);
    }
    let sites = start(&args)?;
    let binary = args
        .iter()
        .position(|arg| arg == "--binary")
        .and_then(|at| args.get(at + 1))
        .map_or_else(|| PathBuf::from("target/release/spiderhead"), PathBuf::from);
    let rate = number(&args, "--rate", 0)?;
    let pages = number(&args, "--pages", 100)?;
    let rendering = number(&args, "--render", 0)? > 0;
    let work = std::env::temp_dir().join(format!("spiderhead-load-{}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let mut runs = Vec::new();
    for (n, site) in sites.iter().enumerate() {
        let scan = work.join(format!("site-{n}.sqlite"));
        let mut command = Command::new(&binary);
        command.args(["crawl-site", "--url", &site.url(), "--scan-out"]);
        command.arg(&scan);
        if rate == 0 {
            command.args(["--min-delay", "0"]);
        } else {
            command.args(["--max-urls-per-second", &rate.to_string()]);
        }
        if rendering {
            command.args(["--set", "rendering.mode=js"]);
        }
        let child = command
            .stdout(
                std::fs::File::create(work.join(format!("site-{n}.json")))
                    .map_err(|e| e.to_string())?,
            )
            .stderr(
                std::fs::File::create(work.join(format!("site-{n}.log")))
                    .map_err(|e| e.to_string())?,
            )
            .spawn()
            .map_err(|e| format!("{}: {e}", binary.display()))?;
        runs.push(Run {
            child,
            scan,
            finished: None,
        });
    }
    let (mut peak, mut last_line) = (0, Instant::now());
    while runs.iter().any(|run| run.finished.is_none()) {
        std::thread::sleep(Duration::from_millis(500));
        for run in runs.iter_mut().filter(|run| run.finished.is_none()) {
            if let Some(status) = run.child.try_wait().map_err(|e| e.to_string())? {
                run.finished = Some((started.elapsed(), status.success()));
            }
        }
        let memory = family_memory_mb(std::process::id());
        peak = peak.max(memory);
        if last_line.elapsed() >= Duration::from_secs(10) {
            last_line = Instant::now();
            println!(
                "{:>5} s  {:>8} requests  {:>5} refused  {:>3} of {} done  {memory} MB",
                started.elapsed().as_secs(),
                sites.iter().map(Site::served).sum::<u64>(),
                sites.iter().map(Site::refused).sum::<u64>(),
                runs.iter().filter(|run| run.finished.is_some()).count(),
                runs.len(),
            );
        }
    }
    let failed = runs
        .iter()
        .filter(|run| run.finished.is_none_or(|(_, ok)| !ok))
        .count();
    let served: u64 = sites.iter().map(Site::served).sum();
    let disk: u64 = runs
        .iter()
        .filter_map(|run| std::fs::metadata(&run.scan).ok())
        .map(|file| file.len())
        .sum();
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "{} crawls, {failed} failed: {served} requests in {seconds:.0} s, {:.0} per second; peak memory {peak} MB with browsers; scans {} MB",
        runs.len(),
        served as f64 / seconds,
        disk / 1_048_576
    );
    if rendering {
        let count = |key: &str| -> u64 {
            (0..runs.len())
                .filter_map(|n| std::fs::read(work.join(format!("site-{n}.json"))).ok())
                .filter_map(|text| serde_json::from_slice::<serde_json::Value>(&text).ok())
                .filter_map(|answer| answer["rendering"][key].as_u64())
                .sum()
        };
        println!(
            "browsers: {} pages rendered, {} not",
            count("pages_rendered"),
            count("pages_failed")
        );
    }
    // Every page is reachable, so fewer requests than pages means that pages were lost.
    let short = sites
        .iter()
        .filter(|site| site.served() < pages as u64)
        .count();
    if failed > 0 || short > 0 || args.iter().any(|arg| arg == "--keep") {
        println!("kept in {}", work.display());
    } else {
        let _ = std::fs::remove_dir_all(&work);
    }
    if failed > 0 {
        return Err(format!("{failed} crawls failed"));
    }
    if short > 0 {
        return Err(format!("{short} sites were crawled only in part"));
    }
    Ok(())
}

/// Resident memory of every descendant of `parent`; 0 where `ps` is not available.
fn family_memory_mb(parent: u32) -> u64 {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,rss="])
        .output()
    else {
        return 0;
    };
    let rows: Vec<[u64; 3]> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(|field| field.parse().ok());
            Some([fields.next()??, fields.next()??, fields.next()??])
        })
        .collect();
    let mut family = vec![u64::from(parent)];
    let mut total = 0;
    while let Some(pid) = family.pop() {
        for [child, _, memory] in rows.iter().filter(|row| row[1] == pid) {
            family.push(*child);
            total += memory;
        }
    }
    total / 1024
}
