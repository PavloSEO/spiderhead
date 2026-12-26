//! `site_scans`: all scans of one site in one file.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use spiderhead_store::site_file::{SiteFile, SiteScan};

use super::{failed, opt_bool, opt_int, opt_str};
use crate::error::ToolError;

fn refuse(message: impl Into<String>) -> ToolError {
    ToolError::Failed(message.into())
}

/// The site file: named outright, or the one of a project.
fn site_path(args: &Map<String, Value>) -> Result<PathBuf, ToolError> {
    if let Some(file) = opt_str(args, "file") {
        return Ok(file.into());
    }
    let project =
        opt_str(args, "project").ok_or_else(|| refuse("--file or --project is required"))?;
    let opened = spiderhead_projects::workspace::open_project(Path::new(project), None)
        .map_err(|error| refuse(error.to_string()))?;
    let root = opened["path"].as_str().unwrap_or(project);
    Ok(Path::new(root).join("site").join("scans.sqlite"))
}

/// Scan numbers as people write them: `7`, `#7`, `3,5,8-10`.
fn numbers(text: &str) -> Result<Vec<i64>, ToolError> {
    let bad = || {
        refuse(format!(
            "{text:?} is not a scan number; write 7 or 3,5,8-10"
        ))
    };
    let one = |part: &str| -> Result<i64, ToolError> {
        let number = part
            .trim()
            .trim_start_matches('#')
            .parse()
            .map_err(|_| bad())?;
        if number < 1 {
            return Err(bad());
        }
        Ok(number)
    };
    let mut all = Vec::new();
    for part in text.split(',') {
        match part.trim().split_once('-') {
            Some((from, to)) => {
                let (from, to) = (one(from)?, one(to)?);
                if to < from || to - from > 100_000 {
                    return Err(bad());
                }
                all.extend(from..=to);
            }
            None => all.push(one(part)?),
        }
    }
    all.sort_unstable();
    all.dedup();
    Ok(all)
}

fn bytes_of(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |file| file.len())
}

/// `site_scans`: list, add, take out, describe and delete the scans of a site file.
pub fn site_scans(args: &Value) -> Result<Value, ToolError> {
    let args = super::kwargs(args);
    let action = opt_str(&args, "action").unwrap_or("list");
    if action == "move" {
        return move_scans(&args);
    }
    let path = site_path(&args)?;
    if action != "add" && !path.is_file() {
        return Err(refuse(format!(
            "{} does not exist; add the first scan with --action add --scan FILE",
            path.display()
        )));
    }
    let need =
        |name: &str| opt_str(&args, name).ok_or_else(|| refuse(format!("{action} needs --{name}")));
    let single = || -> Result<i64, ToolError> {
        match numbers(need("number")?)?.as_slice() {
            [number] => Ok(*number),
            _ => Err(refuse(format!("{action} takes one scan number"))),
        }
    };
    let mut site = SiteFile::open(&path).map_err(failed)?;
    let mut answer = match action {
        "list" => {
            let scans = site.scans().map_err(failed)?;
            json!({"total": scans.len(), "scans": scans})
        }
        "add" => {
            let scan = Path::new(need("scan")?);
            if !scan.is_file() {
                return Err(refuse(format!("{} does not exist", scan.display())));
            }
            let number = site.put(scan).map_err(failed)?;
            if let Some(name) = opt_str(&args, "name") {
                site.describe(number, Some(name), None, None)
                    .map_err(failed)?;
            }
            let scan = find(&site, number)?;
            let running = scan.state == "running";
            let mut answer =
                json!({"scan": scan, "compared": "every row of the scan and its audit"});
            if running {
                answer["warning"] = json!(
                    "this scan has not ended: keep its file and add it again afterwards, it keeps the number"
                );
            }
            answer
        }
        "take" => {
            let (number, out) = (single()?, Path::new(need("out")?));
            site.take(number, out).map_err(failed)?;
            json!({"scan": find(&site, number)?, "out": out})
        }
        "describe" => {
            let number = single()?;
            let (name, note) = (opt_str(&args, "name"), opt_str(&args, "note"));
            let pin = match (opt_bool(&args, "pin"), opt_bool(&args, "unpin")) {
                (Some(true), Some(true)) => return Err(refuse("choose --pin or --unpin")),
                (Some(true), _) => Some(true),
                (_, Some(true)) => Some(false),
                _ => None,
            };
            if name.is_none() && note.is_none() && pin.is_none() {
                return Err(refuse("describe needs --name, --note, --pin or --unpin"));
            }
            site.describe(number, name, note, pin).map_err(failed)?;
            json!({"scan": find(&site, number)?})
        }
        "changes" => changes(&site, &args)?,
        "remove" => remove(&mut site, &args)?,
        _ => {
            return Err(refuse(
                "action must be list, add, move, take, describe, changes or remove",
            ))
        }
    };
    if let Some(answer) = answer.as_object_mut() {
        answer.insert("action".into(), action.into());
        answer.insert("file".into(), json!(path));
        answer.insert("file_bytes".into(), bytes_of(&path).into());
    }
    Ok(answer)
}

fn find(site: &SiteFile, number: i64) -> Result<SiteScan, ToolError> {
    let scans = site.scans().map_err(failed)?;
    scans
        .into_iter()
        .find(|scan| scan.number == number)
        .ok_or_else(|| refuse(format!("the site file has no scan #{number}")))
}

/// Move the scan files of a project into its site file: the plan, or with `apply` the work.
fn move_scans(args: &Map<String, Value>) -> Result<Value, ToolError> {
    if opt_str(args, "project").is_none() {
        return Err(refuse("move needs --project"));
    }
    let apply = opt_bool(args, "apply") == Some(true);
    if apply && spiderhead_projects::action_log::current_interface() == "mcp" {
        spiderhead_projects::permissions::require_mcp_allowed("scan.delete")
            .map_err(|error| refuse(error.to_string()))?;
    }
    let mut named = args.clone();
    named.remove("file");
    let file = site_path(&named)?;
    let project = file.ancestors().nth(2).unwrap_or(Path::new("."));
    let scans = spiderhead_store::site_file::move_in(project, apply).map_err(failed)?;
    let going = |scan: &&spiderhead_store::site_file::Moved| scan.result != "stays";
    let mut answer = json!({
        "action": "move",
        "applied": apply,
        "file": file,
        "file_bytes": bytes_of(&file),
        "files_moved": scans.iter().filter(going).count(),
        "bytes_moved": scans.iter().filter(going).map(|scan| scan.bytes).sum::<u64>(),
        "scans": scans,
    });
    if !apply {
        answer["next"] = json!(
            "repeat with --apply; each scan is stored and compared before its file is deleted"
        );
    }
    Ok(answer)
}

/// Longest list of changed links in one answer.
const CHANGES_SHOWN: usize = 200;

/// Repeated links that differ between two scans: those named, or the last two finished.
fn changes(site: &SiteFile, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let pair = match opt_str(args, "number") {
        Some(text) => numbers(text)?,
        None => {
            let mut last: Vec<i64> = site
                .scans()
                .map_err(failed)?
                .into_iter()
                .filter(|scan| scan.state == "finished")
                .map(|scan| scan.number)
                .take(2)
                .collect();
            last.reverse();
            last
        }
    };
    let [before, after] = pair[..] else {
        return Err(refuse("changes compares two finished scans: --number 3,7"));
    };
    let mut found = site.link_changes(before, after).map_err(failed)?;
    let total = found.changes.len();
    found.changes.truncate(CHANGES_SHOWN);
    let mut answer = json!(found);
    answer["total"] = json!(total);
    if found.pages < found.repeated_from {
        answer["warning"] = json!("the scans share too few pages with links to compare");
    }
    Ok(answer)
}

/// Show what would go; delete it only with `apply`.
fn remove(site: &mut SiteFile, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let (keep, days) = (
        opt_int(args, "keep_newest"),
        opt_int(args, "older_than_days"),
    );
    let chosen = match opt_str(args, "number") {
        Some(text) => {
            if keep.is_some() || days.is_some() {
                return Err(refuse(
                    "choose scans by --number or by age and count, not both",
                ));
            }
            numbers(text)?
                .into_iter()
                .map(|number| find(site, number))
                .collect::<Result<Vec<_>, _>>()?
        }
        None if keep.is_none() && days.is_none() => {
            return Err(refuse(
                "remove needs --number, --keep-newest or --older-than-days",
            ));
        }
        None => {
            let keep = usize::try_from(keep.unwrap_or(1))
                .map_err(|_| refuse("--keep-newest cannot be negative"))?;
            if days.is_some_and(|days| days < 0) {
                return Err(refuse("--older-than-days cannot be negative"));
            }
            site.deletable(keep, days).map_err(failed)?
        }
    };
    if opt_bool(args, "apply") != Some(true) {
        return Ok(json!({
            "applied": false,
            "would_remove": chosen,
            "next": "repeat with --apply to delete them; a deleted scan cannot be brought back",
        }));
    }
    if spiderhead_projects::action_log::current_interface() == "mcp" {
        spiderhead_projects::permissions::require_mcp_allowed("scan.delete")
            .map_err(|error| refuse(error.to_string()))?;
    }
    let going: Vec<i64> = chosen.iter().map(|scan| scan.number).collect();
    site.remove(&going).map_err(failed)?;
    Ok(json!({"applied": true, "removed": chosen}))
}

#[cfg(test)]
mod tests {
    use super::numbers;

    #[test]
    fn scan_numbers_are_read_as_written() {
        assert_eq!(numbers("#7").unwrap(), [7]);
        assert_eq!(numbers("5, 3,8-10,9").unwrap(), [3, 5, 8, 9, 10]);
        for wrong in ["", "0", "x", "9-8", "-3"] {
            assert!(numbers(wrong).is_err(), "{wrong}");
        }
    }
}
