//! A host's route list on the wire, grouped so each API alias list is sent once.
//!
//! A host with API models offers every alias on every runtime that can bill it,
//! so a plain list repeats the same aliases once per runtime: 1,214 routes and
//! 93 KB on a real host, in every hello and every project directory. The hello
//! and the directory send [`GroupedRoutes`] instead, and readers expand it to
//! the same routes in the same order, so code after the parser sees a plain list.
use crate::runtime::{Billing, Route, Runtime};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The routes, run by run, with the API alias lists stored once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GroupedRoutes {
    /// Distinct API alias lists, referred to by index from `runtimes`.
    pub aliases: Vec<Vec<String>>,
    /// In route order. A runtime whose routes are not adjacent appears again.
    pub runtimes: Vec<RuntimeRoutes>,
}

/// One run of a runtime's routes: its subscription route, if `subscription`,
/// then one API route for each alias in `aliases[api]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RuntimeRoutes {
    pub runtime: Runtime,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subscription: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<usize>,
}

impl GroupedRoutes {
    /// The grouped form of `routes`. It expands to exactly the same list.
    pub fn new(routes: &[Route]) -> Self {
        let mut runs: Vec<(Runtime, bool, Vec<String>)> = Vec::new();
        for route in routes {
            let subscription = route.billing == Billing::Subscription;
            // A run is its subscription route followed by aliases, so a new run starts
            // at another runtime and at a subscription route the run cannot take.
            let continues = runs.last().is_some_and(|(runtime, sub, aliases)| {
                *runtime == route.runtime && !(subscription && (*sub || !aliases.is_empty()))
            });
            if !continues {
                runs.push((route.runtime, false, vec![]));
            }
            let run = runs.last_mut().expect("a run is open");
            match &route.billing {
                Billing::Subscription => run.1 = true,
                Billing::Api(alias) => run.2.push(alias.clone()),
            }
        }
        let mut aliases: Vec<Vec<String>> = vec![];
        let runtimes = runs
            .into_iter()
            .map(|(runtime, subscription, list)| RuntimeRoutes {
                runtime,
                subscription,
                api: (!list.is_empty()).then(|| {
                    aliases.iter().position(|l| *l == list).unwrap_or_else(|| {
                        aliases.push(list);
                        aliases.len() - 1
                    })
                }),
            })
            .collect();
        Self { aliases, runtimes }
    }

    /// The routes this stands for, or `None` if a run names a missing alias list.
    pub fn expand(&self) -> Option<Vec<Route>> {
        let mut routes = Vec::new();
        for run in &self.runtimes {
            if run.subscription {
                routes.push(Route {
                    runtime: run.runtime,
                    billing: Billing::Subscription,
                });
            }
            if let Some(list) = run.api {
                routes.extend(self.aliases.get(list)?.iter().map(|alias| Route {
                    runtime: run.runtime,
                    billing: Billing::Api(alias.clone()),
                }));
            }
        }
        Some(routes)
    }
}

/// Write a route list in its grouped form.
pub fn serialize<S: Serializer>(routes: &[Route], s: S) -> Result<S::Ok, S::Error> {
    GroupedRoutes::new(routes).serialize(s)
}

/// Read a grouped route list as the plain list. A plain list comes from a host
/// older than [`COMPACT_ROUTES_VERSION`](super::COMPACT_ROUTES_VERSION), which
/// gets the same update message as any other protocol mismatch.
pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Route>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    if value.is_array() {
        return Err(serde::de::Error::custom(OLDER_HOST));
    }
    GroupedRoutes::deserialize(value)
        .map_err(|error| serde::de::Error::custom(format!("Invalid grouped routes: {error}")))?
        .expand()
        .ok_or_else(|| serde::de::Error::custom("a route run names a missing alias list"))
}

/// Why a hello or directory with a plain route list cannot be read.
pub const OLDER_HOST: &str = "The running OX session host speaks an older protocol than this client. Run `ox host restart` to start the installed host, or update OX on the host.";

#[cfg(test)]
mod tests {
    use super::*;

    fn route(runtime: Runtime, billing: Option<&str>) -> Route {
        Route {
            runtime,
            billing: billing.map_or(Billing::Subscription, |a| Billing::Api(a.into())),
        }
    }

    /// The shape a host's `prepare` produces: subscription first, then every alias.
    fn host_routes(aliases: &[&str]) -> Vec<Route> {
        let mut routes = vec![];
        for runtime in [Runtime::Codex, Runtime::Claude] {
            routes.push(route(runtime, None));
            routes.extend(aliases.iter().map(|a| route(runtime, Some(a))));
        }
        routes.extend(aliases.iter().map(|a| route(Runtime::OpenCode, Some(a))));
        routes.push(route(Runtime::Antigravity, None));
        routes
    }

    #[derive(Serialize, Deserialize)]
    struct Frame {
        #[serde(with = "super")]
        routes: Vec<Route>,
    }

    fn round_trip(routes: &[Route]) -> (serde_json::Value, Vec<Route>) {
        let value = serde_json::to_value(Frame {
            routes: routes.to_vec(),
        })
        .unwrap();
        let read = serde_json::from_value::<Frame>(value.clone()).unwrap();
        (value, read.routes)
    }

    #[test]
    fn a_host_list_sends_each_alias_once_and_reads_back_unchanged() {
        let aliases: Vec<String> = (0..300).map(|i| format!("provider/model-{i}")).collect();
        let aliases: Vec<&str> = aliases.iter().map(String::as_str).collect();
        let routes = host_routes(&aliases);
        let (value, read) = round_trip(&routes);
        assert_eq!(read, routes);
        assert_eq!(value["routes"]["aliases"].as_array().unwrap().len(), 1);
        assert_eq!(value["routes"]["runtimes"].as_array().unwrap().len(), 4);
        let plain = serde_json::to_string(&routes).unwrap().len();
        assert!(value.to_string().len() * 3 < plain);
    }

    #[test]
    fn any_order_reads_back_unchanged() {
        let routes = vec![
            route(Runtime::OpenCode, Some("a/b")),
            route(Runtime::Codex, None),
            route(Runtime::Codex, None),
            route(Runtime::Codex, Some("a/x")),
            route(Runtime::Codex, None),
            route(Runtime::OpenCode, Some("a/c")),
            route(Runtime::Claude, Some("a/x")),
        ];
        assert_eq!(round_trip(&routes).1, routes);
        for routes in [vec![], vec![route(Runtime::Codex, None)], host_routes(&[])] {
            assert_eq!(round_trip(&routes).1, routes);
        }
    }

    #[test]
    fn a_plain_list_or_a_missing_alias_list_is_refused() {
        let plain =
            serde_json::json!({ "routes": [{ "runtime": "codex", "billing": "subscription" }] });
        let error = serde_json::from_value::<Frame>(plain).err().unwrap();
        assert!(error.to_string().contains(OLDER_HOST), "{error}");
        let missing = serde_json::json!({ "routes": {
            "aliases": [],
            "runtimes": [{ "runtime": "codex", "api": 0 }],
        }});
        assert!(serde_json::from_value::<Frame>(missing).is_err());
    }

    #[test]
    fn an_older_hosts_hello_reads_as_unsupported_and_a_bad_group_says_so() {
        let older = br#"{"type":"hello","version":6,"capabilities":[],"routes":[],"projects":[]}
"#;
        let error = crate::host_protocol::read_frame(&mut &older[..]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert_eq!(error.to_string(), OLDER_HOST);
        let bad = serde_json::json!({ "routes": { "runtimes": [] } });
        let error = serde_json::from_value::<Frame>(bad).err().unwrap();
        assert!(
            error.to_string().starts_with("Invalid grouped routes"),
            "{error}"
        );
    }
}
