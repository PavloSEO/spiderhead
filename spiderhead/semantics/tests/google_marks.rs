//! Working statuses of Google phrases: mark-google writes, marks-google reads.

use serde_json::json;
use spiderhead_semantics::google::{import_google_csv, mark_google, marks_google, MarkFilter};
use spiderhead_semantics::store::Store;

fn setup(tag: &str) -> (Store, std::path::PathBuf) {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("gmarks-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let csv = dir.join("core-en.csv");
    std::fs::write(
        &csv,
        "keyword,sv,location\n\
         token development,900,US\n\
         crypto price,50000,US\n\
         dex development company,0,US\n\
         zk rollup development,,US\n",
    )
    .unwrap();
    let store = Store::open_memory().unwrap();
    import_google_csv(&store, &csv).unwrap();
    (store, dir)
}

fn all(store: &Store) -> serde_json::Value {
    marks_google(
        store,
        &MarkFilter {
            limit: 100,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn marks_from_rows_and_volume_states() {
    let (store, _) = setup("rows");
    let rows = vec![
        json!({"phrase": "Token  Development", "language": "en", "status": "kept",
               "label": "relevant", "page": "/services/token", "priority": "3"}),
        json!({"phrase": "crypto price", "language": "en", "status": "dropped", "label": "brand_nav"}),
        json!({"phrase": "not in core", "language": "en", "status": "kept"}),
    ];
    let r = mark_google(&store, None, Some(&rows), false).unwrap();
    assert_eq!(r["matched"], json!(2));
    assert_eq!(r["unknown"], json!(1));
    let doc = all(&store);
    assert_eq!(doc["total"], json!(4));
    let by = |k: &str, v: &str| {
        doc[k]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["value"] == json!(v))
            .map(|x| x["phrases"].clone())
    };
    assert_eq!(by("by_status", "kept"), Some(json!(1)));
    assert_eq!(by("by_status", "dropped"), Some(json!(1)));
    assert_eq!(by("by_status", "new"), Some(json!(2)));
    // Ads zero is hidden, a missing volume is no data: neither means no demand.
    assert_eq!(by("by_volume_state", "hidden"), Some(json!(1)));
    assert_eq!(by("by_volume_state", "no_data"), Some(json!(1)));
    assert_eq!(doc["pages"][0]["page"], json!("/services/token"));
    assert_eq!(doc["pages"][0]["priority"], json!(3));
    // The working core drops dropped/dead phrases.
    let work: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM v_g_work", [], |r| r.get(0))
        .unwrap();
    assert_eq!(work, 3);
    let audit: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM semantic_audit WHERE action='mark_google'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audit, 1);
}

#[test]
fn empty_fields_keep_values_and_dry_run_rolls_back() {
    let (store, dir) = setup("file");
    let file = dir.join("marks.tsv");
    std::fs::write(
        &file,
        "phrase\tlanguage\tstatus\tpage\tvolume_state\n\
         dex development company\ten\tkept\t/services/dex\thidden\n",
    )
    .unwrap();
    mark_google(&store, Some(&file), None, false).unwrap();
    let rows =
        vec![json!({"phrase": "dex development company", "language": "en", "status": "review"})];
    mark_google(&store, None, Some(&rows), false).unwrap();
    let doc = marks_google(
        &store,
        &MarkFilter {
            status: Some("review"),
            limit: 10,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(doc["items"][0]["page"], json!("/services/dex"));
    assert_eq!(doc["items"][0]["volume_state"], json!("hidden"));
    let drop =
        vec![json!({"phrase": "dex development company", "language": "en", "status": "dead"})];
    let r = mark_google(&store, None, Some(&drop), true).unwrap();
    assert_eq!(r["dry_run"], json!(true));
    let doc = marks_google(
        &store,
        &MarkFilter {
            status: Some("review"),
            limit: 10,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(doc["total"], json!(1));
}

#[test]
fn rejects_unknown_status() {
    let (store, _) = setup("bad");
    let rows = vec![json!({"phrase": "token development", "language": "en", "status": "junk"})];
    assert!(mark_google(&store, None, Some(&rows), false).is_err());
}
