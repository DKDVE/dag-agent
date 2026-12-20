//! The providers a run sends its LLM calls to: endpoint, API key and retry
//! settings of each, resolved from the pipeline's `[provider]` section or
//! `[providers.<name>]` tables and the environment.

use std::env::VarError;
use std::fmt;
use std::time::Duration;

use crate::config::{ConfigError, Dag, ProviderSpec};
use crate::engine::NodeError;

/// Environment variable holding the API key unless `api_key_env` names another.
pub const API_KEY_VAR: &str = "DAG_AGENT_API_KEY";

/// Former name of [`API_KEY_VAR`], still read when the TOML does not set
/// `api_key_env` and [`API_KEY_VAR`] is unset or blank.
pub const LEGACY_API_KEY_VAR: &str = "FREELLMAPI_API_KEY";

/// Environment variable that overrides the endpoint set in the TOML.
pub const BASE_URL_VAR: &str = "DAG_AGENT_BASE_URL";

/// Endpoint used when neither [`BASE_URL_VAR`] nor `base_url` is set.
pub const DEFAULT_BASE_URL: &str = "http://localhost:3001/v1";

/// A lookup of one environment variable, as [`std::env::var`] does it.
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Result<String, VarError>;

/// Where the API key comes from.
#[derive(Clone)]
enum KeySource {
    /// Given in code with [`Provider::with_api_key`].
    InCode(String),
    /// Read from the environment variable `name` when a node runs.
    Var {
        name: String,
        /// Whether [`LEGACY_API_KEY_VAR`] may stand in for `name`.
        legacy_fallback: bool,
    },
}

/// Where a provider's API key would be read from, without the key itself.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyLookup {
    /// The key was given in code.
    InCode,
    /// The key is in the environment variable `name`.
    Var {
        /// Name of the variable.
        name: String,
    },
    /// The configured variable is unset or blank, and the key is taken from
    /// the deprecated [`LEGACY_API_KEY_VAR`].
    Legacy,
    /// No key is available.
    Missing {
        /// Name of the variable that should hold the key.
        name: String,
        /// What is wrong with it: "is not set", "is empty" or "is not valid
        /// Unicode".
        problem: &'static str,
    },
}

/// A resolved LLM provider: where requests go, which key they carry, and how
/// failed requests are retried.
///
/// None of these settings is part of a response's cache key, so recorded
/// caches replay whichever provider is configured.
#[derive(Clone)]
#[non_exhaustive]
pub struct Provider {
    name: String,
    base_url: String,
    /// Where `base_url` came from: [`BASE_URL_VAR`], `base_url` or the default.
    base_url_from: &'static str,
    key: KeySource,
    max_attempts: u32,
    backoff_base: Duration,
    backoff_max: Duration,
    attempt_timeout: Option<Duration>,
}

impl Provider {
    /// Resolves the provider from the `[provider]` section, if any, looking
    /// environment variables up with `env`.
    ///
    /// The base URL is `env(BASE_URL_VAR)` if it is set and not blank, else
    /// `spec.base_url`, else [`DEFAULT_BASE_URL`]. Absent settings take their
    /// defaults. The API key is not read here but each time a node runs.
    ///
    /// A [`BASE_URL_VAR`] that is not an `http://` or `https://` URL is kept
    /// as given; [`check`](Self::check) reports it.
    pub fn from_config(spec: Option<&ProviderSpec>, env: EnvLookup<'_>) -> Self {
        let default = ProviderSpec::default();
        Self::resolve(
            ProviderSpec::DEFAULT_NAME,
            spec.unwrap_or(&default),
            env,
            true,
        )
    }

    /// Resolves the provider `name` from `spec`. [`BASE_URL_VAR`] overrides
    /// its base URL only when `use_env` is set: for the default provider
    /// (Decision 03.12).
    fn resolve(name: &str, spec: &ProviderSpec, env: EnvLookup<'_>, use_env: bool) -> Self {
        let (base_url, base_url_from) = resolve_base_url(spec, env, use_env);
        let key = match &spec.api_key_env {
            Some(name) => KeySource::Var {
                name: name.clone(),
                legacy_fallback: false,
            },
            None => KeySource::Var {
                name: API_KEY_VAR.to_owned(),
                legacy_fallback: true,
            },
        };
        let millis = Duration::from_millis;
        Self {
            name: name.to_owned(),
            base_url,
            base_url_from,
            key,
            max_attempts: spec
                .max_attempts
                .unwrap_or(ProviderSpec::DEFAULT_MAX_ATTEMPTS)
                .max(1),
            backoff_base: millis(
                spec.backoff_base_ms
                    .unwrap_or(ProviderSpec::DEFAULT_BACKOFF_BASE_MS),
            ),
            backoff_max: millis(
                spec.backoff_max_ms
                    .unwrap_or(ProviderSpec::DEFAULT_BACKOFF_MAX_MS),
            ),
            attempt_timeout: spec.attempt_timeout_ms.map(millis),
        }
    }

    /// Same as [`from_config`](Self::from_config), reading the process
    /// environment.
    pub fn from_env(spec: Option<&ProviderSpec>) -> Self {
        Self::from_config(spec, &|name| std::env::var(name))
    }

    /// Checks the base URL, which may come from [`BASE_URL_VAR`] and so was
    /// not checked when the pipeline was loaded. Call it before a run starts;
    /// [`RigNodeExecutor`](super::RigNodeExecutor) also calls it for each node.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::InvalidProvider`] naming the setting the URL
    /// came from if it does not start with `http://` or `https://`.
    pub fn check(&self) -> Result<(), ConfigError> {
        ProviderSpec::check_base_url(&self.name, &self.base_url, self.base_url_from)
    }

    /// Uses `key` as the API key instead of reading an environment variable.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.key = KeySource::InCode(key.into());
        self
    }

    /// Name of the provider, used in error messages: `default` for the
    /// `[provider]` section.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Base URL of the OpenAI-compatible endpoint.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Attempts per node, the first included; at least 1.
    pub fn max_attempts(&self) -> u32 {
        self.max_attempts
    }

    /// Backoff bound before the first retry.
    pub fn backoff_base(&self) -> Duration {
        self.backoff_base
    }

    /// Largest backoff bound.
    pub fn backoff_max(&self) -> Duration {
        self.backoff_max
    }

    /// Longest time one attempt may take, if set; never beyond the node's
    /// deadline either way.
    pub fn attempt_timeout(&self) -> Option<Duration> {
        self.attempt_timeout
    }

    /// Says where the API key would come from, looking variables up with
    /// `env`. Never returns the key itself.
    pub fn lookup_key(&self, env: EnvLookup<'_>) -> KeyLookup {
        self.resolve_key(env).0
    }

    /// Returns the API key, looking variables up with `env`.
    ///
    /// # Errors
    ///
    /// Returns [`NodeError::ProviderError`] naming the variable if no key is
    /// available.
    pub(crate) fn api_key(&self, env: EnvLookup<'_>) -> Result<String, NodeError> {
        match self.resolve_key(env) {
            (_, Some(key)) => Ok(key),
            (KeyLookup::Missing { name, problem }, None) => Err(NodeError::ProviderError(format!(
                "environment variable {name} {problem}"
            ))),
            (lookup, None) => Err(NodeError::ProviderError(format!(
                "no API key available ({lookup:?})"
            ))),
        }
    }

    /// Follows the key rules once, so [`lookup_key`](Self::lookup_key) and
    /// [`api_key`](Self::api_key) cannot disagree.
    fn resolve_key(&self, env: EnvLookup<'_>) -> (KeyLookup, Option<String>) {
        let (name, legacy_fallback) = match &self.key {
            KeySource::InCode(key) => return (KeyLookup::InCode, Some(key.clone())),
            KeySource::Var {
                name,
                legacy_fallback,
            } => (name, *legacy_fallback),
        };
        // `VarError`'s own message can contain the key, so it is not passed on.
        let problem = match env(name) {
            Ok(key) if !key.trim().is_empty() => {
                return (KeyLookup::Var { name: name.clone() }, Some(key));
            }
            Ok(_) => "is empty",
            Err(VarError::NotPresent) => "is not set",
            Err(VarError::NotUnicode(_)) => "is not valid Unicode",
        };
        if legacy_fallback {
            if let Ok(key) = env(LEGACY_API_KEY_VAR) {
                if !key.trim().is_empty() {
                    return (KeyLookup::Legacy, Some(key));
                }
            }
        }
        let name = name.clone();
        (KeyLookup::Missing { name, problem }, None)
    }
}

/// Returns the base URL and the setting it came from: `env(BASE_URL_VAR)` if
/// `use_env` and it is set and not blank, else `spec.base_url`, else
/// [`DEFAULT_BASE_URL`]. The one place the endpoint is resolved.
fn resolve_base_url(
    spec: &ProviderSpec,
    env: EnvLookup<'_>,
    use_env: bool,
) -> (String, &'static str) {
    let from_env = use_env
        .then(|| env(BASE_URL_VAR).ok())
        .flatten()
        .filter(|url| !url.trim().is_empty());
    if let Some(url) = from_env {
        return (url, BASE_URL_VAR);
    }
    match &spec.base_url {
        Some(url) => (url.clone(), "base_url"),
        None => (DEFAULT_BASE_URL.to_owned(), "the default base URL"),
    }
}

impl Default for Provider {
    /// The provider of a pipeline without a `[provider]` section, reading the
    /// process environment: the same as `Provider::from_env(None)`, and as the
    /// provider of [`RigNodeExecutor::default`](super::RigNodeExecutor).
    fn default() -> Self {
        Self::from_env(None)
    }
}

/// Every provider a pipeline defines, by name, and which one is the default.
///
/// Built once per run. A node's `providers` list names providers of this set;
/// a node without a list uses the default.
#[derive(Clone, Debug)]
pub struct ProviderSet {
    /// In name order; names are unique.
    providers: Vec<Provider>,
    /// Index of the default provider in `providers`.
    default: usize,
}

impl ProviderSet {
    /// Resolves every provider `dag` defines, looking environment variables
    /// up with `env`. Each provider takes its own settings and the defaults
    /// for the rest (Decision 03.8). [`BASE_URL_VAR`] overrides the base URL
    /// of the default provider only (Decision 03.12). API keys are not read
    /// here.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::MissingDefaultProvider`] if several providers
    /// are defined and `default_provider` is absent, or
    /// [`ConfigError::UnknownProvider`] if `default_provider` names none of
    /// them. [`Dag::from_toml`] already rejects both; a `Dag` built in code
    /// has not been checked.
    pub fn from_config(dag: &Dag, env: EnvLookup<'_>) -> Result<Self, ConfigError> {
        let defined = dag.provider_names();
        let default = match dag.default_provider_name() {
            Some(name) if defined.contains(&name) => name.to_owned(),
            Some(name) => {
                return Err(ConfigError::UnknownProvider {
                    setting: "default_provider".into(),
                    name: name.to_owned(),
                })
            }
            None => {
                return Err(ConfigError::MissingDefaultProvider {
                    defined: defined.iter().map(|&name| name.to_owned()).collect(),
                })
            }
        };
        let resolve =
            |name: &str, spec: &ProviderSpec| Provider::resolve(name, spec, env, name == default);
        let shorthand = ProviderSpec::default();
        // A `BTreeMap` iterates in name order.
        let providers: Vec<Provider> = match &dag.providers {
            Some(specs) => specs
                .iter()
                .map(|(name, spec)| resolve(name, spec))
                .collect(),
            None => vec![resolve(
                ProviderSpec::DEFAULT_NAME,
                dag.provider.as_ref().unwrap_or(&shorthand),
            )],
        };
        let index = providers
            .iter()
            .position(|provider| provider.name() == default);
        // `default` was checked against `defined` above, so it is found.
        debug_assert!(index.is_some(), "default provider `{default}` missing");
        Ok(Self {
            providers,
            default: index.unwrap_or_default(),
        })
    }

    /// Same as [`from_config`](Self::from_config), reading the process
    /// environment.
    ///
    /// # Errors
    ///
    /// As for [`from_config`](Self::from_config).
    pub fn from_env(dag: &Dag) -> Result<Self, ConfigError> {
        Self::from_config(dag, &|name| std::env::var(name))
    }

    /// Returns the provider called `name`, if defined.
    pub fn get(&self, name: &str) -> Option<&Provider> {
        self.providers
            .iter()
            .find(|provider| provider.name() == name)
    }

    /// Returns the default provider, used by nodes without a `providers`
    /// list.
    pub fn default_provider(&self) -> &Provider {
        // Every constructor makes `default` a valid index.
        &self.providers[self.default]
    }

    /// Returns the default provider and drops the others.
    pub fn into_default(mut self) -> Provider {
        // Every constructor makes `default` a valid index, as in
        // `default_provider`.
        self.providers.swap_remove(self.default)
    }

    /// Returns every provider, in name order.
    pub fn iter(&self) -> impl Iterator<Item = &Provider> {
        self.providers.iter()
    }

    /// Number of providers; at least 1.
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    /// Always `false`: a set has at least one provider.
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// Uses `key` as the API key of every provider instead of reading
    /// environment variables; for tests and library users.
    pub fn with_api_key(self, key: impl Into<String>) -> Self {
        let key = key.into();
        let providers = self
            .providers
            .into_iter()
            .map(|provider| provider.with_api_key(key.as_str()))
            .collect();
        Self {
            providers,
            default: self.default,
        }
    }

    /// Checks every provider's base URL, in name order.
    ///
    /// # Errors
    ///
    /// The first error of [`Provider::check`].
    pub fn check(&self) -> Result<(), ConfigError> {
        self.iter().try_for_each(Provider::check)
    }
}

impl From<Provider> for ProviderSet {
    /// A set of one provider, which is also the default.
    fn from(provider: Provider) -> Self {
        Self {
            providers: vec![provider],
            default: 0,
        }
    }
}

impl fmt::Debug for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let api_key = match &self.key {
            KeySource::InCode(_) => "<set in code>".to_owned(),
            KeySource::Var { name, .. } => format!("${name}"),
        };
        f.debug_struct("Provider")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("api_key", &format_args!("{api_key}"))
            .field("max_attempts", &self.max_attempts)
            .field("backoff_base", &self.backoff_base)
            .field("backoff_max", &self.backoff_max)
            .field("attempt_timeout", &self.attempt_timeout)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;

    use super::*;

    /// Returns a lookup over `vars`; a value of `None` is not valid Unicode.
    fn env_of(vars: &[(&str, Option<&str>)]) -> impl Fn(&str) -> Result<String, VarError> {
        let vars: HashMap<String, Option<String>> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.map(str::to_owned)))
            .collect();
        move |name| match vars.get(name) {
            Some(Some(value)) => Ok(value.clone()),
            Some(None) => Err(VarError::NotUnicode(OsString::from("x"))),
            None => Err(VarError::NotPresent),
        }
    }

    fn custom(name: &str) -> ProviderSpec {
        ProviderSpec {
            api_key_env: Some(name.into()),
            ..ProviderSpec::default()
        }
    }

    /// The default provider, independent of the process environment.
    fn plain() -> Provider {
        Provider::from_config(None, &env_of(&[]))
    }

    #[test]
    fn lookup_key_cases() {
        let default = plain();
        let missing = |name: &str, problem| KeyLookup::Missing {
            name: name.into(),
            problem,
        };
        type Case<'a> = (
            &'a Provider,
            &'a [(&'a str, Option<&'a str>)],
            KeyLookup,
            Option<&'a str>,
        );
        let cases: [Case; 9] = [
            (
                &default,
                &[(API_KEY_VAR, Some("k1"))],
                KeyLookup::Var {
                    name: API_KEY_VAR.into(),
                },
                Some("k1"),
            ),
            (
                &default,
                &[(API_KEY_VAR, Some("k1")), (LEGACY_API_KEY_VAR, Some("old"))],
                KeyLookup::Var {
                    name: API_KEY_VAR.into(),
                },
                Some("k1"),
            ),
            (
                &default,
                &[(LEGACY_API_KEY_VAR, Some("old"))],
                KeyLookup::Legacy,
                Some("old"),
            ),
            (
                &default,
                &[(API_KEY_VAR, Some(" ")), (LEGACY_API_KEY_VAR, Some("old"))],
                KeyLookup::Legacy,
                Some("old"),
            ),
            (&default, &[], missing(API_KEY_VAR, "is not set"), None),
            (
                &default,
                &[(API_KEY_VAR, Some(""))],
                missing(API_KEY_VAR, "is empty"),
                None,
            ),
            (
                &default,
                &[(API_KEY_VAR, None), (LEGACY_API_KEY_VAR, Some(""))],
                missing(API_KEY_VAR, "is not valid Unicode"),
                None,
            ),
            (
                &Provider::from_config(Some(&custom("MY_KEY")), &env_of(&[])),
                &[("MY_KEY", Some("k2"))],
                KeyLookup::Var {
                    name: "MY_KEY".into(),
                },
                Some("k2"),
            ),
            // Decision P1: no legacy fallback once `api_key_env` is set.
            (
                &Provider::from_config(Some(&custom("MY_KEY")), &env_of(&[])),
                &[(LEGACY_API_KEY_VAR, Some("old"))],
                missing("MY_KEY", "is not set"),
                None,
            ),
        ];
        for (provider, vars, lookup, key) in cases {
            let env = env_of(vars);
            assert_eq!(provider.lookup_key(&env), lookup, "{vars:?}");
            assert_eq!(provider.api_key(&env).ok().as_deref(), key, "{vars:?}");
        }

        let in_code = plain().with_api_key("secret");
        assert_eq!(in_code.lookup_key(&env_of(&[])), KeyLookup::InCode);
        assert_eq!(in_code.api_key(&env_of(&[])), Ok("secret".into()));
        let debug = format!("{in_code:?}");
        assert!(debug.contains("api_key: <set in code>"), "{debug}");
        assert!(!debug.contains("secret"), "{debug}");

        assert_eq!(
            plain().api_key(&env_of(&[])),
            Err(NodeError::ProviderError(
                "environment variable DAG_AGENT_API_KEY is not set".into()
            ))
        );
    }

    #[test]
    fn base_url_resolution() {
        let toml = ProviderSpec {
            base_url: Some("http://toml/v1".into()),
            ..ProviderSpec::default()
        };
        let url = |spec, vars: &[(&str, Option<&str>)]| {
            Provider::from_config(spec, &env_of(vars))
                .base_url()
                .to_owned()
        };
        assert_eq!(url(None, &[]), DEFAULT_BASE_URL);
        assert_eq!(url(Some(&toml), &[]), "http://toml/v1");
        assert_eq!(
            url(Some(&toml), &[(BASE_URL_VAR, Some("http://env/v1"))]),
            "http://env/v1"
        );
        assert_eq!(
            url(Some(&toml), &[(BASE_URL_VAR, Some(" "))]),
            "http://toml/v1"
        );
    }

    #[test]
    fn env_base_url_is_checked() {
        let toml = ProviderSpec {
            base_url: Some("http://toml/v1".into()),
            ..ProviderSpec::default()
        };
        let check = |vars: &[(&str, Option<&str>)]| {
            Provider::from_config(Some(&toml), &env_of(vars))
                .check()
                .map_err(|e| e.to_string())
        };
        assert_eq!(check(&[]), Ok(()));
        assert_eq!(check(&[(BASE_URL_VAR, Some("https://env/v1"))]), Ok(()));
        assert_eq!(
            check(&[(BASE_URL_VAR, Some("localhost:3001/v1"))]),
            Err("provider `default`: DAG_AGENT_BASE_URL must start with http:// or https://, got `localhost:3001/v1`".into())
        );
    }

    fn dag(toml: &str) -> Dag {
        match toml::from_str(&format!(
            "{toml}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n"
        )) {
            Ok(dag) => dag,
            Err(error) => panic!("{error}"),
        }
    }

    const TWO: &str = "default_provider = \"primary\"\n\
        [providers.primary]\nbase_url = \"http://primary/v1\"\n\
        [providers.backup]\nbase_url = \"http://backup/v1\"\nmax_attempts = 5\n";

    #[test]
    fn into_default_returns_the_default() -> Result<(), ConfigError> {
        let two = "default_provider = \"b\"\n\
            [providers.a]\nbase_url = \"http://a/v1\"\n\
            [providers.b]\nbase_url = \"http://b/v1\"\n";
        let set = ProviderSet::from_config(&dag(two), &env_of(&[]))?;
        let provider = set.into_default();
        assert_eq!(provider.name(), "b");
        assert_eq!(provider.base_url(), "http://b/v1");
        Ok(())
    }

    #[test]
    fn env_applies_to_default_only() -> Result<(), ConfigError> {
        let env = env_of(&[(BASE_URL_VAR, Some("http://env/v1"))]);
        let set = ProviderSet::from_config(&dag(TWO), &env)?;
        let url = |name| set.get(name).map(Provider::base_url);
        assert_eq!(url("primary"), Some("http://env/v1"));
        assert_eq!(url("backup"), Some("http://backup/v1"));
        assert_eq!(set.default_provider().name(), "primary");

        // The default chosen by `default_provider`, not the first by name.
        let other = TWO.replace(
            "default_provider = \"primary\"",
            "default_provider = \"backup\"",
        );
        let set = ProviderSet::from_config(&dag(&other), &env)?;
        assert_eq!(
            set.get("backup").map(Provider::base_url),
            Some("http://env/v1")
        );
        assert_eq!(
            set.get("primary").map(Provider::base_url),
            Some("http://primary/v1")
        );

        // The shorthand and a file without a provider section are `default`.
        for toml in ["", "[provider]\nbase_url = \"http://toml/v1\"\n"] {
            let set = ProviderSet::from_config(&dag(toml), &env)?;
            assert_eq!(set.len(), 1);
            assert_eq!(set.default_provider().name(), "default");
            assert_eq!(set.default_provider().base_url(), "http://env/v1");
        }
        Ok(())
    }

    #[test]
    fn provider_set_defaults_per_entry() -> Result<(), ConfigError> {
        let set = ProviderSet::from_config(&dag(TWO), &env_of(&[]))?;
        let names: Vec<&str> = set.iter().map(Provider::name).collect();
        assert_eq!(names, ["backup", "primary"]);
        let backup = set.get("backup").map(Provider::max_attempts);
        assert_eq!(backup, Some(5));
        let Some(primary) = set.get("primary") else {
            panic!("primary missing");
        };
        assert_eq!(primary.max_attempts(), 3);
        assert_eq!(primary.backoff_base(), Duration::from_millis(500));
        assert_eq!(primary.backoff_max(), Duration::from_secs(8));
        assert_eq!(set.get("ghost").map(Provider::name), None);

        // A `Dag` built in code is not validated; the set reports it.
        let mut unchecked = dag(TWO);
        unchecked.default_provider = None;
        assert!(matches!(
            ProviderSet::from_config(&unchecked, &env_of(&[])),
            Err(ConfigError::MissingDefaultProvider { .. })
        ));
        unchecked.default_provider = Some("ghost".into());
        assert!(matches!(
            ProviderSet::from_config(&unchecked, &env_of(&[])),
            Err(ConfigError::UnknownProvider { .. })
        ));

        // Each provider's base URL is checked under its own name.
        let bad = ProviderSet::from_config(
            &dag("default_provider = \"a\"\n[providers.a]\n[providers.b]\n"),
            &env_of(&[(BASE_URL_VAR, Some("nope"))]),
        )?;
        assert_eq!(
            bad.check().map_err(|e| e.to_string()),
            Err(
                "provider `a`: DAG_AGENT_BASE_URL must start with http:// or https://, got `nope`"
                    .into()
            )
        );
        Ok(())
    }

    #[test]
    fn defaults_apply() {
        let provider = plain();
        assert_eq!(provider.name(), "default");
        assert_eq!(provider.max_attempts(), 3);
        assert_eq!(provider.backoff_base(), Duration::from_millis(500));
        assert_eq!(provider.backoff_max(), Duration::from_secs(8));
        assert_eq!(provider.attempt_timeout(), None);
    }
}
