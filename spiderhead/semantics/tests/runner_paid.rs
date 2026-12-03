//! Confirmed paid stages execute through the runner (injected fake providers),
//! honour `max_units`, journal their spend and price lookups, and the live
//! adapters translate the Yandex Cloud client without touching the network.

use std::path::PathBuf;

use serde_json::{json, Value};
use spiderhead_semantics::providers::{
    ExpandResult, FakeArsenkin, FakeDemand, FakePages, FakeSerp,
};
use spiderhead_semantics::runner::{self, Options, Provider};
use spiderhead_semantics::store::Store;

fn project(name: &str, extra_cfg: &str) -> String {
    let dir: PathBuf = std::env::temp_dir().join(format!("sem-paid-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let p = dir.to_string_lossy().into_owned();
    runner::execute("init", &p, &Options::defaults()).unwrap();
    std::fs::write(
        dir.join("project.yaml"),
        format!(
            "db: sya.db\nseeds_file: seeds.txt\nregions: [225]\nmin_base: 20\n\
             reexpand_floor: 40\nmax_depth: 0\nnum: 10\npreset: seo\n{extra_cfg}"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("seeds.txt"), "seo аудит сайта\nseo аудит цены\n").unwrap();
    p
}

fn confirmed() -> Options {
    Options {
        confirm_paid: true,
        ..Options::defaults()
    }
}

fn expansion(pool: &[(&str, i64)]) -> ExpandResult {
    ExpandResult {
        pool: pool.iter().map(|(k, v)| ((*k).to_string(), *v)).collect(),
        origin: Default::default(),
        results: pool.len() as i64,
        associations: 0,
    }
}

fn demand_for_seeds() -> FakeDemand {
    FakeDemand::default()
        .with_expand(
            "seo аудит сайта",
            "225",
            expansion(&[("seo аудит сайта цена", 90)]),
        )
        .with_expand(
            "seo аудит цены",
            "225",
            expansion(&[("seo аудит цены сайта", 70)]),
        )
}

#[test]
fn confirmed_collect_runs_the_stage_and_reports_calls() {
    let p = project(
        "collect",
        "yandex_wordstat_unit_price: 0.5\nprice_currency: RUB\n",
    );
    let mut demand = demand_for_seeds();
    let done =
        runner::execute_with("collect", &p, &confirmed(), Provider::Demand(&mut demand)).unwrap();
    assert_eq!(demand.calls.len(), 2);
    assert_eq!(done.result["mode"], json!("write"));
    assert_eq!(done.result["paid_calls_made"], json!(2));
    assert_eq!(done.result["spend"]["yandex_requests"], json!(2));
    // priced from the project config: upper bound of the confirmed range
    let money = &done.result["estimate"]["money_estimate"];
    assert_eq!(money["currency"], json!("RUB"));
    assert!(money["amount"].as_f64().unwrap() > 0.0);
    // the stage journal records the run
    let status = runner::execute("status", &p, &Options::defaults()).unwrap();
    assert!(status.result["stages"].to_string().contains("collect"));
}

#[test]
fn collect_max_units_stops_after_the_ceiling() {
    let p = project("collect-cap", "");
    let mut demand = demand_for_seeds();
    let options = Options {
        max_units: Some(1),
        ..confirmed()
    };
    let done =
        runner::execute_with("collect", &p, &options, Provider::Demand(&mut demand)).unwrap();
    assert_eq!(demand.calls.len(), 1);
    assert_eq!(done.result["paid_calls_made"], json!(1));
}

#[test]
fn estimate_without_price_has_null_money_and_a_reason() {
    let p = project("estimate", "");
    let options = Options {
        dry_run: true,
        ..Options::defaults()
    };
    let doc = runner::execute("collect", &p, &options).unwrap();
    assert_eq!(doc.result["estimate"]["money_estimate"], Value::Null);
    assert!(doc.result["estimate"]["money_unavailable_reason"]
        .as_str()
        .unwrap()
        .contains("yandex_wordstat_unit_price"));
}

#[test]
fn synonyms_above_max_units_refuses_before_any_call() {
    let p = project("syn-cap", "");
    std::fs::write(
        PathBuf::from(&p).join("synonyms.txt"),
        "seo анализ сайта\nseo проверка сайта\n",
    )
    .unwrap();
    let mut demand = FakeDemand::default();
    let options = Options {
        max_units: Some(1),
        ..confirmed()
    };
    let error = runner::execute_with("synonyms", &p, &options, Provider::Demand(&mut demand))
        .err()
        .expect("ceiling refusal");
    assert!(error.to_string().contains("above max_units=1"), "{error}");
    assert!(demand.calls.is_empty());
}

#[test]
fn confirmed_synonyms_calls_the_provider() {
    let p = project("syn", "");
    std::fs::write(PathBuf::from(&p).join("synonyms.txt"), "seo анализ сайта\n").unwrap();
    let mut demand = FakeDemand::default();
    let result = runner::execute_with("synonyms", &p, &confirmed(), Provider::Demand(&mut demand));
    // the unrecorded fake answers with a provider failure the stage journals; the call happened
    assert_eq!(demand.calls.len(), 1, "{:?}", result.as_ref().err());
}

fn seed_kept(p: &str, phrases: &[(&str, i64)]) {
    let db = PathBuf::from(p).join("sya.db");
    let store = Store::open(&db, false).unwrap();
    for (phrase, base) in phrases {
        store
            .upsert(phrase, Some(*base), 0, Some("import"), "225")
            .unwrap();
        store
            .set_status(phrase, "kept", Some("ok"), Some("clean"))
            .unwrap();
    }
    store.commit().unwrap();
}

#[test]
fn confirmed_exact_submits_an_arsenkin_task() {
    let p = project("exact", "");
    seed_kept(&p, &[("seo аудит сайта", 300), ("seo аудит цены", 200)]);
    let mut ars = FakeArsenkin::ready(
        json!({"task_id": 7, "cost": 3}),
        json!({"error": "not finished"}),
    );
    ars.configured = true;
    let done =
        runner::execute_with("exact", &p, &confirmed(), Provider::Arsenkin(&mut ars)).unwrap();
    assert_eq!(ars.submitted.len(), 1);
    assert_eq!(ars.submitted[0].0, "wordstat");
    assert_eq!(done.result["paid_calls_made"], json!(1));
    assert_eq!(done.result["spend"]["arsenkin"], json!(3));
}

#[test]
fn exact_above_max_units_refuses_before_any_task() {
    let p = project("exact-cap", "");
    let rows: Vec<(String, i64)> = (0..250)
        .map(|i| (format!("seo фраза номер {i}"), 300))
        .collect();
    let refs: Vec<(&str, i64)> = rows.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    seed_kept(&p, &refs);
    let mut ars = FakeArsenkin::ready(json!({"task_id": 1, "cost": 1}), json!({}));
    let options = Options {
        max_units: Some(2),
        ..confirmed()
    };
    let error = runner::execute_with("exact", &p, &options, Provider::Arsenkin(&mut ars))
        .err()
        .expect("ceiling refusal");
    assert!(error.to_string().contains("above max_units=2"), "{error}");
    assert!(ars.submitted.is_empty());
}

#[test]
fn confirmed_cluster_sends_the_batch_and_respects_the_ceiling() {
    let p = project("cluster", "");
    seed_kept(&p, &[("seo аудит сайта", 300), ("seo аудит цены", 200)]);
    let mut serp = FakeSerp::default();
    let capped = Options {
        max_units: Some(1),
        ..confirmed()
    };
    let error = runner::execute_with("cluster", &p, &capped, Provider::Serp(&mut serp))
        .err()
        .expect("ceiling refusal");
    assert!(error.to_string().contains("above max_units=1"), "{error}");
    assert!(serp.calls.is_empty());
    // unrecorded query: the stage fails after the provider was called exactly once
    let _ = runner::execute_with("cluster", &p, &confirmed(), Provider::Serp(&mut serp));
    assert_eq!(serp.calls.len(), 1);
    assert_eq!(serp.calls[0].0.len(), 2);
}

#[test]
fn mine_runs_through_a_page_parser() {
    let p = project("mine", "");
    let mut pages = FakePages::default();
    let done = runner::execute_with(
        "mine",
        &p,
        &Options::defaults(),
        Provider::Pages(&mut pages),
    )
    .unwrap();
    assert_eq!(done.result["stage"], json!("mine"));
}

#[test]
fn insights_stages_still_refuse_honestly() {
    let p = project("insights", "");
    let error = runner::execute("insights", &p, &Options::defaults())
        .err()
        .unwrap();
    assert!(error.to_string().contains("not yet available"));
}

#[test]
fn wrong_provider_kind_is_rejected() {
    let p = project("kind", "");
    let mut serp = FakeSerp::default();
    let error = runner::execute_with("collect", &p, &confirmed(), Provider::Serp(&mut serp))
        .err()
        .unwrap();
    assert!(error.to_string().contains("wrong provider kind"));
}

#[test]
fn run_quiet_estimates_without_confirmation_and_never_calls_a_provider() {
    let p = project("quiet", "");
    let doc = runner::run_quiet("collect", &p, &["collect"], false, &Options::defaults());
    assert_eq!(doc["ok"], json!(true));
    assert_eq!(doc["result"]["paid_calls_made"], json!(0));
}
