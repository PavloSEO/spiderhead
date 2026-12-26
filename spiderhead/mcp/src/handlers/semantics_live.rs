//! The live providers of the paid semantics stages: Yandex Wordstat, Yandex search, Arsenkin.

use indexmap::IndexMap;
use serde_json::{json, Value};
use spiderhead_core::host::SystemHost;
use spiderhead_semantics::providers::{
    ArsenkinProvider, ArsenkinWork, DemandProvider, DemandWork, ExpandResult, PaidProviders,
    ProviderError, SerpProvider, SerpWork,
};
use spiderhead_semantics::Error;
use spiderhead_sources::arsenkin::{ArsEnv, ArsError, Client, ClientArgs};
use spiderhead_sources::http::{is_unreachable, Transport};
use spiderhead_sources::yandex_cloud::{Cloud, CloudArgs, CloudEnv, CloudError};
use std::path::PathBuf;

use super::sources_net::{environment, run, transport};

/// Everything the clients of one run borrow.
pub struct Live<T> {
    host: SystemHost,
    root: PathBuf,
    transport: T,
}

/// The production providers.
pub fn live() -> Result<Live<impl Transport>, crate::error::ToolError> {
    let (host, root) = environment();
    Ok(Live {
        host,
        root,
        transport: transport()?,
    })
}

fn provider(error: impl std::fmt::Display) -> Error {
    Error::Provider(error.to_string())
}

fn cloud_error(error: CloudError) -> ProviderError {
    let message = error.to_string();
    match error {
        CloudError::Unreachable(_) => ProviderError::not_sent(message),
        CloudError::NetworkAmbiguous(_) | CloudError::Timeout(_) => {
            ProviderError::ambiguous(message)
        }
        _ => ProviderError::retryable(message),
    }
}

/// Run one provider call to its end.
fn wait<V, E>(
    call: impl std::future::Future<Output = Result<V, E>>,
    failed: impl Fn(E) -> ProviderError,
) -> Result<V, ProviderError> {
    run(call)
        .map_err(|error| ProviderError::not_sent(error.to_string()))?
        .map_err(failed)
}

struct Yandex<'c, T: Transport>(Cloud<'c, T>);

impl<T: Transport> DemandProvider for Yandex<'_, T> {
    fn expand(
        &mut self,
        phrase: &str,
        limit: i64,
        regions: &[String],
    ) -> Result<ExpandResult, ProviderError> {
        let answer = wait(
            self.0.wordstat_expand(
                &json!(phrase),
                &json!(limit),
                &json!(regions),
                &json!(["DEVICE_ALL"]),
            ),
            cloud_error,
        )?;
        let (pool, meta) = (&answer[0], &answer[1]);
        Ok(ExpandResult {
            pool: pool
                .as_object()
                .into_iter()
                .flatten()
                .map(|(phrase, count)| (phrase.clone(), count.as_i64().unwrap_or(0)))
                .collect(),
            origin: meta["origin"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(phrase, tag)| (phrase.clone(), tag.as_str().unwrap_or_default().to_owned()))
                .collect(),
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
        wait(
            self.0.wordstat_top(
                &json!(phrase),
                &json!(limit),
                &json!(regions),
                &json!(["DEVICE_ALL"]),
            ),
            cloud_error,
        )
    }
}

impl<T: Transport> SerpProvider for Yandex<'_, T> {
    fn search_batch(
        &mut self,
        queries: &[String],
        region: &str,
        groups: i64,
    ) -> Result<IndexMap<String, Value>, ProviderError> {
        let answer = wait(
            self.0.search_batch(
                &json!(queries),
                &json!(region),
                &json!("SEARCH_TYPE_RU"),
                &json!(groups),
                &json!(1),
                &json!("FAMILY_MODE_NONE"),
                &json!(900),
                &json!(3),
            ),
            cloud_error,
        )?;
        Ok(answer
            .as_object()
            .into_iter()
            .flatten()
            .map(|(query, found)| (query.clone(), found.clone()))
            .collect())
    }
}

struct Arsenkin<'c, T: Transport>(Client<'c, T>);

fn arsenkin_error(error: ArsError) -> ProviderError {
    let payload = match &error {
        ArsError::Provider(details) => details.payload.clone(),
        _ => None,
    };
    let message = error.to_string();
    match payload {
        Some(payload) => ProviderError::with_payload(message, payload),
        None if message.contains("UNREACHABLE") || is_unreachable(&message) => {
            ProviderError::not_sent(message)
        }
        None => ProviderError::retryable(message),
    }
}

impl<T: Transport> ArsenkinProvider for Arsenkin<'_, T> {
    fn set_task(&mut self, tool: &str, payload: &Value) -> Result<Value, ProviderError> {
        wait(self.0.set_task(&json!(tool), payload), arsenkin_error)
    }

    fn wait(&mut self, task_id: i64) -> Result<Value, ProviderError> {
        wait(self.0.wait(&json!(task_id), None, None), arsenkin_error)
    }
}

impl<T: Transport> PaidProviders for Live<T> {
    fn demand(&self, work: DemandWork<'_>) -> Result<Value, Error> {
        let env = CloudEnv::live(&self.host, &self.root, &self.transport);
        let cloud = Cloud::new(&env, &CloudArgs::default()).map_err(provider)?;
        work(&mut Yandex(cloud))
    }

    fn serp(&self, work: SerpWork<'_>) -> Result<Value, Error> {
        let env = CloudEnv::live(&self.host, &self.root, &self.transport);
        let cloud = Cloud::new(&env, &CloudArgs::default()).map_err(provider)?;
        work(&mut Yandex(cloud))
    }

    fn arsenkin(&self, work: ArsenkinWork<'_>) -> Result<Value, Error> {
        let env = ArsEnv::live(&self.host, &self.root, &self.transport);
        let client = Client::new(&env, ClientArgs::default()).map_err(provider)?;
        work(&mut Arsenkin(client))
    }
}
