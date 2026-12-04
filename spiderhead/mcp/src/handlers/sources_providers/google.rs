//! Provider-collect routes for PageSpeed, GA4 and CrUX. Credentials come from the
//! standard lookup inside each client; PageSpeed and CrUX go through a retrying
//! transport (429/5xx backoff) because their endpoints rate-limit bursts.

use std::path::Path;

use serde_json::Value;

use spiderhead_core::host::Host;
use spiderhead_sources::crux;
use spiderhead_sources::ga4::{self, Ga4Env, LandingArgs};
use spiderhead_sources::ga4_content::{self, PageViewsArgs};
use spiderhead_sources::http::{RetryTransport, Sleeper, Transport};
use spiderhead_sources::pagespeed;
use spiderhead_sources::providers::DispatchError;

use super::{checked_kwargs, dispatch_error, go_};

/// The route's result, or `None` when the route is not one of ours.
pub(super) fn route<T: Transport>(
    name: &str,
    request: Option<&Value>,
    host: &dyn Host,
    root: &Path,
    transport: &T,
    sleeper: &Sleeper,
) -> Option<Result<Value, DispatchError>> {
    Some(match name {
        "pagespeed.sample" => pagespeed_sample(request, host, root, transport, sleeper),
        "crux.query" => crux_query(request, host, root, transport, sleeper, false),
        "crux.history" => crux_query(request, host, root, transport, sleeper, true),
        "ga4.landing_pages" => ga4_landing(request, host, root, transport),
        "ga4_content.page_views" => ga4_page_views(request, host, root, transport),
        _ => return None,
    })
}

fn text<'a>(kw: &'a serde_json::Map<String, Value>, name: &str) -> Option<&'a str> {
    kw.get(name).and_then(Value::as_str)
}

fn flag(kw: &serde_json::Map<String, Value>, name: &str) -> bool {
    kw.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn pagespeed_sample<T: Transport>(
    request: Option<&Value>,
    host: &dyn Host,
    root: &Path,
    transport: &T,
    sleeper: &Sleeper,
) -> Result<Value, DispatchError> {
    let kw = checked_kwargs(request, "sample", &["urls"])?;
    let desktop = request
        .and_then(|r| r.get("desktop"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let urls = kw
        .get("urls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let retrying = RetryTransport::new(transport, sleeper.clone());
    go_(pagespeed::sample(
        &retrying, host, root, &urls, desktop, None, None,
    ))?
    .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
}

fn crux_query<T: Transport>(
    request: Option<&Value>,
    host: &dyn Host,
    root: &Path,
    transport: &T,
    sleeper: &Sleeper,
    history: bool,
) -> Result<Value, DispatchError> {
    let call = if history { "history" } else { "query" };
    let kw = checked_kwargs(request, call, &["url", "origin", "form_factor", "metrics"])?;
    let retrying = RetryTransport::new(transport, sleeper.clone());
    let result = if history {
        go_(crux::history(
            host,
            root,
            &retrying,
            &crux::History {
                url: text(&kw, "url"),
                origin: text(&kw, "origin"),
                form_factor: text(&kw, "form_factor"),
                metrics: kw.get("metrics"),
                api_key: None,
            },
        ))?
    } else {
        go_(crux::query(
            host,
            root,
            &retrying,
            &crux::Query {
                url: text(&kw, "url"),
                origin: text(&kw, "origin"),
                form_factor: text(&kw, "form_factor"),
                metrics: kw.get("metrics"),
                api_key: None,
                now: None,
            },
        ))?
    };
    result.map_err(|e| dispatch_error(e.error_class(), e.to_string()))
}

/// A property id may arrive as a JSON string or number.
fn property_text(kw: &serde_json::Map<String, Value>) -> String {
    match kw.get("property_id") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn ga4_landing<T: Transport>(
    request: Option<&Value>,
    host: &dyn Host,
    root: &Path,
    transport: &T,
) -> Result<Value, DispatchError> {
    let kw = checked_kwargs(
        request,
        "landing_pages",
        &[
            "property_id",
            "start_date",
            "end_date",
            "include_conversions",
            "include_revenue",
            "reporting_identity",
        ],
    )?;
    let env = Ga4Env::live(host, root, transport);
    let args = LandingArgs {
        include_conversions: flag(&kw, "include_conversions"),
        include_revenue: flag(&kw, "include_revenue"),
        reporting_identity: text(&kw, "reporting_identity"),
        token: None,
        transport: None,
    };
    go_(ga4::landing_pages(
        &property_text(&kw),
        text(&kw, "start_date").unwrap_or(""),
        text(&kw, "end_date").unwrap_or(""),
        &args,
        &env,
    ))?
    .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
}

fn ga4_page_views<T: Transport>(
    request: Option<&Value>,
    host: &dyn Host,
    root: &Path,
    transport: &T,
) -> Result<Value, DispatchError> {
    let kw = checked_kwargs(
        request,
        "page_views",
        &[
            "property_id",
            "start_date",
            "end_date",
            "site_origin",
            "max_rows",
        ],
    )?;
    let env = Ga4Env::live(host, root, transport);
    let args = PageViewsArgs {
        max_rows: kw.get("max_rows"),
        token: None,
        transport: None,
    };
    let property = Value::String(property_text(&kw));
    let null = Value::Null;
    go_(ga4_content::page_views(
        &property,
        kw.get("start_date").unwrap_or(&null),
        kw.get("end_date").unwrap_or(&null),
        kw.get("site_origin").unwrap_or(&null),
        &args,
        &env,
    ))?
    .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use serde_json::json;
    use spiderhead_core::host::FakeHost;
    use spiderhead_sources::http::{Request, Response, TransportError};
    use spiderhead_sources::providers::ProviderEnv;
    use spiderhead_sources::providers_lifecycle;

    use super::*;

    /// Replays queued answers and records every URL it was asked for.
    struct Script {
        answers: Mutex<VecDeque<Result<Response, TransportError>>>,
        urls: Mutex<Vec<String>>,
    }

    impl Script {
        fn new(answers: Vec<Result<Response, TransportError>>) -> Self {
            Self {
                answers: Mutex::new(answers.into()),
                urls: Mutex::new(Vec::new()),
            }
        }
        fn calls(&self) -> usize {
            self.urls.lock().unwrap().len()
        }
    }

    impl Transport for Script {
        async fn send(&self, request: &Request) -> Result<Response, TransportError> {
            self.urls.lock().unwrap().push(request.url.clone());
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .expect("script ran out of answers")
        }
    }

    fn answer(
        status: u16,
        headers: &[(&str, &str)],
        body: Value,
    ) -> Result<Response, TransportError> {
        let response = Response {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.to_string().into_bytes(),
        };
        if (200..300).contains(&status) {
            Ok(response)
        } else {
            Err(TransportError::Http(response))
        }
    }

    fn host(vars: &[(&str, &str)]) -> FakeHost {
        let mut host = FakeHost::default();
        for (k, v) in vars {
            host.env.insert(k.to_string(), v.to_string());
        }
        host
    }

    fn root() -> std::path::PathBuf {
        std::env::temp_dir().join("sh-google-routes-no-config")
    }

    fn psi_ok() -> Value {
        json!({"lighthouseResult": {
            "finalUrl": "https://example.com/", "fetchTime": "2024-01-02T03:04:05.000Z",
            "lighthouseVersion": "12.0.0",
            "categories": {"performance": {"score": 0.9, "title": "Performance"}},
            "audits": {"image-alt": {"score": 1, "scoreDisplayMode": "binary"}}}})
    }

    fn crux_ok() -> Value {
        json!({"record": {
            "key": {"url": "https://example.com/p", "formFactor": "PHONE"},
            "collectionPeriod": {"firstDate": {"year": 2026, "month": 9, "day": 1},
                                 "lastDate": {"year": 2026, "month": 9, "day": 28}},
            "metrics": {
                "largest_contentful_paint": {"percentiles": {"p75": 2200}},
                "interaction_to_next_paint": {"percentiles": {"p75": 180}},
                "cumulative_layout_shift": {"percentiles": {"p75": 0.05}}}}})
    }

    fn run_route(
        name: &str,
        request: Value,
        host: &FakeHost,
        script: &Script,
    ) -> (Result<Value, DispatchError>, Vec<f64>) {
        let (sleeper, pauses) = Sleeper::recording();
        let result =
            route(name, Some(&request), host, &root(), script, &sleeper).expect("route is wired");
        let pauses = pauses.lock().unwrap().clone();
        (result, pauses)
    }

    #[test]
    fn unknown_routes_are_not_claimed() {
        let script = Script::new(vec![]);
        let (sleeper, _) = Sleeper::recording();
        assert!(route("bing.sites", None, &host(&[]), &root(), &script, &sleeper).is_none());
    }

    #[test]
    fn pagespeed_samples_mobile_and_desktop() {
        let script = Script::new(vec![answer(200, &[], psi_ok()), answer(200, &[], psi_ok())]);
        let (result, _) = run_route(
            "pagespeed.sample",
            json!({"desktop": true, "kwargs": {"urls": ["https://example.com/"]}}),
            &host(&[("PAGESPEED_API_KEY", "k")]),
            &script,
        );
        let result = result.expect("sample");
        assert_eq!(result["state"], "complete");
        assert_eq!(result["samples"].as_array().unwrap().len(), 2);
        assert_eq!(script.calls(), 2);
    }

    #[test]
    fn pagespeed_retries_429_with_retry_after_then_succeeds() {
        let script = Script::new(vec![
            answer(429, &[("retry-after", "7")], json!({})),
            answer(503, &[], json!({})),
            answer(200, &[], psi_ok()),
        ]);
        let (result, pauses) = run_route(
            "pagespeed.sample",
            json!({"kwargs": {"urls": ["https://example.com/"]}}),
            &host(&[("PAGESPEED_API_KEY", "k")]),
            &script,
        );
        assert_eq!(result.unwrap()["state"], "complete");
        assert_eq!(script.calls(), 3);
        assert_eq!(pauses, vec![7.0, 2.0]);
    }

    #[test]
    fn pagespeed_gives_up_after_three_tries_as_partial() {
        let script = Script::new(vec![
            answer(500, &[], json!({})),
            answer(500, &[], json!({})),
            answer(500, &[], json!({})),
        ]);
        let (result, pauses) = run_route(
            "pagespeed.sample",
            json!({"kwargs": {"urls": ["https://example.com/"]}}),
            &host(&[("PAGESPEED_API_KEY", "k")]),
            &script,
        );
        let result = result.unwrap();
        assert_eq!(result["state"], "partial");
        assert_eq!(result["samples"][0]["state"], "failed");
        assert_eq!(script.calls(), 3);
        assert_eq!(pauses.len(), 2);
    }

    #[test]
    fn pagespeed_does_not_retry_client_errors_and_checks_input() {
        let script = Script::new(vec![answer(403, &[], json!({}))]);
        let (result, pauses) = run_route(
            "pagespeed.sample",
            json!({"kwargs": {"urls": ["https://example.com/"]}}),
            &host(&[("PAGESPEED_API_KEY", "k")]),
            &script,
        );
        assert_eq!(result.unwrap()["state"], "partial");
        assert_eq!(script.calls(), 1);
        assert!(pauses.is_empty());

        let (bad, _) = run_route(
            "pagespeed.sample",
            json!({"kwargs": {"urls": []}}),
            &host(&[]),
            &Script::new(vec![]),
        );
        assert_eq!(bad.unwrap_err().class, "ValueError");
        let (extra, _) = run_route(
            "pagespeed.sample",
            json!({"kwargs": {"urls": ["https://e.com/"], "api_key": "x"}}),
            &host(&[]),
            &Script::new(vec![]),
        );
        assert_eq!(extra.unwrap_err().class, "TypeError");
    }

    #[test]
    fn pagespeed_without_key_is_not_configured_and_silent() {
        let script = Script::new(vec![]);
        let (result, _) = run_route(
            "pagespeed.sample",
            json!({"kwargs": {"urls": ["https://example.com/"]}}),
            &host(&[]),
            &script,
        );
        assert_eq!(result.unwrap()["state"], "not_configured");
        assert_eq!(script.calls(), 0);
    }

    #[test]
    fn crux_query_and_history_route_to_their_endpoints() {
        let script = Script::new(vec![answer(200, &[], crux_ok())]);
        let (result, _) = run_route(
            "crux.query",
            json!({"kwargs": {"url": "https://example.com/p", "form_factor": "PHONE"}}),
            &host(&[("CRUX_API_KEY", "k")]),
            &script,
        );
        assert_eq!(result.unwrap()["state"], "complete");
        assert!(script.urls.lock().unwrap()[0].ends_with(":queryRecord"));

        let history = json!({"record": {
            "key": {"origin": "https://example.com", "formFactor": "PHONE"},
            "collectionPeriods": [], "metrics": {}}});
        let script = Script::new(vec![answer(200, &[], history)]);
        let (result, _) = run_route(
            "crux.history",
            json!({"kwargs": {"origin": "https://example.com"}}),
            &host(&[("CRUX_API_KEY", "k")]),
            &script,
        );
        assert_eq!(result.unwrap()["state"], "complete");
        assert!(script.urls.lock().unwrap()[0].ends_with(":queryHistoryRecord"));
    }

    #[test]
    fn crux_retries_429_and_503_then_reports_no_field_data_on_404() {
        let script = Script::new(vec![
            answer(429, &[], json!({})),
            answer(503, &[], json!({})),
            answer(
                404,
                &[],
                json!({"error": {"message": "chrome ux report data not found"}}),
            ),
        ]);
        let (result, pauses) = run_route(
            "crux.query",
            json!({"kwargs": {"origin": "https://example.com"}}),
            &host(&[("CRUX_API_KEY", "k")]),
            &script,
        );
        assert_eq!(result.unwrap()["state"], "no_field_data");
        assert_eq!(script.calls(), 3);
        assert_eq!(pauses, vec![1.0, 2.0]);
    }

    #[test]
    fn crux_input_and_credential_errors() {
        let (both, _) = run_route(
            "crux.query",
            json!({"kwargs": {"url": "https://e.com/", "origin": "https://e.com"}}),
            &host(&[("CRUX_API_KEY", "k")]),
            &Script::new(vec![]),
        );
        assert_eq!(both.unwrap_err().class, "ValueError");
        let script = Script::new(vec![]);
        let (none, _) = run_route(
            "crux.history",
            json!({"kwargs": {"url": "https://e.com/"}}),
            &host(&[]),
            &script,
        );
        assert_eq!(none.unwrap()["state"], "not_configured");
        assert_eq!(script.calls(), 0);
    }

    #[test]
    fn ga4_landing_pages_report_complete_and_partial() {
        let rows = json!({"rows": [{
            "dimensionValues": [{"value": "/"}],
            "metricValues": [{"value": "10"}, {"value": "8"}]}]});
        let script = Script::new(vec![answer(200, &[], rows.clone())]);
        let kwargs = json!({"kwargs": {
            "property_id": 12345, "start_date": "2026-09-01", "end_date": "2026-09-28"}});
        let (result, _) = run_route(
            "ga4.landing_pages",
            kwargs.clone(),
            &host(&[("GA4_ACCESS_TOKEN", "t")]),
            &script,
        );
        let result = result.unwrap();
        assert_eq!(result["state"], "complete");
        assert_eq!(result["returned"], 1);
        assert!(script.urls.lock().unwrap()[0].contains("/properties/12345:runReport"));

        let capped = json!({"rows": [], "metadata": {"dataLossFromOtherRow": true}});
        let script = Script::new(vec![answer(200, &[], capped)]);
        let (result, _) = run_route(
            "ga4.landing_pages",
            kwargs,
            &host(&[("GA4_ACCESS_TOKEN", "t")]),
            &script,
        );
        assert_eq!(result.unwrap()["state"], "partial");
    }

    #[test]
    fn ga4_without_credentials_or_with_bad_input() {
        let script = Script::new(vec![]);
        let (result, _) = run_route(
            "ga4.landing_pages",
            json!({"kwargs": {"property_id": "1", "start_date": "2026-09-01", "end_date": "2026-09-28"}}),
            &host(&[]),
            &script,
        );
        assert_eq!(result.unwrap()["state"], "not_configured");
        assert_eq!(script.calls(), 0);

        let (bad, _) = run_route(
            "ga4_content.page_views",
            json!({"kwargs": {"property_id": "1", "start_date": "2026-09-28",
                              "end_date": "2026-09-01", "site_origin": "https://e.com"}}),
            &host(&[("GA4_ACCESS_TOKEN", "t")]),
            &Script::new(vec![]),
        );
        assert_eq!(bad.unwrap_err().class, "ValueError");
    }

    /// End to end through `provider_collect`: credential lookup, evidence flags and artifact.
    #[test]
    fn provider_collect_writes_artifact_and_flags_for_all_three_providers() {
        let work = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(work.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let fake_host = host(&[
            ("PAGESPEED_API_KEY", "k"),
            ("CRUX_API_KEY", "k"),
            ("GA4_ACCESS_TOKEN", "t"),
        ]);
        let cfg = root();
        let cases = [
            (
                "pagespeed",
                "mobile_samples",
                json!({"urls": ["https://example.com/"]}),
                answer(200, &[], psi_ok()),
                "complete",
            ),
            (
                "crux",
                "current",
                json!({"url": "https://example.com/p", "form_factor": "PHONE"}),
                answer(200, &[], crux_ok()),
                "complete",
            ),
            (
                "ga4",
                "landing_pages",
                json!({"property_id": "1", "start_date": "2026-09-01", "end_date": "2026-09-28"}),
                answer(200, &[], json!({"rows": []})),
                "complete",
            ),
            (
                "pagespeed",
                "mobile_samples",
                json!({"urls": ["https://example.com/"]}),
                answer(403, &[], json!({})),
                "partial",
            ),
        ];
        for (provider, operation, request, reply, status) in cases {
            let script = Script::new(vec![reply]);
            let (sleeper, _) = Sleeper::recording();
            let dispatch = |name: &str, req: Option<&Value>| {
                route(name, req, &fake_host, &cfg, &script, &sleeper).unwrap_or_else(|| {
                    Err(dispatch_error("RuntimeError", format!("no route {name}")))
                })
            };
            let no_sa = || false;
            let sa_status = || "absent".to_owned();
            let no_grant = |_: &str| false;
            let now = || "2026-12-03T00:00:00Z".to_owned();
            let clock = || 0.0;
            let open_scan = |_: &str| {
                Err(spiderhead_sources::cloudflare::CfError::Os(
                    "n/a".to_owned(),
                ))
            };
            let env = ProviderEnv {
                host: &fake_host,
                root: &cfg,
                service_account_available: &no_sa,
                service_account_status: &sa_status,
                grant_available: &no_grant,
                now: &now,
                monotonic: &clock,
                dispatch: &dispatch,
                open_scan: &open_scan,
            };
            let out = providers_lifecycle::provider_collect(
                &env,
                provider,
                operation,
                &request,
                work.path().to_str(),
                None,
            )
            .unwrap_or_else(|e| panic!("{provider}: {e}"));
            let evidence = &out["evidence"];
            assert_eq!(evidence["status"], status, "{provider}/{operation}");
            assert_eq!(evidence["complete"], status == "complete");
            let artifact = evidence["artifact_reference"].as_str().unwrap();
            assert!(artifact.starts_with("local-artifact:"), "{artifact}");
        }
        assert!(std::fs::read_dir(work.path()).unwrap().count() >= 3);
    }
}
