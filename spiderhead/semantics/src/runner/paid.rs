//! Confirmed paid execution: the provider seam handed to a stage, the live
//! Yandex Cloud / Arsenkin adapters behind it, the `max_units` meter, the
//! price lookup for `money_estimate`, and stdout capture for the MCP path.
//!
//! Nothing here runs without `confirm_paid`: the caller reaches [`with_live`]
//! only after the estimate and the confirmation check. Spend lands in two
//! places: the sources spend journal (written by the clients, source
//! `yandex_cloud` / `arsenkin`) and the project's own stage journal and
//! provider receipts (written by the stages).

use indexmap::IndexMap;
use serde_json::{json, Value};

use spiderhead_core::host::SystemHost;
use spiderhead_sources::arsenkin::{ArsEnv, ArsError, Client, ClientArgs};
use spiderhead_sources::credentials::default_config_root;
use spiderhead_sources::http::{Request, ReqwestTransport, Transport};
use spiderhead_sources::yandex_cloud::{Cloud, CloudArgs, CloudEnv, CloudError};

use crate::config::{self, Cfg};
use crate::providers::{
    ArsenkinProvider, DemandProvider, ExpandResult, PageParser, PageParts, ProviderError,
    SerpProvider,
};
use crate::store::Store;
use crate::Error;

use super::Options;

/// The provider a stage runs against: live in production, recorded fakes in tests.
pub enum Provider<'a> {
    /// Wordstat (`collect`, `synonyms`).
    Demand(&'a mut dyn DemandProvider),
    /// Yandex SERP (`cluster`).
    Serp(&'a mut dyn SerpProvider),
    /// Arsenkin task queue (`exact`).
    Arsenkin(&'a mut dyn ArsenkinProvider),
    /// Public page fetch (`mine`; no provider quota).
    Pages(&'a mut dyn PageParser),
}

/// Counts provider units and refuses calls beyond `cap`. The refusal message
/// carries "quota" so `collect` stops its loop instead of retrying.
struct Meter {
    used: i64,
    cap: Option<i64>,
}

impl Meter {
    fn take(&mut self, units: i64) -> Result<(), ProviderError> {
        if let Some(cap) = self.cap {
            if self.used + units > cap {
                return Err(ProviderError::retryable(format!(
                    "max_units quota reached ({cap} units); nothing was sent"
                )));
            }
        }
        self.used += units;
        Ok(())
    }
}

struct MeteredDemand<'a> {
    inner: &'a mut dyn DemandProvider,
    meter: Meter,
}

impl DemandProvider for MeteredDemand<'_> {
    fn expand(
        &mut self,
        phrase: &str,
        limit: i64,
        regions: &[String],
    ) -> Result<ExpandResult, ProviderError> {
        self.meter.take(1)?;
        self.inner.expand(phrase, limit, regions)
    }
    fn top(
        &mut self,
        phrase: &str,
        limit: i64,
        regions: &[String],
    ) -> Result<Value, ProviderError> {
        self.meter.take(1)?;
        self.inner.top(phrase, limit, regions)
    }
}

struct MeteredSerp<'a> {
    inner: &'a mut dyn SerpProvider,
    meter: Meter,
}

impl SerpProvider for MeteredSerp<'_> {
    fn search_batch(
        &mut self,
        queries: &[String],
        region: &str,
        groups: i64,
    ) -> Result<IndexMap<String, Value>, ProviderError> {
        self.meter.take(queries.len() as i64)?;
        self.inner.search_batch(queries, region, groups)
    }
}

struct MeteredArsenkin<'a> {
    inner: &'a mut dyn ArsenkinProvider,
    meter: Meter,
}

impl ArsenkinProvider for MeteredArsenkin<'_> {
    fn set_task(&mut self, tool: &str, payload: &Value) -> Result<Value, ProviderError> {
        self.meter.take(1)?;
        self.inner.set_task(tool, payload)
    }
    fn wait(&mut self, task_id: i64) -> Result<Value, ProviderError> {
        self.inner.wait(task_id)
    }
    fn available(&self) -> bool {
        self.inner.available()
    }
}

/// Run one stage against `provider`; returns the stage summary and the
/// provider units used.
pub(super) fn run(
    stage: &str,
    project: &str,
    store: &Store,
    cfg: &Cfg,
    out: &std::path::Path,
    options: &Options,
    provider: Provider<'_>,
) -> Result<(Value, i64), Error> {
    let cap = options.max_units;
    let mismatch = || Error::Config(format!("{stage}: wrong provider kind for this stage"));
    match (stage, provider) {
        ("collect", Provider::Demand(inner)) => {
            let directory = config::data_dir(project)?;
            let seed_file = directory.join(config::cfg_str(cfg, "seeds_file", "seeds.txt"));
            let seeds: Vec<String> = std::fs::read_to_string(&seed_file)
                .map(|text| {
                    text.lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            // Each expansion is one request, so the ceiling also bounds the seed count.
            let max_seeds = match (cap, options.max_seeds) {
                (Some(cap), 0) => cap,
                (Some(cap), n) => n.min(cap),
                (None, n) => n,
            };
            let max_phrases = if options.max_phrases == 0 {
                100_000
            } else {
                options.max_phrases
            };
            let mut demand = MeteredDemand {
                inner,
                meter: Meter { used: 0, cap },
            };
            let summary = crate::stages::collect::run(
                store,
                cfg,
                &seeds,
                max_seeds,
                max_phrases,
                options.resume,
                &mut demand,
            )?;
            Ok((summary, demand.meter.used))
        }
        ("synonyms", Provider::Demand(inner)) => {
            let mut demand = MeteredDemand {
                inner,
                meter: Meter { used: 0, cap },
            };
            let summary = crate::stages::synonyms::run(store, cfg, &mut demand)?;
            Ok((summary, demand.meter.used))
        }
        ("cluster", Provider::Serp(inner)) => {
            let mut serp = MeteredSerp {
                inner,
                meter: Meter { used: 0, cap },
            };
            let summary = crate::stages::cluster::run(
                store,
                cfg,
                options.limit,
                options.top,
                &options.method,
                &mut serp,
            )?;
            Ok((summary, serp.meter.used))
        }
        ("exact", Provider::Arsenkin(inner)) => {
            let mut client = MeteredArsenkin {
                inner,
                meter: Meter { used: 0, cap },
            };
            let summary =
                crate::stages::exact::run(store, cfg, options.yes, options.limit, &mut client)?;
            Ok((summary, client.meter.used))
        }
        ("mine", Provider::Pages(pages)) => {
            let summary = crate::stages::mine::run(store, cfg, out, MINE_TOP_URLS, pages)?;
            Ok((summary, 0))
        }
        _ => Err(mismatch()),
    }
}

/// Competitor pages `mine` parses per run.
const MINE_TOP_URLS: i64 = 60;

/// Price lookup for the offline estimate. A price is known only when the
/// project config states it (`<provider>_unit_price` plus `price_currency`);
/// otherwise the amount is null with the reason.
pub(super) fn money_estimate(cfg: &Cfg, provider: &str, unit: &str, units: i64) -> (Value, Value) {
    let key = format!("{provider}_unit_price");
    // The project config loader keeps non-integer scalars as text.
    let price = cfg.get(&key).and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    });
    let Some(price) = price else {
        return (
            Value::Null,
            json!(format!(
                "no price known for {provider}: set {key} (and price_currency) in project.yaml"
            )),
        );
    };
    let currency = config::cfg_str(cfg, "price_currency", "");
    if currency.is_empty() {
        return (
            Value::Null,
            json!(format!("{key} is set but price_currency is missing")),
        );
    }
    (
        json!({
            "amount": (price * units as f64 * 1e6).round() / 1e6,
            "currency": currency,
            "unit": unit,
            "units": units,
            "unit_price": price,
            "kind": "upper_bound",
        }),
        Value::Null,
    )
}

// ---------------------------------------------------------------- live adapters

fn runtime() -> Result<tokio::runtime::Runtime, Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::Provider(format!("http runtime build failed: {e}")))
}

fn cloud_error(error: CloudError) -> ProviderError {
    let ambiguous = matches!(error, CloudError::NetworkAmbiguous(_));
    ProviderError {
        message: error.to_string(),
        ambiguous,
        payload: None,
    }
}

/// Wordstat through the Yandex Cloud client.
pub struct CloudDemand<'c, 'e, T: Transport> {
    cloud: &'c Cloud<'e, T>,
    rt: tokio::runtime::Runtime,
}

impl<'c, 'e, T: Transport> CloudDemand<'c, 'e, T> {
    /// Adapter over an already built client.
    pub fn new(cloud: &'c Cloud<'e, T>) -> Result<Self, Error> {
        Ok(Self {
            cloud,
            rt: runtime()?,
        })
    }
}

impl<T: Transport> DemandProvider for CloudDemand<'_, '_, T> {
    fn expand(
        &mut self,
        phrase: &str,
        limit: i64,
        regions: &[String],
    ) -> Result<ExpandResult, ProviderError> {
        let pair = self
            .rt
            .block_on(self.cloud.wordstat_expand(
                &json!(phrase),
                &json!(limit),
                &json!(regions),
                &json!(["DEVICE_ALL"]),
            ))
            .map_err(cloud_error)?;
        let pool = pair[0]
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(k, v)| (k.clone(), v.as_i64().unwrap_or(0)))
                    .collect()
            })
            .unwrap_or_default();
        let meta = &pair[1];
        let origin = meta["origin"]
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("?").to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        Ok(ExpandResult {
            pool,
            origin,
            results: meta["results"].as_i64().unwrap_or(0),
            associations: meta["associations"].as_i64().unwrap_or(0),
        })
    }

    fn top(
        &mut self,
        phrase: &str,
        limit: i64,
        regions: &[String],
    ) -> Result<Value, ProviderError> {
        self.rt
            .block_on(self.cloud.wordstat_top(
                &json!(phrase),
                &json!(limit),
                &json!(regions),
                &json!(["DEVICE_ALL"]),
            ))
            .map_err(cloud_error)
    }
}

/// Yandex web search (batch) through the Yandex Cloud client.
pub struct CloudSerp<'c, 'e, T: Transport> {
    cloud: &'c Cloud<'e, T>,
    rt: tokio::runtime::Runtime,
}

impl<'c, 'e, T: Transport> CloudSerp<'c, 'e, T> {
    /// Adapter over an already built client.
    pub fn new(cloud: &'c Cloud<'e, T>) -> Result<Self, Error> {
        Ok(Self {
            cloud,
            rt: runtime()?,
        })
    }
}

impl<T: Transport> SerpProvider for CloudSerp<'_, '_, T> {
    fn search_batch(
        &mut self,
        queries: &[String],
        region: &str,
        groups: i64,
    ) -> Result<IndexMap<String, Value>, ProviderError> {
        let raw = self
            .rt
            .block_on(self.cloud.search_batch(
                &json!(queries),
                &json!(region),
                &json!("SEARCH_TYPE_RU"),
                &json!(groups),
                &json!(1),
                &json!("FAMILY_MODE_NONE"),
                &json!(300),
                &json!(4),
            ))
            .map_err(cloud_error)?;
        Ok(raw
            .as_object()
            .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default())
    }
}

/// Arsenkin tasks through the Arsenkin client.
pub struct ArsenkinTasks<'c, 'e, T: Transport> {
    client: &'c Client<'e, T>,
    rt: tokio::runtime::Runtime,
}

impl<'c, 'e, T: Transport> ArsenkinTasks<'c, 'e, T> {
    /// Adapter over an already built client.
    pub fn new(client: &'c Client<'e, T>) -> Result<Self, Error> {
        Ok(Self {
            client,
            rt: runtime()?,
        })
    }
}

fn ars_error(error: ArsError, ambiguous_code: bool) -> ProviderError {
    let message = error.to_string();
    match error {
        ArsError::Provider(inner) => {
            let ambiguous = ambiguous_code && inner.code == "NETWORK";
            ProviderError {
                message,
                ambiguous,
                payload: inner.payload,
            }
        }
        _ => ProviderError::retryable(message),
    }
}

impl<T: Transport> ArsenkinProvider for ArsenkinTasks<'_, '_, T> {
    fn set_task(&mut self, tool: &str, payload: &Value) -> Result<Value, ProviderError> {
        self.rt
            .block_on(self.client.set_task(&json!(tool), payload))
            .map_err(|e| ars_error(e, true))
    }

    fn wait(&mut self, task_id: i64) -> Result<Value, ProviderError> {
        self.rt
            .block_on(self.client.wait(&json!(task_id), None, None))
            .map_err(|e| ars_error(e, false))
    }
}

/// Competitor page fetch for `mine`: plain GET, title, meta description, H1, H2.
pub struct HttpPages<'t, T: Transport> {
    transport: &'t T,
    rt: tokio::runtime::Runtime,
}

impl<'t, T: Transport> HttpPages<'t, T> {
    /// Adapter over a transport.
    pub fn new(transport: &'t T) -> Result<Self, Error> {
        Ok(Self {
            transport,
            rt: runtime()?,
        })
    }
}

impl<T: Transport> PageParser for HttpPages<'_, T> {
    fn fetch(&mut self, url: &str) -> Result<Option<PageParts>, ProviderError> {
        let request = Request::following("GET", url).timeout(20.0);
        let response = match self.rt.block_on(self.transport.send(&request)) {
            Ok(response) => response,
            Err(error) => return Err(ProviderError::retryable(error.to_string())),
        };
        if !(200..300).contains(&response.status) {
            return Ok(None);
        }
        let html = String::from_utf8_lossy(&response.body);
        let options = spiderhead_parse::ParseOptions {
            canonical: false,
            og: false,
            jsonld: false,
            links: false,
            forms: false,
            text: false,
            ..Default::default()
        };
        let page = spiderhead_parse::parse_html(&html, url, &options)
            .map_err(|e| ProviderError::retryable(e.to_string()))?;
        let level = |name: &str| page.headings.get(name).cloned().unwrap_or_default();
        Ok(Some(PageParts {
            title: page.title.unwrap_or_default(),
            meta: page.meta_description.unwrap_or_default(),
            h1: level("h1"),
            h2: level("h2"),
        }))
    }
}

/// Build the live provider for `stage` (credentials resolve here, before any
/// stage journal is opened) and hand it to `f`.
pub(super) fn with_live<R>(
    stage: &str,
    f: impl FnOnce(Provider<'_>) -> Result<R, Error>,
) -> Result<R, Error> {
    let host = SystemHost;
    let root = default_config_root(&host);
    let transport = ReqwestTransport::new().map_err(|e| Error::Provider(e.to_string()))?;
    match stage {
        "collect" | "synonyms" | "cluster" => {
            let env = CloudEnv::live(&host, &root, &transport);
            let cloud = Cloud::new(&env, &CloudArgs::default())
                .map_err(|e| Error::Config(e.to_string()))?;
            if stage == "cluster" {
                let mut serp = CloudSerp::new(&cloud)?;
                f(Provider::Serp(&mut serp))
            } else {
                let mut demand = CloudDemand::new(&cloud)?;
                f(Provider::Demand(&mut demand))
            }
        }
        "exact" => {
            let env = ArsEnv::live(&host, &root, &transport);
            let client = Client::new(&env, ClientArgs::default())
                .map_err(|e| Error::Config(e.to_string()))?;
            let mut tasks = ArsenkinTasks::new(&client)?;
            f(Provider::Arsenkin(&mut tasks))
        }
        "mine" => {
            let mut pages = HttpPages::new(&transport)?;
            f(Provider::Pages(&mut pages))
        }
        other => Err(Error::Config(format!("{other} has no live provider"))),
    }
}

// ---------------------------------------------------------------- stdout capture

/// Run `f` with the process stdout redirected into memory (unix), so the
/// stages' progress lines cannot reach an MCP stdio stream. Elsewhere `f` runs
/// unchanged and the returned text is empty.
pub(super) fn capture_stdout<R>(f: impl FnOnce() -> R) -> (R, String) {
    #[cfg(unix)]
    {
        use std::io::Write;
        // SAFETY: plain fd juggling on fd 1; every fd opened here is closed
        // before return and stdout is flushed before it is swapped back.
        unsafe {
            let file = libc::tmpfile();
            if file.is_null() {
                return (f(), String::new());
            }
            let tmp_fd = libc::fileno(file);
            let _ = std::io::stdout().flush();
            let saved = libc::dup(1);
            if saved < 0 || libc::dup2(tmp_fd, 1) < 0 {
                if saved >= 0 {
                    libc::close(saved);
                }
                libc::fclose(file);
                return (f(), String::new());
            }
            let result = f();
            let _ = std::io::stdout().flush();
            libc::dup2(saved, 1);
            libc::close(saved);
            libc::lseek(tmp_fd, 0, libc::SEEK_SET);
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let n = libc::read(tmp_fd, chunk.as_mut_ptr().cast(), chunk.len());
                if n <= 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..n as usize]);
            }
            libc::fclose(file);
            (result, String::from_utf8_lossy(&bytes).into_owned())
        }
    }
    #[cfg(not(unix))]
    {
        (f(), String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spiderhead_sources::http::Sleeper;
    use spiderhead_sources::yandex_cloud::CloudAnswer;

    #[test]
    fn money_needs_price_and_currency() {
        let mut cfg = Cfg::new();
        let (amount, reason) = money_estimate(&cfg, "yandex_search", "requests", 10);
        assert!(
            amount.is_null()
                && reason
                    .as_str()
                    .unwrap()
                    .contains("yandex_search_unit_price")
        );
        cfg.insert("yandex_search_unit_price".into(), json!(0.25));
        let (amount, reason) = money_estimate(&cfg, "yandex_search", "requests", 10);
        assert!(amount.is_null() && reason.as_str().unwrap().contains("price_currency"));
        cfg.insert("price_currency".into(), json!("RUB"));
        let (amount, _) = money_estimate(&cfg, "yandex_search", "requests", 10);
        assert_eq!(amount["amount"], json!(2.5));
    }

    #[test]
    fn meter_refuses_past_the_cap() {
        let mut meter = Meter {
            used: 0,
            cap: Some(2),
        };
        assert!(meter.take(2).is_ok());
        let error = meter.take(1).unwrap_err();
        assert!(error.message.contains("quota"));
        assert_eq!(meter.used, 2);
    }

    #[cfg(unix)]
    #[test]
    fn stdout_capture_returns_fd_one_writes() {
        let (value, text) = capture_stdout(|| {
            let line = b"captured line\n";
            unsafe { libc::write(1, line.as_ptr().cast(), line.len()) };
            7
        });
        assert_eq!(value, 7);
        assert_eq!(text, "captured line\n");
    }

    #[test]
    fn cloud_demand_maps_wordstat_through_a_scripted_transport() {
        let host = SystemHost;
        let root = std::path::PathBuf::from("/nonexistent-root");
        let transport = ReqwestTransport::new().unwrap();
        let key = || Ok("test-key".to_owned());
        let folder = || Ok("test-folder".to_owned());
        let sink = |_: &spiderhead_sources::spend::Record| Ok(json!({}));
        let mut env = CloudEnv::live(&host, &root, &transport);
        env.sleeper = &Sleeper::Real;
        env.spend = Some(&sink);
        env.api_key = Some(&key);
        env.folder_id = Some(&folder);
        let send = |_m: &str, url: &str, _b: Option<&Value>, _k: &str| {
            assert!(url.ends_with("/v2/wordstat/topRequests"), "{url}");
            Ok(CloudAnswer {
                status: 200,
                body: serde_json::to_vec(&json!({
                    "results": [{"phrase": "seo audit", "count": "120"}],
                    "associations": [{"phrase": "seo tools", "count": "30"}],
                    "totalCount": "150",
                }))
                .unwrap(),
                strict: true,
            })
        };
        let rps = json!(1000);
        let cloud = Cloud::new(
            &env,
            &CloudArgs {
                rps: Some(&rps),
                transport: Some(&send),
                ..Default::default()
            },
        )
        .unwrap();
        let mut demand = CloudDemand::new(&cloud).unwrap();
        let expanded = demand.expand("seo audit", 10, &["225".to_owned()]).unwrap();
        assert_eq!(expanded.pool["seo audit"], 120);
        assert_eq!(expanded.pool["seo tools"], 30);
        assert_eq!(expanded.origin["seo tools"], "associations");
        assert_eq!((expanded.results, expanded.associations), (1, 1));
    }
}
