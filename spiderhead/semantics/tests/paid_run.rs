//! Confirmed paid stages through the runner, with recorded providers instead of the network.

use std::cell::RefCell;
use std::path::Path;

use indexmap::IndexMap;
use serde_json::{json, Value};
use spiderhead_semantics::providers::*;
use spiderhead_semantics::runner::{execute, execute_with, Options};
use spiderhead_semantics::Error;

#[derive(Default)]
struct Recorded {
    demand: RefCell<FakeDemand>,
    offline: bool,
}

struct Offline;

impl SerpProvider for Offline {
    fn search_batch(
        &mut self,
        _queries: &[String],
        _region: &str,
        _groups: i64,
    ) -> Result<IndexMap<String, Value>, ProviderError> {
        Err(ProviderError::not_sent("cannot connect to search.test"))
    }
}

impl PaidProviders for Recorded {
    fn demand(&self, work: DemandWork<'_>) -> Result<Value, Error> {
        work(&mut *self.demand.borrow_mut())
    }
    fn serp(&self, work: SerpWork<'_>) -> Result<Value, Error> {
        assert!(self.offline);
        work(&mut Offline)
    }
    fn arsenkin(&self, _work: ArsenkinWork<'_>) -> Result<Value, Error> {
        unreachable!("no test uses it")
    }
}

fn project(seeds: &str) -> (tempfile::TempDir, String) {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("project.json"), "{}").unwrap();
    let name = folder.path().to_str().unwrap().to_owned();
    execute("init", &name, &Options::defaults()).unwrap();
    let file = find(folder.path(), "project.yaml")
        .expect("a semantic project")
        .with_file_name("seeds.txt");
    std::fs::write(file, seeds).unwrap();
    (folder, name)
}

fn find(folder: &Path, name: &str) -> Option<std::path::PathBuf> {
    let mut inside = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        if entry.file_name() == name {
            return Some(entry.path());
        }
        if entry.path().is_dir() {
            inside.push(entry.path());
        }
    }
    inside.iter().find_map(|folder| find(folder, name))
}

fn confirmed(max_seeds: i64) -> Options {
    let mut options = Options::defaults();
    options.confirm_paid = true;
    options.max_seeds = max_seeds;
    options
}

fn found(phrases: &[(&str, i64)]) -> ExpandResult {
    ExpandResult {
        pool: phrases.iter().map(|(p, n)| ((*p).into(), *n)).collect(),
        origin: phrases
            .iter()
            .map(|(p, _)| ((*p).into(), "results".into()))
            .collect(),
        results: phrases.len() as i64,
        associations: 0,
    }
}

#[test]
fn a_confirmed_collect_stores_what_it_finds_and_stops_at_the_ceiling() {
    let (_folder, name) = project("насос для воды\nремонт насосов\nкупить насос\n");
    let live = Recorded::default();
    {
        let mut demand = live.demand.borrow_mut();
        let answer = found(&[("дренажный насос", 5), ("насос для скважины", 7)]);
        *demand = std::mem::take(&mut *demand)
            .with_expand("насос для воды", "225", answer.clone())
            .with_expand("ремонт насосов", "225", answer);
    }
    let refused = execute_with("collect", &name, &confirmed(0), Some(&live)).unwrap_err();
    assert!(refused.to_string().contains("--max-seeds"), "{refused}");
    assert!(live.demand.borrow().calls.is_empty(), "nothing was paid");

    let done = execute_with("collect", &name, &confirmed(2), Some(&live)).unwrap();
    assert_eq!(done.result["result"]["expanded"], 2, "{}", done.result);
    assert_eq!(live.demand.borrow().calls.len(), 2);
    assert_eq!(done.result["counts"]["_total"], 4, "{}", done.result);
}

#[test]
fn an_unreachable_provider_stops_the_run_and_leaves_the_phrases_free() {
    let (_folder, name) = project("насос для воды\nремонт насосов\n");
    let live = Recorded::default();
    {
        let mut demand = live.demand.borrow_mut();
        *demand = std::mem::take(&mut *demand).fail_expand(
            "насос для воды",
            "225",
            ProviderError::not_sent("cannot connect to wordstat.test"),
        );
    }
    let done = execute_with("collect", &name, &confirmed(10), Some(&live)).unwrap();
    assert_eq!(
        done.result["state"], "stopped",
        "never told as a finished run"
    );
    let result = &done.result["result"];
    assert!(result["stopped"]
        .as_str()
        .unwrap()
        .contains("wordstat.test"));
    assert_eq!(result["blocked"], 0, "{result}");
    assert_eq!(
        live.demand.borrow().calls.len(),
        1,
        "one attempt, not one per phrase"
    );

    let mut again = confirmed(10);
    again.confirm_paid = false;
    again.resume = true;
    let estimate = execute("collect", &name, &again).unwrap();
    assert_eq!(
        estimate.result["estimate"]["blocked_items"], 0,
        "{}",
        estimate.result
    );
}

#[test]
fn a_cluster_run_without_a_connection_reserves_nothing() {
    let (folder, name) = project("");
    let base = find(folder.path(), "sya.db").expect("the base");
    let con = rusqlite::Connection::open(&base).unwrap();
    con.execute(
        "INSERT INTO phrases(norm,status,base) VALUES('купить насос','kept',90)",
        [],
    )
    .unwrap();
    let live = Recorded {
        offline: true,
        ..Recorded::default()
    };
    for _ in 0..2 {
        let error = execute_with("cluster", &name, &confirmed(0), Some(&live)).unwrap_err();
        assert!(error.to_string().contains("search.test"), "{error}");
    }
    let left: i64 = con
        .query_row("SELECT count(*) FROM serp_fetches", [], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_paid_stage_without_providers_says_so() {
    let (_folder, name) = project("насос\n");
    assert!(json!(execute("collect", &name, &confirmed(1))
        .unwrap_err()
        .to_string())
    .as_str()
    .unwrap()
    .contains("paid provider"));
}
