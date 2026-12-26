use super::*;

/// Real scans kept for other tests, of several versions and shapes.
fn scans() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            let name = name.to_string_lossy();
            if path.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    folders.push(path);
                }
            } else if name.ends_with(".sqlite") && !name.contains("audit-v2") {
                let is_scan = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .and_then(|con| {
                        con.query_row("SELECT lifecycle FROM scan WHERE singleton=1", [], |_| {
                            Ok(())
                        })?;
                        con.query_row("SELECT count(*) FROM links", [], |_| Ok(()))
                    });
                if is_scan.is_ok() {
                    found.push(path);
                }
            }
        }
    }
    found.sort();
    found
}

/// Schema, header and rows of a database, in stored order.
fn content(path: &Path) -> Vec<String> {
    let con = read_only(path).unwrap();
    let mut all: Vec<String> = ["application_id", "user_version", "page_size"]
        .iter()
        .map(|name| pragma(&con, name).unwrap().to_string())
        .collect();
    let mut read = con
        .prepare("SELECT name, type, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
        .unwrap();
    let objects: Vec<(String, String, String)> = read
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for (name, kind, sql) in objects {
        if kind == "table" {
            let (_, rows, digest) = each_row(&con, &name, &mut |_| Ok(())).unwrap();
            all.push(format!("{name} {rows} {digest}"));
        }
        all.push(sql);
    }
    all
}

/// A copy, because fixtures may be read by other tests at the same time.
fn copy(from: &Path, to: &Path) {
    std::fs::copy(from, to).unwrap();
    let audit = audit_v2_path(from);
    if audit.is_file() {
        std::fs::copy(audit, audit_v2_path(to)).unwrap();
    }
}

#[test]
fn every_kind_of_scan_comes_back_as_it_was() {
    let work = tempfile::tempdir().unwrap();
    let mut site = SiteFile::open(&work.path().join("site/scans.sqlite")).unwrap();
    let (mut stored, mut links, mut audits) = (Vec::new(), 0, 0);
    for (n, path) in scans().iter().enumerate() {
        let scan = work.path().join(format!("in{n}.sqlite"));
        copy(path, &scan);
        let no = site
            .put(&scan)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        stored.push((no, scan));
    }
    assert!(stored.len() > 20, "{} scans", stored.len());
    // The same scan twice keeps its number, so only the last file of a number counts.
    let last: std::collections::BTreeMap<_, _> = stored.into_iter().collect();
    assert_eq!(site.scans().unwrap().len(), last.len());
    for (no, scan) in last {
        let out = work.path().join(format!("out{no}.sqlite"));
        site.take(no, &out).unwrap();
        assert_eq!(content(&out), content(&scan), "{}", scan.display());
        let (audit, back) = (audit_v2_path(&scan), audit_v2_path(&out));
        assert_eq!(audit.is_file(), back.is_file());
        if audit.is_file() {
            assert_eq!(content(&back), content(&audit));
            audits += 1;
        }
        links += read_only(&out)
            .unwrap()
            .query_row("SELECT count(*) FROM links", [], |row| row.get::<_, i64>(0))
            .unwrap();
        assert!(site.take(no, &out).is_err(), "an existing file is kept");
    }
    assert!(links > 100 && audits > 0, "{links} links, {audits} audits");
}

#[test]
fn deleting_a_scan_leaves_the_others_whole() {
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("scans.sqlite");
    let mut site = SiteFile::open(&path).unwrap();
    let mut numbers = std::collections::BTreeMap::new();
    for (n, from) in scans().iter().enumerate() {
        let scan = work.path().join(format!("in{n}.sqlite"));
        copy(from, &scan);
        numbers.insert(site.put(&scan).unwrap(), scan);
    }
    let all: Vec<i64> = numbers.keys().copied().collect();
    let keep = all[all.len() / 2];
    site.describe(keep, Some("before the move"), None, Some(true))
        .unwrap();
    assert!(site.remove(&[keep]).is_err(), "a pinned scan stays");
    let gone: Vec<i64> = all.iter().copied().filter(|no| *no != keep).collect();
    let before = std::fs::metadata(&path).unwrap().len();
    site.remove(&gone).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() < before);
    let left = site.scans().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(
        (left[0].number, left[0].name.as_str()),
        (keep, "before the move")
    );
    let out = work.path().join("out.sqlite");
    site.take(keep, &out).unwrap();
    assert_eq!(content(&out), content(&numbers[&keep]));
    // A number is never given twice.
    let again = site.put(&numbers[&gone[0]]).unwrap();
    assert!(again > *all.last().unwrap());
}

#[test]
fn a_damaged_chunk_is_an_error() {
    let work = tempfile::tempdir().unwrap();
    let mut site = SiteFile::open(&work.path().join("scans.sqlite")).unwrap();
    let scan = work.path().join("scan.sqlite");
    copy(&scans()[0], &scan);
    let no = site.put(&scan).unwrap();
    site.con
        .execute("UPDATE tables SET digest='0' WHERE name='pages'", [])
        .unwrap();
    let out = work.path().join("out.sqlite");
    let error = site.take(no, &out).unwrap_err().to_string();
    assert!(error.contains("pages"), "{error}");
    assert!(!out.exists());
}

#[test]
fn another_database_is_not_a_site_file() {
    let work = tempfile::tempdir().unwrap();
    let scan = work.path().join("scan.sqlite");
    copy(&scans()[0], &scan);
    assert!(!SiteFile::is_site_file(&scan));
    assert!(SiteFile::open(&scan).is_err());
}

#[test]
fn page_sources_share_a_dictionary_and_come_back_byte_for_byte() {
    let work = tempfile::tempdir().unwrap();
    let scan = work.path().join("scan.sqlite");
    copy(&scans()[0], &scan);
    let con = Connection::open(&scan).unwrap();
    let mut stored = 0;
    for n in 0..300u64 {
        let words: String = (0..200)
            .map(|k| format!("<li>word {}</li>", (n * 7919 + k * k * 31) % 5000))
            .collect();
        let page = format!("<!doctype html><title>Page {n}</title><nav>the same menu</nav>{words}");
        let body = crate::bodies::encode_body(page.as_bytes()).unwrap();
        stored += body.stored_bytes;
        con.execute(
            "INSERT INTO bodies(sha256, codec, decoded_bytes, stored_bytes, data) VALUES(?1,?2,?3,?4,?5)",
            params![body.sha256, body.codec, body.decoded_bytes, body.stored_bytes, body.data],
        )
        .unwrap();
    }
    con.close().unwrap();
    let mut site = SiteFile::open(&work.path().join("scans.sqlite")).unwrap();
    let no = site.put(&scan).unwrap();
    let (packed, bytes): (i64, i64) = site
        .con
        .query_row(
            "SELECT count(*), sum(length(data)) FROM bodies WHERE dictionary_id IS NOT NULL",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(
        packed >= 300 && bytes < stored,
        "{packed} packed, {bytes} of {stored}"
    );
    let out = work.path().join("out.sqlite");
    site.take(no, &out).unwrap();
    assert_eq!(content(&out), content(&scan));
}

/// A scan of ten pages with a menu of `links` (address, text) on the first `on` pages.
fn with_menu(folder: &Path, name: &str, on: i64, links: &[(&str, &str)]) -> PathBuf {
    let path = folder.join(format!("{name}.sqlite"));
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/golden/raw-scans/canonical-hreflang/scan.sqlite"),
        &path,
    );
    let con = Connection::open(&path).unwrap();
    con.execute("UPDATE scan SET scan_uuid=?1", [format!("uuid-{name}")])
        .unwrap();
    for (seq, (url, anchor)) in links.iter().enumerate() {
        con.execute("INSERT OR IGNORE INTO urls(url) VALUES(?1)", [url])
            .unwrap();
        con.execute(
            "INSERT INTO links(source_url_id, destination_url_id, source_document_id, ordinal, \
             anchor, raw_href, evidence_representation, anchor_source, nofollow, position, \
             rel_json, target) \
             SELECT source_url_id, (SELECT url_id FROM urls WHERE url=?1), \
             max(source_document_id), 1000+?2, ?3, ?1, max(evidence_representation), \
             max(anchor_source), 0, 'nav', '[]', '' FROM links WHERE source_url_id IN \
             (SELECT DISTINCT source_url_id FROM links ORDER BY 1 LIMIT ?4) GROUP BY source_url_id",
            params![url, seq as i64, anchor, on],
        )
        .unwrap();
    }
    path
}

#[test]
fn changes_of_a_menu_are_named() {
    let work = tempfile::tempdir().unwrap();
    let mut site = SiteFile::open(&work.path().join("scans.sqlite")).unwrap();
    let home = "https://menu.test/";
    let old = [
        (home, "Home"),
        ("https://menu.test/price", "Prices"),
        ("https://menu.test/blog", "Blog"),
        ("https://menu.test/jobs", "Jobs"),
    ];
    let new = [
        (home, "Home"),
        ("https://menu.test/price", "Plans"),
        ("https://menu.test/news", "Blog"),
        ("https://menu.test/help", "Help"),
    ];
    for scan in [
        with_menu(work.path(), "old", 10, &old),
        with_menu(work.path(), "same", 10, &old),
        with_menu(work.path(), "new", 10, &new),
        with_menu(work.path(), "part", 5, &new),
    ] {
        site.put(&scan).unwrap();
    }
    let quiet = site.link_changes(1, 2).unwrap();
    assert!(quiet.changes.is_empty(), "{:?}", quiet.changes);
    assert_eq!(quiet.pages, 10);

    let found = site.link_changes(1, 3).unwrap();
    let said: Vec<_> = found
        .changes
        .iter()
        .map(|c| {
            (
                c.change,
                c.url.as_str(),
                c.anchor.as_str(),
                c.was.as_deref(),
            )
        })
        .collect();
    for wanted in [
        ("added", "https://menu.test/help", "Help", None),
        ("removed", "https://menu.test/jobs", "Jobs", None),
        (
            "renamed",
            "https://menu.test/price",
            "Plans",
            Some("Prices"),
        ),
        (
            "retargeted",
            "https://menu.test/news",
            "Blog",
            Some("https://menu.test/blog"),
        ),
    ] {
        assert!(said.contains(&wanted), "{wanted:?} in {said:?}");
    }
    assert_eq!(said.len(), 4, "{said:?}");
    assert!(found.changes.iter().all(|c| c.example.starts_with("http")));

    let half = site.link_changes(3, 4).unwrap();
    assert_eq!(half.changes.len(), 4, "{:?}", half.changes);
    assert!(half
        .changes
        .iter()
        .all(|c| c.change == "spread" && (c.pages_before, c.pages_after) == (10, 5)));
}
