//! Settings, the provider catalogue and API key storage.
//!
//! Everything is read from the user's own config directory. A repository can not ship DRONE
//! settings, because a hostile `base_url` would be enough to steal a key.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Look, but change nothing and run nothing
    Plan,
    /// Ask before every edit and command
    Ask,
    /// Edit files in the workspace freely, ask before commands
    Edit,
    /// Never ask
    Full,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Plan => "plan",
            Mode::Ask => "ask",
            Mode::Edit => "edit",
            Mode::Full => "full",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Anthropic,
    /// Anything that speaks the OpenAI Chat Completions protocol.
    Openai,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub mode: Option<Mode>,
    pub effort: Option<String>,
    pub max_tokens: Option<u32>,
    pub max_steps: Option<u32>,
    pub auto_compact_tokens: Option<u64>,
    pub shell: Option<String>,
    pub providers: BTreeMap<String, ProviderConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProviderConfig {
    pub kind: Option<Kind>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key_env: Option<String>,
    pub needs_key: Option<bool>,
}

struct Builtin {
    name: &'static str,
    kind: Kind,
    base_url: &'static str,
    key_env: &'static str,
    model: Option<&'static str>,
    key_url: &'static str,
}

const fn builtin(
    name: &'static str,
    base_url: &'static str,
    key_env: &'static str,
    model: Option<&'static str>,
    key_url: &'static str,
) -> Builtin {
    Builtin { name, kind: Kind::Openai, base_url, key_env, model, key_url }
}

/// Providers without a default model make the user pick one, so that DRONE never goes stale by
/// naming a model that has been retired.
const BUILTINS: &[Builtin] = &[
    Builtin {
        name: "anthropic",
        kind: Kind::Anthropic,
        base_url: ANTHROPIC_URL,
        key_env: "ANTHROPIC_API_KEY",
        model: Some("claude-opus-5-6"),
        key_url: "https://platform.claude.com",
    },
    builtin("openai", "https://api.openai.com/v1", "OPENAI_API_KEY", Some("gpt-6.3-astra"), "https://platform.openai.com/api-keys"),
    builtin("openrouter", "https://openrouter.ai/api/v1", "OPENROUTER_API_KEY", Some("anthropic/claude-opus-5.6"), "https://openrouter.ai/keys"),
    builtin("deepseek", "https://api.deepseek.com", "DEEPSEEK_API_KEY", Some("deepseek-v4-pro"), "https://platform.deepseek.com/api_keys"),
    builtin("gemini", "https://generativelanguage.googleapis.com/v1beta/openai", "GEMINI_API_KEY", None, "https://aistudio.google.com/apikey"),
    builtin("groq", "https://api.groq.com/openai/v1", "GROQ_API_KEY", None, "https://console.groq.com/keys"),
    builtin("mistral", "https://api.mistral.ai/v1", "MISTRAL_API_KEY", None, "https://console.mistral.ai/api-keys"),
    builtin("xai", "https://api.x.ai/v1", "XAI_API_KEY", None, "https://console.x.ai"),
    builtin("ollama", "http://localhost:11434/v1", "", None, ""),
    builtin("lmstudio", "http://localhost:1234/v1", "", None, ""),
];

pub const ANTHROPIC_URL: &str = "https://api.anthropic.com";

/// A provider with the config file, the environment and the stored keys applied.
#[derive(Clone, Debug)]
pub struct Provider {
    pub name: String,
    pub kind: Kind,
    pub base_url: String,
    pub default_model: Option<String>,
    pub key_env: String,
    pub key: Option<String>,
    pub needs_key: bool,
    pub key_url: String,
}

/// The directory that holds config, keys, prompt history and sessions.
pub fn home() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("DRONE_HOME").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(dirs::config_dir().context("could not find your config directory; set DRONE_HOME")?.join("drone"))
}

pub fn config_path() -> Result<PathBuf> {
    Ok(home()?.join("config.toml"))
}

fn keys_path() -> Result<PathBuf> {
    Ok(home()?.join("keys.toml"))
}

fn read_optional(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Writes a file that only the current user can read, replacing it in one step.
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().context("path has no parent")?;
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let temp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write = || -> std::io::Result<()> {
        options.open(&temp)?.write_all(text.as_bytes())?;
        std::fs::rename(&temp, path)
    };
    write().with_context(|| format!("could not write {}", path.display()))
}

type Keys = BTreeMap<String, String>;

fn load_keys() -> Result<Keys> {
    // The parser's message quotes the line, which could print a key.
    toml::from_str(&read_optional(&keys_path()?)?)
        .map_err(|_| anyhow::anyhow!("{} is not valid TOML", keys_path().unwrap_or_default().display()))
}

pub fn save_key(provider: &str, key: &str) -> Result<()> {
    let mut keys = load_keys()?;
    keys.insert(provider.into(), key.into());
    write_private(&keys_path()?, &toml::to_string(&keys)?)
}

/// Returns false if there was no key to remove.
pub fn remove_key(provider: &str) -> Result<bool> {
    let mut keys = load_keys()?;
    let found = keys.remove(provider).is_some();
    if found {
        write_private(&keys_path()?, &toml::to_string(&keys)?)?;
    }
    Ok(found)
}

/// Stores the default provider and model, keeping the rest of the file as the user wrote it.
pub fn set_default(provider: &str, model: Option<&str>) -> Result<()> {
    let path = config_path()?;
    let mut doc: toml_edit::DocumentMut = read_optional(&path)?.parse()?;
    doc["provider"] = toml_edit::value(provider);
    match model {
        Some(model) => doc["model"] = toml_edit::value(model),
        None => {
            doc.remove("model");
        }
    }
    write_private(&path, &doc.to_string())
}

fn env(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_path()?;
        toml::from_str(&read_optional(&path)?).with_context(|| format!("in {}", path.display()))
    }

    pub fn provider_names(&self) -> Vec<String> {
        let mut names: Vec<String> = BUILTINS.iter().map(|b| b.name.to_string()).collect();
        names.extend(self.providers.keys().filter(|n| !BUILTINS.iter().any(|b| b.name == **n)).cloned());
        names
    }

    pub fn provider(&self, name: &str) -> Result<Provider> {
        let builtin = BUILTINS.iter().find(|b| b.name == name);
        let custom = self.providers.get(name);
        if builtin.is_none() && custom.is_none() {
            bail!("unknown provider '{name}'. Known providers: {}", self.provider_names().join(", "));
        }
        let none = ProviderConfig::default();
        let custom = custom.unwrap_or(&none);

        let mut base_url = custom.base_url.clone();
        if base_url.is_none() && name == "anthropic" {
            base_url = env("ANTHROPIC_BASE_URL");
        }
        let base_url = base_url
            .or_else(|| builtin.map(|b| b.base_url.to_string()))
            .with_context(|| format!("provider '{name}' needs a base_url in config.toml"))?;
        let key_env = custom
            .api_key_env
            .clone()
            .or_else(|| builtin.map(|b| b.key_env.to_string()))
            .unwrap_or_default();
        let key = if key_env.is_empty() { None } else { env(&key_env) };
        Ok(Provider {
            name: name.into(),
            kind: custom.kind.or(builtin.map(|b| b.kind)).unwrap_or(Kind::Openai),
            base_url: base_url.trim_end_matches('/').into(),
            default_model: custom.model.clone().or_else(|| builtin.and_then(|b| b.model.map(Into::into))),
            needs_key: custom.needs_key.unwrap_or(match builtin {
                Some(b) => !b.key_env.is_empty(),
                None => !key_env.is_empty(),
            }),
            key: match key {
                Some(key) => Some(key),
                None => load_keys()?.remove(name),
            },
            key_env,
            key_url: builtin.map(|b| b.key_url.to_string()).unwrap_or_default(),
        })
    }

    /// Picks the provider: the flag, then the config file, then the first one that has a key.
    pub fn choose(&self, flag: Option<&str>) -> Result<Option<Provider>> {
        if let Some(name) = flag.or(self.provider.as_deref()) {
            return self.provider(name).map(Some);
        }
        for name in self.provider_names() {
            let provider = self.provider(&name)?;
            if provider.key.is_some() {
                return Ok(Some(provider));
            }
        }
        Ok(None)
    }

    /// Picks the model. The top-level `model` belongs to the configured default provider only.
    pub fn model_for(&self, provider: &Provider, flag: Option<&str>) -> Result<String> {
        let is_default = self.provider.as_deref().is_none_or(|p| p == provider.name);
        flag.map(Into::into)
            .or_else(|| self.model.clone().filter(|_| is_default))
            .or_else(|| provider.default_model.clone())
            .with_context(|| {
                format!(
                    "no model chosen for {0}. List them with `drone models {0}`, then run `drone use {0} <model>`",
                    provider.name
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_model_does_not_leak_to_another_provider() {
        let config: Config = toml::from_str("provider='deepseek'\nmodel='x'").unwrap();
        let deepseek = config.provider("deepseek").unwrap();
        assert_eq!(config.model_for(&deepseek, None).unwrap(), "x");
        let groq = config.provider("groq").unwrap();
        assert!(config.model_for(&groq, None).is_err());
        assert_eq!(config.model_for(&groq, Some("m")).unwrap(), "m");
    }

    #[test]
    fn custom_provider() {
        let config: Config =
            toml::from_str("[providers.corp]\nbase_url='https://llm.corp/v1/'\nmodel='m'\napi_key_env='CORP_KEY'").unwrap();
        let p = config.provider("corp").unwrap();
        assert_eq!((p.base_url.as_str(), p.kind, p.needs_key), ("https://llm.corp/v1", Kind::Openai, true));
        assert!(config.provider("nope").is_err());
    }
}
